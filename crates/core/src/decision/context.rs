//! Structured Decision Context Builder (Section 3).
//!
//! Assembles the minimum authoritative execution state required for decision-making —
//! never forwarding full raw conversation histories or private file contents by default.
//! Integrates with `M8`/`M10.6b` token estimation and context budget profiles.

use serde::{Deserialize, Serialize};

use crate::context::{ContextAssemblyReport, TokenizerProfile, estimate_tokens_for_model};
use crate::decision::contracts::ToolCapability;
use crate::domain::{HostHardwareProfile, SystemStats, ToolDefinition};
use crate::goal_integrity::{GoalContract, GoalState};
use crate::plan_mode::{ExecutionPlan, PlanItemStatus, PlanStepItem};
use crate::small_model::{
    CompletionVerificationReport, ExecutionPhase, FailureCategory, MemoryPressureLevel, TaskType,
    assess_memory_pressure,
};
use crate::tool_reliability::{
    ToolCallValidationReport, ToolIntentCategory, ToolIntentDetection, ToolResponseClassification,
    infer_tool_capabilities,
};

/// Compact vs extended context profiles for decision inference budgets (Section 3.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionContextProfile {
    /// Minimal structured summary (~200–450 tokens) ideal for rerankers & small classifiers.
    #[default]
    Compact,
    /// Richer summary (~500–900 tokens) including additional pending steps & failure details.
    Extended,
}

impl DecisionContextProfile {
    #[must_use]
    pub const fn max_query_tokens(self) -> usize {
        match self {
            Self::Compact => 384,
            Self::Extended => 768,
        }
    }

    #[must_use]
    pub const fn max_pending_steps(self) -> usize {
        match self {
            Self::Compact => 3,
            Self::Extended => 8,
        }
    }
}

/// Goal Contract status summary exposed to the Decision Layer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalStatusSummary {
    pub has_goal_contract: bool,
    pub goal_state: Option<GoalState>,
    pub plan_mode_active: bool,
    pub plan_approved: bool,
    pub allow_mutations: bool,
    pub allow_shell_commands: bool,
    pub allow_network: bool,
    pub allow_git_commit: bool,
    pub violated: bool,
    pub objective_excerpt: Option<String>,
}

/// Compact summary of one plan step (avoids passing full prose or raw file dumps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSummary {
    pub step_id: String,
    pub title: String,
    pub status: PlanItemStatus,
    pub blocked_by_dependencies: bool,
    pub is_mutating: bool,
}

/// Compact summary of the Primary LLM's latest turn output.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResponseSummary {
    pub classification: Option<ToolResponseClassification>,
    pub emitted_tool_call_count: usize,
    pub valid_tool_call_count: usize,
    pub invalid_tool_call_count: usize,
    pub duplicate_tool_call_count: usize,
    pub detected_intent_category: Option<ToolIntentCategory>,
    pub detected_intent_confidence: Option<f32>,
    pub detected_language: Option<String>,
    pub has_non_empty_text: bool,
    pub validation_error_summary: Option<String>,
    pub unavailable_tool_requested: Option<String>,
}

/// Compact summary of the most recent tool execution result (privacy-safe: no raw file dumps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResultSummary {
    pub tool_name: String,
    pub succeeded: bool,
    pub failure_category: Option<FailureCategory>,
    pub summary: String,
}

/// Context window & compaction status sourced from `M8`/`M10.6b`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextStatus {
    pub estimated_prompt_tokens: usize,
    pub budget_tokens: usize,
    pub remaining_tokens: usize,
    pub utilization_ratio: f32,
    pub overflow_detected: bool,
    pub compaction_recommended: bool,
    pub compressed_messages: usize,
}

/// Hardware & memory pressure snapshot sourced from `M10.5`/`M9`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceStatus {
    pub memory_pressure: MemoryPressureLevel,
    pub vram_used_mib: Option<u64>,
    pub vram_total_mib: Option<u64>,
    pub ram_used_mib: Option<u64>,
    pub active_local_inferences: usize,
}

/// Independent verification evidence state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationStatus {
    pub requires_tests: bool,
    pub tests_executed: bool,
    pub tests_passed: bool,
    pub all_criteria_verified: bool,
    pub missing_evidence: Vec<String>,
}

/// Minimal authoritative structured state supplied to the Hybrid Decision Layer (Section 3.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionContext {
    pub profile: DecisionContextProfile,
    pub task_type: TaskType,
    pub execution_phase: ExecutionPhase,
    pub goal_status: GoalStatusSummary,
    pub current_step: Option<StepSummary>,
    pub pending_steps: Vec<StepSummary>,
    pub last_model_response: ResponseSummary,
    pub last_tool_result: Option<ToolResultSummary>,
    pub available_capabilities: Vec<ToolCapability>,
    pub detected_failures: Vec<FailureCategory>,
    pub context_status: ContextStatus,
    pub resource_status: ResourceStatus,
    pub verification_status: VerificationStatus,
    pub recovery_attempts_used: u8,
    pub recovery_budget_max: u8,
    pub repeated_failure_count: u8,
    pub permission_denied: bool,
    pub pending_user_approval: bool,
    pub user_cancelled: bool,
    pub subagent_scoped: bool,
    pub has_project_knowledge: bool,
    pub has_archived_history: bool,
    pub provenance_refs: Vec<String>,
}

impl Default for DecisionContext {
    fn default() -> Self {
        Self {
            profile: DecisionContextProfile::Compact,
            task_type: TaskType::Chat,
            execution_phase: ExecutionPhase::Understand,
            goal_status: GoalStatusSummary::default(),
            current_step: None,
            pending_steps: Vec::new(),
            last_model_response: ResponseSummary::default(),
            last_tool_result: None,
            available_capabilities: Vec::new(),
            detected_failures: Vec::new(),
            context_status: ContextStatus::default(),
            resource_status: ResourceStatus::default(),
            verification_status: VerificationStatus::default(),
            recovery_attempts_used: 0,
            recovery_budget_max: 2,
            repeated_failure_count: 0,
            permission_denied: false,
            pending_user_approval: false,
            user_cancelled: false,
            subagent_scoped: false,
            has_project_knowledge: false,
            has_archived_history: false,
            provenance_refs: Vec::new(),
        }
    }
}

impl DecisionContext {
    /// Renders a bounded, deduplicated structured query representation suitable for
    /// reranker / classifier / lightweight generative Decision Models (Section 3.3).
    #[must_use]
    pub fn render_model_query(&self, tokenizer: TokenizerProfile) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "task={:?} phase={} subagent={}",
            self.task_type,
            self.execution_phase.as_str(),
            self.subagent_scoped
        ));
        if self.goal_status.has_goal_contract {
            lines.push(format!(
                "goal_state={:?} plan_mode={} approved={} mutations={} commands={} network={}",
                self.goal_status.goal_state,
                self.goal_status.plan_mode_active,
                self.goal_status.plan_approved,
                self.goal_status.allow_mutations,
                self.goal_status.allow_shell_commands,
                self.goal_status.allow_network
            ));
        }
        if let Some(ref step) = self.current_step {
            lines.push(format!(
                "current_step={} status={:?} blocked={}",
                truncate_chars(&step.title, 72),
                step.status,
                step.blocked_by_dependencies
            ));
        }
        if !self.pending_steps.is_empty() {
            let titles: Vec<String> = self
                .pending_steps
                .iter()
                .take(self.profile.max_pending_steps())
                .map(|s| truncate_chars(&s.title, 48))
                .collect();
            lines.push(format!("pending_steps=[{}]", titles.join("; ")));
        }
        if let Some(cls) = self.last_model_response.classification {
            lines.push(format!(
                "response={} valid_calls={} invalid_calls={} intent={:?} conf={:.2}",
                cls.as_str(),
                self.last_model_response.valid_tool_call_count,
                self.last_model_response.invalid_tool_call_count,
                self.last_model_response.detected_intent_category,
                self.last_model_response
                    .detected_intent_confidence
                    .unwrap_or(0.0)
            ));
        }
        if let Some(ref err) = self.last_model_response.validation_error_summary {
            lines.push(format!("validation_error={}", truncate_chars(err, 110)));
        }
        if let Some(ref tool_res) = self.last_tool_result {
            lines.push(format!(
                "last_tool={} ok={} failure={:?}",
                tool_res.tool_name, tool_res.succeeded, tool_res.failure_category
            ));
        }
        if !self.detected_failures.is_empty() {
            let mut uniq: Vec<String> = self
                .detected_failures
                .iter()
                .map(|f| format!("{f:?}"))
                .collect();
            uniq.sort();
            uniq.dedup();
            lines.push(format!("failures=[{}]", uniq.join(",")));
        }
        lines.push(format!(
            "context_util={:.2} overflow={} recovery={}/{} verification_ok={} missing_evidence={}",
            self.context_status.utilization_ratio,
            self.context_status.overflow_detected,
            self.recovery_attempts_used,
            self.recovery_budget_max,
            self.verification_status.all_criteria_verified,
            self.verification_status.missing_evidence.len()
        ));

        let mut cap_names: Vec<String> = self
            .available_capabilities
            .iter()
            .map(|c| {
                c.qualified_tool_name
                    .clone()
                    .unwrap_or_else(|| c.category.as_str().to_owned())
            })
            .collect();
        cap_names.sort();
        cap_names.dedup();
        if !cap_names.is_empty() {
            lines.push(format!(
                "capabilities=[{}]",
                cap_names.into_iter().take(10).collect::<Vec<_>>().join(",")
            ));
        }

        // Enforce profile token budget conservatively.
        let max_tokens = self.profile.max_query_tokens();
        let mut out = String::new();
        for line in lines {
            let candidate = if out.is_empty() {
                line.clone()
            } else {
                format!("{out}\n{line}")
            };
            if estimate_tokens_for_model(&candidate, tokenizer) > max_tokens {
                break;
            }
            out = candidate;
        }
        out
    }

    /// Deterministic fingerprint of mutable execution state for safe caching (Section 12).
    #[must_use]
    pub fn state_fingerprint(&self) -> u64 {
        let json = serde_json::to_string(self).unwrap_or_default();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in json.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash
    }
}

/// Builder assembling [`DecisionContext`] strictly from authoritative Kestrel state (Section 3).
#[derive(Debug, Default)]
pub struct DecisionContextBuilder {
    ctx: DecisionContext,
}

impl DecisionContextBuilder {
    #[must_use]
    pub fn new(task_type: TaskType, phase: ExecutionPhase) -> Self {
        Self {
            ctx: DecisionContext {
                task_type,
                execution_phase: phase,
                ..DecisionContext::default()
            },
        }
    }

    #[must_use]
    pub fn with_profile(mut self, profile: DecisionContextProfile) -> Self {
        self.ctx.profile = profile;
        self
    }

    #[must_use]
    pub fn with_goal_contract(mut self, goal: Option<&GoalContract>, violated: bool) -> Self {
        if let Some(g) = goal {
            self.ctx.goal_status = GoalStatusSummary {
                has_goal_contract: true,
                goal_state: Some(g.state.clone()),
                plan_mode_active: g.plan_mode,
                plan_approved: !g.plan_mode || g.state == GoalState::Active,
                allow_mutations: g.scope.allow_mutations,
                allow_shell_commands: g.scope.allow_shell_commands,
                allow_network: g.scope.allow_network,
                allow_git_commit: g.scope.allow_git_commit,
                violated,
                objective_excerpt: Some(truncate_chars(&g.objective, 96)),
            };
            self.ctx
                .provenance_refs
                .push(format!("goal:{}", g.id.as_str()));
        }
        self
    }

    #[must_use]
    pub fn with_execution_plan(mut self, plan: Option<&ExecutionPlan>) -> Self {
        let Some(plan) = plan else {
            return self;
        };
        self.ctx
            .provenance_refs
            .push(format!("plan:{}", plan.id.as_str()));
        let completed_ids: Vec<&str> = plan
            .steps
            .iter()
            .filter(|s| s.status == PlanItemStatus::Completed)
            .map(|s| s.id.as_str())
            .collect();
        let summarize = |step: &PlanStepItem| -> StepSummary {
            let blocked = step
                .depends_on
                .iter()
                .any(|dep| !completed_ids.contains(&dep.as_str()));
            StepSummary {
                step_id: step.id.clone(),
                title: truncate_chars(&step.title, 72),
                status: step.status,
                blocked_by_dependencies: blocked || step.status == PlanItemStatus::Blocked,
                is_mutating: step.operation_class.is_protected_mutation(),
            }
        };
        let active = plan
            .steps
            .iter()
            .find(|s| s.status == PlanItemStatus::Running)
            .or_else(|| {
                plan.steps
                    .iter()
                    .find(|s| matches!(s.status, PlanItemStatus::Pending | PlanItemStatus::Blocked))
            });
        self.ctx.current_step = active.map(summarize);
        let limit = self.ctx.profile.max_pending_steps();
        self.ctx.pending_steps = plan
            .steps
            .iter()
            .filter(|s| {
                matches!(
                    s.status,
                    PlanItemStatus::Pending | PlanItemStatus::Running | PlanItemStatus::Blocked
                )
            })
            .take(limit)
            .map(summarize)
            .collect();
        self
    }

    #[must_use]
    pub fn with_available_tools(mut self, tools: &[ToolDefinition]) -> Self {
        let mut caps = Vec::new();
        for tool in tools {
            for cat in infer_tool_capabilities(tool) {
                let entry = ToolCapability::with_tool(cat, tool.qualified_name.clone());
                if !caps.contains(&entry) {
                    caps.push(entry);
                }
            }
        }
        caps.sort();
        self.ctx.available_capabilities = caps;
        self
    }

    #[must_use]
    pub fn with_model_response(
        mut self,
        validation: &ToolCallValidationReport,
        intent: Option<&ToolIntentDetection>,
        has_non_empty_text: bool,
    ) -> Self {
        let first_err = validation
            .calls
            .iter()
            .flat_map(|c| c.issues.iter())
            .next()
            .map(|i| format!("{}: {}", i.path, i.message));
        let unavailable = validation
            .calls
            .iter()
            .find(|c| c.classification == ToolResponseClassification::ToolNotAvailable)
            .map(|c| c.requested_name.clone());
        let active_intent = intent.filter(|i| !i.suppressed);
        self.ctx.last_model_response = ResponseSummary {
            classification: Some(validation.overall_classification),
            emitted_tool_call_count: validation.calls.len(),
            valid_tool_call_count: validation.valid_call_count,
            invalid_tool_call_count: validation.invalid_call_count,
            duplicate_tool_call_count: validation.duplicate_call_count,
            detected_intent_category: active_intent.map(|i| i.category),
            detected_intent_confidence: active_intent.map(|i| i.confidence),
            detected_language: intent.map(|i| i.detected_language.clone()),
            has_non_empty_text,
            validation_error_summary: first_err,
            unavailable_tool_requested: unavailable,
        };
        self
    }

    #[must_use]
    pub fn with_last_tool_result(mut self, result: Option<ToolResultSummary>) -> Self {
        if let Some(ref res) = result
            && let Some(cat) = res.failure_category
            && !self.ctx.detected_failures.contains(&cat)
        {
            self.ctx.detected_failures.push(cat);
        }
        self.ctx.last_tool_result = result;
        self
    }

    #[must_use]
    pub fn with_context_report(mut self, report: Option<&ContextAssemblyReport>) -> Self {
        if let Some(rep) = report {
            let util = if rep.budget_tokens == 0 {
                0.0
            } else {
                (rep.estimated_prompt_tokens as f32) / (rep.budget_tokens as f32)
            };
            self.ctx.context_status = ContextStatus {
                estimated_prompt_tokens: rep.estimated_prompt_tokens,
                budget_tokens: rep.budget_tokens,
                remaining_tokens: rep.remaining_budget_tokens,
                utilization_ratio: util,
                overflow_detected: rep.estimated_prompt_tokens > rep.budget_tokens,
                compaction_recommended: util >= 0.85,
                compressed_messages: rep.compressed_messages,
            };
        }
        self
    }

    #[must_use]
    pub fn with_system_stats(
        mut self,
        stats: Option<&SystemStats>,
        active_local_inferences: usize,
    ) -> Self {
        let hw_fallback = HostHardwareProfile {
            total_ram_gib: 16.0,
            gpu_name: None,
            vram_gib: stats
                .and_then(|s| s.vram_total_bytes)
                .map(|b| (b as f32) / (1024.0 * 1024.0 * 1024.0)),
            recommended_backend: "cpu".to_owned(),
        };
        let pressure = assess_memory_pressure(&hw_fallback, stats);
        self.ctx.resource_status = ResourceStatus {
            memory_pressure: pressure,
            vram_used_mib: stats
                .and_then(|s| s.vram_used_bytes)
                .map(|b| b / (1024 * 1024)),
            vram_total_mib: stats
                .and_then(|s| s.vram_total_bytes)
                .map(|b| b / (1024 * 1024)),
            ram_used_mib: stats
                .and_then(|s| s.ram_used_bytes)
                .map(|b| b / (1024 * 1024)),
            active_local_inferences,
        };
        self
    }

    #[must_use]
    pub fn with_verification_report(
        mut self,
        report: Option<&CompletionVerificationReport>,
        requires_tests: bool,
        tests_executed: bool,
        tests_passed: bool,
    ) -> Self {
        let (verified, missing) = match report {
            Some(r) => (r.verified, r.missing_mandatory_checks.clone()),
            None => (
                !requires_tests || (tests_executed && tests_passed),
                Vec::new(),
            ),
        };
        self.ctx.verification_status = VerificationStatus {
            requires_tests,
            tests_executed,
            tests_passed,
            all_criteria_verified: verified,
            missing_evidence: missing,
        };
        self
    }

    #[must_use]
    pub fn with_recovery_state(mut self, used: u8, max: u8, repeated_failures: u8) -> Self {
        self.ctx.recovery_attempts_used = used;
        self.ctx.recovery_budget_max = max;
        self.ctx.repeated_failure_count = repeated_failures;
        self
    }

    #[must_use]
    pub fn with_flags(
        mut self,
        permission_denied: bool,
        pending_user_approval: bool,
        user_cancelled: bool,
        subagent_scoped: bool,
        has_project_knowledge: bool,
        has_archived_history: bool,
    ) -> Self {
        self.ctx.permission_denied = permission_denied;
        self.ctx.pending_user_approval = pending_user_approval;
        self.ctx.user_cancelled = user_cancelled;
        self.ctx.subagent_scoped = subagent_scoped;
        self.ctx.has_project_knowledge = has_project_knowledge;
        self.ctx.has_archived_history = has_archived_history;
        self
    }

    #[must_use]
    pub fn with_detected_failures(mut self, failures: Vec<FailureCategory>) -> Self {
        for f in failures {
            if !self.ctx.detected_failures.contains(&f) {
                self.ctx.detected_failures.push(f);
            }
        }
        self
    }

    #[must_use]
    pub fn build(self) -> DecisionContext {
        self.ctx
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let single: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
