use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    CapabilitySupport, ModelCapabilities, ModelCapabilityOverrides, ModelId, ModelInfo,
    ModelUserSettings, ProviderConfig, ProviderId, ProviderKind, ProviderStatus, SamplingParams,
    SecretRef,
};
use kestrel_core::events::{AppCommand, ControlEvent, ProviderSecretUpdate};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, ProviderPreset, ProviderSecretMode, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m5-ui"),
        config_path: PathBuf::from("/tmp/kestrel-m5-ui/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: true,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn lemonade_config() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("lemonade-local"),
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
    }
}

fn openai_config(
    id: &str,
    name: &str,
    base_url: &str,
    allow_insecure_http: bool,
) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new(id),
        kind: ProviderKind::OpenAiCompatible,
        display_name: name.into(),
        base_url: base_url.into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: Some(SecretRef::EnvVar("OPENAI_API_KEY".into())),
        allow_insecure_http,
        custom_headers: BTreeMap::new(),
        custom_models: vec!["manual-gpt".into()],
        request_timeout_secs: Some(60),
        created_at: 2,
        updated_at: 2,
    }
}

fn remote_model(provider_id: &str, id: &str) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new(provider_id),
        display_name: id.into(),
        recipe: None,
        backend: None,
        size_bytes: None,
        downloaded: true,
        loaded: false,
        labels: Vec::new(),
        capabilities: ModelCapabilities {
            supports_assistant_prefill: CapabilitySupport::Unsupported,
            supports_reasoning: CapabilitySupport::Unknown,
            supports_extended_samplers: CapabilitySupport::Unsupported,
            supports_vision: CapabilitySupport::Unknown,
            supports_tools: CapabilitySupport::Unknown,
            supports_structured_output: CapabilitySupport::Unknown,
            context_length: Some(128_000),
        },
    }
}

fn lemonade_model(id: &str, loaded: bool) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: id.into(),
        recipe: Some(kestrel_core::domain::RecipeId::new("llamacpp")),
        backend: None,
        size_bytes: Some(4_000_000_000),
        downloaded: true,
        loaded,
        labels: vec!["reasoning".into()],
        capabilities: ModelCapabilities::default(),
    }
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
    events: Vec<egui::Event>,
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

#[expect(clippy::too_many_arguments)]
fn click_button(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
    time_secs: &mut f64,
    label: &str,
) -> Vec<AppCommand> {
    *time_secs += 0.1;
    let _ = run_frame(ctx, state, info, cache, ime, size, *time_secs, Vec::new());
    *time_secs += 0.1;
    let (out, _) = run_frame(ctx, state, info, cache, ime, size, *time_secs, Vec::new());
    let pos = find_label_center(&out, label)
        .unwrap_or_else(|| panic!("missing button '{label}' in {:?}", collect_labels(&out)));
    let mut all_cmds = Vec::new();
    for events in [
        vec![egui::Event::PointerMoved(pos)],
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    ] {
        *time_secs += 0.05;
        let (_, cmds) = run_frame(ctx, state, info, cache, ime, size, *time_secs, events);
        all_cmds.extend(cmds);
    }
    all_cmds
}

#[test]
fn providers_view_add_preset_insecure_http_guard_sensitive_header_and_secret_buffer_clearing() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Vec2::new(1100.0, 960.0);
    let mut t = 0.0;

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![lemonade_config()],
    });
    state.open_providers();

    // 1. Lemonade built-in does NOT show a Delete Provider button.
    let (lem_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let lem_labels = collect_labels(&lem_out);
    assert!(
        !lem_labels.iter().any(|l| l == "Delete Provider"),
        "Lemonade built-in must not expose Delete Provider"
    );
    assert!(
        lem_labels
            .iter()
            .any(|l| l == "Select provider Lemonade (Local)"),
        "provider selector strip must expose accessible tab label for Lemonade (Local)"
    );
    assert!(
        !lem_out.shapes.iter().any(|clipped| {
            let mut stack = vec![&clipped.shape];
            while let Some(shape) = stack.pop() {
                match shape {
                    egui::Shape::Text(text) if text.galley.text().contains('\u{25cf}') => {
                        return true;
                    }
                    egui::Shape::Vec(children) => stack.extend(children.iter()),
                    _ => {}
                }
            }
            false
        }),
        "provider selector pills must paint vector status dots instead of missing-glyph U+25CF bullets"
    );

    // 2. Click + Add Provider and apply OpenAI preset.
    let _ = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Add Provider",
    );
    assert!(state.new_provider_draft.is_some());
    state.apply_new_provider_preset(ProviderPreset::OpenAi);
    let draft = state.new_provider_draft.as_ref().unwrap();
    assert_eq!(draft.draft_base_url, "https://api.openai.com");
    assert_eq!(draft.draft_api_prefix, "/v1");
    assert_eq!(draft.draft_secret_mode, ProviderSecretMode::EnvVar);
    assert_eq!(draft.draft_env_var, "OPENAI_API_KEY");

    // 3. Entering non-loopback plain http:// displays the insecure HTTP warning and checkbox.
    {
        let draft = state.new_provider_draft.as_mut().unwrap();
        draft.draft_base_url = "http://remote.example.com:8000".into();
        draft.draft_secret_mode = ProviderSecretMode::SessionOnly;
        draft.draft_secret_input = "sk-transient-ui-secret".into();
    }
    t += 0.1;
    let (warn_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let warn_labels = collect_labels(&warn_out);
    assert!(
        warn_labels.iter().any(|l| l.contains("unencrypted HTTP")),
        "expected unencrypted HTTP warning/checkbox in {warn_labels:?}"
    );

    // 4. Adding a sensitive custom header ("X-Api-Key") blocks SaveProvider cleanly.
    {
        let draft = state.new_provider_draft.as_mut().unwrap();
        draft.draft_allow_insecure_http = true;
        draft
            .draft_custom_headers
            .push(("X-Api-Key".into(), "sk-bad".into()));
    }
    let blocked_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Save & Test",
    );
    assert!(
        blocked_cmds.is_empty(),
        "sensitive custom header must block SaveProvider: {blocked_cmds:?}"
    );
    assert!(
        state
            .new_provider_draft
            .as_ref()
            .and_then(|d| d.validation_error.as_deref())
            .is_some_and(|e| e.contains("X-Api-Key"))
    );

    // 5. Replace sensitive header with non-secret X-Title, save -> emits SaveProvider and clears secret buffer immediately!
    {
        let draft = state.new_provider_draft.as_mut().unwrap();
        draft.draft_custom_headers = vec![("X-Title".into(), "Kestrel".into())];
        draft.draft_custom_models = "manual-a, manual-b".into();
    }
    let save_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Save & Test",
    );
    assert_eq!(save_cmds.len(), 1);
    let saved_cfg = match &save_cmds[0] {
        AppCommand::SaveProvider {
            config,
            secret_update,
        } => {
            assert_eq!(config.kind, ProviderKind::OpenAiCompatible);
            assert!(config.allow_insecure_http);
            assert_eq!(config.custom_models, vec!["manual-a", "manual-b"]);
            assert_eq!(
                config.custom_headers.get("X-Title").map(String::as_str),
                Some("Kestrel")
            );
            assert_eq!(
                secret_update,
                &ProviderSecretUpdate::SetSessionOnly("sk-transient-ui-secret".into())
            );
            config.clone()
        }
        other => panic!("expected SaveProvider, got {other:?}"),
    };
    assert!(
        state
            .new_provider_draft
            .as_ref()
            .is_none_or(|d| d.draft_secret_input.is_empty()),
        "raw secret input must be cleared from UI state immediately after submit"
    );

    // 6. Fold saved insecure provider -> closes draft, renders "Insecure HTTP" badge and Delete Provider confirmation modal.
    let saved_id = saved_cfg.id.clone();
    state.apply_control_event(ControlEvent::ProviderConfigSaved(saved_cfg));
    assert!(state.new_provider_draft.is_none());
    t += 0.1;
    let (saved_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let saved_labels = collect_labels(&saved_out);
    assert!(
        saved_labels.iter().any(|l| l.contains("Insecure HTTP")),
        "expected Insecure HTTP badge in {saved_labels:?}"
    );

    let del_open_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Delete Provider",
    );
    assert!(
        del_open_cmds.is_empty(),
        "Delete Provider must open modal first"
    );
    let del_confirm_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Confirm Delete Provider",
    );
    assert!(matches!(
        del_confirm_cmds.as_slice(),
        [AppCommand::DeleteProvider { provider_id }] if provider_id == &saved_id
    ));
}

#[test]
fn models_view_remote_options_drawer_preserves_sampling_and_wires_extended_samplers() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Vec2::new(1100.0, 820.0);
    let mut t = 0.0;

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![
            lemonade_config(),
            openai_config("openai-1", "OpenAI", "https://api.openai.com", false),
        ],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![lemonade_model("Gemma-4-E4B-it-GGUF", true)],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("openai-1"),
        models: vec![remote_model("openai-1", "gpt-4o-mini")],
    });

    state.active_view = ActiveView::Models;
    state.models_selected_provider_id = Some(ProviderId::new("openai-1"));

    t += 0.1;
    let (models_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let labels = collect_labels(&models_out);
    assert!(labels.iter().any(|l| l.contains("gpt-4o-mini")));
    assert!(
        !labels.iter().any(|l| l == "Filter models: Loaded"),
        "remote provider must hide Lemonade-only Loaded filter tab"
    );
    assert!(
        !labels.iter().any(|l| l.starts_with("Load gpt-4o-mini")),
        "remote provider must not expose Load button"
    );

    // Open remote Options drawer and hydrate existing ModelUserSettings with non-edited fields.
    let open_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Options for gpt-4o-mini",
    );
    assert!(open_cmds.iter().any(|c| matches!(
        c,
        AppCommand::LoadModelOptions { provider_id, model_id }
            if provider_id.as_str() == "openai-1" && model_id.as_str() == "gpt-4o-mini"
    )));

    state.apply_control_event(ControlEvent::ModelOptionsLoaded {
        provider_id: ProviderId::new("openai-1"),
        model_id: ModelId::new("gpt-4o-mini"),
        server_options: None,
        user_settings: Some(ModelUserSettings {
            provider_id: ProviderId::new("openai-1"),
            model_id: ModelId::new("gpt-4o-mini"),
            context_length_override: Some(128_000),
            sampling_params: SamplingParams {
                temperature: Some(0.6),
                frequency_penalty: Some(0.3),
                presence_penalty: Some(0.2),
                stop: vec!["END".into()],
                ..Default::default()
            },
            capability_overrides: ModelCapabilityOverrides::default(),
            updated_at: 5,
        }),
    });

    t += 0.1;
    let (drawer_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let drawer_labels = collect_labels(&drawer_out);
    assert!(
        !drawer_labels.iter().any(|l| l == "Extra llama.cpp args"),
        "remote Options drawer must hide Lemonade llama.cpp controls"
    );
    assert!(
        !drawer_labels
            .iter()
            .any(|l| l.contains("Reasoning / Thinking")),
        "must not expose decorative Reasoning selector"
    );

    // Enable Extended Samplers -> Top-K/Min-P/Repeat Penalty inputs appear and save preserves frequency/presence/stop.
    {
        let drawer = state.model_options_drawer.as_mut().unwrap();
        drawer.capability_overrides.supports_extended_samplers = Some(CapabilitySupport::Supported);
        drawer.capability_overrides.supports_assistant_prefill = Some(CapabilitySupport::Supported);
        drawer.top_k_draft = "40".into();
        drawer.min_p_draft = "0.05".into();
        drawer.repeat_penalty_draft = "1.1".into();
        drawer.ctx_size_draft = "64000".into();
    }
    t += 0.1;
    let (ext_out, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let ext_labels = collect_labels(&ext_out);
    assert!(
        ext_labels.iter().any(|l| l == "Per-model top_k"),
        "expected Top-K input when Extended Samplers == Supported; labels: {ext_labels:?}"
    );

    let save_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Save model options",
    );
    assert_eq!(save_cmds.len(), 1);
    match &save_cmds[0] {
        AppCommand::SaveModelOptions {
            server_options,
            user_settings,
            ..
        } => {
            assert!(
                server_options.is_none(),
                "remote save must send server_options: None"
            );
            assert_eq!(user_settings.context_length_override, Some(64_000));
            assert_eq!(user_settings.sampling_params.top_k, Some(40));
            assert_eq!(user_settings.sampling_params.min_p, Some(0.05));
            assert_eq!(user_settings.sampling_params.repeat_penalty, Some(1.1));
            assert_eq!(user_settings.sampling_params.frequency_penalty, Some(0.3));
            assert_eq!(user_settings.sampling_params.presence_penalty, Some(0.2));
            assert_eq!(user_settings.sampling_params.stop, vec!["END".to_owned()]);
            assert_eq!(
                user_settings
                    .capability_overrides
                    .supports_extended_samplers,
                Some(CapabilitySupport::Supported)
            );
            assert_eq!(
                user_settings
                    .capability_overrides
                    .supports_assistant_prefill,
                Some(CapabilitySupport::Supported)
            );
        }
        other => panic!("expected SaveModelOptions, got {other:?}"),
    }
}

#[test]
fn chat_picker_lists_multi_provider_models_and_320x240_settles_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut t = 0.0;

    let mut state = UiViewState::default();
    state.settings.font_scale = 1.40;
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: state.settings.clone(),
        conversations: Vec::new(),
        providers: vec![
            lemonade_config(),
            openai_config("openai-1", "OpenAI", "https://api.openai.com", true),
        ],
    });
    state.apply_control_event(ControlEvent::ProviderHealthUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        status: Ok(ProviderStatus {
            healthy: true,
            version: Some("2026.42.1".into()),
            loaded_models: Vec::new(),
            max_loaded_models: None,
        }),
        unreachable_hint: None,
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![lemonade_model("Gemma-4-E4B-it-GGUF", false)],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("openai-1"),
        models: vec![remote_model("openai-1", "gpt-4o-mini")],
    });
    state.select_model(ProviderId::new("openai-1"), ModelId::new("gpt-4o-mini"));

    // Home view shows OpenAI / gpt-4o-mini selected without [Loaded] (verified in AccessKit value & open popup) and sidebar shows +1 remote.
    let (home_out, home_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1100.0, 720.0),
        t,
        Vec::new(),
    );
    assert!(home_cmds.is_empty(), "selecting remote model must be lazy");
    let home_labels = collect_labels(&home_out);
    let combo_value = home_out
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|u| {
            u.nodes.iter().find_map(|(_, n)| {
                (n.label() == Some("Model selector"))
                    .then(|| n.value().map(str::to_owned))
                    .flatten()
            })
        })
        .unwrap_or_default();
    assert!(
        combo_value.contains("OpenAI")
            && combo_value.contains("gpt-4o-mini")
            && !combo_value.contains("[Loaded]"),
        "expected remote model value without [Loaded], got '{combo_value}'"
    );
    assert!(
        home_labels.iter().any(|l| l.contains("+1 remote")),
        "expected sidebar +1 remote status suffix in {home_labels:?}"
    );

    // Compact 320x240 @ 1.40x across Providers, Models (with remote Options drawer), and Home settles to zero idle repaints.
    let compact = Vec2::new(320.0, 240.0);
    state.open_model_options(
        ProviderId::new("openai-1"),
        ModelId::new("gpt-4o-mini"),
        &mut Vec::new(),
    );
    for view in [ActiveView::Providers, ActiveView::Models, ActiveView::Home] {
        state.active_view = view;
        if view == ActiveView::Models {
            state.models_selected_provider_id = Some(ProviderId::new("openai-1"));
        }
        for _ in 0..6 {
            t += 0.5;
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
            "compact 320x240 view {view:?} requested continuous repaint: {:?}",
            ctx.repaint_causes()
        );
    }
}

#[test]
fn m5_review_fixes_clear_password_undoer_disabled_selection_and_redact_debug() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Vec2::new(1100.0, 960.0);
    let mut t = 0.0;

    let mut state = UiViewState::default();
    let mut remote_cfg = openai_config("openai-1", "OpenAI", "https://api.openai.com", false);
    remote_cfg
        .custom_headers
        .insert("X-Title".into(), "private-header-val-42".into());
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![lemonade_config(), remote_cfg.clone()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("openai-1"),
        models: vec![remote_model("openai-1", "gpt-4o-mini")],
    });

    // 1. ProviderUiState / UiViewState Debug MUST redact draft_secret_input and draft_custom_headers values.
    {
        let p = state
            .providers
            .get_mut(&ProviderId::new("openai-1"))
            .unwrap();
        p.draft_secret_mode = ProviderSecretMode::SessionOnly;
        p.draft_secret_input = "sk-ui-debug-secret-777".into();
    }
    let state_dbg = format!("{state:?}");
    assert!(
        !state_dbg.contains("sk-ui-debug-secret-777"),
        "draft_secret_input leaked in UiViewState Debug"
    );
    assert!(
        !state_dbg.contains("private-header-val-42"),
        "draft_custom_headers value leaked in UiViewState Debug"
    );

    // 2. Typing into password TextEdit, saving, and pressing Ctrl+Z must NOT restore cleared secret!
    state.open_providers();
    state.active_provider_id = Some(ProviderId::new("openai-1"));
    t += 0.1;
    let (out_pwd, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        t,
        Vec::new(),
    );
    let pwd_pos = find_label_center(&out_pwd, "Session-only API key")
        .expect("Session-only API key input present");
    // Focus password input and type a character so egui TextEditState runs its undoer path.
    for events in [
        vec![
            egui::Event::PointerMoved(pwd_pos),
            egui::Event::PointerButton {
                pos: pwd_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos: pwd_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        vec![egui::Event::Text("X".into())],
    ] {
        t += 0.05;
        let _ = run_frame(
            &ctx, &mut state, &info, &mut cache, &mut ime, screen, t, events,
        );
    }
    // Save clears draft_secret_input.
    let save_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        &mut t,
        "Save & Test",
    );
    assert_eq!(save_cmds.len(), 1);
    assert!(
        state
            .providers
            .get(&ProviderId::new("openai-1"))
            .unwrap()
            .draft_secret_input
            .is_empty()
    );
    // Focus password input again and press Ctrl+Z -> draft_secret_input MUST remain empty!
    for events in [
        vec![
            egui::Event::PointerMoved(pwd_pos),
            egui::Event::PointerButton {
                pos: pwd_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos: pwd_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        vec![egui::Event::Key {
            key: egui::Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }],
    ] {
        t += 0.05;
        let _ = run_frame(
            &ctx, &mut state, &info, &mut cache, &mut ime, screen, t, events,
        );
    }
    assert!(
        state
            .providers
            .get(&ProviderId::new("openai-1"))
            .unwrap()
            .draft_secret_input
            .is_empty(),
        "Ctrl+Z in password field must never restore previously cleared API key"
    );

    // 3. Disabling a provider via ProviderConfigSaved clears stale selected_model and model_options_drawer.
    state.select_model(ProviderId::new("openai-1"), ModelId::new("gpt-4o-mini"));
    state.open_model_options(
        ProviderId::new("openai-1"),
        ModelId::new("gpt-4o-mini"),
        &mut Vec::new(),
    );
    state.models_selected_provider_id = Some(ProviderId::new("openai-1"));

    let mut disabled = remote_cfg;
    disabled.enabled = false;
    state.apply_control_event(ControlEvent::ProviderConfigSaved(disabled));
    assert_eq!(
        state.selected_model, None,
        "disabling a provider must clear stale selected_model"
    );
    assert!(
        state.model_options_drawer.is_none(),
        "disabling a provider must close stale model_options_drawer"
    );
    assert_eq!(state.models_selected_provider_id, None);
}
