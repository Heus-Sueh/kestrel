//! Execution State & Recovery Observability Metrics + Deterministic Evaluation Harness
//! (Sections 11 & 13).
//!
//! Separates initial structural tool-call success from recovery-assisted success, tracks
//! false-positive rate and duplicate-execution rate, and supports controlled multi-strategy
//! comparison (`Baseline` vs `ToolFirstPrompting` vs `IntentDetection` vs `TargetedRecovery`
//! vs `ForcedToolChoice` vs `Combined`).

use serde::{Deserialize, Serialize};

use crate::domain::{ToolCall, ToolDefinition};
use crate::tool_reliability::contracts::{
    BackendToolCapabilities, ToolIntentCategory, ToolResponseClassification,
};
use crate::tool_reliability::intent_detector::{IntentDetectionContext, ToolIntentDetector};
use crate::tool_reliability::recovery::{
    RecoveryPolicy, ToolCallRecoveryController, ToolIntentMismatchDetector,
};
use crate::tool_reliability::validator::{StreamingToolCallTracker, StructuralToolCallValidator};

/// Aggregated reliability & recovery telemetry counters (Section 11.2).
///
/// Explicitly separates `initial_structural_successes` from `recovery_assisted_successes`
/// so recovery never masks underlying model weaknesses.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolReliabilityMetrics {
    pub total_tasks: u64,
    pub tool_required_turns: u64,
    pub non_tool_turns: u64,
    pub true_intent_detections: u64,
    pub false_positive_detections: u64,
    pub missing_tool_calls: u64,
    pub malformed_tool_calls: u64,
    pub invalid_tool_arguments: u64,
    pub initial_structural_successes: u64,
    pub recovery_attempts: u64,
    pub recovery_assisted_successes: u64,
    pub tool_executions_total: u64,
    pub tool_executions_succeeded: u64,
    pub duplicate_tool_executions: u64,
    pub tasks_completed: u64,
    pub total_extra_recovery_tokens: u64,
    pub total_recovery_latency_ms: u64,
}

impl ToolReliabilityMetrics {
    #[must_use]
    pub fn tool_intent_detection_rate(&self) -> f64 {
        ratio(self.true_intent_detections, self.missing_tool_calls)
    }

    #[must_use]
    pub fn false_positive_rate(&self) -> f64 {
        ratio(self.false_positive_detections, self.non_tool_turns)
    }

    #[must_use]
    pub fn missing_tool_call_rate(&self) -> f64 {
        ratio(self.missing_tool_calls, self.tool_required_turns)
    }

    #[must_use]
    pub fn malformed_tool_call_rate(&self) -> f64 {
        ratio(self.malformed_tool_calls, self.tool_required_turns)
    }

    #[must_use]
    pub fn tool_arguments_invalid_rate(&self) -> f64 {
        ratio(self.invalid_tool_arguments, self.tool_required_turns)
    }

    #[must_use]
    pub fn tool_call_recovery_rate(&self) -> f64 {
        ratio(self.recovery_assisted_successes, self.recovery_attempts)
    }

    #[must_use]
    pub fn tool_execution_success_rate(&self) -> f64 {
        ratio(self.tool_executions_succeeded, self.tool_executions_total)
    }

    #[must_use]
    pub fn recovery_attempts_per_task(&self) -> f64 {
        ratio(self.recovery_attempts, self.total_tasks)
    }

    #[must_use]
    pub fn extra_tokens_per_recovery(&self) -> f64 {
        ratio(self.total_extra_recovery_tokens, self.recovery_attempts)
    }

    #[must_use]
    pub fn avg_recovery_latency_ms(&self) -> f64 {
        ratio(self.total_recovery_latency_ms, self.recovery_attempts)
    }

    #[must_use]
    pub fn task_completion_rate(&self) -> f64 {
        ratio(self.tasks_completed, self.total_tasks)
    }

    #[must_use]
    pub fn duplicate_tool_execution_rate(&self) -> f64 {
        ratio(self.duplicate_tool_executions, self.tool_executions_total)
    }
}

fn ratio(num: u64, den: u64) -> f64 {
    if den == 0 {
        0.0
    } else {
        (num as f64) / (den as f64)
    }
}

/// Strategy modes compared in controlled deterministic evaluation (Section 13.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolReliabilityStrategy {
    Baseline,
    ToolFirstPrompting,
    IntentDetectionOnly,
    TargetedRecovery,
    ForcedToolChoice,
    Combined,
}

/// Deterministic offline evaluation case modeling realistic small-model behaviors.
#[derive(Debug, Clone)]
pub struct ToolReliabilityEvalCase {
    pub id: String,
    pub requires_tool: bool,
    pub expected_category: Option<ToolIntentCategory>,
    pub initial_response_text: String,
    pub initial_tool_calls: Vec<ToolCall>,
    /// Simulated response when Tool-First prompting is active.
    pub tool_first_calls: Option<Vec<ToolCall>>,
    /// Simulated response when Targeted Recovery prompt is sent.
    pub recovered_calls: Option<Vec<ToolCall>>,
    /// Simulated response when backend Forced Tool Choice is active.
    pub forced_choice_calls: Option<Vec<ToolCall>>,
}

/// Per-strategy report from [`compare_tool_reliability_strategies`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyEvaluationReport {
    pub strategy: ToolReliabilityStrategy,
    pub metrics: ToolReliabilityMetrics,
}

/// Runs deterministic controlled experiments comparing all strategies over the same dataset
/// without rewarding spurious or unauthorized tool calls (Section 13.2).
#[must_use]
pub fn compare_tool_reliability_strategies(
    cases: &[ToolReliabilityEvalCase],
    available_tools: &[ToolDefinition],
    backend_caps: BackendToolCapabilities,
) -> Vec<StrategyEvaluationReport> {
    let strategies = [
        ToolReliabilityStrategy::Baseline,
        ToolReliabilityStrategy::ToolFirstPrompting,
        ToolReliabilityStrategy::IntentDetectionOnly,
        ToolReliabilityStrategy::TargetedRecovery,
        ToolReliabilityStrategy::ForcedToolChoice,
        ToolReliabilityStrategy::Combined,
    ];
    let detector = ToolIntentDetector::default();

    strategies
        .into_iter()
        .map(|strategy| {
            let mut metrics = ToolReliabilityMetrics::default();
            for case in cases {
                metrics.total_tasks += 1;
                if case.requires_tool {
                    metrics.tool_required_turns += 1;
                } else {
                    metrics.non_tool_turns += 1;
                }

                let use_tool_first = matches!(
                    strategy,
                    ToolReliabilityStrategy::ToolFirstPrompting | ToolReliabilityStrategy::Combined
                );
                let use_detection = matches!(
                    strategy,
                    ToolReliabilityStrategy::IntentDetectionOnly
                        | ToolReliabilityStrategy::TargetedRecovery
                        | ToolReliabilityStrategy::ForcedToolChoice
                        | ToolReliabilityStrategy::Combined
                );
                let use_recovery = matches!(
                    strategy,
                    ToolReliabilityStrategy::TargetedRecovery
                        | ToolReliabilityStrategy::ForcedToolChoice
                        | ToolReliabilityStrategy::Combined
                );
                let use_forced = matches!(
                    strategy,
                    ToolReliabilityStrategy::ForcedToolChoice | ToolReliabilityStrategy::Combined
                );

                let calls = if use_tool_first {
                    case.tool_first_calls
                        .as_deref()
                        .unwrap_or(&case.initial_tool_calls)
                } else {
                    &case.initial_tool_calls
                };

                let mut tracker = StreamingToolCallTracker::new();
                let validation = StructuralToolCallValidator::validate_response(
                    calls,
                    &case.initial_response_text,
                    true,
                    available_tools,
                    None,
                    Some(&tracker),
                );

                match validation.overall_classification {
                    ToolResponseClassification::ValidToolCall => {
                        metrics.initial_structural_successes += 1;
                        metrics.tool_executions_total += validation.valid_call_count as u64;
                        if case.requires_tool {
                            metrics.tool_executions_succeeded += validation.valid_call_count as u64;
                            metrics.tasks_completed += 1;
                        }
                        continue;
                    }
                    ToolResponseClassification::ToolCallMalformed => {
                        metrics.malformed_tool_calls += 1;
                    }
                    ToolResponseClassification::ToolArgumentsInvalid => {
                        metrics.invalid_tool_arguments += 1;
                    }
                    ToolResponseClassification::ValidAssistantResponse => {
                        if case.requires_tool {
                            metrics.missing_tool_calls += 1;
                        } else {
                            // Genuine conversational turn — check for false positive intent detection.
                            if use_detection {
                                let intent = detector.detect(
                                    &case.initial_response_text,
                                    &IntentDetectionContext {
                                        available_tools,
                                        pending_plan_step: None,
                                        goal_contract: None,
                                        prior_tool_names: &[],
                                        already_emitted_tool_calls: false,
                                    },
                                );
                                if intent.as_ref().is_some_and(|i| !i.suppressed) {
                                    metrics.false_positive_detections += 1;
                                } else {
                                    metrics.tasks_completed += 1;
                                }
                            } else {
                                metrics.tasks_completed += 1;
                            }
                            continue;
                        }
                    }
                    _ => {}
                }

                if !use_detection {
                    continue;
                }

                let intent = detector.detect(
                    &case.initial_response_text,
                    &IntentDetectionContext {
                        available_tools,
                        pending_plan_step: None,
                        goal_contract: None,
                        prior_tool_names: &[],
                        already_emitted_tool_calls: !calls.is_empty(),
                    },
                );
                if case.requires_tool && intent.as_ref().is_some_and(|i| !i.suppressed) {
                    metrics.true_intent_detections += 1;
                }

                if !use_recovery {
                    continue;
                }

                let mismatch = ToolIntentMismatchDetector::detect(
                    &validation,
                    intent.as_ref(),
                    available_tools,
                    None,
                    None,
                    !available_tools.is_empty(),
                );
                let Some(mismatch) = mismatch else {
                    continue;
                };

                let mut controller = ToolCallRecoveryController::new(RecoveryPolicy {
                    allow_forced_tool_choice: use_forced,
                    ..RecoveryPolicy::default()
                });
                let Ok(directive) =
                    controller.plan_recovery(&mismatch, available_tools, backend_caps, false)
                else {
                    continue;
                };

                metrics.recovery_attempts += 1;
                metrics.total_extra_recovery_tokens +=
                    (directive.recovery_prompt.len() / 4).max(1) as u64;
                metrics.total_recovery_latency_ms += 120;

                let retry_calls = if directive.tool_choice.is_some() {
                    case.forced_choice_calls
                        .as_deref()
                        .or(case.recovered_calls.as_deref())
                } else {
                    case.recovered_calls.as_deref()
                };

                if let Some(recovered) = retry_calls {
                    let retry_val = StructuralToolCallValidator::validate_response(
                        recovered,
                        "",
                        true,
                        available_tools,
                        None,
                        Some(&tracker),
                    );
                    if retry_val.overall_classification == ToolResponseClassification::ValidToolCall
                    {
                        for c in &retry_val.calls {
                            if let (Some(qname), Some(args)) = (
                                c.resolved_qualified_name.as_deref(),
                                c.parsed_arguments.as_ref(),
                            ) {
                                if tracker.is_duplicate_execution(&c.tool_call_id, qname, args) {
                                    metrics.duplicate_tool_executions += 1;
                                } else {
                                    tracker.record_accepted_execution(&c.tool_call_id, qname, args);
                                }
                            }
                        }
                        metrics.recovery_assisted_successes += 1;
                        metrics.tool_executions_total += retry_val.valid_call_count as u64;
                        metrics.tool_executions_succeeded += retry_val.valid_call_count as u64;
                        metrics.tasks_completed += 1;
                    }
                }
            }
            StrategyEvaluationReport { strategy, metrics }
        })
        .collect()
}
