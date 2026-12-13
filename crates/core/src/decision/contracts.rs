//! Provider-independent core contracts for Kestrel's Hybrid Decision Intelligence Layer
//! (Sections 1, 2, 4.3, 5.1 & 8.3).
//!
//! Core principle: **The Primary LLM reasons and generates. The Decision Layer recommends
//! and selects. The Deterministic Runtime validates and executes. The Verification Engine
//! establishes whether the result is correct.**

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::domain::{ModelId, new_ulid};
use crate::ports::BoxFuture;
use crate::tool_reliability::ToolIntentCategory;

/// Stable identifier for a Kestrel-generated [`DecisionCandidate`].
///
/// Decision Models MUST select from candidate IDs created by Kestrel — never invent
/// arbitrary executable operations.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DecisionCandidateId(pub String);

impl DecisionCandidateId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DecisionCandidateId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Capability reference bound to registered `ToolRegistry` capabilities rather than raw
/// model-invented tool names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ToolCapability {
    pub category: ToolIntentCategory,
    /// Optional registered qualified tool name resolved from `ToolRegistry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_tool_name: Option<String>,
}

impl ToolCapability {
    #[must_use]
    pub fn for_category(category: ToolIntentCategory) -> Self {
        Self {
            category,
            qualified_tool_name: None,
        }
    }

    #[must_use]
    pub fn with_tool(category: ToolIntentCategory, qualified_tool_name: impl Into<String>) -> Self {
        Self {
            category,
            qualified_tool_name: Some(qualified_tool_name.into()),
        }
    }
}

/// Bounded structured query for context or project knowledge retrieval.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RetrievalQuery {
    pub scope: RetrievalScope,
    pub query: String,
    pub max_items: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalScope {
    ConversationHistory,
    ProjectKnowledge,
    HybridSearch,
}

/// Reason a replan is requested.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplanReason {
    ToolUnavailable,
    RepeatedStepFailure,
    BlockedDependency,
    GoalDriftDetected,
    StrategyExhausted,
}

/// Independent verification check requested before completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationType {
    RunTests,
    ValidateSchema,
    InspectArtifacts,
    VerifyToolExecution,
    CheckCompletionCriteria,
}

/// Identifier for a target `ModelExecutionProfile` (integrates with M9/M12).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelProfileId(pub String);

impl ModelProfileId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Reason user clarification or approval is required.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClarificationReason {
    PendingUserApproval,
    AmbiguousRequirements,
    LowDecisionConfidence,
    MissingRequiredInput,
}

/// Reason execution should be aborted safely.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortReason {
    PermissionDenied,
    GoalContractViolated,
    RecoveryBudgetExhausted,
    ExecutionLoopDetected,
    UserCancelled,
    ResourceExhausted,
}

/// High-level functional grouping of decisions (Section 2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionCategory {
    ActionSelection,
    ToolSelection,
    ExecutionControl,
    Recovery,
    ContextManagement,
    Verification,
}

/// Primary operational decisions coordinated by the Hybrid Decision Layer (Section 2.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    ContinueReasoning,
    InvokeTool { capability: ToolCapability },
    RecoverToolCall { capability: ToolCapability },
    RetrieveContext { query: RetrievalQuery },
    CompactContext,
    Replan { reason: ReplanReason },
    Verify { verification_type: VerificationType },
    ChangeModel { target_profile: ModelProfileId },
    AskUser { reason: ClarificationReason },
    Complete,
    Abort { reason: AbortReason },
}

impl Decision {
    /// Stable short label for confusion matrices, metrics, and Advanced Mode traces.
    #[must_use]
    pub const fn kind_label(&self) -> &'static str {
        match self {
            Self::ContinueReasoning => "continue_reasoning",
            Self::InvokeTool { .. } => "invoke_tool",
            Self::RecoverToolCall { .. } => "recover_tool_call",
            Self::RetrieveContext { .. } => "retrieve_context",
            Self::CompactContext => "compact_context",
            Self::Replan { .. } => "replan",
            Self::Verify { .. } => "verify",
            Self::ChangeModel { .. } => "change_model",
            Self::AskUser { .. } => "ask_user",
            Self::Complete => "complete",
            Self::Abort { .. } => "abort",
        }
    }

    #[must_use]
    pub const fn category(&self) -> DecisionCategory {
        match self {
            Self::ContinueReasoning | Self::Complete => DecisionCategory::ActionSelection,
            Self::InvokeTool { .. } => DecisionCategory::ToolSelection,
            Self::RecoverToolCall { .. } => DecisionCategory::Recovery,
            Self::RetrieveContext { .. } | Self::CompactContext => {
                DecisionCategory::ContextManagement
            }
            Self::Replan { .. }
            | Self::ChangeModel { .. }
            | Self::AskUser { .. }
            | Self::Abort { .. } => DecisionCategory::ExecutionControl,
            Self::Verify { .. } => DecisionCategory::Verification,
        }
    }
}

/// Strict 7-tier decision priority hierarchy (Section 4.3).
/// Lower numeric value = higher authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPriorityTier {
    /// 1. System and security policies.
    SystemSecurityPolicy = 1,
    /// 2. Explicit user approval requirements.
    UserApprovalRequirement = 2,
    /// 3. Goal Contract invariants.
    GoalContractInvariant = 3,
    /// 4. Execution integrity and resource safety.
    ExecutionIntegrityAndResourceSafety = 4,
    /// 5. Required workflow dependencies & verification gates.
    RequiredWorkflowDependency = 5,
    /// 6. Lightweight Decision Model recommendations.
    DecisionModelRecommendation = 6,
    /// 7. Optional optimization preferences.
    OptionalOptimizationPreference = 7,
}

/// A finite, Kestrel-generated candidate decision eligible for evaluation & ranking (Section 7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionCandidate {
    pub id: DecisionCandidateId,
    pub decision: Decision,
    pub label: String,
    pub rationale: String,
    pub priority_tier: DecisionPriorityTier,
    pub requires_approval: bool,
    pub estimated_cost_units: u16,
    /// Compact text representation scored by reranker / classifier / generative decision models.
    pub model_description: String,
}

/// Structured machine-readable reason codes explaining why a decision was selected or rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionReasonCode {
    PolicyDenied,
    GoalContractViolation,
    PendingUserApproval,
    ContextBudgetExceeded,
    ToolUnavailable,
    RecoveryBudgetExhausted,
    LoopDetected,
    MissingStructuralToolCall,
    MalformedToolCall,
    InvalidToolArguments,
    RequiredVerificationPending,
    AllCriteriaVerified,
    BlockedPlanDependency,
    ResourcePressure,
    ModelRankedTop,
    ModelClassified,
    ModelStructuredChoice,
    ModelAbstained,
    ModelUnavailableFallback,
    ModelTimeoutFallback,
    ModelInvalidOutputFallback,
    LowConfidenceFallback,
    AdaptiveHistoricalPreference,
    SubagentScopeEnforced,
}

/// Provenance of the selected decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSource {
    DeterministicRule,
    DeterministicFallback,
    RerankerModel,
    SupervisedClassifierModel,
    GenerativeDecisionModel,
    HumanApproved,
}

/// Recommendation returned by a [`DecisionModel`] (Section 8.3).
///
/// Always references a `candidate_id` created by Kestrel (or `abstain = true`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRecommendation {
    pub candidate_id: Option<DecisionCandidateId>,
    /// Raw architecture-specific score (NOT assumed to be a calibrated probability).
    pub raw_score: Option<f32>,
    /// Optional architecture-calibrated confidence (`0.0..=1.0`), when calibrated on held-out data.
    pub confidence: Option<f32>,
    pub abstain: bool,
    pub reason_codes: Vec<DecisionReasonCode>,
    pub model_id: Option<ModelId>,
    pub model_revision: Option<String>,
    pub requires_clarification: bool,
    /// Ranked candidate scores for auditability & MRR metrics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranked_scores: Vec<(DecisionCandidateId, f32)>,
}

impl DecisionRecommendation {
    #[must_use]
    pub fn abstain(
        model_id: Option<ModelId>,
        reason: DecisionReasonCode,
        ranked_scores: Vec<(DecisionCandidateId, f32)>,
    ) -> Self {
        Self {
            candidate_id: None,
            raw_score: None,
            confidence: None,
            abstain: true,
            reason_codes: vec![reason],
            model_id,
            model_revision: None,
            requires_clarification: false,
            ranked_scores,
        }
    }
}

/// Supported specialized Decision Model architectures (Section 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionModelArchitecture {
    CrossEncoderReranker,
    SupervisedClassifier,
    LightweightGenerative,
}

/// Declared capabilities & hardware preferences of a [`DecisionModel`] implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionModelCapabilities {
    pub model_id: ModelId,
    pub revision: Option<String>,
    pub architecture: DecisionModelArchitecture,
    pub supports_multilingual_pt_en: bool,
    pub supports_cpu_inference: bool,
    pub supports_gpu_inference: bool,
    pub estimated_memory_mib: u32,
    pub max_context_tokens: usize,
    pub supports_structured_schema: bool,
    /// True only when scores have been empirically calibrated on held-out Kestrel eval data.
    pub scores_are_calibrated_probabilities: bool,
}

/// Typed failure emitted by [`DecisionModel::evaluate`].
#[derive(Debug, Error)]
pub enum DecisionModelError {
    #[error("decision model unavailable: {0}")]
    Unavailable(String),
    #[error("decision model timed out after {timeout_ms} ms")]
    Timeout { timeout_ms: u64 },
    #[error("decision model cancelled")]
    Cancelled,
    #[error("decision model returned invalid output: {0}")]
    InvalidOutput(String),
    #[error("decision model inference error: {0}")]
    Inference(String),
}

/// Provider-independent interface for specialized Decision Models (Section 5.1).
///
/// Uses `BoxFuture` to stay dyn-compatible with Kestrel's port trait conventions.
pub trait DecisionModel: Send + Sync {
    fn capabilities(&self) -> DecisionModelCapabilities;

    fn evaluate<'a>(
        &'a self,
        context: &'a crate::decision::context::DecisionContext,
        candidates: &'a [DecisionCandidate],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DecisionRecommendation, DecisionModelError>>;
}
