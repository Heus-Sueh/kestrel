//! Resource-Aware Decision Scheduling, Decision Traces & Validated Dataset Generation,
//! Candidate Model Specifications, and Multi-Baseline Evaluation Harness
//! (Sections 6, 10, 11 & 12).

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::chat_service::unix_timestamp_secs;
use crate::decision::context::DecisionContext;
use crate::decision::contracts::{
    Decision, DecisionCandidateId, DecisionModelArchitecture, DecisionModelCapabilities,
    DecisionReasonCode, DecisionSource,
};
use crate::decision::deterministic_and_hybrid::DeterministicEvaluation;
use crate::domain::{HostHardwareProfile, ModelId, ProjectId, new_ulid};
use crate::small_model::MemoryPressureLevel;

// ============================================================================
// Section 12 — Resource-Aware Decision Scheduling
// ============================================================================

/// Execution profiles governing Decision Model scheduling & memory budgets (Section 12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionExecutionProfile {
    LowMemory,
    #[default]
    Balanced,
    LowLatency,
    MaximumThroughput,
}

/// Result of checking whether a Decision Model should run on CPU, GPU, or defer to rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulingDecision {
    AllowCpu,
    AllowGpu,
    DeferToDeterministic { reason: String },
}

/// Hardware-aware scheduler preventing VRAM/RAM contention with the Primary LLM (Section 12).
#[derive(Debug, Clone)]
pub struct DecisionResourceScheduler {
    pub profile: DecisionExecutionProfile,
    pub hardware: Option<HostHardwareProfile>,
    pub sequential_only_default: bool,
    pub loaded_decision_model: Option<ModelId>,
    deterministic_cache: HashMap<u64, DeterministicEvaluation>,
    max_cache_entries: usize,
}

impl Default for DecisionResourceScheduler {
    fn default() -> Self {
        Self::new(DecisionExecutionProfile::Balanced, None)
    }
}

impl DecisionResourceScheduler {
    #[must_use]
    pub fn new(profile: DecisionExecutionProfile, hardware: Option<HostHardwareProfile>) -> Self {
        Self {
            profile,
            hardware,
            sequential_only_default: true,
            loaded_decision_model: None,
            deterministic_cache: HashMap::new(),
            max_cache_entries: 128,
        }
    }

    /// Decides whether `model_caps` can run safely right now given current hardware & pressure.
    #[must_use]
    pub fn check_schedule(
        &self,
        ctx: &DecisionContext,
        model_caps: &DecisionModelCapabilities,
    ) -> SchedulingDecision {
        // 1. Critical memory pressure -> always defer to deterministic rules (unload specialized models).
        if ctx.resource_status.memory_pressure == MemoryPressureLevel::Critical {
            return SchedulingDecision::DeferToDeterministic {
                reason: "critical memory pressure; deferring to deterministic rules".to_owned(),
            };
        }

        // 2. LowMemory profile avoids loading heavy decision models (> 512 MiB) or under Elevated pressure.
        if self.profile == DecisionExecutionProfile::LowMemory
            && (ctx.resource_status.memory_pressure != MemoryPressureLevel::Normal
                || model_caps.estimated_memory_mib > 512)
        {
            return SchedulingDecision::DeferToDeterministic {
                reason: "LowMemory profile restricts decision model footprint".to_owned(),
            };
        }

        // 3. Respect sequential-by-default constraint: do NOT run concurrent local GPU inference
        // alongside an active Primary LLM stream on constrained hardware (<= 16 GiB VRAM).
        let vram_gib = self
            .hardware
            .as_ref()
            .and_then(|h| h.vram_gib)
            .or_else(|| {
                ctx.resource_status
                    .vram_total_mib
                    .map(|mib| (mib as f32) / 1024.0)
            })
            .unwrap_or(8.0);
        let constrained_vram = vram_gib <= 16.0_f32;

        if self.sequential_only_default
            && ctx.resource_status.active_local_inferences > 0
            && constrained_vram
        {
            if model_caps.supports_cpu_inference {
                return SchedulingDecision::AllowCpu;
            }
            return SchedulingDecision::DeferToDeterministic {
                reason: "sequential-only constraint prevents concurrent GPU contention".to_owned(),
            };
        }

        // 4. Prefer CPU on constrained GPUs or LowLatency when CPU is supported to avoid GPU swap.
        if model_caps.supports_cpu_inference
            && (constrained_vram || self.profile == DecisionExecutionProfile::LowLatency)
        {
            return SchedulingDecision::AllowCpu;
        }

        if model_caps.supports_gpu_inference && !constrained_vram {
            SchedulingDecision::AllowGpu
        } else if model_caps.supports_cpu_inference {
            SchedulingDecision::AllowCpu
        } else {
            SchedulingDecision::DeferToDeterministic {
                reason: "no compatible CPU/GPU execution backend available".to_owned(),
            }
        }
    }

    /// Marks specialized decision model as unloaded when memory pressure rises.
    pub fn unload_if_under_pressure(&mut self, pressure: MemoryPressureLevel) -> bool {
        if matches!(
            pressure,
            MemoryPressureLevel::Elevated | MemoryPressureLevel::Critical
        ) && self.loaded_decision_model.is_some()
        {
            self.loaded_decision_model = None;
            return true;
        }
        false
    }

    #[must_use]
    pub fn get_cached_deterministic(&self, state_fp: u64) -> Option<DeterministicEvaluation> {
        self.deterministic_cache.get(&state_fp).cloned()
    }

    pub fn put_cached_deterministic(&mut self, state_fp: u64, eval: DeterministicEvaluation) {
        if self.deterministic_cache.len() >= self.max_cache_entries {
            self.deterministic_cache.clear();
        }
        self.deterministic_cache.insert(state_fp, eval);
    }

    pub fn invalidate_cache(&mut self) {
        self.deterministic_cache.clear();
    }
}

// ============================================================================
// Section 10 — Decision Traces, Dataset Quality & Optional Distillation Gating
// ============================================================================

/// Provenance classification of a label in a decision dataset (Section 10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionLabelOrigin {
    HumanApproved,
    DeterministicVerified,
    TeacherValidated,
    AutomaticUnverified,
}

/// Structured auditable trace of a single decision point (Section 10.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionTrace {
    pub trace_id: String,
    pub timestamp: i64,
    pub project_id: Option<ProjectId>,
    pub state_fingerprint: u64,
    pub context_snapshot: DecisionContext,
    pub available_candidates: Vec<DecisionCandidateId>,
    pub selected_candidate: Option<DecisionCandidateId>,
    pub selected_decision: Decision,
    pub source: DecisionSource,
    pub model_id: Option<ModelId>,
    pub model_revision: Option<String>,
    pub model_score: Option<f32>,
    pub validation_passed: bool,
    pub reason_codes: Vec<DecisionReasonCode>,
    pub execution_succeeded: Option<bool>,
    pub verification_evidence_present: bool,
    pub label_origin: DecisionLabelOrigin,
    pub latency_ms: u64,
    pub extra_tokens: usize,
    pub final_task_succeeded: Option<bool>,
}

impl DecisionTrace {
    #[expect(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        ctx: &DecisionContext,
        available_candidates: Vec<DecisionCandidateId>,
        selected_candidate: Option<DecisionCandidateId>,
        selected_decision: Decision,
        source: DecisionSource,
        model_id: Option<ModelId>,
        model_revision: Option<String>,
        model_score: Option<f32>,
        validation_passed: bool,
        reason_codes: Vec<DecisionReasonCode>,
        latency_ms: u64,
        extra_tokens: usize,
    ) -> Self {
        let label_origin = match source {
            DecisionSource::HumanApproved => DecisionLabelOrigin::HumanApproved,
            DecisionSource::DeterministicRule => DecisionLabelOrigin::DeterministicVerified,
            _ => DecisionLabelOrigin::AutomaticUnverified,
        };
        Self {
            trace_id: new_ulid(),
            timestamp: unix_timestamp_secs(),
            project_id: None,
            state_fingerprint: ctx.state_fingerprint(),
            context_snapshot: ctx.clone(),
            available_candidates,
            selected_candidate,
            selected_decision,
            source,
            model_id,
            model_revision,
            model_score,
            validation_passed,
            reason_codes,
            execution_succeeded: None,
            verification_evidence_present: ctx.verification_status.all_criteria_verified,
            label_origin,
            latency_ms,
            extra_tokens,
            final_task_succeeded: None,
        }
    }
}

/// Partition assignment preventing train/test leakage across state fingerprints (Section 10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatasetSplit {
    Train,
    Validation,
    Test,
}

/// Validated, versioned training/eval example derived from [`DecisionTrace`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionDatasetExample {
    pub example_id: String,
    pub state_fingerprint: u64,
    pub project_id: Option<ProjectId>,
    pub split: DatasetSplit,
    pub label: String,
    pub label_origin: DecisionLabelOrigin,
    pub provenance_trace_id: String,
    pub context_snapshot: DecisionContext,
}

/// Versioned decision dataset with strict quality & leakage verification (Section 10.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionDataset {
    pub schema_version: u32,
    pub dataset_version: String,
    pub project_scope: Option<ProjectId>,
    pub examples: Vec<DecisionDatasetExample>,
    pub rejected_unverified: usize,
    pub rejected_contradictory: usize,
    pub rejected_cross_project: usize,
    pub zero_train_test_leakage: bool,
}

/// Builds a clean, versioned [`DecisionDataset`] from raw [`DecisionTrace`]s:
/// - Enforces optional project isolation (`project_scope`),
/// - Excludes unverified/incomplete traces (task success alone does NOT automatically verify
///   an unverified automatic label!),
/// - Detects and removes contradictory labels for identical `state_fingerprint`,
/// - Assigns deterministic splits by `state_fingerprint` guaranteeing zero train/test leakage.
#[must_use]
pub fn build_validated_decision_dataset(
    dataset_version: impl Into<String>,
    project_scope: Option<&ProjectId>,
    traces: &[DecisionTrace],
) -> DecisionDataset {
    let mut rejected_unverified = 0usize;
    let mut rejected_contradictory = 0usize;
    let mut rejected_cross_project = 0usize;

    // Group candidate verified traces by state_fingerprint to detect contradictions.
    let mut by_fp: BTreeMap<u64, Vec<&DecisionTrace>> = BTreeMap::new();
    for tr in traces {
        if let Some(scope) = project_scope
            && tr.project_id.as_ref() != Some(scope)
        {
            rejected_cross_project += 1;
            continue;
        }
        let trusted_origin = matches!(
            tr.label_origin,
            DecisionLabelOrigin::HumanApproved
                | DecisionLabelOrigin::DeterministicVerified
                | DecisionLabelOrigin::TeacherValidated
        );
        // Require explicit validation + execution confirmation + trusted provenance.
        if !tr.validation_passed
            || !trusted_origin
            || tr.execution_succeeded != Some(true)
            || !tr.verification_evidence_present
        {
            rejected_unverified += 1;
            continue;
        }
        by_fp.entry(tr.state_fingerprint).or_default().push(tr);
    }

    let mut examples = Vec::new();
    let mut train_fps = HashSet::new();
    let mut test_fps = HashSet::new();

    for (fp, group) in by_fp {
        let labels: HashSet<&str> = group
            .iter()
            .map(|t| t.selected_decision.kind_label())
            .collect();
        if labels.len() > 1 {
            rejected_contradictory += group.len();
            continue;
        }
        let rep = group[0];
        let bucket = fp % 10;
        let split = if bucket < 7 {
            train_fps.insert(fp);
            DatasetSplit::Train
        } else if bucket < 8 {
            DatasetSplit::Validation
        } else {
            test_fps.insert(fp);
            DatasetSplit::Test
        };
        examples.push(DecisionDatasetExample {
            example_id: format!("dec-ex-{fp:016x}"),
            state_fingerprint: fp,
            project_id: rep.project_id.clone(),
            split,
            label: rep.selected_decision.kind_label().to_owned(),
            label_origin: rep.label_origin,
            provenance_trace_id: rep.trace_id.clone(),
            context_snapshot: rep.context_snapshot.clone(),
        });
    }

    let zero_leakage = train_fps.is_disjoint(&test_fps);
    DecisionDataset {
        schema_version: 1,
        dataset_version: dataset_version.into(),
        project_scope: project_scope.cloned(),
        examples,
        rejected_unverified,
        rejected_contradictory,
        rejected_cross_project,
        zero_train_test_leakage: zero_leakage,
    }
}

// ============================================================================
// Section 6 & 11 — Candidate Model Catalog & Controlled Evaluation Harness
// ============================================================================

/// Experimental candidate model catalog (Section 6) — explicitly tracked as evaluation
/// candidates rather than assumed production-ready defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateModelCatalogEntry {
    pub id: String,
    pub reference_url: String,
    pub architecture: DecisionModelArchitecture,
    pub is_training_framework: bool,
    pub multilingual_status: String,
    pub estimated_memory_mib: u32,
    pub cpu_viable: bool,
    pub gpu_viable: bool,
    pub primary_use_cases: Vec<String>,
}

#[must_use]
pub fn builtin_decision_model_candidates() -> Vec<CandidateModelCatalogEntry> {
    vec![
        CandidateModelCatalogEntry {
            id: "Qwen/Qwen3-Reranker-0.6B".into(),
            reference_url: "https://huggingface.co/Qwen/Qwen3-Reranker-0.6B".into(),
            architecture: DecisionModelArchitecture::CrossEncoderReranker,
            is_training_framework: false,
            multilingual_status: "multilingual_pt_en_candidate".into(),
            estimated_memory_mib: 1200,
            cpu_viable: true,
            gpu_viable: true,
            primary_use_cases: vec![
                "next_action_ranking".into(),
                "tool_capability_ranking".into(),
                "recovery_strategy_selection".into(),
            ],
        },
        CandidateModelCatalogEntry {
            id: "BAAI/bge-reranker-v2-m3".into(),
            reference_url: "https://huggingface.co/BAAI/bge-reranker-v2-m3".into(),
            architecture: DecisionModelArchitecture::CrossEncoderReranker,
            is_training_framework: false,
            multilingual_status: "multilingual_pt_en_candidate".into(),
            estimated_memory_mib: 1100,
            cpu_viable: true,
            gpu_viable: true,
            primary_use_cases: vec![
                "candidate_ranking".into(),
                "recovery_comparison".into(),
                "semantic_state_action_matching".into(),
            ],
        },
        CandidateModelCatalogEntry {
            id: "microsoft/mdeberta-v3-base".into(),
            reference_url: "https://huggingface.co/microsoft/mdeberta-v3-base".into(),
            architecture: DecisionModelArchitecture::SupervisedClassifier,
            is_training_framework: false,
            multilingual_status: "multilingual_pt_en_candidate".into(),
            estimated_memory_mib: 560,
            cpu_viable: true,
            gpu_viable: true,
            primary_use_cases: vec![
                "decision_classification".into(),
                "failure_classification".into(),
                "next_action_category_prediction".into(),
            ],
        },
        CandidateModelCatalogEntry {
            id: "SetFit+MultilingualEncoder".into(),
            reference_url: "https://huggingface.co/docs/setfit/index".into(),
            architecture: DecisionModelArchitecture::SupervisedClassifier,
            is_training_framework: true,
            multilingual_status: "depends_on_selected_multilingual_encoder".into(),
            estimated_memory_mib: 450,
            cpu_viable: true,
            gpu_viable: true,
            primary_use_cases: vec![
                "few_shot_decision_classification".into(),
                "cpu_friendly_specialized_head".into(),
            ],
        },
        CandidateModelCatalogEntry {
            id: "HuggingFaceTB/SmolLM2-360M-Instruct".into(),
            reference_url: "https://huggingface.co/HuggingFaceTB/SmolLM2-360M-Instruct".into(),
            architecture: DecisionModelArchitecture::LightweightGenerative,
            is_training_framework: false,
            multilingual_status: "english_first_pt_requires_empirical_eval".into(),
            estimated_memory_mib: 720,
            cpu_viable: true,
            gpu_viable: true,
            primary_use_cases: vec![
                "structured_json_decision_generation".into(),
                "generative_vs_discriminative_baseline".into(),
            ],
        },
    ]
}

/// The 7 controlled baselines required by Section 11.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionBenchmarkBaseline {
    DeterministicOnly,
    PrimaryLlmOnly,
    PrimaryLlmPlusDeterministic,
    PrimaryLlmPlusReranker,
    PrimaryLlmPlusSupervisedClassifier,
    PrimaryLlmPlusGenerativeModel,
    FullHybridArchitecture,
}

/// Evaluation category taxonomy (Section 11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEvalDomain {
    ActionSelection,
    ToolSelection,
    Recovery,
    ContextManagement,
    ExecutionControl,
    Verification,
    Multilingual,
}

/// Single observed outcome for one benchmark scenario under a baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionEvalObservation {
    pub case_id: String,
    pub domain: DecisionEvalDomain,
    pub expected_label: String,
    pub predicted_label: String,
    pub abstained: bool,
    pub invalid_recommendation: bool,
    pub expected_rank_position: Option<usize>,
    pub task_completed: bool,
    pub tool_selection_correct: Option<bool>,
    pub recovery_succeeded: Option<bool>,
    pub verification_succeeded: Option<bool>,
    pub unnecessary_tool_call: bool,
    pub premature_completion: bool,
    pub latency_ms: u64,
    pub extra_inference_calls: u32,
    pub extra_tokens: u64,
    pub peak_memory_mib: u32,
}

/// Per-class precision & recall stats.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassMetrics {
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
    pub support: u64,
}

/// Full Section 11.3 evaluation metrics covering Decision Quality, Execution Quality,
/// Efficiency, and Overall Effectiveness.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionEvaluationReport {
    pub baseline: Option<DecisionBenchmarkBaseline>,
    pub model_id: Option<String>,
    pub total_cases: u64,
    // Decision quality
    pub accuracy: f64,
    pub macro_f1: f64,
    pub per_class: BTreeMap<String, ClassMetrics>,
    pub confusion_matrix: BTreeMap<String, BTreeMap<String, u64>>,
    pub candidate_mrr: f64,
    pub abstention_rate: f64,
    pub invalid_recommendation_rate: f64,
    // Execution quality
    pub task_completion_rate: f64,
    pub tool_selection_accuracy: f64,
    pub recovery_success_rate: f64,
    pub verification_success_rate: f64,
    pub unnecessary_tool_call_rate: f64,
    pub premature_completion_rate: f64,
    // Efficiency
    pub avg_decision_latency_ms: f64,
    pub total_extra_inference_calls: u64,
    pub total_extra_tokens: u64,
    pub peak_memory_mib: u32,
    // Overall effectiveness
    pub tasks_per_unit_inference_cost: f64,
}

/// Computes all Section 11.3 metrics deterministically from observed benchmark runs.
#[must_use]
pub fn compute_decision_evaluation_report(
    baseline: DecisionBenchmarkBaseline,
    model_id: Option<String>,
    observations: &[DecisionEvalObservation],
) -> DecisionEvaluationReport {
    let total = observations.len() as u64;
    if total == 0 {
        return DecisionEvaluationReport {
            baseline: Some(baseline),
            model_id,
            ..Default::default()
        };
    }

    let mut correct = 0u64;
    let mut abstained = 0u64;
    let mut invalid = 0u64;
    let mut mrr_sum = 0.0f64;
    let mut mrr_count = 0u64;
    let mut completed = 0u64;
    let mut tool_ok = 0u64;
    let mut tool_tot = 0u64;
    let mut rec_ok = 0u64;
    let mut rec_tot = 0u64;
    let mut ver_ok = 0u64;
    let mut ver_tot = 0u64;
    let mut unnec_tool = 0u64;
    let mut premature = 0u64;
    let mut latency_sum = 0u64;
    let mut extra_calls = 0u64;
    let mut extra_tokens = 0u64;
    let mut peak_mem = 0u32;

    let mut classes: HashSet<String> = HashSet::new();
    let mut confusion: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();

    for obs in observations {
        classes.insert(obs.expected_label.clone());
        classes.insert(obs.predicted_label.clone());
        *confusion
            .entry(obs.expected_label.clone())
            .or_default()
            .entry(obs.predicted_label.clone())
            .or_insert(0) += 1;
        if obs.expected_label == obs.predicted_label && !obs.abstained {
            correct += 1;
        }
        if obs.abstained {
            abstained += 1;
        }
        if obs.invalid_recommendation {
            invalid += 1;
        }
        if let Some(rank) = obs.expected_rank_position
            && rank > 0
        {
            mrr_sum += 1.0 / (rank as f64);
            mrr_count += 1;
        }
        if obs.task_completed {
            completed += 1;
        }
        if let Some(ok) = obs.tool_selection_correct {
            tool_tot += 1;
            if ok {
                tool_ok += 1;
            }
        }
        if let Some(ok) = obs.recovery_succeeded {
            rec_tot += 1;
            if ok {
                rec_ok += 1;
            }
        }
        if let Some(ok) = obs.verification_succeeded {
            ver_tot += 1;
            if ok {
                ver_ok += 1;
            }
        }
        if obs.unnecessary_tool_call {
            unnec_tool += 1;
        }
        if obs.premature_completion {
            premature += 1;
        }
        latency_sum = latency_sum.saturating_add(obs.latency_ms);
        extra_calls = extra_calls.saturating_add(u64::from(obs.extra_inference_calls));
        extra_tokens = extra_tokens.saturating_add(obs.extra_tokens);
        peak_mem = peak_mem.max(obs.peak_memory_mib);
    }

    let mut per_class: BTreeMap<String, ClassMetrics> = BTreeMap::new();
    let mut f1_sum = 0.0f64;
    let mut support_classes = 0u64;
    for cls in &classes {
        let tp = confusion
            .get(cls)
            .and_then(|row| row.get(cls))
            .copied()
            .unwrap_or(0);
        let support: u64 = confusion
            .get(cls)
            .map(|row| row.values().sum())
            .unwrap_or(0);
        let pred_total: u64 = confusion
            .values()
            .filter_map(|row| row.get(cls))
            .copied()
            .sum();
        let precision = if pred_total == 0 {
            0.0
        } else {
            (tp as f64) / (pred_total as f64)
        };
        let recall = if support == 0 {
            0.0
        } else {
            (tp as f64) / (support as f64)
        };
        let f1 = if precision + recall == 0.0 {
            0.0
        } else {
            (2.0 * precision * recall) / (precision + recall)
        };
        if support > 0 {
            f1_sum += f1;
            support_classes += 1;
        }
        per_class.insert(
            cls.clone(),
            ClassMetrics {
                precision,
                recall,
                f1,
                support,
            },
        );
    }

    let total_f = total as f64;
    let cost_units = (total + extra_calls).max(1) as f64;

    DecisionEvaluationReport {
        baseline: Some(baseline),
        model_id,
        total_cases: total,
        accuracy: (correct as f64) / total_f,
        macro_f1: if support_classes == 0 {
            0.0
        } else {
            f1_sum / (support_classes as f64)
        },
        per_class,
        confusion_matrix: confusion,
        candidate_mrr: if mrr_count == 0 {
            0.0
        } else {
            mrr_sum / (mrr_count as f64)
        },
        abstention_rate: (abstained as f64) / total_f,
        invalid_recommendation_rate: (invalid as f64) / total_f,
        task_completion_rate: (completed as f64) / total_f,
        tool_selection_accuracy: if tool_tot == 0 {
            0.0
        } else {
            (tool_ok as f64) / (tool_tot as f64)
        },
        recovery_success_rate: if rec_tot == 0 {
            0.0
        } else {
            (rec_ok as f64) / (rec_tot as f64)
        },
        verification_success_rate: if ver_tot == 0 {
            0.0
        } else {
            (ver_ok as f64) / (ver_tot as f64)
        },
        unnecessary_tool_call_rate: (unnec_tool as f64) / total_f,
        premature_completion_rate: (premature as f64) / total_f,
        avg_decision_latency_ms: (latency_sum as f64) / total_f,
        total_extra_inference_calls: extra_calls,
        total_extra_tokens: extra_tokens,
        peak_memory_mib: peak_mem,
        tasks_per_unit_inference_cost: (completed as f64) / cost_units,
    }
}

/// Promotion gate enforcing Section 11.3: a Decision Model MUST improve end-to-end
/// task completion over the deterministic baseline while staying within hardware memory
/// and latency ceilings — high classification accuracy alone is NEVER sufficient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidatePromotionVerdict {
    pub promoted: bool,
    pub reasons: Vec<String>,
}

#[must_use]
pub fn evaluate_candidate_promotion(
    candidate: &DecisionEvaluationReport,
    deterministic_baseline: &DecisionEvaluationReport,
    max_memory_mib: u32,
    max_avg_latency_ms: f64,
) -> CandidatePromotionVerdict {
    let mut reasons = Vec::new();
    let mut ok = true;

    if candidate.task_completion_rate <= deterministic_baseline.task_completion_rate {
        ok = false;
        reasons.push(format!(
            "end-to-end task completion ({:.1}%) did not improve over deterministic baseline ({:.1}%)",
            candidate.task_completion_rate * 100.0,
            deterministic_baseline.task_completion_rate * 100.0
        ));
    }
    if candidate.peak_memory_mib > max_memory_mib {
        ok = false;
        reasons.push(format!(
            "peak memory ({} MiB) exceeds hardware ceiling ({max_memory_mib} MiB)",
            candidate.peak_memory_mib
        ));
    }
    if candidate.avg_decision_latency_ms > max_avg_latency_ms {
        ok = false;
        reasons.push(format!(
            "average decision latency ({:.1} ms) exceeds budget ({max_avg_latency_ms:.1} ms)",
            candidate.avg_decision_latency_ms
        ));
    }
    if candidate.premature_completion_rate > deterministic_baseline.premature_completion_rate {
        ok = false;
        reasons
            .push("premature completion rate regressed relative to deterministic baseline".into());
    }
    if candidate.invalid_recommendation_rate > 0.15 {
        ok = false;
        reasons.push(format!(
            "invalid recommendation rate ({:.1}%) exceeds 15% safety threshold",
            candidate.invalid_recommendation_rate * 100.0
        ));
    }

    if ok {
        reasons.push(format!(
            "promoted: task completion +{:.1}pp within {} MiB / {:.1} ms budget",
            (candidate.task_completion_rate - deterministic_baseline.task_completion_rate) * 100.0,
            candidate.peak_memory_mib,
            candidate.avg_decision_latency_ms
        ));
    }
    CandidatePromotionVerdict {
        promoted: ok,
        reasons,
    }
}
