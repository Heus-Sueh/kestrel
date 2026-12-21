use std::path::PathBuf;

use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, Vec2};
use kestrel_core::activity::{AgentEvent, AgentEventPayload, AgentKind, AgentTaskId};
use kestrel_core::domain::{
    ConversationId, ConversationRecord, Message, MessageId, MessageRole, MessageStatus, ModelId,
    ProviderId, SamplingParams, TokenUsage,
};
use kestrel_core::events::ControlEvent;
use kestrel_ui::app::render_shell_with_cache;
use kestrel_ui::{MarkdownBlockCache, UiLaunchInfo, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-chat-presentation-ui"),
        config_path: PathBuf::from("/tmp/kestrel-chat-presentation-ui/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: true,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    events: Vec<Event>,
) -> egui::FullOutput {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 820.0))),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| {
        render_shell_with_cache(ui, state, info, cache, ime, &mut |_| {});
    });
    out.textures_delta.clear();
    out
}

fn collect_texts(out: &egui::FullOutput) -> Vec<(String, Rect)> {
    fn walk(shape: &egui::Shape, acc: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(t) => {
                acc.push((
                    t.galley.job.text.clone(),
                    Rect::from_min_size(t.pos, t.galley.size()),
                ));
            }
            egui::Shape::Vec(inner) => {
                for s in inner {
                    walk(s, acc);
                }
            }
            _ => {}
        }
    }
    let mut acc = Vec::new();
    for clipped in &out.shapes {
        walk(&clipped.shape, &mut acc);
    }
    acc
}

fn collect_visible_texts(out: &egui::FullOutput) -> Vec<(String, Rect)> {
    fn walk(shape: &egui::Shape, acc: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(t) => {
                if t.fallback_color.a() > 0
                    || !t
                        .galley
                        .job
                        .sections
                        .iter()
                        .all(|s| s.format.color.a() == 0)
                {
                    acc.push((
                        t.galley.job.text.clone(),
                        Rect::from_min_size(t.pos, t.galley.size()),
                    ));
                }
            }
            egui::Shape::Vec(inner) => {
                for s in inner {
                    walk(s, acc);
                }
            }
            _ => {}
        }
    }
    let mut acc = Vec::new();
    for clipped in &out.shapes {
        walk(&clipped.shape, &mut acc);
    }
    acc
}

fn collect_labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output
        .accesskit_update
        .as_ref()
        .map(|u| {
            u.nodes
                .iter()
                .flat_map(|(_, n)| n.label().into_iter().chain(n.value()).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn find_label_center(out: &egui::FullOutput, needle: &str) -> Option<Pos2> {
    out.platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find_map(|(_, n)| {
            let label = n.label()?;
            if label == needle || label.contains(needle) {
                let b = n.bounds()?;
                Some(Pos2::new(
                    ((b.x0 + b.x1) * 0.5) as f32,
                    ((b.y0 + b.y1) * 0.5) as f32,
                ))
            } else {
                None
            }
        })
}

fn base_conv(id: &str) -> ConversationRecord {
    ConversationRecord {
        id: ConversationId::new(id),
        title: "Presentation Test".into(),
        project_id: None,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("LFM3-Omni-2B-Q4_K_M")),
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 1,
        updated_at: 2,
    }
}

fn msg(
    id: &str,
    conv_id: &str,
    parent_id: Option<&str>,
    role: MessageRole,
    content: &str,
    status: MessageStatus,
) -> Message {
    Message {
        id: MessageId::new(id),
        conversation_id: ConversationId::new(conv_id),
        parent_id: parent_id.map(MessageId::new),
        role,
        content: content.to_owned(),
        reasoning: None,
        status,
        provider_id: (role == MessageRole::Assistant).then(|| ProviderId::new("lemonade-local")),
        model_id: (role == MessageRole::Assistant).then(|| ModelId::new("LFM3-Omni-2B-Q4_K_M")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 10,
        completed_at: Some(12),
    }
}

#[test]
fn simple_mode_merges_tool_rows_hides_model_and_telemetry_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.advanced_mode = false;

    let cid = "c-simple";
    let u1 = msg(
        "u1",
        cid,
        None,
        MessageRole::User,
        "Search docs",
        MessageStatus::Completed,
    );
    let mut t1 = msg(
        "t1",
        cid,
        Some("u1"),
        MessageRole::Tool,
        "Found 3 docs.",
        MessageStatus::Completed,
    );
    t1.metadata = serde_json::json!({
        "tool_name": "search",
        "tool_call_id": "call-1",
    });
    let mut a1 = msg(
        "a1",
        cid,
        Some("t1"),
        MessageRole::Assistant,
        "Here are the matching docs.",
        MessageStatus::Completed,
    );
    a1.usage = Some(TokenUsage {
        prompt_tokens: Some(3178),
        completion_tokens: Some(31),
        total_tokens: Some(3209),
        tokens_per_second: Some(142.9),
    });

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: base_conv(cid),
        messages: vec![u1, t1, a1],
    });

    let task_id = AgentTaskId::new("task-simple-1");
    for ev in [
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Research,
                title: "Search docs".to_owned(),
                message_id: Some(MessageId::new("a1")),
                goal_summary: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            2,
            AgentEventPayload::ToolStarted {
                tool_call_id: "call-1".to_owned(),
                step_id: None,
                tool_name: "search".to_owned(),
                server_name: "Web".to_owned(),
                description: "Search documentation".to_owned(),
                parallel_group_id: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            3,
            AgentEventPayload::ToolCompleted {
                tool_call_id: "call-1".to_owned(),
                tool_name: "search".to_owned(),
                result_summary: "Found 3 docs.".to_owned(),
                duration_ms: Some(920),
                partial_result: None,
            },
        ),
        AgentEvent::new(
            task_id,
            Some(ConversationId::new(cid)),
            4,
            AgentEventPayload::AgentCompleted {
                summary: "Done".to_owned(),
                duration_ms: Some(920),
            },
        ),
    ] {
        state.apply_control_event(ControlEvent::AgentEvent(ev));
    }

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    }
    let out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let texts = collect_texts(&out);

    assert!(
        texts.iter().any(|(t, _)| t == "Completed (1 action)"),
        "expected single non-redundant summary header: {:?}",
        texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
    );
    assert!(
        !texts.iter().any(|(t, _)| t.contains("Use search")),
        "duplicate standalone tool row must never appear"
    );
    assert!(
        !texts.iter().any(|(t, _)| t.contains("LFM3-Omni")),
        "internal model ID must be hidden in Simple Mode"
    );
    assert!(
        !texts.iter().any(|(t, _)| t.contains("tok/s")),
        "throughput telemetry must be hidden in Simple Mode"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "settled Simple Mode frame must request zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn friendly_error_card_shows_recovery_and_hides_raw_code_in_simple_mode() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.advanced_mode = false;

    let cid = "c-err";
    let mut a1 = msg(
        "a-err",
        cid,
        None,
        MessageRole::Assistant,
        "",
        MessageStatus::Error,
    );
    a1.error_code = Some("timeout".to_owned());
    a1.error_message = Some("HTTP deadline exceeded after 30s".to_owned());

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: base_conv(cid),
        messages: vec![a1],
    });

    let simple_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let simple_texts = collect_texts(&simple_out);
    assert!(
        simple_texts.iter().any(|(t, _)| t == "Request timed out"),
        "expected friendly error headline: {:?}",
        simple_texts
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        simple_texts.iter().any(|(t, _)| t == "Retry"),
        "expected Retry recovery action"
    );
    assert!(
        !simple_texts
            .iter()
            .any(|(t, _)| t.contains("timeout") && t.contains("HTTP deadline exceeded")),
        "raw technical details must be hidden in Simple Mode"
    );

    state.settings.advanced_mode = true;
    let adv_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let adv_texts = collect_texts(&adv_out);
    assert!(
        adv_texts
            .iter()
            .any(|(t, _)| t.contains("HTTP deadline exceeded after 30s")),
        "Advanced Mode must reveal technical error details"
    );
}

#[test]
fn unresolved_approval_card_renders_non_collapsed_in_simple_mode() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.advanced_mode = false;

    let cid = "c-appr";
    let a1 = msg(
        "a-appr",
        cid,
        None,
        MessageRole::Assistant,
        "Preparing edit.",
        MessageStatus::Streaming,
    );
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: base_conv(cid),
        messages: vec![a1],
    });

    let task_id = AgentTaskId::new("task-appr-1");
    for ev in [
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Coding,
                title: "Edit file".to_owned(),
                message_id: Some(MessageId::new("a-appr")),
                goal_summary: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            2,
            AgentEventPayload::ApprovalRequired {
                approval_id: "ap-1".to_owned(),
                tool_call_id: Some("tc-1".to_owned()),
                title: "Allow editing Cargo.toml?".to_owned(),
                description: "Update workspace dependencies".to_owned(),
            },
        ),
    ] {
        state.apply_control_event(ControlEvent::AgentEvent(ev));
    }

    // Even when task is not manually in expanded_activity_tasks, approval stays non-collapsed.
    state.expanded_activity_tasks.remove(&task_id);
    let out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let texts = collect_texts(&out);
    assert!(
        texts.iter().any(|(t, _)| t == "Waiting for your approval"),
        "unresolved approval card must stay visible in Simple Mode"
    );
    assert!(
        texts.iter().any(|(t, _)| t == "Allow editing Cargo.toml?"),
        "approval title must be visible without expanding group"
    );
}

#[test]
fn hover_action_strip_has_zero_layout_shift_and_direct_plus_overflow_actions() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.advanced_mode = false;

    let cid = "c-hover";
    let a1 = msg(
        "a1",
        cid,
        None,
        MessageRole::Assistant,
        "First message body for hover check.",
        MessageStatus::Completed,
    );
    let a2 = msg(
        "a2",
        cid,
        Some("a1"),
        MessageRole::Assistant,
        "Second anchor message body.",
        MessageStatus::Completed,
    );
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: base_conv(cid),
        messages: vec![a1, a2],
    });

    // Warm layout twice so row rect cache is populated.
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let idle_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let idle_texts = collect_texts(&idle_out);
    let (_, a1_rect) = idle_texts
        .iter()
        .find(|(t, _)| t.contains("First message body"))
        .expect("a1 painted");
    let (_, a2_rect_idle) = idle_texts
        .iter()
        .find(|(t, _)| t.contains("Second anchor message"))
        .expect("a2 painted");

    let idle_visible = collect_visible_texts(&idle_out);
    assert!(
        !idle_visible.iter().any(|(t, _)| t == "Regenerate"),
        "hover strip controls must be alpha=0 when not hovered"
    );

    // Move pointer over message 1 (two frames so previous-frame row rect triggers hover).
    let hover_pos = a1_rect.center();
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        vec![Event::PointerMoved(hover_pos)],
    );
    let hover_out = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        vec![Event::PointerMoved(hover_pos)],
    );
    let hover_texts = collect_texts(&hover_out);
    let (_, a2_rect_hover) = hover_texts
        .iter()
        .find(|(t, _)| t.contains("Second anchor message"))
        .expect("a2 painted on hover");

    assert_eq!(
        a2_rect_idle.top(),
        a2_rect_hover.top(),
        "hovering message 1 must cause strictly 0.0 px vertical layout shift on message 2"
    );

    let hover_visible = collect_visible_texts(&hover_out);
    for direct in ["Copy", "Edit", "Regenerate"] {
        assert!(
            hover_visible.iter().any(|(t, _)| t == direct),
            "expected direct hover action {direct:?}"
        );
    }
    assert!(
        !hover_visible
            .iter()
            .any(|(t, _)| t == "Fork" || t == "Delete"),
        "Fork and Delete must live inside the overflow menu"
    );

    // Click the ⋯ button on a1 to verify Fork and Delete appear in the popup menu.
    let more_pos = find_label_center(&hover_out, "More actions for message a1")
        .expect("overflow menu button present");
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        vec![
            Event::PointerMoved(more_pos),
            Event::PointerButton {
                pos: more_pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            Event::PointerButton {
                pos: more_pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    let menu_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let menu_labels = collect_labels(&menu_out);
    assert!(
        menu_labels.iter().any(|l| l == "Fork"),
        "Fork must appear inside overflow menu: {menu_labels:?}"
    );
    assert!(
        menu_labels.iter().any(|l| l == "Delete"),
        "Delete must appear inside overflow menu: {menu_labels:?}"
    );
}

#[test]
fn advanced_mode_reveals_metrics_and_dev_trace_panels() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.advanced_mode = true;

    let cid = "c-adv";
    let mut a1 = msg(
        "a-adv",
        cid,
        None,
        MessageRole::Assistant,
        "Detailed answer.",
        MessageStatus::Completed,
    );
    a1.usage = Some(TokenUsage {
        prompt_tokens: Some(420),
        completion_tokens: Some(88),
        total_tokens: Some(508),
        tokens_per_second: Some(61.5),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: base_conv(cid),
        messages: vec![a1],
    });

    let task_id = AgentTaskId::new("task-adv-1");
    for ev in [
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Coding,
                title: "Analyze repo".to_owned(),
                message_id: Some(MessageId::new("a-adv")),
                goal_summary: None,
            },
        ),
        AgentEvent::new(
            task_id,
            Some(ConversationId::new(cid)),
            2,
            AgentEventPayload::AgentCompleted {
                summary: "Done".to_owned(),
                duration_ms: Some(150),
            },
        ),
    ] {
        state.apply_control_event(ControlEvent::AgentEvent(ev));
    }

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    }
    let out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let texts = collect_texts(&out);

    assert!(
        texts
            .iter()
            .any(|(t, _)| t.contains("61.5 tok/s") && t.contains("420") && t.contains("88")),
        "expected Advanced Mode InferenceMetricsPanel: {:?}",
        texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
    );
    assert!(
        texts.iter().any(|(t, _)| t.contains("seq=")),
        "expected Advanced Mode DeveloperTracePanel: {:?}",
        texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
    );
    assert!(
        !ctx.has_requested_repaint(),
        "settled Advanced Mode frame must request zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn multi_round_reasoning_tool_calls_with_agent_task_do_not_duplicate_legacy_tool_cards() {
    use kestrel_core::events::ToolActivityPhase;

    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.advanced_mode = false;

    let cid = "c-multi-dup";
    let u1 = msg(
        "u1",
        cid,
        None,
        MessageRole::User,
        "pesquise os mods e gere uma planilha",
        MessageStatus::Completed,
    );
    let mut a_round1 = msg(
        "ar1",
        cid,
        Some("u1"),
        MessageRole::Assistant,
        "",
        MessageStatus::Completed,
    );
    a_round1.reasoning = Some("First thinking step.".to_owned());
    a_round1.metadata = serde_json::json!({
        "tool_calls": [{ "id": "call-list", "function": { "name": "list_dir", "arguments": "{}" } }]
    });
    let mut a_round2 = msg(
        "ar2",
        cid,
        Some("ar1"),
        MessageRole::Assistant,
        "",
        MessageStatus::Completed,
    );
    a_round2.reasoning = Some("Second thinking step.".to_owned());
    a_round2.metadata = serde_json::json!({
        "tool_calls": [{ "id": "call-search", "function": { "name": "search", "arguments": "{}" } }]
    });
    let a_final = msg(
        "afinal",
        cid,
        Some("ar2"),
        MessageRole::Assistant,
        "Planilha pronta.",
        MessageStatus::Completed,
    );

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: base_conv(cid),
        messages: vec![u1, a_round1, a_round2, a_final],
    });
    for (call_id, name, summary) in [
        ("call-list", "list_dir", "Listed ."),
        ("call-search", "search", "Use search"),
    ] {
        state.apply_control_event(ControlEvent::ToolActivityUpdated {
            conversation_id: ConversationId::new(cid),
            tool_call_id: call_id.to_owned(),
            server_name: "Coding".to_owned(),
            tool_name: name.to_owned(),
            action_summary: summary.to_owned(),
            phase: ToolActivityPhase::Completed,
        });
    }

    let task_id = AgentTaskId::new("task-multi-1");
    for ev in [
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Work,
                title: "Build spreadsheet".to_owned(),
                message_id: Some(MessageId::new("afinal")),
                goal_summary: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            2,
            AgentEventPayload::ToolStarted {
                tool_call_id: "call-list".to_owned(),
                step_id: None,
                tool_name: "list_dir".to_owned(),
                server_name: "Coding".to_owned(),
                description: "List workspace".to_owned(),
                parallel_group_id: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            3,
            AgentEventPayload::ToolCompleted {
                tool_call_id: "call-list".to_owned(),
                tool_name: "list_dir".to_owned(),
                result_summary: "ok".to_owned(),
                duration_ms: Some(10),
                partial_result: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            4,
            AgentEventPayload::ToolStarted {
                tool_call_id: "call-search".to_owned(),
                step_id: None,
                tool_name: "search".to_owned(),
                server_name: "Web".to_owned(),
                description: "Search web".to_owned(),
                parallel_group_id: None,
            },
        ),
        AgentEvent::new(
            task_id.clone(),
            Some(ConversationId::new(cid)),
            5,
            AgentEventPayload::ToolCompleted {
                tool_call_id: "call-search".to_owned(),
                tool_name: "search".to_owned(),
                result_summary: "ok".to_owned(),
                duration_ms: Some(25),
                partial_result: None,
            },
        ),
        AgentEvent::new(
            task_id,
            Some(ConversationId::new(cid)),
            6,
            AgentEventPayload::AgentCompleted {
                summary: "Done".to_owned(),
                duration_ms: Some(35),
            },
        ),
    ] {
        state.apply_control_event(ControlEvent::AgentEvent(ev));
    }

    let out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, Vec::new());
    let texts = collect_texts(&out);
    assert!(
        texts.iter().any(|(t, _)| t == "Completed (2 actions)"),
        "expected single unified summary: {:?}",
        texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
    );
    assert!(
        !texts.iter().any(|(t, _)| t == "Tool activity"),
        "must not emit duplicate legacy Tool activity cards when an agent_task exists"
    );
    assert!(
        !texts
            .iter()
            .any(|(t, _)| t == "Listed ." || t == "Use search"),
        "duplicate legacy tool rows must not appear outside the unified group"
    );
}
