use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kestrel_core::domain::{
    AppSettings, BackendId, ConversationId, ConversationSummary, InferenceStats, LoadedModelInfo,
    MessageId, ModelCapabilities, ModelId, ModelInfo, ModelListFilter, ModelLoadState,
    ProviderConfig, ProviderId, ProviderKind, ProviderStatus, RecipeId, SecretRef, ThemePreference,
};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDelta};
use kestrel_ui::app::{UiLaunchInfo, render_shell};
use kestrel_ui::repaint::EguiRepaintSignal;
use kestrel_ui::state::{ActiveView, SettingsTab, UiViewState};
use kestrel_ui::theme::{
    BASE_BODY_FONT_SIZE, MAX_FONT_SCALE, MIN_FONT_SCALE, ThemeTokens, apply_theme, contrast_ratio,
};

fn test_launch_info_with_lemonade(
    lemonade_binary_detected: bool,
) -> (UiLaunchInfo, Arc<Mutex<Vec<PathBuf>>>) {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let opened_clone = Arc::clone(&opened);
    let info = UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-test-data"),
        config_path: PathBuf::from("/tmp/kestrel-test-data/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected,
        on_open_folder: Box::new(move |path| {
            opened_clone.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }),
    };
    (info, opened)
}

fn test_launch_info() -> (UiLaunchInfo, Arc<Mutex<Vec<PathBuf>>>) {
    test_launch_info_with_lemonade(false)
}

fn sample_conversation(id: &str, title: &str) -> ConversationSummary {
    ConversationSummary {
        id: ConversationId::new(id),
        title: title.to_owned(),
        project_id: None,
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
        .flat_map(|(_, node)| {
            node.label()
                .into_iter()
                .chain(node.value())
                .map(str::to_owned)
        })
        .collect()
}

fn find_accesskit_bounds(output: &egui::FullOutput, label: &str) -> Option<egui::accesskit::Rect> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        if node.label() == Some(label) || node.value() == Some(label) {
            node.bounds()
        } else {
            None
        }
    })
}

fn find_accesskit_bounds_containing(
    output: &egui::FullOutput,
    needle: &str,
) -> Option<egui::accesskit::Rect> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        let matches_label = node.label().is_some_and(|l| l.contains(needle));
        let matches_value = node.value().is_some_and(|v| v.contains(needle));
        if matches_label || matches_value {
            node.bounds()
        } else {
            None
        }
    })
}

fn collect_accesskit_button_labels(output: &egui::FullOutput) -> Vec<String> {
    let Some(update) = output.platform_output.accesskit_update.as_ref() else {
        return Vec::new();
    };
    update
        .nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::Role::Button)
        .filter_map(|(_, node)| node.label().map(str::to_owned))
        .collect()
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
    state.settings.advanced_mode = true;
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
    (info.on_open_folder)(&info.data_dir).unwrap();
    assert_eq!(opened.lock().unwrap().as_slice(), &[info.data_dir]);
}

#[test]
fn keyboard_shortcuts_toggle_sidebar_and_open_settings() {
    let ctx = egui::Context::default();
    let mut state = UiViewState::default();
    state.settings.advanced_mode = true;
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
    state.settings.advanced_mode = true;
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
    let home_button_labels = collect_accesskit_button_labels(&home_output);
    home_output.drop_without_applying_deltas();
    let unique_button_labels: std::collections::HashSet<&str> =
        home_button_labels.iter().map(String::as_str).collect();
    assert_eq!(
        unique_button_labels.len(),
        home_button_labels.len(),
        "duplicate AccessKit button labels detected on empty-catalog Home: {home_button_labels:?}"
    );
    assert!(
        home_button_labels
            .iter()
            .filter(|l| l.as_str() == "Open Providers from Home")
            .count()
            == 1,
        "expected exactly one Open Providers CTA on empty-catalog Home: {home_button_labels:?}"
    );
    assert!(
        home_labels.iter().any(|l| l.contains("sidebar")),
        "missing sidebar toggle AccessKit label in {home_labels:?}"
    );
    assert!(
        home_labels.iter().any(|l| l.contains("Home")),
        "missing Home nav AccessKit label in {home_labels:?}"
    );
    assert!(
        home_labels.iter().any(|l| l == "Providers"),
        "missing Providers nav AccessKit label in {home_labels:?}"
    );
    assert!(
        home_labels
            .iter()
            .any(|l| l.starts_with("Provider status:")),
        "missing sidebar provider status indicator AccessKit label in {home_labels:?}"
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
    for (dark_mode, tokens) in [(true, ThemeTokens::dark()), (false, ThemeTokens::light())] {
        let bubble_bg = ThemeTokens::user_bubble_fill(dark_mode);
        let visuals = tokens.visuals(dark_mode);

        for bg in [
            tokens.bg_canvas,
            tokens.bg_sidebar,
            tokens.bg_elevated,
            bubble_bg,
        ] {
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
            let muted_ratio = contrast_ratio(tokens.text_muted, bg);
            assert!(
                muted_ratio >= 4.5,
                "text_muted contrast {muted_ratio:.2} < 4.5 against {bg:?}"
            );
            let link_ratio = contrast_ratio(visuals.hyperlink_color, bg);
            assert!(
                link_ratio >= 4.5,
                "hyperlink contrast {link_ratio:.2} < 4.5 against {bg:?}"
            );
        }

        let accent_btn_ratio = contrast_ratio(tokens.accent_text, tokens.accent_primary);
        assert!(
            accent_btn_ratio >= 4.5,
            "accent button text contrast {accent_btn_ratio:.2} < 4.5"
        );
        let selection_text_ratio =
            contrast_ratio(visuals.selection.stroke.color, visuals.selection.bg_fill);
        assert!(
            selection_text_ratio >= 4.5,
            "selection text contrast {selection_text_ratio:.2} < 4.5"
        );
        let control_border_ratio = contrast_ratio(tokens.border_control, tokens.bg_elevated);
        assert!(
            control_border_ratio >= 3.0,
            "border_control contrast {control_border_ratio:.2} < 3.0 on bg_elevated"
        );
        let focus_on_accent = contrast_ratio(tokens.focus_ring, tokens.accent_primary);
        assert!(
            focus_on_accent >= 3.0,
            "focus_ring contrast {focus_on_accent:.2} < 3.0 on accent_primary"
        );
        assert_ne!(
            tokens.bg_input, tokens.bg_elevated,
            "bg_input must differ from bg_elevated so slider rails and inputs stay visible"
        );
        for bg in [tokens.bg_elevated, tokens.bg_sidebar, tokens.bg_canvas] {
            let ok_ratio = contrast_ratio(tokens.status_ok, bg);
            assert!(
                ok_ratio >= 4.5,
                "status_ok contrast {ok_ratio:.2} < 4.5 on {bg:?}"
            );
            let warn_ratio = contrast_ratio(tokens.status_warn, bg);
            assert!(
                warn_ratio >= 4.5,
                "status_warn contrast {warn_ratio:.2} < 4.5 on {bg:?}"
            );
            let err_ratio = contrast_ratio(tokens.status_error, bg);
            assert!(
                err_ratio >= 4.5,
                "status_error contrast {err_ratio:.2} < 4.5 on {bg:?}"
            );
        }
    }

    let ctx = egui::Context::default();
    let settings = AppSettings {
        theme: ThemePreference::Light,
        font_scale: 1.15,
        ..AppSettings::default()
    };

    // Apply theme, bundled Inter + JetBrains Mono fonts, and font_scale without mutating egui zoom_factor.
    for _ in 0..3 {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            apply_theme(ui.ctx(), &settings);
            ui.label("Inter + símbolos ✓ →");
            ui.monospace("fn main() {}");
            for icon in [
                kestrel_ui::icons::Icon::NewChat,
                kestrel_ui::icons::Icon::TemporaryChat,
                kestrel_ui::icons::Icon::Search,
                kestrel_ui::icons::Icon::Models,
                kestrel_ui::icons::Icon::Providers,
                kestrel_ui::icons::Icon::Settings,
                kestrel_ui::icons::Icon::SidebarToggle,
                kestrel_ui::icons::Icon::Sliders,
                kestrel_ui::icons::Icon::SendArrow,
                kestrel_ui::icons::Icon::StopSquare,
            ] {
                let _ = ui.add(egui::Button::new(kestrel_ui::icons::icon_atom(
                    icon,
                    14.0,
                    ThemeTokens::light().text_primary,
                )));
            }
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
    ctx.fonts(|fonts| {
        assert_eq!(
            fonts.families().first(),
            Some(&egui::FontFamily::Proportional)
        );
    });
    let body_size = ctx
        .global_style()
        .text_styles
        .get(&egui::TextStyle::Body)
        .expect("Body text style present")
        .size;
    assert!((body_size - BASE_BODY_FONT_SIZE * 1.15).abs() < 1e-4);
}

#[test]
fn fastframe_foundation_installs_inter_weights_jetbrains_mono_and_all_svg_icons() {
    use fastframe_fonts::Weight;
    use fastframe_icons::IconSet;
    use kestrel_ui::icons::{Icon, icon_atom, show_icon};

    assert_eq!(Icon::all().len(), 42, "expected 42 semantic icons");
    for &icon in Icon::all() {
        assert!(
            icon.uri().starts_with("bytes://kestrel-icon-") && icon.uri().ends_with(".svg"),
            "unexpected icon URI for {icon:?}: {}",
            icon.uri()
        );
        let svg = std::str::from_utf8(icon.bytes())
            .unwrap_or_else(|e| panic!("icon {icon:?} is not valid UTF-8 SVG: {e}"));
        assert!(
            svg.contains("<svg"),
            "icon {icon:?} payload missing <svg root element"
        );
    }

    let ctx = egui::Context::default();
    let settings = AppSettings::default();
    for _ in 0..3 {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            apply_theme(ui.ctx(), &settings);
            ui.heading("Heading SemiBold");
            ui.monospace("let x = 42;");
            for &icon in Icon::all() {
                show_icon(ui, icon, 14.0, ThemeTokens::dark().text_primary);
                let _ = ui.add(egui::Button::new(icon_atom(
                    icon,
                    16.0,
                    ThemeTokens::dark().text_secondary,
                )));
            }
        })
        .drop_without_applying_deltas();
    }

    assert!(
        !ctx.has_requested_repaint(),
        "rendering all fastframe-icons SVGs triggered unexpected idle repaint: {:?}",
        ctx.repaint_causes()
    );

    ctx.fonts(|fonts| {
        let families = fonts.families();
        for expected in [
            egui::FontFamily::Proportional,
            egui::FontFamily::Monospace,
            Weight::Medium.family(),
            Weight::SemiBold.family(),
            Weight::Bold.family(),
        ] {
            assert!(
                families.contains(&expected),
                "expected font family {expected:?} to be installed, got {families:?}"
            );
        }
    });

    let heading = ctx
        .global_style()
        .text_styles
        .get(&egui::TextStyle::Heading)
        .expect("Heading text style present")
        .clone();
    assert_eq!(heading.family, Weight::SemiBold.family());

    // fastframe-ui Look/Theme bridge stays synced with Kestrel's Cool Slate & Cyan-Teal
    // Dark and Light palettes and preserves WCAG AA contrast on primary/destructive controls.
    let ff_theme = kestrel_ui::theme::kestrel_fastframe_theme();
    for (dark, tokens) in [(true, ThemeTokens::dark()), (false, ThemeTokens::light())] {
        let colors = ff_theme.colors(dark);
        assert_eq!(colors.background, tokens.bg_canvas);
        assert_eq!(colors.sidebar.background, tokens.bg_sidebar);
        assert_eq!(colors.primary.background, tokens.accent_primary);
        assert!(
            contrast_ratio(colors.foreground, colors.background) >= 4.5,
            "fastframe-ui foreground contrast < 4.5 (dark={dark})"
        );
        assert!(
            contrast_ratio(colors.primary.foreground, colors.primary.background) >= 4.5,
            "fastframe-ui primary button contrast < 4.5 (dark={dark})"
        );
        assert!(
            contrast_ratio(colors.danger.foreground, colors.danger.background) >= 4.5,
            "fastframe-ui destructive button contrast < 4.5 (dark={dark})"
        );
    }
    assert_eq!(fastframe_ui::look(&ctx).name(), "Kestrel");
    assert_eq!(fastframe_ui::look(&ctx).theme().name, "Kestrel");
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
            advanced_mode: true,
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
    let home_btn_before = find_accesskit_bounds(&home_settled, "Open Providers from Home")
        .expect("Open Providers from Home AccessKit bounds should exist");
    home_settled.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "compact Home frame requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
    assert!(
        home_btn_before.y1 > 240.0,
        "expected Open Providers button to extend past 240px before scrolling, got {home_btn_before:?}"
    );

    for _ in 0..4 {
        scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs)
            .drop_without_applying_deltas();
    }
    let home_scrolled =
        scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs);
    let home_btn_after = find_accesskit_bounds(&home_scrolled, "Open Providers from Home")
        .expect("Open Providers from Home AccessKit bounds should exist after scroll");
    home_scrolled.drop_without_applying_deltas();
    assert!(
        home_btn_after.y1 <= 240.0 && home_btn_after.y0 >= 0.0,
        "expected Open Providers button to scroll into [0, 240] viewport, got {home_btn_after:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "compact Home frame after scroll requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Verify Settings -> General and Settings -> Appearance also scroll cleanly and stay at 0 idle repaints.
    for (tab, target_label) in [
        (SettingsTab::General, "Reset Settings"),
        (SettingsTab::Appearance, "Reading width: Wide"),
    ] {
        state.open_settings(tab);
        settle_compact_frames(&ctx, &mut state, &info, &mut time_secs, 4)
            .drop_without_applying_deltas();

        for _ in 0..3 {
            scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs)
                .drop_without_applying_deltas();
        }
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

fn sample_lemonade_provider_config() -> ProviderConfig {
    let mut custom_headers = BTreeMap::new();
    custom_headers.insert("X-Custom-Header".to_owned(), "keep-me".to_owned());
    ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade (Local)".to_owned(),
        base_url: "http://127.0.0.1:13305".to_owned(),
        api_prefix: "/v1".to_owned(),
        enabled: true,
        api_key_ref: Some(SecretRef::EnvVar("LEMONADE_API_KEY".to_owned())),
        allow_insecure_http: false,
        custom_headers,
        custom_models: vec!["custom-gguf".to_owned()],
        request_timeout_secs: Some(45),
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    }
}

fn sample_model(id: &str, display_name: &str, loaded: bool) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: display_name.to_owned(),
        recipe: Some(RecipeId::new("llamacpp")),
        backend: Some(BackendId::new("vulkan")),
        size_bytes: Some(2_147_483_648),
        downloaded: true,
        loaded,
        labels: vec!["reasoning".to_owned()],
        capabilities: ModelCapabilities::default(),
    }
}

fn desktop_raw_input(time: f64, focused: bool, events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 800.0),
        )),
        time: Some(time),
        focused,
        events,
        ..Default::default()
    }
}

fn render_desktop_frame(
    ctx: &egui::Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    time_secs: &mut f64,
    focused: bool,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    *time_secs += 0.25;
    let mut emitted = Vec::new();
    let output = ctx.run_ui(desktop_raw_input(*time_secs, focused, events), |ui| {
        render_shell(ui, state, info, &mut |cmd| emitted.push(cmd));
    });
    (output, emitted)
}

fn accesskit_node_is_disabled(output: &egui::FullOutput, label: &str) -> Option<bool> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        if node.label() == Some(label) {
            Some(node.is_disabled())
        } else {
            None
        }
    })
}

fn click_accesskit_button(
    ctx: &egui::Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    time_secs: &mut f64,
    label: &str,
) -> Vec<AppCommand> {
    // Allow one layout pass so ScrollArea/Panel bounds settle before reading AccessKit rects.
    let (warmup, _) = render_desktop_frame(ctx, state, info, time_secs, true, Vec::new());
    warmup.drop_without_applying_deltas();
    let (frame, _) = render_desktop_frame(ctx, state, info, time_secs, true, Vec::new());
    let bounds = find_accesskit_bounds(&frame, label)
        .unwrap_or_else(|| panic!("missing AccessKit bounds for button '{label}'"));
    frame.drop_without_applying_deltas();

    let center = egui::pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );

    let mut emitted = Vec::new();
    for events in [
        vec![egui::Event::PointerMoved(center)],
        vec![
            egui::Event::PointerMoved(center),
            egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        vec![
            egui::Event::PointerMoved(center),
            egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    ] {
        let (out, cmds) = render_desktop_frame(ctx, state, info, time_secs, true, events);
        out.drop_without_applying_deltas();
        emitted.extend(cmds);
    }
    emitted
}

#[test]
fn providers_view_renders_offline_lemond_guidance_and_dispatches_probe_and_load() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();

    let initial_provider = sample_lemonade_provider_config();
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![initial_provider.clone()],
    });
    state.open_providers();
    assert_eq!(state.active_view, ActiveView::Providers);

    // 1. Offline guidance when lemond IS detected on PATH (using unreachable_hint directly).
    state.apply_control_event(ControlEvent::ProviderHealthUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        status: Err("connection refused".to_owned()),
        unreachable_hint: Some(
            "Unable to reach Lemonade Server at http://127.0.0.1:13305/v1/health.".to_owned(),
        ),
    });

    let (info_detected, _) = test_launch_info_with_lemonade(true);
    let mut time_secs = 0.0_f64;
    let (offline_detected_out, _) = render_desktop_frame(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        false,
        Vec::new(),
    );
    let labels_detected = collect_accesskit_labels(&offline_detected_out);
    offline_detected_out.drop_without_applying_deltas();

    assert!(
        labels_detected.iter().any(|l| l.contains("Offline")),
        "expected Offline badge in {labels_detected:?}"
    );
    assert!(
        labels_detected
            .iter()
            .any(|l| l.contains("lemond") && l.contains("lemonade status")),
        "expected lemond + lemonade status guidance in {labels_detected:?}"
    );
    assert!(
        labels_detected
            .iter()
            .any(|l| l.contains("Unable to reach Lemonade Server")),
        "expected unreachable_hint rendered verbatim in {labels_detected:?}"
    );

    // Clicking Retry dispatches AppCommand::ProbeProvider.
    let retry_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        "Retry connection",
    );
    assert_eq!(
        retry_cmds,
        vec![AppCommand::ProbeProvider {
            provider_id: ProviderId::new("lemonade-local"),
        }]
    );

    // 2. Offline guidance when lemond is NOT detected on PATH -> shows docs URL + lemond note.
    let (info_missing, _) = test_launch_info_with_lemonade(false);
    let (offline_missing_out, _) = render_desktop_frame(
        &ctx,
        &mut state,
        &info_missing,
        &mut time_secs,
        false,
        Vec::new(),
    );
    let labels_missing = collect_accesskit_labels(&offline_missing_out);
    offline_missing_out.drop_without_applying_deltas();
    assert!(
        labels_missing
            .iter()
            .any(|l| l.contains("https://lemonade-server.ai/docs/"))
            && labels_missing.iter().any(|l| l.contains("lemond")),
        "expected install docs link + lemond note in {labels_missing:?}"
    );

    // 3. Non-unreachable error (unreachable_hint: None) shows Error, NOT offline lemond guidance.
    state.apply_control_event(ControlEvent::ProviderHealthUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        status: Err("provider unreachable text should not trigger offline card".to_owned()),
        unreachable_hint: None,
    });
    let (error_out, _) = render_desktop_frame(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        false,
        Vec::new(),
    );
    let error_labels = collect_accesskit_labels(&error_out);
    error_out.drop_without_applying_deltas();
    assert!(
        error_labels.iter().any(|l| l == "Error"),
        "expected Error status badge when unreachable_hint is None: {error_labels:?}"
    );
    assert!(
        !error_labels.iter().any(|l| l.contains("lemonade status")),
        "must not show offline guidance card when unreachable_hint is None: {error_labels:?}"
    );

    // 4. Save & Test preserves existing ProviderConfig fields while updating Base URL / API Prefix.
    {
        let provider = state
            .active_provider_mut()
            .expect("active provider should exist");
        provider.draft_base_url = "http://127.0.0.1:14000".to_owned();
        provider.draft_api_prefix = "/api/v1".to_owned();
    }
    let save_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        "Save & Test",
    );
    let mut expected_saved = initial_provider.clone();
    expected_saved.base_url = "http://127.0.0.1:14000".to_owned();
    expected_saved.api_prefix = "/api/v1".to_owned();
    assert_eq!(
        save_cmds,
        vec![AppCommand::UpdateProviderConfig(expected_saved.clone())]
    );

    // 5. Refresh dispatches ProbeProvider + RefreshModels(InstalledOnly).
    let refresh_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        "Refresh provider and models",
    );
    assert_eq!(
        refresh_cmds,
        vec![
            AppCommand::ProbeProvider {
                provider_id: ProviderId::new("lemonade-local"),
            },
            AppCommand::RefreshModels {
                provider_id: ProviderId::new("lemonade-local"),
                filter: ModelListFilter::InstalledOnly,
            },
        ]
    );

    // 6. Connected status + ModelsListed + Load / Loading busy / Loaded / Unload cycle.
    state.apply_control_event(ControlEvent::ProviderHealthUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        status: Ok(ProviderStatus {
            healthy: true,
            version: Some("2026.42.1".to_owned()),
            loaded_models: vec![LoadedModelInfo {
                model_id: ModelId::new("llama-3.2-3b"),
                recipe: Some(RecipeId::new("llamacpp")),
                backend: Some(BackendId::new("vulkan")),
                device: None,
                model_type: Some("llm".to_owned()),
            }],
            max_loaded_models: Some(1),
        }),
        unreachable_hint: None,
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![
            sample_model("qwen3-4b", "Qwen3 4B", false),
            sample_model("llama-3.2-3b", "Llama 3.2 3B", true),
        ],
    });

    let (connected_out, _) = render_desktop_frame(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        false,
        Vec::new(),
    );
    let connected_labels = collect_accesskit_labels(&connected_out);
    connected_out.drop_without_applying_deltas();
    assert!(
        connected_labels
            .iter()
            .any(|l| l.contains("Connected v2026.42.1") && l.contains("1 loaded")),
        "expected Connected v2026.42.1 · 1 loaded badge in {connected_labels:?}"
    );
    assert!(
        connected_labels.iter().any(|l| l.contains("Qwen3 4B")),
        "expected installed model display name in {connected_labels:?}"
    );

    let load_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        "Load qwen3-4b",
    );
    assert_eq!(
        load_cmds,
        vec![AppCommand::LoadModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("qwen3-4b"),
            options: Default::default(),
        }]
    );

    // Busy state reflects ModelLoadStateChanged::Loading.
    state.apply_control_event(ControlEvent::ModelLoadStateChanged {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: Some(ModelId::new("qwen3-4b")),
        state: ModelLoadState::Loading,
    });
    let (busy_out, _) = render_desktop_frame(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        false,
        Vec::new(),
    );
    assert_eq!(
        accesskit_node_is_disabled(&busy_out, "Loading qwen3-4b"),
        Some(true),
        "expected disabled busy button while model is loading"
    );
    busy_out.drop_without_applying_deltas();

    // Fold Loaded -> Unload button becomes active and dispatches UnloadModel.
    state.apply_control_event(ControlEvent::ModelLoadStateChanged {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: Some(ModelId::new("qwen3-4b")),
        state: ModelLoadState::Loaded,
    });
    let unload_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info_detected,
        &mut time_secs,
        "Unload qwen3-4b",
    );
    assert_eq!(
        unload_cmds,
        vec![AppCommand::UnloadModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: Some(ModelId::new("qwen3-4b")),
        }]
    );

    // Idle Providers view settles to 0 continuous repaints.
    for _ in 0..3 {
        let (out, _) = render_desktop_frame(
            &ctx,
            &mut state,
            &info_detected,
            &mut time_secs,
            false,
            Vec::new(),
        );
        out.drop_without_applying_deltas();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "idle Providers frame requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn model_picker_selection_is_lazy_and_never_auto_loads() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let (info, _) = test_launch_info();

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![sample_lemonade_provider_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![
            sample_model("qwen3-4b", "Qwen3 4B", false),
            sample_model("llama-3.2-3b", "Llama 3.2 3B", true),
        ],
    });
    state.active_chat.composer_text = "Explain Rust ownership briefly.".to_owned();

    let mut time_secs = 0.0_f64;
    let (before_select_out, emitted_before) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    assert!(emitted_before.is_empty());
    assert_eq!(
        accesskit_node_is_disabled(&before_select_out, "Send prompt"),
        Some(true),
        "Send must be disabled when no model is selected"
    );
    before_select_out.drop_without_applying_deltas();

    // Open the Model selector ComboBox and click the unloaded model option.
    let open_cmds =
        click_accesskit_button(&ctx, &mut state, &info, &mut time_secs, "Model selector");
    assert!(
        open_cmds.is_empty(),
        "opening model picker must not emit commands"
    );

    let (popup_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, true, Vec::new());
    let popup_labels = collect_accesskit_labels(&popup_out);
    assert!(
        popup_labels
            .iter()
            .any(|l| l.contains("Llama 3.2 3B") && l.contains("[Loaded]")),
        "loaded model should display [Loaded] marker in {popup_labels:?}"
    );
    popup_out.drop_without_applying_deltas();

    let select_cmds = click_accesskit_button(&ctx, &mut state, &info, &mut time_secs, "Qwen3 4B");
    assert!(
        select_cmds.is_empty(),
        "selecting unloaded model must NEVER emit LoadModel, got {select_cmds:?}"
    );
    assert_eq!(
        state.selected_model,
        Some((ProviderId::new("lemonade-local"), ModelId::new("qwen3-4b")))
    );

    let (after_select_out, emitted_after) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    assert!(emitted_after.is_empty());
    assert_eq!(
        accesskit_node_is_disabled(&after_select_out, "Send prompt"),
        Some(false),
        "Send must become enabled once an unloaded model is selected and prompt is non-empty"
    );
    after_select_out.drop_without_applying_deltas();
}

#[test]
fn quick_inference_folds_stream_deltas_reasoning_and_dispatches_stop() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let (info, _) = test_launch_info();

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![sample_lemonade_provider_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![sample_model("qwen3-4b", "Qwen3 4B", true)],
    });
    state.select_model(ProviderId::new("lemonade-local"), ModelId::new("qwen3-4b"));

    let mut time_secs = 0.0_f64;

    // Click prompt box to focus it, type text, press Shift+Enter (newline), then Enter (send).
    let _ = click_accesskit_button(&ctx, &mut state, &info, &mut time_secs, "Prompt input");
    let (typed_out, typed_cmds) = render_desktop_frame(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        true,
        vec![
            egui::Event::Text("Line 1".to_owned()),
            egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            },
            egui::Event::Text("Line 2".to_owned()),
        ],
    );
    typed_out.drop_without_applying_deltas();
    assert!(typed_cmds.is_empty(), "Shift+Enter must not send prompt");
    assert_eq!(state.active_chat.composer_text, "Line 1\nLine 2");

    let (enter_out, enter_cmds) = render_desktop_frame(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        true,
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    enter_out.drop_without_applying_deltas();
    assert_eq!(enter_cmds.len(), 1);
    match &enter_cmds[0] {
        AppCommand::SendMessage {
            conversation_id,
            provider_id,
            model_id,
            content,
        } => {
            assert_eq!(conversation_id, &None);
            assert_eq!(provider_id, &ProviderId::new("lemonade-local"));
            assert_eq!(model_id, &ModelId::new("qwen3-4b"));
            assert_eq!(content, "Line 1\nLine 2");
        }
        other => panic!("expected SendMessage, got {other:?}"),
    };
    assert!(state.active_chat.composer_text.is_empty());
    let sent_conv_id = ConversationId::new("conv-home-stream-1");

    // Fold GenerationStarted + StreamDelta (reasoning + content).
    let msg_id = MessageId::new("msg-stream-1");
    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: sent_conv_id.clone(),
            message_id: msg_id.clone(),
            content_append: "Hello ".to_owned(),
            reasoning_append: "Step 1: analyze.".to_owned(),
        }],
        vec![ControlEvent::GenerationStarted {
            conversation_id: sent_conv_id.clone(),
            message_id: msg_id.clone(),
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("qwen3-4b"),
        }],
    );
    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: sent_conv_id.clone(),
            message_id: msg_id.clone(),
            content_append: "world".to_owned(),
            reasoning_append: String::new(),
        }],
        Vec::new(),
    );

    let (streaming_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let stream_labels = collect_accesskit_labels(&streaming_out);
    assert_eq!(
        accesskit_node_is_disabled(&streaming_out, "Send prompt"),
        Some(true),
        "Send must be disabled while streaming"
    );
    assert_eq!(
        accesskit_node_is_disabled(&streaming_out, "Stop generation"),
        Some(false),
        "Stop button must be visible and enabled while streaming"
    );
    assert!(
        stream_labels.iter().any(|l| l.contains("Streaming…")),
        "expected Streaming status label in {stream_labels:?}"
    );
    assert!(
        stream_labels.iter().any(|l| l.contains("Toggle reasoning")),
        "expected collapsible Reasoning toggle in {stream_labels:?}"
    );
    assert!(
        stream_labels.iter().any(|l| l.contains("Step 1: analyze.")),
        "expected rendered reasoning text in {stream_labels:?}"
    );
    assert!(
        stream_labels.iter().any(|l| l.contains("Hello world")),
        "expected rendered content text in {stream_labels:?}"
    );
    streaming_out.drop_without_applying_deltas();

    // Trigger Stop button -> dispatches AppCommand::CancelGeneration.
    let stop_cmds =
        click_accesskit_button(&ctx, &mut state, &info, &mut time_secs, "Stop generation");
    assert_eq!(
        stop_cmds,
        vec![AppCommand::CancelGeneration {
            conversation_id: sent_conv_id.clone(),
        }]
    );

    // Fold pre-flush delta + GenerationStopped in the same frame.
    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: sent_conv_id.clone(),
            message_id: msg_id.clone(),
            content_append: "!".to_owned(),
            reasoning_append: String::new(),
        }],
        vec![ControlEvent::GenerationStopped {
            conversation_id: sent_conv_id,
            message_id: msg_id,
        }],
    );

    // Re-enter a prompt so we verify Send is re-enabled after GenerationStopped.
    state.active_chat.composer_text = "Follow-up".to_owned();
    for _ in 0..3 {
        let (out, _) =
            render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
        out.drop_without_applying_deltas();
    }
    let (stopped_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let stopped_labels = collect_accesskit_labels(&stopped_out);
    assert_eq!(
        accesskit_node_is_disabled(&stopped_out, "Send prompt"),
        Some(false),
        "Send must be re-enabled after GenerationStopped"
    );
    assert!(
        accesskit_node_is_disabled(&stopped_out, "Stop generation").is_none(),
        "Stop button must hide after GenerationStopped"
    );
    assert!(
        stopped_labels.iter().any(|l| l.contains("Hello world!")),
        "partial streamed content must be preserved after Stop: {stopped_labels:?}"
    );
    assert!(
        stopped_labels.iter().any(|l| l.contains("Stopped")),
        "expected Stopped status label in {stopped_labels:?}"
    );
    stopped_out.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "idle Home frame after GenerationStopped requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Verify Esc shortcut while streaming cancels generation ONLY when no modal is open.
    let conv_2 = ConversationId::new("conv-esc-2");
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: conv_2.clone(),
        message_id: MessageId::new("msg-esc-2"),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("qwen3-4b"),
    });
    state.request_reset_settings();
    let (modal_esc_out, modal_esc_cmds) = render_desktop_frame(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        true,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    modal_esc_out.drop_without_applying_deltas();
    assert!(!state.confirm_reset_open);
    assert!(
        modal_esc_cmds.is_empty(),
        "Esc while modal is open must dismiss modal instead of cancelling generation"
    );

    let (esc_out, esc_cmds) = render_desktop_frame(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        true,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    esc_out.drop_without_applying_deltas();
    assert_eq!(
        esc_cmds,
        vec![AppCommand::CancelGeneration {
            conversation_id: conv_2,
        }]
    );
}

#[test]
fn quick_inference_renders_stats_footer_only_when_reported() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let (info, _) = test_launch_info();

    let mut state = UiViewState::default();
    let conv_id = ConversationId::new("conv-stats");
    let msg_id = MessageId::new("msg-stats");
    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
            content_append: "Final answer.".to_owned(),
            reasoning_append: String::new(),
        }],
        vec![
            ControlEvent::GenerationStarted {
                conversation_id: conv_id.clone(),
                message_id: msg_id.clone(),
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("qwen3-4b"),
            },
            ControlEvent::GenerationCompleted {
                conversation_id: conv_id.clone(),
                message_id: msg_id.clone(),
            },
        ],
    );

    let mut time_secs = 0.0_f64;
    let (no_stats_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let no_stats_labels = collect_accesskit_labels(&no_stats_out);
    no_stats_out.drop_without_applying_deltas();
    assert!(
        !no_stats_labels.iter().any(|l| l.contains("tok/s")),
        "must not fabricate tok/s before GenerationStatsUpdated: {no_stats_labels:?}"
    );
    assert!(
        !no_stats_labels
            .iter()
            .any(|l| l.contains("Toggle reasoning")),
        "must not render Reasoning section when reasoning is empty: {no_stats_labels:?}"
    );

    state.apply_control_event(ControlEvent::GenerationStatsUpdated {
        conversation_id: conv_id,
        message_id: msg_id,
        stats: InferenceStats {
            prompt_tokens: Some(18),
            completion_tokens: Some(42),
            tokens_per_second: Some(37.5),
            time_to_first_token_ms: Some(120.0),
        },
    });
    for _ in 0..3 {
        let (out, _) =
            render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
        out.drop_without_applying_deltas();
    }
    let (stats_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let stats_labels = collect_accesskit_labels(&stats_out);
    stats_out.drop_without_applying_deltas();

    assert!(
        stats_labels
            .iter()
            .any(|l| l.contains("37.5 tok/s") && l.contains("18") && l.contains("42")),
        "expected reported throughput footer in {stats_labels:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "idle Home frame with stats requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn providers_validation_sidebar_status_link_reasoning_toggle_and_failure_states() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let (info, _) = test_launch_info();

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![sample_lemonade_provider_config()],
    });
    let mut time_secs = 0.0_f64;

    // 1. Clicking sidebar footer status indicator navigates to Providers view.
    assert_eq!(state.active_view, ActiveView::Home);
    let nav_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        "Provider status: Lemonade: Not probed",
    );
    assert!(nav_cmds.is_empty());
    assert_eq!(state.active_view, ActiveView::Providers);

    // 2. Invalid Base URL prevents dispatching UpdateProviderConfig and renders validation error.
    {
        let provider = state.active_provider_mut().unwrap();
        provider.draft_base_url = "not-a-valid-url".to_owned();
    }
    let bad_save_cmds =
        click_accesskit_button(&ctx, &mut state, &info, &mut time_secs, "Save & Test");
    assert!(
        bad_save_cmds.is_empty(),
        "invalid Base URL must not emit UpdateProviderConfig: {bad_save_cmds:?}"
    );
    let (bad_url_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let bad_url_labels = collect_accesskit_labels(&bad_url_out);
    bad_url_out.drop_without_applying_deltas();
    assert!(
        bad_url_labels
            .iter()
            .any(|l| l.contains("http:// or https://")),
        "expected Base URL validation error label in {bad_url_labels:?}"
    );

    // 3. Collapsible Reasoning toggle hides/shows reasoning text, and GenerationFailed preserves partial content.
    state.open_home();
    let conv_id = ConversationId::new("conv-fail");
    let msg_id = MessageId::new("msg-fail");
    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
            content_append: "Partial answer".to_owned(),
            reasoning_append: "Hidden thought".to_owned(),
        }],
        vec![
            ControlEvent::GenerationStarted {
                conversation_id: conv_id.clone(),
                message_id: msg_id.clone(),
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("qwen3-4b"),
            },
            ControlEvent::GenerationFailed {
                conversation_id: conv_id,
                message_id: msg_id,
                error: "model crashed".to_owned(),
            },
        ],
    );

    let (before_collapse_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let before_collapse_labels = collect_accesskit_labels(&before_collapse_out);
    before_collapse_out.drop_without_applying_deltas();
    assert!(before_collapse_labels.iter().any(|l| l == "Partial answer"));
    assert!(before_collapse_labels.iter().any(|l| l == "Hidden thought"));
    assert!(
        before_collapse_labels
            .iter()
            .any(|l| l == "Failed: model crashed")
    );

    let _ = click_accesskit_button(&ctx, &mut state, &info, &mut time_secs, "Toggle reasoning");
    assert!(!state.quick_stream.reasoning_expanded);
    let (collapsed_out, _) =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
    let collapsed_labels = collect_accesskit_labels(&collapsed_out);
    collapsed_out.drop_without_applying_deltas();
    assert!(!collapsed_labels.iter().any(|l| l == "Hidden thought"));
    assert!(collapsed_labels.iter().any(|l| l == "Partial answer"));

    for _ in 0..3 {
        let (out, _) =
            render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new());
        out.drop_without_applying_deltas();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "idle Home frame after GenerationFailed + reasoning collapse requested repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn compact_viewport_providers_and_streaming_home_scroll_without_idle_repaints() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings {
            font_scale: 1.40,
            sidebar_collapsed: true,
            window_size: [320.0, 240.0],
            advanced_mode: true,
            ..AppSettings::default()
        },
        conversations: Vec::new(),
        providers: vec![sample_lemonade_provider_config()],
    });
    state.apply_control_event(ControlEvent::ProviderHealthUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        status: Err("connection refused".to_owned()),
        unreachable_hint: Some(
            "Unable to reach Lemonade Server at http://127.0.0.1:13305/v1/health.".to_owned(),
        ),
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![
            sample_model("qwen3-4b", "Qwen3 4B", false),
            sample_model("llama-3.2-3b", "Llama 3.2 3B", true),
        ],
    });
    state.open_providers();

    let (info, _) = test_launch_info_with_lemonade(true);
    let mut time_secs = 0.0_f64;

    settle_compact_frames(&ctx, &mut state, &info, &mut time_secs, 4)
        .drop_without_applying_deltas();
    // Providers view at 320x240 @ 1.40x with Inter metrics spans ~1225pt across 3 cards; scroll three times to reach bottom.
    scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs)
        .drop_without_applying_deltas();
    scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs)
        .drop_without_applying_deltas();
    let scrolled_providers =
        scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs);
    assert!(
        has_accesskit_role(&scrolled_providers, egui::Role::ScrollBar),
        "Providers view at 320x240 @ 1.40x should expose a vertical ScrollBar"
    );
    let unload_bounds = find_accesskit_bounds(&scrolled_providers, "Unload llama-3.2-3b")
        .expect("Unload llama-3.2-3b AccessKit bounds should exist");
    scrolled_providers.drop_without_applying_deltas();
    assert!(
        unload_bounds.y1 <= 240.0 && unload_bounds.y0 >= 0.0,
        "expected bottom model button to scroll into [0, 240], got {unload_bounds:?}"
    );
    assert!(
        unload_bounds.x1 <= 320.0 && unload_bounds.x0 >= 0.0,
        "expected bottom model button to fit inside 320px width, got {unload_bounds:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "compact Providers frame requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Switch to Home and fold a complete quick-inference turn with prompt, expanded reasoning,
    // multi-line content, and throughput stats at 320x240 @ 1.40x.
    state.open_home();
    state.select_model(
        ProviderId::new("lemonade-local"),
        ModelId::new("llama-3.2-3b"),
    );
    state.prompt_draft = "Summarize the local runtime pipeline in compact mode.".to_owned();
    let send_cmd = state
        .send_quick_prompt()
        .expect("quick prompt should dispatch when model selected");
    let conv_id = match send_cmd {
        AppCommand::SendQuickPrompt {
            conversation_id, ..
        } => conversation_id,
        other => panic!("expected SendQuickPrompt, got {other:?}"),
    };
    let msg_id = MessageId::new("msg-compact-home");
    state.fold_frame_updates(
        vec![StreamDelta {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
            content_append:
                "Line one of the streamed answer.\nLine two verifies wrapped output inside 320px."
                    .to_owned(),
            reasoning_append: "Checking reasoning layout wrapping at 320px width and 1.40x scale."
                .to_owned(),
        }],
        vec![
            ControlEvent::GenerationStarted {
                conversation_id: conv_id.clone(),
                message_id: msg_id.clone(),
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("llama-3.2-3b"),
            },
            ControlEvent::GenerationCompleted {
                conversation_id: conv_id.clone(),
                message_id: msg_id.clone(),
            },
            ControlEvent::GenerationStatsUpdated {
                conversation_id: conv_id,
                message_id: msg_id,
                stats: InferenceStats {
                    prompt_tokens: Some(14),
                    completion_tokens: Some(36),
                    tokens_per_second: Some(28.4),
                    time_to_first_token_ms: Some(95.0),
                },
            },
        ],
    );

    let home_top = settle_compact_frames(&ctx, &mut state, &info, &mut time_secs, 4);
    assert!(
        has_accesskit_role(&home_top, egui::Role::ScrollBar),
        "streaming Home view at 320x240 @ 1.40x should expose a vertical ScrollBar"
    );
    for needle in [
        "Summarize the local runtime pipeline",
        "Checking reasoning layout wrapping",
        "Line one of the streamed answer.",
        "28.4 tok/s",
    ] {
        let bounds = find_accesskit_bounds_containing(&home_top, needle)
            .unwrap_or_else(|| panic!("missing AccessKit bounds containing '{needle}'"));
        assert!(
            bounds.x0 >= 0.0 && bounds.x1 <= 320.0,
            "expected '{needle}' to fit horizontally within 320px viewport, got {bounds:?}"
        );
    }
    home_top.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "compact streaming Home frame before scroll requested repaint: {:?}",
        ctx.repaint_causes()
    );

    scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs)
        .drop_without_applying_deltas();
    for _ in 0..4 {
        scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs)
            .drop_without_applying_deltas();
    }
    let home_scrolled =
        scroll_compact_workspace_and_settle(&ctx, &mut state, &info, &mut time_secs);
    let bottom_needle = "28.4 tok/s";
    let bounds = find_accesskit_bounds_containing(&home_scrolled, bottom_needle)
        .unwrap_or_else(|| panic!("missing scrolled bounds for '{bottom_needle}'"));
    assert!(
        bounds.y0 >= 0.0 && bounds.y1 <= 240.0,
        "expected '{bottom_needle}' to scroll into [0, 240], got {bounds:?}"
    );
    assert!(
        bounds.x0 >= 0.0 && bounds.x1 <= 320.0,
        "expected '{bottom_needle}' to fit inside 320px width after scroll, got {bounds:?}"
    );
    home_scrolled.drop_without_applying_deltas();
    assert!(
        !ctx.has_requested_repaint(),
        "compact streaming Home frame after scroll requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn conversation_list_and_active_thread_fold_persisted_events_and_streaming_indicator() {
    let mut state = UiViewState::default();
    let conv_a = ConversationId::new("conv-a");
    let conv_b = ConversationId::new("conv-b");
    let msg_u1 = MessageId::new("u1");
    let msg_a1 = MessageId::new("a1");

    state.apply_control_event(ControlEvent::ConversationsUpdated(vec![
        ConversationSummary {
            id: conv_a.clone(),
            title: "Thread Alpha".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: Some(msg_u1.clone()),
            archived: false,
            created_at: 100,
            updated_at: 200,
        },
        ConversationSummary {
            id: conv_b.clone(),
            title: "Thread Beta".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            active_leaf_message_id: None,
            archived: false,
            created_at: 50,
            updated_at: 100,
        },
    ]));
    assert_eq!(state.conversations.len(), 2);

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: kestrel_core::domain::ConversationRecord {
            id: conv_a.clone(),
            title: "Thread Alpha".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            assistant_id: None,
            active_leaf_message_id: Some(msg_u1.clone()),
            system_prompt: "Be helpful.".into(),
            params: kestrel_core::domain::SamplingParams::default(),
            archived: false,
            created_at: 100,
            updated_at: 200,
        },
        messages: vec![kestrel_core::domain::Message {
            id: msg_u1.clone(),
            conversation_id: conv_a.clone(),
            parent_id: None,
            role: kestrel_core::domain::MessageRole::User,
            content: "Hi".into(),
            reasoning: None,
            status: kestrel_core::domain::MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 101,
            completed_at: Some(101),
        }],
    });

    assert_eq!(state.active_chat.messages.len(), 1);
    assert_eq!(state.active_chat.system_prompt_draft, "Be helpful.");

    let streaming_assistant = kestrel_core::domain::Message {
        id: msg_a1.clone(),
        conversation_id: conv_a.clone(),
        parent_id: Some(msg_u1.clone()),
        role: kestrel_core::domain::MessageRole::Assistant,
        content: String::new(),
        reasoning: None,
        status: kestrel_core::domain::MessageStatus::Streaming,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("gemma-4")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: Default::default(),
        created_at: 102,
        completed_at: None,
    };
    state.apply_control_event(ControlEvent::MessagePersisted {
        conversation_id: conv_a.clone(),
        message: streaming_assistant.clone(),
    });
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: conv_a.clone(),
        message_id: msg_a1.clone(),
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("gemma-4"),
    });
    assert!(state.is_conversation_streaming(&conv_a));
    assert!(state.active_conversation_streaming());

    let rev_before = state.active_chat.messages[1].content_revision;
    state.apply_stream_delta(&StreamDelta {
        conversation_id: conv_a.clone(),
        message_id: msg_a1.clone(),
        content_append: "Hello ".into(),
        reasoning_append: "Thinking...".into(),
    });
    assert_eq!(state.active_chat.messages[1].message.content, "Hello ");
    assert_eq!(
        state.active_chat.messages[1].message.reasoning.as_deref(),
        Some("Thinking...")
    );
    assert!(state.active_chat.messages[1].content_revision > rev_before);

    // Switching to conv_b keeps conv_a marked streaming for the sidebar indicator.
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: kestrel_core::domain::ConversationRecord {
            id: conv_b.clone(),
            title: "Thread Beta".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: kestrel_core::domain::SamplingParams::default(),
            archived: false,
            created_at: 50,
            updated_at: 100,
        },
        messages: Vec::new(),
    });
    assert!(state.is_conversation_streaming(&conv_a));
    assert!(!state.active_conversation_streaming());

    state.apply_control_event(ControlEvent::GenerationCompleted {
        conversation_id: conv_a.clone(),
        message_id: msg_a1,
    });
    assert!(!state.is_conversation_streaming(&conv_a));
}

#[test]
fn sidebar_renders_newest_first_conversations_rename_delete_modal_and_new_chat_button() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let (info, _opened) = test_launch_info();
    let mut state = UiViewState::default();
    let conv_newest = ConversationId::new("conv-side-newest");
    let conv_older = ConversationId::new("conv-side-older");
    state.apply_control_event(ControlEvent::ConversationsUpdated(vec![
        ConversationSummary {
            id: conv_newest.clone(),
            title: "Newest Sidebar Thread".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: None,
            archived: false,
            created_at: 20,
            updated_at: 30,
        },
        ConversationSummary {
            id: conv_older.clone(),
            title: "Older Sidebar Thread".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: None,
            archived: false,
            created_at: 10,
            updated_at: 15,
        },
    ]));

    let mut time_secs = 0.0;
    let mut out =
        render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new()).0;
    for _ in 0..3 {
        out.drop_without_applying_deltas();
        out = render_desktop_frame(&ctx, &mut state, &info, &mut time_secs, false, Vec::new()).0;
    }
    let labels = collect_accesskit_labels(&out);
    assert!(labels.iter().any(|l| l.contains("New Chat")));
    assert!(labels.iter().any(|l| l.contains("Newest Sidebar Thread")));
    assert!(labels.iter().any(|l| l.contains("Older Sidebar Thread")));

    // Verify newest-first visual ordering in the AccessKit tree (smaller y is higher on screen).
    let newest_bounds = out
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|u| {
            u.nodes.iter().find_map(|(_, n)| {
                (n.label() == Some("Conversation Newest Sidebar Thread"))
                    .then(|| n.bounds())
                    .flatten()
            })
        })
        .expect("newest conversation row bounds");
    let older_bounds = out
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|u| {
            u.nodes.iter().find_map(|(_, n)| {
                (n.label() == Some("Conversation Older Sidebar Thread"))
                    .then(|| n.bounds())
                    .flatten()
            })
        })
        .expect("older conversation row bounds");
    assert!(
        newest_bounds.y0 < older_bounds.y0,
        "newest conversation must render above older conversation"
    );
    out.drop_without_applying_deltas();
    assert!(!ctx.has_requested_repaint());

    // Headless click on the older conversation row must emit LoadConversation.
    let click_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        "Conversation Older Sidebar Thread",
    );
    assert!(matches!(
        click_cmds.as_slice(),
        [AppCommand::LoadConversation { conversation_id }] if conversation_id == &conv_older
    ));

    // Select the newest conversation so its contextual rename/delete actions reveal cleanly.
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: kestrel_core::domain::ConversationRecord {
            id: conv_newest.clone(),
            title: "Newest Sidebar Thread".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: kestrel_core::domain::SamplingParams::default(),
            archived: false,
            created_at: 200,
            updated_at: 300,
        },
        messages: Vec::new(),
    });

    // Headless inline rename flow: click Rename button -> update draft -> click Save -> RenameConversation.
    let _ = click_accesskit_button(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        "Rename Newest Sidebar Thread",
    );
    assert!(state.sidebar_renaming.is_some());
    if let Some((_, ref mut draft)) = state.sidebar_renaming {
        *draft = "Renamed Via Sidebar".into();
    }
    let rename_cmds = click_accesskit_button(
        &ctx,
        &mut state,
        &info,
        &mut time_secs,
        "Save conversation rename",
    );
    assert!(matches!(
        rename_cmds.as_slice(),
        [AppCommand::RenameConversation { conversation_id, title }]
            if conversation_id == &conv_newest && title == "Renamed Via Sidebar"
    ));

    state.request_delete_conversation(conv_newest.clone(), "Renamed Via Sidebar".into());
    assert!(matches!(
        state.pending_confirmation,
        Some(kestrel_ui::PendingConfirmation::DeleteConversation { .. })
    ));
    let mut confirm_cmds = Vec::new();
    state.confirm_pending_action(&mut confirm_cmds);
    assert!(matches!(
        confirm_cmds.as_slice(),
        [AppCommand::DeleteConversation { conversation_id }] if conversation_id == &conv_newest
    ));
    assert!(state.pending_confirmation.is_none());
}

#[test]
fn inference_settings_tab_persists_default_sampling_and_system_prompt() {
    let mut state = UiViewState::default();
    state.open_settings(SettingsTab::Inference);
    assert_eq!(
        state.active_view,
        ActiveView::Settings(SettingsTab::Inference)
    );

    state.inference_system_prompt_draft = "Answer concisely in Rust.".into();
    state.inference_temperature_draft = "0.4".into();
    state.inference_top_p_draft = "0.9".into();
    state.inference_max_tokens_draft = "1024".into();

    let mut cmds = Vec::new();
    state.save_inference_defaults(&mut cmds);
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        AppCommand::UpdateSettings(settings) => {
            assert_eq!(settings.default_system_prompt, "Answer concisely in Rust.");
            assert!((settings.default_sampling.temperature.unwrap() - 0.4).abs() < 1e-4);
            assert!((settings.default_sampling.top_p.unwrap() - 0.9).abs() < 1e-4);
            assert_eq!(settings.default_sampling.max_tokens, Some(1024));
        }
        other => panic!("expected UpdateSettings, got {other:?}"),
    }
}

#[test]
fn compact_320x240_with_open_sidebar_settles_without_idle_repaints() {
    let ctx = egui::Context::default();
    let (info, _opened) = test_launch_info();
    let mut state = UiViewState::default();
    state.settings.sidebar_collapsed = false;
    state.settings.font_scale = 1.40;
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: state.settings.clone(),
        conversations: vec![ConversationSummary {
            id: ConversationId::new("c-compact"),
            title: "Compact Thread Title".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade-local")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: None,
            archived: false,
            created_at: 10,
            updated_at: 20,
        }],
        providers: vec![sample_lemonade_provider_config()],
    });

    let compact_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 240.0));
    let mut time_secs = 0.0_f64;

    for view in [
        ActiveView::Home,
        ActiveView::Models,
        ActiveView::Providers,
        ActiveView::Settings(SettingsTab::Appearance),
    ] {
        state.active_view = view;
        for _ in 0..6 {
            let mut raw = egui::RawInput {
                screen_rect: Some(compact_rect),
                time: Some(time_secs),
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .inner_rect = Some(compact_rect);
            time_secs += 0.5;
            let mut out = ctx.run_ui(raw, |ui| {
                render_shell(ui, &mut state, &info, &mut |_| {});
            });
            out.textures_delta.clear();
        }
        assert!(
            !ctx.has_requested_repaint(),
            "compact 320x240 view {view:?} with open sidebar requested idle repaint: {:?}",
            ctx.repaint_causes()
        );
    }
}
