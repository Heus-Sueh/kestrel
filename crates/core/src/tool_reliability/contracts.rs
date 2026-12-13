//! Typed domain contracts for Kestrel's Tool Call Reliability & Structural Recovery system.
//!
//! Core principle: **The model proposes actions; Kestrel validates, authorizes, recovers,
//! and executes them.** None of these contracts ever bypass `PolicyGate` or user approval.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::{ModelId, ToolDefinition};
use crate::goal_integrity::GoalContractId;

/// Capability-oriented tool intent categories mapped to `ToolRegistry` capabilities
/// rather than hardcoded provider or MCP tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolIntentCategory {
    WebSearchIntent,
    WebFetchIntent,
    FileReadIntent,
    FileWriteIntent,
    CodeSearchIntent,
    TerminalExecutionIntent,
    GitOperationIntent,
    SqlQueryIntent,
    DocumentProcessingIntent,
    DataAnalysisIntent,
    GenericToolIntent,
}

impl ToolIntentCategory {
    /// Stable lowercase identifier used in telemetry and per-category budgets.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebSearchIntent => "web_search",
            Self::WebFetchIntent => "web_fetch",
            Self::FileReadIntent => "file_read",
            Self::FileWriteIntent => "file_write",
            Self::CodeSearchIntent => "code_search",
            Self::TerminalExecutionIntent => "terminal_execution",
            Self::GitOperationIntent => "git_operation",
            Self::SqlQueryIntent => "sql_query",
            Self::DocumentProcessingIntent => "document_processing",
            Self::DataAnalysisIntent => "data_analysis",
            Self::GenericToolIntent => "generic_tool",
        }
    }

    /// Logical capability tags matched dynamically against registered [`ToolDefinition`]s.
    #[must_use]
    pub const fn candidate_capabilities(self) -> &'static [&'static str] {
        match self {
            Self::WebSearchIntent => &["web_search", "internet_search"],
            Self::WebFetchIntent => &["web_fetch", "http_fetch", "page_extract"],
            Self::FileReadIntent => &["file_read", "directory_list", "workspace_inspect"],
            Self::FileWriteIntent => &["file_write", "file_edit", "patch_apply"],
            Self::CodeSearchIntent => &["code_search", "symbol_search", "ast_inspect"],
            Self::TerminalExecutionIntent => &["terminal_execution", "test_execution", "command"],
            Self::GitOperationIntent => &["git_inspect", "git_diff", "git_commit"],
            Self::SqlQueryIntent => &["sql_query", "database_query"],
            Self::DocumentProcessingIntent => &["document_parse", "document_extract"],
            Self::DataAnalysisIntent => &["data_analysis", "spreadsheet_query"],
            Self::GenericToolIntent => &["tool_execution"],
        }
    }
}

/// Structured classification of an assistant response with respect to tool calling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResponseClassification {
    ValidToolCall,
    ValidAssistantResponse,
    ToolCallMissing,
    ToolCallMalformed,
    ToolArgumentsInvalid,
    ToolNotAvailable,
    ToolPermissionDenied,
    ToolExecutionFailed,
    IncompleteGeneration,
    UnknownResponseState,
}

impl ToolResponseClassification {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ValidToolCall => "valid_tool_call",
            Self::ValidAssistantResponse => "valid_assistant_response",
            Self::ToolCallMissing => "tool_call_missing",
            Self::ToolCallMalformed => "tool_call_malformed",
            Self::ToolArgumentsInvalid => "tool_arguments_invalid",
            Self::ToolNotAvailable => "tool_not_available",
            Self::ToolPermissionDenied => "tool_permission_denied",
            Self::ToolExecutionFailed => "tool_execution_failed",
            Self::IncompleteGeneration => "incomplete_generation",
            Self::UnknownResponseState => "unknown_response_state",
        }
    }

    #[must_use]
    pub const fn is_recoverable(self) -> bool {
        matches!(
            self,
            Self::ToolCallMissing
                | Self::ToolCallMalformed
                | Self::ToolArgumentsInvalid
                | Self::IncompleteGeneration
        )
    }
}

/// Provider-agnostic tool choice request attached to a [`crate::domain::ChatRequest`].
///
/// Backends honor this strictly according to [`BackendToolCapabilities`] and fall back
/// safely when unsupported. Never overrides `PolicyGate` or user approval.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ToolChoiceMode {
    /// Let the model choose whether to invoke a tool (`"auto"`).
    Auto,
    /// Disallow tool calls for this completion (`"none"`).
    None,
    /// Require at least one registered tool call (`"required"`).
    Required,
    /// Force invocation of a specific registered tool (`qualified_name`).
    Named { tool_name: String },
}

/// Declared backend capability for OpenAI-style `tool_choice`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoiceCapability {
    /// Backend only reliably supports default `"auto"` (or unknown third-party OpenAI proxy).
    #[default]
    AutoOnly,
    /// Backend supports `"auto"`, `"none"`, and `"required"`.
    SupportsRequired,
    /// Backend supports `"auto"`, `"none"`, `"required"`, and specific named function forcing.
    SupportsNamedTool,
}

impl ToolChoiceCapability {
    #[must_use]
    pub fn supports(self, mode: &ToolChoiceMode) -> bool {
        match mode {
            ToolChoiceMode::Auto | ToolChoiceMode::None => true,
            ToolChoiceMode::Required => {
                matches!(self, Self::SupportsRequired | Self::SupportsNamedTool)
            }
            ToolChoiceMode::Named { .. } => matches!(self, Self::SupportsNamedTool),
        }
    }
}

/// Normalized inference-backend tool-calling & constrained-decoding capabilities.
///
/// Never assumed identically across all OpenAI-compatible providers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackendToolCapabilities {
    pub tool_choice: ToolChoiceCapability,
    pub supports_parallel_tool_calls: bool,
    pub supports_json_schema_constraints: bool,
    pub supports_gbnf_grammar: bool,
    pub supports_safe_continuation: bool,
}

impl BackendToolCapabilities {
    /// Safe conservative fallback for unknown or remote OpenAI-compatible servers.
    #[must_use]
    pub const fn conservative_default() -> Self {
        Self {
            tool_choice: ToolChoiceCapability::AutoOnly,
            supports_parallel_tool_calls: false,
            supports_json_schema_constraints: false,
            supports_gbnf_grammar: false,
            supports_safe_continuation: false,
        }
    }

    /// Capabilities for local Lemonade / llama.cpp OpenAI-compatible endpoints.
    #[must_use]
    pub const fn lemonade_default() -> Self {
        Self {
            tool_choice: ToolChoiceCapability::SupportsNamedTool,
            supports_parallel_tool_calls: true,
            supports_json_schema_constraints: true,
            supports_gbnf_grammar: true,
            supports_safe_continuation: false,
        }
    }
}

/// Verbosity tier for tool descriptions and recovery prompts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolDescriptionVerbosity {
    Minimal,
    #[default]
    Compact,
    Detailed,
}

/// Strategy for Tool-First prompting tailored to a model's measured reliability.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolFirstPromptStrategy {
    /// Minimal reminder for models with strong native function calling.
    Light,
    /// Clear, compact structural-tool rule block (default for small local models).
    #[default]
    Standard,
    /// Explicit structural-call enforcement with anti-narration rule for prone models.
    Strict,
}

/// Model-identity & revision-aware tool calling reliability profile (Section 9).
///
/// Profiles tune prompting, schema compaction, intent thresholds, and recovery budgets
/// based on measured evaluation data — never solely on parameter count or family name,
/// and never relaxing security policies or approvals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCallingReliabilityProfile {
    pub model_identity: String,
    pub model_revision: Option<String>,
    pub tool_first_strategy: ToolFirstPromptStrategy,
    pub max_active_tools: usize,
    pub description_verbosity: ToolDescriptionVerbosity,
    pub include_tool_examples: bool,
    pub use_forced_tool_choice_when_supported: bool,
    pub use_grammar_constraints_when_supported: bool,
    /// Minimum intent confidence (`0.0..=1.0`) required before triggering mismatch recovery.
    pub intent_detection_threshold: f32,
    pub max_recovery_attempts_per_step: u8,
    pub recovery_prompt_verbosity: ToolDescriptionVerbosity,
    pub preferred_execution_pattern: String,
    /// Measured historical structural call reliability (`0.0..=1.0`) when observed.
    pub historical_structural_reliability: Option<f32>,
    /// Preferred sampling temperature during tool-heavy or recovery turns, when supported.
    pub preferred_tool_temperature: Option<f32>,
}

impl Default for ToolCallingReliabilityProfile {
    fn default() -> Self {
        Self::conservative_small_model()
    }
}

impl ToolCallingReliabilityProfile {
    #[must_use]
    pub fn conservative_small_model() -> Self {
        Self {
            model_identity: "*".to_owned(),
            model_revision: None,
            tool_first_strategy: ToolFirstPromptStrategy::Strict,
            max_active_tools: 8,
            description_verbosity: ToolDescriptionVerbosity::Compact,
            include_tool_examples: true,
            use_forced_tool_choice_when_supported: true,
            use_grammar_constraints_when_supported: true,
            intent_detection_threshold: 0.58,
            max_recovery_attempts_per_step: 2,
            recovery_prompt_verbosity: ToolDescriptionVerbosity::Compact,
            preferred_execution_pattern: "single_step_validated".to_owned(),
            historical_structural_reliability: None,
            preferred_tool_temperature: Some(0.2),
        }
    }

    /// Adapts profile parameters conservatively from measured reliability outcomes.
    #[must_use]
    pub fn calibrated_from_reliability(
        mut self,
        initial_structural_rate: f32,
        argument_error_rate: f32,
        sample_count: u32,
    ) -> Self {
        if sample_count < 3 {
            return self;
        }
        let clamped_rate = initial_structural_rate.clamp(0.0, 1.0);
        self.historical_structural_reliability = Some(clamped_rate);
        if clamped_rate < 0.70 {
            self.tool_first_strategy = ToolFirstPromptStrategy::Strict;
            self.intent_detection_threshold = 0.52;
            self.max_recovery_attempts_per_step = 2;
        } else if clamped_rate >= 0.92 {
            self.tool_first_strategy = ToolFirstPromptStrategy::Light;
            self.intent_detection_threshold = 0.72;
            self.max_recovery_attempts_per_step = 1;
        } else {
            self.tool_first_strategy = ToolFirstPromptStrategy::Standard;
            self.intent_detection_threshold = 0.60;
        }
        if argument_error_rate > 0.15 {
            self.description_verbosity = ToolDescriptionVerbosity::Compact;
            self.include_tool_examples = true;
            self.max_active_tools = self.max_active_tools.min(8);
        }
        self
    }

    /// Key combining model identity and optional revision (`model@rev` or `model`).
    #[must_use]
    pub fn identity_key(model_id: &ModelId, revision: Option<&str>) -> String {
        match revision.map(str::trim).filter(|r| !r.is_empty()) {
            Some(rev) => format!("{}@{rev}", model_id.as_str()),
            None => model_id.as_str().to_owned(),
        }
    }
}

/// Structured observability events for Tool Call Reliability & Recovery (Section 11).
///
/// Privacy invariant: events NEVER embed raw sensitive tool arguments, secrets, or private
/// file contents — only sanitized tool names, categories, classifications, counts, and reasons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ToolReliabilityEvent {
    ToolIntentDetected {
        category: ToolIntentCategory,
        confidence: f32,
        language: String,
        signal_count: usize,
        candidate_tools: Vec<String>,
    },
    ToolCallExpected {
        plan_step_id: Option<String>,
        expected_action: String,
        candidate_tools: Vec<String>,
    },
    ToolCallMissing {
        category: ToolIntentCategory,
        confidence: f32,
        plan_step_id: Option<String>,
    },
    ToolCallMalformed {
        tool_name: String,
        error_summary: String,
    },
    ToolIntentMismatchDetected {
        category: ToolIntentCategory,
        classification: ToolResponseClassification,
        confidence: f32,
        recovery_eligible: bool,
        goal_contract_id: Option<GoalContractId>,
    },
    ToolRecoveryStarted {
        attempt: u8,
        max_attempts: u8,
        strategy: String,
        target_tool: Option<String>,
        used_forced_tool_choice: bool,
    },
    ToolRecoverySucceeded {
        attempt: u8,
        recovered_tool_count: usize,
        latency_ms: u64,
        extra_prompt_tokens: usize,
    },
    ToolRecoveryFailed {
        attempt: u8,
        reason: String,
        latency_ms: u64,
    },
    ToolCallValidated {
        tool_call_id: String,
        tool_name: String,
        classification: ToolResponseClassification,
    },
    ToolCallRejected {
        tool_call_id: String,
        tool_name: String,
        classification: ToolResponseClassification,
        reason: String,
    },
}

fn push_unique_category(cats: &mut Vec<ToolIntentCategory>, cat: ToolIntentCategory) {
    if !cats.contains(&cat) {
        cats.push(cat);
    }
}

/// Maps a registered [`ToolDefinition`] dynamically to one or more [`ToolIntentCategory`] tags
/// using its name, qualified name, and description (never relying on hardcoded server IDs).
#[must_use]
pub fn infer_tool_capabilities(tool: &ToolDefinition) -> Vec<ToolIntentCategory> {
    let hay = format!(
        "{} {} {}",
        tool.qualified_name.to_ascii_lowercase(),
        tool.name.to_ascii_lowercase(),
        tool.description.to_ascii_lowercase()
    );
    let mut cats = Vec::new();

    if hay.contains("web_search")
        || hay.contains("web__search")
        || (hay.contains("search") && (hay.contains("web") || hay.contains("internet")))
    {
        push_unique_category(&mut cats, ToolIntentCategory::WebSearchIntent);
    }
    if hay.contains("fetch_page")
        || hay.contains("web__fetch")
        || (hay.contains("fetch")
            && (hay.contains("url") || hay.contains("page") || hay.contains("web")))
    {
        push_unique_category(&mut cats, ToolIntentCategory::WebFetchIntent);
    }
    if hay.contains("read_file")
        || hay.contains("list_dir")
        || hay.contains("file_outline")
        || hay.contains("list_files")
        || hay.contains("inspect_file")
    {
        push_unique_category(&mut cats, ToolIntentCategory::FileReadIntent);
    }
    if hay.contains("propose_edit")
        || hay.contains("write_file")
        || hay.contains("create_file")
        || hay.contains("edit_file")
        || hay.contains("apply_patch")
        || hay.contains("delete_file")
    {
        push_unique_category(&mut cats, ToolIntentCategory::FileWriteIntent);
    }
    if hay.contains("search_code")
        || hay.contains("grep")
        || hay.contains("find_symbol")
        || hay.contains("ast_")
        || hay.contains("lsp_")
    {
        push_unique_category(&mut cats, ToolIntentCategory::CodeSearchIntent);
    }
    if hay.contains("run_command")
        || hay.contains("terminal")
        || hay.contains("shell")
        || hay.contains("exec")
        || hay.contains("run_test")
    {
        push_unique_category(&mut cats, ToolIntentCategory::TerminalExecutionIntent);
    }
    if hay.contains("git_") || hay.contains("git status") || hay.contains("git diff") {
        push_unique_category(&mut cats, ToolIntentCategory::GitOperationIntent);
    }
    if hay.contains("sql") || hay.contains("query_db") || hay.contains("sqlite") {
        push_unique_category(&mut cats, ToolIntentCategory::SqlQueryIntent);
    }
    if hay.contains("pdf")
        || hay.contains("docx")
        || hay.contains("document")
        || hay.contains("ocr")
    {
        push_unique_category(&mut cats, ToolIntentCategory::DocumentProcessingIntent);
    }
    if hay.contains("csv")
        || hay.contains("xlsx")
        || hay.contains("spreadsheet")
        || hay.contains("dataframe")
        || hay.contains("analyze_data")
    {
        push_unique_category(&mut cats, ToolIntentCategory::DataAnalysisIntent);
    }
    if cats.is_empty() {
        cats.push(ToolIntentCategory::GenericToolIntent);
    }
    cats
}

/// Filters registered tools matching a detected [`ToolIntentCategory`], returning
/// deterministic sorted candidates.
#[must_use]
pub fn matching_tools_for_category(
    category: ToolIntentCategory,
    available_tools: &[ToolDefinition],
) -> Vec<&ToolDefinition> {
    let mut matched: Vec<&ToolDefinition> = available_tools
        .iter()
        .filter(|tool| {
            let caps = infer_tool_capabilities(tool);
            category == ToolIntentCategory::GenericToolIntent || caps.contains(&category)
        })
        .collect();
    matched.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    matched
}

/// Helper map of per-category retry caps with safe defaults.
#[must_use]
pub fn default_category_retry_budgets() -> BTreeMap<ToolIntentCategory, u8> {
    let mut map = BTreeMap::new();
    for cat in [
        ToolIntentCategory::WebSearchIntent,
        ToolIntentCategory::WebFetchIntent,
        ToolIntentCategory::FileReadIntent,
        ToolIntentCategory::FileWriteIntent,
        ToolIntentCategory::CodeSearchIntent,
        ToolIntentCategory::TerminalExecutionIntent,
        ToolIntentCategory::GitOperationIntent,
        ToolIntentCategory::SqlQueryIntent,
        ToolIntentCategory::DocumentProcessingIntent,
        ToolIntentCategory::DataAnalysisIntent,
        ToolIntentCategory::GenericToolIntent,
    ] {
        map.insert(cat, 2);
    }
    map
}
