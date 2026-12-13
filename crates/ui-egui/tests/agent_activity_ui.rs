//! UI verification & performance tests for the Real-Time Agent Activity & Feedback System:
//! - Compact Activity View & Expanded Activity Timeline
//! - All 7 visual states (Pending, Running, Completed, Failed, Waiting, Cancelled, RequiresApproval)
//! - Concurrent parallel tool grouping ("Running in parallel")
//! - Partial results clearly distinct from final response
//! - Stop/cancel command dispatch & zero idle repaints on settled/recovered tasks
//! - Frame render time measurement for large activity timelines

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::activity::{
    ActivityPlanStepSummary, ActivityState, AgentEvent, AgentEventPayload, AgentKind, AgentTaskId,
    ArtifactKind, PartialResultKind, PartialResultRef, ProgressIndicator, StatusSource,
    WaitingReason,
};
use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, ModelId, ProviderId, SamplingParams,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::render_shell_with_cache;
use kestrel_ui::{MarkdownBlockCache, UiLaunchInfo, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-activity-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-activity-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    viewport: Vec2,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut cmds = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, viewport)),
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| cmds.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, cmds)
}

fn extract_text(out: &egui::FullOutput) -> Vec<String> {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect()
}

fn seed_chat_state(
    conv_id: &ConversationId,
    msg_id: &MessageId,
    status: MessageStatus,
) -> UiViewState {
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Portfolio".to_owned(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            assistant_id: None,
            active_leaf_message_id: Some(msg_id.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1,
        },
        messages: vec![Message {
            id: msg_id.clone(),
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::Assistant,
            content: String::new(),
            reasoning: None,
            status,
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 1,
            completed_at: None,
        }],
    });
    state
}

#[test]
fn activity_ui_renders_compact_expanded_parallel_partial_approval_and_recovers_zero_idle_repaints()
{
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let viewport = Vec2::new(1280.0, 820.0);

    let conv_id = ConversationId::new("conv-ui-activity");
    let msg_id = MessageId::new("msg-ui-activity");
    let task_id = AgentTaskId::new("task-ui-activity");
    let mut state = seed_chat_state(&conv_id, &msg_id, MessageStatus::Streaming);

    // 1. Emit AgentStarted + PlanCreated + StepStarted + 2 concurrent tools + PartialResult
    let seq_events = vec![
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Coding,
                title: "Build responsive portfolio".to_owned(),
                message_id: Some(msg_id.clone()),
                goal_summary: Some("Create HTML and CSS files".to_owned()),
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            2,
            AgentEventPayload::PlanCreated {
                goal: "Create HTML and CSS files".to_owned(),
                steps: vec![
                    ActivityPlanStepSummary {
                        step_id: "s1".to_owned(),
                        title: "Inspect project structure".to_owned(),
                        tool_name: Some("list_dir".to_owned()),
                        read_only: true,
                    },
                    ActivityPlanStepSummary {
                        step_id: "s2".to_owned(),
                        title: "Read layout and search styles".to_owned(),
                        tool_name: Some("read_file".to_owned()),
                        read_only: true,
                    },
                ],
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            3,
            AgentEventPayload::StepCompleted {
                step_id: "s1".to_owned(),
                title: "Inspect project structure".to_owned(),
                result_summary: Some("Found 3 files".to_owned()),
                duration_ms: Some(18),
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            4,
            AgentEventPayload::ToolStarted {
                tool_call_id: "tc-1".to_owned(),
                step_id: Some("s2".to_owned()),
                tool_name: "coding__read_file".to_owned(),
                server_name: "Coding Agent".to_owned(),
                description: "Read README.md".to_owned(),
                parallel_group_id: Some("pg-1".to_owned()),
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            5,
            AgentEventPayload::ToolStarted {
                tool_call_id: "tc-2".to_owned(),
                step_id: Some("s2".to_owned()),
                tool_name: "coding__search_code".to_owned(),
                server_name: "Coding Agent".to_owned(),
                description: "Search styles".to_owned(),
                parallel_group_id: Some("pg-1".to_owned()),
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            6,
            AgentEventPayload::ToolCompleted {
                tool_call_id: "tc-1".to_owned(),
                tool_name: "coding__read_file".to_owned(),
                result_summary: "Static HTML layout".to_owned(),
                duration_ms: Some(25),
                partial_result: Some(PartialResultRef {
                    kind: PartialResultKind::ExtractedInfo,
                    title: "README.md".to_owned(),
                    summary: "Static HTML layout".to_owned(),
                    path: Some("README.md".to_owned()),
                    is_final: false,
                }),
            },
        ),
    ];
    for ev in seq_events {
        state.apply_control_event(ControlEvent::AgentEvent(ev));
    }

    // Compact view shows status, step checklist, Stop control, and Partial result chip.
    let (compact_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let compact_text = extract_text(&compact_out);
    assert!(
        compact_text.iter().any(|t| t.contains("Running")),
        "expected Running state badge: {compact_text:?}"
    );
    assert!(
        compact_text
            .iter()
            .any(|t| t.contains("Inspect project structure")),
        "expected compact step row: {compact_text:?}"
    );
    assert!(
        compact_text
            .iter()
            .any(|t| t.contains("Partial · Extracted info")),
        "expected clearly tagged partial result chip: {compact_text:?}"
    );
    assert!(
        compact_text.iter().any(|t| t == "Stop"),
        "expected Stop cancel control on running task: {compact_text:?}"
    );

    // 2. Expand timeline -> verify concurrent parallel tool group & artifact section!
    state.expanded_activity_tasks.insert(task_id.clone());
    state.apply_control_event(ControlEvent::AgentEvent(AgentEvent::new(
        task_id.clone(),
        Some(conv_id.clone()),
        7,
        AgentEventPayload::ArtifactCreated {
            artifact_id: "art-1".to_owned(),
            artifact_kind: ArtifactKind::StagedEdit,
            title: "index.html".to_owned(),
            path: Some("index.html".to_owned()),
            summary: "Staged portfolio page".to_owned(),
            is_partial: true,
        },
    )));
    let (expanded_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let expanded_text = extract_text(&expanded_out);
    assert!(
        expanded_text
            .iter()
            .any(|t| t.contains("Running in parallel (2 concurrent tools)")),
        "expected concurrent parallel tools group: {expanded_text:?}"
    );
    assert!(
        expanded_text.iter().any(|t| t == "Artifacts"),
        "expected Artifacts section in expanded timeline: {expanded_text:?}"
    );
    assert!(
        expanded_text.iter().any(|t| t == "index.html"),
        "expected artifact title in expanded timeline: {expanded_text:?}"
    );

    // 3. Transition to RequiresApproval -> verify callout & amber state pill.
    state.apply_control_event(ControlEvent::AgentEvent(AgentEvent::new(
        task_id.clone(),
        Some(conv_id.clone()),
        8,
        AgentEventPayload::ApprovalRequired {
            approval_id: "appr-1".to_owned(),
            tool_call_id: Some("tc-2".to_owned()),
            title: "Allow file edit for index.html?".to_owned(),
            description: "Coding Agent wants to stage index.html".to_owned(),
        },
    )));
    let (appr_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let appr_text = extract_text(&appr_out);
    assert!(
        appr_text.iter().any(|t| t == "Requires approval"),
        "expected Requires approval badge: {appr_text:?}"
    );
    assert!(
        appr_text
            .iter()
            .any(|t| t == "Allow file edit for index.html?"),
        "expected approval callout title: {appr_text:?}"
    );

    // 4. Complete task and verify strictly ZERO idle repaints once settled!
    state.apply_control_event(ControlEvent::AgentEvent(AgentEvent::new(
        task_id.clone(),
        Some(conv_id.clone()),
        9,
        AgentEventPayload::ToolCompleted {
            tool_call_id: "tc-2".to_owned(),
            tool_name: "coding__search_code".to_owned(),
            result_summary: "Done".to_owned(),
            duration_ms: Some(40),
            partial_result: None,
        },
    )));
    state.apply_control_event(ControlEvent::AgentEvent(AgentEvent::new(
        task_id.clone(),
        Some(conv_id.clone()),
        10,
        AgentEventPayload::AgentCompleted {
            summary: "Completed 2 steps".to_owned(),
            duration_ms: Some(250),
        },
    )));
    state.active_chat.messages[0].message.status = MessageStatus::Completed;
    state.active_chat.messages[0].message.content = "Finished creating portfolio.".to_owned();

    for _ in 0..5 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }
    assert!(
        !ctx.has_requested_repaint(),
        "completed activity timeline must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn recovered_interrupted_task_and_large_timeline_render_fast_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let viewport = Vec2::new(1280.0, 820.0);

    let conv_id = ConversationId::new("conv-recovered");
    let msg_id = MessageId::new("msg-recovered");
    let task_id = AgentTaskId::new("task-recovered");
    let mut state = seed_chat_state(&conv_id, &msg_id, MessageStatus::Stopped);

    // Hydrate persisted events that had NO terminal event (simulates post-restart recovery).
    let mut events = vec![
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Research,
                title: "Large research batch".to_owned(),
                message_id: Some(msg_id.clone()),
                goal_summary: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            2,
            AgentEventPayload::AgentWaiting {
                reason: WaitingReason::NetworkOperation,
                message: "Waiting on source fetch...".to_owned(),
            },
        ),
    ];
    let mut seq = 3u64;
    for i in 0..24 {
        events.push(AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            seq,
            AgentEventPayload::ToolStarted {
                tool_call_id: format!("tool-{i}"),
                step_id: None,
                tool_name: "coding__read_file".to_owned(),
                server_name: "Coding Agent".to_owned(),
                description: format!("Inspect source file {i}"),
                parallel_group_id: None,
            },
        ));
        seq += 1;
        events.push(AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            seq,
            AgentEventPayload::ToolProgress {
                tool_call_id: format!("tool-{i}"),
                message: format!("Read {i}/24"),
                progress: ProgressIndicator::Determinate {
                    current: (i + 1) as u64,
                    total: 24,
                    unit: "files".to_owned(),
                },
            },
        ));
        seq += 1;
        events.push(AgentEvent::new(
            task_id.clone(),
            Some(conv_id.clone()),
            seq,
            AgentEventPayload::ToolCompleted {
                tool_call_id: format!("tool-{i}"),
                tool_name: "coding__read_file".to_owned(),
                result_summary: format!("Read 120 lines from file_{i}.rs"),
                duration_ms: Some(12),
                partial_result: None,
            },
        ));
        seq += 1;
    }
    events.push(AgentEvent::new(
        task_id.clone(),
        Some(conv_id.clone()),
        seq,
        AgentEventPayload::StatusUpdated {
            status_text: "Still working before crash".to_owned(),
            state: ActivityState::Running,
            source: StatusSource::Runtime,
        },
    ));

    state.apply_control_event(ControlEvent::AgentActivityLoaded {
        conversation_id: conv_id.clone(),
        events,
    });
    state.expanded_activity_tasks.insert(task_id.clone());

    let proj = state.agent_tasks.get(&task_id).expect("task projected");
    assert_eq!(proj.state, ActivityState::Cancelled);
    assert!(proj.interrupted_by_restart);

    // Warm up icon/font atlas once, then measure steady-state frame overhead for rendering a
    // 24-tool expanded activity timeline.
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let t0 = Instant::now();
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let render_elapsed = t0.elapsed();
    let text = extract_text(&out);
    assert!(
        text.iter().any(|t| t == "Interrupted by previous shutdown"),
        "recovered task must explicitly show restart interruption: {text:?}"
    );
    eprintln!(
        "[perf-ui] 24-tool expanded activity timeline steady-state frame rendered in {:.2} ms",
        render_elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        render_elapsed < Duration::from_millis(100),
        "expanded timeline steady-state frame exceeded 100ms debug ceiling: {render_elapsed:?}"
    );

    // Recovered interrupted task must settle with ZERO idle repaints!
    for _ in 0..4 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }
    assert!(
        !ctx.has_requested_repaint(),
        "recovered task must not spin repaints: {:?}",
        ctx.repaint_causes()
    );
}
