//! Structured Output, deterministic JSON Schema Validation, Output Validation,
//! and bounded targeted Retry & Repair engine for `kestrel-core`.
//!
//! Works both with runtime Grammar-Constrained Decoding (`response_format` when
//! `ModelCapabilities::supports_structured_output != Unsupported`) and as a reliable
//! fallback + repair layer for smaller local models that emit malformed or non-compliant JSON.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::activity::{
    ActivityState, AgentEventDispatcher, AgentEventPayload, AgentTaskId, StatusSource,
};
use crate::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, ConversationId, MessageRole,
    ModelCapabilities, ResponseFormat,
};
use crate::error::ProviderError;
use crate::ports::provider::AiProvider;

/// Single deterministic schema or domain-rule validation issue at a JSONPath-like location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

impl ValidationIssue {
    #[must_use]
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Trace record of a failed structured-output attempt before a targeted repair retry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredRepairAttempt {
    pub attempt: usize,
    pub raw_output: String,
    pub issues: Vec<ValidationIssue>,
}

/// Successful validated result from [`execute_structured_with_repair`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructuredOutputOutcome {
    pub value: Value,
    pub raw_text: String,
    pub attempts: usize,
    pub used_grammar_constraint: bool,
    pub extracted_from_wrapper: bool,
    pub repair_history: Vec<StructuredRepairAttempt>,
}

/// Typed failure returned when structured output cannot be satisfied within the repair budget.
#[derive(Debug, Error)]
pub enum StructuredOutputError {
    #[error("provider failed during structured output attempt {attempt}: {source}")]
    Provider {
        attempt: usize,
        #[source]
        source: ProviderError,
    },
    #[error("structured output request cancelled")]
    Cancelled,
    #[error(
        "structured output validation failed after {attempts} attempt(s): {}",
        format_issues(last_issues)
    )]
    ValidationExhausted {
        attempts: usize,
        last_raw: String,
        last_issues: Vec<ValidationIssue>,
        repair_history: Vec<StructuredRepairAttempt>,
    },
}

/// Extracts a JSON payload from raw model output, handling clean JSON, Markdown code fences
/// (```` ```json ... ``` ````), and surrounding conversational prose.
///
/// Returns `(candidate_json, extracted_from_wrapper)`.
#[must_use]
pub fn extract_json_candidate(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("", false);
    }
    if serde_json::from_str::<Value>(trimmed).is_ok() {
        return (trimmed, false);
    }

    // 1. Check fenced markdown code blocks (preferring ```json).
    if let Some(fence_start) = trimmed.find("```") {
        let after_open = &trimmed[fence_start + 3..];
        let after_lang = match after_open.find('\n') {
            Some(nl) => &after_open[nl + 1..],
            None => after_open,
        };
        if let Some(fence_end) = after_lang.find("```") {
            let inner = after_lang[..fence_end].trim();
            if !inner.is_empty() {
                return (inner, true);
            }
        }
    }

    // 2. Fall back to outermost `{ ... }` or `[ ... ]` span.
    let first_obj = trimmed.find('{');
    let first_arr = trimmed.find('[');
    let (open_idx, close_char) = match (first_obj, first_arr) {
        (Some(o), Some(a)) if o <= a => (Some(o), '}'),
        (Some(_), Some(a)) => (Some(a), ']'),
        (Some(o), None) => (Some(o), '}'),
        (None, Some(a)) => (Some(a), ']'),
        (None, None) => (None, '}'),
    };
    if let Some(start) = open_idx
        && let Some(end) = trimmed.rfind(close_char)
        && end > start
    {
        return (&trimmed[start..=end], true);
    }

    (trimmed, false)
}

/// Validates a parsed JSON [`Value`] against a JSON Schema (Draft-07 / 2020-12 practical subset
/// used by structured outputs, tool schemas, and agent plans).
#[must_use]
pub fn validate_json_against_schema(value: &Value, schema: &Value) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    validate_node(value, schema, "$", &mut issues);
    issues
}

/// Parses and validates raw text against `schema` plus an optional domain-rule validator.
pub fn parse_and_validate_structured<F>(
    raw: &str,
    schema: &Value,
    domain_validator: Option<&F>,
) -> Result<(Value, bool), Vec<ValidationIssue>>
where
    F: Fn(&Value) -> Vec<ValidationIssue> + ?Sized,
{
    let (candidate, extracted) = extract_json_candidate(raw);
    let parsed: Value = match serde_json::from_str(candidate) {
        Ok(v) => v,
        Err(err) => {
            return Err(vec![ValidationIssue::new(
                "$",
                format!("invalid JSON syntax: {err}"),
            )]);
        }
    };

    let mut issues = validate_json_against_schema(&parsed, schema);
    if issues.is_empty()
        && let Some(check) = domain_validator
    {
        issues.extend(check(&parsed));
    }

    if issues.is_empty() {
        Ok((parsed, extracted))
    } else {
        Err(issues)
    }
}

/// Builds a concise schema instruction appended when native runtime grammar constraints are
/// unavailable (`CapabilitySupport::Unsupported`).
#[must_use]
pub fn build_schema_fallback_instruction(name: &str, schema: &Value) -> String {
    let compact_schema = serde_json::to_string(schema).unwrap_or_else(|_| "{}".to_owned());
    format!(
        "Respond ONLY with valid JSON matching schema '{name}' (no prose, no markdown fences):\n{compact_schema}"
    )
}

/// Builds a compact, targeted repair message sending ONLY the concrete validation failures
/// back to the model (keeping token overhead minimal for small local models).
#[must_use]
pub fn build_targeted_repair_prompt(issues: &[ValidationIssue]) -> String {
    let mut msg = String::from(
        "Your previous response failed validation. Fix ONLY these errors and return valid JSON matching the schema (no prose or markdown fences):\n",
    );
    for (idx, issue) in issues.iter().take(12).enumerate() {
        msg.push_str(&format!("{}. {}: {}\n", idx + 1, issue.path, issue.message));
    }
    msg
}

/// Declarative specification for a schema-validated structured completion with repair budget.
#[derive(Debug, Clone, Copy)]
pub struct StructuredOutputSpec<'a> {
    pub name: &'a str,
    pub schema: &'a Value,
    pub max_repair_attempts: usize,
}

/// Optional activity context allowing structured output validation & repair attempts to emit
/// real lifecycle events (`StepFailed { will_retry: true }` / `StatusUpdated`).
pub struct StructuredActivityContext<'a> {
    pub dispatcher: &'a AgentEventDispatcher,
    pub task_id: &'a AgentTaskId,
    pub session_id: Option<&'a ConversationId>,
    pub step_id: &'a str,
    pub step_title: &'a str,
}

/// Executes a structured completion with runtime Grammar-Constrained Decoding (when supported),
/// deterministic JSON Schema + domain validation, and a bounded targeted Retry & Repair loop.
pub async fn execute_structured_with_repair<F>(
    provider: &dyn AiProvider,
    base_request: ChatRequest,
    capabilities: ModelCapabilities,
    spec: StructuredOutputSpec<'_>,
    domain_validator: Option<&F>,
    cancel: CancellationToken,
) -> Result<StructuredOutputOutcome, StructuredOutputError>
where
    F: Fn(&Value) -> Vec<ValidationIssue> + Sync + ?Sized,
{
    execute_structured_with_repair_and_activity(
        provider,
        base_request,
        capabilities,
        spec,
        domain_validator,
        None,
        cancel,
    )
    .await
}

/// Same as [`execute_structured_with_repair`], emitting real validation & repair retry events
/// when `activity` is provided.
pub async fn execute_structured_with_repair_and_activity<F>(
    provider: &dyn AiProvider,
    mut base_request: ChatRequest,
    capabilities: ModelCapabilities,
    spec: StructuredOutputSpec<'_>,
    domain_validator: Option<&F>,
    activity: Option<StructuredActivityContext<'_>>,
    cancel: CancellationToken,
) -> Result<StructuredOutputOutcome, StructuredOutputError>
where
    F: Fn(&Value) -> Vec<ValidationIssue> + Sync + ?Sized,
{
    let use_native_grammar =
        capabilities.supports_structured_output != CapabilitySupport::Unsupported;

    if use_native_grammar {
        if base_request.response_format.is_none() {
            base_request.response_format = Some(ResponseFormat::JsonSchema {
                name: spec.name.to_owned(),
                description: None,
                schema: spec.schema.clone(),
                strict: true,
            });
        }
    } else {
        base_request.response_format = None;
        let fallback_hint = build_schema_fallback_instruction(spec.name, spec.schema);
        if let Some(sys) = base_request
            .messages
            .iter_mut()
            .find(|m| m.role == MessageRole::System)
        {
            if !sys.content.is_empty() {
                sys.content.push_str("\n\n");
            }
            sys.content.push_str(&fallback_hint);
        } else {
            base_request
                .messages
                .insert(0, ChatMessage::text(MessageRole::System, fallback_hint));
        }
    }

    let total_budget = 1 + spec.max_repair_attempts;
    let mut repair_history = Vec::new();
    let mut current_request = base_request;

    for attempt in 1..=total_budget {
        if cancel.is_cancelled() {
            return Err(StructuredOutputError::Cancelled);
        }

        let raw_text = collect_stream_text(provider, current_request.clone(), cancel.clone())
            .await
            .map_err(|err| match err {
                ProviderError::Cancelled => StructuredOutputError::Cancelled,
                other => StructuredOutputError::Provider {
                    attempt,
                    source: other,
                },
            })?;

        match parse_and_validate_structured(&raw_text, spec.schema, domain_validator) {
            Ok((value, extracted_from_wrapper)) => {
                return Ok(StructuredOutputOutcome {
                    value,
                    raw_text,
                    attempts: attempt,
                    used_grammar_constraint: use_native_grammar,
                    extracted_from_wrapper,
                    repair_history,
                });
            }
            Err(issues) => {
                repair_history.push(StructuredRepairAttempt {
                    attempt,
                    raw_output: raw_text.clone(),
                    issues: issues.clone(),
                });

                let will_retry = attempt < total_budget;
                if let Some(ref act) = activity {
                    let err_summary = format_issues(&issues);
                    act.dispatcher
                        .emit(
                            act.task_id,
                            act.session_id,
                            AgentEventPayload::StepFailed {
                                step_id: act.step_id.to_owned(),
                                title: act.step_title.to_owned(),
                                error: format!(
                                    "Validation failed (attempt {attempt}/{total_budget}): {err_summary}"
                                ),
                                will_retry,
                            },
                        )
                        .await;
                    if will_retry {
                        act.dispatcher
                            .emit(
                                act.task_id,
                                act.session_id,
                                AgentEventPayload::StatusUpdated {
                                    status_text: format!(
                                        "Repairing structured output (attempt {}/{total_budget})...",
                                        attempt + 1
                                    ),
                                    state: ActivityState::Running,
                                    source: StatusSource::Runtime,
                                },
                            )
                            .await;
                    }
                }

                if !will_retry {
                    return Err(StructuredOutputError::ValidationExhausted {
                        attempts: attempt,
                        last_raw: raw_text,
                        last_issues: issues,
                        repair_history,
                    });
                }

                // Append a compact assistant + targeted error repair turn (bounded).
                let clipped_prev: String = raw_text.chars().take(1200).collect();
                current_request
                    .messages
                    .push(ChatMessage::text(MessageRole::Assistant, clipped_prev));
                current_request.messages.push(ChatMessage::text(
                    MessageRole::User,
                    build_targeted_repair_prompt(&issues),
                ));
            }
        }
    }

    unreachable!("loop always returns on attempt == total_budget")
}

async fn collect_stream_text(
    provider: &dyn AiProvider,
    request: ChatRequest,
    cancel: CancellationToken,
) -> Result<String, ProviderError> {
    let mut stream = provider.chat_stream(request, cancel.clone()).await?;
    let mut content = String::new();
    while let Some(item) = stream.next().await {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        match item? {
            ChatStreamEvent::ContentDelta(chunk) => content.push_str(&chunk),
            ChatStreamEvent::Finished { .. } => break,
            ChatStreamEvent::ReasoningDelta(_)
            | ChatStreamEvent::ToolCallDelta { .. }
            | ChatStreamEvent::Usage(_) => {}
        }
    }
    Ok(content)
}

fn format_issues(issues: &[ValidationIssue]) -> String {
    issues
        .iter()
        .map(|i| format!("{}: {}", i.path, i.message))
        .collect::<Vec<_>>()
        .join("; ")
}

fn validate_node(value: &Value, schema: &Value, path: &str, issues: &mut Vec<ValidationIssue>) {
    if let Some(b) = schema.as_bool() {
        if !b {
            issues.push(ValidationIssue::new(
                path,
                "value disallowed by false schema",
            ));
        }
        return;
    }
    let Some(obj) = schema.as_object() else {
        return;
    };

    // `const`
    if let Some(expected) = obj.get("const")
        && value != expected
    {
        issues.push(ValidationIssue::new(
            path,
            format!("must equal constant {expected}"),
        ));
    }

    // `enum`
    if let Some(Value::Array(allowed)) = obj.get("enum")
        && !allowed.contains(value)
    {
        issues.push(ValidationIssue::new(
            path,
            format!("value {value} is not in allowed enum set"),
        ));
    }

    // `type` (string or array of strings)
    if let Some(type_spec) = obj.get("type") {
        let allowed_types: Vec<&str> = match type_spec {
            Value::String(s) => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !allowed_types.is_empty() && !allowed_types.iter().any(|t| matches_json_type(value, t)) {
            issues.push(ValidationIssue::new(
                path,
                format!(
                    "expected type {}, got {}",
                    allowed_types.join("|"),
                    json_type_name(value)
                ),
            ));
            return;
        }
    }

    // `anyOf`
    if let Some(Value::Array(branches)) = obj.get("anyOf")
        && !branches
            .iter()
            .any(|b| validate_json_against_schema(value, b).is_empty())
    {
        issues.push(ValidationIssue::new(
            path,
            "value did not match any schema in anyOf",
        ));
    }

    // `oneOf`
    if let Some(Value::Array(branches)) = obj.get("oneOf") {
        let matches = branches
            .iter()
            .filter(|b| validate_json_against_schema(value, b).is_empty())
            .count();
        if matches != 1 {
            issues.push(ValidationIssue::new(
                path,
                format!("expected value to match exactly 1 schema in oneOf, matched {matches}"),
            ));
        }
    }

    // String constraints
    if let Some(s) = value.as_str() {
        let len = s.chars().count();
        if let Some(min_len) = obj.get("minLength").and_then(Value::as_u64)
            && (len as u64) < min_len
        {
            issues.push(ValidationIssue::new(
                path,
                format!("string length {len} is less than minLength {min_len}"),
            ));
        }
        if let Some(max_len) = obj.get("maxLength").and_then(Value::as_u64)
            && (len as u64) > max_len
        {
            issues.push(ValidationIssue::new(
                path,
                format!("string length {len} exceeds maxLength {max_len}"),
            ));
        }
    }

    // Number constraints
    if let Some(n) = value.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            issues.push(ValidationIssue::new(
                path,
                format!("number {n} is less than minimum {min}"),
            ));
        }
        if let Some(max) = obj.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            issues.push(ValidationIssue::new(
                path,
                format!("number {n} exceeds maximum {max}"),
            ));
        }
    }

    // Array constraints
    if let Some(arr) = value.as_array() {
        if let Some(min_items) = obj.get("minItems").and_then(Value::as_u64)
            && (arr.len() as u64) < min_items
        {
            issues.push(ValidationIssue::new(
                path,
                format!("array has {} items, minimum is {min_items}", arr.len()),
            ));
        }
        if let Some(max_items) = obj.get("maxItems").and_then(Value::as_u64)
            && (arr.len() as u64) > max_items
        {
            issues.push(ValidationIssue::new(
                path,
                format!("array has {} items, maximum is {max_items}", arr.len()),
            ));
        }
        if let Some(item_schema) = obj.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                validate_node(item, item_schema, &child_path, issues);
            }
        }
    }

    // Object constraints
    if let Some(map) = value.as_object() {
        if let Some(Value::Array(req)) = obj.get("required") {
            for req_key in req.iter().filter_map(Value::as_str) {
                if !map.contains_key(req_key) {
                    issues.push(ValidationIssue::new(
                        format!("{path}.{req_key}"),
                        format!("missing required property '{req_key}'"),
                    ));
                }
            }
        }
        let props = obj.get("properties").and_then(Value::as_object);
        if let Some(props_map) = props {
            for (prop_name, prop_schema) in props_map {
                if let Some(prop_val) = map.get(prop_name) {
                    let child_path = format!("{path}.{prop_name}");
                    validate_node(prop_val, prop_schema, &child_path, issues);
                }
            }
        }
        if let Some(addl) = obj.get("additionalProperties") {
            for (k, v) in map {
                let known = props.is_some_and(|p| p.contains_key(k));
                if !known {
                    let child_path = format!("{path}.{k}");
                    match addl {
                        Value::Bool(false) => {
                            issues.push(ValidationIssue::new(
                                child_path,
                                format!("unexpected additional property '{k}'"),
                            ));
                        }
                        Value::Object(_) => validate_node(v, addl, &child_path, issues),
                        _ => {}
                    }
                }
            }
        }
    }
}

fn matches_json_type(value: &Value, expected: &str) -> bool {
    match expected {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "number" => value.is_number(),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        _ => true,
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
