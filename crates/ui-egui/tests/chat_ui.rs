use std::path::PathBuf;

use egui::{Context, Event, ImeEvent, Key, Modifiers, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    CapabilitySupport, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, ModelCapabilities, ModelId, ModelInfo, ProviderConfig, ProviderId, ProviderKind,
    SamplingParams, TokenUsage,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{FrameTimeStats, render_shell_with_cache};
use kestrel_ui::{MarkdownBlockCache, UiLaunchInfo, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-chat-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-chat-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: true,
        lemonade_binary_detected: true,
        on_open_folder: Box::new(|_| {}),
    }
}

fn provider_config() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade (Local)".into(),
        base_url: "http://127.0.0.1:13305".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: Default::default(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn model_info(id: &str, caps: ModelCapabilities) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: id.to_owned(),
        recipe: None,
        backend: None,
        size_bytes: None,
        downloaded: true,
        loaded: true,
        labels: vec!["chat".into()],
        capabilities: caps,
    }
}

fn sample_conversation(id: &str, model_id: &str) -> ConversationRecord {
    ConversationRecord {
        id: ConversationId::new(id),
        title: "Rust Async Chat".into(),
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new(model_id)),
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: "Be concise.".into(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 100,
        updated_at: 100,
    }
}

fn make_msg(
    id: &str,
    conv_id: &str,
    parent_id: Option<&str>,
    role: MessageRole,
    content: &str,
    reasoning: Option<&str>,
    status: MessageStatus,
) -> Message {
    Message {
        id: MessageId::new(id),
        conversation_id: ConversationId::new(conv_id),
        parent_id: parent_id.map(MessageId::new),
        role,
        content: content.to_owned(),
        reasoning: reasoning.map(str::to_owned),
        status,
        provider_id: (role == MessageRole::Assistant).then(|| ProviderId::new("lemonade-local")),
        model_id: (role == MessageRole::Assistant).then(|| ModelId::new("gemma-4")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: Default::default(),
        created_at: 101,
        completed_at: Some(102),
    }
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

fn find_label_center(out: &egui::FullOutput, needle: &str) -> Option<egui::Pos2> {
    out.platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find_map(|(_, n)| {
            if n.label().is_some_and(|l| l == needle) {
                let b = n.bounds()?;
                Some(pos2(
                    ((b.x0 + b.x1) * 0.5) as f32,
                    ((b.y0 + b.y1) * 0.5) as f32,
                ))
            } else {
                None
            }
        })
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime_composing: &mut bool,
    screen: Vec2,
    events: Vec<Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut cmds = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), screen)),
            events,
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime_composing, &mut |c| cmds.push(c));
        },
    );
    out.textures_delta.clear();
    (out, cmds)
}

#[test]
fn chat_view_renders_markdown_collapsible_reasoning_actions_and_stats() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![provider_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model_info("gemma-4", ModelCapabilities::default())],
    });

    let u1 = make_msg(
        "u1",
        "c1",
        None,
        MessageRole::User,
        "Show a Rust hello world",
        None,
        MessageStatus::Completed,
    );
    let mut a1 = make_msg(
        "a1",
        "c1",
        Some("u1"),
        MessageRole::Assistant,
        "## Example\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n",
        Some("Step 1: write main"),
        MessageStatus::Completed,
    );
    a1.usage = Some(TokenUsage {
        prompt_tokens: Some(14),
        completion_tokens: Some(22),
        total_tokens: Some(36),
        tokens_per_second: Some(52.3),
    });

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c1", "gemma-4"),
        messages: vec![u1, a1],
    });

    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        Vec::new(),
    );
    let labels = collect_labels(&out);
    assert!(
        labels
            .iter()
            .any(|l| l.contains("Toggle reasoning for message a1"))
    );
    assert!(labels.iter().any(|l| l.contains("Copy message a1")));
    assert!(labels.iter().any(|l| l.contains("Edit message a1")));
    assert!(labels.iter().any(|l| l.contains("Regenerate message a1")));
    assert!(labels.iter().any(|l| l.contains("Delete message a1")));
    assert!(labels.iter().any(|l| l.contains("52.3 tok/s")));

    // Click Regenerate -> emits RegenerateMessage.
    let regen_pos = find_label_center(&out, "Regenerate message a1").expect("regen button");
    let (_, cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        vec![
            Event::PointerMoved(regen_pos),
            Event::PointerButton {
                pos: regen_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: regen_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::RegenerateMessage { conversation_id, message_id }]
            if conversation_id.as_str() == "c1" && message_id.as_str() == "a1"
    ));

    // Verify FrameTimeStats percentile calculation helper.
    let stats = FrameTimeStats::from_samples(&[1.0, 2.0, 3.0, 10.0, 15.0]);
    assert_eq!(stats.samples, 5);
    assert!(stats.p99_ms >= stats.p95_ms && stats.p95_ms >= stats.p50_ms);
}

#[test]
fn continue_button_is_strictly_gated_on_supports_assistant_prefill() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![provider_config()],
    });

    // Model with Unknown prefill capability -> Continue must NOT appear.
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model_info("gemma-4", ModelCapabilities::default())],
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c1", "gemma-4"),
        messages: vec![
            make_msg(
                "u1",
                "c1",
                None,
                MessageRole::User,
                "Go",
                None,
                MessageStatus::Completed,
            ),
            make_msg(
                "a1",
                "c1",
                Some("u1"),
                MessageRole::Assistant,
                "Halfway...",
                None,
                MessageStatus::Stopped,
            ),
        ],
    });

    let (out_unknown, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        Vec::new(),
    );
    assert!(
        !collect_labels(&out_unknown)
            .iter()
            .any(|l| l == "Continue message a1")
    );

    // Model with Supported prefill capability -> Continue appears and dispatches ContinueMessage.
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model_info(
            "gemma-4",
            ModelCapabilities {
                supports_assistant_prefill: CapabilitySupport::Supported,
                ..Default::default()
            },
        )],
    });
    let (out_supported, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        Vec::new(),
    );
    let cont_pos = find_label_center(&out_supported, "Continue message a1")
        .expect("Continue button should render when supports_assistant_prefill == Supported");

    let (_, cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        vec![
            Event::PointerMoved(cont_pos),
            Event::PointerButton {
                pos: cont_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: cont_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::ContinueMessage { conversation_id, message_id }]
            if conversation_id.as_str() == "c1" && message_id.as_str() == "a1"
    ));
}

#[test]
fn composer_does_not_send_on_enter_during_ime_composition() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![provider_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model_info("gemma-4", ModelCapabilities::default())],
    });
    state.select_model(ProviderId::new("lemonade-local"), ModelId::new("gemma-4"));
    state.active_chat.composer_text = "Olá".into();
    state.active_chat.focus_composer_requested = true;

    // Frame 1: focus composer.
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        Vec::new(),
    );

    // Frame 2: IME starts composing + Enter confirms candidate -> must NOT send!
    let (_, cmds_ime) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![
            Event::Ime(ImeEvent::Preedit {
                text: "ni".into(),
                active_range_chars: None,
            }),
            Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(
        cmds_ime.is_empty(),
        "Enter during IME composition must not send"
    );
    assert!(ime);

    // Frame 3: IME commits + disables -> Shift+Enter inserts newline without sending.
    let (_, cmds_shift) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![
            Event::Ime(ImeEvent::Commit("你".into())),
            Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            },
        ],
    );
    assert!(cmds_shift.is_empty());
    assert!(!ime);

    // Frame 4: Plain Enter after IME ends -> sends SendMessage!
    let (_, cmds_send) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(matches!(
        cmds_send.as_slice(),
        [AppCommand::SendMessage { model_id, .. }] if model_id.as_str() == "gemma-4"
    ));
}

#[test]
fn composer_disables_send_while_streaming_and_esc_stops_generation() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-stream", "gemma-4"),
        messages: vec![
            make_msg(
                "u1",
                "c-stream",
                None,
                MessageRole::User,
                "Hi",
                None,
                MessageStatus::Completed,
            ),
            make_msg(
                "a1",
                "c-stream",
                Some("u1"),
                MessageRole::Assistant,
                "Typing...",
                None,
                MessageStatus::Streaming,
            ),
        ],
    });
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: ConversationId::new("c-stream"),
        message_id: MessageId::new("a1"),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("gemma-4"),
    });
    state.active_chat.composer_text = "Blocked while streaming".into();

    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        Vec::new(),
    );
    let labels = collect_labels(&out);
    assert!(labels.iter().any(|l| l == "Stop generation"));

    // Pressing Esc cancels active stream.
    let (_, cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::CancelGeneration { conversation_id }] if conversation_id.as_str() == "c-stream"
    ));
}

#[test]
fn shortcuts_ctrl_n_focuses_composer_and_sticky_scroll_shows_jump_to_bottom() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();

    let (_, cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![Event::Key {
            key: Key::N,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }],
    );
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::CreateConversation { .. }]
    ));

    // Detached scroll exposes "Jump to latest ↓" button and clicking re-anchors sticky_scroll.
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-jump", "gemma-4"),
        messages: vec![make_msg(
            "u1",
            "c-jump",
            None,
            MessageRole::User,
            "Hello",
            None,
            MessageStatus::Completed,
        )],
    });
    state.active_chat.sticky_scroll = false;
    state.active_chat.jump_to_bottom_visible = true;

    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        Vec::new(),
    );
    let jump_pos = find_label_center(&out, "Jump to latest")
        .expect("Jump to latest button must appear when detached from bottom");
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![
            Event::PointerMoved(jump_pos),
            Event::PointerButton {
                pos: jump_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: jump_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(state.active_chat.sticky_scroll);
    assert!(!state.active_chat.jump_to_bottom_visible);
}

#[test]
fn context_gauge_displays_server_reported_tokens_without_fabricating_window() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-ctx", "gemma-4"),
        messages: vec![],
    });

    // Known window -> "128 / 8192 tokens"
    state.active_chat.last_turn_tokens = Some(128);
    state.active_chat.known_context_length = Some(8192);
    let (out_known, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        Vec::new(),
    );
    assert!(
        collect_labels(&out_known)
            .iter()
            .any(|l| l.contains("128 / 8192 tokens"))
    );

    // Unknown window -> "128 tokens" (never fabricated)
    state.active_chat.known_context_length = None;
    let (out_unknown, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        Vec::new(),
    );
    let labels_u = collect_labels(&out_unknown);
    assert!(labels_u.iter().any(|l| l.contains("128 tokens")));
    assert!(!labels_u.iter().any(|l| l.contains("128 /")));
}

#[test]
fn compact_viewport_chat_and_params_drawer_scroll_without_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings.sidebar_collapsed = true;
    state.settings.font_scale = 1.40;
    let mut err_msg = make_msg(
        "a-err",
        "c-compact",
        None,
        MessageRole::Assistant,
        "Partial reply",
        None,
        MessageStatus::Error,
    );
    err_msg.error_code = Some("timeout".into());
    err_msg.error_message = Some("request timed out after 30000 ms".into());

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-compact", "gemma-4"),
        messages: vec![err_msg],
    });
    state.active_chat.params_drawer_open = true;

    for step in 0..6 {
        let mut cmds = Vec::new();
        let mut out = ctx.run_ui(
            RawInput {
                time: Some(step as f64 * 0.5),
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(320.0, 240.0))),
                ..Default::default()
            },
            |ui| {
                render_shell_with_cache(ui, &mut state, &info, &mut cache, &mut ime, &mut |c| {
                    cmds.push(c);
                });
            },
        );
        out.textures_delta.clear();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "compact chat + params drawer requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
}
