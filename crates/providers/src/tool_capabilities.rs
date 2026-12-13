//! Backend-aware tool-choice & constrained-decoding capability resolution (Sections 6 & 7).
//!
//! Avoids assuming all OpenAI-compatible endpoints support identical `tool_choice` or
//! grammar-constrained decoding behavior.

use kestrel_core::domain::{ModelId, ProviderConfig, ProviderKind};
use kestrel_core::tool_reliability::{BackendToolCapabilities, ToolChoiceCapability};

/// Resolves tool-calling wire capabilities for a local Lemonade (`llama.cpp`) server.
#[must_use]
pub fn resolve_lemonade_tool_capabilities(_model_id: &ModelId) -> BackendToolCapabilities {
    BackendToolCapabilities::lemonade_default()
}

/// Resolves conservative tool-calling wire capabilities for an OpenAI-compatible endpoint
/// based on known host conventions without assuming uniform third-party support.
#[must_use]
pub fn resolve_openai_compatible_tool_capabilities(
    config: &ProviderConfig,
    _model_id: &ModelId,
) -> BackendToolCapabilities {
    if config.kind == ProviderKind::Lemonade {
        return BackendToolCapabilities::lemonade_default();
    }
    let url_lower = config.base_url.to_ascii_lowercase();
    if url_lower.contains("api.openai.com") || url_lower.contains("openrouter.ai") {
        BackendToolCapabilities {
            tool_choice: ToolChoiceCapability::SupportsNamedTool,
            supports_parallel_tool_calls: true,
            supports_json_schema_constraints: true,
            supports_gbnf_grammar: false,
            supports_safe_continuation: false,
        }
    } else if url_lower.contains("127.0.0.1")
        || url_lower.contains("localhost")
        || url_lower.contains(":11434")
        || url_lower.contains(":8080")
    {
        // Local OpenAI-compatible servers (llama-server, vLLM, Ollama-compat) commonly support
        // `"required"` and JSON schema constraints, though named forcing varies; stay safe.
        BackendToolCapabilities {
            tool_choice: ToolChoiceCapability::SupportsRequired,
            supports_parallel_tool_calls: false,
            supports_json_schema_constraints: true,
            supports_gbnf_grammar: false,
            supports_safe_continuation: false,
        }
    } else {
        BackendToolCapabilities::conservative_default()
    }
}
