//! Deterministic Decision Engine, Provider-Independent Decision Model Adapters
//! (Reranker, Supervised Classifier, Lightweight Generative), Adaptive Decision Policies,
//! and Hybrid Decision Coordinator (Sections 4, 5, 7, 8 & 9).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::context::{ContextItemDisposition, ContextTraceEntry, TokenizerProfile};
use crate::decision::candidates_and_validation::{
    ConfidenceThresholdPolicy, DecisionValidationOutcome, DecisionValidator,
    generate_decision_candidates,
};
use crate::decision::context::DecisionContext;
use crate::decision::contracts::{
    AbortReason, ClarificationReason, Decision, DecisionCandidate, DecisionCandidateId,
    DecisionModel, DecisionModelArchitecture, DecisionModelCapabilities, DecisionModelError,
    DecisionPriorityTier, DecisionReasonCode, DecisionRecommendation, DecisionSource, ReplanReason,
    ToolCapability, VerificationType,
};
use crate::decision::scheduling_learning_eval::{
    DecisionResourceScheduler, DecisionTrace, SchedulingDecision,
};
use crate::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, MessageRole, ModelCapabilities, ModelId,
    SamplingParams, ToolDefinition, ToolSafetyClass,
};
use crate::goal_integrity::GoalContract;
use crate::ports::BoxFuture;
use crate::ports::provider::{AiProvider, RerankProvider, RerankScore};
use crate::small_model::FailureCategory;
use crate::structured::{StructuredOutputSpec, ValidationIssue, execute_structured_with_repair};
use crate::tool_reliability::{ToolIntentCategory, ToolResponseClassification};

// ============================================================================
// Section 4 — Deterministic Decision Engine (Strict 7-Tier Priority Hierarchy)
// ============================================================================

/// Result of deterministic rule evaluation before or as fallback to any Decision Model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeterministicEvaluation {
    pub decision: Decision,
    pub candidate_id: Option<DecisionCandidateId>,
    pub priority_tier: DecisionPriorityTier,
    pub reason_codes: Vec<DecisionReasonCode>,
    /// True when the rule is an authoritative invariant (Tiers 1–5) that MUST NOT be
    /// overridden by a probabilistic Decision Model.
    pub authoritative_override: bool,
}

/// Pure deterministic rule engine resolving invariant conditions and safe fallbacks (Section 4).
#[derive(Debug, Default, Clone)]
pub struct DeterministicDecisionEngine;

impl DeterministicDecisionEngine {
    /// Evaluates authoritative invariant rules (Tiers 1–5). Returns `Some(...)` whenever
    /// policies, approvals, Goal Contract invariants, resource/budget safety, or required
    /// workflow dependencies determine the decision unambiguously without calling a model.
    #[must_use]
    pub fn evaluate_invariants(
        ctx: &DecisionContext,
        candidates: &[DecisionCandidate],
    ) -> Option<DeterministicEvaluation> {
        let find_id = |pred: &dyn Fn(&Decision) -> bool| -> Option<DecisionCandidateId> {
            candidates
                .iter()
                .find(|c| pred(&c.decision))
                .map(|c| c.id.clone())
        };

        // Tier 1: System & security policies / explicit cancellation.
        if ctx.user_cancelled {
            return Some(DeterministicEvaluation {
                decision: Decision::Abort {
                    reason: AbortReason::UserCancelled,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Abort { .. })),
                priority_tier: DecisionPriorityTier::SystemSecurityPolicy,
                reason_codes: vec![DecisionReasonCode::PolicyDenied],
                authoritative_override: true,
            });
        }
        if ctx.permission_denied {
            return Some(DeterministicEvaluation {
                decision: Decision::Abort {
                    reason: AbortReason::PermissionDenied,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Abort { .. })),
                priority_tier: DecisionPriorityTier::SystemSecurityPolicy,
                reason_codes: vec![DecisionReasonCode::PolicyDenied],
                authoritative_override: true,
            });
        }

        // Tier 2: Explicit user approval requirement.
        if ctx.pending_user_approval {
            return Some(DeterministicEvaluation {
                decision: Decision::AskUser {
                    reason: ClarificationReason::PendingUserApproval,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::AskUser { .. })),
                priority_tier: DecisionPriorityTier::UserApprovalRequirement,
                reason_codes: vec![DecisionReasonCode::PendingUserApproval],
                authoritative_override: true,
            });
        }

        // Tier 3: Goal Contract invariants.
        if ctx.goal_status.violated {
            return Some(DeterministicEvaluation {
                decision: Decision::Abort {
                    reason: AbortReason::GoalContractViolated,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Abort { .. })),
                priority_tier: DecisionPriorityTier::GoalContractInvariant,
                reason_codes: vec![DecisionReasonCode::GoalContractViolation],
                authoritative_override: true,
            });
        }

        // Tier 4: Execution integrity, context overflow, unavailable tools, recovery budgets & loops.
        if ctx.context_status.overflow_detected {
            return Some(DeterministicEvaluation {
                decision: Decision::CompactContext,
                candidate_id: find_id(&|d| matches!(d, Decision::CompactContext)),
                priority_tier: DecisionPriorityTier::ExecutionIntegrityAndResourceSafety,
                reason_codes: vec![DecisionReasonCode::ContextBudgetExceeded],
                authoritative_override: true,
            });
        }

        if ctx.last_model_response.unavailable_tool_requested.is_some() {
            return Some(DeterministicEvaluation {
                decision: Decision::Replan {
                    reason: ReplanReason::ToolUnavailable,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Replan { .. })),
                priority_tier: DecisionPriorityTier::ExecutionIntegrityAndResourceSafety,
                reason_codes: vec![DecisionReasonCode::ToolUnavailable],
                authoritative_override: true,
            });
        }

        if ctx.repeated_failure_count >= 3 {
            return Some(DeterministicEvaluation {
                decision: Decision::Abort {
                    reason: AbortReason::ExecutionLoopDetected,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Abort { .. })),
                priority_tier: DecisionPriorityTier::ExecutionIntegrityAndResourceSafety,
                reason_codes: vec![DecisionReasonCode::LoopDetected],
                authoritative_override: true,
            });
        }

        let needs_tool_recovery = matches!(
            ctx.last_model_response.classification,
            Some(
                ToolResponseClassification::ToolCallMalformed
                    | ToolResponseClassification::ToolArgumentsInvalid
                    | ToolResponseClassification::ToolCallMissing
            )
        ) || (ctx.last_model_response.emitted_tool_call_count == 0
            && ctx.last_model_response.detected_intent_category.is_some());

        if needs_tool_recovery && ctx.recovery_attempts_used >= ctx.recovery_budget_max {
            return Some(DeterministicEvaluation {
                decision: Decision::Abort {
                    reason: AbortReason::RecoveryBudgetExhausted,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Abort { .. })),
                priority_tier: DecisionPriorityTier::ExecutionIntegrityAndResourceSafety,
                reason_codes: vec![DecisionReasonCode::RecoveryBudgetExhausted],
                authoritative_override: true,
            });
        }

        // Tier 5: Required workflow dependencies & mandatory verification before completion.
        if ctx
            .current_step
            .as_ref()
            .is_some_and(|s| s.blocked_by_dependencies)
        {
            return Some(DeterministicEvaluation {
                decision: Decision::Replan {
                    reason: ReplanReason::BlockedDependency,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Replan { .. })),
                priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
                reason_codes: vec![DecisionReasonCode::BlockedPlanDependency],
                authoritative_override: true,
            });
        }

        if ctx.verification_status.requires_tests
            && !ctx.verification_status.tests_executed
            && ctx.last_model_response.emitted_tool_call_count == 0
            && ctx.last_model_response.detected_intent_category.is_none()
            && ctx.last_model_response.has_non_empty_text
        {
            return Some(DeterministicEvaluation {
                decision: Decision::Verify {
                    verification_type: VerificationType::RunTests,
                },
                candidate_id: find_id(&|d| matches!(d, Decision::Verify { .. })),
                priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
                reason_codes: vec![DecisionReasonCode::RequiredVerificationPending],
                authoritative_override: true,
            });
        }

        // Clear structural tool-call error with remaining budget -> deterministic targeted recovery.
        if matches!(
            ctx.last_model_response.classification,
            Some(ToolResponseClassification::ToolCallMalformed)
        ) && ctx.recovery_attempts_used < ctx.recovery_budget_max
        {
            return Some(DeterministicEvaluation {
                decision: Decision::RecoverToolCall {
                    capability: ToolCapability::for_category(ToolIntentCategory::GenericToolIntent),
                },
                candidate_id: find_id(&|d| matches!(d, Decision::RecoverToolCall { .. })),
                priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
                reason_codes: vec![DecisionReasonCode::MalformedToolCall],
                authoritative_override: true,
            });
        }
        if matches!(
            ctx.last_model_response.classification,
            Some(ToolResponseClassification::ToolArgumentsInvalid)
        ) && ctx.recovery_attempts_used < ctx.recovery_budget_max
        {
            return Some(DeterministicEvaluation {
                decision: Decision::RecoverToolCall {
                    capability: ToolCapability::for_category(ToolIntentCategory::GenericToolIntent),
                },
                candidate_id: find_id(&|d| matches!(d, Decision::RecoverToolCall { .. })),
                priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
                reason_codes: vec![DecisionReasonCode::InvalidToolArguments],
                authoritative_override: true,
            });
        }

        None
    }

    /// Deterministic fallback when no Decision Model is configured, or the model is
    /// unavailable, times out, abstains, or produces invalid output (Section 4.4).
    #[must_use]
    pub fn evaluate_fallback(
        ctx: &DecisionContext,
        candidates: &[DecisionCandidate],
        adaptive: &AdaptiveDecisionPolicies,
    ) -> DeterministicEvaluation {
        // 1. Valid structural tool calls already emitted -> invoke the first valid capability.
        if ctx.last_model_response.valid_tool_call_count > 0
            && let Some(cand) = candidates
                .iter()
                .find(|c| matches!(c.decision, Decision::InvokeTool { .. }))
        {
            return DeterministicEvaluation {
                decision: cand.decision.clone(),
                candidate_id: Some(cand.id.clone()),
                priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
                reason_codes: vec![DecisionReasonCode::AllCriteriaVerified],
                authoritative_override: false,
            };
        }

        // 2. High-confidence missing structural tool call -> targeted recovery.
        if let Some(cat) = ctx.last_model_response.detected_intent_category
            && ctx
                .last_model_response
                .detected_intent_confidence
                .unwrap_or(0.0)
                >= 0.55
            && ctx.recovery_attempts_used < ctx.recovery_budget_max
            && let Some(cand) = candidates.iter().find(|c| {
                matches!(&c.decision, Decision::RecoverToolCall { capability } if capability.category == cat)
            })
        {
            return DeterministicEvaluation {
                decision: cand.decision.clone(),
                candidate_id: Some(cand.id.clone()),
                priority_tier: DecisionPriorityTier::RequiredWorkflowDependency,
                reason_codes: vec![DecisionReasonCode::MissingStructuralToolCall],
                authoritative_override: false,
            };
        }

        // 3. Adaptive bounded preference (e.g. compaction when nearing budget, retrieval before full history).
        if ctx.context_status.compaction_recommended
            && let Some(cand) = candidates
                .iter()
                .find(|c| matches!(c.decision, Decision::CompactContext))
        {
            return DeterministicEvaluation {
                decision: cand.decision.clone(),
                candidate_id: Some(cand.id.clone()),
                priority_tier: DecisionPriorityTier::OptionalOptimizationPreference,
                reason_codes: vec![DecisionReasonCode::ContextBudgetExceeded],
                authoritative_override: false,
            };
        }

        // 4. All completion criteria verified with non-empty text -> Complete.
        if ctx.last_model_response.has_non_empty_text
            && ctx.verification_status.all_criteria_verified
            && ctx.last_model_response.invalid_tool_call_count == 0
            && let Some(cand) = candidates
                .iter()
                .find(|c| matches!(c.decision, Decision::Complete))
        {
            return DeterministicEvaluation {
                decision: cand.decision.clone(),
                candidate_id: Some(cand.id.clone()),
                priority_tier: DecisionPriorityTier::OptionalOptimizationPreference,
                reason_codes: vec![DecisionReasonCode::AllCriteriaVerified],
                authoritative_override: false,
            };
        }

        // 5. If historical tool success strongly favors an available low-cost tool on a retrieval failure.
        if ctx
            .detected_failures
            .contains(&FailureCategory::RetrievalFailure)
            && let Some(cand) = candidates
                .iter()
                .find(|c| matches!(c.decision, Decision::RetrieveContext { .. }))
        {
            return DeterministicEvaluation {
                decision: cand.decision.clone(),
                candidate_id: Some(cand.id.clone()),
                priority_tier: DecisionPriorityTier::OptionalOptimizationPreference,
                reason_codes: vec![DecisionReasonCode::AdaptiveHistoricalPreference],
                authoritative_override: false,
            };
        }

        // 6. Prefer adaptive highest-utility safe candidate or AskUser when genuinely unresolved.
        if let Some(best) = adaptive.pick_best_fallback(candidates) {
            return DeterministicEvaluation {
                decision: best.decision.clone(),
                candidate_id: Some(best.id.clone()),
                priority_tier: DecisionPriorityTier::OptionalOptimizationPreference,
                reason_codes: vec![DecisionReasonCode::AdaptiveHistoricalPreference],
                authoritative_override: false,
            };
        }

        DeterministicEvaluation {
            decision: Decision::AskUser {
                reason: ClarificationReason::LowDecisionConfidence,
            },
            candidate_id: candidates
                .iter()
                .find(|c| matches!(c.decision, Decision::AskUser { .. }))
                .map(|c| c.id.clone()),
            priority_tier: DecisionPriorityTier::UserApprovalRequirement,
            reason_codes: vec![DecisionReasonCode::LowConfidenceFallback],
            authoritative_override: false,
        }
    }
}

// ============================================================================
// Section 9 — Adaptive Decision Policies (Bounded & Reproducible)
// ============================================================================

/// Bounded, reproducible adaptive policy layer tracking historical tool & strategy utility
/// without ever overriding security policies or budgets (Section 9).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdaptiveDecisionPolicies {
    /// Observed success rates `(successes, total)` keyed by `qualified_tool_name`.
    pub tool_success_history: BTreeMap<String, (u32, u32)>,
    /// Minimum samples before historical rates influence ranking tie-breaks.
    pub min_samples: u32,
}

impl AdaptiveDecisionPolicies {
    #[must_use]
    pub fn new() -> Self {
        Self {
            tool_success_history: BTreeMap::new(),
            min_samples: 3,
        }
    }

    pub fn record_tool_outcome(&mut self, qualified_tool_name: &str, succeeded: bool) {
        let entry = self
            .tool_success_history
            .entry(qualified_tool_name.to_owned())
            .or_insert((0, 0));
        if succeeded {
            entry.0 = entry.0.saturating_add(1);
        }
        entry.1 = entry.1.saturating_add(1);
    }

    #[must_use]
    pub fn historical_success_rate(&self, qualified_tool_name: &str) -> Option<f32> {
        let &(ok, total) = self.tool_success_history.get(qualified_tool_name)?;
        if total < self.min_samples.max(1) {
            return None;
        }
        Some((ok as f32) / (total as f32))
    }

    /// Picks a safe bounded fallback candidate favoring ContinueReasoning / low-cost recovery.
    #[must_use]
    pub fn pick_best_fallback<'a>(
        &self,
        candidates: &'a [DecisionCandidate],
    ) -> Option<&'a DecisionCandidate> {
        candidates
            .iter()
            .find(|c| matches!(c.decision, Decision::ContinueReasoning))
            .or_else(|| {
                candidates
                    .iter()
                    .filter(|c| !matches!(c.decision, Decision::Abort { .. }))
                    .min_by_key(|c| c.estimated_cost_units)
            })
    }
}

// ============================================================================
// Section 5.2 — Provider-Independent Decision Model Adapters
// ============================================================================

/// Thin adapter bridging an `Arc<dyn AiProvider>` with [`RerankProvider`] so the runtime
/// can wire installed rerankers (e.g. `bge-reranker-v2-m3-GGUF`) into [`RerankerDecisionModel`].
pub struct ProviderRerankAdapter {
    provider: Arc<dyn AiProvider>,
}

impl ProviderRerankAdapter {
    #[must_use]
    pub fn new(provider: Arc<dyn AiProvider>) -> Option<Self> {
        provider.as_rerank_provider()?;
        Some(Self { provider })
    }
}

impl RerankProvider for ProviderRerankAdapter {
    fn rerank<'a>(
        &'a self,
        model: &'a ModelId,
        query: &'a str,
        documents: &'a [String],
        top_n: Option<usize>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<RerankScore>, crate::error::ProviderError>> {
        match self.provider.as_rerank_provider() {
            Some(reranker) => reranker.rerank(model, query, documents, top_n, cancel),
            None => Box::pin(async {
                Err(crate::error::ProviderError::Unsupported {
                    capability: "rerank",
                })
            }),
        }
    }
}

/// Builds a [`RerankerDecisionModel`] for an installed reranking model exposed by `provider`.
#[must_use]
pub fn build_reranker_decision_model_for_provider(
    provider: Arc<dyn AiProvider>,
    model_id: ModelId,
    estimated_memory_mib: u32,
) -> Option<Arc<dyn DecisionModel>> {
    let adapter = Arc::new(ProviderRerankAdapter::new(provider)?);
    let lower = model_id.as_str().to_ascii_lowercase();
    let multilingual = lower.contains("bge-reranker-v2-m3") || lower.contains("qwen3-reranker");
    let caps = DecisionModelCapabilities {
        model_id,
        revision: None,
        architecture: DecisionModelArchitecture::CrossEncoderReranker,
        supports_multilingual_pt_en: multilingual,
        // Provider HTTP `/v1/rerank` cannot guarantee CPU-only execution on the backend,
        // so constrained-VRAM hosts must defer to deterministic rules instead of risking a GPU swap.
        supports_cpu_inference: false,
        supports_gpu_inference: true,
        estimated_memory_mib: estimated_memory_mib.max(64),
        max_context_tokens: 512,
        supports_structured_schema: false,
        scores_are_calibrated_probabilities: false,
    };
    Some(Arc::new(RerankerDecisionModel::new(
        adapter,
        caps,
        ConfidenceThresholdPolicy::default_for(DecisionModelArchitecture::CrossEncoderReranker),
    )))
}

/// Adapter A: Cross-Encoder / Reranker Decision Model reusing `RerankProvider`
/// (e.g. `Qwen3-Reranker-0.6B`, `BGE-reranker-v2-m3` via Lemonade `/v1/rerank`).
pub struct RerankerDecisionModel {
    provider: Arc<dyn RerankProvider>,
    caps: DecisionModelCapabilities,
    thresholds: ConfidenceThresholdPolicy,
    tokenizer: TokenizerProfile,
}

impl RerankerDecisionModel {
    #[must_use]
    pub fn new(
        provider: Arc<dyn RerankProvider>,
        caps: DecisionModelCapabilities,
        thresholds: ConfidenceThresholdPolicy,
    ) -> Self {
        let tokenizer = TokenizerProfile::for_model_id(caps.model_id.as_str());
        Self {
            provider,
            caps,
            thresholds,
            tokenizer,
        }
    }
}

impl DecisionModel for RerankerDecisionModel {
    fn capabilities(&self) -> DecisionModelCapabilities {
        self.caps.clone()
    }

    fn evaluate<'a>(
        &'a self,
        context: &'a DecisionContext,
        candidates: &'a [DecisionCandidate],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DecisionRecommendation, DecisionModelError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(DecisionModelError::Cancelled);
            }
            if candidates.is_empty() {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    Vec::new(),
                ));
            }
            let query = context.render_model_query(self.tokenizer);
            let docs: Vec<String> = candidates
                .iter()
                .map(|c| c.model_description.clone())
                .collect();
            let mut scores = self
                .provider
                .rerank(&self.caps.model_id, &query, &docs, Some(docs.len()), cancel)
                .await
                .map_err(|e| DecisionModelError::Inference(e.to_string()))?;
            scores.sort_by(|a, b| {
                b.relevance_score
                    .partial_cmp(&a.relevance_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            let ranked: Vec<(DecisionCandidateId, f32)> = scores
                .iter()
                .filter_map(|s| {
                    candidates
                        .get(s.index)
                        .map(|c| (c.id.clone(), s.relevance_score))
                })
                .collect();

            let Some((top_id, top_score)) = ranked.first().cloned() else {
                return Err(DecisionModelError::InvalidOutput(
                    "reranker returned no valid candidate indices".to_owned(),
                ));
            };

            let rec = DecisionRecommendation {
                candidate_id: Some(top_id),
                raw_score: Some(top_score),
                confidence: self
                    .caps
                    .scores_are_calibrated_probabilities
                    .then_some(top_score.clamp(0.0, 1.0)),
                abstain: false,
                reason_codes: vec![DecisionReasonCode::ModelRankedTop],
                model_id: Some(self.caps.model_id.clone()),
                model_revision: self.caps.revision.clone(),
                requires_clarification: false,
                ranked_scores: ranked.clone(),
            };
            if self.thresholds.should_abstain(&rec) {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    ranked,
                ));
            }
            Ok(rec)
        })
    }
}

/// Backend trait for supervised decision classifiers (`mDeBERTa-v3-base`, `SetFit`, ONNX/local head).
pub trait SupervisedClassifierBackend: Send + Sync {
    /// Returns `(decision_kind_label, score)` pairs sorted or unsorted.
    fn classify<'a>(
        &'a self,
        query: &'a str,
        candidate_labels: &'a [String],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<(String, f32)>, DecisionModelError>>;
}

/// Adapter B: Supervised Classifier Decision Model (`mDeBERTa-v3-base` / `SetFit`).
pub struct SupervisedClassifierDecisionModel {
    backend: Arc<dyn SupervisedClassifierBackend>,
    caps: DecisionModelCapabilities,
    thresholds: ConfidenceThresholdPolicy,
    tokenizer: TokenizerProfile,
}

impl SupervisedClassifierDecisionModel {
    #[must_use]
    pub fn new(
        backend: Arc<dyn SupervisedClassifierBackend>,
        caps: DecisionModelCapabilities,
        thresholds: ConfidenceThresholdPolicy,
    ) -> Self {
        let tokenizer = TokenizerProfile::for_model_id(caps.model_id.as_str());
        Self {
            backend,
            caps,
            thresholds,
            tokenizer,
        }
    }
}

impl DecisionModel for SupervisedClassifierDecisionModel {
    fn capabilities(&self) -> DecisionModelCapabilities {
        self.caps.clone()
    }

    fn evaluate<'a>(
        &'a self,
        context: &'a DecisionContext,
        candidates: &'a [DecisionCandidate],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DecisionRecommendation, DecisionModelError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(DecisionModelError::Cancelled);
            }
            if candidates.is_empty() {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    Vec::new(),
                ));
            }
            let query = context.render_model_query(self.tokenizer);
            let labels: Vec<String> = candidates
                .iter()
                .map(|c| c.decision.kind_label().to_owned())
                .collect();
            let raw_preds = self.backend.classify(&query, &labels, cancel).await?;
            let mut ranked: Vec<(DecisionCandidateId, f32)> = Vec::new();
            for cand in candidates {
                let score = raw_preds
                    .iter()
                    .find(|(lbl, _)| lbl == cand.decision.kind_label() || lbl == cand.id.as_str())
                    .map(|(_, s)| *s)
                    .unwrap_or(0.0);
                ranked.push((cand.id.clone(), score));
            }
            ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            let Some((top_id, top_score)) = ranked.first().cloned() else {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    Vec::new(),
                ));
            };
            let rec = DecisionRecommendation {
                candidate_id: Some(top_id),
                raw_score: Some(top_score),
                confidence: Some(top_score.clamp(0.0, 1.0)),
                abstain: false,
                reason_codes: vec![DecisionReasonCode::ModelClassified],
                model_id: Some(self.caps.model_id.clone()),
                model_revision: self.caps.revision.clone(),
                requires_clarification: false,
                ranked_scores: ranked.clone(),
            };
            if self.thresholds.should_abstain(&rec) {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    ranked,
                ));
            }
            Ok(rec)
        })
    }
}

/// Adapter C: Lightweight Generative Decision Model (`SmolLM2-360M-Instruct` etc.)
/// reusing `AiProvider` + M9 `execute_structured_with_repair` with strict candidate enum schema.
pub struct GenerativeDecisionModel {
    provider: Arc<dyn AiProvider>,
    caps: DecisionModelCapabilities,
    thresholds: ConfidenceThresholdPolicy,
    tokenizer: TokenizerProfile,
}

impl GenerativeDecisionModel {
    #[must_use]
    pub fn new(
        provider: Arc<dyn AiProvider>,
        caps: DecisionModelCapabilities,
        thresholds: ConfidenceThresholdPolicy,
    ) -> Self {
        let tokenizer = TokenizerProfile::for_model_id(caps.model_id.as_str());
        Self {
            provider,
            caps,
            thresholds,
            tokenizer,
        }
    }
}

impl DecisionModel for GenerativeDecisionModel {
    fn capabilities(&self) -> DecisionModelCapabilities {
        self.caps.clone()
    }

    fn evaluate<'a>(
        &'a self,
        context: &'a DecisionContext,
        candidates: &'a [DecisionCandidate],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DecisionRecommendation, DecisionModelError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(DecisionModelError::Cancelled);
            }
            if candidates.is_empty() {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    Vec::new(),
                ));
            }
            let allowed_ids: Vec<Value> = candidates
                .iter()
                .map(|c| Value::String(c.id.as_str().to_owned()))
                .collect();
            let schema = json!({
                "type": "object",
                "required": ["candidate_id", "confidence", "abstain"],
                "properties": {
                    "candidate_id": { "type": "string", "enum": allowed_ids },
                    "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                    "abstain": { "type": "boolean" }
                }
            });
            let query = context.render_model_query(self.tokenizer);
            let options_text: Vec<String> = candidates
                .iter()
                .map(|c| format!("- {}: {}", c.id.as_str(), c.model_description))
                .collect();
            let prompt = format!(
                "Execution State:\n{query}\n\nAllowed Candidates:\n{}\n\n\
                 Select exactly one candidate_id from Allowed Candidates, or set abstain=true if uncertain. Return strict JSON only.",
                options_text.join("\n")
            );
            let req = ChatRequest {
                model: self.caps.model_id.clone(),
                messages: vec![
                    ChatMessage::text(
                        MessageRole::System,
                        "You are Kestrel's structured decision selector. Output strict JSON matching the schema.",
                    ),
                    ChatMessage::text(MessageRole::User, prompt),
                ],
                params: SamplingParams {
                    temperature: Some(0.0),
                    max_tokens: Some(96),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
            };
            let model_caps = ModelCapabilities {
                supports_structured_output: if self.caps.supports_structured_schema {
                    CapabilitySupport::Supported
                } else {
                    CapabilitySupport::Unsupported
                },
                ..ModelCapabilities::default()
            };
            let no_domain_rule: Option<&fn(&Value) -> Vec<ValidationIssue>> = None;
            let outcome = execute_structured_with_repair(
                self.provider.as_ref(),
                req,
                model_caps,
                StructuredOutputSpec {
                    name: "decision_recommendation",
                    schema: &schema,
                    max_repair_attempts: 1,
                },
                no_domain_rule,
                cancel,
            )
            .await
            .map_err(|e| DecisionModelError::InvalidOutput(e.to_string()))?;

            let abstain = outcome
                .value
                .get("abstain")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let conf = outcome
                .value
                .get("confidence")
                .and_then(Value::as_f64)
                .map(|v| (v as f32).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let cid = outcome
                .value
                .get("candidate_id")
                .and_then(Value::as_str)
                .map(DecisionCandidateId::new);
            if abstain {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    Vec::new(),
                ));
            }
            let rec = DecisionRecommendation {
                candidate_id: cid.clone(),
                raw_score: Some(conf),
                confidence: Some(conf),
                abstain: false,
                reason_codes: vec![DecisionReasonCode::ModelStructuredChoice],
                model_id: Some(self.caps.model_id.clone()),
                model_revision: self.caps.revision.clone(),
                requires_clarification: false,
                ranked_scores: cid.into_iter().map(|id| (id, conf)).collect(),
            };
            if self.thresholds.should_abstain(&rec) {
                return Ok(DecisionRecommendation::abstain(
                    Some(self.caps.model_id.clone()),
                    DecisionReasonCode::ModelAbstained,
                    rec.ranked_scores,
                ));
            }
            Ok(rec)
        })
    }
}

// ============================================================================
// Hybrid Decision Coordinator (Orchestrates Rules + Optional Model + Validation)
// ============================================================================

/// Final validated output returned by [`HybridDecisionCoordinator::decide`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HybridDecisionOutcome {
    pub decision: Decision,
    pub candidate_id: Option<DecisionCandidateId>,
    pub source: DecisionSource,
    pub priority_tier: DecisionPriorityTier,
    pub reason_codes: Vec<DecisionReasonCode>,
    pub model_id: Option<ModelId>,
    pub model_score: Option<f32>,
    pub validation_passed: bool,
    pub latency_ms: u64,
    pub trace: DecisionTrace,
}

impl HybridDecisionOutcome {
    /// Builds a privacy-safe [`ContextTraceEntry`] for Advanced Mode Context Inspector
    /// without creating any extra UI dashboard (Section 13).
    #[must_use]
    pub fn to_context_trace_entry(&self) -> ContextTraceEntry {
        ContextTraceEntry {
            category: "decision_layer".to_owned(),
            label: format!(
                "{} ({:?}, {}ms)",
                self.decision.kind_label(),
                self.source,
                self.latency_ms
            ),
            tokens: 0,
            disposition: if self.validation_passed {
                ContextItemDisposition::Included
            } else {
                ContextItemDisposition::Pruned
            },
            reason: format!(
                "tier={:?} score={:?} reasons={:?}",
                self.priority_tier, self.model_score, self.reason_codes
            ),
        }
    }
}

/// Configuration for [`HybridDecisionCoordinator`].
#[derive(Debug, Clone)]
pub struct HybridDecisionConfig {
    pub model_timeout: Duration,
    pub escalation_profile_id: Option<String>,
    pub enable_decision_model: bool,
}

impl Default for HybridDecisionConfig {
    fn default() -> Self {
        Self {
            model_timeout: Duration::from_millis(2_500),
            escalation_profile_id: None,
            enable_decision_model: true,
        }
    }
}

/// Coordinates deterministic rules, finite candidate generation, optional resource-gated
/// Decision Models, mandatory validation, deterministic fallback, and auditable traces.
pub struct HybridDecisionCoordinator {
    config: HybridDecisionConfig,
    model: Option<Arc<dyn DecisionModel>>,
    thresholds: Option<ConfidenceThresholdPolicy>,
    pub adaptive: AdaptiveDecisionPolicies,
    pub scheduler: DecisionResourceScheduler,
}

impl Default for HybridDecisionCoordinator {
    fn default() -> Self {
        Self::deterministic_only()
    }
}

impl HybridDecisionCoordinator {
    #[must_use]
    pub fn deterministic_only() -> Self {
        Self {
            config: HybridDecisionConfig {
                enable_decision_model: false,
                ..HybridDecisionConfig::default()
            },
            model: None,
            thresholds: None,
            adaptive: AdaptiveDecisionPolicies::new(),
            scheduler: DecisionResourceScheduler::default(),
        }
    }

    #[must_use]
    pub fn with_model(
        model: Arc<dyn DecisionModel>,
        config: HybridDecisionConfig,
        scheduler: DecisionResourceScheduler,
    ) -> Self {
        let thresholds = ConfidenceThresholdPolicy::default_for(model.capabilities().architecture);
        Self {
            config,
            model: Some(model),
            thresholds: Some(thresholds),
            adaptive: AdaptiveDecisionPolicies::new(),
            scheduler,
        }
    }

    #[must_use]
    pub fn with_thresholds(mut self, thresholds: ConfidenceThresholdPolicy) -> Self {
        self.thresholds = Some(thresholds);
        self
    }

    /// Executes the full Hybrid Decision pipeline:
    /// 1. Generate policy-filtered finite candidates.
    /// 2. Check authoritative deterministic invariants (Tiers 1–5) — short-circuits immediately.
    /// 3. Check deterministic state-fingerprinted cache (only for pure deterministic decisions).
    /// 4. Optionally invoke lightweight `DecisionModel` under resource scheduler + timeout + cancel.
    /// 5. Validate recommendation with `DecisionValidator`; on rejection/abstention/error, fall back.
    pub async fn decide(
        &mut self,
        ctx: &DecisionContext,
        available_tools: &[ToolDefinition],
        goal_contract: Option<&GoalContract>,
        safety_classifier: &(dyn Fn(&ToolDefinition) -> ToolSafetyClass + Sync),
        cancel: CancellationToken,
    ) -> HybridDecisionOutcome {
        let started = Instant::now();
        let candidates = generate_decision_candidates(
            ctx,
            available_tools,
            goal_contract,
            safety_classifier,
            self.config.escalation_profile_id.as_deref(),
        );
        let candidate_ids: Vec<DecisionCandidateId> =
            candidates.iter().map(|c| c.id.clone()).collect();

        // Step 1: Authoritative deterministic invariants (Tiers 1–5) ALWAYS win.
        if let Some(inv) = DeterministicDecisionEngine::evaluate_invariants(ctx, &candidates) {
            let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let trace = DecisionTrace::new(
                ctx,
                candidate_ids,
                inv.candidate_id.clone(),
                inv.decision.clone(),
                DecisionSource::DeterministicRule,
                None,
                None,
                None,
                true,
                inv.reason_codes.clone(),
                latency_ms,
                0,
            );
            return HybridDecisionOutcome {
                decision: inv.decision,
                candidate_id: inv.candidate_id,
                source: DecisionSource::DeterministicRule,
                priority_tier: inv.priority_tier,
                reason_codes: inv.reason_codes,
                model_id: None,
                model_score: None,
                validation_passed: true,
                latency_ms,
                trace,
            };
        }

        // Step 2: Try optional lightweight Decision Model if enabled & permitted by resource scheduler.
        let mut fallback_reason: Option<DecisionReasonCode> = None;
        if self.config.enable_decision_model
            && let Some(ref model) = self.model
        {
            let caps = model.capabilities();
            match self.scheduler.check_schedule(ctx, &caps) {
                SchedulingDecision::AllowCpu | SchedulingDecision::AllowGpu => {
                    let eval_res = tokio::time::timeout(
                        self.config.model_timeout,
                        model.evaluate(ctx, &candidates, cancel.clone()),
                    )
                    .await;
                    match eval_res {
                        Ok(Ok(rec)) => {
                            let val = DecisionValidator::validate(
                                &rec,
                                &candidates,
                                ctx,
                                available_tools,
                                goal_contract,
                                safety_classifier,
                                self.thresholds,
                            );
                            match val {
                                DecisionValidationOutcome::Approved { candidate } => {
                                    let source = match caps.architecture {
                                        DecisionModelArchitecture::CrossEncoderReranker => {
                                            DecisionSource::RerankerModel
                                        }
                                        DecisionModelArchitecture::SupervisedClassifier => {
                                            DecisionSource::SupervisedClassifierModel
                                        }
                                        DecisionModelArchitecture::LightweightGenerative => {
                                            DecisionSource::GenerativeDecisionModel
                                        }
                                    };
                                    let latency_ms = u64::try_from(started.elapsed().as_millis())
                                        .unwrap_or(u64::MAX);
                                    let score = rec.confidence.or(rec.raw_score);
                                    let trace = DecisionTrace::new(
                                        ctx,
                                        candidate_ids,
                                        Some(candidate.id.clone()),
                                        candidate.decision.clone(),
                                        source,
                                        Some(caps.model_id.clone()),
                                        caps.revision.clone(),
                                        score,
                                        true,
                                        rec.reason_codes.clone(),
                                        latency_ms,
                                        0,
                                    );
                                    return HybridDecisionOutcome {
                                        decision: candidate.decision,
                                        candidate_id: Some(candidate.id),
                                        source,
                                        priority_tier:
                                            DecisionPriorityTier::DecisionModelRecommendation,
                                        reason_codes: rec.reason_codes,
                                        model_id: Some(caps.model_id),
                                        model_score: score,
                                        validation_passed: true,
                                        latency_ms,
                                        trace,
                                    };
                                }
                                DecisionValidationOutcome::AbstainFallback { reason } => {
                                    fallback_reason = Some(reason);
                                }
                                DecisionValidationOutcome::Rejected { reason, .. } => {
                                    fallback_reason = Some(reason);
                                }
                            }
                        }
                        Ok(Err(DecisionModelError::Timeout { .. })) | Err(_) => {
                            fallback_reason = Some(DecisionReasonCode::ModelTimeoutFallback);
                        }
                        Ok(Err(DecisionModelError::InvalidOutput(_))) => {
                            fallback_reason = Some(DecisionReasonCode::ModelInvalidOutputFallback);
                        }
                        Ok(Err(_)) => {
                            fallback_reason = Some(DecisionReasonCode::ModelUnavailableFallback);
                        }
                    }
                }
                SchedulingDecision::DeferToDeterministic { .. } => {
                    fallback_reason = Some(DecisionReasonCode::ResourcePressure);
                }
            }
        }

        // Step 3: Safe deterministic fallback (cached by mutable state fingerprint when pure).
        let state_fp = ctx.state_fingerprint();
        let fallback = if let Some(cached) = self.scheduler.get_cached_deterministic(state_fp) {
            cached
        } else {
            let computed =
                DeterministicDecisionEngine::evaluate_fallback(ctx, &candidates, &self.adaptive);
            // Never cache decisions if permission/approval flags are active.
            if !ctx.pending_user_approval && !ctx.permission_denied {
                self.scheduler
                    .put_cached_deterministic(state_fp, computed.clone());
            }
            computed
        };

        let mut reasons = fallback.reason_codes;
        if let Some(fr) = fallback_reason
            && !reasons.contains(&fr)
        {
            reasons.insert(0, fr);
        }
        let source = if fallback_reason.is_some() {
            DecisionSource::DeterministicFallback
        } else {
            DecisionSource::DeterministicRule
        };
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let trace = DecisionTrace::new(
            ctx,
            candidate_ids,
            fallback.candidate_id.clone(),
            fallback.decision.clone(),
            source,
            None,
            None,
            None,
            true,
            reasons.clone(),
            latency_ms,
            0,
        );
        HybridDecisionOutcome {
            decision: fallback.decision,
            candidate_id: fallback.candidate_id,
            source,
            priority_tier: fallback.priority_tier,
            reason_codes: reasons,
            model_id: None,
            model_score: None,
            validation_passed: true,
            latency_ms,
            trace,
        }
    }
}
