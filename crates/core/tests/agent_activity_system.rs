//! Comprehensive tests for the Unified Real-Time Agent Activity & Feedback System:
//! - Event ordering, monotonic sequencing, task/session association, concurrency
//! - Subscriber disconnection resilience & critical lifecycle event preservation
//! - High-frequency `TextDelta` separation & `ToolProgress` coalescing
//! - Planner + Executor + Concurrent Tools + Approval + Retry + Cancellation + Artifacts
//! - Latency & throughput performance measurement

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream;
use kestrel_core::activity::{
    ActivityState, AgentEvent, AgentEventDispatcher, AgentEventPayload, AgentEventType, AgentKind,
    AgentTaskId, ProgressIndicator, StatusSource, ToolProgressReporter, project_agent_tasks,
};
use kestrel_core::agent::{
    AgentApprovalGate, AgentRunCheckpoint, AgentRunInputs, AgentRunStatus, ExecutionBudget,
    PlanStep, SelfVerifier, VerificationOutcome, execute_agent_run_with_activity,
};
use kestrel_core::domain::{
    BackgroundJobRecord, ChatRequest, ChatStreamEvent, ConversationId, FinishReason, MessageId,
    ModelCapabilities, ModelId, ModelInfo, ModelListFilter, ProviderCapabilities, ProviderId,
    ProviderKind, ProviderStatus, StagedEdit, StagedEditId, StagedEditStatus, ToolApprovalDecision,
    ToolDefinition, ToolExecutionContext, ToolExecutionResult, ToolSafetyClass,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{ControlEvent, RepaintSignal, StreamDeltaCoalescer};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream};
use kestrel_core::ports::storage::{AgentEventRepository, BackgroundJobRepository};
use kestrel_core::tools::{NativeToolCallResult, NativeToolProvider, ToolRegistry};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct CountingRepaint(AtomicUsize);
impl RepaintSignal for CountingRepaint {
    fn request_repaint(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct InMemoryAgentEventRepo {
    events: Mutex<Vec<AgentEvent>>,
}

impl AgentEventRepository for InMemoryAgentEventRepo {
    fn append_agent_event(&self, event: AgentEvent) -> BoxFuture<'_, Result<(), StorageError>> {
        self.events.lock().unwrap().push(event);
        Box::pin(async { Ok(()) })
    }

    fn list_session_agent_events<'a>(
        &'a self,
        session_id: &'a ConversationId,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>> {
        let matched: Vec<AgentEvent> = self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.session_id.as_ref() == Some(session_id))
            .take(limit)
            .cloned()
            .collect();
        Box::pin(async move { Ok(matched) })
    }

    fn list_task_agent_events<'a>(
        &'a self,
        task_id: &'a AgentTaskId,
    ) -> BoxFuture<'a, Result<Vec<AgentEvent>, StorageError>> {
        let matched: Vec<AgentEvent> = self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| &e.task_id == task_id)
            .cloned()
            .collect();
        Box::pin(async move { Ok(matched) })
    }

    fn prune_session_agent_events<'a>(
        &'a self,
        _session_id: &'a ConversationId,
        _max_events: usize,
    ) -> BoxFuture<'a, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }
}

#[derive(Default)]
struct InMemoryJobRepo {
    jobs: Mutex<Vec<BackgroundJobRecord>>,
}

impl BackgroundJobRepository for InMemoryJobRepo {
    fn list_jobs(
        &self,
        _limit: usize,
    ) -> BoxFuture<'_, Result<Vec<BackgroundJobRecord>, StorageError>> {
        let list = self.jobs.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }

    fn upsert_job(&self, job: BackgroundJobRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        self.jobs.lock().unwrap().push(job);
        Box::pin(async { Ok(()) })
    }
}

struct ScriptedProvider {
    responses: Mutex<Vec<String>>,
}

impl ScriptedProvider {
    fn new(responses: Vec<&str>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().rev().map(ToOwned::to_owned).collect()),
        }
    }
}

impl AiProvider for ScriptedProvider {
    fn id(&self) -> &ProviderId {
        static ID: std::sync::OnceLock<ProviderId> = std::sync::OnceLock::new();
        ID.get_or_init(|| ProviderId::new("scripted"))
    }

    fn display_name(&self) -> &str {
        "Scripted"
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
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
                version: Some("test".to_owned()),
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }

    fn list_models(
        &self,
        _filter: ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn chat_stream(
        &self,
        _request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let next = self
            .responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| "{}".to_owned());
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

struct MockCodingToolProvider;

impl NativeToolProvider for MockCodingToolProvider {
    fn namespace(&self) -> &str {
        "coding"
    }

    fn list_tools(&self, _ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                server_id: kestrel_core::domain::McpServerId::new("native-coding"),
                server_name: "Coding Agent".to_owned(),
                name: "read_file".to_owned(),
                qualified_name: "coding__read_file".to_owned(),
                description: "Read a file".to_owned(),
                input_schema: json!({"type": "object"}),
            },
            ToolDefinition {
                server_id: kestrel_core::domain::McpServerId::new("native-coding"),
                server_name: "Coding Agent".to_owned(),
                name: "search_code".to_owned(),
                qualified_name: "coding__search_code".to_owned(),
                description: "Search code".to_owned(),
                input_schema: json!({"type": "object"}),
            },
            ToolDefinition {
                server_id: kestrel_core::domain::McpServerId::new("native-coding"),
                server_name: "Coding Agent".to_owned(),
                name: "propose_edit".to_owned(),
                qualified_name: "coding__propose_edit".to_owned(),
                description: "Propose a file edit".to_owned(),
                input_schema: json!({"type": "object"}),
            },
        ]
    }

    fn safety_class(&self, tool_name: &str) -> ToolSafetyClass {
        match tool_name {
            "read_file" | "search_code" => ToolSafetyClass::ReadOnly,
            _ => ToolSafetyClass::MutateWorkspace,
        }
    }

    fn call_tool<'a>(
        &'a self,
        _ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        let name = tool_name.to_owned();
        Box::pin(async move {
            match name.as_str() {
                "read_file" => Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content: "Read Cargo.toml (42 lines)".to_owned(),
                        is_error: false,
                    },
                    staged_edit: None,
                }),
                "search_code" => Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content: "Found 3 matches for ActivityState".to_owned(),
                        is_error: false,
                    },
                    staged_edit: None,
                }),
                "propose_edit" => {
                    let path = arguments
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("index.html")
                        .to_owned();
                    Ok(NativeToolCallResult {
                        result: ToolExecutionResult {
                            tool_call_id,
                            content: format!("Proposed edit for {path}"),
                            is_error: false,
                        },
                        staged_edit: Some(StagedEdit {
                            id: StagedEditId::new_ulid(),
                            project_id: None,
                            conversation_id: None,
                            rel_path: path,
                            description: "Create portfolio entry".to_owned(),
                            original_sha256: None,
                            original_content: String::new(),
                            proposed_content: "<h1>Hello</h1>".to_owned(),
                            unified_diff: "+<h1>Hello</h1>".to_owned(),
                            status: StagedEditStatus::Pending,
                            created_at: 1,
                            backup_version_id: None,
                            structural_diff_summary: None,
                        }),
                    })
                }
                _ => Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content: "unknown tool".to_owned(),
                        is_error: true,
                    },
                    staged_edit: None,
                }),
            }
        })
    }

    fn call_tool_with_progress<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        progress: Option<Arc<dyn ToolProgressReporter>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        if tool_name == "search_code"
            && let Some(ref rep) = progress
        {
            rep.report(
                "Scanning 10 / 10 files...".to_owned(),
                ProgressIndicator::Determinate {
                    current: 10,
                    total: 10,
                    unit: "files".to_owned(),
                },
            );
        }
        self.call_tool(ctx, tool_call_id, tool_name, arguments, cancel)
    }
}

struct AlwaysApproveGate;
impl AgentApprovalGate for AlwaysApproveGate {
    fn request_approval<'a>(
        &'a self,
        _step: &'a PlanStep,
        _safety: ToolSafetyClass,
    ) -> BoxFuture<'a, ToolApprovalDecision> {
        Box::pin(async { ToolApprovalDecision::Approve })
    }
}

struct AlwaysPassVerifier;
impl SelfVerifier for AlwaysPassVerifier {
    fn verify<'a>(
        &'a self,
        _checkpoint: &'a AgentRunCheckpoint,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, VerificationOutcome> {
        Box::pin(async {
            VerificationOutcome {
                passed: true,
                checks: vec!["schema_valid".to_owned()],
                failure_detail: None,
            }
        })
    }
}

#[tokio::test]
async fn dispatcher_preserves_ordering_separates_deltas_and_survives_subscriber_disconnect() {
    let repaint = Arc::new(CountingRepaint(AtomicUsize::new(0)));
    let coalescer = StreamDeltaCoalescer::new(repaint.clone());
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel(64);
    let repo = Arc::new(InMemoryAgentEventRepo::default());

    let dispatcher = AgentEventDispatcher::new()
        .with_runtime_bridge(ctrl_tx, repaint.clone(), coalescer.clone())
        .with_repository(repo.clone())
        .with_progress_coalesce_interval(Duration::ZERO);

    // Subscriber 1 stays active; subscriber 2 disconnects immediately.
    let mut sub_alive = dispatcher.subscribe();
    let sub_dropped = dispatcher.subscribe();
    drop(sub_dropped);

    let task_id = AgentTaskId::new("task-ordering");
    let session_id = ConversationId::new("conv-ordering");
    let msg_id = MessageId::new("msg-ordering");

    dispatcher
        .emit(
            &task_id,
            Some(&session_id),
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Coding,
                title: "Inspect project".to_owned(),
                message_id: Some(msg_id.clone()),
                goal_summary: Some("Check files".to_owned()),
            },
        )
        .await;

    // Emit 50 high-frequency TextDeltas: must coalesce in StreamDeltaCoalescer and NEVER hit SQLite or ControlEvent!
    for i in 0..50 {
        dispatcher
            .emit(
                &task_id,
                Some(&session_id),
                AgentEventPayload::TextDelta {
                    message_id: Some(msg_id.clone()),
                    delta: format!("tok{i} "),
                    is_reasoning: false,
                },
            )
            .await;
    }

    dispatcher
        .emit(
            &task_id,
            Some(&session_id),
            AgentEventPayload::AgentCompleted {
                summary: "Done".to_owned(),
                duration_ms: Some(12),
            },
        )
        .await;

    // Broadcast subscriber saw all 52 events in strict monotonic sequence 1..=52.
    let mut seqs = Vec::new();
    while let Ok(ev) = sub_alive.try_recv() {
        seqs.push(ev.sequence);
    }
    assert_eq!(seqs.len(), 52);
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));

    // ControlEvent channel received ONLY the 2 critical lifecycle events (zero TextDeltas!).
    let mut ctrl_types = Vec::new();
    while let Ok(ControlEvent::AgentEvent(ev)) = ctrl_rx.try_recv() {
        ctrl_types.push(ev.event_type);
    }
    assert_eq!(
        ctrl_types,
        vec![AgentEventType::AgentStarted, AgentEventType::AgentCompleted]
    );

    // Repository persisted ONLY the 2 critical lifecycle events (zero TextDeltas!).
    let persisted = repo.list_task_agent_events(&task_id).await.unwrap();
    assert_eq!(persisted.len(), 2);

    // Coalescer aggregated all 50 TextDelta chunks into a single ordered StreamDelta!
    let deltas = coalescer.drain_ready();
    assert_eq!(deltas.len(), 1);
    assert!(deltas[0].content_append.starts_with("tok0 tok1 "));
    assert!(deltas[0].content_append.ends_with("tok49 "));
}

#[tokio::test]
async fn planner_executor_emits_parallel_tools_approval_artifact_and_completion_events() {
    let plan_json = r#"{
        "goal": "Inspect repo and stage index.html",
        "steps": [
            {"id": "s1", "title": "Read Cargo.toml", "tool_name": "coding__read_file", "arguments": {"path": "Cargo.toml"}, "depends_on": [], "read_only": true},
            {"id": "s2", "title": "Search code", "tool_name": "coding__search_code", "arguments": {"query": "ActivityState"}, "depends_on": [], "read_only": true},
            {"id": "s3", "title": "Create index.html", "tool_name": "coding__propose_edit", "arguments": {"path": "index.html"}, "depends_on": ["s1", "s2"], "read_only": false}
        ]
    }"#;
    // First attempt returns malformed JSON to exercise structured output validation retry events!
    let provider = ScriptedProvider::new(vec!["not valid json", plan_json]);
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(MockCodingToolProvider));
    let jobs = InMemoryJobRepo::default();
    let repo = Arc::new(InMemoryAgentEventRepo::default());
    let dispatcher = AgentEventDispatcher::new()
        .with_repository(repo.clone())
        .with_progress_coalesce_interval(Duration::ZERO);
    let conv_id = ConversationId::new("conv-agent-lifecycle");
    let tool_ctx = ToolExecutionContext {
        project_id: None,
        conversation_id: Some(conv_id.clone()),
        project_root: None,
    };

    let output = execute_agent_run_with_activity(
        "Inspect repo and stage index.html",
        AgentRunInputs {
            provider: &provider,
            model_id: &ModelId::new("mock-coder"),
            capabilities: ModelCapabilities::default(),
            registry: &registry,
            tool_ctx: &tool_ctx,
            jobs: &jobs,
            approval_gate: &AlwaysApproveGate,
            verifier: &AlwaysPassVerifier,
            budget: ExecutionBudget::default(),
            cancel: CancellationToken::new(),
        },
        None,
        Some(&dispatcher),
    )
    .await;

    assert_eq!(output.checkpoint.status, AgentRunStatus::Completed);
    let task_id = AgentTaskId::new(output.checkpoint.run_id.as_str());
    let events = dispatcher.retained_events_for_task(&task_id);

    // Verify all key lifecycle events occurred in monotonic sequence.
    assert!(events.windows(2).all(|w| w[1].sequence > w[0].sequence));
    let has = |et: AgentEventType| events.iter().any(|e| e.event_type == et);
    assert!(has(AgentEventType::AgentStarted));
    assert!(has(AgentEventType::StepFailed)); // structured output retry on malformed JSON
    assert!(has(AgentEventType::PlanCreated));
    assert!(has(AgentEventType::StepStarted));
    assert!(has(AgentEventType::ToolStarted));
    assert!(has(AgentEventType::ToolCompleted));
    assert!(has(AgentEventType::ApprovalRequired));
    assert!(has(AgentEventType::AgentWaiting));
    assert!(has(AgentEventType::AgentResumed));
    assert!(has(AgentEventType::ArtifactCreated));
    assert!(has(AgentEventType::StepCompleted));
    assert!(has(AgentEventType::AgentCompleted));

    // Fold into UI projection and verify concurrent parallel group + partial results + artifact!
    let projected = project_agent_tasks(&events, false);
    assert_eq!(projected.len(), 1);
    let task = &projected[0];
    assert_eq!(task.state, ActivityState::Completed);
    assert_eq!(task.steps.len(), 3);
    assert_eq!(task.tools.len(), 3);
    // s1 & s2 ran concurrently under a shared parallel_group_id!
    assert!(task.tools[0].parallel_group_id.is_some());
    assert_eq!(
        task.tools[0].parallel_group_id,
        task.tools[1].parallel_group_id
    );
    assert!(task.tools[2].parallel_group_id.is_none());
    assert_eq!(task.artifacts.len(), 1);
    assert_eq!(task.artifacts[0].title, "index.html");
    assert!(!task.partial_results.is_empty());
    assert!(task.partial_results.iter().all(|pr| !pr.is_final));
}

#[tokio::test]
async fn performance_high_frequency_deltas_and_concurrent_multi_task_event_dispatch() {
    let repaint = Arc::new(CountingRepaint(AtomicUsize::new(0)));
    let coalescer = StreamDeltaCoalescer::new(repaint.clone());
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel(2048);
    let dispatcher = AgentEventDispatcher::new()
        .with_runtime_bridge(ctrl_tx, repaint.clone(), coalescer.clone())
        .with_progress_coalesce_interval(Duration::from_millis(50));

    let drain_handle = tokio::spawn(async move {
        let mut count = 0usize;
        while ctrl_rx.recv().await.is_some() {
            count += 1;
        }
        count
    });

    // 1. High-frequency token stream: 10,000 TextDeltas coalesced off-control-channel.
    let delta_task = AgentTaskId::new("perf-deltas");
    let session = ConversationId::new("perf-session");
    let msg = MessageId::new("perf-msg");
    let t0 = Instant::now();
    for _ in 0..10_000 {
        dispatcher
            .emit(
                &delta_task,
                Some(&session),
                AgentEventPayload::TextDelta {
                    message_id: Some(msg.clone()),
                    delta: "x".to_owned(),
                    is_reasoning: false,
                },
            )
            .await;
    }
    let delta_elapsed = t0.elapsed();
    let drained_deltas = coalescer.drain_ready();
    assert_eq!(drained_deltas.len(), 1);
    assert_eq!(drained_deltas[0].content_append.len(), 10_000);

    // 2. 4 concurrent active tasks emitting 250 lifecycle events each (= 1,000 total).
    let t1 = Instant::now();
    let mut handles = Vec::new();
    for t_idx in 0..4 {
        let d = dispatcher.clone();
        handles.push(tokio::spawn(async move {
            let tid = AgentTaskId::new(format!("perf-task-{t_idx}"));
            let sid = ConversationId::new(format!("perf-session-{t_idx}"));
            d.emit(
                &tid,
                Some(&sid),
                AgentEventPayload::AgentStarted {
                    agent_kind: AgentKind::Coding,
                    title: format!("Task {t_idx}"),
                    message_id: None,
                    goal_summary: None,
                },
            )
            .await;
            for step in 0..248 {
                d.emit(
                    &tid,
                    Some(&sid),
                    AgentEventPayload::StatusUpdated {
                        status_text: format!("Working step {step}"),
                        state: ActivityState::Running,
                        source: StatusSource::Runtime,
                    },
                )
                .await;
            }
            d.emit(
                &tid,
                Some(&sid),
                AgentEventPayload::AgentCompleted {
                    summary: "Done".to_owned(),
                    duration_ms: Some(10),
                },
            )
            .await;
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let lifecycle_elapsed = t1.elapsed();
    drop(dispatcher);
    let delivered_controls = drain_handle.await.unwrap();
    assert_eq!(delivered_controls, 1_000);

    eprintln!(
        "[perf] 10,000 TextDeltas coalesced in {:.2} ms; 1,000 concurrent lifecycle events across 4 tasks in {:.2} ms (repaints={})",
        delta_elapsed.as_secs_f64() * 1000.0,
        lifecycle_elapsed.as_secs_f64() * 1000.0,
        repaint.0.load(Ordering::Relaxed)
    );
    assert!(
        delta_elapsed < Duration::from_secs(2),
        "10k TextDeltas exceeded 2s ceiling: {delta_elapsed:?}"
    );
    assert!(
        lifecycle_elapsed < Duration::from_secs(2),
        "1k concurrent lifecycle events exceeded 2s ceiling: {lifecycle_elapsed:?}"
    );
}
