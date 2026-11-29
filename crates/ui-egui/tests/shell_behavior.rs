use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationSummary, MessageId, ThemePreference,
};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDelta};
use kestrel_ui::app::{UiLaunchInfo, render_shell};
use kestrel_ui::repaint::EguiRepaintSignal;
use kestrel_ui::state::{ActiveView, SettingsTab, UiViewState};
use kestrel_ui::theme::{MAX_FONT_SCALE, MIN_FONT_SCALE, ThemeTokens, apply_theme, contrast_ratio};

fn test_launch_info() -> (UiLaunchInfo, Arc<Mutex<Vec<PathBuf>>>) {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let opened_clone = Arc::clone(&opened);
    let info = UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-test-data"),
        config_path: PathBuf::from("/tmp/kestrel-test-data/settings.toml"),
        measure_startup_origin: None,
        on_open_folder: Box::new(move |path| {
            opened_clone.lock().unwrap().push(path.to_path_buf());
        }),
    };
    (info, opened)
}

fn sample_conversation(id: &str, title: &str) -> ConversationSummary {
    ConversationSummary {
        id: ConversationId::new(id),
        title: title.to_owned(),
        provider_id: None,
        model_id: None,
        active_leaf_message_id: None,
        archived: false,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    }
}

fn key_shortcut_input(key: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }],
        focused: true,
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 800.0),
        )),
        ..Default::default()
    }
}

fn collect_accesskit_labels(output: &egui::FullOutput) -> Vec<String> {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return Vec::new();
    };
    update
        .nodes
        .iter()
        .filter_map(|(_, node)| node.label().map(str::to_owned))
        .collect()
}

fn find_accesskit_bounds(output: &egui::FullOutput, label: &str) -> Option<egui::accesskit::Rect> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        if node.label() == Some(label) {
            node.bounds()
        } else {
            None
        }
    })
}

fn has_accesskit_role(output: &egui::FullOutput, role: egui::Role) -> bool {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return false;
    };
    update.nodes.iter().any(|(_, node)| node.role() == role)
}

#[test]
fn idle_frame_does_not_request_continuous_repaint() {
    let ctx = egui::Context::default();
    let mut state = UiViewState::default();
    let (info, _opened) = test_launch_info();

    // Warm up initial layout passes on Home view.
    for _ in 0..3 {
        let mut emitted = Vec::new();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            render_shell(ui, &mut state, &info, &mut |cmd| emitted.push(cmd));
        });
        output.drop_without_applying_deltas();
        assert!(
            emitted.is_empty(),
            "idle render must not emit commands, got {emitted:?}"
        );
    }

    let output = ctx.run_ui(egui::RawInput::default(), |ui| {
        render_shell(ui, &mut state, &info, &mut |_| {});
    });
    output.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "idle Home frame requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Verify Settings -> General and Settings -> Appearance also settle to 0 idle repaints.
    for tab in [SettingsTab::General, SettingsTab::Appearance] {
        state.open_settings(tab);
        for _ in 0..3 {
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                render_shell(ui, &mut state, &info, &mut |_| {});
            });
            output.drop_without_applying_deltas();
        }
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        });
        output.drop_without_applying_deltas();
        assert!(
            !ctx.has_requested_repaint(),
            "idle Settings({tab:?}) frame requested continuous repaint: {:?}",
            ctx.repaint_causes()
        );
    }
}

#[test]
fn folding_control_events_updates_settings_and_sidebar_state() {
    let mut state = UiViewState::default();
    assert!(!state.initial_state_loaded);
    assert!(!state.settings.sidebar_collapsed);
    assert_eq!(state.settings.theme, ThemePreference::System);

    let loaded_settings = AppSettings {
        schema_version: AppSettings::CURRENT_SCHEMA_VERSION,
        theme: ThemePreference::Light,
        font_scale: 1.25,
        sidebar_collapsed: true,
        ..AppSettings::default()
    };
    let conversations = vec![
        sample_conversation("conv-1", "First thread"),
        sample_conversation("conv-2", "Second thread"),
    ];

    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: ConversationId::new("conv-1"),
            message_id: MessageId::new("msg-1"),
            content_append: "partial".into(),
            reasoning_append: String::new(),
        }],
        vec![ControlEvent::InitialStateLoaded {
            settings: loaded_settings.clone(),
            conversations: conversations.clone(),
            providers: Vec::new(),
        }],
    );

    assert!(state.initial_state_loaded);
    assert_eq!(state.settings, loaded_settings);
    assert_eq!(state.conversations, conversations);

    let updated_settings = AppSettings {
        schema_version: AppSettings::CURRENT_SCHEMA_VERSION,
        theme: ThemePreference::Dark,
        font_scale: 1.0,
        sidebar_collapsed: false,
        ..AppSettings::default()
    };
    state.apply_control_event(ControlEvent::SettingsUpdated(updated_settings.clone()));
    assert_eq!(state.settings, updated_settings);

    state.apply_control_event(ControlEvent::ErrorBanner("disk write failed".into()));
    assert_eq!(state.error_banner.as_deref(), Some("disk write failed"));
    state.dismiss_error_banner();
    assert!(state.error_banner.is_none());

    state.apply_control_event(ControlEvent::ShutdownComplete);
    assert!(state.shutdown_complete);
}

#[test]
fn ui_actions_emit_commands_without_direct_io() {
    let mut state = UiViewState::default();

    let cmd = state.toggle_sidebar();
    match cmd {
        AppCommand::UpdateSettings(next) => assert!(next.sidebar_collapsed),
        other => panic!("expected UpdateSettings, got {other:?}"),
    }

    let theme_cmd = state.set_theme(ThemePreference::Light);
    assert_eq!(
        theme_cmd,
        Some(AppCommand::UpdateSettings(AppSettings {
            theme: ThemePreference::Light,
            sidebar_collapsed: true,
            ..AppSettings::default()
        }))
    );
    assert_eq!(state.set_theme(ThemePreference::Light), None);

    let scale_cmd = state.set_font_scale(2.5);
    match scale_cmd {
        Some(AppCommand::UpdateSettings(next)) => {
            assert!((next.font_scale - MAX_FONT_SCALE).abs() < f32::EPSILON);
        }
        other => panic!("expected clamped UpdateSettings, got {other:?}"),
    }
    let min_scale_cmd = state.set_font_scale(0.1);
    match min_scale_cmd {
        Some(AppCommand::UpdateSettings(next)) => {
            assert!((next.font_scale - MIN_FONT_SCALE).abs() < f32::EPSILON);
        }
        other => panic!("expected clamped UpdateSettings, got {other:?}"),
    }

    state.request_reset_settings();
    assert!(state.confirm_reset_open);
    state.cancel_reset_settings();
    assert!(!state.confirm_reset_open);

    state.request_reset_settings();
    assert!(state.confirm_reset_open);
    let reset_cmd = state.confirm_reset_settings();
    assert!(!state.confirm_reset_open);
    assert_eq!(reset_cmd, AppCommand::ResetSettings);

    // Trigger Open Data Folder callback through UiLaunchInfo without spawning any OS process.
    let (info, opened) = test_launch_info();
    (info.on_open_folder)(&info.data_dir);
    assert_eq!(opened.lock().unwrap().as_slice(), &[info.data_dir]);
}

#[test]
fn keyboard_shortcuts_toggle_sidebar_and_open_settings() {
    let ctx = egui::Context::default();
    let mut state = UiViewState::default();
    let (info, _opened) = test_launch_info();
    let mut emitted = Vec::new();

    // Ctrl+B / Cmd+B toggles sidebar and emits UpdateSettings.
    let output = ctx.run_ui(
        key_shortcut_input(egui::Key::B, egui::Modifiers::COMMAND),
        |ui| {
            render_shell(ui, &mut state, &info, &mut |cmd| emitted.push(cmd));
        },
    );
    output.drop_without_applying_deltas();
    assert!(state.settings.sidebar_collapsed);
    assert!(matches!(
        emitted.as_slice(),
        [AppCommand::UpdateSettings(s)] if s.sidebar_collapsed
    ));

    // Ctrl+, / Cmd+, opens Settings.
    emitted.clear();
    let output = ctx.run_ui(
        key_shortcut_input(egui::Key::Comma, egui::Modifiers::COMMAND),
        |ui| {
            render_shell(ui, &mut state, &info, &mut |cmd| emitted.push(cmd));
        },
    );
    output.drop_without_applying_deltas();
    assert_eq!(
        state.active_view,
        ActiveView::Settings(SettingsTab::General)
    );
    assert!(emitted.is_empty());

    // Esc closes the reset confirmation modal without emitting ResetSettings.
    state.request_reset_settings();
    assert!(state.confirm_reset_open);
    let output = ctx.run_ui(
        key_shortcut_input(egui::Key::Escape, egui::Modifiers::NONE),
        |ui| {
            render_shell(ui, &mut state, &info, &mut |cmd| emitted.push(cmd));
        },
    );
    output.drop_without_applying_deltas();
    assert!(!state.confirm_reset_open);
    assert!(emitted.is_empty());
}

#[test]
fn accesskit_tree_exposes_semantic_labels_for_interactive_controls() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let (info, _opened) = test_launch_info();

    let home_output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        },
        |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        },
    );
    let home_labels = collect_accesskit_labels(&home_output);
    home_output.drop_without_applying_deltas();
    assert!(
        home_labels.iter().any(|l| l.contains("sidebar")),
        "missing sidebar toggle AccessKit label in {home_labels:?}"
    );
    assert!(
        home_labels.iter().any(|l| l.contains("Home")),
        "missing Home nav AccessKit label in {home_labels:?}"
    );
    assert!(
        home_labels.iter().any(|l| l.contains("Settings")),
        "missing Settings nav AccessKit label in {home_labels:?}"
    );

    state.open_settings(SettingsTab::General);
    let general_output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        },
        |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        },
    );
    let general_labels = collect_accesskit_labels(&general_output);
    general_output.drop_without_applying_deltas();
    assert!(
        general_labels
            .iter()
            .any(|l| l.contains("Open Data Folder")),
        "missing Open Data Folder AccessKit label in {general_labels:?}"
    );
    assert!(
        general_labels.iter().any(|l| l.contains("Reset Settings")),
        "missing Reset Settings AccessKit label in {general_labels:?}"
    );

    state.open_settings(SettingsTab::Appearance);
    let appearance_output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        },
        |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        },
    );
    let appearance_labels = collect_accesskit_labels(&appearance_output);
    appearance_output.drop_without_applying_deltas();
    assert!(
        appearance_labels.iter().any(|l| l.contains("Font Scale")),
        "missing Font Scale AccessKit label in {appearance_labels:?}"
    );
    assert!(
        appearance_labels.iter().any(|l| l.contains("Dark")),
        "missing Dark theme AccessKit label in {appearance_labels:?}"
    );
}

#[test]
fn repaint_signal_wakes_egui_context() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ctx = egui::Context::default();
    let callback_count = Arc::new(AtomicUsize::new(0));
    let callback_clone = Arc::clone(&callback_count);
    ctx.set_request_repaint_callback(move |_info| {
        callback_clone.fetch_add(1, Ordering::SeqCst);
    });

    for _ in 0..3 {
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .drop_without_applying_deltas();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "context still had pending repaint after warmup: {:?}",
        ctx.repaint_causes()
    );
    let before_count = callback_count.load(Ordering::SeqCst);

    let signal = EguiRepaintSignal::new(ctx.clone());
    signal.request_repaint();
    assert!(ctx.has_requested_repaint());
    assert!(callback_count.load(Ordering::SeqCst) > before_count);
}

#[test]
fn collapsed_sidebar_error_banner_and_reset_modal_render_cleanly_without_idle_repaints() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings {
            sidebar_collapsed: true,
            ..AppSettings::default()
        },
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ErrorBanner("transient error".into()));
    state.request_reset_settings();
    let (info, _opened) = test_launch_info();

    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 800.0),
        )),
        ..Default::default()
    };

    for _ in 0..3 {
        let output = ctx.run_ui(input(), |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        });
        output.drop_without_applying_deltas();
    }

    let output = ctx.run_ui(input(), |ui| {
        render_shell(ui, &mut state, &info, &mut |_| {});
    });
    let labels = collect_accesskit_labels(&output);
    output.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "modal + collapsed sidebar + banner requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
    assert!(labels.iter().any(|l| l == "Expand sidebar"));
    assert!(labels.iter().any(|l| l == "Dismiss error banner"));
    assert!(labels.iter().any(|l| l == "Cancel Reset Settings"));
    assert!(labels.iter().any(|l| l == "Confirm Reset Settings"));
}

#[test]
fn viewport_resize_records_pending_window_size_for_exit_persistence() {
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });

    // Initial viewport observation establishes baseline without marking dirty.
    state.observe_viewport_size([1200.0, 800.0]);
    assert_eq!(state.take_pending_window_size_command(), None);

    // Interactive resize marks pending update.
    state.observe_viewport_size([1360.0, 860.0]);
    let cmd = state.take_pending_window_size_command();
    assert_eq!(
        cmd,
        Some(AppCommand::UpdateSettings(AppSettings {
            window_size: [1360.0, 860.0],
            ..AppSettings::default()
        }))
    );
    // Consumed once.
    assert_eq!(state.take_pending_window_size_command(), None);

    // Confirming ResetSettings clears any un-flushed resize so reset isn't overwritten.
    state.observe_viewport_size([1440.0, 900.0]);
    assert_eq!(state.confirm_reset_settings(), AppCommand::ResetSettings);
    assert_eq!(state.take_pending_window_size_command(), None);
}

#[test]
fn theme_tokens_meet_wcag_aa_contrast_and_apply_idempotently() {
    for tokens in [ThemeTokens::dark(), ThemeTokens::light()] {
        for bg in [tokens.bg_canvas, tokens.bg_sidebar, tokens.bg_elevated] {
            let primary_ratio = contrast_ratio(tokens.text_primary, bg);
            assert!(
                primary_ratio >= 4.5,
                "text_primary contrast {primary_ratio:.2} < 4.5 against {bg:?}"
            );
            let secondary_ratio = contrast_ratio(tokens.text_secondary, bg);
            assert!(
                secondary_ratio >= 4.5,
                "text_secondary contrast {secondary_ratio:.2} < 4.5 against {bg:?}"
            );
        }

        let accent_btn_ratio = contrast_ratio(tokens.accent_text, tokens.accent_primary);
        assert!(
            accent_btn_ratio >= 4.5,
            "accent button text contrast {accent_btn_ratio:.2} < 4.5"
        );
        let ok_ratio = contrast_ratio(tokens.status_ok, tokens.bg_elevated);
        assert!(ok_ratio >= 4.5, "status_ok contrast {ok_ratio:.2} < 4.5");
        let warn_ratio = contrast_ratio(tokens.status_warn, tokens.bg_elevated);
        assert!(
            warn_ratio >= 4.5,
            "status_warn contrast {warn_ratio:.2} < 4.5"
        );
        let err_ratio = contrast_ratio(tokens.status_error, tokens.bg_elevated);
        assert!(
            err_ratio >= 4.5,
            "status_error contrast {err_ratio:.2} < 4.5"
        );
    }

    let ctx = egui::Context::default();
    let settings = AppSettings {
        theme: ThemePreference::Light,
        font_scale: 1.15,
        ..AppSettings::default()
    };

    // Apply theme and font_scale without mutating egui zoom_factor.
    for _ in 0..3 {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            apply_theme(ui.ctx(), &settings);
        })
        .drop_without_applying_deltas();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "idempotent apply_theme triggered unexpected repaint: {:?}",
        ctx.repaint_causes()
    );
    assert_eq!(ctx.theme(), egui::Theme::Light);
    assert!((ctx.zoom_factor() - 1.0).abs() < 1e-4);
    assert!(ctx.options(|o| !o.zoom_with_keyboard));
    let body_size = ctx
        .global_style()
        .text_styles
        .get(&egui::TextStyle::Body)
        .expect("Body text style present")
        .size;
    assert!((body_size - 14.0 * 1.15).abs() < 1e-4);
}

#[test]
fn font_scale_changes_preserve_window_size_and_keep_idle_repaints_zero() {
    let ctx = egui::Context::default();
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    let (info, _opened) = test_launch_info();

    let fixed_input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 800.0),
        )),
        focused: true,
        ..Default::default()
    };

    for _ in 0..3 {
        ctx.run_ui(fixed_input(), |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        })
        .drop_without_applying_deltas();
    }

    // Transition font_scale from 1.0 to 1.40 on the same 1200x800 OS viewport.
    let mut scaled_settings = state.settings.clone();
    scaled_settings.font_scale = 1.40;
    state.apply_control_event(ControlEvent::SettingsUpdated(scaled_settings));

    for _ in 0..3 {
        ctx.run_ui(fixed_input(), |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        })
        .drop_without_applying_deltas();
    }

    assert!(
        (ctx.zoom_factor() - 1.0).abs() < 1e-4,
        "font_scale must not change zoom_factor, got {}",
        ctx.zoom_factor()
    );
    assert_eq!(state.take_pending_window_size_command(), None);
    assert_eq!(state.settings.window_size, [1200.0, 800.0]);
    assert!(
        !ctx.has_requested_repaint(),
        "idle frame after font_scale=1.40 requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Pressing Ctrl++ must not zoom egui or distort viewport coordinates.
    ctx.run_ui(
        key_shortcut_input(egui::Key::Plus, egui::Modifiers::COMMAND),
        |ui| {
            render_shell(ui, &mut state, &info, &mut |_| {});
        },
    )
    .drop_without_applying_deltas();
    assert!((ctx.zoom_factor() - 1.0).abs() < 1e-4);
    assert_eq!(state.take_pending_window_size_command(), None);
}

fn compact_raw_input(time: f64, events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(320.0, 240.0),
        )),
        time: Some(time),
        focused: true,
        events,
        ..Default::default()
    }
}

fn settle_compact_frames(
    ctx: &egui::Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    time_secs: &mut f64,
    frames: usize,
) -> egui::FullOutput {
    for _ in 0..frames.saturating_sub(1) {
        *time_secs += 0.25;
        ctx.run_ui(compact_raw_input(*time_secs, Vec::new()), |ui| {
            render_shell(ui, state, info, &mut |_| {});
        })
        .drop_without_applying_deltas();
    }
    *time_secs += 0.25;
    ctx.run_ui(compact_raw_input(*time_secs, Vec::new()), |ui| {
        render_shell(ui, state, info, &mut |_| {});
    })
}

fn scroll_compact_workspace_and_settle(
    ctx: &egui::Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    time_secs: &mut f64,
) -> egui::FullOutput {
    *time_secs += 0.05;
    ctx.run_ui(
        compact_raw_input(
            *time_secs,
            vec![egui::Event::PointerMoved(egui::pos2(160.0, 120.0))],
        ),
        |ui| {
            render_shell(ui, state, info, &mut |_| {});
        },
    )
    .drop_without_applying_deltas();

    *time_secs += 0.05;
    ctx.run_ui(
        compact_raw_input(
            *time_secs,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -600.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            }],
        ),
        |ui| {
            render_shell(ui, state, info, &mut |_| {});
        },
    )
    .drop_without_applying_deltas();

    settle_compact_frames(ctx, state, info, time_secs, 9)
}

#[test]
fn compact_viewport_with_large_font_scale_scrolls_vertically_without_idle_repaints() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings {
            font_scale: 1.40,
            sidebar_collapsed: true,
            window_size: [320.0, 240.0],
            ..AppSettings::default()
        },
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    let (info, _opened) = test_launch_info();

    let mut time_secs = 0.0_f64;

    // Warm up Home view at 320x240 with 1.40x font scale and verify 0 idle repaints.
    let home_settled = settle_compact_frames(&ctx, &mut state, &info, &mut time_secs, 5);
    assert!(
        has_accesskit_role(&home_settled, egui::Role::ScrollBar),
        "Home view at 320x240 @ 1.40x should expose a vertical ScrollBar"
    );
    let home_btn_before = find_accesskit_bounds(&home_settled, "Open Settings from Home")
        .expect("Open Settings from Home AccessKit bounds should exist");
    home_settled.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "compact Home frame requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
    assert!(
        home_btn_before.y1 > 240.0,
        "expected Open Settings button to extend past 240px before scrolling, got {home_btn_before:?}"
    );

    let home_scrolled =
        scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs);
    let home_btn_after = find_accesskit_bounds(&home_scrolled, "Open Settings from Home")
        .expect("Open Settings from Home AccessKit bounds should exist after scroll");
    home_scrolled.drop_without_applying_deltas();
    assert!(
        home_btn_after.y1 <= 240.0 && home_btn_after.y0 >= 0.0,
        "expected Open Settings button to scroll into [0, 240] viewport, got {home_btn_after:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "compact Home frame after scroll requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Verify Settings -> General and Settings -> Appearance also scroll cleanly and stay at 0 idle repaints.
    for (tab, target_label) in [
        (SettingsTab::General, "Reset Settings"),
        (SettingsTab::Appearance, "Reset Font Scale"),
    ] {
        state.open_settings(tab);
        settle_compact_frames(&ctx, &mut state, &info, &mut time_secs, 4)
            .drop_without_applying_deltas();

        let settled = scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs);
        assert!(
            has_accesskit_role(&settled, egui::Role::ScrollBar),
            "Settings({tab:?}) at 320x240 @ 1.40x should expose a vertical ScrollBar"
        );
        let target_bounds = find_accesskit_bounds(&settled, target_label)
            .unwrap_or_else(|| panic!("missing {target_label} bounds on Settings({tab:?})"));
        settled.drop_without_applying_deltas();
        assert!(
            target_bounds.y1 <= 240.0 && target_bounds.y0 >= 0.0,
            "expected {target_label} to scroll into [0, 240] viewport, got {target_bounds:?}"
        );
        assert!(
            target_bounds.x1 <= 320.0 && target_bounds.x0 >= 0.0,
            "expected {target_label} to fit horizontally inside 320px viewport, got {target_bounds:?}"
        );
        assert!(
            !ctx.has_requested_repaint(),
            "compact Settings({tab:?}) frame requested continuous repaint: {:?}",
            ctx.repaint_causes()
        );
    }
}
