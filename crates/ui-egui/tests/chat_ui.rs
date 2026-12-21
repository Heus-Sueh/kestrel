use std::path::PathBuf;

use egui::{Context, Event, ImeEvent, Key, Modifiers, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    CapabilitySupport, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, ModelCapabilities, ModelId, ModelInfo, ProviderConfig, ProviderId, ProviderKind,
    SamplingParams, TokenUsage,
};
use kestrel_core::events::{AppCommand, ControlEvent, StreamDelta};
use kestrel_ui::app::{FrameTimeStats, render_shell_with_cache};
use kestrel_ui::{MarkdownBlockCache, UiLaunchInfo, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-chat-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-chat-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: true,
        lemonade_binary_detected: true,
        on_open_folder: Box::new(|_| Ok(())),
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
        project_id: None,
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

    state.settings.advanced_mode = true;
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
    assert!(
        labels
            .iter()
            .any(|l| l.contains("More actions for message a1"))
    );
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
    state.settings.advanced_mode = true;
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
    assert!(
        cmds.is_empty(),
        "Ctrl+N must return to the clean Home screen without creating an empty SQLite chat: {cmds:?}"
    );
    assert!(state.active_chat.conversation.is_none());
    assert!(state.active_chat.messages.is_empty());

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
    state.settings.advanced_mode = true;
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

#[test]
fn composer_ime_disabled_recovers_and_same_frame_commit_enter_does_not_send() {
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

    // Frame 2: IME preedit starts -> ime becomes true.
    let (_, cmds_preedit) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![Event::Ime(ImeEvent::Preedit {
            text: "ni".into(),
            active_range_chars: None,
        })],
    );
    assert!(cmds_preedit.is_empty());
    assert!(ime);

    // Frame 3: Window focus loss during IME composition clears ime_composing cleanly.
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![Event::WindowFocused(false)],
    );
    assert!(!ime, "WindowFocused(false) must clear ime_composing");

    // Frame 4: Preedit followed by same-frame Commit + plain Enter must NOT send OR append a stray newline!
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![Event::Ime(ImeEvent::Preedit {
            text: "hao".into(),
            active_range_chars: None,
        })],
    );
    assert!(ime);
    let (_, cmds_commit_enter) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        vec![
            Event::Ime(ImeEvent::Commit("好".into())),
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
        cmds_commit_enter.is_empty(),
        "same-frame Commit + Enter must not prematurely submit message"
    );
    assert!(
        !state.active_chat.composer_text.contains('\n'),
        "same-frame Commit + Enter must not insert a stray newline into composer"
    );
    assert!(!ime);

    // Frame 5: Plain Enter on the next frame (after IME ended) sends normally.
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
        [AppCommand::SendMessage { .. }]
    ));
}

#[test]
fn auto_title_and_mid_stream_reload_and_background_deltas_stay_consistent() {
    let mut state = UiViewState::default();
    let mut conv_a = sample_conversation("c-a", "gemma-4");
    conv_a.title = "New Chat".into();
    let mut conv_b = sample_conversation("c-b", "gemma-4");
    conv_b.title = "Second Thread".into();

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: conv_a.clone(),
        messages: vec![
            make_msg(
                "u1",
                "c-a",
                None,
                MessageRole::User,
                "Explain ownership",
                None,
                MessageStatus::Completed,
            ),
            make_msg(
                "a1",
                "c-a",
                Some("u1"),
                MessageRole::Assistant,
                "",
                None,
                MessageStatus::Streaming,
            ),
        ],
    });
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: ConversationId::new("c-a"),
        message_id: MessageId::new("a1"),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("gemma-4"),
    });

    // 1. Auto-title via ConversationsUpdated must sync active_chat.conversation.title.
    state.apply_control_event(ControlEvent::ConversationsUpdated(vec![
        kestrel_core::domain::ConversationSummary {
            id: ConversationId::new("c-a"),
            title: "Explain ownership".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: Some(MessageId::new("a1")),
            archived: false,
            created_at: 100,
            updated_at: 102,
        },
        kestrel_core::domain::ConversationSummary {
            id: ConversationId::new("c-b"),
            title: "Second Thread".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: None,
            archived: false,
            created_at: 99,
            updated_at: 99,
        },
    ]));
    assert_eq!(
        state
            .active_chat
            .conversation
            .as_ref()
            .unwrap()
            .title
            .as_str(),
        "Explain ownership"
    );

    // 2. Same-conversation ConversationLoaded mid-stream with stale checkpoint must preserve live tokens.
    state.apply_stream_delta(&StreamDelta {
        conversation_id: ConversationId::new("c-a"),
        message_id: MessageId::new("a1"),
        content_append: "Live tokens already in UI".into(),
        reasoning_append: "Live reasoning".into(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: conv_a.clone(),
        messages: vec![
            make_msg(
                "u1",
                "c-a",
                None,
                MessageRole::User,
                "Explain ownership",
                None,
                MessageStatus::Completed,
            ),
            make_msg(
                "a1",
                "c-a",
                Some("u1"),
                MessageRole::Assistant,
                "Live",
                None,
                MessageStatus::Streaming,
            ),
        ],
    });
    assert_eq!(
        state.active_chat.messages[1].message.content,
        "Live tokens already in UI"
    );
    assert_eq!(
        state.active_chat.messages[1].message.reasoning.as_deref(),
        Some("Live reasoning")
    );

    // 3. Switch to conv_b while conv_a streams in background -> zero pending_stream_deltas leak!
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: conv_b,
        messages: Vec::new(),
    });
    for i in 0..25 {
        state.apply_stream_delta(&StreamDelta {
            conversation_id: ConversationId::new("c-a"),
            message_id: MessageId::new("a1"),
            content_append: format!("bg-{i} "),
            reasoning_append: String::new(),
        });
    }
    assert_eq!(
        state.pending_stream_deltas_len(),
        0,
        "background deltas for already-started streaming conversations must not leak in pending_stream_deltas"
    );

    // 4. Persisted background GenerationStarted while active_chat is None must NOT latch quick_stream.
    state.active_chat = Default::default();
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: ConversationId::new("c-b"),
        message_id: MessageId::new("a-b1"),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("gemma-4"),
    });
    assert!(
        !state.is_streaming(),
        "persisted background conversation stream must not latch legacy quick_stream"
    );
}

#[test]
fn header_model_picker_persists_model_lazily_and_continue_is_leaf_only() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();

    let caps_a = ModelCapabilities {
        supports_assistant_prefill: CapabilitySupport::Unsupported,
        ..Default::default()
    };
    let caps_b = ModelCapabilities {
        supports_assistant_prefill: CapabilitySupport::Supported,
        ..Default::default()
    };

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![provider_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model_info("model-a", caps_a), model_info("model-b", caps_b)],
    });

    // Load conversation with interior stopped assistant message (a1) followed by u2 -> a2(Stopped leaf).
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-model-leaf", "model-b"),
        messages: vec![
            make_msg(
                "u1",
                "c-model-leaf",
                None,
                MessageRole::User,
                "First",
                None,
                MessageStatus::Completed,
            ),
            make_msg(
                "a1",
                "c-model-leaf",
                Some("u1"),
                MessageRole::Assistant,
                "Stopped non-leaf",
                None,
                MessageStatus::Stopped,
            ),
            make_msg(
                "u2",
                "c-model-leaf",
                Some("a1"),
                MessageRole::User,
                "Second",
                None,
                MessageStatus::Completed,
            ),
            make_msg(
                "a2",
                "c-model-leaf",
                Some("u2"),
                MessageRole::Assistant,
                "Stopped leaf",
                None,
                MessageStatus::Stopped,
            ),
        ],
    });

    // Only ONE "Continue message ..." button may be rendered (specifically for leaf a2, NOT non-leaf a1).
    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        Vec::new(),
    );
    let all_labels = collect_labels(&out);
    assert!(
        all_labels.iter().any(|l| l == "Continue message a2"),
        "leaf stopped assistant message a2 must offer Continue; labels: {all_labels:?}"
    );
    assert!(
        !all_labels.iter().any(|l| l == "Continue message a1"),
        "non-leaf stopped assistant message a1 must NOT offer Continue"
    );

    // Open Params drawer with unsaved draft, then switch model via header ComboBox -> must dispatch UpdateConversationConfig (NOT LoadModel) and preserve unsaved draft!
    state.active_chat.params_drawer_open = true;
    state.active_chat.system_prompt_draft = "Unsaved draft prompt".into();

    let combo_pos = find_label_center(&out, "Model selector").expect("model selector combo");
    let (_, open_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        vec![
            Event::PointerMoved(combo_pos),
            Event::PointerButton {
                pos: combo_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: combo_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(open_cmds.is_empty());
    let (popup_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        Vec::new(),
    );
    let model_a_pos = find_label_center(&popup_out, "model-a [Loaded]").expect("model-a option");
    let (_, cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1000.0, 720.0),
        vec![
            Event::PointerMoved(model_a_pos),
            Event::PointerButton {
                pos: model_a_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: model_a_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            AppCommand::UpdateConversationConfig {
                conversation_id,
                model_id: Some(mid),
                ..
            } if conversation_id.as_str() == "c-model-leaf" && mid.as_str() == "model-a"
        )),
        "selecting a model in an active conversation header must persist model binding via UpdateConversationConfig; got {cmds:?}"
    );
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, AppCommand::LoadModel { .. })),
        "header model selection must stay lazy and never auto-load"
    );

    // When ConversationLoaded returns with only model_id changed, unsaved Params drawer draft must survive.
    let updated_conv = sample_conversation("c-model-leaf", "model-a");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: updated_conv,
        messages: state
            .active_chat
            .messages
            .iter()
            .map(|m| m.message.clone())
            .collect(),
    });
    assert_eq!(
        state.active_chat.system_prompt_draft,
        "Unsaved draft prompt"
    );
}

#[test]
fn regenerate_and_continue_clear_jump_pill_and_models_listed_preserves_streaming_selection() {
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
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-minor", "gemma-4"),
        messages: vec![make_msg(
            "a1",
            "c-minor",
            None,
            MessageRole::Assistant,
            "Stopped text",
            None,
            MessageStatus::Stopped,
        )],
    });

    // 1. Regenerate & Continue must both re-attach sticky scroll and hide Jump-to-latest.
    state.active_chat.sticky_scroll = false;
    state.active_chat.jump_to_bottom_visible = true;
    let mut cmds = Vec::new();
    state.request_regenerate(MessageId::new("a1"), &mut cmds);
    assert!(state.active_chat.sticky_scroll);
    assert!(!state.active_chat.jump_to_bottom_visible);

    state.active_chat.sticky_scroll = false;
    state.active_chat.jump_to_bottom_visible = true;
    state.request_continue(MessageId::new("a1"), &mut cmds);
    assert!(state.active_chat.sticky_scroll);
    assert!(!state.active_chat.jump_to_bottom_visible);

    // 2. While an M3 conversation is actively streaming, ModelsListed must not clear selected_model.
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: ConversationId::new("c-minor"),
        message_id: MessageId::new("a1"),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("gemma-4"),
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: Vec::new(),
    });
    assert_eq!(
        state.selected_model,
        Some((ProviderId::new("lemonade-local"), ModelId::new("gemma-4")))
    );
}

#[test]
fn escape_closes_inline_rename_and_params_drawer_before_cancelling_stream() {
    let ctx = Context::default();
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
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: sample_conversation("c-esc", "gemma-4"),
        messages: vec![make_msg(
            "a1",
            "c-esc",
            None,
            MessageRole::Assistant,
            "Streaming…",
            None,
            MessageStatus::Streaming,
        )],
    });
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: ConversationId::new("c-esc"),
        message_id: MessageId::new("a1"),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("gemma-4"),
    });
    state.active_chat.renaming_title = Some("Draft Title".into());
    state.active_chat.params_drawer_open = true;

    let esc_event = || {
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]
    };

    // 1st Escape closes inline title rename without cancelling stream or closing drawer.
    let (_, cmds1) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        esc_event(),
    );
    assert!(
        cmds1.is_empty(),
        "1st Esc must not cancel stream: {cmds1:?}"
    );
    assert!(state.active_chat.renaming_title.is_none());
    assert!(state.active_chat.params_drawer_open);

    // 2nd Escape closes Params drawer without cancelling stream.
    let (_, cmds2) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        esc_event(),
    );
    assert!(
        cmds2.is_empty(),
        "2nd Esc must not cancel stream: {cmds2:?}"
    );
    assert!(!state.active_chat.params_drawer_open);

    // 3rd Escape now cancels the active stream.
    let (_, cmds3) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(900.0, 640.0),
        esc_event(),
    );
    assert!(matches!(
        cmds3.as_slice(),
        [AppCommand::CancelGeneration { conversation_id }] if conversation_id.as_str() == "c-esc"
    ));
}

#[test]
fn assistant_stopped_badge_keeps_horizontal_spacing_from_model_header() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let conv = sample_conversation("c-stopped", "Gemma-4-E4B-it-GGUF");
    let mut assistant = make_msg(
        "a1",
        "c-stopped",
        None,
        MessageRole::Assistant,
        "Partial answer before stop.",
        None,
        MessageStatus::Stopped,
    );
    assistant.model_id = Some(ModelId::new("Gemma-4-E4B-it-GGUF"));
    state.settings.advanced_mode = true;
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: conv,
        messages: vec![assistant],
    });

    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1100.0, 720.0),
        Vec::new(),
    );

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(text) => {
                out.push((
                    text.galley.job.text.clone(),
                    Rect::from_min_size(text.pos, text.galley.size()),
                ));
            }
            egui::Shape::Vec(inner) => {
                for s in inner {
                    collect_text(s, out);
                }
            }
            _ => {}
        }
    }

    let mut texts = Vec::new();
    for clipped in &out.shapes {
        collect_text(&clipped.shape, &mut texts);
    }

    let (_, header_rect) = texts
        .iter()
        .find(|(text, _)| text == "Assistant · Gemma-4-E4B-it-GGUF")
        .expect("assistant model header is painted");
    let (_, stopped_rect) = texts
        .iter()
        .find(|(text, _)| text == "Stopped")
        .expect("Stopped tag is painted");
    assert!(
        stopped_rect.left() - header_rect.right() >= 6.0,
        "Stopped badge collided with assistant header: header={header_rect:?}, stopped={stopped_rect:?}"
    );
}
