use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    ConversationId, ConversationRecord, Message, MessageBranchInfo, MessageId, MessageRole,
    MessageStatus, ModelCapabilities, ModelId, ModelInfo, ProviderConfig, ProviderId, ProviderKind,
    SamplingParams, SearchHit,
};
use kestrel_core::events::{AppCommand, ControlEvent, StreamDelta};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{SettingsTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m6-ui"),
        config_path: PathBuf::from("/tmp/kestrel-m6-ui/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: true,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn provider_with_model() -> (ProviderConfig, ModelInfo) {
    let pid = ProviderId::new("lemonade-local");
    let cfg = ProviderConfig {
        id: pid.clone(),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade (Local)".into(),
        base_url: "http://127.0.0.1:13305".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };
    let model = ModelInfo {
        id: ModelId::new("Gemma-4-E4B"),
        provider_id: pid,
        display_name: "Gemma-4-E4B".into(),
        recipe: None,
        backend: None,
        size_bytes: None,
        downloaded: true,
        loaded: true,
        labels: Vec::new(),
        capabilities: ModelCapabilities {
            context_length: Some(8192),
            ..ModelCapabilities::default()
        },
    };
    (cfg, model)
}

#[expect(clippy::too_many_arguments)]
fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
    time_secs: f64,
    events: Vec<Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let rect = Rect::from_min_size(pos2(0.0, 0.0), size);
    let mut raw = RawInput {
        time: Some(time_secs),
        screen_rect: Some(rect),
        events,
        ..Default::default()
    };
    raw.viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .inner_rect = Some(rect);

    let mut commands = Vec::new();
    let mut out = ctx.run_ui(raw, |ui| {
        render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| commands.push(cmd));
    });
    out.textures_delta.clear();
    (out, commands)
}

fn key_event(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn find_label_center(out: &egui::FullOutput, target: &str) -> Option<egui::Pos2> {
    out.platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find_map(|(_, n)| {
            if n.label() == Some(target) {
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

fn collect_labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output
        .accesskit_update
        .as_ref()
        .map(|u| {
            u.nodes
                .iter()
                .filter_map(|(_, n)| n.label().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[expect(clippy::too_many_arguments)]
fn click_label(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
    t: &mut f64,
    label: &str,
) -> Vec<AppCommand> {
    let (out, _) = run_frame(ctx, state, info, cache, ime, size, *t, Vec::new());
    let center = find_label_center(&out, label)
        .unwrap_or_else(|| panic!("missing AccessKit label '{label}'"));
    *t += 0.02;
    let (_, c1) = run_frame(
        ctx,
        state,
        info,
        cache,
        ime,
        size,
        *t,
        vec![
            Event::PointerMoved(center),
            Event::PointerButton {
                pos: center,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    *t += 0.02;
    let (_, mut c2) = run_frame(
        ctx,
        state,
        info,
        cache,
        ime,
        size,
        *t,
        vec![
            Event::PointerMoved(center),
            Event::PointerButton {
                pos: center,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    let mut cmds = c1;
    cmds.append(&mut c2);
    cmds
}

#[test]
fn virtual_message_list_culls_1000_message_thread_and_settles_with_zero_idle_repaints() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let (cfg, model) = provider_with_model();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![cfg],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model],
    });

    let cid = ConversationId::new("conv-1000");
    let mut messages = Vec::with_capacity(1000);
    let mut prev_id = None;
    for i in 0..1000usize {
        let id = MessageId::new(format!("msg-{i:04}"));
        let role = if i % 2 == 0 {
            MessageRole::User
        } else {
            MessageRole::Assistant
        };
        let content = if i % 2 == 0 {
            format!("Question #{i}: explain Rust lifetimes and virtual scroll.")
        } else {
            format!(
                "Answer #{i} with **Markdown**:\n\n```rust\nfn step_{i}(n: usize) -> usize {{ n + 1 }}\n```"
            )
        };
        messages.push(Message {
            id: id.clone(),
            conversation_id: cid.clone(),
            parent_id: prev_id,
            role,
            content,
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("Gemma-4-E4B")),
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: i as i64,
            completed_at: Some(i as i64),
        });
        prev_id = Some(id);
    }

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: cid,
            title: "1000 Messages".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("Gemma-4-E4B")),
            assistant_id: None,
            active_leaf_message_id: prev_id,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1000,
        },
        messages,
    });

    let size = Vec2::new(1200.0, 800.0);
    let mut t = 0.0;
    for _ in 0..8 {
        t += 0.1;
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            size,
            t,
            Vec::new(),
        );
    }

    assert_eq!(cache.virtual_list.last_total_count(), 1000);
    assert!(
        cache.virtual_list.last_rendered_count() <= 25,
        "virtual list must cull 1,000-message thread to <= 25 visible rows, rendered {}",
        cache.virtual_list.last_rendered_count()
    );
    assert!(
        !ctx.has_requested_repaint(),
        "settled 1,000-message virtual list must have zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    // Scroll upward with wheel input; sticky scroll detaches and rendered slice stays bounded.
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![
            Event::PointerMoved(pos2(600.0, 400.0)),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, 800.0),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            },
        ],
    );
    for _ in 0..10 {
        t += 0.15;
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            size,
            t,
            Vec::new(),
        );
    }
    assert!(!state.active_chat.sticky_scroll);
    assert!(state.active_chat.jump_to_bottom_visible);
    assert!(cache.virtual_list.last_rendered_count() <= 25);
    assert!(
        !ctx.has_requested_repaint(),
        "post-scroll 1,000-msg virtual list requested repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn quick_search_ctrl_k_debounces_fts5_navigates_keyboard_and_closes_on_escape() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let size = Vec2::new(1100.0, 760.0);
    let mut t = 1.0;

    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );

    // Open Quick Search via Ctrl+K.
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::K, Modifiers::COMMAND)],
    );
    assert!(state.quick_search.open);

    // Render one frame so search input receives focus, then type "vulkan".
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );
    t += 0.05;
    let (_, cmds_immediate) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![Event::Text("vulkan".into())],
    );
    assert!(
        cmds_immediate.is_empty(),
        "query should wait for 120ms debounce before querying SQLite"
    );

    // Advance 150ms -> debounced SearchConversations fires.
    t += 0.15;
    let (_, cmds_debounced) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );
    let req_id = match cmds_debounced.as_slice() {
        [
            AppCommand::SearchConversations {
                request_id, query, ..
            },
        ] => {
            assert_eq!(query, "vulkan");
            *request_id
        }
        other => panic!("expected SearchConversations after debounce, got {other:?}"),
    };

    // Fold FTS5 hits, select hit 1 with ArrowDown, press Enter -> LoadConversation + closes modal.
    let cid1 = ConversationId::new("conv-v1");
    let cid2 = ConversationId::new("conv-v2");
    state.apply_control_event(ControlEvent::SearchResults {
        request_id: req_id,
        query: "vulkan".into(),
        hits: vec![
            SearchHit {
                conversation_id: cid1,
                message_id: None,
                title: "Vulkan Intro".into(),
                snippet: "Vulkan intro snippet".into(),
            },
            SearchHit {
                conversation_id: cid2.clone(),
                message_id: None,
                title: "Vulkan RDNA3 Tuning".into(),
                snippet: "ROCm vs Vulkan benchmark".into(),
            },
        ],
    });

    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::ArrowDown, Modifiers::NONE)],
    );
    assert_eq!(state.quick_search.selected_index, 1);

    t += 0.05;
    let (_, enter_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::Enter, Modifiers::NONE)],
    );
    assert!(!state.quick_search.open);
    assert!(matches!(
        enter_cmds.as_slice(),
        [AppCommand::LoadConversation { conversation_id }] if conversation_id == &cid2
    ));

    // Re-open with Ctrl+K and close with Esc -> zero idle repaints afterward.
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::K, Modifiers::COMMAND)],
    );
    assert!(state.quick_search.open);
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::Escape, Modifiers::NONE)],
    );
    assert!(!state.quick_search.open);
    for _ in 0..3 {
        t += 0.1;
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            size,
            t,
            Vec::new(),
        );
    }
    assert!(!ctx.has_requested_repaint());
}

#[test]
fn message_branch_switcher_displays_version_counter_and_dispatches_switch_branch() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let (cfg, model) = provider_with_model();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![cfg],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model],
    });

    let cid = ConversationId::new("conv-branch-ui");
    let u1 = MessageId::new("u1");
    let a1 = MessageId::new("a1");
    let a2 = MessageId::new("a2");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: cid.clone(),
            title: "Branch UI".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("Gemma-4-E4B")),
            assistant_id: None,
            active_leaf_message_id: Some(a2.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 3,
        },
        messages: vec![
            Message {
                id: u1.clone(),
                conversation_id: cid.clone(),
                parent_id: None,
                role: MessageRole::User,
                content: "Hello".into(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: None,
                model_id: None,
                error_code: None,
                error_message: None,
                usage: None,
                metadata: Default::default(),
                created_at: 1,
                completed_at: Some(1),
            },
            Message {
                id: a2.clone(),
                conversation_id: cid.clone(),
                parent_id: Some(u1),
                role: MessageRole::Assistant,
                content: "Second answer version".into(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: Some(ProviderId::new("lemonade-local")),
                model_id: Some(ModelId::new("Gemma-4-E4B")),
                error_code: None,
                error_message: None,
                usage: None,
                metadata: Default::default(),
                created_at: 3,
                completed_at: Some(3),
            },
        ],
    });

    let mut siblings = BTreeMap::new();
    siblings.insert(
        a2.clone(),
        MessageBranchInfo {
            sibling_ids: vec![a1.clone(), a2.clone()],
            active_index: 1,
        },
    );
    state.apply_control_event(ControlEvent::ConversationBranchInfo {
        conversation_id: cid.clone(),
        branch_siblings: siblings,
    });

    let size = Vec2::new(1100.0, 760.0);
    let mut t = 0.0;
    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );
    let labels = collect_labels(&out);
    assert!(
        labels
            .iter()
            .any(|l| l == "Previous version for message a2")
            && labels.iter().any(|l| l == "Next version for message a2"),
        "expected branch switcher controls for message a2, labels={labels:?}"
    );
    assert!(
        out.shapes.iter().any(|clipped| {
            let mut stack = vec![&clipped.shape];
            while let Some(shape) = stack.pop() {
                match shape {
                    egui::Shape::Text(text) if text.galley.text().contains("2 / 2") => {
                        return true;
                    }
                    egui::Shape::Vec(children) => stack.extend(children.iter()),
                    _ => {}
                }
            }
            false
        }),
        "expected rendered version counter '2 / 2'"
    );

    t += 0.05;
    let cmds = click_label(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        &mut t,
        "Previous version for message a2",
    );
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::SwitchMessageBranch { conversation_id, target_message_id }]
            if conversation_id == &cid && target_message_id == &a1
    ));
}

#[test]
fn temporary_chat_shortcut_ordering_zero_sqlite_commands_and_stream_isolation() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let (cfg, model) = provider_with_model();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![cfg],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model],
    });
    state.select_model(
        ProviderId::new("lemonade-local"),
        ModelId::new("Gemma-4-E4B"),
    );

    let size = Vec2::new(1100.0, 760.0);
    let mut t = 0.0;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );

    // Ctrl+Shift+N MUST start a Temporary Chat (not be swallowed by Ctrl+N!).
    t += 0.05;
    let (_, temp_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::N, Modifiers::COMMAND | Modifiers::SHIFT)],
    );
    assert!(state.active_chat.ephemeral);
    assert!(
        temp_cmds.is_empty(),
        "Temporary Chat must emit ZERO SQLite CreateConversation commands: {temp_cmds:?}"
    );

    // Save Params in ephemeral mode -> updates in memory, emits ZERO SQLite UpdateConversationConfig.
    state.active_chat.system_prompt_draft = "Be super concise.".into();
    state.active_chat.temperature_draft = "0.4".into();
    let mut cfg_cmds = Vec::new();
    state.save_conversation_config(&mut cfg_cmds);
    assert!(cfg_cmds.is_empty());
    assert_eq!(
        state
            .active_chat
            .conversation
            .as_ref()
            .unwrap()
            .system_prompt,
        "Be super concise."
    );

    // Submit message -> emits SendEphemeralMessage (never SendMessage) and folds deltas immediately.
    state.active_chat.composer_text = "Temporary question".into();
    let mut send_cmds = Vec::new();
    state.submit_composer(&mut send_cmds);
    let (temp_cid, asst_id) = match send_cmds.as_slice() {
        [
            AppCommand::SendEphemeralMessage {
                conversation_id,
                assistant_message_id,
                system_prompt,
                ..
            },
        ] => {
            assert_eq!(system_prompt, "Be super concise.");
            (conversation_id.clone(), assistant_message_id.clone())
        }
        other => panic!("expected SendEphemeralMessage, got {other:?}"),
    };

    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: temp_cid.clone(),
        message_id: asst_id.clone(),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("Gemma-4-E4B"),
    });
    state.apply_stream_delta(&StreamDelta {
        conversation_id: temp_cid.clone(),
        message_id: asst_id.clone(),
        content_append: "Ephemeral reply!".into(),
        reasoning_append: String::new(),
    });
    assert_eq!(
        state.active_chat.messages[1].message.content,
        "Ephemeral reply!"
    );
    assert!(state.conversations.is_empty());

    // Discarding mid-stream cancels active ephemeral stream and never hijacks quick_stream.
    let mut discard_cmds = Vec::new();
    state.discard_temporary_chat(&mut discard_cmds);
    assert!(matches!(
        discard_cmds.as_slice(),
        [AppCommand::CancelGeneration { conversation_id }] if conversation_id == &temp_cid
    ));
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: temp_cid.clone(),
        message_id: asst_id,
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("Gemma-4-E4B"),
    });
    assert!(
        !state.is_streaming(),
        "discarded ephemeral stream must NEVER hijack quick_stream"
    );
}

#[test]
fn zoom_shortcuts_arrow_up_prompt_recall_shortcuts_tab_and_compact_150_percent_settle() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let (cfg, model) = provider_with_model();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![cfg],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model],
    });
    state.last_submitted_prompt = Some("Previous prompt text".into());

    let size = Vec2::new(1100.0, 760.0);
    let mut t = 0.0;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );

    // Ctrl+= zooms in (+10%), Ctrl+- zooms out, Ctrl+0 resets to 1.00.
    t += 0.05;
    let (_, zoom_in_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::Equals, Modifiers::COMMAND)],
    );
    assert!((state.settings.font_scale - 1.10).abs() < 1e-4);
    assert!(matches!(
        zoom_in_cmds.as_slice(),
        [AppCommand::UpdateSettings(_)]
    ));

    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::Num0, Modifiers::COMMAND)],
    );
    assert!((state.settings.font_scale - 1.00).abs() < 1e-4);

    // ArrowUp on empty focused composer recalls previous prompt.
    state.active_chat.focus_composer_requested = true;
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        Vec::new(),
    );
    t += 0.05;
    let _ = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        size,
        t,
        vec![key_event(Key::ArrowUp, Modifiers::NONE)],
    );
    assert_eq!(state.active_chat.composer_text, "Previous prompt text");

    // Settings -> Shortcuts at 320x240 @ 1.50x zoom settles with zero idle repaints.
    state.settings.font_scale = 1.50;
    state.settings.sidebar_collapsed = true;
    state.open_settings(SettingsTab::Shortcuts);
    let compact = Vec2::new(320.0, 240.0);
    for _ in 0..5 {
        t += 0.1;
        let _ = run_frame(
            &ctx,
            &mut state,
            &info,
            &mut cache,
            &mut ime,
            compact,
            t,
            Vec::new(),
        );
    }
    assert!(
        !ctx.has_requested_repaint(),
        "Settings -> Shortcuts at 320x240 @ 1.50x must have zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn m6_review_fixes_ephemeral_rollback_draft_preservation_and_search_a11y() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();
    let (cfg, model) = provider_with_model();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![cfg],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![model],
    });
    state.select_model(
        ProviderId::new("lemonade-local"),
        ModelId::new("Gemma-4-E4B"),
    );

    // 1. Toggling Temporary on an empty draft preserves composer_text.
    state.active_chat.composer_text = "Draft before toggle".into();
    let mut cmds = Vec::new();
    state.begin_temporary_chat(&mut cmds);
    assert!(state.active_chat.ephemeral);
    assert_eq!(state.active_chat.composer_text, "Draft before toggle");
    state.discard_temporary_chat(&mut cmds);
    assert!(!state.active_chat.ephemeral);
    assert_eq!(state.active_chat.composer_text, "Draft before toggle");

    // 2. Ephemeral prompts never populate last_submitted_prompt, and dispatch rollback unlocks Send.
    state.begin_temporary_chat(&mut cmds);
    cmds.clear();
    state.submit_composer(&mut cmds);
    assert!(
        state.last_submitted_prompt.is_none(),
        "ephemeral prompts must never leak into persisted ArrowUp recall history"
    );
    let (cid, mid) = match cmds.as_slice() {
        [
            AppCommand::SendEphemeralMessage {
                conversation_id,
                assistant_message_id,
                ..
            },
        ] => (conversation_id.clone(), assistant_message_id.clone()),
        other => panic!("expected SendEphemeralMessage, got {other:?}"),
    };
    assert!(state.active_conversation_streaming());
    state.rollback_ephemeral_dispatch(&cid, &mid, "channel full".into());
    assert!(
        !state.active_conversation_streaming(),
        "rollback must unlock Send/Regenerate"
    );
    assert_eq!(
        state.active_chat.messages[1].message.status,
        MessageStatus::Error
    );

    // 3. ConversationDeleted prunes quick_search.hits and ErrorBanner clears quick_search.loading.
    let del_cid = ConversationId::new("conv-to-delete");
    state.quick_search.loading = true;
    state.quick_search.hits.push(SearchHit {
        conversation_id: del_cid.clone(),
        message_id: None,
        title: "Deleted Thread".into(),
        snippet: "snippet".into(),
    });
    state.apply_control_event(ControlEvent::ConversationDeleted {
        conversation_id: del_cid,
    });
    assert!(state.quick_search.hits.is_empty());
    state.apply_control_event(ControlEvent::ErrorBanner("fts error".into()));
    assert!(!state.quick_search.loading);

    // 4. Quick Search modal has zero unlabeled Role::Button nodes (no dead icon Button).
    state.open_quick_search();
    let (out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1100.0, 760.0),
        1.0,
        Vec::new(),
    );
    let unlabeled_buttons: usize = out
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|u| {
            u.nodes
                .iter()
                .filter(|(_, n)| {
                    n.role() == egui::accesskit::Role::Button
                        && n.label().is_none_or(|l| l.trim().is_empty())
                })
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        unlabeled_buttons, 0,
        "Quick Search modal must have zero unlabeled buttons"
    );
}
