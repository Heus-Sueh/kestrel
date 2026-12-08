//! M10 Core Agentic Planner + Executor + Self-Verification + Guardrails + Recovery tests:
//! - Structured Task Decomposition & DAG dependency ordering (`depends_on`)
//! - Execution Budget Management (step/model/tool/token ceilings)
//! - Loop Detection (repeated `(tool, args)` + repeated identical errors) & Progress Tracking
//! - Checkpointing & Execution Recovery (`resume_agent_run` skips completed steps)
//! - Dynamic Replanning of only impacted downstream steps
//! - Explicit Approval Gate enforcement & Self-Verification before completion

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::stream;
use kestrel_core::agent::{
    AgentApprovalGate, AgentPlan, AgentRunCheckpoint, AgentRunInputs, AgentRunStatus,
    AgentStopReason, ExecutionBudget, ExecutionUsage, LoopDetector, PlanStep, PlanStepStatus,
    ProgressTracker, SelfVerifier, VerificationOutcome, execute_agent_run, resume_agent_run,
};
use kestrel_core::domain::{
    BackgroundJobId, BackgroundJobRecord, CapabilitySupport, ChatRequest, ChatStreamEvent,
    FinishReason, McpServerId, ModelCapabilities, ModelId, ProviderCapabilities, ProviderId,
    ProviderKind, ProviderStatus, ToolApprovalDecision, ToolDefinition, ToolExecutionContext,
    ToolExecutionResult, ToolSafetyClass,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream};
use kestrel_core::ports::storage::BackgroundJobRepository;
use kestrel_core::tools::{NativeToolCallResult, NativeToolProvider, ToolRegistry};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct MockPlannerProvider(Mutex<Vec<String>>);

impl MockPlannerProvider {
    fn new(plans: Vec<String>) -> Self {
        Self(Mutex::new(plans.into_iter().rev().collect()))
    }
}

impl AiProvider for MockPlannerProvider {
    fn id(&self) -> &ProviderId {
        static ID: std::sync::OnceLock<ProviderId> = std::sync::OnceLock::new();
        ID.get_or_init(|| ProviderId::new("planner-mock"))
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }
    fn display_name(&self) -> &str {
        "Mock Planner"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: None,
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models(
        &self,
        _filter: kestrel_core::domain::ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<kestrel_core::domain::ModelInfo>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn chat_stream(
        &self,
        _request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let next = self.0.lock().unwrap().pop().unwrap_or_else(|| "{}".into());
        Box::pin(async move {
            let s: ChatEventStream = Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta(next)),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]));
            Ok(s)
        })
    }
}

#[derive(Default)]
struct MemJobs(Mutex<Vec<BackgroundJobRecord>>);

impl BackgroundJobRepository for MemJobs {
    fn list_jobs(
        &self,
        _limit: usize,
    ) -> BoxFuture<'_, Result<Vec<BackgroundJobRecord>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_job(&self, job: BackgroundJobRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        if let Some(slot) = g.iter_mut().find(|j| j.id == job.id) {
            *slot = job;
        } else {
            g.push(job);
        }
        Box::pin(async { Ok(()) })
    }
}

struct MockCodingTools {
    calls: Mutex<Vec<String>>,
    fail_on_tool: Option<String>,
}

impl MockCodingTools {
    fn new(fail_on_tool: Option<&str>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_on_tool: fail_on_tool.map(ToOwned::to_owned),
        }
    }
}

impl NativeToolProvider for MockCodingTools {
    fn namespace(&self) -> &str {
        "coding"
    }
    fn list_tools(&self, _ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        ["read_file", "search_code", "propose_edit", "git_commit"]
            .into_iter()
            .map(|name| ToolDefinition {
                server_id: McpServerId::new("native-coding"),
                server_name: "Coding".into(),
                name: name.into(),
                qualified_name: format!("coding__{name}"),
                description: format!("Tool {name}"),
                input_schema: json!({"type": "object"}),
            })
            .collect()
    }
    fn safety_class(&self, tool_name: &str) -> ToolSafetyClass {
        match tool_name.strip_prefix("coding__").unwrap_or(tool_name) {
            "read_file" | "search_code" => ToolSafetyClass::ReadOnly,
            "propose_edit" => ToolSafetyClass::ProposeEdit,
            "git_commit" => ToolSafetyClass::GitCommit,
            _ => ToolSafetyClass::ExecuteCommand,
        }
    }
    fn call_tool<'a>(
        &'a self,
        _ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        _arguments: Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        self.calls.lock().unwrap().push(tool_name.to_owned());
        let is_err = self.fail_on_tool.as_deref() == Some(tool_name);
        let content = if is_err {
            format!("simulated failure in {tool_name}")
        } else {
            format!("ok:{tool_name}")
        };
        Box::pin(async move {
            Ok(NativeToolCallResult {
                result: ToolExecutionResult {
                    tool_call_id,
                    content,
                    is_error: is_err,
                },
                staged_edit: None,
            })
        })
    }
}

struct StaticApproval(bool);
impl AgentApprovalGate for StaticApproval {
    fn request_approval<'a>(
        &'a self,
        _step: &'a PlanStep,
        _safety: ToolSafetyClass,
    ) -> BoxFuture<'a, ToolApprovalDecision> {
        let ok = self.0;
        Box::pin(async move {
            if ok {
                ToolApprovalDecision::Approve
            } else {
                ToolApprovalDecision::Deny {
                    reason: Some("blocked by test policy".into()),
                }
            }
        })
    }
}

struct StaticVerifier(bool);
impl SelfVerifier for StaticVerifier {
    fn verify<'a>(
        &'a self,
        _checkpoint: &'a AgentRunCheckpoint,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, VerificationOutcome> {
        let passed = self.0;
        Box::pin(async move {
            VerificationOutcome {
                passed,
                checks: vec!["unit_tests_passed".into()],
                failure_detail: (!passed).then(|| "cargo test failed".into()),
            }
        })
    }
}

#[test]
fn loop_detector_and_progress_tracker_halt_repetitive_or_stagnant_runs() {
    let mut ld = LoopDetector::new(2, 2);
    let args = json!({"path": "src/lib.rs"});
    assert!(ld.record_tool_call("coding__read_file", &args).is_none());
    assert!(ld.record_tool_call("coding__read_file", &args).is_none());
    assert!(ld.record_tool_call("coding__read_file", &args).is_some());

    assert!(ld.record_error("compile error E0308").is_none());
    assert!(ld.record_error("compile error E0308").is_none());
    assert!(ld.record_error("compile error E0308").is_some());
    ld.record_success();
    assert!(ld.record_error("compile error E0308").is_none());

    let mut pt = ProgressTracker::new(2);
    assert!(pt.record_stagnation().is_none());
    assert_eq!(pt.record_stagnation(), Some(2));
    pt.record_progress();
    assert!(pt.record_stagnation().is_none());
}

#[tokio::test]
async fn planner_executor_parallel_readonly_dynamic_replan_and_checkpoint_recovery() {
    // Initial plan: s1 (read) + s2 (search, fails!) -> s3 (propose_edit depends on s2).
    // Replan replaces failed s2 + impacted s3 with recovery step s4 (propose_edit depends on s1).
    let initial_plan = json!({
        "goal": "Fix add bug",
        "steps": [
            { "id": "s1", "title": "Read file", "tool_name": "coding__read_file", "arguments": {"path": "lib.rs"}, "depends_on": [], "read_only": true },
            { "id": "s2", "title": "Search symbol", "tool_name": "coding__search_code", "arguments": {"pattern": "add"}, "depends_on": [], "read_only": true },
            { "id": "s3", "title": "Propose edit", "tool_name": "coding__propose_edit", "arguments": {"path": "lib.rs"}, "depends_on": ["s2"], "read_only": false }
        ]
    });
    let recovery_plan = json!({
        "goal": "Fix add bug",
        "steps": [
            { "id": "s4", "title": "Propose edit after read", "tool_name": "coding__propose_edit", "arguments": {"path": "lib.rs"}, "depends_on": ["s1"], "read_only": false }
        ]
    });

    let planner =
        MockPlannerProvider::new(vec![initial_plan.to_string(), recovery_plan.to_string()]);
    let tools = Arc::new(MockCodingTools::new(Some("search_code")));
    let mut registry = ToolRegistry::new();
    registry.register(tools.clone());
    let jobs = MemJobs::default();
    let gate = StaticApproval(true);
    let verifier = StaticVerifier(true);
    let model = ModelId::new("gemma-4");
    let tool_ctx = ToolExecutionContext::default();

    let out = execute_agent_run(
        "Fix add bug",
        AgentRunInputs {
            provider: &planner,
            model_id: &model,
            capabilities: ModelCapabilities {
                supports_structured_output: CapabilitySupport::Supported,
                ..Default::default()
            },
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &jobs,
            approval_gate: &gate,
            verifier: &verifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await;

    assert_eq!(out.checkpoint.status, AgentRunStatus::Completed);
    assert_eq!(
        out.checkpoint.stop_reason,
        Some(AgentStopReason::GoalVerified)
    );
    assert_eq!(out.checkpoint.usage.replans, 1);
    // Impacted downstream step `s3` was skipped; completed `s1` preserved; replacement `s4` completed.
    let s1 = out
        .checkpoint
        .plan
        .steps
        .iter()
        .find(|s| s.id == "s1")
        .unwrap();
    let s3 = out
        .checkpoint
        .plan
        .steps
        .iter()
        .find(|s| s.id == "s3")
        .unwrap();
    let s4 = out
        .checkpoint
        .plan
        .steps
        .iter()
        .find(|s| s.id == "s4")
        .unwrap();
    assert_eq!(s1.status, PlanStepStatus::Completed);
    assert_eq!(s3.status, PlanStepStatus::Skipped);
    assert_eq!(s4.status, PlanStepStatus::Completed);
    // Persisted checkpoint exists in BackgroundJobRepository.
    assert_eq!(jobs.list_jobs(10).await.unwrap().len(), 1);

    // Execution Recovery: resuming a checkpoint where step 1 is already Completed ONLY runs step 2.
    let call_counter = Arc::new(AtomicUsize::new(0));
    struct CountingTools(Arc<AtomicUsize>);
    impl NativeToolProvider for CountingTools {
        fn namespace(&self) -> &str {
            "coding"
        }
        fn list_tools(&self, _ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
            vec![ToolDefinition {
                server_id: McpServerId::new("native-coding"),
                server_name: "Coding".into(),
                name: "read_file".into(),
                qualified_name: "coding__read_file".into(),
                description: "Read".into(),
                input_schema: json!({"type": "object"}),
            }]
        }
        fn safety_class(&self, _tool_name: &str) -> ToolSafetyClass {
            ToolSafetyClass::ReadOnly
        }
        fn call_tool<'a>(
            &'a self,
            _ctx: &'a ToolExecutionContext,
            tool_call_id: String,
            _tool_name: &'a str,
            _arguments: Value,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content: "ok".into(),
                        is_error: false,
                    },
                    staged_edit: None,
                })
            })
        }
    }
    let mut rec_reg = ToolRegistry::new();
    rec_reg.register(Arc::new(CountingTools(call_counter.clone())));
    let saved_cp = AgentRunCheckpoint {
        run_id: BackgroundJobId::new("resume-job-1"),
        project_id: None,
        conversation_id: None,
        goal: "Resume test".into(),
        plan: AgentPlan {
            goal: "Resume test".into(),
            steps: vec![
                PlanStep {
                    id: "step1".into(),
                    title: "Already done".into(),
                    tool_name: "coding__read_file".into(),
                    arguments: json!({"path": "a.rs"}),
                    depends_on: vec![],
                    read_only: true,
                    status: PlanStepStatus::Completed,
                    output_summary: Some("ok".into()),
                    error: None,
                },
                PlanStep {
                    id: "step2".into(),
                    title: "Pending step".into(),
                    tool_name: "coding__read_file".into(),
                    arguments: json!({"path": "b.rs"}),
                    depends_on: vec!["step1".into()],
                    read_only: true,
                    status: PlanStepStatus::Pending,
                    output_summary: None,
                    error: None,
                },
            ],
        },
        usage: ExecutionUsage {
            completed_steps: 1,
            ..Default::default()
        },
        status: AgentRunStatus::Stopped,
        stop_reason: Some(AgentStopReason::Cancelled),
        verified_checks: Vec::new(),
        staged_edit_ids: Vec::new(),
        updated_at: 1,
    };
    let resumed = resume_agent_run(
        saved_cp,
        AgentRunInputs {
            provider: &planner,
            model_id: &model,
            capabilities: ModelCapabilities::default(),
            registry: &rec_reg,
            tool_ctx: &tool_ctx,
            jobs: &jobs,
            approval_gate: &gate,
            verifier: &verifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await;
    assert_eq!(resumed.checkpoint.status, AgentRunStatus::Completed);
    assert_eq!(
        call_counter.load(Ordering::SeqCst),
        1,
        "resumed run must NOT re-execute already-completed step1"
    );
}

#[tokio::test]
async fn approval_gate_blocks_git_commit_and_budget_and_loop_guardrails_stop_cleanly() {
    let commit_plan = json!({
        "goal": "Commit changes",
        "steps": [
            { "id": "c1", "title": "Commit", "tool_name": "coding__git_commit", "arguments": {"message": "feat: x"}, "depends_on": [], "read_only": false }
        ]
    });
    let planner = MockPlannerProvider::new(vec![commit_plan.to_string()]);
    let tools = Arc::new(MockCodingTools::new(None));
    let mut registry = ToolRegistry::new();
    registry.register(tools.clone());
    let jobs = MemJobs::default();
    let deny_gate = StaticApproval(false);
    let verifier = StaticVerifier(true);
    let model = ModelId::new("gemma-4");
    let tool_ctx = ToolExecutionContext::default();

    let denied = execute_agent_run(
        "Commit changes",
        AgentRunInputs {
            provider: &planner,
            model_id: &model,
            capabilities: ModelCapabilities::default(),
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &jobs,
            approval_gate: &deny_gate,
            verifier: &verifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
    )
    .await;
    assert_eq!(denied.checkpoint.status, AgentRunStatus::Stopped);
    assert!(matches!(
        denied.checkpoint.stop_reason,
        Some(AgentStopReason::ApprovalDenied { .. })
    ));
    assert!(
        tools.calls.lock().unwrap().is_empty(),
        "denied git_commit must never execute"
    );

    // Loop detection halts plan with 3 identical tool calls when max_identical_tool_repeats = 1.
    let loop_plan = json!({
        "goal": "Loop test",
        "steps": [
            { "id": "l1", "title": "Read", "tool_name": "coding__read_file", "arguments": {"path": "a.rs"}, "depends_on": [], "read_only": false },
            { "id": "l2", "title": "Read again", "tool_name": "coding__read_file", "arguments": {"path": "a.rs"}, "depends_on": ["l1"], "read_only": false }
        ]
    });
    let loop_planner = MockPlannerProvider::new(vec![loop_plan.to_string()]);
    let approve_gate = StaticApproval(true);
    let looped = execute_agent_run(
        "Loop test",
        AgentRunInputs {
            provider: &loop_planner,
            model_id: &model,
            capabilities: ModelCapabilities::default(),
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &jobs,
            approval_gate: &approve_gate,
            verifier: &verifier,
            budget: ExecutionBudget {
                max_identical_tool_repeats: 1,
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        },
    )
    .await;
    assert_eq!(looped.checkpoint.status, AgentRunStatus::Stopped);
    assert!(matches!(
        looped.checkpoint.stop_reason,
        Some(AgentStopReason::LoopDetected { .. })
    ));
}
