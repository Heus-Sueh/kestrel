//! Unified Agent Protocol & Model Compatibility Profiles (`Task 96410`, Phase 2).
//!
//! Normalizes provider/backend-specific model outputs (`OpenAiNative`, `XmlTags`, `PromptJson`)
//! and strips verified leaked control tokens into Kestrel's single canonical [`ToolCall`],
//! [`ToolResult`], and [`AgentEvent`] contracts before anything reaches the runtime.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use crate::activity::AgentEvent;
pub use crate::domain::{ToolCall, ToolExecutionResult as ToolResult};

/// Wire format used by a model family to emit tool invocations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolWireFormat {
    #[default]
    OpenAiNative,
    XmlTags,
    PromptJson,
}

impl ToolWireFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiNative => "open_ai_native",
            Self::XmlTags => "xml_tags",
            Self::PromptJson => "prompt_json",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "xml_tags" | "xml" => Self::XmlTags,
            "prompt_json" | "json" => Self::PromptJson,
            _ => Self::OpenAiNative,
        }
    }
}

/// Per-family model compatibility profile loaded from `config/model_profiles/*.toml`
/// (with compiled-in defaults so Kestrel works identically regardless of working directory).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCompatibilityProfile {
    pub family: String,
    #[serde(default)]
    pub match_patterns: Vec<String>,
    #[serde(default)]
    pub tool_format: ToolWireFormat,
    /// Prefer GBNF / JSON Schema constrained decoding over manual logit masks when supported.
    #[serde(default = "default_true")]
    pub supports_grammar: bool,
    /// Strictly scoped to verified leaked control tokens; never generic text tokens.
    #[serde(default)]
    pub banned_token_ids: Vec<u32>,
    /// Literal control markers stripped if a local model leaks them into visible text.
    #[serde(default)]
    pub leaked_control_markers: Vec<String>,
    /// Cap active tool schemas (~6–8 for <= 8B models).
    #[serde(default = "default_max_tools")]
    pub recommended_max_tools: usize,
    /// Total injected system + harness + skill + plan context budget target for small models.
    #[serde(default = "default_max_context_overhead")]
    pub max_context_overhead_tokens: usize,
}

const fn default_true() -> bool {
    true
}

const fn default_max_tools() -> usize {
    8
}

const fn default_max_context_overhead() -> usize {
    2_500
}

impl Default for ModelCompatibilityProfile {
    fn default() -> Self {
        Self {
            family: "generic".to_owned(),
            match_patterns: Vec::new(),
            tool_format: ToolWireFormat::OpenAiNative,
            supports_grammar: true,
            banned_token_ids: Vec::new(),
            leaked_control_markers: vec!["<|im_end|>".to_owned(), "<|endoftext|>".to_owned()],
            recommended_max_tools: 8,
            max_context_overhead_tokens: 2_500,
        }
    }
}

/// Errors encountered while parsing a `config/model_profiles/*.toml` file.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ModelProfileError {
    #[error("invalid TOML profile field '{field}': {message}")]
    InvalidField { field: String, message: String },
    #[error("failed to read model profile directory '{path}': {message}")]
    Io { path: String, message: String },
}

/// Pure-Rust TOML parser for `config/model_profiles/*.toml` (zero extra deps in `kestrel-core`).
pub fn parse_model_profile_toml(raw: &str) -> Result<ModelCompatibilityProfile, ModelProfileError> {
    let mut profile = ModelCompatibilityProfile::default();
    profile.leaked_control_markers.clear();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k_raw, v_raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k_raw.trim();
        let val = v_raw.trim();
        match key {
            "family" => profile.family = unquote_toml_string(val),
            "match_patterns" => profile.match_patterns = parse_toml_string_array(val),
            "tool_format" => profile.tool_format = ToolWireFormat::parse(&unquote_toml_string(val)),
            "supports_grammar" => {
                profile.supports_grammar = match val {
                    "true" => true,
                    "false" => false,
                    other => {
                        return Err(ModelProfileError::InvalidField {
                            field: "supports_grammar".to_owned(),
                            message: format!("expected bool, got '{other}'"),
                        });
                    }
                };
            }
            "banned_token_ids" => {
                profile.banned_token_ids = parse_toml_u32_array(val)?;
            }
            "leaked_control_markers" => {
                profile.leaked_control_markers = parse_toml_string_array(val);
            }
            "recommended_max_tools" => {
                profile.recommended_max_tools =
                    val.parse::<usize>()
                        .map_err(|_| ModelProfileError::InvalidField {
                            field: "recommended_max_tools".to_owned(),
                            message: format!("expected integer, got '{val}'"),
                        })?;
            }
            "max_context_overhead_tokens" => {
                profile.max_context_overhead_tokens =
                    val.parse::<usize>()
                        .map_err(|_| ModelProfileError::InvalidField {
                            field: "max_context_overhead_tokens".to_owned(),
                            message: format!("expected integer, got '{val}'"),
                        })?;
            }
            _ => {}
        }
    }
    if profile.family.trim().is_empty() {
        return Err(ModelProfileError::InvalidField {
            field: "family".to_owned(),
            message: "must not be empty".to_owned(),
        });
    }
    if profile.recommended_max_tools == 0 {
        profile.recommended_max_tools = 6;
    }
    Ok(profile)
}

/// Registry holding compiled-in and optional disk-overridden [`ModelCompatibilityProfile`]s.
#[derive(Debug, Clone)]
pub struct ModelCompatibilityProfileRegistry {
    profiles: HashMap<String, ModelCompatibilityProfile>,
}

impl Default for ModelCompatibilityProfileRegistry {
    fn default() -> Self {
        Self::with_builtin_profiles()
    }
}

impl ModelCompatibilityProfileRegistry {
    /// Loads the 5 canonical built-in model profiles (`qwen`, `llama3`, `gemma`, `mistral`, `smollm`)
    /// directly from `config/model_profiles/*.toml` via `include_str!`.
    #[must_use]
    pub fn with_builtin_profiles() -> Self {
        let embedded = [
            include_str!("../../../config/model_profiles/qwen.toml"),
            include_str!("../../../config/model_profiles/llama3.toml"),
            include_str!("../../../config/model_profiles/gemma.toml"),
            include_str!("../../../config/model_profiles/mistral.toml"),
            include_str!("../../../config/model_profiles/smollm.toml"),
        ];
        let mut profiles = HashMap::new();
        for raw in embedded {
            if let Ok(profile) = parse_model_profile_toml(raw) {
                profiles.insert(profile.family.to_ascii_lowercase(), profile);
            }
        }
        Self { profiles }
    }

    /// Overlays user/workspace `*.toml` profiles from `dir` on top of built-in defaults.
    pub fn load_overrides_from_dir(&mut self, dir: &Path) -> Result<usize, ModelProfileError> {
        let entries = std::fs::read_dir(dir).map_err(|err| ModelProfileError::Io {
            path: dir.display().to_string(),
            message: err.to_string(),
        })?;
        let mut loaded = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let raw = std::fs::read_to_string(&path).map_err(|err| ModelProfileError::Io {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
            let profile = parse_model_profile_toml(&raw)?;
            self.profiles
                .insert(profile.family.to_ascii_lowercase(), profile);
            loaded += 1;
        }
        Ok(loaded)
    }

    /// Returns all registered profiles sorted deterministically by family name.
    #[must_use]
    pub fn list(&self) -> Vec<&ModelCompatibilityProfile> {
        let mut list: Vec<&ModelCompatibilityProfile> = self.profiles.values().collect();
        list.sort_by(|a, b| a.family.cmp(&b.family));
        list
    }

    /// Resolves the best matching profile for `model_id`, falling back to conservative defaults.
    #[must_use]
    pub fn resolve(&self, model_id: &str) -> ModelCompatibilityProfile {
        let lower = model_id.to_ascii_lowercase();
        let mut best: Option<(usize, &ModelCompatibilityProfile)> = None;
        for profile in self.profiles.values() {
            for pat in &profile.match_patterns {
                let p = pat.to_ascii_lowercase();
                if lower.contains(&p) && best.as_ref().is_none_or(|(len, _)| p.len() > *len) {
                    best = Some((p.len(), profile));
                }
            }
        }
        best.map(|(_, p)| p.clone()).unwrap_or_default()
    }
}

/// Canonical normalized output handed from inference adapters to the Kestrel runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedModelOutput {
    /// Clean assistant prose with leaked control markers and extracted tool tags removed.
    pub content: String,
    /// Canonical tool calls extracted from native JSON, XML tags, or PromptJson blocks.
    pub tool_calls: Vec<ToolCall>,
    /// Verified leaked control markers stripped during normalization (observability only).
    pub stripped_markers: Vec<String>,
    /// Wire format from which tool calls were extracted (if any).
    pub extracted_from: Option<ToolWireFormat>,
}

/// Normalizes provider output into Kestrel's canonical [`ToolCall`] and prose contract.
///
/// - Preserves any already-parsed native OpenAI tool calls.
/// - Strips verified leaked control tokens listed in `profile.leaked_control_markers`.
/// - When no native tool calls were emitted, parses `<tool_call>...</tool_call>` /
///   `<function_call>...</function_call>` XML blocks or fenced/inline `PromptJson` tool payloads.
#[must_use]
pub fn normalize_assistant_output(
    raw_text: &str,
    native_tool_calls: Vec<ToolCall>,
    profile: &ModelCompatibilityProfile,
) -> NormalizedModelOutput {
    let (cleaned_text, stripped_markers) = strip_leaked_control_markers(raw_text, profile);

    if !native_tool_calls.is_empty() {
        return NormalizedModelOutput {
            content: cleaned_text,
            tool_calls: native_tool_calls,
            stripped_markers,
            extracted_from: Some(ToolWireFormat::OpenAiNative),
        };
    }

    // Try XML tag extraction (`<tool_call>{...}</tool_call>`, `<function_call>{...}</function_call>`).
    let (after_xml, xml_calls) = extract_xml_tool_calls(&cleaned_text);
    if !xml_calls.is_empty() {
        return NormalizedModelOutput {
            content: after_xml.trim().to_owned(),
            tool_calls: xml_calls,
            stripped_markers,
            extracted_from: Some(ToolWireFormat::XmlTags),
        };
    }

    // Try PromptJson fenced JSON block extraction when profile expects PromptJson or text holds one.
    if profile.tool_format == ToolWireFormat::PromptJson
        || cleaned_text.contains("\"tool_call\"")
        || cleaned_text.contains("\"arguments\"")
    {
        let (after_json, json_calls) = extract_prompt_json_tool_calls(&cleaned_text);
        if !json_calls.is_empty() {
            return NormalizedModelOutput {
                content: after_json.trim().to_owned(),
                tool_calls: json_calls,
                stripped_markers,
                extracted_from: Some(ToolWireFormat::PromptJson),
            };
        }
    }

    NormalizedModelOutput {
        content: cleaned_text,
        tool_calls: Vec::new(),
        stripped_markers,
        extracted_from: None,
    }
}

/// Strips verified leaked control markers belonging to `profile`.
#[must_use]
pub fn strip_leaked_control_markers(
    input: &str,
    profile: &ModelCompatibilityProfile,
) -> (String, Vec<String>) {
    let mut out = input.to_owned();
    let mut stripped = Vec::new();
    for marker in &profile.leaked_control_markers {
        if !marker.is_empty() && out.contains(marker.as_str()) {
            out = out.replace(marker.as_str(), "");
            stripped.push(marker.clone());
        }
    }
    (out, stripped)
}

fn extract_xml_tool_calls(input: &str) -> (String, Vec<ToolCall>) {
    let mut remaining = input.to_owned();
    let mut calls = Vec::new();
    for (open, close) in [
        ("<tool_call>", "</tool_call>"),
        ("<function_call>", "</function_call>"),
    ] {
        while let Some(start) = remaining.find(open) {
            let after_open = start + open.len();
            let Some(rel_end) = remaining[after_open..].find(close) else {
                break;
            };
            let inner = remaining[after_open..after_open + rel_end].trim();
            if let Some(call) = parse_tool_call_json_object(inner, calls.len()) {
                calls.push(call);
                let end = after_open + rel_end + close.len();
                remaining.replace_range(start..end, "");
            } else {
                break;
            }
        }
    }
    (remaining, calls)
}

fn extract_prompt_json_tool_calls(input: &str) -> (String, Vec<ToolCall>) {
    let mut remaining = input.to_owned();
    let mut calls = Vec::new();

    // 1. Check fenced ```json ... ``` blocks first.
    let mut search_from = 0usize;
    while let Some(rel_start) = remaining[search_from..].find("```json") {
        let start = search_from + rel_start;
        let body_start = start + "```json".len();
        let Some(rel_end) = remaining[body_start..].find("```") else {
            break;
        };
        let body = remaining[body_start..body_start + rel_end].trim();
        if let Some(call) = parse_tool_call_json_object(body, calls.len()) {
            calls.push(call);
            let end = body_start + rel_end + "```".len();
            remaining.replace_range(start..end, "");
            search_from = start;
        } else {
            search_from = body_start + rel_end + "```".len();
        }
    }

    if !calls.is_empty() {
        return (remaining, calls);
    }

    // 2. Fallback: raw single JSON object message containing {"name": ..., "arguments": ...}.
    let trimmed = remaining.trim();
    if trimmed.starts_with('{')
        && trimmed.ends_with('}')
        && let Some(call) = parse_tool_call_json_object(trimmed, 0)
    {
        return (String::new(), vec![call]);
    }

    (remaining, calls)
}

fn parse_tool_call_json_object(raw: &str, idx: usize) -> Option<ToolCall> {
    let value: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let obj = value.as_object()?;
    let payload = obj
        .get("tool_call")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(obj);
    let name = payload
        .get("name")
        .or_else(|| payload.get("tool"))
        .and_then(serde_json::Value::as_str)?
        .trim();
    if name.is_empty() {
        return None;
    }
    let id = payload
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| format!("norm_call_{}", idx + 1), ToOwned::to_owned);
    let args_val = payload
        .get("arguments")
        .or_else(|| payload.get("args"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let arguments_json = match args_val {
        serde_json::Value::String(s) => s,
        other => serde_json::to_string(&other).ok()?,
    };
    Some(ToolCall {
        id,
        name: name.to_owned(),
        arguments_json,
    })
}

fn unquote_toml_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Vec::new();
    }
    trimmed[1..trimmed.len() - 1]
        .split(',')
        .map(unquote_toml_string)
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_toml_u32_array(raw: &str) -> Result<Vec<u32>, ModelProfileError> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Err(ModelProfileError::InvalidField {
            field: "banned_token_ids".to_owned(),
            message: format!("expected array, got '{trimmed}'"),
        });
    }
    let body = trimmed[1..trimmed.len() - 1].trim();
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in body.split(',') {
        let parsed = item
            .trim()
            .parse::<u32>()
            .map_err(|_| ModelProfileError::InvalidField {
                field: "banned_token_ids".to_owned(),
                message: format!("invalid u32 token id '{}'", item.trim()),
            })?;
        out.push(parsed);
    }
    Ok(out)
}
