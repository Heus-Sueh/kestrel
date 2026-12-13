//! Isolated Subagents, Subagent Goal Isolation & Hardware-Bounded Parallelism (`M10.6c`).
//!
//! Each subagent runs with:
//! - An attenuated child [`GoalContract`] derived via [`GoalContract::derive_subagent_contract`]
//!   that can NEVER widen parent scope, permissions, or alter the primary task's objective.
//! - Isolated message context and tool allowlist (`parent_tools ∩ subagent.allowed_tools`).
//! - Hardware-aware concurrency limits (`HardwareConcurrencyPolicy`): defaults to a single
//!   active local LLM inference (`max_concurrent_local_inference = 1`) on <= 16 GiB VRAM GPUs
//!   so multiple subagents never exhaust RAM/VRAM.

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::activity::{
    ActivityState, AgentEventDispatcher, AgentEventPayload, AgentKind, AgentTaskId, StatusSource,
};
use crate::domain::{
    ConversationId, HostHardwareProfile, ToolDefinition, ToolSafetyClass, new_ulid,
};
use crate::goal_integrity::{
    GoalContract, GoalScope, InstructionAuthority, PolicyDecision, PolicyGate, ToolGateRequest,
};
use crate::ports::BoxFuture;

/// Stable unique identifier for one isolated subagent run (ULID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SubagentId(pub String);

impl SubagentId {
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

impl fmt::Display for SubagentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Hardware-aware concurrency guardrails preventing VRAM/RAM exhaustion on local hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareConcurrencyPolicy {
    /// Maximum concurrent subagents executing local inference (default `1` on <= 16 GiB VRAM).
    pub max_concurrent_local_inference: usize,
    /// Maximum concurrent read-only / remote I/O subagents (default `2..=4`).
    pub max_concurrent_io_subagents: usize,
}

impl HardwareConcurrencyPolicy {
    /// Derives safe bounded parallelism from detected [`HostHardwareProfile`].
    #[must_use]
    pub fn from_hardware(hw: &HostHardwareProfile) -> Self {
        let vram = hw.vram_gib.unwrap_or(0.0);
        // On 8-16 GiB VRAM GPUs (e.g. RX 7600 8 GiB), never run >1 local inference at once.
        let max_concurrent_local_inference = if vram >= 24.0 && hw.total_ram_gib >= 32.0 {
            2
        } else {
            1
        };
        let max_concurrent_io_subagents = if hw.total_ram_gib >= 32.0 {
            4
        } else if hw.total_ram_gib >= 16.0 {
            3
        } else {
            2
        };
        Self {
            max_concurrent_local_inference,
            max_concurrent_io_subagents,
        }
    }
}

impl Default for HardwareConcurrencyPolicy {
    fn default() -> Self {
        Self {
            max_concurrent_local_inference: 1,
            max_concurrent_io_subagents: 2,
        }
    }
}

/// Scoped specification for launching one isolated subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSpec {
    pub id: SubagentId,
    pub role: String,
    pub objective: String,
    #[serde(default)]
    pub requested_scope: GoalScope,
    #[serde(default)]
    pub uses_local_inference: bool,
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
}

const fn default_max_steps() -> usize {
    6
}

/// Terminal execution state of an isolated subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Completed,
    BlockedByPolicy,
    Failed,
    Cancelled,
}

/// Isolated execution context passed into a subagent runner (strictly decoupled from parent chat).
#[derive(Debug, Clone)]
pub struct IsolatedSubagentContext {
    pub spec: SubagentSpec,
    /// Attenuated child contract that can never widen parent scope or permissions.
    pub child_contract: GoalContract,
    /// Filtered tool definitions intersecting parent tools with `child_contract.scope`.
    pub allowed_tools: Vec<ToolDefinition>,
}

impl IsolatedSubagentContext {
    /// Checks whether a tool invocation is authorized under the attenuated child contract.
    #[must_use]
    pub fn evaluate_tool_call(
        &self,
        tool_name: &str,
        safety_class: ToolSafetyClass,
        arguments: &serde_json::Value,
    ) -> PolicyDecision {
        PolicyGate::evaluate(
            Some(&self.child_contract),
            &ToolGateRequest {
                tool_name,
                qualified_name: tool_name,
                safety_class,
                arguments,
                source_authority: InstructionAuthority::GoalContract,
            },
        )
    }
}

/// Structured handoff returned to the parent orchestrator after subagent completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentOutcome {
    pub subagent_id: SubagentId,
    pub role: String,
    pub status: SubagentStatus,
    pub summary: String,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub policy_blocks: Vec<String>,
    pub steps_executed: usize,
    pub duration_ms: u64,
}

/// Runner callback executing one isolated subagent given its attenuated context & cancellation token.
pub type SubagentRunner = Arc<
    dyn Fn(IsolatedSubagentContext, CancellationToken) -> BoxFuture<'static, SubagentOutcome>
        + Send
        + Sync,
>;

/// Hardware-bounded orchestrator enforcing subagent Goal Isolation, tool attenuation,
/// and semaphore-governed concurrency across parallel subagents.
pub struct SubagentOrchestrator {
    policy: HardwareConcurrencyPolicy,
    local_inference_sem: Arc<Semaphore>,
    io_sem: Arc<Semaphore>,
    activity: Option<AgentEventDispatcher>,
}

impl SubagentOrchestrator {
    #[must_use]
    pub fn new(policy: HardwareConcurrencyPolicy) -> Self {
        Self {
            local_inference_sem: Arc::new(Semaphore::new(
                policy.max_concurrent_local_inference.max(1),
            )),
            io_sem: Arc::new(Semaphore::new(policy.max_concurrent_io_subagents.max(1))),
            policy,
            activity: None,
        }
    }

    #[must_use]
    pub fn with_activity(mut self, dispatcher: AgentEventDispatcher) -> Self {
        self.activity = Some(dispatcher);
        self
    }

    #[must_use]
    pub const fn concurrency_policy(&self) -> HardwareConcurrencyPolicy {
        self.policy
    }

    /// Derives an [`IsolatedSubagentContext`] from `parent_contract` (never mutating or widening it).
    #[must_use]
    pub fn build_isolated_context(
        parent_contract: &GoalContract,
        parent_tools: &[ToolDefinition],
        spec: SubagentSpec,
    ) -> IsolatedSubagentContext {
        let child_contract =
            parent_contract.derive_subagent_contract(spec.objective.clone(), &spec.requested_scope);
        let allowed_tools = filter_tools_for_scope(parent_tools, &child_contract.scope);
        IsolatedSubagentContext {
            spec,
            child_contract,
            allowed_tools,
        }
    }

    /// Executes a batch of isolated subagents concurrently subject to [`HardwareConcurrencyPolicy`].
    ///
    /// Guarantees:
    /// - `parent_contract` is passed by immutable reference and can NEVER be modified by subagents.
    /// - At most `max_concurrent_local_inference` local-inference subagents execute simultaneously.
    /// - Results are returned in deterministic input order.
    pub async fn run_batch(
        &self,
        parent_contract: &GoalContract,
        parent_tools: &[ToolDefinition],
        session_id: Option<&ConversationId>,
        specs: Vec<SubagentSpec>,
        runner: SubagentRunner,
        cancel: CancellationToken,
    ) -> Vec<SubagentOutcome> {
        let mut handles = Vec::with_capacity(specs.len());
        for spec in specs {
            let isolated = Self::build_isolated_context(parent_contract, parent_tools, spec);
            let sem = if isolated.spec.uses_local_inference {
                Arc::clone(&self.local_inference_sem)
            } else {
                Arc::clone(&self.io_sem)
            };
            let runner_clone = Arc::clone(&runner);
            let child_cancel = cancel.child_token();
            let activity = self.activity.clone();
            let session_owned = session_id.cloned();

            handles.push(tokio::spawn(async move {
                let sub_id = isolated.spec.id.clone();
                let role = isolated.spec.role.clone();
                let task_id = AgentTaskId::new(format!("subagent-{}", sub_id.as_str()));
                let started = Instant::now();

                if let Some(ref act) = activity {
                    act.emit(
                        &task_id,
                        session_owned.as_ref(),
                        AgentEventPayload::AgentStarted {
                            agent_kind: AgentKind::Custom(format!("Subagent: {role}")),
                            title: isolated.spec.objective.clone(),
                            message_id: None,
                            goal_summary: Some(isolated.child_contract.objective.clone()),
                        },
                    )
                    .await;
                }

                let permit = tokio::select! {
                    biased;
                    () = child_cancel.cancelled() => {
                        return SubagentOutcome {
                            subagent_id: sub_id,
                            role,
                            status: SubagentStatus::Cancelled,
                            summary: "Subagent cancelled while awaiting hardware concurrency slot.".to_owned(),
                            artifacts: Vec::new(),
                            policy_blocks: Vec::new(),
                            steps_executed: 0,
                            duration_ms: started.elapsed().as_millis() as u64,
                        };
                    }
                    acquired = sem.acquire_owned() => match acquired {
                        Ok(p) => p,
                        Err(_) => {
                            return SubagentOutcome {
                                subagent_id: sub_id,
                                role,
                                status: SubagentStatus::Failed,
                                summary: "Subagent semaphore closed unexpectedly.".to_owned(),
                                artifacts: Vec::new(),
                                policy_blocks: Vec::new(),
                                steps_executed: 0,
                                duration_ms: started.elapsed().as_millis() as u64,
                            };
                        }
                    }
                };

                if let Some(ref act) = activity {
                    act.emit(
                        &task_id,
                        session_owned.as_ref(),
                        AgentEventPayload::StatusUpdated {
                            status_text: format!("Running isolated subagent ({role})..."),
                            state: ActivityState::Running,
                            source: StatusSource::Runtime,
                        },
                    )
                    .await;
                }

                let mut outcome = (runner_clone)(isolated, child_cancel).await;
                outcome.duration_ms = started.elapsed().as_millis() as u64;
                drop(permit);

                if let Some(ref act) = activity {
                    match outcome.status {
                        SubagentStatus::Completed => {
                            act.emit(
                                &task_id,
                                session_owned.as_ref(),
                                AgentEventPayload::AgentCompleted {
                                    summary: outcome.summary.clone(),
                                    duration_ms: Some(outcome.duration_ms),
                                },
                            )
                            .await;
                        }
                        SubagentStatus::Cancelled => {
                            act.emit(
                                &task_id,
                                session_owned.as_ref(),
                                AgentEventPayload::AgentCancelled {
                                    reason: outcome.summary.clone(),
                                    interrupted_by_restart: false,
                                },
                            )
                            .await;
                        }
                        SubagentStatus::BlockedByPolicy | SubagentStatus::Failed => {
                            act.emit(
                                &task_id,
                                session_owned.as_ref(),
                                AgentEventPayload::AgentFailed {
                                    error_code: Some("subagent_failed".to_owned()),
                                    error: outcome.summary.clone(),
                                    recoverable: false,
                                },
                            )
                            .await;
                        }
                    }
                }

                outcome
            }));
        }

        let mut outcomes = Vec::with_capacity(handles.len());
        for handle in handles {
            match handle.await {
                Ok(out) => outcomes.push(out),
                Err(err) => outcomes.push(SubagentOutcome {
                    subagent_id: SubagentId::new(new_ulid()),
                    role: "unknown".to_owned(),
                    status: SubagentStatus::Failed,
                    summary: format!("Subagent task join error: {err}"),
                    artifacts: Vec::new(),
                    policy_blocks: Vec::new(),
                    steps_executed: 0,
                    duration_ms: 0,
                }),
            }
        }
        outcomes
    }
}

fn filter_tools_for_scope(tools: &[ToolDefinition], scope: &GoalScope) -> Vec<ToolDefinition> {
    tools
        .iter()
        .filter(|tool| {
            let allowed_by_list = scope.allowed_tools.is_empty()
                || scope
                    .allowed_tools
                    .iter()
                    .any(|a| a == &tool.name || a == &tool.qualified_name);
            let denied = scope
                .denied_tools
                .iter()
                .any(|d| d == &tool.name || d == &tool.qualified_name);
            allowed_by_list && !denied
        })
        .cloned()
        .collect()
}
