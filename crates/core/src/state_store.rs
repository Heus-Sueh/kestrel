//! Persistent Execution State Store (Enxuto DAG) & 5 Atomic Mutation Tools (`Task 96410`).
//!
//! Consolidates multi-step execution directly on top of the single authoritative
//! [`ExecutionPlan`] stored in SQLite (`execution_plans`), with ZERO parallel plan structs:
//! - [`TaskNode`] = [`PlanStepItem`] and [`TaskStatus`] = [`PlanItemStatus`].
//! - Dynamic `is_ready()` calculation in Rust (`status == Pending && all dependencies Completed`).
//! - Strict DFS cycle detection and dependency existence validation on every atomic mutation.
//! - Typed [`EvidenceRef`] verification before transitioning any node to `Completed`.
//! - Receding-horizon ready-window selection and localized replanning that preserves completed nodes.
//! - Automatic compact plan summary injection (eliminating `task.get_state` tool calls).
//! - 5 atomic mutation tools registered in `ToolRegistry` under namespace `"task"`:
//!   `task.add`, `task.complete`, `task.fail_or_block`, `task.modify`, `task.remove`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::chat_service::unix_timestamp_secs;
use crate::context::{TokenizerProfile, estimate_tokens_for_model};
use crate::domain::{
    ConversationId, McpServerId, ToolDefinition, ToolExecutionContext, ToolExecutionResult,
    ToolSafetyClass, new_ulid,
};
use crate::error::ProviderError;
use crate::plan_mode::{
    ExecutionPlan, PlanId, PlanItemStatus, PlanLifecycleState, PlanOperationClass,
    PlanRevisionEntry, PlanStepItem,
};
use crate::ports::BoxFuture;
use crate::ports::storage::PlanRepository;
use crate::resources::validate_safe_relative_path;
use crate::tools::{NativeToolCallResult, NativeToolProvider};

/// Authoritative DAG node alias (zero parallel structs; backed directly by [`PlanStepItem`]).
pub type TaskNode = PlanStepItem;

/// Authoritative minimal task status alias (`Pending`, `Running`, `Blocked`, `Completed`, `Failed`, `Cancelled`).
pub type TaskStatus = PlanItemStatus;

/// Typed, deterministically verifiable completion evidence attached to a [`TaskNode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidenceRef {
    /// Verifies that a workspace-relative file exists inside `project_root` with at least `min_bytes`.
    FileExists {
        path: String,
        #[serde(default)]
        min_bytes: u64,
    },
    /// Verifies that a previously executed command completed with `exit_code == 0`.
    CommandSuccess { command_id: String, exit_code: i32 },
    /// Verifies that a recorded non-error tool invocation completed in the session.
    ToolOutput { tool_call_id: String },
    /// Explicit user confirmation recorded by the runtime.
    UserConfirmed,
    /// Structured completion note (only permitted when no stricter verifiable artifact is required).
    Note { text: String },
}

impl EvidenceRef {
    #[must_use]
    pub fn short_label(&self) -> String {
        match self {
            Self::FileExists { path, min_bytes } => format!("file:{path} (>={min_bytes}B)"),
            Self::CommandSuccess {
                command_id,
                exit_code,
            } => format!("cmd:{command_id} (exit={exit_code})"),
            Self::ToolOutput { tool_call_id } => format!("tool:{tool_call_id}"),
            Self::UserConfirmed => "user_confirmed".to_owned(),
            Self::Note { text } => {
                let preview: String = text.chars().take(48).collect();
                format!("note:{preview}")
            }
        }
    }
}

/// Errors returned by deterministic DAG state mutations and evidence verification.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StateStoreError {
    #[error("task '{0}' not found in active execution plan")]
    TaskNotFound(String),
    #[error("dependency '{0}' does not exist in execution plan")]
    MissingDependency(String),
    #[error("mutation rejected: dependency graph would contain a cycle involving '{0}'")]
    CycleDetected(String),
    #[error("cannot remove task '{task_id}' because task '{dependent_id}' depends on it")]
    DependencyInUse {
        task_id: String,
        dependent_id: String,
    },
    #[error(
        "task '{task_id}' cannot be completed because prerequisite '{dep_id}' is not completed"
    )]
    PrerequisiteIncomplete { task_id: String, dep_id: String },
    #[error("completion evidence verification failed: {0}")]
    EvidenceVerificationFailed(String),
    #[error("invalid mutation argument: {0}")]
    InvalidArgument(String),
}

/// Session-scoped runtime ledger recording verified command exits and non-error tool calls
/// so [`EvidenceVerifier`] can verify `CommandSuccess` and `ToolOutput` deterministically.
#[derive(Debug, Default)]
pub struct SessionEvidenceLedger {
    /// `command_id` (or tool_call_id for `run_command`) -> exit code.
    commands: Mutex<HashMap<String, i32>>,
    /// `tool_call_id` -> `succeeded` (`!is_error`).
    tool_outputs: Mutex<HashMap<String, bool>>,
    /// Explicit user-confirmed task IDs.
    user_confirmed_tasks: Mutex<HashSet<String>>,
}

impl SessionEvidenceLedger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_command_result(&self, command_id: impl Into<String>, exit_code: i32) {
        self.commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(command_id.into(), exit_code);
    }

    pub fn record_tool_output(&self, tool_call_id: impl Into<String>, succeeded: bool) {
        self.tool_outputs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(tool_call_id.into(), succeeded);
    }

    pub fn record_user_confirmation(&self, task_id: impl Into<String>) {
        self.user_confirmed_tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(task_id.into());
    }

    #[must_use]
    pub fn command_exit_code(&self, command_id: &str) -> Option<i32> {
        self.commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(command_id)
            .copied()
    }

    #[must_use]
    pub fn tool_output_succeeded(&self, tool_call_id: &str) -> Option<bool> {
        self.tool_outputs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(tool_call_id)
            .copied()
    }

    #[must_use]
    pub fn is_user_confirmed(&self, task_id: &str) -> bool {
        self.user_confirmed_tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(task_id)
    }
}

/// Context passed into [`EvidenceVerifier::verify`].
pub struct EvidenceVerificationContext<'a> {
    pub project_root: Option<&'a Path>,
    pub ledger: Option<&'a SessionEvidenceLedger>,
    pub task_id: &'a str,
}

/// Deterministic Rust verifier gating `task.complete` transitions.
pub struct EvidenceVerifier;

impl EvidenceVerifier {
    /// Verifies a single [`EvidenceRef`] deterministically before allowing `Completed`.
    pub fn verify(
        evidence: &EvidenceRef,
        ctx: &EvidenceVerificationContext<'_>,
    ) -> Result<(), StateStoreError> {
        match evidence {
            EvidenceRef::FileExists { path, min_bytes } => {
                let clean = validate_safe_relative_path(path).map_err(|err| {
                    StateStoreError::EvidenceVerificationFailed(format!(
                        "unsafe file path '{path}': {err}"
                    ))
                })?;
                let root = ctx.project_root.ok_or_else(|| {
                    StateStoreError::EvidenceVerificationFailed(format!(
                        "cannot verify FileExists('{clean}') without an active workspace root"
                    ))
                })?;
                let full = root.join(&clean);
                let meta = std::fs::metadata(&full).map_err(|_| {
                    StateStoreError::EvidenceVerificationFailed(format!(
                        "expected file '{clean}' does not exist in workspace"
                    ))
                })?;
                if !meta.is_file() {
                    return Err(StateStoreError::EvidenceVerificationFailed(format!(
                        "path '{clean}' is not a regular file"
                    )));
                }
                if meta.len() < *min_bytes {
                    return Err(StateStoreError::EvidenceVerificationFailed(format!(
                        "file '{clean}' is {} bytes, below required minimum {min_bytes} bytes",
                        meta.len()
                    )));
                }
                Ok(())
            }
            EvidenceRef::CommandSuccess {
                command_id,
                exit_code,
            } => {
                if *exit_code != 0 {
                    return Err(StateStoreError::EvidenceVerificationFailed(format!(
                        "command '{command_id}' reported non-zero exit code {exit_code}"
                    )));
                }
                if let Some(ledger) = ctx.ledger {
                    match ledger.command_exit_code(command_id) {
                        Some(0) => Ok(()),
                        Some(actual) => Err(StateStoreError::EvidenceVerificationFailed(format!(
                            "command '{command_id}' actually exited with code {actual}, not 0"
                        ))),
                        None => Err(StateStoreError::EvidenceVerificationFailed(format!(
                            "command '{command_id}' was not recorded as executed in this session"
                        ))),
                    }
                } else {
                    Err(StateStoreError::EvidenceVerificationFailed(format!(
                        "command '{command_id}' cannot be verified without a session execution ledger"
                    )))
                }
            }
            EvidenceRef::ToolOutput { tool_call_id } => {
                if tool_call_id.trim().is_empty() {
                    return Err(StateStoreError::EvidenceVerificationFailed(
                        "tool_call_id must not be empty".to_owned(),
                    ));
                }
                if let Some(ledger) = ctx.ledger {
                    match ledger.tool_output_succeeded(tool_call_id) {
                        Some(true) => Ok(()),
                        Some(false) => Err(StateStoreError::EvidenceVerificationFailed(format!(
                            "tool call '{tool_call_id}' failed and cannot satisfy completion evidence"
                        ))),
                        None => Err(StateStoreError::EvidenceVerificationFailed(format!(
                            "tool call '{tool_call_id}' was not observed in this session"
                        ))),
                    }
                } else {
                    Err(StateStoreError::EvidenceVerificationFailed(format!(
                        "tool call '{tool_call_id}' cannot be verified without a session execution ledger"
                    )))
                }
            }
            EvidenceRef::UserConfirmed => {
                if let Some(ledger) = ctx.ledger
                    && !ledger.is_user_confirmed(ctx.task_id)
                {
                    return Err(StateStoreError::EvidenceVerificationFailed(format!(
                        "task '{}' does not have an explicit user confirmation recorded",
                        ctx.task_id
                    )));
                }
                Ok(())
            }
            EvidenceRef::Note { text: note } => {
                if note.trim().is_empty() {
                    return Err(StateStoreError::EvidenceVerificationFailed(
                        "evidence note must not be empty".to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }
}

/// Trigger justifying localized receding-horizon replanning (§3C).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplanTrigger {
    UnrecoverableToolFailure { task_id: String, reason: String },
    UserScopeChange { summary: String },
    InvalidatedEvidence { task_id: String, reason: String },
}

/// Outcome returned by [`ExecutionStateEngine::apply_localized_replan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplanOutcome {
    pub preserved_completed_count: usize,
    pub replaced_pending_count: usize,
    pub added_count: usize,
    pub new_revision: u32,
}

/// Deterministic Rust execution state engine operating directly on [`ExecutionPlan`] DAGs.
pub struct ExecutionStateEngine;

impl ExecutionStateEngine {
    /// Dynamically computes whether `task_id` is ready to execute (`status == Pending` and all
    /// declared `depends_on` nodes are `Completed`).
    #[must_use]
    pub fn is_ready(plan: &ExecutionPlan, task_id: &str) -> bool {
        let Some(node) = plan.steps.iter().find(|s| s.id == task_id) else {
            return false;
        };
        if node.status != TaskStatus::Pending {
            return false;
        }
        node.depends_on.iter().all(|dep_id| {
            plan.steps
                .iter()
                .find(|s| s.id == *dep_id)
                .is_some_and(|dep| dep.status == TaskStatus::Completed)
        })
    }

    /// Returns the immediate receding-horizon ready window of up to `max_window` ready tasks.
    #[must_use]
    pub fn ready_window(plan: &ExecutionPlan, max_window: usize) -> Vec<&TaskNode> {
        plan.steps
            .iter()
            .filter(|s| Self::is_ready(plan, &s.id))
            .take(max_window.max(1))
            .collect()
    }

    /// Returns `(completed_count, total_count)` for progressive checklist UI display.
    #[must_use]
    pub fn progress_counts(plan: &ExecutionPlan) -> (usize, usize) {
        let completed = plan
            .steps
            .iter()
            .filter(|s| s.status == TaskStatus::Completed)
            .count();
        (completed, plan.steps.len())
    }

    /// Strict 3-color DFS cycle detection over `steps`.
    #[must_use]
    pub fn has_cycle_dfs(steps: &[TaskNode]) -> bool {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Color {
            White,
            Gray,
            Black,
        }
        let by_id: HashMap<&str, &TaskNode> = steps.iter().map(|s| (s.id.as_str(), s)).collect();
        let mut color: HashMap<&str, Color> = steps
            .iter()
            .map(|s| (s.id.as_str(), Color::White))
            .collect();

        fn dfs<'a>(
            id: &'a str,
            by_id: &HashMap<&'a str, &'a TaskNode>,
            color: &mut HashMap<&'a str, Color>,
        ) -> bool {
            color.insert(id, Color::Gray);
            if let Some(node) = by_id.get(id) {
                for dep in &node.depends_on {
                    match color.get(dep.as_str()).copied() {
                        Some(Color::Gray) => return true,
                        Some(Color::White) if dfs(dep.as_str(), by_id, color) => return true,
                        _ => {}
                    }
                }
            }
            color.insert(id, Color::Black);
            false
        }

        for step in steps {
            if color.get(step.id.as_str()).copied() == Some(Color::White)
                && dfs(step.id.as_str(), &by_id, &mut color)
            {
                return true;
            }
        }
        false
    }

    /// Atomic mutation 1: `task.add(title, dependencies)`.
    pub fn add_task(
        plan: &mut ExecutionPlan,
        title: String,
        dependencies: Vec<String>,
    ) -> Result<String, StateStoreError> {
        let clean_title = title.trim().to_owned();
        if clean_title.is_empty() {
            return Err(StateStoreError::InvalidArgument(
                "task title must not be empty".to_owned(),
            ));
        }
        for dep in &dependencies {
            if !plan.steps.iter().any(|s| s.id == *dep) {
                return Err(StateStoreError::MissingDependency(dep.clone()));
            }
        }
        let next_num = plan.steps.len() + 1;
        let mut new_id = format!("t{next_num}");
        while plan.steps.iter().any(|s| s.id == new_id) {
            new_id = format!("t-{}", &new_ulid()[..8]);
        }
        let order = plan.steps.len() + 1;
        plan.steps.push(PlanStepItem {
            id: new_id.clone(),
            order,
            title: clean_title.clone(),
            short_description: clean_title,
            detailed_description: String::new(),
            expected_actions: Vec::new(),
            operation_class: PlanOperationClass::ReadOnly,
            depends_on: dependencies,
            expected_files: Vec::new(),
            risks: Vec::new(),
            completion_criteria: Vec::new(),
            status: TaskStatus::Pending,
            actual_summary: None,
            non_idempotent: false,
            evidence: Vec::new(),
            blocked_reason: None,
        });
        bump_plan_revision(plan, format!("Added task '{new_id}'"), false);
        Ok(new_id)
    }

    /// Atomic mutation 2: `task.complete(task_id, evidence)` — deterministically validates all
    /// prerequisites and every [`EvidenceRef`] BEFORE transitioning to `Completed`.
    pub fn complete_task(
        plan: &mut ExecutionPlan,
        task_id: &str,
        evidence: Vec<EvidenceRef>,
        project_root: Option<&Path>,
        ledger: Option<&SessionEvidenceLedger>,
    ) -> Result<(), StateStoreError> {
        if evidence.is_empty() {
            return Err(StateStoreError::EvidenceVerificationFailed(
                "task.complete requires at least one EvidenceRef".to_owned(),
            ));
        }
        let Some(idx) = plan.steps.iter().position(|s| s.id == task_id) else {
            return Err(StateStoreError::TaskNotFound(task_id.to_owned()));
        };
        for dep_id in &plan.steps[idx].depends_on {
            let dep_done = plan
                .steps
                .iter()
                .find(|s| s.id == *dep_id)
                .is_some_and(|s| s.status == TaskStatus::Completed);
            if !dep_done {
                return Err(StateStoreError::PrerequisiteIncomplete {
                    task_id: task_id.to_owned(),
                    dep_id: dep_id.clone(),
                });
            }
        }
        let vctx = EvidenceVerificationContext {
            project_root,
            ledger,
            task_id,
        };
        for ev in &evidence {
            EvidenceVerifier::verify(ev, &vctx)?;
        }

        let summary_labels: Vec<String> = evidence.iter().map(EvidenceRef::short_label).collect();
        let node = &mut plan.steps[idx];
        node.status = TaskStatus::Completed;
        node.blocked_reason = None;
        node.evidence = evidence;
        node.actual_summary = Some(format!("Verified: {}", summary_labels.join(", ")));

        if plan
            .steps
            .iter()
            .all(|s| matches!(s.status, TaskStatus::Completed | TaskStatus::Skipped))
        {
            plan.state = PlanLifecycleState::Completed;
        }
        bump_plan_revision(plan, format!("Completed task '{task_id}'"), false);
        Ok(())
    }

    /// Atomic mutation 3: `task.fail_or_block(task_id, reason, is_blocker)`.
    pub fn fail_or_block_task(
        plan: &mut ExecutionPlan,
        task_id: &str,
        reason: String,
        is_blocker: bool,
    ) -> Result<(), StateStoreError> {
        let clean_reason = reason.trim().to_owned();
        if clean_reason.is_empty() {
            return Err(StateStoreError::InvalidArgument(
                "failure or block reason must not be empty".to_owned(),
            ));
        }
        let Some(node) = plan.steps.iter_mut().find(|s| s.id == task_id) else {
            return Err(StateStoreError::TaskNotFound(task_id.to_owned()));
        };
        node.status = if is_blocker {
            TaskStatus::Blocked
        } else {
            TaskStatus::Failed
        };
        node.blocked_reason = Some(clean_reason.clone());
        node.actual_summary = Some(clean_reason);
        bump_plan_revision(
            plan,
            format!(
                "{} task '{task_id}'",
                if is_blocker { "Blocked" } else { "Failed" }
            ),
            false,
        );
        Ok(())
    }

    /// Atomic mutation 4: `task.modify(task_id, title, dependencies, reopen)` with DFS cycle check.
    pub fn modify_task(
        plan: &mut ExecutionPlan,
        task_id: &str,
        title: Option<String>,
        dependencies: Option<Vec<String>>,
        reopen: bool,
    ) -> Result<(), StateStoreError> {
        let Some(idx) = plan.steps.iter().position(|s| s.id == task_id) else {
            return Err(StateStoreError::TaskNotFound(task_id.to_owned()));
        };
        if let Some(ref new_title) = title
            && new_title.trim().is_empty()
        {
            return Err(StateStoreError::InvalidArgument(
                "task title must not be empty".to_owned(),
            ));
        }
        if let Some(ref deps) = dependencies {
            for dep in deps {
                if dep == task_id {
                    return Err(StateStoreError::CycleDetected(task_id.to_owned()));
                }
                if !plan.steps.iter().any(|s| s.id == *dep) {
                    return Err(StateStoreError::MissingDependency(dep.clone()));
                }
            }
            // Test candidate graph for DFS cycles before committing mutation.
            let mut candidate = plan.steps.clone();
            candidate[idx].depends_on = deps.clone();
            if Self::has_cycle_dfs(&candidate) {
                return Err(StateStoreError::CycleDetected(task_id.to_owned()));
            }
            plan.steps[idx].depends_on = deps.clone();
        }
        if let Some(new_title) = title {
            let trimmed = new_title.trim().to_owned();
            plan.steps[idx].title = trimmed.clone();
            plan.steps[idx].short_description = trimmed;
        }
        if reopen {
            plan.steps[idx].status = TaskStatus::Pending;
            plan.steps[idx].blocked_reason = None;
            plan.steps[idx].evidence.clear();
            if plan.state == PlanLifecycleState::Completed {
                plan.state = PlanLifecycleState::Executing;
            }
        }
        bump_plan_revision(plan, format!("Modified task '{task_id}'"), false);
        Ok(())
    }

    /// Atomic mutation 5: `task.remove(task_id)` — refuses to break downstream dependencies.
    pub fn remove_task(plan: &mut ExecutionPlan, task_id: &str) -> Result<(), StateStoreError> {
        let Some(idx) = plan.steps.iter().position(|s| s.id == task_id) else {
            return Err(StateStoreError::TaskNotFound(task_id.to_owned()));
        };
        if let Some(dependent) = plan
            .steps
            .iter()
            .find(|s| s.depends_on.iter().any(|d| d == task_id))
        {
            return Err(StateStoreError::DependencyInUse {
                task_id: task_id.to_owned(),
                dependent_id: dependent.id.clone(),
            });
        }
        plan.steps.remove(idx);
        for (i, step) in plan.steps.iter_mut().enumerate() {
            step.order = i + 1;
        }
        bump_plan_revision(plan, format!("Removed task '{task_id}'"), false);
        Ok(())
    }

    /// Performs localized receding-horizon replanning while strictly preserving all `Completed` nodes.
    ///
    /// Invalidates `approved_revision` on `UserScopeChange` so material scope changes require
    /// renewed approval.
    pub fn apply_localized_replan(
        plan: &mut ExecutionPlan,
        trigger: &ReplanTrigger,
        replacement_tasks: Vec<(String, Vec<String>)>,
    ) -> Result<ReplanOutcome, StateStoreError> {
        let mut preserved_completed = Vec::new();
        let mut replaced_pending_count = 0usize;

        for step in &plan.steps {
            let invalidated = matches!(
                trigger,
                ReplanTrigger::InvalidatedEvidence { task_id, .. } if task_id == &step.id
            );
            if step.status == TaskStatus::Completed && !invalidated {
                preserved_completed.push(step.clone());
            } else {
                replaced_pending_count += 1;
            }
        }

        let preserved_completed_count = preserved_completed.len();
        let mut next_steps = preserved_completed;
        let mut added_count = 0usize;

        for (title, deps) in replacement_tasks {
            let clean = title.trim().to_owned();
            if clean.is_empty() {
                return Err(StateStoreError::InvalidArgument(
                    "replacement task title must not be empty".to_owned(),
                ));
            }
            for dep in &deps {
                if !next_steps.iter().any(|s| s.id == *dep) {
                    return Err(StateStoreError::MissingDependency(dep.clone()));
                }
            }
            let next_num = next_steps.len() + 1;
            let mut new_id = format!("t{next_num}");
            while next_steps.iter().any(|s| s.id == new_id) {
                new_id = format!("t-{}", &new_ulid()[..8]);
            }
            next_steps.push(PlanStepItem {
                id: new_id,
                order: next_steps.len() + 1,
                title: clean.clone(),
                short_description: clean,
                detailed_description: String::new(),
                expected_actions: Vec::new(),
                operation_class: PlanOperationClass::ReadOnly,
                depends_on: deps,
                expected_files: Vec::new(),
                risks: Vec::new(),
                completion_criteria: Vec::new(),
                status: TaskStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            });
            added_count += 1;
        }

        if Self::has_cycle_dfs(&next_steps) {
            return Err(StateStoreError::CycleDetected("replan".to_owned()));
        }
        for (i, step) in next_steps.iter_mut().enumerate() {
            step.order = i + 1;
        }
        plan.steps = next_steps;

        let (summary, material) = match trigger {
            ReplanTrigger::UnrecoverableToolFailure { task_id, reason } => (
                format!("Localized replan after tool failure on '{task_id}': {reason}"),
                false,
            ),
            ReplanTrigger::UserScopeChange { summary } => {
                (format!("Scope-change replan: {summary}"), true)
            }
            ReplanTrigger::InvalidatedEvidence { task_id, reason } => (
                format!("Localized replan after invalidated evidence on '{task_id}': {reason}"),
                false,
            ),
        };
        bump_plan_revision(plan, summary, material);

        Ok(ReplanOutcome {
            preserved_completed_count,
            replaced_pending_count,
            added_count,
            new_revision: plan.revision,
        })
    }

    /// Renders a compact prompt summary of the active execution DAG (eliminating `task.get_state`
    /// tool calls and keeping prompt overhead well within the 7B/8B context budget).
    #[must_use]
    pub fn render_plan_prompt_summary(
        plan: &ExecutionPlan,
        max_tokens: usize,
        tokenizer: TokenizerProfile,
    ) -> String {
        let (done, total) = Self::progress_counts(plan);
        let ready = Self::ready_window(plan, 3);
        let mut lines = vec![format!(
            "Active Execution Plan (v{} · {done}/{total} completed · state: {}): {}",
            plan.revision,
            plan.state.label(),
            plan.title
        )];
        if !ready.is_empty() {
            let ready_list = ready
                .iter()
                .map(|s| format!("[{}] {}", s.id, s.title))
                .collect::<Vec<_>>()
                .join("; ");
            lines.push(format!("Ready next window: {ready_list}"));
        }
        let mut used_tokens = estimate_tokens_for_model(&lines.join("\n"), tokenizer);
        for step in &plan.steps {
            let marker = match step.status {
                TaskStatus::Completed => "✓",
                TaskStatus::Running => "▶",
                TaskStatus::Blocked => "!",
                TaskStatus::Failed => "✗",
                TaskStatus::Cancelled | TaskStatus::Skipped => "-",
                TaskStatus::Pending if Self::is_ready(plan, &step.id) => "○(ready)",
                TaskStatus::Pending => "·(waiting)",
            };
            let deps = if step.depends_on.is_empty() {
                String::new()
            } else {
                format!(" deps:[{}]", step.depends_on.join(","))
            };
            let line = format!("  {marker} {} {}{deps}", step.id, step.title);
            let lt = estimate_tokens_for_model(&line, tokenizer);
            if used_tokens.saturating_add(lt) > max_tokens {
                lines.push("  … (remaining tasks persisted in SQLite state store)".to_owned());
                break;
            }
            used_tokens = used_tokens.saturating_add(lt);
            lines.push(line);
        }
        lines.join("\n")
    }
}

fn bump_plan_revision(plan: &mut ExecutionPlan, summary: String, material: bool) {
    let now = unix_timestamp_secs();
    plan.revision = plan.revision.saturating_add(1);
    if material {
        plan.approved_revision = None;
    }
    plan.updated_at = now;
    plan.revisions.push(PlanRevisionEntry {
        revision: plan.revision,
        summary,
        material_change: material,
        created_at: now,
    });
    if plan.revisions.len() > 64 {
        let drop_n = plan.revisions.len() - 64;
        plan.revisions.drain(..drop_n);
    }
}

/// Native `ToolRegistry` provider exposing the 5 atomic DAG mutation tools (`task.add`,
/// `task.complete`, `task.fail_or_block`, `task.modify`, `task.remove`) backed by SQLite
/// [`PlanRepository`] and verified deterministically via [`SessionEvidenceLedger`].
pub struct ExecutionStateToolProvider {
    plans: Arc<dyn PlanRepository>,
    ledger: Arc<SessionEvidenceLedger>,
}

impl ExecutionStateToolProvider {
    #[must_use]
    pub fn new(plans: Arc<dyn PlanRepository>, ledger: Arc<SessionEvidenceLedger>) -> Self {
        Self { plans, ledger }
    }

    #[must_use]
    pub fn ledger(&self) -> Arc<SessionEvidenceLedger> {
        Arc::clone(&self.ledger)
    }
}

impl NativeToolProvider for ExecutionStateToolProvider {
    fn namespace(&self) -> &str {
        "task"
    }

    fn list_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        if ctx.conversation_id.is_none() {
            return Vec::new();
        }
        let server_id = McpServerId::new("native-task-state");
        let server_name = "Execution State".to_owned();
        let specs = [
            (
                "add",
                "Atomically add a new task node to the active persisted ExecutionPlan DAG.",
                json!({
                    "type": "object",
                    "required": ["title"],
                    "properties": {
                        "title": { "type": "string" },
                        "dependencies": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            ),
            (
                "complete",
                "Mark a ready task Completed only after Rust deterministically verifies attached EvidenceRef items.",
                json!({
                    "type": "object",
                    "required": ["task_id", "evidence"],
                    "properties": {
                        "task_id": { "type": "string" },
                        "evidence": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "object" }
                        }
                    }
                }),
            ),
            (
                "fail_or_block",
                "Mark a task Failed or Blocked with an explicit reason.",
                json!({
                    "type": "object",
                    "required": ["task_id", "reason", "is_blocker"],
                    "properties": {
                        "task_id": { "type": "string" },
                        "reason": { "type": "string" },
                        "is_blocker": { "type": "boolean" }
                    }
                }),
            ),
            (
                "modify",
                "Modify a task's title/dependencies (with DFS cycle check) or reopen it.",
                json!({
                    "type": "object",
                    "required": ["task_id"],
                    "properties": {
                        "task_id": { "type": "string" },
                        "title": { "type": "string" },
                        "dependencies": { "type": "array", "items": { "type": "string" } },
                        "reopen": { "type": "boolean" }
                    }
                }),
            ),
            (
                "remove",
                "Remove a task node if no other task depends on it.",
                json!({
                    "type": "object",
                    "required": ["task_id"],
                    "properties": {
                        "task_id": { "type": "string" }
                    }
                }),
            ),
        ];

        specs
            .into_iter()
            .map(|(name, desc, schema)| ToolDefinition {
                server_id: server_id.clone(),
                server_name: server_name.clone(),
                name: format!("task.{name}"),
                qualified_name: format!("task__{name}"),
                description: desc.to_owned(),
                input_schema: schema,
            })
            .collect()
    }

    fn safety_class(&self, _tool_name: &str) -> ToolSafetyClass {
        // Atomic DAG state mutations never touch external files or processes directly;
        // they mutate Kestrel's own persisted plan state under deterministic Rust validation.
        ToolSafetyClass::ReadOnly
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        let short = tool_name
            .strip_prefix("task__")
            .or_else(|| tool_name.strip_prefix("task."))
            .unwrap_or(tool_name)
            .to_owned();
        let plans = Arc::clone(&self.plans);
        let ledger = Arc::clone(&self.ledger);
        let conv_id = ctx.conversation_id.clone();
        let project_id = ctx.project_id.clone();
        let project_root: Option<PathBuf> = ctx.project_root.clone();

        Box::pin(async move {
            let Some(cid) = conv_id else {
                return Ok(task_err(
                    tool_call_id,
                    "No active conversation bound for ExecutionPlan state store.".to_owned(),
                ));
            };

            let mut plan = match plans.get_active_plan_for_session(&cid).await {
                Ok(Some(existing)) => existing,
                Ok(None) => default_execution_plan(cid.clone(), project_id),
                Err(err) => return Ok(task_err(tool_call_id, format!("load plan failed: {err}"))),
            };

            let outcome_msg = match short.as_str() {
                "add" => {
                    let title = arguments
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let deps = parse_string_array(arguments.get("dependencies"));
                    match ExecutionStateEngine::add_task(&mut plan, title, deps) {
                        Ok(new_id) => Ok(format!(
                            "Added task '{new_id}' (plan rev {}, total {} tasks).",
                            plan.revision,
                            plan.steps.len()
                        )),
                        Err(err) => Err(err.to_string()),
                    }
                }
                "complete" => {
                    let task_id = arguments
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let evidence = match arguments.get("evidence") {
                        Some(val) => serde_json::from_value::<Vec<EvidenceRef>>(val.clone())
                            .map_err(|e| format!("invalid evidence array: {e}")),
                        None => Err("missing required 'evidence' array".to_owned()),
                    };
                    match evidence {
                        Ok(ev_list) => match ExecutionStateEngine::complete_task(
                            &mut plan,
                            task_id,
                            ev_list,
                            project_root.as_deref(),
                            Some(ledger.as_ref()),
                        ) {
                            Ok(()) => {
                                let (done, total) = ExecutionStateEngine::progress_counts(&plan);
                                Ok(format!(
                                    "Completed task '{task_id}' ({done}/{total} completed, rev {}).",
                                    plan.revision
                                ))
                            }
                            Err(err) => Err(err.to_string()),
                        },
                        Err(e) => Err(e),
                    }
                }
                "fail_or_block" => {
                    let task_id = arguments
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let reason = arguments
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let is_blocker = arguments
                        .get("is_blocker")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    match ExecutionStateEngine::fail_or_block_task(
                        &mut plan, task_id, reason, is_blocker,
                    ) {
                        Ok(()) => Ok(format!(
                            "Updated task '{task_id}' to {} (rev {}).",
                            if is_blocker { "Blocked" } else { "Failed" },
                            plan.revision
                        )),
                        Err(err) => Err(err.to_string()),
                    }
                }
                "modify" => {
                    let task_id = arguments
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let title = arguments
                        .get("title")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let dependencies = arguments
                        .get("dependencies")
                        .map(|v| parse_string_array(Some(v)));
                    let reopen = arguments
                        .get("reopen")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    match ExecutionStateEngine::modify_task(
                        &mut plan,
                        task_id,
                        title,
                        dependencies,
                        reopen,
                    ) {
                        Ok(()) => Ok(format!(
                            "Modified task '{task_id}' (rev {}).",
                            plan.revision
                        )),
                        Err(err) => Err(err.to_string()),
                    }
                }
                "remove" => {
                    let task_id = arguments
                        .get("task_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match ExecutionStateEngine::remove_task(&mut plan, task_id) {
                        Ok(()) => Ok(format!(
                            "Removed task '{task_id}' (rev {}, {} remaining).",
                            plan.revision,
                            plan.steps.len()
                        )),
                        Err(err) => Err(err.to_string()),
                    }
                }
                other => Err(format!("unknown task state mutation tool '{other}'")),
            };

            match outcome_msg {
                Ok(content) => {
                    if let Err(err) = plans.upsert_plan(plan).await {
                        return Ok(task_err(
                            tool_call_id,
                            format!("failed to persist execution plan to SQLite: {err}"),
                        ));
                    }
                    Ok(NativeToolCallResult {
                        result: ToolExecutionResult {
                            tool_call_id,
                            content,
                            is_error: false,
                        },
                        staged_edit: None,
                    })
                }
                Err(msg) => Ok(task_err(tool_call_id, msg)),
            }
        })
    }
}

fn default_execution_plan(
    conversation_id: ConversationId,
    project_id: Option<crate::domain::ProjectId>,
) -> ExecutionPlan {
    let now = unix_timestamp_secs();
    ExecutionPlan {
        id: PlanId::new_ulid(),
        project_id,
        session_id: Some(conversation_id),
        goal_contract_id: None,
        revision: 1,
        approved_revision: None,
        title: "Execution Plan".to_owned(),
        objective: "Active task graph".to_owned(),
        summary: String::new(),
        scope_constraints: Vec::new(),
        steps: Vec::new(),
        clarifications: Vec::new(),
        risks: Vec::new(),
        verification_criteria: Vec::new(),
        estimated_impact: None,
        state: PlanLifecycleState::Executing,
        completion_summary: None,
        revisions: Vec::new(),
        created_at: now,
        updated_at: now,
    }
}

fn parse_string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn task_err(tool_call_id: String, msg: String) -> NativeToolCallResult {
    NativeToolCallResult {
        result: ToolExecutionResult {
            tool_call_id,
            content: msg,
            is_error: true,
        },
        staged_edit: None,
    }
}
