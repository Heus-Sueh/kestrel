//! Small-Model Optimization & Adaptive Skill Orchestration Engine (`M9` Extension).
//!
//! Coordinates Parts A–O across `kestrel-core` using deterministic Rust orchestration,
//! progressive Skill loading, prefix-stable prompt construction, runtime-owned Structured
//! Working Memory, tool affordance/error normalization, deterministic workflows, targeted
//! failure recovery, independent completion verification, model-aware profiles, project-isolated
//! result caching, resource-aware inference planning, and reproducible evaluation harnesses.

pub mod profiles_cache_eval;
pub mod prompt_and_memory;
pub mod skill_registry;
pub mod tools_workflow_recovery;

use serde::{Deserialize, Serialize};

pub use profiles_cache_eval::{
    CacheableOperationKind, CachedResultEntry, DistillationDataset, DistillationExample,
    DistillationToolStep, DistillationValidationReport, EvalComparisonReport, EvalMetrics,
    EvalMode, EvalRunRecord, EvalScenario, ExecutionPatternRecord, ExecutionResultCache,
    FailurePatternRecord, InferenceOptimizationPlan, InferenceTelemetrySnapshot,
    LoraAdapterMetadata, MemoryPressureLevel, ModelCalibrationProfile, ModelExecutionProfile,
    ModelProfileRegistry, ReasoningStrategy, ResultCacheKey, RuntimePerformanceProfile,
    TelemetryMeasurement, VerificationLevel, assess_memory_pressure, calibrate_model_from_runs,
    compare_eval_runs, recommend_inference_plan, validate_distillation_dataset,
};
pub use prompt_and_memory::{
    AdaptivePromptBundle, AdaptivePromptInput, ExecutionPhase, ModelAssumption, PromptConciseness,
    PromptSectionProvenance, StructuredWorkingMemory, TaskExecutionTemplate, VerifiedFact,
    WorkingMemoryError, WorkingMemoryEvidence, WorkingMemoryFailureState,
    builtin_template_for_task, compose_adaptive_prompt,
};
pub use skill_registry::{
    LoadedSkillReference, MIN_HISTORICAL_EVAL_SAMPLES, ProgressiveSkillLoader,
    ResolvedSelectedSkill, SKILL_MANIFEST_SCHEMA_VERSION, SkillCompositionConflict,
    SkillCompositionReport, SkillHistoricalStats, SkillLoadLevel, SkillLoadingStrategy,
    SkillManifestIssue, SkillMetadataManifest, SkillProvenance, SkillRankingWeights,
    SkillResolutionWarning, SkillScoreBreakdown, SkillSelectionOrigin, SkillSelectionPolicy,
    SkillSelectionReport, TaskClassification, TaskComplexity, TaskType, classify_task,
    compose_skills, parse_skill_manifest_yaml, select_and_resolve_skills, validate_skill_manifest,
};
pub use tools_workflow_recovery::{
    AdaptiveRetryPolicy, CompletionVerificationReport, DeterministicWorkflow, FailureCategory,
    FilteredToolOutput, NormalizedToolError, RetryBudgetTracker, RetryDecision,
    TargetedRepairPacket, VerificationCheck, WorkflowApprovalGate, WorkflowExecutionReport,
    WorkflowStep, WorkflowStepExecutor, WorkflowStepOutcome, WorkflowStepState,
    build_targeted_repair_packet, classify_failure, filter_tool_output, normalize_tool_error,
    optimize_tools_for_task, run_deterministic_workflow, verify_completion_evidence,
};

/// Compact per-turn observability snapshot surfaced in Context Inspector / Advanced Mode (Part Q).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmallModelTurnReport {
    pub task_type: TaskType,
    pub complexity: TaskComplexity,
    pub model_profile_id: String,
    pub selected_skills: Vec<String>,
    pub loaded_references: Vec<String>,
    pub conflict_count: usize,
    pub deduplicated_lines: usize,
    pub template_used: Option<String>,
    pub working_memory_phase: Option<ExecutionPhase>,
    pub skill_tokens: usize,
}
