//! Plan Mode lifecycle, validation, revision history, clarification workflow, and recovery.
//!
//! Coordinates with `GoalContract` + `PolicyGate` (`M10.6a`), `AgentEventDispatcher`, and
//! `Resource` references so users review, edit, approve, pause/resume, and audit execution
//! plans before any protected operation runs.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::chat_service::unix_timestamp_secs;
use crate::domain::{ConversationId, ProjectId, new_ulid};
use crate::goal_integrity::GoalContractId;
use crate::resources::{ResourceId, ResourceLifecycleState, validate_safe_relative_path};
use crate::state_store::EvidenceRef;

/// Stable unique identifier for a persisted [`ExecutionPlan`] (ULID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlanId(pub String);

impl PlanId {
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

impl fmt::Display for PlanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Primary interaction & persistence lifecycle states for Plan Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanLifecycleState {
    Planning,
    Clarifying,
    Review,
    Approved,
    Executing,
    Paused,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl PlanLifecycleState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planning => "Planning",
            Self::Clarifying => "Needs clarification",
            Self::Review => "Plan review",
            Self::Approved => "Approved",
            Self::Executing => "Executing",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::Interrupted => "Interrupted",
        }
    }

    #[must_use]
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::Clarifying => "clarifying",
            Self::Review => "review",
            Self::Approved => "approved",
            Self::Executing => "executing",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    /// Protected mutations and command execution are strictly forbidden outside `Executing`.
    #[must_use]
    pub const fn allows_protected_mutations(self) -> bool {
        matches!(self, Self::Executing)
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Operation risk classification displayed on each Plan step card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanOperationClass {
    ReadOnly,
    Planning,
    FileCreation,
    FileModification,
    FileDeletion,
    CommandExecution,
    ExternalIntegration,
}

impl PlanOperationClass {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read-only",
            Self::Planning => "Planning",
            Self::FileCreation => "File creation",
            Self::FileModification => "File modification",
            Self::FileDeletion => "File deletion",
            Self::CommandExecution => "Command execution",
            Self::ExternalIntegration => "External integration",
        }
    }

    #[must_use]
    pub const fn is_protected_mutation(self) -> bool {
        !matches!(self, Self::ReadOnly | Self::Planning)
    }
}

/// Predicted or actual file operation attached to a plan step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannedFileAction {
    Create,
    Modify,
    Delete,
    Inspect,
}

impl PlannedFileAction {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Create => "Create",
            Self::Modify => "Modify",
            Self::Delete => "Delete",
            Self::Inspect => "Inspect",
        }
    }
}

/// File impact entry distinguishing predicted planned changes from actual executed results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanFileImpact {
    pub path: String,
    pub action: PlannedFileAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<ResourceId>,
    pub lifecycle: ResourceLifecycleState,
    #[serde(default)]
    pub actual_performed: bool,
}

/// Execution state of an individual [`PlanStepItem`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Blocked,
    Failed,
    Skipped,
    Cancelled,
}

impl PlanItemStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Blocked => "Blocked",
            Self::Failed => "Failed",
            Self::Skipped => "Skipped",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// One reviewable, editable, dependency-aware step inside an [`ExecutionPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStepItem {
    pub id: String,
    pub order: usize,
    pub title: String,
    pub short_description: String,
    #[serde(default)]
    pub detailed_description: String,
    #[serde(default)]
    pub expected_actions: Vec<String>,
    pub operation_class: PlanOperationClass,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub expected_files: Vec<PlanFileImpact>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub completion_criteria: Vec<String>,
    #[serde(default)]
    pub status: PlanItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_summary: Option<String>,
    /// True for operations (commands, deletes, external calls) that recovery must never
    /// automatically re-run without explicit verification.
    #[serde(default)]
    pub non_idempotent: bool,
    /// Typed, deterministically verified completion evidence attached on `task.complete`.
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    /// Explicit blocker or failure reason recorded via `task.fail_or_block`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

/// Clarification prompt surfaced before approval when essential user intent is missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClarificationQuestion {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_free_text: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

const fn default_true() -> bool {
    true
}

/// Immutable audit entry recorded whenever a plan is created or revised.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRevisionEntry {
    pub revision: u32,
    pub summary: String,
    pub material_change: bool,
    pub created_at: i64,
}

/// Structured post-execution summary separating actual outcomes from the original plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanCompletionSummary {
    pub completed_steps: Vec<String>,
    pub incomplete_steps: Vec<String>,
    pub files_created: Vec<String>,
    pub files_modified: Vec<String>,
    pub files_deleted: Vec<String>,
    pub commands_executed: Vec<String>,
    pub verification_passed: bool,
    pub verification_notes: Vec<String>,
    pub errors_and_warnings: Vec<String>,
    pub deviations: Vec<String>,
    pub suggested_next_actions: Vec<String>,
}

/// Structured validation failure returned by [`PlanValidator::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanValidationError {
    pub field: String,
    pub message: String,
}

/// Authoritative, persistent Plan Mode record stored in SQLite (`execution_plans`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPlan {
    pub id: PlanId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_contract_id: Option<GoalContractId>,
    pub revision: u32,
    /// Approval is strictly bound to a specific validated revision. Any material change
    /// clears `approved_revision` so renewed user consent is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_revision: Option<u32>,
    pub title: String,
    pub objective: String,
    pub summary: String,
    #[serde(default)]
    pub scope_constraints: Vec<String>,
    #[serde(default)]
    pub steps: Vec<PlanStepItem>,
    #[serde(default)]
    pub clarifications: Vec<ClarificationQuestion>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub verification_criteria: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_impact: Option<String>,
    pub state: PlanLifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_summary: Option<PlanCompletionSummary>,
    #[serde(default)]
    pub revisions: Vec<PlanRevisionEntry>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Deterministic validator enforcing step consistency, dependency DAG acyclicity, safe paths,
/// and clarification completeness before approval or execution.
pub struct PlanValidator;

impl PlanValidator {
    #[must_use]
    pub fn validate(plan: &ExecutionPlan) -> Vec<PlanValidationError> {
        let mut errors = Vec::new();
        if plan.title.trim().is_empty() {
            errors.push(PlanValidationError {
                field: "title".to_owned(),
                message: "plan title must not be empty".to_owned(),
            });
        }
        if plan.objective.trim().is_empty() {
            errors.push(PlanValidationError {
                field: "objective".to_owned(),
                message: "plan objective must not be empty".to_owned(),
            });
        }
        if plan.steps.is_empty() {
            errors.push(PlanValidationError {
                field: "steps".to_owned(),
                message: "plan must contain at least one execution step".to_owned(),
            });
        }

        let mut seen_ids = HashSet::new();
        let mut index_by_id = HashMap::new();
        for (idx, step) in plan.steps.iter().enumerate() {
            if step.id.trim().is_empty() {
                errors.push(PlanValidationError {
                    field: format!("steps[{idx}].id"),
                    message: "step id must not be empty".to_owned(),
                });
            } else if !seen_ids.insert(step.id.clone()) {
                errors.push(PlanValidationError {
                    field: format!("steps[{idx}].id"),
                    message: format!("duplicate step id '{}'", step.id),
                });
            } else {
                index_by_id.insert(step.id.as_str(), idx);
            }

            if step.title.trim().is_empty() {
                errors.push(PlanValidationError {
                    field: format!("steps[{idx}].title"),
                    message: "step title must not be empty".to_owned(),
                });
            }

            for file in &step.expected_files {
                if let Err(err) = validate_safe_relative_path(&file.path) {
                    errors.push(PlanValidationError {
                        field: format!("steps[{idx}].expected_files"),
                        message: format!("invalid expected file path '{}': {err}", file.path),
                    });
                }
            }
        }

        for (idx, step) in plan.steps.iter().enumerate() {
            for dep in &step.depends_on {
                match index_by_id.get(dep.as_str()) {
                    None => errors.push(PlanValidationError {
                        field: format!("steps[{idx}].depends_on"),
                        message: format!("step '{}' depends on unknown step '{dep}'", step.id),
                    }),
                    Some(&dep_idx) if dep_idx == idx => errors.push(PlanValidationError {
                        field: format!("steps[{idx}].depends_on"),
                        message: format!("step '{}' cannot depend on itself", step.id),
                    }),
                    Some(&dep_idx) if dep_idx > idx => errors.push(PlanValidationError {
                        field: format!("steps[{idx}].depends_on"),
                        message: format!(
                            "step '{}' appears before its prerequisite '{dep}'",
                            step.id
                        ),
                    }),
                    Some(_) => {}
                }
            }
        }

        if has_dependency_cycle(&plan.steps) {
            errors.push(PlanValidationError {
                field: "steps".to_owned(),
                message: "step dependencies contain a circular cycle".to_owned(),
            });
        }

        for q in &plan.clarifications {
            if q.required && q.answer.as_deref().map(str::trim).unwrap_or("").is_empty() {
                errors.push(PlanValidationError {
                    field: format!("clarifications.{}", q.id),
                    message: format!("required clarification '{}' is unanswered", q.prompt),
                });
            }
        }

        errors
    }

    /// Checks whether reordering `step_id` to `new_index` preserves all dependency constraints.
    #[must_use]
    pub fn can_reorder(plan: &ExecutionPlan, step_id: &str, new_index: usize) -> bool {
        let Some(old_index) = plan.steps.iter().position(|s| s.id == step_id) else {
            return false;
        };
        if new_index >= plan.steps.len() {
            return false;
        }
        let mut simulated = plan.clone();
        let moved = simulated.steps.remove(old_index);
        simulated.steps.insert(new_index, moved);
        for (i, s) in simulated.steps.iter_mut().enumerate() {
            s.order = i + 1;
        }
        Self::validate(&simulated)
            .into_iter()
            .all(|e| !e.field.contains("depends_on") && e.field != "steps")
    }
}

/// Safe, audited mutation and lifecycle controller for [`ExecutionPlan`]s.
pub struct PlanManager;

impl PlanManager {
    /// Creates a new plan starting in `Review` (or `Clarifying` when unanswered required questions exist).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn create_plan(
        project_id: Option<ProjectId>,
        session_id: Option<ConversationId>,
        goal_contract_id: Option<GoalContractId>,
        title: String,
        objective: String,
        summary: String,
        scope_constraints: Vec<String>,
        mut steps: Vec<PlanStepItem>,
        clarifications: Vec<ClarificationQuestion>,
        risks: Vec<String>,
        verification_criteria: Vec<String>,
    ) -> ExecutionPlan {
        for (i, step) in steps.iter_mut().enumerate() {
            step.order = i + 1;
            if step.operation_class.is_protected_mutation()
                && matches!(
                    step.operation_class,
                    PlanOperationClass::FileDeletion
                        | PlanOperationClass::CommandExecution
                        | PlanOperationClass::ExternalIntegration
                )
            {
                step.non_idempotent = true;
            }
        }
        let needs_clarification = clarifications
            .iter()
            .any(|q| q.required && q.answer.as_deref().map(str::trim).unwrap_or("").is_empty());
        let now = unix_timestamp_secs();
        ExecutionPlan {
            id: PlanId::new_ulid(),
            project_id,
            session_id,
            goal_contract_id,
            revision: 1,
            approved_revision: None,
            title,
            objective,
            summary,
            scope_constraints,
            steps,
            clarifications,
            risks,
            verification_criteria,
            estimated_impact: None,
            state: if needs_clarification {
                PlanLifecycleState::Clarifying
            } else {
                PlanLifecycleState::Review
            },
            completion_summary: None,
            revisions: vec![PlanRevisionEntry {
                revision: 1,
                summary: "Initial plan generated".to_owned(),
                material_change: true,
                created_at: now,
            }],
            created_at: now,
            updated_at: now,
        }
    }

    /// Records a user answer to a clarification question while preserving all other answers.
    pub fn answer_clarification(
        plan: &mut ExecutionPlan,
        question_id: &str,
        answer: String,
    ) -> Result<(), String> {
        let Some(q) = plan.clarifications.iter_mut().find(|q| q.id == question_id) else {
            return Err(format!("clarification question '{question_id}' not found"));
        };
        let trimmed = answer.trim().to_owned();
        if trimmed.is_empty() {
            return Err("clarification answer must not be empty".to_owned());
        }
        q.answer = Some(trimmed);
        plan.updated_at = unix_timestamp_secs();
        let all_required_answered = plan
            .clarifications
            .iter()
            .all(|q| !q.required || q.answer.as_deref().is_some_and(|a| !a.trim().is_empty()));
        if all_required_answered && plan.state == PlanLifecycleState::Clarifying {
            plan.state = PlanLifecycleState::Review;
        }
        Ok(())
    }

    /// Edits one step's title/description/operation class and invalidates prior approval if material.
    pub fn edit_step(
        plan: &mut ExecutionPlan,
        step_id: &str,
        new_title: String,
        new_short_description: String,
        new_operation_class: Option<PlanOperationClass>,
    ) -> Result<(), String> {
        let Some(step) = plan.steps.iter_mut().find(|s| s.id == step_id) else {
            return Err(format!("step '{step_id}' not found"));
        };
        if new_title.trim().is_empty() {
            return Err("step title must not be empty".to_owned());
        }
        let op_changed = new_operation_class.is_some_and(|op| op != step.operation_class);
        let desc_changed = new_short_description.trim() != step.short_description.trim();
        let title_changed = new_title.trim() != step.title.trim();

        step.title = new_title.trim().to_owned();
        step.short_description = new_short_description.trim().to_owned();
        if let Some(op) = new_operation_class {
            step.operation_class = op;
        }
        let material = op_changed || desc_changed || title_changed;
        record_revision(plan, format!("Edited step '{step_id}'"), material);
        Ok(())
    }

    /// Appends a new step to the plan, bumping revision and requiring renewed approval.
    pub fn add_step(plan: &mut ExecutionPlan, mut step: PlanStepItem) -> Result<(), String> {
        if plan.steps.iter().any(|s| s.id == step.id) {
            return Err(format!("step id '{}' already exists", step.id));
        }
        step.order = plan.steps.len() + 1;
        let id = step.id.clone();
        plan.steps.push(step);
        record_revision(plan, format!("Added step '{id}'"), true);
        Ok(())
    }

    /// Removes a step if no remaining step depends on it (or clears dangling references safely).
    pub fn remove_step(plan: &mut ExecutionPlan, step_id: &str) -> Result<(), String> {
        let Some(pos) = plan.steps.iter().position(|s| s.id == step_id) else {
            return Err(format!("step '{step_id}' not found"));
        };
        let dependents: Vec<String> = plan
            .steps
            .iter()
            .filter(|s| s.depends_on.iter().any(|d| d == step_id))
            .map(|s| s.id.clone())
            .collect();
        if !dependents.is_empty() {
            return Err(format!(
                "cannot remove step '{step_id}' while steps {:?} depend on it",
                dependents
            ));
        }
        plan.steps.remove(pos);
        for (i, s) in plan.steps.iter_mut().enumerate() {
            s.order = i + 1;
        }
        record_revision(plan, format!("Removed step '{step_id}'"), true);
        Ok(())
    }

    /// Reorders an independent step only when dependency constraints remain valid.
    pub fn reorder_step(
        plan: &mut ExecutionPlan,
        step_id: &str,
        new_index: usize,
    ) -> Result<(), String> {
        if !PlanValidator::can_reorder(plan, step_id, new_index) {
            return Err(format!(
                "cannot move step '{step_id}' to position {} without violating step dependencies",
                new_index + 1
            ));
        }
        let old_index = plan
            .steps
            .iter()
            .position(|s| s.id == step_id)
            .ok_or_else(|| format!("step '{step_id}' not found"))?;
        let step = plan.steps.remove(old_index);
        plan.steps.insert(new_index, step);
        for (i, s) in plan.steps.iter_mut().enumerate() {
            s.order = i + 1;
        }
        record_revision(
            plan,
            format!("Reordered step '{step_id}' to position {}", new_index + 1),
            false,
        );
        Ok(())
    }

    /// Incorporates an additional requirement without discarding the existing plan or objective.
    pub fn add_requirement(plan: &mut ExecutionPlan, requirement: String) -> Result<(), String> {
        let trimmed = requirement.trim().to_owned();
        if trimmed.is_empty() {
            return Err("requirement must not be empty".to_owned());
        }
        if !plan.scope_constraints.iter().any(|c| c == &trimmed) {
            plan.scope_constraints.push(trimmed.clone());
        }
        record_revision(plan, format!("Added requirement: {trimmed}"), true);
        Ok(())
    }

    /// Approves a specific validated revision of `plan`.
    pub fn approve_revision(
        plan: &mut ExecutionPlan,
        expected_revision: u32,
    ) -> Result<(), Vec<PlanValidationError>> {
        if plan.revision != expected_revision {
            return Err(vec![PlanValidationError {
                field: "revision".to_owned(),
                message: format!(
                    "approval targets stale revision {expected_revision}; current revision is {}",
                    plan.revision
                ),
            }]);
        }
        let issues = PlanValidator::validate(plan);
        if !issues.is_empty() {
            return Err(issues);
        }
        plan.approved_revision = Some(plan.revision);
        plan.state = PlanLifecycleState::Approved;
        plan.updated_at = unix_timestamp_secs();
        Ok(())
    }

    /// Transitions an approved, validated plan into `Executing`. Rejects unapproved or stale plans.
    pub fn begin_execution(plan: &mut ExecutionPlan) -> Result<(), String> {
        if plan.approved_revision != Some(plan.revision) {
            return Err(
                "cannot start execution: current plan revision has not been approved by the user"
                    .to_owned(),
            );
        }
        let issues = PlanValidator::validate(plan);
        if !issues.is_empty() {
            return Err(format!(
                "cannot start execution: plan validation failed ({})",
                issues[0].message
            ));
        }
        plan.state = PlanLifecycleState::Executing;
        plan.updated_at = unix_timestamp_secs();
        Ok(())
    }

    /// Enforces prerequisite completion before executing `step_id`.
    pub fn ensure_step_ready(plan: &ExecutionPlan, step_id: &str) -> Result<(), String> {
        if !plan.state.allows_protected_mutations() {
            return Err(format!(
                "plan state '{}' does not permit executing protected steps",
                plan.state.label()
            ));
        }
        let Some(step) = plan.steps.iter().find(|s| s.id == step_id) else {
            return Err(format!("step '{step_id}' not found"));
        };
        for dep in &step.depends_on {
            let satisfied = plan
                .steps
                .iter()
                .find(|s| s.id == *dep)
                .is_some_and(|s| s.status == PlanItemStatus::Completed);
            if !satisfied {
                return Err(format!(
                    "step '{step_id}' cannot execute before prerequisite '{dep}' completes"
                ));
            }
        }
        Ok(())
    }

    /// Pauses an actively executing plan cleanly.
    pub fn pause(plan: &mut ExecutionPlan) -> Result<(), String> {
        if plan.state != PlanLifecycleState::Executing {
            return Err("only an executing plan can be paused".to_owned());
        }
        plan.state = PlanLifecycleState::Paused;
        plan.updated_at = unix_timestamp_secs();
        Ok(())
    }

    /// Resumes a paused or interrupted plan ONLY after verifying approval is still valid and
    /// never repeating already-completed non-idempotent steps.
    pub fn resume_from_checkpoint(plan: &mut ExecutionPlan) -> Result<Vec<String>, String> {
        if !matches!(
            plan.state,
            PlanLifecycleState::Paused | PlanLifecycleState::Interrupted
        ) {
            return Err(format!(
                "cannot resume plan from state '{}'",
                plan.state.label()
            ));
        }
        if plan.approved_revision != Some(plan.revision) {
            return Err(
                "cannot resume: plan revision changed since last approval; re-approval required"
                    .to_owned(),
            );
        }
        let issues = PlanValidator::validate(plan);
        if !issues.is_empty() {
            return Err(format!(
                "cannot resume: plan failed validation ({})",
                issues[0].message
            ));
        }
        let mut skipped_completed = Vec::new();
        for step in &mut plan.steps {
            if step.status == PlanItemStatus::Completed {
                skipped_completed.push(step.id.clone());
            } else if matches!(
                step.status,
                PlanItemStatus::Running | PlanItemStatus::Blocked
            ) {
                if step.non_idempotent {
                    // Never blindly re-execute an interrupted non-idempotent step!
                    step.status = PlanItemStatus::Blocked;
                } else {
                    step.status = PlanItemStatus::Pending;
                }
            }
        }
        plan.state = PlanLifecycleState::Executing;
        plan.updated_at = unix_timestamp_secs();
        Ok(skipped_completed)
    }

    /// Rejects or cancels a plan cleanly.
    pub fn reject_or_cancel(plan: &mut ExecutionPlan, reason: &str) {
        plan.state = PlanLifecycleState::Cancelled;
        plan.approved_revision = None;
        for step in &mut plan.steps {
            if matches!(
                step.status,
                PlanItemStatus::Pending | PlanItemStatus::Running
            ) {
                step.status = PlanItemStatus::Cancelled;
            }
        }
        plan.revisions.push(PlanRevisionEntry {
            revision: plan.revision,
            summary: format!("Cancelled: {reason}"),
            material_change: false,
            created_at: unix_timestamp_secs(),
        });
        plan.updated_at = unix_timestamp_secs();
    }

    /// Finalizes a plan strictly according to objective verification results — never marking
    /// `Completed` merely because execution stopped.
    pub fn finalize_with_verification(plan: &mut ExecutionPlan, summary: PlanCompletionSummary) {
        let all_steps_done = summary.incomplete_steps.is_empty();
        plan.state = if summary.verification_passed && all_steps_done {
            PlanLifecycleState::Completed
        } else {
            PlanLifecycleState::Failed
        };
        plan.completion_summary = Some(summary);
        plan.updated_at = unix_timestamp_secs();
    }

    /// Marks an in-progress plan recovered from SQLite after a restart as `Interrupted` so it
    /// is never presented as actively running.
    pub fn mark_recovered_interrupted(plan: &mut ExecutionPlan) {
        if matches!(
            plan.state,
            PlanLifecycleState::Planning | PlanLifecycleState::Executing
        ) {
            plan.state = PlanLifecycleState::Interrupted;
            for step in &mut plan.steps {
                if step.status == PlanItemStatus::Running {
                    step.status = if step.non_idempotent {
                        PlanItemStatus::Blocked
                    } else {
                        PlanItemStatus::Pending
                    };
                }
            }
            plan.updated_at = unix_timestamp_secs();
        }
    }
}

fn record_revision(plan: &mut ExecutionPlan, summary: String, material_change: bool) {
    let now = unix_timestamp_secs();
    plan.revision = plan.revision.saturating_add(1);
    if material_change {
        plan.approved_revision = None;
        if plan.state == PlanLifecycleState::Approved {
            plan.state = PlanLifecycleState::Review;
        }
    }
    plan.revisions.push(PlanRevisionEntry {
        revision: plan.revision,
        summary,
        material_change,
        created_at: now,
    });
    plan.updated_at = now;
}

fn has_dependency_cycle(steps: &[PlanStepItem]) -> bool {
    let deps: HashMap<&str, &[String]> = steps
        .iter()
        .map(|s| (s.id.as_str(), s.depends_on.as_slice()))
        .collect();
    let mut state: HashMap<&str, u8> = HashMap::new(); // 0=unvisited, 1=visiting, 2=done

    fn dfs<'a>(
        node: &'a str,
        deps: &HashMap<&'a str, &'a [String]>,
        state: &mut HashMap<&'a str, u8>,
    ) -> bool {
        state.insert(node, 1);
        if let Some(list) = deps.get(node) {
            for dep in *list {
                match state.get(dep.as_str()).copied().unwrap_or(0) {
                    1 => return true,
                    0 if deps.contains_key(dep.as_str()) && dfs(dep.as_str(), deps, state) => {
                        return true;
                    }
                    _ => {}
                }
            }
        }
        state.insert(node, 2);
        false
    }

    for key in deps.keys() {
        if state.get(key).copied().unwrap_or(0) == 0 && dfs(key, &deps, &mut state) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_steps() -> Vec<PlanStepItem> {
        vec![
            PlanStepItem {
                id: "s1".to_owned(),
                order: 1,
                title: "Inspect project files".to_owned(),
                short_description: "Read existing layout".to_owned(),
                detailed_description: String::new(),
                expected_actions: vec!["list_dir".to_owned()],
                operation_class: PlanOperationClass::ReadOnly,
                depends_on: Vec::new(),
                expected_files: vec![PlanFileImpact {
                    path: "README.md".to_owned(),
                    action: PlannedFileAction::Inspect,
                    resource_id: None,
                    lifecycle: ResourceLifecycleState::Existing,
                    actual_performed: false,
                }],
                risks: Vec::new(),
                completion_criteria: vec!["Project structure mapped".to_owned()],
                status: PlanItemStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            },
            PlanStepItem {
                id: "s2".to_owned(),
                order: 2,
                title: "Create index.html".to_owned(),
                short_description: "Generate responsive page".to_owned(),
                detailed_description: String::new(),
                expected_actions: vec!["propose_edit".to_owned()],
                operation_class: PlanOperationClass::FileCreation,
                depends_on: vec!["s1".to_owned()],
                expected_files: vec![PlanFileImpact {
                    path: "index.html".to_owned(),
                    action: PlannedFileAction::Create,
                    resource_id: None,
                    lifecycle: ResourceLifecycleState::Planned,
                    actual_performed: false,
                }],
                risks: Vec::new(),
                completion_criteria: vec!["index.html staged".to_owned()],
                status: PlanItemStatus::Pending,
                actual_summary: None,
                non_idempotent: false,
                evidence: Vec::new(),
                blocked_reason: None,
            },
        ]
    }

    #[test]
    fn approval_is_revision_specific_and_material_edits_invalidate_approval() {
        let mut plan = PlanManager::create_plan(
            None,
            None,
            None,
            "Build portfolio".to_owned(),
            "Create responsive portfolio".to_owned(),
            "2-step plan".to_owned(),
            vec!["No external bundler".to_owned()],
            sample_steps(),
            Vec::new(),
            Vec::new(),
            vec!["HTML validates".to_owned()],
        );
        assert_eq!(plan.state, PlanLifecycleState::Review);
        assert!(PlanManager::begin_execution(&mut plan).is_err());

        PlanManager::approve_revision(&mut plan, 1).expect("revision 1 validates and approves");
        assert_eq!(plan.approved_revision, Some(1));

        // Material change invalidates prior approval.
        PlanManager::add_requirement(&mut plan, "Include dark mode toggle".to_owned()).unwrap();
        assert_eq!(plan.revision, 2);
        assert_eq!(plan.approved_revision, None);
        assert_eq!(plan.state, PlanLifecycleState::Review);
        assert!(PlanManager::approve_revision(&mut plan, 1).is_err());
        assert!(PlanManager::begin_execution(&mut plan).is_err());
    }

    #[test]
    fn dependency_order_blocks_invalid_reorder_and_recovery_guards_non_idempotent_steps() {
        let mut plan = PlanManager::create_plan(
            None,
            None,
            None,
            "Deploy check".to_owned(),
            "Verify & clean".to_owned(),
            "2-step plan".to_owned(),
            Vec::new(),
            sample_steps(),
            Vec::new(),
            Vec::new(),
            vec!["Checks pass".to_owned()],
        );
        // Moving s2 before s1 violates depends_on = ["s1"]!
        assert!(!PlanValidator::can_reorder(&plan, "s2", 0));
        assert!(PlanManager::reorder_step(&mut plan, "s2", 0).is_err());

        plan.steps[1].non_idempotent = true;
        PlanManager::approve_revision(&mut plan, 1).unwrap();
        PlanManager::begin_execution(&mut plan).unwrap();
        plan.steps[0].status = PlanItemStatus::Completed;
        plan.steps[1].status = PlanItemStatus::Running;

        // Simulate crash recovery -> non-idempotent Running step becomes Blocked (never blindly re-run!).
        PlanManager::mark_recovered_interrupted(&mut plan);
        assert_eq!(plan.state, PlanLifecycleState::Interrupted);
        assert_eq!(plan.steps[1].status, PlanItemStatus::Blocked);
        let skipped = PlanManager::resume_from_checkpoint(&mut plan).unwrap();
        assert_eq!(skipped, vec!["s1".to_owned()]);
        assert_eq!(plan.steps[1].status, PlanItemStatus::Blocked);
    }
}
