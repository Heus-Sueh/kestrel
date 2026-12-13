//! Parts G, H, I & J of the Small-Model Optimization Layer (`M9` Extension):
//! - **Part G:** Tool Affordance Optimization, Contextual Tool Selection, Tool Output Filtering,
//!   and Deterministic Tool Error Translation
//! - **Part H:** Deterministic Workflow Execution (sequential + bounded parallel read-only steps,
//!   approval gates for protected actions, conditional branching, cancellation & evidence)
//! - **Part I:** Failure Classification (all 13 categories), Targeted Localized Repair,
//!   Adaptive Retry Strategy & Retry Budget Allocation
//! - **Part J:** Completion Evidence & Independent Deterministic Verification

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::chat_service::unix_timestamp_secs;
use crate::context::{TokenizerProfile, estimate_tokens_for_model};
use crate::domain::{ToolDefinition, ToolExecutionContext, ToolSafetyClass};
use crate::goal_integrity::{
    GoalContract, InstructionAuthority, PolicyDecision, PolicyGate, ToolGateRequest,
};
use crate::ports::BoxFuture;
use crate::small_model::prompt_and_memory::{
    ExecutionPhase, StructuredWorkingMemory, WorkingMemoryEvidence,
};
use crate::small_model::skill_registry::{TaskClassification, TaskType};

/// Selects and optimizes tools relevant to `classification` and `phase` without ever granting
/// capabilities that are not already registered in `available_tools` (Part G1 & G2).
#[must_use]
pub fn optimize_tools_for_task(
    available_tools: &[ToolDefinition],
    classification: &TaskClassification,
    phase: ExecutionPhase,
    max_tools: usize,
) -> Vec<ToolDefinition> {
    let mut selected: Vec<ToolDefinition> = available_tools
        .iter()
        .filter(|tool| tool_relevant_for_task_and_phase(tool, classification, phase))
        .cloned()
        .map(compact_tool_affordance)
        .collect();

    selected.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    if max_tools > 0 && selected.len() > max_tools {
        selected.truncate(max_tools);
    }
    selected
}

fn tool_relevant_for_task_and_phase(
    tool: &ToolDefinition,
    classification: &TaskClassification,
    phase: ExecutionPhase,
) -> bool {
    let qn = tool.qualified_name.as_str();
    let is_coding = qn.starts_with("coding__");
    let is_web = qn.starts_with("web__");
    let is_mutating_name = qn.contains("propose_edit")
        || qn.contains("write")
        || qn.contains("delete")
        || qn.contains("commit")
        || qn.contains("run_command");

    // In Understand / Plan phases, hide mutating tools so small models inspect before modifying.
    if matches!(phase, ExecutionPhase::Understand | ExecutionPhase::Plan) && is_mutating_name {
        return false;
    }

    match classification.task_type {
        TaskType::Chat => {
            // Simple chat keeps web tools if enabled, plus MCP tools, while skipping coding tools unless project-bound.
            is_web || (!is_coding) || classification.has_project_context
        }
        TaskType::Research => is_web || qn.contains("read_file") || qn.contains("search"),
        TaskType::Coding | TaskType::Debugging | TaskType::Planning => {
            is_coding || is_web || !is_coding
        }
        TaskType::DocumentAnalysis | TaskType::DataAnalysis | TaskType::Other => true,
    }
}

fn compact_tool_affordance(mut tool: ToolDefinition) -> ToolDefinition {
    // Normalize whitespace and cap overly verbose third-party descriptions for small models.
    let collapsed = tool
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() > 260 {
        let prefix: String = collapsed.chars().take(257).collect();
        tool.description = format!("{prefix}...");
    } else {
        tool.description = collapsed;
    }
    tool
}

/// Structured bounded tool output produced by [`filter_tool_output`] (Part G3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilteredToolOutput {
    pub tool_name: String,
    pub exit_code: Option<i32>,
    pub filtered_content: String,
    pub extracted_diagnostics: Vec<String>,
    pub file_line_refs: Vec<String>,
    pub truncated: bool,
    pub original_chars: usize,
    pub full_output_reference: Option<String>,
}

/// Filters large tool outputs into compact, evidence-preserving diagnostics while retaining
/// exit codes, file:line pointers, and full-output reference links (Part G3).
#[must_use]
pub fn filter_tool_output(
    tool_name: &str,
    raw_output: &str,
    exit_code: Option<i32>,
    max_tokens: usize,
    full_output_reference: Option<String>,
    tokenizer: TokenizerProfile,
) -> FilteredToolOutput {
    let original_chars = raw_output.chars().count();
    let mut diagnostics = Vec::new();
    let mut file_line_refs = Vec::new();
    let mut seen_refs = HashSet::new();

    for line in raw_output.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("error")
            || lower.starts_with("warning:")
            || lower.contains("panicked at")
            || lower.contains("failed")
            || lower.contains("traceback")
            || lower.contains("syntaxerror")
            || lower.contains("typeerror")
        {
            diagnostics.push(trimmed.chars().take(220).collect::<String>());
        }
        if let Some(loc) = extract_file_line_reference(trimmed)
            && seen_refs.insert(loc.clone())
        {
            file_line_refs.push(loc);
        }
    }
    diagnostics.truncate(16);
    file_line_refs.truncate(16);

    let est_tokens = estimate_tokens_for_model(raw_output, tokenizer);
    if est_tokens <= max_tokens {
        return FilteredToolOutput {
            tool_name: tool_name.to_owned(),
            exit_code,
            filtered_content: raw_output.to_owned(),
            extracted_diagnostics: diagnostics,
            file_line_refs,
            truncated: false,
            original_chars,
            full_output_reference,
        };
    }

    let mut sections = Vec::new();
    if let Some(code) = exit_code {
        sections.push(format!("[{tool_name} exit_code={code}]"));
    }
    if !diagnostics.is_empty() {
        sections.push(format!("Key diagnostics:\n{}", diagnostics.join("\n")));
    }
    if !file_line_refs.is_empty() {
        sections.push(format!("Locations: {}", file_line_refs.join(", ")));
    }

    // Preserve head + tail excerpt cleanly along UTF-8 char boundaries.
    let budget_chars = max_tokens.saturating_mul(3).max(240);
    let head_chars = (budget_chars * 55) / 100;
    let tail_chars = (budget_chars * 30) / 100;
    let head: String = raw_output.chars().take(head_chars).collect();
    let tail: String = raw_output
        .chars()
        .rev()
        .take(tail_chars)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    sections.push(format!(
        "Excerpt:\n{head}\n... [truncated {original_chars} chars; full_ref={}] ...\n{tail}",
        full_output_reference.as_deref().unwrap_or("none")
    ));

    FilteredToolOutput {
        tool_name: tool_name.to_owned(),
        exit_code,
        filtered_content: sections.join("\n\n"),
        extracted_diagnostics: diagnostics,
        file_line_refs,
        truncated: true,
        original_chars,
        full_output_reference,
    }
}

/// All 13 deterministic failure categories specified in Part I1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    SyntaxError,
    TypeError,
    ToolInvocationError,
    ToolExecutionError,
    ContextOverflow,
    ResourceExhaustion,
    PermissionDenied,
    ValidationFailure,
    LogicFailure,
    RequirementMismatch,
    RetrievalFailure,
    RuntimeFailure,
    UnknownFailure,
}

impl FailureCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SyntaxError => "syntax_error",
            Self::TypeError => "type_error",
            Self::ToolInvocationError => "tool_invocation_error",
            Self::ToolExecutionError => "tool_execution_error",
            Self::ContextOverflow => "context_overflow",
            Self::ResourceExhaustion => "resource_exhaustion",
            Self::PermissionDenied => "permission_denied",
            Self::ValidationFailure => "validation_failure",
            Self::LogicFailure => "logic_failure",
            Self::RequirementMismatch => "requirement_mismatch",
            Self::RetrievalFailure => "retrieval_failure",
            Self::RuntimeFailure => "runtime_failure",
            Self::UnknownFailure => "unknown_failure",
        }
    }

    /// Distinguishes deterministically recoverable errors from non-recoverable policy/constraint errors.
    #[must_use]
    pub const fn is_recoverable(self) -> bool {
        !matches!(
            self,
            Self::PermissionDenied | Self::RequirementMismatch | Self::ResourceExhaustion
        )
    }
}

/// Normalized, actionable tool/compiler error preserving confirmed diagnostics separately from
/// suggested next actions (Part G4 & I1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedToolError {
    pub operation: String,
    pub category: FailureCategory,
    pub failure_summary: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub expected: Option<String>,
    pub found: Option<String>,
    pub confirmed_diagnostic: String,
    pub suggested_next_action: String,
    pub recoverable: bool,
}

impl NormalizedToolError {
    /// Formats compact normalized feedback for small models (Part G4).
    #[must_use]
    pub fn format_compact(&self) -> String {
        let mut lines = vec![
            format!("Operation: {}", self.operation),
            format!(
                "Failure: {} ({})",
                self.failure_summary,
                self.category.as_str()
            ),
        ];
        if let Some(ref file) = self.file {
            lines.push(format!("File: {file}"));
        }
        if let Some(line) = self.line {
            lines.push(format!("Location: line {line}"));
        }
        if let Some(ref exp) = self.expected {
            lines.push(format!("Expected: {exp}"));
        }
        if let Some(ref found) = self.found {
            lines.push(format!("Found: {found}"));
        }
        lines.push(format!(
            "Suggested next action: {}",
            self.suggested_next_action
        ));
        lines.join("\n")
    }
}

/// Deterministically classifies a raw tool/runtime error into a [`FailureCategory`] (Part I1).
#[must_use]
pub fn classify_failure(raw_error: &str) -> FailureCategory {
    let lower = raw_error.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("blocked by policy")
        || lower.contains("policy_denied")
        || lower.contains("approval denied")
        || lower.contains("unauthorized")
        || lower.contains("network_disallowed")
    {
        return FailureCategory::PermissionDenied;
    }
    if lower.contains("context length")
        || lower.contains("context_limit")
        || lower.contains("exceeds the available context")
        || lower.contains("maximum context")
    {
        return FailureCategory::ContextOverflow;
    }
    if lower.contains("out of memory")
        || lower.contains("oom")
        || lower.contains("vram")
        || lower.contains("cuda out of memory")
    {
        return FailureCategory::ResourceExhaustion;
    }
    if lower.contains("e0308")
        || lower.contains("mismatched types")
        || lower.contains("typeerror")
        || lower.contains("type mismatch")
    {
        return FailureCategory::TypeError;
    }
    if lower.contains("syntaxerror")
        || lower.contains("parse error")
        || lower.contains("expected `;`")
        || lower.contains("unexpected token")
        || lower.contains("invalid json")
    {
        return FailureCategory::SyntaxError;
    }
    if lower.contains("schema validation")
        || lower.contains("validation failed")
        || lower.contains("missing required field")
    {
        return FailureCategory::ValidationFailure;
    }
    if lower.contains("invalid arguments")
        || lower.contains("unknown tool")
        || lower.contains("missing required argument")
    {
        return FailureCategory::ToolInvocationError;
    }
    if lower.contains("assertion")
        || lower.contains("test result: failed")
        || lower.contains("assertion `left == right` failed")
    {
        return FailureCategory::LogicFailure;
    }
    if lower.contains("no such file")
        || lower.contains("not found in index")
        || lower.contains("retrieval")
    {
        return FailureCategory::RetrievalFailure;
    }
    if lower.contains("requirement") || lower.contains("constraint violation") {
        return FailureCategory::RequirementMismatch;
    }
    if lower.contains("connection refused")
        || lower.contains("timed out")
        || lower.contains("provider unreachable")
    {
        return FailureCategory::RuntimeFailure;
    }
    if lower.contains("exited with code") || lower.contains("command failed") {
        return FailureCategory::ToolExecutionError;
    }
    FailureCategory::UnknownFailure
}

/// Normalizes a raw backend/compiler/tool error into compact structured diagnostics (Part G4).
#[must_use]
pub fn normalize_tool_error(operation: &str, raw_error: &str) -> NormalizedToolError {
    let category = classify_failure(raw_error);
    let mut file = None;
    let mut line = None;
    let mut expected = None;
    let mut found = None;

    for raw_line in raw_error.lines() {
        let trimmed = raw_line.trim();
        if file.is_none()
            && let Some((f, l)) = parse_file_and_line(trimmed)
        {
            file = Some(f);
            line = Some(l);
        }
        if expected.is_none()
            && let Some(idx) = trimmed.find("expected `")
        {
            let rest = &trimmed[idx + "expected `".len()..];
            if let Some(end) = rest.find('`') {
                expected = Some(rest[..end].to_owned());
            }
        }
        if found.is_none()
            && let Some(idx) = trimmed.find("found `")
        {
            let rest = &trimmed[idx + "found `".len()..];
            if let Some(end) = rest.find('`') {
                found = Some(rest[..end].to_owned());
            }
        }
    }

    let failure_summary = match category {
        FailureCategory::TypeError => "type mismatch".into(),
        FailureCategory::SyntaxError => "syntax or parse error".into(),
        FailureCategory::PermissionDenied => "permission or policy denial".into(),
        FailureCategory::ContextOverflow => "context window limit exceeded".into(),
        FailureCategory::ResourceExhaustion => "memory or VRAM exhausted".into(),
        FailureCategory::ValidationFailure => "schema or contract validation failed".into(),
        FailureCategory::ToolInvocationError => "invalid tool call arguments".into(),
        FailureCategory::LogicFailure => "test or assertion failure".into(),
        FailureCategory::RetrievalFailure => "requested file or context missing".into(),
        FailureCategory::RequirementMismatch => "violated user or goal constraint".into(),
        FailureCategory::RuntimeFailure => "runtime or transport failure".into(),
        FailureCategory::ToolExecutionError => "command exited with error".into(),
        FailureCategory::UnknownFailure => "execution error".into(),
    };

    let suggested_next_action = match (&file, line, category) {
        (Some(f), Some(l), FailureCategory::TypeError | FailureCategory::SyntaxError) => {
            format!("inspect {f} at line {l} and align the expression with confirmed diagnostics")
        }
        (_, _, FailureCategory::PermissionDenied) => {
            "stop and request explicit user authorization or respect active Goal Contract scope"
                .into()
        }
        (_, _, FailureCategory::ContextOverflow) => {
            "compact conversation history and trim optional context before retrying".into()
        }
        (_, _, FailureCategory::ToolInvocationError) => {
            "verify required tool arguments against the tool schema before retrying".into()
        }
        (_, _, FailureCategory::LogicFailure) => {
            "inspect the failing assertion and fix the targeted logic without reverting passing work"
                .into()
        }
        _ => "inspect the confirmed diagnostic output before retrying the failed step".into(),
    };

    let confirmed_diagnostic = raw_error
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no diagnostic line reported")
        .chars()
        .take(240)
        .collect();

    NormalizedToolError {
        operation: operation.to_owned(),
        category,
        failure_summary,
        file,
        line,
        expected,
        found,
        confirmed_diagnostic,
        suggested_next_action,
        recoverable: category.is_recoverable(),
    }
}

/// Adaptive per-category retry policy & repeated-failure detector (Part I3 & I4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptiveRetryPolicy {
    pub max_total_retries: u32,
    pub max_identical_failures: u32,
    pub per_category_limits: BTreeMap<String, u32>,
}

impl Default for AdaptiveRetryPolicy {
    fn default() -> Self {
        let mut limits = BTreeMap::new();
        limits.insert(FailureCategory::SyntaxError.as_str().into(), 2);
        limits.insert(FailureCategory::TypeError.as_str().into(), 2);
        limits.insert(FailureCategory::ToolInvocationError.as_str().into(), 2);
        limits.insert(FailureCategory::ValidationFailure.as_str().into(), 2);
        limits.insert(FailureCategory::ContextOverflow.as_str().into(), 2);
        limits.insert(FailureCategory::LogicFailure.as_str().into(), 2);
        limits.insert(FailureCategory::ToolExecutionError.as_str().into(), 1);
        limits.insert(FailureCategory::RuntimeFailure.as_str().into(), 1);
        limits.insert(FailureCategory::RetrievalFailure.as_str().into(), 1);
        limits.insert(FailureCategory::PermissionDenied.as_str().into(), 0);
        limits.insert(FailureCategory::RequirementMismatch.as_str().into(), 0);
        limits.insert(FailureCategory::ResourceExhaustion.as_str().into(), 0);
        limits.insert(FailureCategory::UnknownFailure.as_str().into(), 1);
        Self {
            max_total_retries: 4,
            max_identical_failures: 2,
            per_category_limits: limits,
        }
    }
}

/// Tracks retry attempts across a task to prevent blind loops (Part I3 & I4).
#[derive(Debug, Clone, Default)]
pub struct RetryBudgetTracker {
    total_retries: u32,
    per_category: HashMap<FailureCategory, u32>,
    signature_counts: HashMap<String, u32>,
}

/// Decision returned by [`RetryBudgetTracker::evaluate_retry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryDecision {
    Allow {
        attempt_number: u32,
        remaining_for_category: u32,
    },
    Stop {
        reason: String,
    },
}

impl RetryBudgetTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn evaluate_retry(
        &mut self,
        policy: &AdaptiveRetryPolicy,
        error: &NormalizedToolError,
    ) -> RetryDecision {
        if !error.recoverable {
            return RetryDecision::Stop {
                reason: format!(
                    "Failure category '{}' is non-recoverable; refusing blind retry.",
                    error.category.as_str()
                ),
            };
        }
        let cat_limit = policy
            .per_category_limits
            .get(error.category.as_str())
            .copied()
            .unwrap_or(1);
        let cat_used = self.per_category.get(&error.category).copied().unwrap_or(0);
        if cat_used >= cat_limit {
            return RetryDecision::Stop {
                reason: format!(
                    "Retry budget exhausted for '{}' ({cat_used}/{cat_limit}).",
                    error.category.as_str()
                ),
            };
        }
        if self.total_retries >= policy.max_total_retries {
            return RetryDecision::Stop {
                reason: format!(
                    "Total retry budget exhausted ({}/{}).",
                    self.total_retries, policy.max_total_retries
                ),
            };
        }
        let sig = format!(
            "{}:{}:{:?}:{:?}",
            error.operation,
            error.category.as_str(),
            error.file,
            error.line
        );
        let sig_count = self.signature_counts.entry(sig).or_insert(0);
        *sig_count += 1;
        if *sig_count > policy.max_identical_failures {
            return RetryDecision::Stop {
                reason: format!(
                    "Repeated identical failure detected ({} occurrences) with no progress.",
                    *sig_count
                ),
            };
        }

        self.total_retries += 1;
        let next_cat = cat_used + 1;
        self.per_category.insert(error.category, next_cat);
        RetryDecision::Allow {
            attempt_number: next_cat,
            remaining_for_category: cat_limit.saturating_sub(next_cat),
        }
    }
}

/// Compact localized recovery packet containing ONLY the failed step's context (Part I2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetedRepairPacket {
    pub failed_step_id: String,
    pub preserved_completed_steps: Vec<String>,
    pub normalized_error: NormalizedToolError,
    pub focused_prompt: String,
}

/// Builds a bounded localized repair packet preserving prior successful steps (Part I2).
#[must_use]
pub fn build_targeted_repair_packet(
    failed_step_id: &str,
    working_memory: &StructuredWorkingMemory,
    error: NormalizedToolError,
) -> TargetedRepairPacket {
    let preserved = working_memory.completed_steps.clone();
    let focused_prompt = format!(
        "[Targeted Repair for step '{failed_step_id}']\n\
         Preserved completed steps (do NOT redo): {}\n\n\
         {}\n\n\
         Return a minimal correction addressing only this failed step.",
        if preserved.is_empty() {
            "none".to_owned()
        } else {
            preserved.join(", ")
        },
        error.format_compact()
    );
    TargetedRepairPacket {
        failed_step_id: failed_step_id.to_owned(),
        preserved_completed_steps: preserved,
        normalized_error: error,
        focused_prompt,
    }
}

/// One deterministic step inside a [`DeterministicWorkflow`] (Part H).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStep {
    pub id: String,
    pub title: String,
    pub tool_name: String,
    #[serde(default)]
    pub arguments: Value,
    pub safety_class: ToolSafetyClass,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Optional condition: only run if the named predecessor step succeeded (`Some(id)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_only_if_succeeded: Option<String>,
}

/// Reusable deterministic workflow contract (Part H).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeterministicWorkflow {
    pub id: String,
    pub name: String,
    pub steps: Vec<WorkflowStep>,
    pub max_parallel_readonly: usize,
}

/// Terminal state of a single [`WorkflowStep`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepState {
    Completed,
    Failed,
    BlockedByPolicy,
    ApprovalDenied,
    SkippedByCondition,
    Cancelled,
}

/// Recorded outcome of executing one [`WorkflowStep`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStepOutcome {
    pub step_id: String,
    pub state: WorkflowStepState,
    pub output_summary: String,
    pub normalized_error: Option<NormalizedToolError>,
}

/// Full execution report from [`run_deterministic_workflow`] (Part H).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowExecutionReport {
    pub workflow_id: String,
    pub outcomes: Vec<WorkflowStepOutcome>,
    pub evidence: Vec<WorkingMemoryEvidence>,
    pub requires_model_or_user_decision: bool,
    pub stopped_reason: Option<String>,
}

/// Executor callback for one workflow step (keeps workflow engine testable and decoupled).
pub type WorkflowStepExecutor = Arc<
    dyn Fn(
            WorkflowStep,
            ToolExecutionContext,
            CancellationToken,
        ) -> BoxFuture<'static, Result<String, String>>
        + Send
        + Sync,
>;

/// Approval gate callback invoked for every protected step (`safety_class.requires_explicit_approval()`).
pub type WorkflowApprovalGate =
    Arc<dyn Fn(&WorkflowStep) -> BoxFuture<'static, bool> + Send + Sync>;

/// Executes predictable steps deterministically with dependency ordering, bounded parallel
/// read-only execution, `PolicyGate` enforcement, and mandatory approval for protected steps
/// (never auto-approving mutations/commands/commits just because they are in a workflow) (Part H).
pub async fn run_deterministic_workflow(
    workflow: &DeterministicWorkflow,
    goal_contract: Option<&GoalContract>,
    tool_ctx: &ToolExecutionContext,
    executor: WorkflowStepExecutor,
    approval_gate: WorkflowApprovalGate,
    cancel: CancellationToken,
) -> WorkflowExecutionReport {
    let mut completed_ids: HashSet<String> = HashSet::new();
    let mut finished_ids: HashSet<String> = HashSet::new();
    let mut outcomes: Vec<WorkflowStepOutcome> = Vec::new();
    let mut evidence: Vec<WorkingMemoryEvidence> = Vec::new();
    let mut requires_decision = false;
    let mut stopped_reason = None;

    let max_par = workflow.max_parallel_readonly.max(1);

    loop {
        if cancel.is_cancelled() {
            stopped_reason = Some("Workflow cancelled".into());
            break;
        }

        // Gather steps whose dependencies are all finished.
        let mut ready: Vec<&WorkflowStep> = Vec::new();
        for step in &workflow.steps {
            if finished_ids.contains(&step.id) {
                continue;
            }
            if step.depends_on.iter().all(|d| finished_ids.contains(d)) {
                ready.push(step);
            }
        }
        if ready.is_empty() {
            if finished_ids.len() < workflow.steps.len() {
                requires_decision = true;
                stopped_reason =
                    Some("Workflow halted due to unsatisfied or cyclic dependencies".into());
            }
            break;
        }

        // Evaluate conditional skips first.
        let mut runnable: Vec<&WorkflowStep> = Vec::new();
        for step in ready {
            let dep_failed = step.depends_on.iter().any(|d| !completed_ids.contains(d));
            let cond_failed = step
                .run_only_if_succeeded
                .as_deref()
                .is_some_and(|req| !completed_ids.contains(req));
            if dep_failed || cond_failed {
                finished_ids.insert(step.id.clone());
                outcomes.push(WorkflowStepOutcome {
                    step_id: step.id.clone(),
                    state: WorkflowStepState::SkippedByCondition,
                    output_summary: "Skipped because prerequisite step did not succeed.".into(),
                    normalized_error: None,
                });
            } else {
                runnable.push(step);
            }
        }
        if runnable.is_empty() {
            continue;
        }

        // Batch independent read-only steps up to `max_par`; protected steps always execute one-by-one.
        let batch: Vec<&WorkflowStep> = if runnable[0].safety_class == ToolSafetyClass::ReadOnly {
            runnable
                .into_iter()
                .filter(|s| s.safety_class == ToolSafetyClass::ReadOnly)
                .take(max_par)
                .collect()
        } else {
            vec![runnable[0]]
        };

        let mut futs = Vec::with_capacity(batch.len());
        for step in batch {
            // 1. PolicyGate evaluation before ANY execution.
            let gate = PolicyGate::evaluate(
                goal_contract,
                &ToolGateRequest {
                    tool_name: &step.tool_name,
                    qualified_name: &step.tool_name,
                    safety_class: step.safety_class,
                    arguments: &step.arguments,
                    source_authority: InstructionAuthority::GoalContract,
                },
            );
            if let PolicyDecision::Deny { reason, .. } = gate {
                finished_ids.insert(step.id.clone());
                outcomes.push(WorkflowStepOutcome {
                    step_id: step.id.clone(),
                    state: WorkflowStepState::BlockedByPolicy,
                    output_summary: reason.clone(),
                    normalized_error: Some(normalize_tool_error(&step.tool_name, &reason)),
                });
                requires_decision = true;
                stopped_reason = Some(format!("Step '{}' blocked by policy", step.id));
                continue;
            }

            // 2. Mandatory approval for protected operations (NEVER auto-approved by workflow!).
            if step.safety_class.requires_explicit_approval() {
                let approved = (approval_gate)(step).await;
                if !approved {
                    finished_ids.insert(step.id.clone());
                    outcomes.push(WorkflowStepOutcome {
                        step_id: step.id.clone(),
                        state: WorkflowStepState::ApprovalDenied,
                        output_summary: "User denied approval for protected workflow step.".into(),
                        normalized_error: Some(normalize_tool_error(
                            &step.tool_name,
                            "approval denied",
                        )),
                    });
                    requires_decision = true;
                    stopped_reason = Some(format!("Step '{}' denied by user approval", step.id));
                    continue;
                }
            }

            let step_owned = step.clone();
            let ctx_owned = tool_ctx.clone();
            let exec_clone = Arc::clone(&executor);
            let child_cancel = cancel.child_token();
            futs.push(async move {
                let res = (exec_clone)(step_owned.clone(), ctx_owned, child_cancel).await;
                (step_owned, res)
            });
        }

        if requires_decision {
            break;
        }

        for (step, res) in join_all(futs).await {
            finished_ids.insert(step.id.clone());
            match res {
                Ok(out) => {
                    completed_ids.insert(step.id.clone());
                    evidence.push(WorkingMemoryEvidence {
                        id: format!("wf-{}-{}", workflow.id, step.id),
                        evidence_type: "workflow_step".into(),
                        status: "passed".into(),
                        reference: step.id.clone(),
                        summary: out.chars().take(180).collect(),
                        recorded_at: unix_timestamp_secs(),
                    });
                    outcomes.push(WorkflowStepOutcome {
                        step_id: step.id,
                        state: WorkflowStepState::Completed,
                        output_summary: out,
                        normalized_error: None,
                    });
                }
                Err(err) => {
                    let norm = normalize_tool_error(&step.tool_name, &err);
                    evidence.push(WorkingMemoryEvidence {
                        id: format!("wf-{}-{}", workflow.id, step.id),
                        evidence_type: "workflow_step".into(),
                        status: "failed".into(),
                        reference: step.id.clone(),
                        summary: norm.confirmed_diagnostic.clone(),
                        recorded_at: unix_timestamp_secs(),
                    });
                    outcomes.push(WorkflowStepOutcome {
                        step_id: step.id.clone(),
                        state: WorkflowStepState::Failed,
                        output_summary: err,
                        normalized_error: Some(norm),
                    });
                    requires_decision = true;
                    stopped_reason = Some(format!("Step '{}' failed", step.id));
                }
            }
        }
        if requires_decision {
            break;
        }
    }

    WorkflowExecutionReport {
        workflow_id: workflow.id.clone(),
        outcomes,
        evidence,
        requires_model_or_user_decision: requires_decision,
        stopped_reason,
    }
}

/// Independent objective verification check required before claiming completion (Part J).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationCheck {
    pub id: String,
    pub description: String,
    pub required_evidence_type: String,
    pub mandatory: bool,
}

/// Deterministic completion verification report (Part J).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionVerificationReport {
    pub verified: bool,
    pub missing_mandatory_checks: Vec<String>,
    pub failed_evidence_refs: Vec<String>,
    pub contradictions: Vec<String>,
}

/// Deterministically verifies whether objective evidence supports `model_claimed_success` (Part J).
///
/// A task is NEVER marked verified merely because the model claims success.
#[must_use]
pub fn verify_completion_evidence(
    checks: &[VerificationCheck],
    evidence: &[WorkingMemoryEvidence],
    model_claimed_success: bool,
) -> CompletionVerificationReport {
    let mut missing_mandatory = Vec::new();
    let mut failed_refs = Vec::new();
    let mut contradictions = Vec::new();

    for ev in evidence {
        if ev.status.eq_ignore_ascii_case("failed") || ev.status.eq_ignore_ascii_case("error") {
            failed_refs.push(format!("{} ({})", ev.reference, ev.evidence_type));
        }
    }

    for check in checks {
        if !check.mandatory {
            continue;
        }
        let has_passing = evidence.iter().any(|ev| {
            ev.evidence_type
                .eq_ignore_ascii_case(&check.required_evidence_type)
                && ev.status.eq_ignore_ascii_case("passed")
        });
        if !has_passing {
            missing_mandatory.push(format!("{} ({})", check.id, check.description));
        }
    }

    if model_claimed_success && !failed_refs.is_empty() {
        contradictions.push(format!(
            "Model claimed completion despite failed evidence: {}",
            failed_refs.join(", ")
        ));
    }
    if model_claimed_success && !missing_mandatory.is_empty() {
        contradictions.push(format!(
            "Model claimed completion without required passing evidence: {}",
            missing_mandatory.join(", ")
        ));
    }

    let verified =
        missing_mandatory.is_empty() && failed_refs.is_empty() && contradictions.is_empty();
    CompletionVerificationReport {
        verified,
        missing_mandatory_checks: missing_mandatory,
        failed_evidence_refs: failed_refs,
        contradictions,
    }
}

fn extract_file_line_reference(line: &str) -> Option<String> {
    let (file, line_no) = parse_file_and_line(line)?;
    Some(format!("{file}:{line_no}"))
}

fn parse_file_and_line(line: &str) -> Option<(String, u32)> {
    // Handles Rust `--> src/main.rs:42:10` and generic `path/to/file.ext:42`.
    let candidate = line.strip_prefix("-->").map(str::trim).unwrap_or(line);
    for token in candidate.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, ',' | ')' | '(' | '"' | '\'' | ';'));
        let parts: Vec<&str> = cleaned.split(':').collect();
        if parts.len() >= 2
            && parts[0].contains('.')
            && !parts[0].starts_with("http")
            && let Ok(line_num) = parts[1].parse::<u32>()
        {
            return Some((parts[0].to_owned(), line_num));
        }
    }
    None
}
