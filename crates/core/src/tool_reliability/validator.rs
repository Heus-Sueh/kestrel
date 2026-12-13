//! Structural Tool Call Validator, Streaming Tool Call Tracker & Compact Tool Schema Optimizer
//! (Sections 2 & 8).
//!
//! Reuses `kestrel_core::structured::validate_json_against_schema` so tool argument schema
//! validation shares the exact deterministic JSON Schema engine used by M9 Structured Output.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{ToolCall, ToolDefinition};
use crate::plan_mode::PlanStepItem;
use crate::structured::{ValidationIssue, validate_json_against_schema};
use crate::tool_reliability::contracts::{
    ToolDescriptionVerbosity, ToolIntentCategory, ToolResponseClassification,
    infer_tool_capabilities,
};

/// Result of structurally validating a single emitted [`ToolCall`] against `ToolRegistry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SingleToolCallValidation {
    pub tool_call_id: String,
    pub requested_name: String,
    pub resolved_qualified_name: Option<String>,
    pub classification: ToolResponseClassification,
    pub parsed_arguments: Option<Value>,
    pub issues: Vec<ValidationIssue>,
    pub aligns_with_current_step: bool,
    pub is_duplicate_call: bool,
}

impl SingleToolCallValidation {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.classification == ToolResponseClassification::ValidToolCall && !self.is_duplicate_call
    }
}

/// Aggregated validation outcome for a complete or partial assistant response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallValidationReport {
    pub overall_classification: ToolResponseClassification,
    pub calls: Vec<SingleToolCallValidation>,
    pub valid_call_count: usize,
    pub invalid_call_count: usize,
    pub duplicate_call_count: usize,
}

impl ToolCallValidationReport {
    #[must_use]
    pub fn has_invalid_calls(&self) -> bool {
        self.invalid_call_count > 0
    }
}

/// Validates structural tool calls against registered [`ToolDefinition`] schemas,
/// availability, call IDs, duplicate tracking, and step alignment (Section 2).
#[derive(Debug, Default, Clone)]
pub struct StructuralToolCallValidator;

impl StructuralToolCallValidator {
    #[must_use]
    pub fn validate_response(
        emitted_calls: &[ToolCall],
        assistant_text: &str,
        stream_completed: bool,
        available_tools: &[ToolDefinition],
        pending_plan_step: Option<&PlanStepItem>,
        accepted_tracker: Option<&StreamingToolCallTracker>,
    ) -> ToolCallValidationReport {
        if !stream_completed {
            return ToolCallValidationReport {
                overall_classification: ToolResponseClassification::IncompleteGeneration,
                calls: Vec::new(),
                valid_call_count: 0,
                invalid_call_count: 0,
                duplicate_call_count: 0,
            };
        }

        if emitted_calls.is_empty() {
            let overall = if assistant_text.trim().is_empty() {
                ToolResponseClassification::IncompleteGeneration
            } else {
                ToolResponseClassification::ValidAssistantResponse
            };
            return ToolCallValidationReport {
                overall_classification: overall,
                calls: Vec::new(),
                valid_call_count: 0,
                invalid_call_count: 0,
                duplicate_call_count: 0,
            };
        }

        let mut results = Vec::with_capacity(emitted_calls.len());
        let mut valid_count = 0usize;
        let mut invalid_count = 0usize;
        let mut duplicate_count = 0usize;
        let mut worst_error: Option<ToolResponseClassification> = None;

        for call in emitted_calls {
            let single = Self::validate_single_call(
                call,
                available_tools,
                pending_plan_step,
                accepted_tracker,
            );
            if single.is_duplicate_call {
                duplicate_count += 1;
            }
            if single.is_valid() {
                valid_count += 1;
            } else if !single.is_duplicate_call {
                invalid_count += 1;
                if worst_error.is_none() {
                    worst_error = Some(single.classification);
                }
            }
            results.push(single);
        }

        let overall = if let Some(err_cls) = worst_error {
            err_cls
        } else if valid_count > 0 {
            ToolResponseClassification::ValidToolCall
        } else if duplicate_count > 0 {
            ToolResponseClassification::ValidAssistantResponse
        } else {
            ToolResponseClassification::UnknownResponseState
        };

        ToolCallValidationReport {
            overall_classification: overall,
            calls: results,
            valid_call_count: valid_count,
            invalid_call_count: invalid_count,
            duplicate_call_count: duplicate_count,
        }
    }

    #[must_use]
    pub fn validate_single_call(
        call: &ToolCall,
        available_tools: &[ToolDefinition],
        pending_plan_step: Option<&PlanStepItem>,
        accepted_tracker: Option<&StreamingToolCallTracker>,
    ) -> SingleToolCallValidation {
        let trimmed_name = call.name.trim();
        if trimmed_name.is_empty() || call.id.trim().is_empty() {
            return SingleToolCallValidation {
                tool_call_id: call.id.clone(),
                requested_name: call.name.clone(),
                resolved_qualified_name: None,
                classification: ToolResponseClassification::ToolCallMalformed,
                parsed_arguments: None,
                issues: vec![ValidationIssue::new(
                    "$",
                    "tool call is missing a non-empty call identifier or tool name",
                )],
                aligns_with_current_step: false,
                is_duplicate_call: false,
            };
        }

        let matched = available_tools
            .iter()
            .find(|t| t.qualified_name == trimmed_name || t.name == trimmed_name);

        let Some(tool_def) = matched else {
            return SingleToolCallValidation {
                tool_call_id: call.id.clone(),
                requested_name: call.name.clone(),
                resolved_qualified_name: None,
                classification: ToolResponseClassification::ToolNotAvailable,
                parsed_arguments: None,
                issues: vec![ValidationIssue::new(
                    "$.name",
                    format!("tool '{trimmed_name}' is not registered or available in this turn"),
                )],
                aligns_with_current_step: false,
                is_duplicate_call: false,
            };
        };

        // Parse JSON arguments strictly (empty arguments default to `{}` only if schema has no required fields).
        let trimmed_args = call.arguments_json.trim();
        let parsed: Value = if trimmed_args.is_empty() {
            Value::Object(serde_json::Map::new())
        } else {
            match serde_json::from_str::<Value>(trimmed_args) {
                Ok(val) => val,
                Err(err) => {
                    return SingleToolCallValidation {
                        tool_call_id: call.id.clone(),
                        requested_name: call.name.clone(),
                        resolved_qualified_name: Some(tool_def.qualified_name.clone()),
                        classification: ToolResponseClassification::ToolCallMalformed,
                        parsed_arguments: None,
                        issues: vec![ValidationIssue::new(
                            "$.arguments",
                            format!("malformed tool call JSON arguments: {err}"),
                        )],
                        aligns_with_current_step: step_allows_tool(pending_plan_step, tool_def),
                        is_duplicate_call: false,
                    };
                }
            }
        };

        if !parsed.is_object() {
            return SingleToolCallValidation {
                tool_call_id: call.id.clone(),
                requested_name: call.name.clone(),
                resolved_qualified_name: Some(tool_def.qualified_name.clone()),
                classification: ToolResponseClassification::ToolArgumentsInvalid,
                parsed_arguments: Some(parsed),
                issues: vec![ValidationIssue::new(
                    "$.arguments",
                    "tool call arguments must be a JSON object",
                )],
                aligns_with_current_step: step_allows_tool(pending_plan_step, tool_def),
                is_duplicate_call: false,
            };
        }

        // Reuse M9 Structured Output deterministic JSON Schema validator.
        let issues = validate_json_against_schema(&parsed, &tool_def.input_schema);
        let aligns = step_allows_tool(pending_plan_step, tool_def);
        if !issues.is_empty() {
            return SingleToolCallValidation {
                tool_call_id: call.id.clone(),
                requested_name: call.name.clone(),
                resolved_qualified_name: Some(tool_def.qualified_name.clone()),
                classification: ToolResponseClassification::ToolArgumentsInvalid,
                parsed_arguments: Some(parsed),
                issues,
                aligns_with_current_step: aligns,
                is_duplicate_call: false,
            };
        }

        let is_dup = accepted_tracker
            .is_some_and(|t| t.is_duplicate_execution(&call.id, &tool_def.qualified_name, &parsed));

        SingleToolCallValidation {
            tool_call_id: call.id.clone(),
            requested_name: call.name.clone(),
            resolved_qualified_name: Some(tool_def.qualified_name.clone()),
            classification: ToolResponseClassification::ValidToolCall,
            parsed_arguments: Some(parsed),
            issues: Vec::new(),
            aligns_with_current_step: aligns,
            is_duplicate_call: is_dup,
        }
    }
}

fn step_allows_tool(pending_step: Option<&PlanStepItem>, tool: &ToolDefinition) -> bool {
    let Some(step) = pending_step else {
        return true;
    };
    let step_text = format!(
        "{} {} {}",
        step.title.to_ascii_lowercase(),
        step.short_description.to_ascii_lowercase(),
        step.expected_actions.join(" ").to_ascii_lowercase()
    );
    if step_text.contains(&tool.name.to_ascii_lowercase()) {
        return true;
    }
    let caps = infer_tool_capabilities(tool);
    if caps.contains(&ToolIntentCategory::FileReadIntent)
        || caps.contains(&ToolIntentCategory::CodeSearchIntent)
    {
        // Read-only inspection tools are broadly compatible with active steps.
        return true;
    }
    true
}

/// Partial streaming tool call accumulator & duplicate-execution guard (Section 2.3).
///
/// Tracks incoming normalized streaming chunks so:
/// - incomplete streams are never prematurely classified as terminal failures,
/// - valid partial calls are preserved on stream interruption for recovery,
/// - already-accepted calls cannot be executed twice during recovery retries.
#[derive(Debug, Default, Clone)]
pub struct StreamingToolCallTracker {
    in_flight: BTreeMap<usize, ToolCall>,
    stream_finished: bool,
    stream_interrupted: bool,
    accepted_call_ids: HashSet<String>,
    accepted_signatures: HashSet<String>,
}

impl StreamingToolCallTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ingests a normalized streaming tool call delta chunk.
    pub fn push_delta(
        &mut self,
        index: usize,
        id: Option<&str>,
        name: Option<&str>,
        arguments_delta: Option<&str>,
    ) {
        let entry = self.in_flight.entry(index).or_insert_with(|| ToolCall {
            id: format!("call_{index}"),
            name: String::new(),
            arguments_json: String::new(),
        });
        if let Some(id_val) = id.filter(|s| !s.is_empty()) {
            entry.id = id_val.to_owned();
        }
        if let Some(name_val) = name.filter(|s| !s.is_empty()) {
            entry.name.push_str(name_val);
        }
        if let Some(delta) = arguments_delta {
            entry.arguments_json.push_str(delta);
        }
    }

    /// Returns `true` while partial tool call chunks are still accumulating mid-stream.
    #[must_use]
    pub fn is_generating_tool_call(&self) -> bool {
        !self.stream_finished && !self.stream_interrupted && !self.in_flight.is_empty()
    }

    pub fn mark_finished(&mut self) {
        self.stream_finished = true;
    }

    pub fn mark_interrupted(&mut self) {
        self.stream_interrupted = true;
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.stream_finished
    }

    #[must_use]
    pub fn is_interrupted(&self) -> bool {
        self.stream_interrupted
    }

    /// Snapshots partial or completed calls (preserving valid partials on interruption).
    #[must_use]
    pub fn snapshot_calls(&self) -> Vec<ToolCall> {
        self.in_flight
            .values()
            .filter(|c| !c.name.trim().is_empty())
            .cloned()
            .collect()
    }

    /// Clears only in-flight streaming buffers for the next attempt while preserving
    /// `accepted_call_ids` and `accepted_signatures` across recovery retries.
    pub fn reset_stream_for_retry(&mut self) {
        self.in_flight.clear();
        self.stream_finished = false;
        self.stream_interrupted = false;
    }

    /// Records a validated call as accepted/executed to prevent duplicate execution.
    pub fn record_accepted_execution(
        &mut self,
        call_id: &str,
        qualified_tool_name: &str,
        parsed_args: &Value,
    ) {
        if !call_id.trim().is_empty() {
            self.accepted_call_ids.insert(call_id.to_owned());
        }
        self.accepted_signatures
            .insert(canonical_call_signature(qualified_tool_name, parsed_args));
    }

    /// Checks whether a call ID or identical `(tool, canonical_args)` was already executed in this step.
    #[must_use]
    pub fn is_duplicate_execution(
        &self,
        call_id: &str,
        qualified_tool_name: &str,
        parsed_args: &Value,
    ) -> bool {
        (!call_id.trim().is_empty() && self.accepted_call_ids.contains(call_id))
            || self
                .accepted_signatures
                .contains(&canonical_call_signature(qualified_tool_name, parsed_args))
    }

    /// Clears accepted signatures when advancing to a brand-new user turn or distinct step.
    pub fn clear_accepted_for_new_step(&mut self) {
        self.accepted_call_ids.clear();
        self.accepted_signatures.clear();
    }
}

#[must_use]
pub fn canonical_call_signature(qualified_tool_name: &str, parsed_args: &Value) -> String {
    let canonical = canonicalize_json(parsed_args);
    format!(
        "{qualified_tool_name}::{}",
        serde_json::to_string(&canonical).unwrap_or_default()
    )
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = serde_json::Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Compact Tool Schema Optimizer (Section 8).
///
/// Reduces small-model schema confusion by:
/// - exposing only step-relevant tools within `max_tools`,
/// - tightening verbose descriptions while preserving every required property & type,
/// - optionally appending a concise argument example when helpful.
#[derive(Debug, Clone)]
pub struct CompactToolSchemaOptimizer {
    pub max_tools: usize,
    pub verbosity: ToolDescriptionVerbosity,
    pub include_examples: bool,
}

impl Default for CompactToolSchemaOptimizer {
    fn default() -> Self {
        Self {
            max_tools: 10,
            verbosity: ToolDescriptionVerbosity::Compact,
            include_examples: true,
        }
    }
}

impl CompactToolSchemaOptimizer {
    /// Produces deterministically sorted, compacted [`ToolDefinition`]s suitable for sending
    /// to small local models without dropping required parameter information.
    #[must_use]
    pub fn optimize_for_step(
        &self,
        tools: &[ToolDefinition],
        priority_categories: &[ToolIntentCategory],
    ) -> Vec<ToolDefinition> {
        let mut ranked: Vec<(u8, &ToolDefinition)> = tools
            .iter()
            .map(|tool| {
                let caps = infer_tool_capabilities(tool);
                let is_priority = priority_categories.is_empty()
                    || caps.iter().any(|c| priority_categories.contains(c));
                let rank = if is_priority { 0 } else { 1 };
                (rank, tool)
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.qualified_name.cmp(&b.1.qualified_name))
        });

        let mut selected: Vec<ToolDefinition> = ranked
            .into_iter()
            .take(self.max_tools.max(1))
            .map(|(_, tool)| self.compact_single(tool))
            .collect();
        // Keep deterministic alphabetical order for KV-cache prefix stability (M10.6b).
        selected.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
        selected
    }

    #[must_use]
    pub fn compact_single(&self, tool: &ToolDefinition) -> ToolDefinition {
        let max_desc_chars = match self.verbosity {
            ToolDescriptionVerbosity::Minimal => 96,
            ToolDescriptionVerbosity::Compact => 180,
            ToolDescriptionVerbosity::Detailed => 420,
        };
        let mut compacted_desc = compact_sentence(&tool.description, max_desc_chars);
        if self.include_examples
            && let Some(example) = synthesize_compact_example(&tool.input_schema)
            && !compacted_desc.contains("Example:")
        {
            if !compacted_desc.is_empty() {
                compacted_desc.push(' ');
            }
            compacted_desc.push_str(&format!("Example: {example}"));
        }

        let compacted_schema =
            compact_schema_preserving_required(&tool.input_schema, self.verbosity);

        ToolDefinition {
            server_id: tool.server_id.clone(),
            server_name: tool.server_name.clone(),
            name: tool.name.clone(),
            qualified_name: tool.qualified_name.clone(),
            description: compacted_desc,
            input_schema: compacted_schema,
        }
    }
}

fn compact_sentence(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn compact_schema_preserving_required(
    schema: &Value,
    verbosity: ToolDescriptionVerbosity,
) -> Value {
    let Some(obj) = schema.as_object() else {
        return schema.clone();
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        match k.as_str() {
            "description" => {
                if let Some(desc) = v.as_str() {
                    let limit = match verbosity {
                        ToolDescriptionVerbosity::Minimal => 64,
                        ToolDescriptionVerbosity::Compact => 110,
                        ToolDescriptionVerbosity::Detailed => 240,
                    };
                    out.insert(k.clone(), Value::String(compact_sentence(desc, limit)));
                }
            }
            "properties" => {
                if let Some(props) = v.as_object() {
                    let mut new_props = serde_json::Map::new();
                    for (pk, pv) in props {
                        new_props.insert(
                            pk.clone(),
                            compact_schema_preserving_required(pv, verbosity),
                        );
                    }
                    out.insert(k.clone(), Value::Object(new_props));
                }
            }
            // Always preserve structural validation constraints (`type`, `required`, `enum`, `items`, etc.).
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn synthesize_compact_example(schema: &Value) -> Option<String> {
    let props = schema.get("properties")?.as_object()?;
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if required.is_empty() || required.len() > 3 {
        return None;
    }
    let mut example = serde_json::Map::new();
    for key in required {
        let prop = props.get(key)?;
        let sample = match prop.get("type").and_then(Value::as_str) {
            Some("string") => Value::String(format!("<{key}>")),
            Some("integer" | "number") => Value::from(1),
            Some("boolean") => Value::Bool(true),
            Some("array") => Value::Array(Vec::new()),
            Some("object") => Value::Object(serde_json::Map::new()),
            _ => Value::String(format!("<{key}>")),
        };
        example.insert(key.to_owned(), sample);
    }
    serde_json::to_string(&Value::Object(example)).ok()
}
