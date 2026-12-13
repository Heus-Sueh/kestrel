//! Tool Intent & Execution Mismatch Detector, Targeted Tool Call Recovery Controller,
//! Trusted Recovery Prompt Builder, and Recovery Loop Detector (Sections 3, 5, 6 & 7).
//!
//! Security invariants:
//! - Tool names, descriptions, and argument schemas ALWAYS come from trusted `ToolRegistry`
//!   definitions — never from untrusted model-generated text.
//! - Recovery NEVER grants permission or bypasses `PolicyGate` / user approval.
//! - Bounded retries (default max 2 per execution step), per-category budgets, duplicate-prompt
//!   suppression, and cancellation checks guarantee deterministic termination.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::{ResponseFormat, ToolDefinition};
use crate::goal_integrity::{GoalContract, GoalContractId};
use crate::plan_mode::PlanStepItem;
use crate::structured::ValidationIssue;
use crate::tool_reliability::contracts::{
    BackendToolCapabilities, ToolChoiceMode, ToolIntentCategory, ToolReliabilityEvent,
    ToolResponseClassification, default_category_retry_budgets, matching_tools_for_category,
};
use crate::tool_reliability::intent_detector::ToolIntentDetection;
use crate::tool_reliability::validator::ToolCallValidationReport;

/// Structured mismatch record produced when the assistant response diverges from the
/// active execution state (Section 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolIntentMismatchRecord {
    pub expected_action: String,
    pub intent_category: ToolIntentCategory,
    pub candidate_capabilities: Vec<String>,
    pub candidate_tools: Vec<String>,
    pub detection_signals: Vec<String>,
    pub confidence: f32,
    pub plan_step_id: Option<String>,
    pub goal_contract_id: Option<GoalContractId>,
    pub response_classification: ToolResponseClassification,
    pub recovery_eligible: bool,
    pub strategy: RecoveryStrategyKind,
    pub validation_issues: Vec<ValidationIssue>,
}

/// Supported targeted recovery strategies (Section 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStrategyKind {
    /// Assistant announced an action without emitting any structural tool call.
    MissingToolCall,
    /// Structural tool call JSON was syntactically malformed or truncated.
    MalformedToolCall,
    /// Tool call JSON parsed, but violated the registered schema or required arguments.
    InvalidArguments,
    /// Stream was interrupted mid-generation; resume only if backend supports safe continuation.
    IncompleteGeneration,
    /// Model requested or announced a tool that is not registered/available; do not blind-retry.
    UnavailableTool,
}

impl RecoveryStrategyKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MissingToolCall => "missing_tool_call",
            Self::MalformedToolCall => "malformed_tool_call",
            Self::InvalidArguments => "invalid_arguments",
            Self::IncompleteGeneration => "incomplete_generation",
            Self::UnavailableTool => "unavailable_tool",
        }
    }
}

/// Deterministic Tool Intent & Execution Mismatch Detector (Section 3).
///
/// Uses Kestrel's existing `PlanStep` and `GoalContract` state rather than creating any
/// competing planning authority.
#[derive(Debug, Default, Clone)]
pub struct ToolIntentMismatchDetector;

impl ToolIntentMismatchDetector {
    #[must_use]
    pub fn detect(
        validation: &ToolCallValidationReport,
        intent: Option<&ToolIntentDetection>,
        available_tools: &[ToolDefinition],
        pending_plan_step: Option<&PlanStepItem>,
        goal_contract: Option<&GoalContract>,
        has_active_tool_context: bool,
    ) -> Option<ToolIntentMismatchRecord> {
        // Case A: Structural call emitted, but failed structural/schema/availability validation.
        if validation.has_invalid_calls() {
            let first_bad = validation
                .calls
                .iter()
                .find(|c| !c.is_valid() && !c.is_duplicate_call)?;
            let (strategy, recovery_eligible) = match first_bad.classification {
                ToolResponseClassification::ToolCallMalformed => {
                    (RecoveryStrategyKind::MalformedToolCall, true)
                }
                ToolResponseClassification::ToolArgumentsInvalid => {
                    (RecoveryStrategyKind::InvalidArguments, true)
                }
                ToolResponseClassification::ToolNotAvailable => {
                    // Section 5.3: Do NOT repeatedly request an unavailable tool.
                    (RecoveryStrategyKind::UnavailableTool, false)
                }
                _ => (RecoveryStrategyKind::MalformedToolCall, false),
            };
            let candidate_tools = first_bad
                .resolved_qualified_name
                .clone()
                .map(|n| vec![n])
                .unwrap_or_default();
            return Some(ToolIntentMismatchRecord {
                expected_action: pending_plan_step
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| {
                        format!("Valid structural call to '{}'", first_bad.requested_name)
                    }),
                intent_category: ToolIntentCategory::GenericToolIntent,
                candidate_capabilities: vec!["tool_execution".to_owned()],
                candidate_tools,
                detection_signals: vec![format!("validator:{}", first_bad.classification.as_str())],
                confidence: 1.0,
                plan_step_id: pending_plan_step.map(|s| s.id.clone()),
                goal_contract_id: goal_contract.map(|g| g.id.clone()),
                response_classification: first_bad.classification,
                recovery_eligible,
                strategy,
                validation_issues: first_bad.issues.clone(),
            });
        }

        // Case B: Incomplete / interrupted generation without a valid completed response.
        if validation.overall_classification == ToolResponseClassification::IncompleteGeneration {
            let candidates: Vec<String> = available_tools
                .iter()
                .take(4)
                .map(|t| t.qualified_name.clone())
                .collect();
            return Some(ToolIntentMismatchRecord {
                expected_action: pending_plan_step
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| {
                        "Complete interrupted tool or response generation".to_owned()
                    }),
                intent_category: intent
                    .map(|i| i.category)
                    .unwrap_or(ToolIntentCategory::GenericToolIntent),
                candidate_capabilities: vec!["tool_execution".to_owned()],
                candidate_tools: candidates,
                detection_signals: vec!["stream:incomplete_generation".to_owned()],
                confidence: 0.90,
                plan_step_id: pending_plan_step.map(|s| s.id.clone()),
                goal_contract_id: goal_contract.map(|g| g.id.clone()),
                response_classification: ToolResponseClassification::IncompleteGeneration,
                recovery_eligible: true,
                strategy: RecoveryStrategyKind::IncompleteGeneration,
                validation_issues: Vec::new(),
            });
        }

        // Case C: No structural tool call emitted, but model announced an imminent tool action.
        let det = intent?;
        if det.suppressed {
            return None;
        }
        if available_tools.is_empty() || !has_active_tool_context {
            return None;
        }

        let matched_tools = matching_tools_for_category(det.category, available_tools);
        if matched_tools.is_empty() {
            // Announced an action for which no compatible tool is registered -> UnavailableTool (non-retryable).
            return Some(ToolIntentMismatchRecord {
                expected_action: pending_plan_step
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| format!("Execute {}", det.category.as_str())),
                intent_category: det.category,
                candidate_capabilities: det
                    .category
                    .candidate_capabilities()
                    .iter()
                    .map(|c| (*c).to_owned())
                    .collect(),
                candidate_tools: Vec::new(),
                detection_signals: det.signals.clone(),
                confidence: det.confidence,
                plan_step_id: pending_plan_step.map(|s| s.id.clone()),
                goal_contract_id: goal_contract.map(|g| g.id.clone()),
                response_classification: ToolResponseClassification::ToolNotAvailable,
                recovery_eligible: false,
                strategy: RecoveryStrategyKind::UnavailableTool,
                validation_issues: Vec::new(),
            });
        }

        let candidate_tools: Vec<String> = matched_tools
            .iter()
            .map(|t| t.qualified_name.clone())
            .collect();
        let expected_action = pending_plan_step
            .map(|s| s.title.clone())
            .unwrap_or_else(|| format!("Invoke {} tool", det.category.as_str()));

        Some(ToolIntentMismatchRecord {
            expected_action,
            intent_category: det.category,
            candidate_capabilities: det
                .category
                .candidate_capabilities()
                .iter()
                .map(|c| (*c).to_owned())
                .collect(),
            candidate_tools,
            detection_signals: det.signals.clone(),
            confidence: det.confidence,
            plan_step_id: pending_plan_step.map(|s| s.id.clone()),
            goal_contract_id: goal_contract.map(|g| g.id.clone()),
            response_classification: ToolResponseClassification::ToolCallMissing,
            recovery_eligible: true,
            strategy: RecoveryStrategyKind::MissingToolCall,
            validation_issues: Vec::new(),
        })
    }
}

/// Configurable retry limits and guardrails for [`ToolCallRecoveryController`] (Section 5.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPolicy {
    pub max_attempts_per_step: u8,
    pub per_category_budgets: BTreeMap<ToolIntentCategory, u8>,
    pub allow_forced_tool_choice: bool,
    pub allow_grammar_constraints: bool,
    pub recovery_timeout_ms: u64,
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self {
            max_attempts_per_step: 2,
            per_category_budgets: default_category_retry_budgets(),
            allow_forced_tool_choice: true,
            allow_grammar_constraints: true,
            recovery_timeout_ms: 45_000,
        }
    }
}

/// Actionable recovery plan returned by [`ToolCallRecoveryController::plan_recovery`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecoveryDirective {
    pub attempt: u8,
    pub max_attempts: u8,
    pub strategy: RecoveryStrategyKind,
    pub recovery_prompt: String,
    pub target_tool: Option<String>,
    pub tool_choice: Option<ToolChoiceMode>,
    pub response_format_hint: Option<ResponseFormat>,
    pub use_safe_continuation: bool,
}

/// Reason a recovery attempt was refused by the bounded controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryDeclinedReason {
    Cancelled,
    NotEligible {
        strategy: RecoveryStrategyKind,
    },
    StepBudgetExhausted {
        attempts: u8,
        max_attempts: u8,
    },
    CategoryBudgetExhausted {
        category: ToolIntentCategory,
        limit: u8,
    },
    DuplicateRecoveryPromptDetected,
    RecoveryLoopDetected,
}

/// Stateful bounded recovery controller preventing infinite loops, duplicate prompts,
/// and unavailable-tool thrashing (Section 5.4).
#[derive(Debug, Clone)]
pub struct ToolCallRecoveryController {
    policy: RecoveryPolicy,
    step_attempts: u8,
    category_attempts: BTreeMap<ToolIntentCategory, u8>,
    seen_prompt_fingerprints: HashSet<u64>,
    last_failure_signature: Option<String>,
    consecutive_same_failures: u8,
    events: Vec<ToolReliabilityEvent>,
}

impl Default for ToolCallRecoveryController {
    fn default() -> Self {
        Self::new(RecoveryPolicy::default())
    }
}

impl ToolCallRecoveryController {
    #[must_use]
    pub fn new(policy: RecoveryPolicy) -> Self {
        Self {
            policy,
            step_attempts: 0,
            category_attempts: BTreeMap::new(),
            seen_prompt_fingerprints: HashSet::new(),
            last_failure_signature: None,
            consecutive_same_failures: 0,
            events: Vec::new(),
        }
    }

    /// Resets per-step attempt counters when execution advances to a new step or tool round.
    pub fn reset_for_new_step(&mut self) {
        self.step_attempts = 0;
        self.seen_prompt_fingerprints.clear();
        self.last_failure_signature = None;
        self.consecutive_same_failures = 0;
    }

    #[must_use]
    pub fn attempts_used(&self) -> u8 {
        self.step_attempts
    }

    #[must_use]
    pub fn events(&self) -> &[ToolReliabilityEvent] {
        &self.events
    }

    pub fn push_event(&mut self, event: ToolReliabilityEvent) {
        self.events.push(event);
    }

    /// Evaluates a [`ToolIntentMismatchRecord`] and returns either a bounded [`RecoveryDirective`]
    /// constructed strictly from trusted `available_tools` schemas or a [`RecoveryDeclinedReason`].
    pub fn plan_recovery(
        &mut self,
        mismatch: &ToolIntentMismatchRecord,
        available_tools: &[ToolDefinition],
        backend_caps: BackendToolCapabilities,
        cancelled: bool,
    ) -> Result<RecoveryDirective, RecoveryDeclinedReason> {
        if cancelled {
            return Err(RecoveryDeclinedReason::Cancelled);
        }

        self.events
            .push(ToolReliabilityEvent::ToolIntentMismatchDetected {
                category: mismatch.intent_category,
                classification: mismatch.response_classification,
                confidence: mismatch.confidence,
                recovery_eligible: mismatch.recovery_eligible,
                goal_contract_id: mismatch.goal_contract_id.clone(),
            });

        if !mismatch.recovery_eligible || mismatch.strategy == RecoveryStrategyKind::UnavailableTool
        {
            return Err(RecoveryDeclinedReason::NotEligible {
                strategy: mismatch.strategy,
            });
        }

        if self.step_attempts >= self.policy.max_attempts_per_step {
            return Err(RecoveryDeclinedReason::StepBudgetExhausted {
                attempts: self.step_attempts,
                max_attempts: self.policy.max_attempts_per_step,
            });
        }

        let cat_limit = self
            .policy
            .per_category_budgets
            .get(&mismatch.intent_category)
            .copied()
            .unwrap_or(self.policy.max_attempts_per_step);
        let cat_used = self
            .category_attempts
            .get(&mismatch.intent_category)
            .copied()
            .unwrap_or(0);
        if cat_used >= cat_limit {
            return Err(RecoveryDeclinedReason::CategoryBudgetExhausted {
                category: mismatch.intent_category,
                limit: cat_limit,
            });
        }

        let failure_sig = format!(
            "{:?}::{:?}::{}",
            mismatch.strategy,
            mismatch.candidate_tools.first(),
            mismatch
                .validation_issues
                .first()
                .map(|i| i.message.as_str())
                .unwrap_or("")
        );
        if self.last_failure_signature.as_deref() == Some(failure_sig.as_str()) {
            self.consecutive_same_failures = self.consecutive_same_failures.saturating_add(1);
            if self.consecutive_same_failures >= 2 {
                return Err(RecoveryDeclinedReason::RecoveryLoopDetected);
            }
        } else {
            self.last_failure_signature = Some(failure_sig);
            self.consecutive_same_failures = 0;
        }

        // Resolve trusted ToolDefinition(s) strictly from ToolRegistry (`available_tools`).
        let trusted_tools: Vec<&ToolDefinition> = mismatch
            .candidate_tools
            .iter()
            .filter_map(|name| {
                available_tools
                    .iter()
                    .find(|t| t.qualified_name == *name || t.name == *name)
            })
            .collect();

        let next_attempt = self.step_attempts + 1;
        let prompt = build_trusted_recovery_prompt(
            mismatch,
            &trusted_tools,
            next_attempt,
            backend_caps.supports_safe_continuation,
        );
        let prompt_fp = fnv1a_64(prompt.as_bytes());
        if !self.seen_prompt_fingerprints.insert(prompt_fp) {
            return Err(RecoveryDeclinedReason::DuplicateRecoveryPromptDetected);
        }

        // Determine backend-aware forced tool choice (Section 6) when appropriate.
        let target_tool =
            (trusted_tools.len() == 1).then(|| trusted_tools[0].qualified_name.clone());
        let tool_choice = select_backend_tool_choice(
            mismatch.strategy,
            &trusted_tools,
            backend_caps,
            self.policy.allow_forced_tool_choice,
        );

        // Optional grammar/schema constraint hint only when backend supports it AND native
        // function calling is NOT conflated with JSON-only text output (Section 7).
        let response_format_hint = None;

        self.step_attempts = next_attempt;
        *self
            .category_attempts
            .entry(mismatch.intent_category)
            .or_insert(0) += 1;

        self.events.push(ToolReliabilityEvent::ToolRecoveryStarted {
            attempt: next_attempt,
            max_attempts: self.policy.max_attempts_per_step,
            strategy: mismatch.strategy.as_str().to_owned(),
            target_tool: target_tool.clone(),
            used_forced_tool_choice: tool_choice.is_some(),
        });

        Ok(RecoveryDirective {
            attempt: next_attempt,
            max_attempts: self.policy.max_attempts_per_step,
            strategy: mismatch.strategy,
            recovery_prompt: prompt,
            target_tool,
            tool_choice,
            response_format_hint,
            use_safe_continuation: mismatch.strategy == RecoveryStrategyKind::IncompleteGeneration
                && backend_caps.supports_safe_continuation,
        })
    }

    pub fn record_recovery_outcome(
        &mut self,
        attempt: u8,
        succeeded: bool,
        recovered_tool_count: usize,
        latency_ms: u64,
        extra_prompt_tokens: usize,
        failure_reason: Option<String>,
    ) {
        if succeeded {
            self.events
                .push(ToolReliabilityEvent::ToolRecoverySucceeded {
                    attempt,
                    recovered_tool_count,
                    latency_ms,
                    extra_prompt_tokens,
                });
        } else {
            self.events.push(ToolReliabilityEvent::ToolRecoveryFailed {
                attempt,
                reason: failure_reason
                    .unwrap_or_else(|| "recovery_did_not_produce_valid_call".to_owned()),
                latency_ms,
            });
        }
    }
}

/// Selects a backend-compatible [`ToolChoiceMode`] without assuming uniform provider support
/// (Section 6). Returns `None` when unsupported or unsafe, falling back to normal selection.
#[must_use]
pub fn select_backend_tool_choice(
    strategy: RecoveryStrategyKind,
    trusted_tools: &[&ToolDefinition],
    backend_caps: BackendToolCapabilities,
    allow_forced: bool,
) -> Option<ToolChoiceMode> {
    if !allow_forced || trusted_tools.is_empty() {
        return None;
    }
    if matches!(
        strategy,
        RecoveryStrategyKind::UnavailableTool | RecoveryStrategyKind::IncompleteGeneration
    ) {
        return None;
    }
    if trusted_tools.len() == 1 {
        let named = ToolChoiceMode::Named {
            tool_name: trusted_tools[0].qualified_name.clone(),
        };
        if backend_caps.tool_choice.supports(&named) {
            return Some(named);
        }
    }
    if backend_caps.tool_choice.supports(&ToolChoiceMode::Required) {
        return Some(ToolChoiceMode::Required);
    }
    None
}

/// Builds a compact, schema-grounded recovery prompt strictly from trusted `ToolRegistry`
/// definitions (Section 5.2). Never copies untrusted model prose into schema definitions.
#[must_use]
pub fn build_trusted_recovery_prompt(
    mismatch: &ToolIntentMismatchRecord,
    trusted_tools: &[&ToolDefinition],
    attempt: u8,
    supports_safe_continuation: bool,
) -> String {
    let mut lines = Vec::new();
    match mismatch.strategy {
        RecoveryStrategyKind::MissingToolCall => {
            lines.push(
                "Your previous response indicated that you intended to use a tool, but no structural tool call was emitted."
                    .to_owned(),
            );
            lines.push(format!(
                "Current execution requirement: {}.",
                mismatch.expected_action
            ));
        }
        RecoveryStrategyKind::MalformedToolCall => {
            lines.push(
                "Your previous structural tool call had malformed or truncated JSON arguments."
                    .to_owned(),
            );
            if !mismatch.validation_issues.is_empty() {
                let summary: Vec<String> = mismatch
                    .validation_issues
                    .iter()
                    .take(3)
                    .map(|i| format!("{}: {}", i.path, i.message))
                    .collect();
                lines.push(format!("Structural error(s): {}", summary.join("; ")));
            }
            lines.push(
                "Emit a single valid structural tool call with properly escaped JSON strings. Split large file content into smaller edits if needed."
                    .to_owned(),
            );
        }
        RecoveryStrategyKind::InvalidArguments => {
            lines.push(
                "Your previous tool call arguments did not match the registered tool schema."
                    .to_owned(),
            );
            if !mismatch.validation_issues.is_empty() {
                let summary: Vec<String> = mismatch
                    .validation_issues
                    .iter()
                    .take(4)
                    .map(|i| format!("{}: {}", i.path, i.message))
                    .collect();
                lines.push(format!("Validation error(s): {}", summary.join("; ")));
            }
        }
        RecoveryStrategyKind::IncompleteGeneration => {
            if supports_safe_continuation {
                lines.push(
                    "Your previous generation was interrupted before completion. Safely continue and emit the complete structural tool call or final answer."
                        .to_owned(),
                );
            } else {
                lines.push(
                    "Your previous generation was interrupted before completion. Regenerate a clean, complete structural tool call or final answer."
                        .to_owned(),
                );
            }
        }
        RecoveryStrategyKind::UnavailableTool => {
            lines.push(
                "The requested tool is not available in this session. Do not request it again; use only currently registered tools or clearly report the limitation."
                    .to_owned(),
            );
        }
    }

    if !trusted_tools.is_empty() {
        if trusted_tools.len() == 1 {
            let tool = trusted_tools[0];
            lines.push(format!("Available tool:\n{}", tool.qualified_name));
            let schema_str =
                serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".to_owned());
            lines.push(format!("Required argument schema:\n{schema_str}"));
        } else {
            lines.push("Available tools:".to_owned());
            for tool in trusted_tools.iter().take(4) {
                let schema_str =
                    serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".to_owned());
                lines.push(format!("- {}: {}", tool.qualified_name, schema_str));
            }
        }
    }

    if attempt > 1 {
        lines.push(format!(
            "Recovery attempt {attempt}: emit ONLY the valid structural tool call now, or give the complete final answer if no tool is needed."
        ));
    } else {
        lines.push(
            "Emit the appropriate structural tool call now. Do not describe the action in natural language. Do not fabricate tool results."
                .to_owned(),
        );
    }

    lines.join("\n\n")
}

/// Builds a JSON-Schema [`ResponseFormat`] for constrained tool-argument synthesis when
/// a backend explicitly supports JSON Schema constrained decoding (Section 7).
///
/// NOTE: Never conflates JSON-only text output with native function calling; callers must
/// only apply this when using a structured-argument repair step, NOT on native tool streams.
#[must_use]
pub fn constrained_argument_format_for_tool(
    tool: &ToolDefinition,
    backend_caps: BackendToolCapabilities,
) -> Option<ResponseFormat> {
    if !backend_caps.supports_json_schema_constraints {
        return None;
    }
    let obj = tool.input_schema.as_object()?;
    if obj.get("type").and_then(serde_json::Value::as_str) != Some("object") {
        return None;
    }
    Some(ResponseFormat::JsonSchema {
        name: format!("tool_args_{}", sanitize_schema_name(&tool.name)),
        description: Some(format!("Valid arguments for tool {}", tool.qualified_name)),
        schema: tool.input_schema.clone(),
        strict: true,
    })
}

fn sanitize_schema_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "tool".to_owned()
    } else {
        out
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
