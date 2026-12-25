//! Unified Deterministic Evaluation & Trace Contracts (`Task 62841`).
//!
//! Provides a lightweight, zero-LLM-overhead [`TraceCollector`] and [`OutcomeValidator`] built
//! directly on top of existing Kestrel contracts ([`AgentEvent`], [`ContextAssemblyReport`],
//! [`EvidenceRef`], and [`PlanCompletionSummary`]). Does NOT duplicate `AgentEventDispatcher`.

use serde::{Deserialize, Serialize};

use crate::activity::{AgentEvent, AgentEventPayload, AgentTaskId};
use crate::context::ContextAssemblyReport;
pub use crate::memory_eval::{
    MemoryEvalMode, MemoryEvalModeSummary, MemoryScenarioOutcome, evaluate_mode,
    format_memory_eval_markdown, run_memory_evaluation_suite,
};
use crate::plan_mode::PlanCompletionSummary;
use crate::state_store::EvidenceRef;

/// Read-only execution trace aggregated over an [`AgentTaskId`]'s emitted events.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionTrace {
    pub task_id: Option<AgentTaskId>,
    pub event_count: usize,
    pub tool_started_count: usize,
    pub tool_completed_count: usize,
    pub tool_failed_count: usize,
    pub step_failed_count: usize,
    pub approval_requested_count: usize,
    pub terminal_error: Option<String>,
    pub cancelled: bool,
    pub completed: bool,
    pub estimated_prompt_tokens: Option<usize>,
    pub context_budget_tokens: Option<usize>,
    pub collected_evidence: Vec<EvidenceRef>,
    /// Memory & decision IDs/labels injected into this execution's prompt (`Task 59317 §9`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retrieved_memory_ids: Vec<String>,
}

/// Streaming read-only collector projecting [`AgentEvent`]s into an [`ExecutionTrace`].
#[derive(Debug, Clone, Default)]
pub struct TraceCollector {
    trace: ExecutionTrace,
}

impl TraceCollector {
    #[must_use]
    pub fn new(task_id: AgentTaskId) -> Self {
        Self {
            trace: ExecutionTrace {
                task_id: Some(task_id),
                ..ExecutionTrace::default()
            },
        }
    }

    pub fn observe_event(&mut self, event: &AgentEvent) {
        if self.trace.task_id.is_none() {
            self.trace.task_id = Some(event.task_id.clone());
        }
        self.trace.event_count += 1;
        match &event.payload {
            AgentEventPayload::ToolStarted { .. } => self.trace.tool_started_count += 1,
            AgentEventPayload::ToolCompleted { tool_call_id, .. } => {
                self.trace.tool_completed_count += 1;
                self.trace.collected_evidence.push(EvidenceRef::ToolOutput {
                    tool_call_id: tool_call_id.clone(),
                });
            }
            AgentEventPayload::ToolFailed { .. } => self.trace.tool_failed_count += 1,
            AgentEventPayload::StepFailed { .. } => self.trace.step_failed_count += 1,
            AgentEventPayload::ApprovalRequired { .. } => {
                self.trace.approval_requested_count += 1;
            }
            AgentEventPayload::AgentCompleted { .. } => self.trace.completed = true,
            AgentEventPayload::AgentFailed { error, .. } => {
                self.trace.terminal_error = Some(error.clone());
            }
            AgentEventPayload::AgentCancelled { .. } => self.trace.cancelled = true,
            _ => {}
        }
    }

    pub fn observe_context_report(&mut self, report: &ContextAssemblyReport) {
        self.trace.estimated_prompt_tokens = Some(report.estimated_prompt_tokens);
        self.trace.context_budget_tokens = Some(report.budget_tokens);
        for entry in &report.trace {
            if entry.category == "memory" && !self.trace.retrieved_memory_ids.contains(&entry.label)
            {
                self.trace.retrieved_memory_ids.push(entry.label.clone());
            }
        }
    }

    pub fn record_evidence(&mut self, evidence: EvidenceRef) {
        self.trace.collected_evidence.push(evidence);
    }

    #[must_use]
    pub fn finish(self) -> ExecutionTrace {
        self.trace
    }

    #[must_use]
    pub fn snapshot(&self) -> &ExecutionTrace {
        &self.trace
    }
}

/// Deterministic pass/fail verification findings produced by [`OutcomeValidator`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeValidationReport {
    pub passed: bool,
    pub reasons: Vec<String>,
    pub budget_compliant: bool,
    pub evidence_count: usize,
}

/// Pure deterministic outcome verifier combining [`ExecutionTrace`] and optional plan summary.
#[derive(Debug, Default)]
pub struct OutcomeValidator;

impl OutcomeValidator {
    #[must_use]
    pub fn validate(
        trace: &ExecutionTrace,
        plan_summary: Option<&PlanCompletionSummary>,
        require_evidence: bool,
    ) -> OutcomeValidationReport {
        let mut reasons = Vec::new();
        if let Some(ref err) = trace.terminal_error {
            reasons.push(format!("terminal error: {err}"));
        }
        if trace.cancelled {
            reasons.push("task was cancelled before completion".to_owned());
        }
        if !trace.completed {
            reasons.push("task did not emit AgentCompleted".to_owned());
        }
        let budget_compliant = match (trace.estimated_prompt_tokens, trace.context_budget_tokens) {
            (Some(est), Some(budget)) => {
                let ok = est <= budget;
                if !ok {
                    reasons.push(format!("prompt tokens ({est}) exceeded budget ({budget})"));
                }
                ok
            }
            _ => true,
        };
        if let Some(summary) = plan_summary
            && !summary.incomplete_steps.is_empty()
        {
            reasons.push(format!(
                "{} mandatory/planned step(s) remained incomplete",
                summary.incomplete_steps.len()
            ));
        }
        if let Some(summary) = plan_summary
            && !summary.verification_passed
        {
            reasons.push("plan verification did not pass".to_owned());
        }
        if let Some(summary) = plan_summary
            && !summary.errors_and_warnings.is_empty()
        {
            reasons.push(format!(
                "plan reported {} error(s)/warning(s)",
                summary.errors_and_warnings.len()
            ));
        }
        let evidence_count = trace.collected_evidence.len();
        if require_evidence && evidence_count == 0 {
            reasons.push("required verifiable completion evidence is missing".to_owned());
        }

        OutcomeValidationReport {
            passed: reasons.is_empty(),
            reasons,
            budget_compliant,
            evidence_count,
        }
    }
}
