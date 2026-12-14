//! Hybrid Decision Intelligence & Adaptive Agent Control for `kestrel-core`.
//!
//! Introduces a provider-independent Decision Layer between the Primary LLM and the
//! Deterministic Agent Runtime without replacing Planner, Tool Runtime, Goal Integrity,
//! Context Engine, or Model Router:
//!
//! - [`contracts`]: Primary `Decision` taxonomy (11 actions), 7-tier `DecisionPriorityTier`,
//!   `DecisionCandidate`, `DecisionRecommendation`, and dyn-compatible `DecisionModel` port.
//! - [`context`]: Minimal structured `DecisionContext` & `DecisionContextBuilder` with
//!   `Compact`/`Extended` token-budgeted profiles.
//! - [`candidates_and_validation`]: Policy-filtered finite candidate generation,
//!   architecture-aware confidence calibration & abstention, and mandatory `DecisionValidator`.
//! - [`deterministic_and_hybrid`]: `DeterministicDecisionEngine`, provider-independent
//!   `RerankerDecisionModel` / `SupervisedClassifierDecisionModel` / `GenerativeDecisionModel`
//!   adapters, `AdaptiveDecisionPolicies`, and `HybridDecisionCoordinator`.
//! - [`scheduling_learning_eval`]: Resource-aware `DecisionResourceScheduler` (4 execution
//!   profiles), auditable `DecisionTrace`, leakage-free `build_validated_decision_dataset`,
//!   5-candidate evaluation catalog, and 7-baseline `compute_decision_evaluation_report` +
//!   end-to-end `evaluate_candidate_promotion` gate.

pub mod candidates_and_validation;
pub mod context;
pub mod contracts;
pub mod deterministic_and_hybrid;
pub mod scheduling_learning_eval;

pub use candidates_and_validation::{
    ConfidenceThresholdPolicy, DecisionValidationOutcome, DecisionValidator,
    generate_decision_candidates,
};
pub use context::{
    ContextStatus, DecisionContext, DecisionContextBuilder, DecisionContextProfile,
    GoalStatusSummary, ResourceStatus, ResponseSummary, StepSummary, ToolResultSummary,
    VerificationStatus,
};
pub use contracts::{
    AbortReason, ClarificationReason, Decision, DecisionCandidate, DecisionCandidateId,
    DecisionCategory, DecisionModel, DecisionModelArchitecture, DecisionModelCapabilities,
    DecisionModelError, DecisionPriorityTier, DecisionReasonCode, DecisionRecommendation,
    DecisionSource, ModelProfileId, ReplanReason, RetrievalQuery, RetrievalScope, ToolCapability,
    VerificationType,
};
pub use deterministic_and_hybrid::{
    AdaptiveDecisionPolicies, DeterministicDecisionEngine, DeterministicEvaluation,
    GenerativeDecisionModel, HybridDecisionConfig, HybridDecisionCoordinator,
    HybridDecisionOutcome, ProviderRerankAdapter, RerankerDecisionModel,
    SupervisedClassifierBackend, SupervisedClassifierDecisionModel,
    build_reranker_decision_model_for_provider,
};
pub use scheduling_learning_eval::{
    CandidateModelCatalogEntry, CandidatePromotionVerdict, ClassMetrics, DatasetSplit,
    DecisionBenchmarkBaseline, DecisionDataset, DecisionDatasetExample, DecisionEvalDomain,
    DecisionEvalObservation, DecisionEvaluationReport, DecisionExecutionProfile,
    DecisionLabelOrigin, DecisionResourceScheduler, DecisionTrace, SchedulingDecision,
    build_validated_decision_dataset, builtin_decision_model_candidates,
    compute_decision_evaluation_report, evaluate_candidate_promotion,
};
