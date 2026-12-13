//! Tool Call Reliability & Structural Recovery engine for `kestrel-core`.
//!
//! Core principle: **The model proposes actions; Kestrel validates, authorizes, recovers,
//! and executes them.**
//!
//! Modules:
//! - [`contracts`]: Typed intent categories, response classifications, backend tool-choice
//!   capabilities, model reliability profiles, and privacy-safe observability events.
//! - [`intent_detector`]: Deterministic multi-signal Tool Intent Detection Engine (EN + PT +
//!   extensible language packs) with rigorous False Positive Prevention.
//! - [`validator`]: Structural Tool Call Validator (reusing `structured::validate_json_against_schema`),
//!   Streaming Tool Call Tracker (duplicate prevention), and Compact Tool Schema Optimizer.
//! - [`recovery`]: Tool Intent & Execution Mismatch Detector, bounded Recovery Controller,
//!   trusted-schema Recovery Prompt Builder, and backend-aware forced tool choice selection.
//! - [`metrics_eval`]: Observability metrics separating initial vs recovery-assisted success
//!   and deterministic multi-strategy evaluation harness.

pub mod contracts;
pub mod intent_detector;
pub mod metrics_eval;
pub mod recovery;
pub mod validator;

pub use contracts::{
    BackendToolCapabilities, ToolCallingReliabilityProfile, ToolChoiceCapability, ToolChoiceMode,
    ToolDescriptionVerbosity, ToolFirstPromptStrategy, ToolIntentCategory, ToolReliabilityEvent,
    ToolResponseClassification, default_category_retry_budgets, infer_tool_capabilities,
    matching_tools_for_category,
};
pub use intent_detector::{
    IntentDetectionContext, IntentLanguagePack, IntentPatternRegistry, IntentPatternRule,
    IntentScoringConfig, SuppressionReason, ToolIntentDetection, ToolIntentDetector,
};
pub use metrics_eval::{
    StrategyEvaluationReport, ToolReliabilityEvalCase, ToolReliabilityMetrics,
    ToolReliabilityStrategy, compare_tool_reliability_strategies,
};
pub use recovery::{
    RecoveryDeclinedReason, RecoveryDirective, RecoveryPolicy, RecoveryStrategyKind,
    ToolCallRecoveryController, ToolIntentMismatchDetector, ToolIntentMismatchRecord,
    build_trusted_recovery_prompt, constrained_argument_format_for_tool,
    select_backend_tool_choice,
};
pub use validator::{
    CompactToolSchemaOptimizer, SingleToolCallValidation, StreamingToolCallTracker,
    StructuralToolCallValidator, ToolCallValidationReport, canonical_call_signature,
};
