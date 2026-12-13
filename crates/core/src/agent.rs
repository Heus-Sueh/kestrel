//! Agentic Planner + Executor + Self-Verification + Execution Guardrails engine (`M10`).
//!
//! Covers:
//! - **Task Decomposition & Structured Planning** via M9 [`execute_structured_with_repair`]
//! - **Execution Budget Management:** hard ceilings on plan steps, model calls, tool calls, tokens
//! - **Loop Detection:** detects repetitive `(tool, normalized_args)` and identical consecutive errors
//! - **Progress Tracking:** terminates cleanly with an actionable report when no progress occurs
//! - **Checkpointing & Execution Recovery:** persists step checkpoints in [`BackgroundJobRepository`]
//! - **Dependency Tracking (`depends_on`), Dynamic Replanning** of only downstream impacted steps,
//!   optional **Parallel Task Execution** for independent `read_only` steps, and **Self-Verification**.

use std::collections::{HashMap, HashSet};

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::chat_service::unix_timestamp_secs;
use crate::context::estimate_tokens;
use crate::domain::{
    BackgroundJobId, BackgroundJobRecord, BackgroundJobStatus, ChatMessage, ChatRequest,
    ConversationId, MessageRole, ModelCapabilities, ModelId, ProjectId, SamplingParams, StagedEdit,
    StagedEditId, ToolApprovalDecision, ToolDefinition, ToolExecutionContext, ToolSafetyClass,
    new_ulid,
};
use crate::goal_integrity::{
    GoalContract, InstructionAuthority, PolicyDecision, PolicyGate, ToolGateRequest,
};
use crate::ports::BoxFuture;
use crate::ports::provider::AiProvider;
use crate::ports::storage::BackgroundJobRepository;
use crate::structured::{StructuredOutputSpec, ValidationIssue, execute_structured_with_repair};
use crate::tools::ToolRegistry;

/// Hard configurable guardrails preventing small models from entering unproductive loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionBudget {
    pub max_plan_steps: usize,
    pub max_model_calls: usize,
    pub max_tool_calls: usize,
    pub max_token_budget: usize,
    pub max_stagnant_steps: usize,
    pub max_identical_tool_repeats: usize,
    pub max_identical_error_repeats: usize,
    pub max_replans: usize,
    pub allow_parallel_readonly: bool,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self {
            max_plan_steps: 12,
            max_model_calls: 20,
            max_tool_calls: 24,
            max_token_budget: 64_000,
            max_stagnant_steps: 2,
            max_identical_tool_repeats: 2,
            max_identical_error_repeats: 2,
            max_replans: 2,
            allow_parallel_readonly: true,
        }
    }
}

/// Live resource consumption tracked across an agentic run and persisted in checkpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionUsage {
    pub model_calls: usize,
    pub tool_calls: usize,
    pub estimated_tokens: usize,
    pub replans: usize,
    pub completed_steps: usize,
    pub failed_steps: usize,
}

/// Execution state of a single [`PlanStep`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
    Skipped,
}

/// One concrete step in a structured [`AgentPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub status: PlanStepStatus,
    #[serde(default)]
    pub output_summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Structured dependency-aware plan produced by the Planner.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentPlan {
    pub goal: String,
    pub steps: Vec<PlanStep>,
}

/// Overall lifecycle state of an agentic execution run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunStatus {
    Running,
    Completed,
    Stopped,
    Failed,
}

/// Explicit, inspectable termination reason recorded when an agentic run stops or finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentStopReason {
    GoalVerified,
    StepBudgetExceeded {
        max_steps: usize,
    },
    ModelCallBudgetExceeded {
        max_calls: usize,
    },
    ToolCallBudgetExceeded {
        max_calls: usize,
    },
    TokenBudgetExceeded {
        max_tokens: usize,
    },
    LoopDetected {
        signature: String,
        count: usize,
    },
    NoProgress {
        stagnant_steps: usize,
    },
    ApprovalDenied {
        step_id: String,
        tool_name: String,
    },
    PolicyDenied {
        step_id: String,
        tool_name: String,
        reason: String,
    },
    VerificationFailed {
        detail: String,
    },
    DependencyBlocked {
        step_ids: Vec<String>,
    },
    Cancelled,
    PlanError {
        detail: String,
    },
}

/// Serializable checkpoint persisted in `background_jobs.checkpoint_json` after every step
/// so long or interrupted runs recover without repeating completed work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRunCheckpoint {
    pub run_id: BackgroundJobId,
    pub project_id: Option<ProjectId>,
    pub conversation_id: Option<ConversationId>,
    pub goal: String,
    pub plan: AgentPlan,
    pub usage: ExecutionUsage,
    pub status: AgentRunStatus,
    pub stop_reason: Option<AgentStopReason>,
    #[serde(default)]
    pub verified_checks: Vec<String>,
    #[serde(default)]
    pub staged_edit_ids: Vec<StagedEditId>,
    pub updated_at: i64,
}

/// Result of running [`SelfVerifier::verify`] before declaring an agent task complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationOutcome {
    pub passed: bool,
    pub checks: Vec<String>,
    pub failure_detail: Option<String>,
}

/// Explicit user approval hook enforced prior to executing mutating, terminal, or commit steps.
pub trait AgentApprovalGate: Send + Sync {
    fn request_approval<'a>(
        &'a self,
        step: &'a PlanStep,
        safety: ToolSafetyClass,
    ) -> BoxFuture<'a, ToolApprovalDecision>;
}

/// Objective verifier (compiler/test/schema checks) executed before completing an agent run.
pub trait SelfVerifier: Send + Sync {
    fn verify<'a>(
        &'a self,
        checkpoint: &'a AgentRunCheckpoint,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, VerificationOutcome>;
}

/// Detects repetitive `(tool, canonical_args)` loops and identical consecutive errors.
#[derive(Debug, Clone)]
pub struct LoopDetector {
    max_tool_repeats: usize,
    max_error_repeats: usize,
    tool_counts: HashMap<String, usize>,
    last_error_sig: Option<String>,
    consecutive_error_count: usize,
}

impl LoopDetector {
    #[must_use]
    pub fn new(max_tool_repeats: usize, max_error_repeats: usize) -> Self {
        Self {
            max_tool_repeats: max_tool_repeats.max(1),
            max_error_repeats: max_error_repeats.max(1),
            tool_counts: HashMap::new(),
            last_error_sig: None,
            consecutive_error_count: 0,
        }
    }

    /// Records a tool call and returns `Some((signature, count))` if repetition exceeds ceiling.
    pub fn record_tool_call(&mut self, tool_name: &str, args: &Value) -> Option<(String, usize)> {
        let canonical_args = serde_json::to_string(args).unwrap_or_default();
        let sig = format!("{tool_name}:{canonical_args}");
        let count = self.tool_counts.entry(sig.clone()).or_insert(0);
        *count += 1;
        if *count > self.max_tool_repeats {
            Some((sig, *count))
        } else {
            None
        }
    }

    /// Records a step error and returns `Some((error_sig, count))` on consecutive identical errors.
    pub fn record_error(&mut self, error: &str) -> Option<(String, usize)> {
        let sig: String = error
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(160)
            .collect();
        if self.last_error_sig.as_deref() == Some(sig.as_str()) {
            self.consecutive_error_count += 1;
        } else {
            self.last_error_sig = Some(sig.clone());
            self.consecutive_error_count = 1;
        }
        if self.consecutive_error_count > self.max_error_repeats {
            Some((sig, self.consecutive_error_count))
        } else {
            None
        }
    }

    /// Clears consecutive error streak once a step succeeds.
    pub fn record_success(&mut self) {
        self.last_error_sig = None;
        self.consecutive_error_count = 0;
    }
}

/// Tracks measurable progress across execution iterations to stop stagnant runs early.
#[derive(Debug, Clone)]
pub struct ProgressTracker {
    max_stagnant_steps: usize,
    stagnant_steps: usize,
}

impl ProgressTracker {
    #[must_use]
    pub fn new(max_stagnant_steps: usize) -> Self {
        Self {
            max_stagnant_steps: max_stagnant_steps.max(1),
            stagnant_steps: 0,
        }
    }

    pub fn record_progress(&mut self) {
        self.stagnant_steps = 0;
    }

    /// Records an iteration with zero newly completed steps; returns `Some(count)` if stagnant.
    pub fn record_stagnation(&mut self) -> Option<usize> {
        self.stagnant_steps += 1;
        if self.stagnant_steps >= self.max_stagnant_steps {
            Some(self.stagnant_steps)
        } else {
            None
        }
    }
}

/// Returns the JSON Schema enforced on the Planner's structured output.
#[must_use]
pub fn agent_plan_json_schema(max_steps: usize) -> Value {
    json!({
        "type": "object",
        "required": ["goal", "steps"],
        "additionalProperties": false,
        "properties": {
            "goal": { "type": "string", "minLength": 1 },
            "steps": {
                "type": "array",
                "minItems": 1,
                "maxItems": max_steps.max(1),
                "items": {
                    "type": "object",
                    "required": ["id", "title", "tool_name", "arguments"],
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "title": { "type": "string", "minLength": 1 },
                        "tool_name": { "type": "string", "minLength": 1 },
                        "arguments": { "type": "object" },
                        "depends_on": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "read_only": { "type": "boolean" }
                    }
                }
            }
        }
    })
}

/// Validates plan domain invariants: unique step IDs, known tools, acyclic `depends_on` DAG.
#[must_use]
pub fn validate_plan_invariants(
    plan: &Value,
    known_tools: &HashSet<String>,
    existing_completed_ids: &HashSet<String>,
    max_steps: usize,
) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let Some(steps) = plan.get("steps").and_then(Value::as_array) else {
        return issues;
    };
    if steps.len() > max_steps {
        issues.push(ValidationIssue::new(
            "$.steps",
            format!("plan has {} steps exceeding limit {max_steps}", steps.len()),
        ));
    }
    let mut ids: HashSet<String> = HashSet::new();
    let mut deps_map: HashMap<String, Vec<String>> = HashMap::new();

    for (idx, step) in steps.iter().enumerate() {
        let Some(id) = step.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !ids.insert(id.to_owned()) {
            issues.push(ValidationIssue::new(
                format!("$.steps[{idx}].id"),
                format!("duplicate step id '{id}'"),
            ));
        }
        if let Some(tool) = step.get("tool_name").and_then(Value::as_str)
            && !known_tools.is_empty()
            && !known_tools.contains(tool)
        {
            issues.push(ValidationIssue::new(
                format!("$.steps[{idx}].tool_name"),
                format!("unknown tool '{tool}'"),
            ));
        }
        let deps: Vec<String> = step
            .get("depends_on")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        deps_map.insert(id.to_owned(), deps);
    }

    // Verify all `depends_on` references exist and contain no cycles.
    for (idx, step) in steps.iter().enumerate() {
        let Some(id) = step.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(deps) = deps_map.get(id) {
            for dep in deps {
                if dep == id {
                    issues.push(ValidationIssue::new(
                        format!("$.steps[{idx}].depends_on"),
                        format!("step '{id}' cannot depend on itself"),
                    ));
                } else if !ids.contains(dep) && !existing_completed_ids.contains(dep) {
                    issues.push(ValidationIssue::new(
                        format!("$.steps[{idx}].depends_on"),
                        format!("step '{id}' depends on unknown step '{dep}'"),
                    ));
                }
            }
        }
    }

    if has_dependency_cycle(&deps_map) {
        issues.push(ValidationIssue::new(
            "$.steps",
            "plan contains a circular depends_on cycle",
        ));
    }

    issues
}

/// Generates a validated structured [`AgentPlan`] using M9 [`execute_structured_with_repair`].
pub async fn plan_task_structured(
    provider: &dyn AiProvider,
    model_id: &ModelId,
    capabilities: ModelCapabilities,
    goal: &str,
    available_tools: &[ToolDefinition],
    budget: &ExecutionBudget,
    cancel: CancellationToken,
) -> Result<(AgentPlan, usize, usize), String> {
    let schema = agent_plan_json_schema(budget.max_plan_steps);
    let known_tools: HashSet<String> = available_tools
        .iter()
        .flat_map(|t| [t.qualified_name.clone(), t.name.clone()])
        .collect();
    let tools_desc: Vec<String> = available_tools
        .iter()
        .map(|t| format!("- {}: {}", t.qualified_name, t.description))
        .collect();
    let prompt = format!(
        "Decompose this coding goal into at most {} concrete tool steps with explicit depends_on IDs.\n\
         Goal: {goal}\n\n\
         Available tools:\n{}",
        budget.max_plan_steps,
        tools_desc.join("\n")
    );
    let request = ChatRequest {
        model: model_id.clone(),
        messages: vec![
            ChatMessage::text(
                MessageRole::System,
                "You are a precise software engineering planner. Output strict JSON matching the plan schema.",
            ),
            ChatMessage::text(MessageRole::User, &prompt),
        ],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        response_format: None,
    };

    let empty_completed = HashSet::new();
    let max_steps = budget.max_plan_steps;
    let domain_validator =
        |val: &Value| validate_plan_invariants(val, &known_tools, &empty_completed, max_steps);
    let outcome = execute_structured_with_repair(
        provider,
        request,
        capabilities,
        StructuredOutputSpec {
            name: "agent_plan",
            schema: &schema,
            max_repair_attempts: 2,
        },
        Some(&domain_validator),
        cancel,
    )
    .await
    .map_err(|e| e.to_string())?;

    let mut plan: AgentPlan = serde_json::from_value(outcome.value)
        .map_err(|e| format!("failed to decode validated AgentPlan: {e}"))?;
    for step in &mut plan.steps {
        step.status = PlanStepStatus::Pending;
    }
    let est_tokens = estimate_tokens(&prompt) + estimate_tokens(&outcome.raw_text);
    Ok((plan, outcome.attempts, est_tokens))
}

/// Dynamic Planning: replans ONLY downstream steps impacted by `failed_step`, preserving all
/// already-completed verified steps untouched.
#[allow(clippy::too_many_arguments)]
pub async fn replan_downstream_steps(
    provider: &dyn AiProvider,
    model_id: &ModelId,
    capabilities: ModelCapabilities,
    goal: &str,
    completed_ids: &HashSet<String>,
    failed_step: &PlanStep,
    failed_error: &str,
    available_tools: &[ToolDefinition],
    remaining_step_budget: usize,
    cancel: CancellationToken,
) -> Result<(Vec<PlanStep>, usize, usize), String> {
    let schema = agent_plan_json_schema(remaining_step_budget.max(1));
    let known_tools: HashSet<String> = available_tools
        .iter()
        .flat_map(|t| [t.qualified_name.clone(), t.name.clone()])
        .collect();
    let prompt = format!(
        "Goal: {goal}\nCompleted step IDs (DO NOT repeat these): {:?}\n\
         Step '{}' ({}) failed with error: {failed_error}\n\
         Produce replacement downstream steps (max {}) to recover and achieve the goal.",
        completed_ids,
        failed_step.id,
        failed_step.tool_name,
        remaining_step_budget.max(1)
    );
    let request = ChatRequest {
        model: model_id.clone(),
        messages: vec![
            ChatMessage::text(
                MessageRole::System,
                "You are a software engineering replanner. Replace only failed/downstream steps.",
            ),
            ChatMessage::text(MessageRole::User, &prompt),
        ],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        response_format: None,
    };

    let limit = remaining_step_budget.max(1);
    let domain_validator =
        |val: &Value| validate_plan_invariants(val, &known_tools, completed_ids, limit);
    let outcome = execute_structured_with_repair(
        provider,
        request,
        capabilities,
        StructuredOutputSpec {
            name: "agent_replan",
            schema: &schema,
            max_repair_attempts: 2,
        },
        Some(&domain_validator),
        cancel,
    )
    .await
    .map_err(|e| e.to_string())?;

    let mut replan: AgentPlan = serde_json::from_value(outcome.value)
        .map_err(|e| format!("failed to decode replan: {e}"))?;
    for s in &mut replan.steps {
        s.status = PlanStepStatus::Pending;
    }
    let est_tokens = estimate_tokens(&prompt) + estimate_tokens(&outcome.raw_text);
    Ok((replan.steps, outcome.attempts, est_tokens))
}

/// Runtime inputs for executing or resuming a checkpointed agent run.
pub struct AgentRunInputs<'a> {
    pub provider: &'a dyn AiProvider,
    pub model_id: &'a ModelId,
    pub capabilities: ModelCapabilities,
    pub registry: &'a ToolRegistry,
    pub tool_ctx: &'a ToolExecutionContext,
    pub jobs: &'a dyn BackgroundJobRepository,
    pub approval_gate: &'a dyn AgentApprovalGate,
    pub verifier: &'a dyn SelfVerifier,
    pub budget: ExecutionBudget,
    pub cancel: CancellationToken,
}

/// Output of an agent run including its final persisted checkpoint and any staged edits created.
#[derive(Debug, Clone)]
pub struct AgentRunOutput {
    pub checkpoint: AgentRunCheckpoint,
    pub staged_edits: Vec<StagedEdit>,
}

/// Executes a new structured Planner + Executor + Self-Verification run from a natural-language goal.
pub async fn execute_agent_run(goal: &str, inputs: AgentRunInputs<'_>) -> AgentRunOutput {
    let run_id = BackgroundJobId::new_ulid();
    let available_tools = inputs.registry.list_native_tools(inputs.tool_ctx);
    let mut usage = ExecutionUsage::default();

    let (plan, model_calls, est_tokens) = match plan_task_structured(
        inputs.provider,
        inputs.model_id,
        inputs.capabilities,
        goal,
        &available_tools,
        &inputs.budget,
        inputs.cancel.clone(),
    )
    .await
    {
        Ok(res) => res,
        Err(detail) => {
            let checkpoint = AgentRunCheckpoint {
                run_id,
                project_id: inputs.tool_ctx.project_id.clone(),
                conversation_id: inputs.tool_ctx.conversation_id.clone(),
                goal: goal.to_owned(),
                plan: AgentPlan {
                    goal: goal.to_owned(),
                    steps: Vec::new(),
                },
                usage,
                status: AgentRunStatus::Failed,
                stop_reason: Some(AgentStopReason::PlanError { detail }),
                verified_checks: Vec::new(),
                staged_edit_ids: Vec::new(),
                updated_at: unix_timestamp_secs(),
            };
            persist_checkpoint(inputs.jobs, &checkpoint).await;
            return AgentRunOutput {
                checkpoint,
                staged_edits: Vec::new(),
            };
        }
    };

    usage.model_calls += model_calls;
    usage.estimated_tokens += est_tokens;

    let checkpoint = AgentRunCheckpoint {
        run_id,
        project_id: inputs.tool_ctx.project_id.clone(),
        conversation_id: inputs.tool_ctx.conversation_id.clone(),
        goal: goal.to_owned(),
        plan,
        usage,
        status: AgentRunStatus::Running,
        stop_reason: None,
        verified_checks: Vec::new(),
        staged_edit_ids: Vec::new(),
        updated_at: unix_timestamp_secs(),
    };
    persist_checkpoint(inputs.jobs, &checkpoint).await;

    resume_agent_run(checkpoint, inputs).await
}

/// Resumes a previously persisted [`AgentRunCheckpoint`] from the first uncompleted step
/// without re-running completed verified steps (Execution Recovery).
pub async fn resume_agent_run(
    checkpoint: AgentRunCheckpoint,
    inputs: AgentRunInputs<'_>,
) -> AgentRunOutput {
    resume_agent_run_with_contract(checkpoint, inputs, None).await
}

/// Resumes an [`AgentRunCheckpoint`] under an optional anchored [`GoalContract`], validating
/// every step against the single central [`PolicyGate`] before execution (`M10.6a`).
pub async fn resume_agent_run_with_contract(
    mut checkpoint: AgentRunCheckpoint,
    inputs: AgentRunInputs<'_>,
    goal_contract: Option<&GoalContract>,
) -> AgentRunOutput {
    let mut staged_edits: Vec<StagedEdit> = Vec::new();
    let mut loop_detector = LoopDetector::new(
        inputs.budget.max_identical_tool_repeats,
        inputs.budget.max_identical_error_repeats,
    );
    let mut progress_tracker = ProgressTracker::new(inputs.budget.max_stagnant_steps);
    let available_tools = inputs.registry.list_native_tools(inputs.tool_ctx);

    checkpoint.status = AgentRunStatus::Running;
    checkpoint.stop_reason = None;

    loop {
        if inputs.cancel.is_cancelled() {
            return finish_run(
                checkpoint,
                staged_edits,
                AgentRunStatus::Stopped,
                AgentStopReason::Cancelled,
                inputs.jobs,
            )
            .await;
        }

        if checkpoint.plan.steps.len() > inputs.budget.max_plan_steps {
            return finish_run(
                checkpoint,
                staged_edits,
                AgentRunStatus::Stopped,
                AgentStopReason::StepBudgetExceeded {
                    max_steps: inputs.budget.max_plan_steps,
                },
                inputs.jobs,
            )
            .await;
        }
        if checkpoint.usage.model_calls > inputs.budget.max_model_calls {
            return finish_run(
                checkpoint,
                staged_edits,
                AgentRunStatus::Stopped,
                AgentStopReason::ModelCallBudgetExceeded {
                    max_calls: inputs.budget.max_model_calls,
                },
                inputs.jobs,
            )
            .await;
        }
        if checkpoint.usage.estimated_tokens > inputs.budget.max_token_budget {
            return finish_run(
                checkpoint,
                staged_edits,
                AgentRunStatus::Stopped,
                AgentStopReason::TokenBudgetExceeded {
                    max_tokens: inputs.budget.max_token_budget,
                },
                inputs.jobs,
            )
            .await;
        }

        let completed_ids: HashSet<String> = checkpoint
            .plan
            .steps
            .iter()
            .filter(|s| s.status == PlanStepStatus::Completed)
            .map(|s| s.id.clone())
            .collect();

        let pending_indices: Vec<usize> = checkpoint
            .plan
            .steps
            .iter()
            .enumerate()
            .filter(|(_, s)| s.status == PlanStepStatus::Pending)
            .map(|(i, _)| i)
            .collect();

        if pending_indices.is_empty() {
            break;
        }

        let ready_indices: Vec<usize> = pending_indices
            .iter()
            .copied()
            .filter(|&i| {
                checkpoint.plan.steps[i]
                    .depends_on
                    .iter()
                    .all(|dep| completed_ids.contains(dep))
            })
            .collect();

        if ready_indices.is_empty() {
            let blocked = pending_indices
                .iter()
                .map(|&i| checkpoint.plan.steps[i].id.clone())
                .collect();
            return finish_run(
                checkpoint,
                staged_edits,
                AgentRunStatus::Failed,
                AgentStopReason::DependencyBlocked { step_ids: blocked },
                inputs.jobs,
            )
            .await;
        }

        // Parallel Task Execution: if multiple independent ready steps are read-only, execute them concurrently.
        let readonly_batch: Vec<usize> = if inputs.budget.allow_parallel_readonly {
            ready_indices
                .iter()
                .copied()
                .filter(|&i| {
                    let s = &checkpoint.plan.steps[i];
                    s.read_only
                        && inputs.registry.safety_class(inputs.tool_ctx, &s.tool_name)
                            == ToolSafetyClass::ReadOnly
                })
                .collect()
        } else {
            Vec::new()
        };

        let batch: Vec<usize> = if readonly_batch.len() >= 2 {
            let remaining_tools = inputs
                .budget
                .max_tool_calls
                .saturating_sub(checkpoint.usage.tool_calls);
            if remaining_tools == 0 {
                return finish_run(
                    checkpoint,
                    staged_edits,
                    AgentRunStatus::Stopped,
                    AgentStopReason::ToolCallBudgetExceeded {
                        max_calls: inputs.budget.max_tool_calls,
                    },
                    inputs.jobs,
                )
                .await;
            }
            readonly_batch.into_iter().take(remaining_tools).collect()
        } else {
            vec![ready_indices[0]]
        };

        // Check tool call budget + loop detection before running batch.
        for &idx in &batch {
            if checkpoint.usage.tool_calls >= inputs.budget.max_tool_calls {
                return finish_run(
                    checkpoint,
                    staged_edits,
                    AgentRunStatus::Stopped,
                    AgentStopReason::ToolCallBudgetExceeded {
                        max_calls: inputs.budget.max_tool_calls,
                    },
                    inputs.jobs,
                )
                .await;
            }
            let step = &checkpoint.plan.steps[idx];
            if let Some((sig, count)) =
                loop_detector.record_tool_call(&step.tool_name, &step.arguments)
            {
                return finish_run(
                    checkpoint,
                    staged_edits,
                    AgentRunStatus::Stopped,
                    AgentStopReason::LoopDetected {
                        signature: sig,
                        count,
                    },
                    inputs.jobs,
                )
                .await;
            }
        }

        // Central PolicyGate + explicit user approval check for every step in the batch.
        for &idx in &batch {
            let step = checkpoint.plan.steps[idx].clone();
            let safety = inputs
                .registry
                .safety_class(inputs.tool_ctx, &step.tool_name);
            let short_name = step
                .tool_name
                .rsplit_once("__")
                .map_or(step.tool_name.as_str(), |(_, n)| n);
            match PolicyGate::evaluate(
                goal_contract,
                &ToolGateRequest {
                    tool_name: short_name,
                    qualified_name: &step.tool_name,
                    safety_class: safety,
                    arguments: &step.arguments,
                    source_authority: InstructionAuthority::User,
                },
            ) {
                PolicyDecision::Allow => {}
                PolicyDecision::Deny { reason, .. }
                | PolicyDecision::RequirePlanApproval { reason } => {
                    checkpoint.plan.steps[idx].status = PlanStepStatus::Skipped;
                    checkpoint.plan.steps[idx].error = Some(reason.clone());
                    return finish_run(
                        checkpoint,
                        staged_edits,
                        AgentRunStatus::Stopped,
                        AgentStopReason::PolicyDenied {
                            step_id: step.id,
                            tool_name: step.tool_name,
                            reason,
                        },
                        inputs.jobs,
                    )
                    .await;
                }
            }
            if safety.requires_explicit_approval() {
                match inputs.approval_gate.request_approval(&step, safety).await {
                    ToolApprovalDecision::Approve => {}
                    ToolApprovalDecision::Deny { reason } => {
                        checkpoint.plan.steps[idx].status = PlanStepStatus::Failed;
                        checkpoint.plan.steps[idx].error =
                            reason.or_else(|| Some("Denied by user approval gate.".to_owned()));
                        return finish_run(
                            checkpoint,
                            staged_edits,
                            AgentRunStatus::Stopped,
                            AgentStopReason::ApprovalDenied {
                                step_id: step.id,
                                tool_name: step.tool_name,
                            },
                            inputs.jobs,
                        )
                        .await;
                    }
                }
            }
        }

        for &idx in &batch {
            checkpoint.plan.steps[idx].status = PlanStepStatus::Running;
            checkpoint.usage.tool_calls += 1;
        }

        // Execute batch (concurrently when >1 read-only step, sequentially otherwise).
        let futs = batch.iter().map(|&idx| {
            let step = checkpoint.plan.steps[idx].clone();
            let registry = inputs.registry;
            let tool_ctx = inputs.tool_ctx;
            let cancel = inputs.cancel.clone();
            async move {
                let call_id = format!("agent-{}", new_ulid());
                let res = registry
                    .call_native(tool_ctx, call_id, &step.tool_name, step.arguments, cancel)
                    .await;
                (idx, res)
            }
        });
        let results = join_all(futs).await;

        let mut progressed_in_batch = false;
        let mut first_failure: Option<(usize, String)> = None;

        for (idx, maybe_res) in results {
            match maybe_res {
                Some(Ok(native_res)) => {
                    let tokens = estimate_tokens(&native_res.result.content);
                    checkpoint.usage.estimated_tokens += tokens;
                    if let Some(edit) = native_res.staged_edit {
                        checkpoint.staged_edit_ids.push(edit.id.clone());
                        staged_edits.push(edit);
                    }
                    if native_res.result.is_error {
                        checkpoint.plan.steps[idx].status = PlanStepStatus::Failed;
                        checkpoint.plan.steps[idx].error = Some(native_res.result.content.clone());
                        checkpoint.usage.failed_steps += 1;
                        if first_failure.is_none() {
                            first_failure = Some((idx, native_res.result.content));
                        }
                    } else {
                        checkpoint.plan.steps[idx].status = PlanStepStatus::Completed;
                        checkpoint.plan.steps[idx].output_summary =
                            Some(native_res.result.content.chars().take(500).collect());
                        checkpoint.usage.completed_steps += 1;
                        progressed_in_batch = true;
                        loop_detector.record_success();
                    }
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    checkpoint.plan.steps[idx].status = PlanStepStatus::Failed;
                    checkpoint.plan.steps[idx].error = Some(msg.clone());
                    checkpoint.usage.failed_steps += 1;
                    if first_failure.is_none() {
                        first_failure = Some((idx, msg));
                    }
                }
                None => {
                    let msg = format!(
                        "tool '{}' not found in registry",
                        checkpoint.plan.steps[idx].tool_name
                    );
                    checkpoint.plan.steps[idx].status = PlanStepStatus::Failed;
                    checkpoint.plan.steps[idx].error = Some(msg.clone());
                    checkpoint.usage.failed_steps += 1;
                    if first_failure.is_none() {
                        first_failure = Some((idx, msg));
                    }
                }
            }
        }

        if progressed_in_batch {
            progress_tracker.record_progress();
        } else if let Some(stagnant) = progress_tracker.record_stagnation() {
            // Check identical error loop first for richer diagnostics.
            if let Some((_, ref err_msg)) = first_failure
                && let Some((sig, count)) = loop_detector.record_error(err_msg)
            {
                return finish_run(
                    checkpoint,
                    staged_edits,
                    AgentRunStatus::Stopped,
                    AgentStopReason::LoopDetected {
                        signature: sig,
                        count,
                    },
                    inputs.jobs,
                )
                .await;
            }
            return finish_run(
                checkpoint,
                staged_edits,
                AgentRunStatus::Stopped,
                AgentStopReason::NoProgress {
                    stagnant_steps: stagnant,
                },
                inputs.jobs,
            )
            .await;
        }

        if let Some((failed_idx, err_msg)) = first_failure {
            if let Some((sig, count)) = loop_detector.record_error(&err_msg) {
                return finish_run(
                    checkpoint,
                    staged_edits,
                    AgentRunStatus::Stopped,
                    AgentStopReason::LoopDetected {
                        signature: sig,
                        count,
                    },
                    inputs.jobs,
                )
                .await;
            }

            // Dynamic Replanning: replan ONLY downstream steps impacted by `failed_idx`.
            if checkpoint.usage.replans < inputs.budget.max_replans
                && checkpoint.usage.model_calls < inputs.budget.max_model_calls
            {
                let failed_step = checkpoint.plan.steps[failed_idx].clone();
                let failed_id = failed_step.id.clone();
                let completed_now: HashSet<String> = checkpoint
                    .plan
                    .steps
                    .iter()
                    .filter(|s| s.status == PlanStepStatus::Completed)
                    .map(|s| s.id.clone())
                    .collect();
                let impacted = find_downstream_dependents(&checkpoint.plan.steps, &failed_id);
                let remaining_budget = inputs
                    .budget
                    .max_plan_steps
                    .saturating_sub(completed_now.len())
                    .max(1);

                checkpoint.usage.replans += 1;
                if let Ok((replacement_steps, calls, tokens)) = replan_downstream_steps(
                    inputs.provider,
                    inputs.model_id,
                    inputs.capabilities,
                    &checkpoint.goal,
                    &completed_now,
                    &failed_step,
                    &err_msg,
                    &available_tools,
                    remaining_budget,
                    inputs.cancel.clone(),
                )
                .await
                {
                    checkpoint.usage.model_calls += calls;
                    checkpoint.usage.estimated_tokens += tokens;
                    // Mark impacted downstream steps skipped & append replacement recovery steps.
                    for step in &mut checkpoint.plan.steps {
                        if impacted.contains(&step.id) && step.status == PlanStepStatus::Pending {
                            step.status = PlanStepStatus::Skipped;
                        }
                    }
                    checkpoint.plan.steps.extend(replacement_steps);
                }
            }
        }

        checkpoint.updated_at = unix_timestamp_secs();
        persist_checkpoint(inputs.jobs, &checkpoint).await;
    }

    // Objective Self-Verification before declaring completion.
    let verification = inputs
        .verifier
        .verify(&checkpoint, inputs.cancel.clone())
        .await;
    checkpoint.verified_checks = verification.checks;
    if verification.passed {
        finish_run(
            checkpoint,
            staged_edits,
            AgentRunStatus::Completed,
            AgentStopReason::GoalVerified,
            inputs.jobs,
        )
        .await
    } else {
        finish_run(
            checkpoint,
            staged_edits,
            AgentRunStatus::Failed,
            AgentStopReason::VerificationFailed {
                detail: verification
                    .failure_detail
                    .unwrap_or_else(|| "objective self-verification failed".to_owned()),
            },
            inputs.jobs,
        )
        .await
    }
}

async fn finish_run(
    mut checkpoint: AgentRunCheckpoint,
    staged_edits: Vec<StagedEdit>,
    status: AgentRunStatus,
    reason: AgentStopReason,
    jobs: &dyn BackgroundJobRepository,
) -> AgentRunOutput {
    checkpoint.status = status;
    checkpoint.stop_reason = Some(reason);
    checkpoint.updated_at = unix_timestamp_secs();
    persist_checkpoint(jobs, &checkpoint).await;
    AgentRunOutput {
        checkpoint,
        staged_edits,
    }
}

async fn persist_checkpoint(jobs: &dyn BackgroundJobRepository, cp: &AgentRunCheckpoint) {
    let total = cp.plan.steps.len().max(1) as f32;
    let done = cp
        .plan
        .steps
        .iter()
        .filter(|s| {
            matches!(
                s.status,
                PlanStepStatus::Completed | PlanStepStatus::Skipped
            )
        })
        .count() as f32;
    let job_status = match cp.status {
        AgentRunStatus::Running => BackgroundJobStatus::Running,
        AgentRunStatus::Completed => BackgroundJobStatus::Completed,
        AgentRunStatus::Stopped => BackgroundJobStatus::Cancelled,
        AgentRunStatus::Failed => BackgroundJobStatus::Failed,
    };
    let summary = format!(
        "{}/{} steps completed · {} tool calls · {} replans",
        cp.usage.completed_steps,
        cp.plan.steps.len(),
        cp.usage.tool_calls,
        cp.usage.replans
    );
    let record = BackgroundJobRecord {
        id: cp.run_id.clone(),
        project_id: cp.project_id.clone(),
        conversation_id: cp.conversation_id.clone(),
        kind: "coding_agent_run".to_owned(),
        title: format!("Agent: {}", cp.goal.chars().take(60).collect::<String>()),
        status: job_status,
        progress: (done / total).clamp(0.0, 1.0),
        summary,
        error_message: cp
            .stop_reason
            .as_ref()
            .filter(|r| !matches!(r, AgentStopReason::GoalVerified))
            .map(|r| format!("{r:?}")),
        checkpoint_json: serde_json::to_value(cp).unwrap_or_else(|_| json!({})),
        created_at: cp.updated_at,
        updated_at: cp.updated_at,
        completed_at: matches!(
            job_status,
            BackgroundJobStatus::Completed
                | BackgroundJobStatus::Failed
                | BackgroundJobStatus::Cancelled
        )
        .then_some(cp.updated_at),
    };
    if let Err(err) = jobs.upsert_job(record).await {
        tracing::warn!(run_id = %cp.run_id, error = %err, "failed to persist agent run checkpoint");
    }
}

fn find_downstream_dependents(steps: &[PlanStep], root_id: &str) -> HashSet<String> {
    let mut impacted = HashSet::new();
    let mut frontier = vec![root_id.to_owned()];
    while let Some(curr) = frontier.pop() {
        for s in steps {
            if s.depends_on.iter().any(|d| d == &curr) && impacted.insert(s.id.clone()) {
                frontier.push(s.id.clone());
            }
        }
    }
    impacted
}

fn has_dependency_cycle(deps_map: &HashMap<String, Vec<String>>) -> bool {
    let mut state: HashMap<&str, u8> = HashMap::new(); // 0=unvisited, 1=visiting, 2=done
    fn dfs<'a>(
        node: &'a str,
        deps_map: &'a HashMap<String, Vec<String>>,
        state: &mut HashMap<&'a str, u8>,
    ) -> bool {
        state.insert(node, 1);
        if let Some(deps) = deps_map.get(node) {
            for dep in deps {
                match state.get(dep.as_str()).copied().unwrap_or(0) {
                    1 => return true,
                    0 if deps_map.contains_key(dep) && dfs(dep.as_str(), deps_map, state) => {
                        return true;
                    }
                    _ => {}
                }
            }
        }
        state.insert(node, 2);
        false
    }
    for key in deps_map.keys() {
        if state.get(key.as_str()).copied().unwrap_or(0) == 0
            && dfs(key.as_str(), deps_map, &mut state)
        {
            return true;
        }
    }
    false
}
