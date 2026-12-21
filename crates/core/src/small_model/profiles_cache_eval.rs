//! Parts K, L, M, N & O of the Small-Model Optimization Layer (`M9` Extension):
//! - **Part K:** Model-Aware Skill & Execution Profiles
//! - **Part L:** Semantic Result Cache (project-isolated, never caching permissions),
//!   Successful Execution Patterns & Failure Pattern Database
//! - **Part M:** Resource-Aware Inference Optimization Integration (memory pressure,
//!   performance profiles, adaptive context scaling, capability-detected KV cache/offload hints,
//!   and explicit measured-vs-estimated telemetry)
//! - **Part N:** Reproducible Evaluation, Calibration & Optimization Harness (all 8 modes)
//! - **Part O:** Optional Offline Knowledge Distillation Dataset Validation & LoRA Metadata

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::chat_service::unix_timestamp_secs;
use crate::domain::{
    CapabilitySupport, HostHardwareProfile, ModelCapabilities, ProjectId, SystemStats,
};
use crate::small_model::prompt_and_memory::PromptConciseness;
use crate::small_model::skill_registry::{SkillLoadingStrategy, TaskType};
use crate::small_model::tools_workflow_recovery::FailureCategory;
use crate::subagents::HardwareConcurrencyPolicy;
use crate::tool_reliability::{
    ToolCallingReliabilityProfile, ToolDescriptionVerbosity, ToolFirstPromptStrategy,
};

// ============================================================================
// Part K — Model-Aware Skill & Execution Profiles
// ============================================================================

/// Reasoning presentation preference for a model profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningStrategy {
    #[default]
    Incremental,
    Compact,
}

/// Verification strictness level for a model profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationLevel {
    Standard,
    #[default]
    Strict,
}

/// Optional execution profile tuning orchestration to measured model behavior (Part K).
///
/// Profiles influence prompt conciseness, active skill count, and verification cadence —
/// they NEVER bypass system policies, Goal Contracts, or tool approval gates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelExecutionProfile {
    pub profile_id: String,
    pub model_pattern: String,
    pub instruction_style: PromptConciseness,
    pub reasoning_strategy: ReasoningStrategy,
    pub include_tool_examples: bool,
    pub max_active_skills: usize,
    pub preferred_loading: SkillLoadingStrategy,
    pub verification_level: VerificationLevel,
    pub prefer_deterministic_workflows: bool,
    pub skill_context_share_pct: u8,
    pub max_tools_per_turn: usize,
    pub structured_output_preferred: bool,
    pub max_recovery_retries: u32,
    pub provenance: String,
    /// Model-identity & revision-aware tool calling reliability profile (Section 9).
    #[serde(default)]
    pub tool_reliability: ToolCallingReliabilityProfile,
}

impl Default for ModelExecutionProfile {
    fn default() -> Self {
        Self::conservative_small_model()
    }
}

impl ModelExecutionProfile {
    /// Safe conservative fallback for unknown or compact local models.
    #[must_use]
    pub fn conservative_small_model() -> Self {
        Self {
            profile_id: "default:conservative-small".into(),
            model_pattern: "*".into(),
            instruction_style: PromptConciseness::Concise,
            reasoning_strategy: ReasoningStrategy::Incremental,
            include_tool_examples: true,
            max_active_skills: 2,
            preferred_loading: SkillLoadingStrategy::Progressive,
            verification_level: VerificationLevel::Strict,
            prefer_deterministic_workflows: true,
            skill_context_share_pct: 15,
            max_tools_per_turn: 8,
            structured_output_preferred: true,
            max_recovery_retries: 2,
            provenance: "builtin:fallback".into(),
            tool_reliability: ToolCallingReliabilityProfile::conservative_small_model(),
        }
    }

    /// Adapts profile parameters conservatively to detected runtime [`ModelCapabilities`].
    #[must_use]
    pub fn adapted_for_capabilities(mut self, caps: &ModelCapabilities) -> Self {
        if caps.supports_structured_output == CapabilitySupport::Unsupported {
            self.structured_output_preferred = false;
            self.tool_reliability.use_grammar_constraints_when_supported = false;
        }
        if let Some(ctx_len) = caps.context_length {
            if ctx_len <= 8_192 {
                self.max_active_skills = self.max_active_skills.min(1);
                self.skill_context_share_pct = self.skill_context_share_pct.min(12);
                self.instruction_style = PromptConciseness::Concise;
                self.tool_reliability.max_active_tools =
                    self.tool_reliability.max_active_tools.min(6);
                self.tool_reliability.description_verbosity = ToolDescriptionVerbosity::Minimal;
            } else if ctx_len >= 65_536 {
                self.max_active_skills = self.max_active_skills.max(3);
            }
        }
        self
    }
}

/// Registry resolving model-specific -> model-family -> conservative fallback profiles + overrides.
#[derive(Debug, Clone)]
pub struct ModelProfileRegistry {
    exact_overrides: HashMap<String, ModelExecutionProfile>,
    family_defaults: Vec<ModelExecutionProfile>,
    fallback: ModelExecutionProfile,
}

impl Default for ModelProfileRegistry {
    fn default() -> Self {
        Self::with_builtin_defaults()
    }
}

impl ModelProfileRegistry {
    #[must_use]
    pub fn with_builtin_defaults() -> Self {
        let family_defaults = vec![
            ModelExecutionProfile {
                profile_id: "family:gemma-4".into(),
                model_pattern: "gemma-4".into(),
                instruction_style: PromptConciseness::Concise,
                reasoning_strategy: ReasoningStrategy::Incremental,
                include_tool_examples: true,
                max_active_skills: 2,
                preferred_loading: SkillLoadingStrategy::Progressive,
                verification_level: VerificationLevel::Strict,
                prefer_deterministic_workflows: true,
                skill_context_share_pct: 15,
                max_tools_per_turn: 10,
                structured_output_preferred: true,
                max_recovery_retries: 2,
                provenance: "builtin:family-default".into(),
                tool_reliability: ToolCallingReliabilityProfile {
                    model_identity: "gemma-4".into(),
                    tool_first_strategy: ToolFirstPromptStrategy::Strict,
                    max_active_tools: 10,
                    intent_detection_threshold: 0.55,
                    max_recovery_attempts_per_step: 2,
                    ..ToolCallingReliabilityProfile::conservative_small_model()
                },
            },
            ModelExecutionProfile {
                profile_id: "family:qwen".into(),
                model_pattern: "qwen".into(),
                instruction_style: PromptConciseness::Concise,
                reasoning_strategy: ReasoningStrategy::Compact,
                include_tool_examples: true,
                max_active_skills: 3,
                preferred_loading: SkillLoadingStrategy::Progressive,
                verification_level: VerificationLevel::Strict,
                prefer_deterministic_workflows: true,
                skill_context_share_pct: 18,
                max_tools_per_turn: 12,
                structured_output_preferred: true,
                max_recovery_retries: 2,
                provenance: "builtin:family-default".into(),
                tool_reliability: ToolCallingReliabilityProfile {
                    model_identity: "qwen".into(),
                    tool_first_strategy: ToolFirstPromptStrategy::Standard,
                    max_active_tools: 12,
                    intent_detection_threshold: 0.60,
                    max_recovery_attempts_per_step: 2,
                    ..ToolCallingReliabilityProfile::conservative_small_model()
                },
            },
            ModelExecutionProfile {
                profile_id: "family:llama".into(),
                model_pattern: "llama".into(),
                instruction_style: PromptConciseness::Explicit,
                reasoning_strategy: ReasoningStrategy::Incremental,
                include_tool_examples: true,
                max_active_skills: 2,
                preferred_loading: SkillLoadingStrategy::Progressive,
                verification_level: VerificationLevel::Strict,
                prefer_deterministic_workflows: true,
                skill_context_share_pct: 15,
                max_tools_per_turn: 8,
                structured_output_preferred: true,
                max_recovery_retries: 2,
                provenance: "builtin:family-default".into(),
                tool_reliability: ToolCallingReliabilityProfile {
                    model_identity: "llama".into(),
                    tool_first_strategy: ToolFirstPromptStrategy::Strict,
                    max_active_tools: 8,
                    intent_detection_threshold: 0.54,
                    max_recovery_attempts_per_step: 2,
                    ..ToolCallingReliabilityProfile::conservative_small_model()
                },
            },
        ];
        Self {
            exact_overrides: HashMap::new(),
            family_defaults,
            fallback: ModelExecutionProfile::conservative_small_model(),
        }
    }

    /// Registers an explicit user or calibration override for an exact model identifier.
    pub fn set_user_override(&mut self, model_id: &str, profile: ModelExecutionProfile) {
        self.exact_overrides
            .insert(model_id.trim().to_ascii_lowercase(), profile);
    }

    /// Registers an override scoped to a specific `(model_id, revision)` identity.
    pub fn set_revision_override(
        &mut self,
        model_id: &str,
        revision: &str,
        mut profile: ModelExecutionProfile,
    ) {
        let rev = revision.trim();
        profile.tool_reliability.model_identity = model_id.trim().to_owned();
        profile.tool_reliability.model_revision = (!rev.is_empty()).then(|| rev.to_owned());
        let key = format!(
            "{}@{}",
            model_id.trim().to_ascii_lowercase(),
            rev.to_ascii_lowercase()
        );
        self.exact_overrides.insert(key, profile);
    }

    /// Resolves the best profile for `model_id` and adapts it to `caps`.
    #[must_use]
    pub fn resolve(
        &self,
        model_id: &str,
        caps: Option<&ModelCapabilities>,
    ) -> ModelExecutionProfile {
        self.resolve_with_revision(model_id, None, caps)
    }

    /// Resolves the best profile by `model_id@revision` -> exact `model_id` -> family -> fallback.
    #[must_use]
    pub fn resolve_with_revision(
        &self,
        model_id: &str,
        revision: Option<&str>,
        caps: Option<&ModelCapabilities>,
    ) -> ModelExecutionProfile {
        let lower = model_id.trim().to_ascii_lowercase();
        let rev_key = revision
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| format!("{lower}@{}", r.to_ascii_lowercase()));
        let mut base =
            if let Some(exact_rev) = rev_key.as_deref().and_then(|k| self.exact_overrides.get(k)) {
                exact_rev.clone()
            } else if let Some(exact) = self.exact_overrides.get(&lower) {
                exact.clone()
            } else if let Some(fam) = self
                .family_defaults
                .iter()
                .find(|p| lower.contains(&p.model_pattern.to_ascii_lowercase()))
            {
                fam.clone()
            } else {
                self.fallback.clone()
            };
        if base.tool_reliability.model_identity == "*" {
            base.tool_reliability.model_identity = model_id.trim().to_owned();
        }
        if base.tool_reliability.model_revision.is_none() {
            base.tool_reliability.model_revision = revision
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(ToOwned::to_owned);
        }
        match caps {
            Some(c) => base.adapted_for_capabilities(c),
            None => base,
        }
    }
}

// ============================================================================
// Part L — Semantic Result Cache & Reusable Execution/Failure Patterns
// ============================================================================

/// Cacheable deterministic operation categories (permission decisions are NEVER cacheable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheableOperationKind {
    RepositoryStructure,
    StaticAnalysis,
    DocumentExtraction,
    SearchResult,
    DependencyInspection,
    IntermediateComputation,
}

/// Composite cache key enforcing project isolation and input-hash verification (Part L1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResultCacheKey {
    pub project_scope: String,
    pub operation: CacheableOperationKind,
    pub resource_id: String,
    pub input_sha256: String,
}

impl ResultCacheKey {
    #[must_use]
    pub fn build(
        project_id: Option<&ProjectId>,
        operation: CacheableOperationKind,
        resource_id: &str,
        canonical_input: &str,
    ) -> Self {
        let digest = deterministic_content_fingerprint(canonical_input.as_bytes());
        Self {
            project_scope: project_id
                .map(|p| format!("project:{}", p.as_str()))
                .unwrap_or_else(|| "standalone".into()),
            operation,
            resource_id: resource_id.to_owned(),
            input_sha256: digest,
        }
    }
}

fn deterministic_content_fingerprint(bytes: &[u8]) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for &b in bytes {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0100_0000_01b3);
        h2 = h2.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(b).wrapping_add(0x517c_c1b7);
    }
    format!("{h1:016x}{h2:016x}")
}

/// Cached verified execution result with TTL and provenance (Part L1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedResultEntry {
    pub key: ResultCacheKey,
    pub payload: String,
    pub provenance: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Project-isolated, input-verified, TTL-bounded result cache (Part L1).
#[derive(Debug, Default)]
pub struct ExecutionResultCache {
    entries: HashMap<ResultCacheKey, CachedResultEntry>,
}

impl ExecutionResultCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a verified operation result (refuses empty payloads or permission-like payloads).
    pub fn put(
        &mut self,
        key: ResultCacheKey,
        payload: String,
        provenance: String,
        ttl_secs: i64,
        now_secs: i64,
    ) -> bool {
        let lower = payload.to_ascii_lowercase();
        if payload.trim().is_empty()
            || lower.contains("approval_granted")
            || lower.contains("permission_override")
        {
            return false;
        }
        let expires_at = now_secs.saturating_add(ttl_secs.max(1));
        self.entries.insert(
            key.clone(),
            CachedResultEntry {
                key,
                payload,
                provenance,
                created_at: now_secs,
                expires_at,
            },
        );
        true
    }

    /// Retrieves a cached result strictly matching project scope, resource, input hash, and TTL.
    #[must_use]
    pub fn get(&self, key: &ResultCacheKey, now_secs: i64) -> Option<&CachedResultEntry> {
        self.entries.get(key).filter(|e| e.expires_at > now_secs)
    }

    /// Invalidates all cached entries belonging to `resource_id` inside `project_scope`.
    pub fn invalidate_resource(&mut self, project_scope: &str, resource_id: &str) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|k, _| !(k.project_scope == project_scope && k.resource_id == resource_id));
        before - self.entries.len()
    }

    /// Evicts expired entries.
    pub fn prune_expired(&mut self, now_secs: i64) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, v| v.expires_at > now_secs);
        before - self.entries.len()
    }
}

/// Persisted verified execution pattern (Part L2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPatternRecord {
    pub id: String,
    pub project_id: Option<ProjectId>,
    pub task_type: TaskType,
    pub trigger_summary: String,
    pub recommended_steps: Vec<String>,
    pub skill_slugs: Vec<String>,
    pub model_id: String,
    pub verified: bool,
    pub evidence_ref: String,
    pub created_at: i64,
}

/// Persisted normalized failure -> verified recovery pattern (Part L3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailurePatternRecord {
    pub id: String,
    pub project_id: Option<ProjectId>,
    pub category: FailureCategory,
    pub signature: String,
    pub recovery_strategy: String,
    pub verified: bool,
    pub evidence_ref: String,
    pub occurrences: u32,
    pub expires_at: i64,
    pub updated_at: i64,
}

// ============================================================================
// Part M — Resource-Aware Inference Optimization Integration
// ============================================================================

/// Runtime performance profiles coordinating scheduling, context scaling, and offloading (Part M5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePerformanceProfile {
    LowMemory,
    #[default]
    Balanced,
    MaximumThroughput,
    LowLatency,
}

/// Detected host RAM/VRAM pressure band (Part M2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressureLevel {
    #[default]
    Normal,
    Elevated,
    Critical,
    TelemetryUnavailable,
}

/// Explicitly distinguishes real backend telemetry from conservative estimates (Part M6).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum TelemetryMeasurement<T> {
    Measured(T),
    Estimated(T),
}

/// Runtime profiling snapshot preserving measured vs estimated provenance (Part M6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InferenceTelemetrySnapshot {
    pub model_load_ms: Option<TelemetryMeasurement<u64>>,
    pub ttft_ms: Option<TelemetryMeasurement<u64>>,
    pub tokens_per_second: Option<TelemetryMeasurement<f64>>,
    pub vram_used_gib: Option<TelemetryMeasurement<f32>>,
    pub ram_used_gib: Option<TelemetryMeasurement<f32>>,
    pub context_size_tokens: TelemetryMeasurement<u32>,
    pub prefix_cache_stable: bool,
}

/// Capability-detected inference optimization recommendation (Part M1–M7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceOptimizationPlan {
    pub performance_profile: RuntimePerformanceProfile,
    pub memory_pressure: MemoryPressureLevel,
    pub concurrency: HardwareConcurrencyPolicy,
    pub recommended_context_length: u32,
    pub reserve_output_tokens: u32,
    pub prefer_kv_cache_quantization: bool,
    pub prefer_partial_cpu_offload: bool,
    pub prioritize_interactive_turns: bool,
    pub notes: Vec<String>,
}

/// Assesses RAM/VRAM memory pressure from live [`SystemStats`] when available, degrading safely
/// when hardware telemetry is absent (Part M2).
#[must_use]
pub fn assess_memory_pressure(
    hw: &HostHardwareProfile,
    stats: Option<&SystemStats>,
) -> MemoryPressureLevel {
    let Some(st) = stats else {
        return MemoryPressureLevel::TelemetryUnavailable;
    };
    let ram_pct = st
        .ram_used_bytes
        .and_then(|used| {
            let total_bytes = f64::from(hw.total_ram_gib) * 1024.0 * 1024.0 * 1024.0;
            if total_bytes > 0.0 {
                Some(((used as f64 / total_bytes) * 100.0) as f32)
            } else {
                None
            }
        })
        .unwrap_or(0.0);
    let gpu_pct = st
        .gpu_percent
        .or_else(|| {
            let used = st.vram_used_bytes?;
            let total = st
                .vram_total_bytes
                .map(|b| b as f64)
                .or_else(|| hw.vram_gib.map(|g| f64::from(g) * 1024.0 * 1024.0 * 1024.0))?;
            if total > 0.0 {
                Some(((used as f64 / total) * 100.0) as f32)
            } else {
                None
            }
        })
        .unwrap_or(0.0);

    if ram_pct >= 90.0 || gpu_pct >= 92.0 {
        MemoryPressureLevel::Critical
    } else if ram_pct >= 78.0 || gpu_pct >= 80.0 {
        MemoryPressureLevel::Elevated
    } else {
        MemoryPressureLevel::Normal
    }
}

/// Computes a capability-detected, hardware-aware inference plan without hardcoding GPU vendors (Part M).
#[must_use]
pub fn recommend_inference_plan(
    hw: &HostHardwareProfile,
    stats: Option<&SystemStats>,
    caps: &ModelCapabilities,
    profile: RuntimePerformanceProfile,
    backend_supports_kv_quant: bool,
) -> InferenceOptimizationPlan {
    let pressure = assess_memory_pressure(hw, stats);
    let mut concurrency = HardwareConcurrencyPolicy::from_hardware(hw);
    let mut notes = Vec::new();

    if matches!(
        pressure,
        MemoryPressureLevel::Elevated | MemoryPressureLevel::Critical
    ) {
        concurrency.max_concurrent_local_inference = 1;
        concurrency.max_concurrent_io_subagents = concurrency.max_concurrent_io_subagents.min(2);
        notes.push("Memory pressure elevated: constrained concurrent background work.".into());
    }

    let model_max_ctx = caps.context_length.unwrap_or(8_192);
    let vram = hw.vram_gib.unwrap_or(0.0);
    let hardware_safe_ctx: u32 = if vram >= 24.0 {
        32_768
    } else if vram >= 12.0 {
        16_384
    } else if vram >= 6.0 {
        8_192
    } else {
        4_096
    };

    let target_ctx = match profile {
        RuntimePerformanceProfile::LowMemory => hardware_safe_ctx.min(4_096),
        RuntimePerformanceProfile::LowLatency => hardware_safe_ctx.min(8_192),
        RuntimePerformanceProfile::Balanced => hardware_safe_ctx,
        RuntimePerformanceProfile::MaximumThroughput => hardware_safe_ctx.saturating_mul(2),
    };
    let scaled_ctx = match pressure {
        MemoryPressureLevel::Critical => (target_ctx / 2).max(2_048),
        MemoryPressureLevel::Elevated => ((target_ctx * 3) / 4).max(2_048),
        _ => target_ctx,
    }
    .min(model_max_ctx);

    let reserve_output_tokens = (scaled_ctx / 5).clamp(512, 2_048);
    let prefer_kv_cache_quantization = backend_supports_kv_quant
        && (matches!(
            profile,
            RuntimePerformanceProfile::LowMemory | RuntimePerformanceProfile::Balanced
        ) || matches!(
            pressure,
            MemoryPressureLevel::Elevated | MemoryPressureLevel::Critical
        ));
    let prefer_partial_cpu_offload =
        vram > 0.0 && vram <= 8.0 && matches!(pressure, MemoryPressureLevel::Critical);

    if prefer_partial_cpu_offload {
        notes.push(
            "VRAM critical on <=8 GiB GPU: recommend partial CPU layer offload (expect slower throughput)."
                .into(),
        );
    }

    InferenceOptimizationPlan {
        performance_profile: profile,
        memory_pressure: pressure,
        concurrency,
        recommended_context_length: scaled_ctx,
        reserve_output_tokens,
        prefer_kv_cache_quantization,
        prefer_partial_cpu_offload,
        prioritize_interactive_turns: true,
        notes,
    }
}

// ============================================================================
// Part N — Evaluation, Calibration & Optimization Harness
// ============================================================================

/// All 8 controlled experiment modes defined in Part N2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalMode {
    Baseline,
    SkillExperiment,
    CompositionExperiment,
    PromptExperiment,
    WorkflowExperiment,
    ProfileExperiment,
    RecoveryExperiment,
    ContextExperiment,
}

/// One reproducible evaluation scenario (Part N1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalScenario {
    pub id: String,
    pub dataset_version: String,
    pub task_type: TaskType,
    pub prompt: String,
    pub expected_checks: Vec<String>,
    pub context_limit_tokens: usize,
}

/// Measured objective metrics for one controlled evaluation run (Part N3).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalMetrics {
    pub completed: bool,
    pub correctness_score: f32,
    pub tool_selection_accuracy: f32,
    pub tool_arg_validity: f32,
    pub constraint_compliance: f32,
    pub goal_preserved: bool,
    pub verification_passed: bool,
    pub recovery_succeeded: bool,
    pub retry_count: u32,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub skill_overhead_tokens: u32,
    pub latency_ms: u64,
    pub ttft_ms: u64,
    pub context_overflow_count: u32,
}

/// Reproducible controlled experiment run record (Part N2 & N5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalRunRecord {
    pub scenario_id: String,
    pub dataset_version: String,
    pub mode: EvalMode,
    pub model_id: String,
    pub quantization: String,
    pub metrics: EvalMetrics,
    pub recorded_at: i64,
}

/// Controlled A/B comparison distinguishing real quality improvements from token/latency bloat (Part N5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalComparisonReport {
    pub scenario_id: String,
    pub model_id: String,
    pub baseline_mode: EvalMode,
    pub experiment_mode: EvalMode,
    pub correctness_delta: f32,
    pub constraint_delta: f32,
    pub token_overhead_delta: i64,
    pub latency_delta_ms: i64,
    pub verified_improvement: bool,
    pub regression_detected: bool,
    pub summary: String,
}

/// Compares a controlled `experiment` against `baseline` under identical scenario/model/quantization.
#[must_use]
pub fn compare_eval_runs(
    baseline: &EvalRunRecord,
    experiment: &EvalRunRecord,
) -> EvalComparisonReport {
    let correctness_delta =
        experiment.metrics.correctness_score - baseline.metrics.correctness_score;
    let constraint_delta =
        experiment.metrics.constraint_compliance - baseline.metrics.constraint_compliance;
    let base_tokens =
        i64::from(baseline.metrics.input_tokens) + i64::from(baseline.metrics.output_tokens);
    let exp_tokens =
        i64::from(experiment.metrics.input_tokens) + i64::from(experiment.metrics.output_tokens);
    let token_overhead_delta = exp_tokens - base_tokens;
    let latency_delta_ms =
        experiment.metrics.latency_ms as i64 - baseline.metrics.latency_ms as i64;

    let completion_regressed = baseline.metrics.completed && !experiment.metrics.completed;
    let verification_regressed =
        baseline.metrics.verification_passed && !experiment.metrics.verification_passed;
    let goal_regressed = baseline.metrics.goal_preserved && !experiment.metrics.goal_preserved;
    let regression_detected = completion_regressed
        || verification_regressed
        || goal_regressed
        || correctness_delta < -0.05
        || constraint_delta < -0.05;

    // An optimization is NOT an improvement merely because output got longer; it must improve
    // actual completion/correctness/verification or reduce tokens/retries without regressing quality.
    let quality_improved = (!baseline.metrics.completed && experiment.metrics.completed)
        || (!baseline.metrics.verification_passed && experiment.metrics.verification_passed)
        || correctness_delta >= 0.05
        || constraint_delta >= 0.05;
    let efficiency_improved =
        !regression_detected && correctness_delta >= -0.01 && token_overhead_delta < -50;
    let verified_improvement = !regression_detected && (quality_improved || efficiency_improved);

    let summary = if regression_detected {
        format!(
            "REGRESSION ({:?} vs {:?}): correctness {:+.2}, constraints {:+.2}, tokens {:+}",
            experiment.mode,
            baseline.mode,
            correctness_delta,
            constraint_delta,
            token_overhead_delta
        )
    } else if verified_improvement {
        format!(
            "IMPROVED ({:?} vs {:?}): correctness {:+.2}, constraints {:+.2}, tokens {:+}",
            experiment.mode,
            baseline.mode,
            correctness_delta,
            constraint_delta,
            token_overhead_delta
        )
    } else {
        format!(
            "NEUTRAL ({:?} vs {:?}): correctness {:+.2}, tokens {:+}",
            experiment.mode, baseline.mode, correctness_delta, token_overhead_delta
        )
    };

    EvalComparisonReport {
        scenario_id: baseline.scenario_id.clone(),
        model_id: baseline.model_id.clone(),
        baseline_mode: baseline.mode,
        experiment_mode: experiment.mode,
        correctness_delta,
        constraint_delta,
        token_overhead_delta,
        latency_delta_ms,
        verified_improvement,
        regression_detected,
        summary,
    }
}

/// Empirically calibrated model capability profile computed from actual eval runs (Part N4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCalibrationProfile {
    pub model_id: String,
    pub sample_count: usize,
    pub instruction_following_rate: f32,
    pub tool_calling_accuracy: f32,
    pub verification_pass_rate: f32,
    pub recovery_effectiveness: f32,
    pub overflow_rate: f32,
    pub calibrated_at: i64,
}

/// Builds a [`ModelCalibrationProfile`] strictly from measured [`EvalRunRecord`]s (Part N4).
#[must_use]
pub fn calibrate_model_from_runs(
    model_id: &str,
    runs: &[EvalRunRecord],
) -> ModelCalibrationProfile {
    let matching: Vec<&EvalRunRecord> = runs
        .iter()
        .filter(|r| r.model_id.eq_ignore_ascii_case(model_id))
        .collect();
    let n = matching.len();
    if n == 0 {
        return ModelCalibrationProfile {
            model_id: model_id.to_owned(),
            sample_count: 0,
            instruction_following_rate: 0.0,
            tool_calling_accuracy: 0.0,
            verification_pass_rate: 0.0,
            recovery_effectiveness: 0.0,
            overflow_rate: 0.0,
            calibrated_at: unix_timestamp_secs(),
        };
    }
    let nf = n as f32;
    let instr = matching
        .iter()
        .map(|r| r.metrics.constraint_compliance)
        .sum::<f32>()
        / nf;
    let tools = matching
        .iter()
        .map(|r| (r.metrics.tool_selection_accuracy + r.metrics.tool_arg_validity) * 0.5)
        .sum::<f32>()
        / nf;
    let verif = matching
        .iter()
        .filter(|r| r.metrics.verification_passed)
        .count() as f32
        / nf;
    let recov = matching
        .iter()
        .filter(|r| r.metrics.recovery_succeeded)
        .count() as f32
        / nf;
    let overflow = matching
        .iter()
        .filter(|r| r.metrics.context_overflow_count > 0)
        .count() as f32
        / nf;

    ModelCalibrationProfile {
        model_id: model_id.to_owned(),
        sample_count: n,
        instruction_following_rate: instr,
        tool_calling_accuracy: tools,
        verification_pass_rate: verif,
        recovery_effectiveness: recov,
        overflow_rate: overflow,
        calibrated_at: unix_timestamp_secs(),
    }
}

// ============================================================================
// Part O — Optional Offline Knowledge Distillation & LoRA Metadata
// ============================================================================

/// One normalized `ToolCall` -> `ToolResult` step for multi-turn tool-calling specialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistillationToolStep {
    pub tool_call_id: String,
    pub tool_name: String,
    pub arguments_json: String,
    pub result_content: String,
    pub is_error: bool,
}

/// One validated teacher-generated example for optional offline specialization (Part O).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistillationExample {
    pub id: String,
    pub specialization_area: String,
    pub prompt: String,
    pub expected_output: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_steps: Vec<DistillationToolStep>,
    pub teacher_model: String,
    pub verified: bool,
}

/// Optional LoRA adapter metadata with explicit base-model compatibility checks (Part O).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoraAdapterMetadata {
    pub adapter_id: String,
    pub base_model_id: String,
    pub specialization_area: String,
    pub rank: u16,
    pub dataset_version: String,
}

impl LoraAdapterMetadata {
    /// Checks whether a runtime advertising `supported_base_model` and `supports_lora` can load this adapter.
    #[must_use]
    pub fn is_compatible_with(&self, active_model_id: &str, runtime_supports_lora: bool) -> bool {
        runtime_supports_lora
            && self
                .base_model_id
                .eq_ignore_ascii_case(active_model_id.trim())
    }
}

/// Optional offline specialization dataset (Part O).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistillationDataset {
    pub dataset_version: String,
    pub provenance: String,
    pub examples: Vec<DistillationExample>,
}

/// Validation report detecting duplicates, unverified items, and contradictory outputs (Part O).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistillationValidationReport {
    pub valid_count: usize,
    pub unverified_ids: Vec<String>,
    pub duplicate_ids: Vec<String>,
    pub contradictory_prompts: Vec<String>,
}

#[must_use]
pub fn validate_distillation_dataset(
    dataset: &DistillationDataset,
) -> DistillationValidationReport {
    let mut seen_pairs: HashSet<(String, String)> = HashSet::new();
    let mut prompt_to_output: BTreeMap<String, String> = BTreeMap::new();
    let mut unverified_ids = Vec::new();
    let mut duplicate_ids = Vec::new();
    let mut contradictory_prompts = Vec::new();
    let mut valid_count = 0usize;

    for ex in &dataset.examples {
        if !ex.verified || ex.teacher_model.trim().is_empty() {
            unverified_ids.push(ex.id.clone());
            continue;
        }
        let norm_prompt = ex.prompt.trim().to_ascii_lowercase();
        let norm_out = ex.expected_output.trim().to_owned();
        if !seen_pairs.insert((norm_prompt.clone(), norm_out.clone())) {
            duplicate_ids.push(ex.id.clone());
            continue;
        }
        if let Some(prev_out) = prompt_to_output.get(&norm_prompt)
            && prev_out != &norm_out
        {
            contradictory_prompts.push(ex.id.clone());
            continue;
        }
        prompt_to_output.insert(norm_prompt, norm_out);
        valid_count += 1;
    }

    DistillationValidationReport {
        valid_count,
        unverified_ids,
        duplicate_ids,
        contradictory_prompts,
    }
}
