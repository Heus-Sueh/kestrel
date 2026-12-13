//! Finite Decision Candidate Generation, Policy-Aware Filtering, Confidence Calibration,
//! and Mandatory Decision Validation (Sections 7 & 8).
//!
//! Security invariant: Decision Models ONLY rank or classify candidates produced here.
//! Unauthorized, unavailable, or Goal-Contract-incompatible operations are filtered out
//! before evaluation AND re-validated after model selection.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::decision::context::DecisionContext;
use crate::decision::contracts::{
    AbortReason, ClarificationReason, Decision, DecisionCandidate, DecisionCandidateId,
    DecisionModelArchitecture, DecisionPriorityTier, DecisionReasonCode, DecisionRecommendation,
    ModelProfileId, ReplanReason, RetrievalQuery, RetrievalScope, ToolCapability, VerificationType,
};
use crate::domain::{ToolDefinition, ToolSafetyClass};
use crate::goal_integrity::{GoalContract, InstructionAuthority, PolicyGate, ToolGateRequest};
use crate::small_model::FailureCategory;
use crate::tool_reliability::{ToolIntentCategory, ToolResponseClassification};

/// Generates a finite, deterministic, policy-compatible set of [`DecisionCandidate`]s
/// from authoritative execution state and registered `ToolRegistry` tools (Section 7).
///
/// Subagents automatically receive ONLY their attenuated `available_tools` and attenuated
/// `goal_contract` so isolation boundaries can never be widened.
#[must_use]
pub fn generate_decision_candidates(
    ctx: &DecisionContext,
    available_tools: &[ToolDefinition],
    goal_contract: Option<&GoalContract>,
    safety_classifier: &(dyn Fn(&ToolDefinition) -> ToolSafetyClass + Sync),
    escalation_profile_id: Option<&str>,
) -> Vec<DecisionCandidate> {
    let mut candidates = Vec::new();

    // Helper verifying a capability is actually registered AND permitted by PolicyGate.
    let tool_permitted = |tool: &ToolDefinition| -> bool {
        let safety = safety_classifier(tool);
        let empty_args = json!({});
        let gate = PolicyGate::evaluate(
            goal_contract,
            &ToolGateRequest {
                tool_name: &tool.name,
                qualified_name: &tool.qualified_name,
                safety_class: safety,
                arguments: &empty_args,
                source_authority: InstructionAuthority::User,
            },
        );
        gate.is_allowed()
    };

    // 1. Recovery candidate for missing / malformed / invalid tool calls (bounded by retry budget).
    if ctx.recovery_attempts_used < ctx.recovery_budget_max {
        if let Some(intent_cat) = ctx.last_model_response.detected_intent_category {
            let matching: Vec<&ToolDefinition> = available_tools
                .iter()
                .filter(|t| {
                    ctx.available_capabilities.iter().any(|c| {
                        c.category == intent_cat
                            && c.qualified_tool_name.as_deref() == Some(t.qualified_name.as_str())
                    })
                })
                .filter(|t| tool_permitted(t))
                .collect();
            if let Some(primary) = matching.first() {
                candidates.push(DecisionCandidate {
                    id: DecisionCandidateId::new(format!(
                        "recover_tool:{}",
                        primary.qualified_name
                    )),
                    decision: Decision::RecoverToolCall {
                        capability: ToolCapability::with_tool(
                            intent_cat,
                            primary.qualified_name.clone(),
                        ),
                    },
                    label: format!("Recover tool call ({})", primary.name),
                    rationale:
                        "Model announced an action without emitting a valid structural call."
                            .to_owned(),
                    priority_tier: DecisionPriorityTier::DecisionModelRecommendation,
                    requires_approval: safety_classifier(primary) != ToolSafetyClass::ReadOnly,
                    estimated_cost_units: 2,
                    model_description: format!(
                        "recover_tool_call: emit valid structural call to registered tool {} ({})",
                        primary.qualified_name, primary.description
                    ),
                });
            }
        } else if matches!(
            ctx.last_model_response.classification,
            Some(
                ToolResponseClassification::ToolCallMalformed
                    | ToolResponseClassification::ToolArgumentsInvalid
            )
        ) {
            candidates.push(DecisionCandidate {
                id: DecisionCandidateId::new("recover_tool:schema_repair"),
                decision: Decision::RecoverToolCall {
                    capability: ToolCapability::for_category(ToolIntentCategory::GenericToolIntent),
                },
                label: "Repair malformed tool arguments".to_owned(),
                rationale: "Emitted tool call failed JSON or schema validation.".to_owned(),
                priority_tier: DecisionPriorityTier::DecisionModelRecommendation,
                requires_approval: false,
                estimated_cost_units: 2,
                model_description:
                    "recover_tool_call: repair malformed JSON or schema validation errors in tool arguments"
                        .to_owned(),
            });
        }
    }

    // 2. Registered & permitted tool invocation candidates (bounded to avoid overwhelming small models).
    for cap in ctx.available_capabilities.iter().take(6) {
        let Some(ref qname) = cap.qualified_tool_name else {
            continue;
        };
        let Some(tool) = available_tools.iter().find(|t| &t.qualified_name == qname) else {
            continue;
        };
        if !tool_permitted(tool) {
            continue;
        }
        let safety = safety_classifier(tool);
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new(format!("invoke_tool:{qname}")),
            decision: Decision::InvokeTool {
                capability: cap.clone(),
            },
            label: format!("Invoke {}", tool.name),
            rationale: format!("Execute registered {} capability.", cap.category.as_str()),
            priority_tier: DecisionPriorityTier::DecisionModelRecommendation,
            requires_approval: safety != ToolSafetyClass::ReadOnly,
            estimated_cost_units: if safety == ToolSafetyClass::ReadOnly {
                1
            } else {
                3
            },
            model_description: format!(
                "invoke_tool {}: {} (category={})",
                tool.qualified_name,
                tool.description,
                cap.category.as_str()
            ),
        });
    }

    // 3. Context management candidates (only when relevant).
    if ctx.context_status.overflow_detected || ctx.context_status.compaction_recommended {
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new("compact_context"),
            decision: Decision::CompactContext,
            label: "Compact context".to_owned(),
            rationale:
                "Context utilization is high; compress while keeping Goal Contract anchored."
                    .to_owned(),
            priority_tier: DecisionPriorityTier::ExecutionIntegrityAndResourceSafety,
            requires_approval: false,
            estimated_cost_units: 1,
            model_description:
                "compact_context: compress conversation context while preserving Goal Contract"
                    .to_owned(),
        });
    }
    if ctx.has_project_knowledge || ctx.has_archived_history {
        let scope = if ctx.has_project_knowledge {
            RetrievalScope::HybridSearch
        } else {
            RetrievalScope::ConversationHistory
        };
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new("retrieve_context"),
            decision: Decision::RetrieveContext {
                query: RetrievalQuery {
                    scope,
                    query: ctx
                        .current_step
                        .as_ref()
                        .map(|s| s.title.clone())
                        .or_else(|| ctx.goal_status.objective_excerpt.clone())
                        .unwrap_or_else(|| "relevant context".to_owned()),
                    max_items: 4,
                },
            },
            label: "Retrieve relevant context".to_owned(),
            rationale:
                "Fetch selective project or historical evidence instead of expanding full history."
                    .to_owned(),
            priority_tier: DecisionPriorityTier::OptionalOptimizationPreference,
            requires_approval: false,
            estimated_cost_units: 1,
            model_description:
                "retrieve_context: selectively retrieve relevant project files or prior history"
                    .to_owned(),
        });
    }

    // 4. Verification candidates when evidence is missing or tests are required.
    if !ctx.verification_status.all_criteria_verified
        || (ctx.verification_status.requires_tests && !ctx.verification_status.tests_executed)
    {
        let vtype =
            if ctx.verification_status.requires_tests && !ctx.verification_status.tests_executed {
                VerificationType::RunTests
            } else {
                VerificationType::CheckCompletionCriteria
            };
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new(format!("verify:{vtype:?}").to_ascii_lowercase()),
            decision: Decision::Verify {
                verification_type: vtype,
            },
            label: "Verify execution evidence".to_owned(),
            rationale: "Confirm completion criteria with independent evidence before finishing."
                .to_owned(),
            priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
            requires_approval: false,
            estimated_cost_units: 2,
            model_description: format!(
                "verify: run independent verification ({vtype:?}) before completing the task"
            ),
        });
    }

    // 5. Replan candidate when a tool is unavailable, step blocked, or repeated failures occur.
    if ctx.last_model_response.unavailable_tool_requested.is_some()
        || ctx.repeated_failure_count >= 2
        || ctx
            .current_step
            .as_ref()
            .is_some_and(|s| s.blocked_by_dependencies)
    {
        let reason = if ctx.last_model_response.unavailable_tool_requested.is_some() {
            ReplanReason::ToolUnavailable
        } else if ctx
            .current_step
            .as_ref()
            .is_some_and(|s| s.blocked_by_dependencies)
        {
            ReplanReason::BlockedDependency
        } else {
            ReplanReason::RepeatedStepFailure
        };
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new("replan"),
            decision: Decision::Replan { reason },
            label: "Replan remaining steps".to_owned(),
            rationale: "Adjust plan around unavailable tools, blocked dependencies, or repeated failures."
                .to_owned(),
            priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
            requires_approval: false,
            estimated_cost_units: 3,
            model_description:
                "replan: revise remaining execution steps due to failure, blocked dependency, or unavailable tool"
                    .to_owned(),
        });
    }

    // 6. Optional model escalation candidate (only when cheaper recovery is exhausted & profile provided).
    if let Some(target) = escalation_profile_id
        && !ctx.subagent_scoped
        && (ctx.recovery_attempts_used >= ctx.recovery_budget_max
            || ctx.repeated_failure_count >= 2)
    {
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new(format!("change_model:{target}")),
            decision: Decision::ChangeModel {
                target_profile: ModelProfileId::new(target),
            },
            label: format!("Escalate model ({target})"),
            rationale: "Current small model exhausted cheaper recovery options.".to_owned(),
            priority_tier: DecisionPriorityTier::OptionalOptimizationPreference,
            requires_approval: false,
            estimated_cost_units: 5,
            model_description: format!(
                "change_model: escalate to stronger model profile {target} after local recovery failed"
            ),
        });
    }

    // 7. Standard safe control fallbacks: ContinueReasoning, AskUser, Complete.
    candidates.push(DecisionCandidate {
        id: DecisionCandidateId::new("continue_reasoning"),
        decision: Decision::ContinueReasoning,
        label: "Continue reasoning".to_owned(),
        rationale: "Let the Primary LLM proceed with reasoning or drafting.".to_owned(),
        priority_tier: DecisionPriorityTier::DecisionModelRecommendation,
        requires_approval: false,
        estimated_cost_units: 2,
        model_description:
            "continue_reasoning: continue normal LLM reasoning without invoking extra tools"
                .to_owned(),
    });

    candidates.push(DecisionCandidate {
        id: DecisionCandidateId::new("ask_user"),
        decision: Decision::AskUser {
            reason: if ctx.pending_user_approval {
                ClarificationReason::PendingUserApproval
            } else {
                ClarificationReason::AmbiguousRequirements
            },
        },
        label: "Ask user for clarification".to_owned(),
        rationale: "Request explicit user guidance when intent or approval is required.".to_owned(),
        priority_tier: DecisionPriorityTier::UserApprovalRequirement,
        requires_approval: false,
        estimated_cost_units: 1,
        model_description:
            "ask_user: ask the user for clarification or explicit approval before proceeding"
                .to_owned(),
    });

    if ctx.verification_status.all_criteria_verified
        && (!ctx.verification_status.requires_tests || ctx.verification_status.tests_passed)
        && ctx.last_model_response.invalid_tool_call_count == 0
    {
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new("complete"),
            decision: Decision::Complete,
            label: "Complete task".to_owned(),
            rationale: "All required criteria are verified and no pending tool recovery remains."
                .to_owned(),
            priority_tier: DecisionPriorityTier::DecisionModelRecommendation,
            requires_approval: false,
            estimated_cost_units: 0,
            model_description:
                "complete: finish the turn and deliver the verified response to the user"
                    .to_owned(),
        });
    }

    // Include safe Abort candidate when failure or violation signals exist.
    if ctx.permission_denied
        || ctx.goal_status.violated
        || ctx.user_cancelled
        || ctx.recovery_attempts_used >= ctx.recovery_budget_max
        || ctx
            .detected_failures
            .contains(&FailureCategory::ResourceExhaustion)
    {
        let reason = if ctx.user_cancelled {
            AbortReason::UserCancelled
        } else if ctx.permission_denied {
            AbortReason::PermissionDenied
        } else if ctx.goal_status.violated {
            AbortReason::GoalContractViolated
        } else {
            AbortReason::RecoveryBudgetExhausted
        };
        candidates.push(DecisionCandidate {
            id: DecisionCandidateId::new("abort"),
            decision: Decision::Abort { reason },
            label: "Stop safely".to_owned(),
            rationale: "Halt affected operation safely without violating policy or budgets."
                .to_owned(),
            priority_tier: DecisionPriorityTier::SystemSecurityPolicy,
            requires_approval: false,
            estimated_cost_units: 0,
            model_description:
                "abort: stop execution safely due to policy, budget, or cancellation".to_owned(),
        });
    }

    candidates
}

/// Architecture-specific confidence & abstention thresholds (Section 8.2).
///
/// Explicitly separates raw relevance scores (e.g. reranker logits) from calibrated
/// probabilities and supports margin-based abstention.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ConfidenceThresholdPolicy {
    pub architecture: DecisionModelArchitecture,
    pub min_score_threshold: f32,
    pub min_top2_margin: f32,
    pub calibrated_on_held_out: bool,
}

impl ConfidenceThresholdPolicy {
    #[must_use]
    pub const fn default_for(arch: DecisionModelArchitecture) -> Self {
        match arch {
            DecisionModelArchitecture::CrossEncoderReranker => Self {
                architecture: arch,
                min_score_threshold: 0.35,
                min_top2_margin: 0.08,
                calibrated_on_held_out: false,
            },
            DecisionModelArchitecture::SupervisedClassifier => Self {
                architecture: arch,
                min_score_threshold: 0.55,
                min_top2_margin: 0.12,
                calibrated_on_held_out: false,
            },
            DecisionModelArchitecture::LightweightGenerative => Self {
                architecture: arch,
                min_score_threshold: 0.60,
                min_top2_margin: 0.0,
                calibrated_on_held_out: false,
            },
        }
    }

    /// Calibrates `min_score_threshold` on held-out `(score, was_correct)` observations
    /// maximizing precision while keeping coverage above 50%.
    #[must_use]
    pub fn calibrate_from_held_out(mut self, observations: &[(f32, bool)]) -> Self {
        if observations.len() < 5 {
            return self;
        }
        let mut best_thresh = self.min_score_threshold;
        let mut best_utility = f32::NEG_INFINITY;
        for step in 20..=90 {
            let t = (step as f32) / 100.0;
            let mut accepted = 0usize;
            let mut correct = 0usize;
            for &(score, ok) in observations {
                if score >= t {
                    accepted += 1;
                    if ok {
                        correct += 1;
                    }
                }
            }
            let coverage = (accepted as f32) / (observations.len() as f32);
            if accepted == 0 || coverage < 0.45 {
                continue;
            }
            let precision = (correct as f32) / (accepted as f32);
            let utility = precision * 0.75 + coverage * 0.25;
            if utility >= best_utility - 1e-6 {
                best_utility = utility;
                best_thresh = t;
            }
        }
        self.min_score_threshold = best_thresh;
        self.calibrated_on_held_out = true;
        self
    }

    #[must_use]
    pub fn should_abstain(&self, recommendation: &DecisionRecommendation) -> bool {
        if recommendation.abstain || recommendation.candidate_id.is_none() {
            return true;
        }
        let primary_score = recommendation
            .confidence
            .or(recommendation.raw_score)
            .unwrap_or(0.0);
        if primary_score < self.min_score_threshold {
            return true;
        }
        if self.min_top2_margin > 0.0 && recommendation.ranked_scores.len() >= 2 {
            let top1 = recommendation.ranked_scores[0].1;
            let top2 = recommendation.ranked_scores[1].1;
            if (top1 - top2) < self.min_top2_margin {
                return true;
            }
        }
        false
    }
}

/// Outcome of mandatory deterministic validation of a model recommendation (Section 8.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DecisionValidationOutcome {
    Approved {
        candidate: DecisionCandidate,
    },
    AbstainFallback {
        reason: DecisionReasonCode,
    },
    Rejected {
        reason: DecisionReasonCode,
        detail: String,
    },
}

/// Deterministic validator enforcing permissions, Goal Contract invariants, candidate
/// registration, recovery budgets, and confidence abstention before ANY execution (Section 8.1).
#[derive(Debug, Default, Clone)]
pub struct DecisionValidator;

impl DecisionValidator {
    #[must_use]
    pub fn validate(
        recommendation: &DecisionRecommendation,
        candidates: &[DecisionCandidate],
        ctx: &DecisionContext,
        available_tools: &[ToolDefinition],
        goal_contract: Option<&GoalContract>,
        safety_classifier: &(dyn Fn(&ToolDefinition) -> ToolSafetyClass + Sync),
        threshold_policy: Option<ConfidenceThresholdPolicy>,
    ) -> DecisionValidationOutcome {
        if recommendation.abstain {
            return DecisionValidationOutcome::AbstainFallback {
                reason: DecisionReasonCode::ModelAbstained,
            };
        }

        if let Some(policy) = threshold_policy
            && policy.should_abstain(recommendation)
        {
            return DecisionValidationOutcome::AbstainFallback {
                reason: DecisionReasonCode::LowConfidenceFallback,
            };
        }

        let Some(ref cand_id) = recommendation.candidate_id else {
            return DecisionValidationOutcome::Rejected {
                reason: DecisionReasonCode::ModelInvalidOutputFallback,
                detail: "recommendation omitted candidate_id".to_owned(),
            };
        };

        // 1. Candidate MUST exist in the finite Kestrel-generated list (prevents invented actions).
        let Some(candidate) = candidates.iter().find(|c| &c.id == cand_id) else {
            return DecisionValidationOutcome::Rejected {
                reason: DecisionReasonCode::ModelInvalidOutputFallback,
                detail: format!(
                    "candidate '{}' was not generated by Kestrel candidate generator",
                    cand_id.as_str()
                ),
            };
        };

        // 2. Policy, Goal Contract, availability, and budget checks per decision type.
        match &candidate.decision {
            Decision::InvokeTool { capability } | Decision::RecoverToolCall { capability } => {
                if matches!(candidate.decision, Decision::RecoverToolCall { .. })
                    && ctx.recovery_attempts_used >= ctx.recovery_budget_max
                {
                    return DecisionValidationOutcome::Rejected {
                        reason: DecisionReasonCode::RecoveryBudgetExhausted,
                        detail: "recovery attempt budget is already exhausted".to_owned(),
                    };
                }
                if let Some(ref qname) = capability.qualified_tool_name {
                    let Some(tool) = available_tools.iter().find(|t| &t.qualified_name == qname)
                    else {
                        return DecisionValidationOutcome::Rejected {
                            reason: DecisionReasonCode::ToolUnavailable,
                            detail: format!("tool '{qname}' is not available in current scope"),
                        };
                    };
                    let empty_args = json!({});
                    let gate = PolicyGate::evaluate(
                        goal_contract,
                        &ToolGateRequest {
                            tool_name: &tool.name,
                            qualified_name: &tool.qualified_name,
                            safety_class: safety_classifier(tool),
                            arguments: &empty_args,
                            source_authority: InstructionAuthority::User,
                        },
                    );
                    if !gate.is_allowed() {
                        return DecisionValidationOutcome::Rejected {
                            reason: DecisionReasonCode::PolicyDenied,
                            detail: format!("PolicyGate denied tool '{qname}'"),
                        };
                    }
                }
            }
            Decision::Complete => {
                if !ctx.verification_status.all_criteria_verified
                    || (ctx.verification_status.requires_tests
                        && !ctx.verification_status.tests_passed)
                {
                    return DecisionValidationOutcome::Rejected {
                        reason: DecisionReasonCode::RequiredVerificationPending,
                        detail: "cannot complete before required verification criteria pass"
                            .to_owned(),
                    };
                }
            }
            Decision::ChangeModel { .. } if ctx.subagent_scoped => {
                return DecisionValidationOutcome::Rejected {
                    reason: DecisionReasonCode::SubagentScopeEnforced,
                    detail: "isolated subagent cannot switch the parent model profile".to_owned(),
                };
            }
            _ => {}
        }

        DecisionValidationOutcome::Approved {
            candidate: candidate.clone(),
        }
    }
}
