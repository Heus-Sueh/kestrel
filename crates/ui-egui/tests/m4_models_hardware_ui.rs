use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Context, Event, Modifiers, PointerButton, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    BackendDescriptor, BackendId, CapabilitySupport, GpuDeviceInfo, ModelCapabilities, ModelId,
    ModelInfo, ModelServerOptions, ModelUserSettings, ProviderConfig, ProviderId, ProviderKind,
    PullProgressEvent, RecipeBackends, RecipeId, SamplingParams, StorageInfo, SystemInfo,
    SystemStats,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::render_shell_with_cache;
use kestrel_ui::{
    ActiveView, MarkdownBlockCache, ModelsFilterTab, SettingsTab, UiLaunchInfo, UiViewState,
};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m4-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m4-ui-test/settings.toml"),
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

fn make_model(id: &str, downloaded: bool, loaded: bool, size_gb: f64) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: id.to_owned(),
        recipe: Some(RecipeId::new("llamacpp")),
        backend: Some(BackendId::new("vulkan")),
        size_bytes: Some((size_gb * 1024.0 * 1024.0 * 1024.0) as u64),
        downloaded,
        loaded,
        labels: vec!["chat".into(), "llamacpp".into()],
        capabilities: ModelCapabilities {
            supports_assistant_prefill: CapabilitySupport::Supported,
            context_length: Some(8192),
            ..Default::default()
        },
    }
}

fn sample_system_info() -> SystemInfo {
    SystemInfo {
        os: Some("Linux-7.2.15 (Omarchy 4.5.0)".into()),
        cpu: Some("Intel(R) Core(TM) i7-8700K".into()),
        total_ram_bytes: Some(16_700_000_000),
        gpus: vec![GpuDeviceInfo {
            name: "AMD Radeon RX 7600 (gfx1102)".into(),
            vendor: "amd_gpu".into(),
            family: Some("gfx1102".into()),
            vram_bytes: Some(8_589_934_592),
            virtual_mem_bytes: Some(8_375_186_227),
            integrated: Some(false),
            available: true,
        }],
        model_storage: Some(StorageInfo {
            path: "/home/heus/.cache/huggingface/hub".into(),
            free_bytes: 204_217_896_960,
            used_bytes: 305_725_583_360,
            total_bytes: 509_943_480_320,
        }),
        recipes: vec![RecipeBackends {
            recipe: RecipeId::new("llamacpp"),
            backends: vec![
                BackendDescriptor {
                    backend: BackendId::new("vulkan"),
                    state: "installed".into(),
                    tier: None,
                    devices: vec!["amd_gpu".into(), "cpu".into()],
                    extra: Default::default(),
                },
                BackendDescriptor {
                    backend: BackendId::new("rocm-preview"),
                    state: "installable".into(),
                    tier: None,
                    devices: vec!["amd_gpu".into()],
                    extra: Default::default(),
                },
            ],
        }],
        raw: Default::default(),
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
    ime: &mut bool,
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
            render_shell_with_cache(ui, state, info, cache, ime, &mut |c| cmds.push(c));
        },
    );
    out.textures_delta.clear();
    (out, cmds)
}

fn click_button(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    screen: Vec2,
    label: &str,
) -> Vec<AppCommand> {
    let (out, _) = run_frame(ctx, state, info, cache, ime, screen, Vec::new());
    let pos = find_label_center(&out, label).unwrap_or_else(|| {
        panic!(
            "AccessKit button '{label}' not found; labels: {:?}",
            collect_labels(&out)
        )
    });
    let (_, cmds) = run_frame(
        ctx,
        state,
        info,
        cache,
        ime,
        screen,
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    cmds
}

#[test]
fn models_view_filters_catalog_shows_pull_progress_options_and_reload_badge() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Vec2::new(1200.0, 820.0);

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![lemonade_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![
            make_model("Gemma-4-E4B-it-GGUF", true, true, 5.56),
            make_model("Llama-3.2-3B", true, false, 2.10),
            make_model("Qwen3-8B-Catalog", false, false, 4.90),
        ],
    });
    state.apply_control_event(ControlEvent::SystemInfoUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        info: Ok(sample_system_info()),
    });

    // 1. Navigate to Models view -> shows all 3 models, filters Installed / Loaded / Search cleanly.
    let mut nav_cmds = Vec::new();
    state.open_models(&mut nav_cmds);
    assert_eq!(state.active_view, ActiveView::Models);
    assert!(nav_cmds.iter().any(|c| matches!(
        c,
        AppCommand::RefreshModels {
            filter: kestrel_core::domain::ModelListFilter::AllCatalog,
            ..
        }
    )));

    let (out_all, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    let labels_all = collect_labels(&out_all);
    assert!(labels_all.iter().any(|l| l.contains("Gemma-4-E4B-it-GGUF")));
    assert!(labels_all.iter().any(|l| l.contains("Qwen3-8B-Catalog")));

    state.models_filter = ModelsFilterTab::Loaded;
    let (out_loaded, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    let labels_loaded = collect_labels(&out_loaded);
    assert!(
        labels_loaded
            .iter()
            .any(|l| l.contains("Gemma-4-E4B-it-GGUF"))
    );
    assert!(!labels_loaded.iter().any(|l| l.contains("Qwen3-8B-Catalog")));

    // 2. Pull available model -> emits PullModel; progress shows % & Cancel -> Cancel emits CancelPull.
    state.models_filter = ModelsFilterTab::All;
    let pull_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Download Qwen3-8B-Catalog",
    );
    assert!(pull_cmds.iter().any(|c| matches!(
        c,
        AppCommand::PullModel { request, .. } if request.model_id.as_str() == "Qwen3-8B-Catalog"
    )));

    state.apply_control_event(ControlEvent::ModelPullProgress {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("Qwen3-8B-Catalog"),
        event: PullProgressEvent {
            status: "downloading".into(),
            download_id: Some("dl-55".into()),
            file: Some("qwen3.gguf".into()),
            downloaded_bytes: Some(500_000_000),
            total_bytes: Some(1_000_000_000),
            percent: Some(50.0),
            done: false,
        },
    });
    let cancel_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Cancel download Qwen3-8B-Catalog",
    );
    assert!(cancel_cmds.iter().any(|c| matches!(
        c,
        AppCommand::CancelPull { model_id, .. } if model_id.as_str() == "Qwen3-8B-Catalog"
    )));

    // 3. Delete opens confirmation modal (never deletes immediately); clicking "Confirm Delete Model" emits DeleteModel { confirm: true }.
    let del_click_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Delete Llama-3.2-3B",
    );
    assert!(
        del_click_cmds.is_empty(),
        "Delete click must open confirmation modal first"
    );
    assert!(state.pending_confirmation.is_some());
    let confirm_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Confirm Delete Model",
    );
    assert!(matches!(
        confirm_cmds.as_slice(),
        [AppCommand::DeleteModel { model_id, confirm: true, .. }] if model_id.as_str() == "Llama-3.2-3B"
    ));

    // 4. Open Options drawer on loaded model -> emits LoadModelOptions; exposes unknown open backend "rocm-preview"; saving flags "Reload to apply".
    let opts_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Options for Gemma-4-E4B-it-GGUF",
    );
    assert!(opts_cmds.iter().any(|c| matches!(
        c,
        AppCommand::LoadModelOptions { model_id, .. } if model_id.as_str() == "Gemma-4-E4B-it-GGUF"
    )));

    state.apply_control_event(ControlEvent::ModelOptionsLoaded {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
        server_options: Some(ModelServerOptions {
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            recipe: Some(RecipeId::new("llamacpp")),
            ctx_size: Some(8192),
            resolved_ctx_size: Some(8192),
            backend: Some(BackendId::new("rocm-preview")),
            device: Some(String::new()),
            extra_args: Some("--parallel 1".into()),
            merge_args: Some(true),
            saved: Default::default(),
            defaults: Default::default(),
        }),
        user_settings: None,
    });
    let (out_opts, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    let opts_labels = collect_labels(&out_opts);
    assert!(
        opts_labels.iter().any(|l| l.contains("rocm-preview")),
        "Options drawer must preserve unknown server-advertised backend verbatim; labels: {opts_labels:?}"
    );

    let save_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Save model options",
    );
    assert!(save_cmds.iter().any(|c| matches!(
        c,
        AppCommand::SaveModelOptions { model_id, .. } if model_id.as_str() == "Gemma-4-E4B-it-GGUF"
    )));

    state.apply_control_event(ControlEvent::ModelOptionsSaved {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
        reload_required: true,
        user_settings: ModelUserSettings {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            context_length_override: Some(8192),
            sampling_params: SamplingParams::default(),
            capability_overrides: Default::default(),
            updated_at: 100,
        },
    });
    let (out_reload, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    let reload_labels = collect_labels(&out_reload);
    assert!(
        reload_labels.iter().any(|l| l.contains("Reload to apply")),
        "saving options on loaded model must display 'Reload to apply' badge; labels: {reload_labels:?}"
    );

    // 5. Clicking "Reload Now" emits a SINGLE serialized AppCommand::ReloadModel (never racing UnloadModel+LoadModel).
    let reload_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "Reload Gemma-4-E4B-it-GGUF to apply options",
    );
    assert!(matches!(
        reload_cmds.as_slice(),
        [AppCommand::ReloadModel { model_id, .. }] if model_id.as_str() == "Gemma-4-E4B-it-GGUF"
    ));

    // 6. Per-model ModelLoadState::Failed renders inline error in Models view.
    state.apply_control_event(ControlEvent::ModelLoadStateChanged {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        state: kestrel_core::domain::ModelLoadState::Failed("GPU OOM".into()),
    });
    let (out_fail, _) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    assert!(
        collect_labels(&out_fail)
            .iter()
            .any(|l| l.contains("Lifecycle error: GPU OOM")),
        "Models view must display inline per-model lifecycle failure"
    );

    // 7. Clearing Context Size clears context_length_override to None, and ModelOptionsSaveFailed unwedges drawer.
    if let Some(drawer) = state.model_options_drawer.as_mut() {
        drawer.ctx_size_draft.clear();
    }
    let mut clear_cmds = Vec::new();
    state.save_model_options_draft(&mut clear_cmds);
    assert!(matches!(
        clear_cmds.as_slice(),
        [AppCommand::SaveModelOptions { user_settings, .. }] if user_settings.context_length_override.is_none()
    ));
    assert!(state.model_options_drawer.as_ref().unwrap().saving);
    state.apply_control_event(ControlEvent::ModelOptionsSaveFailed {
        provider_id: ProviderId::new("lemonade-local"),
        model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
        error: "rejected by server".into(),
    });
    let drawer = state.model_options_drawer.as_ref().unwrap();
    assert!(!drawer.saving, "save failure must unwedge drawer");
    assert_eq!(
        drawer.validation_error.as_deref(),
        Some("rejected by server")
    );
}

#[test]
fn hardware_tab_toggles_visible_telemetry_and_renders_open_backends() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let screen = Vec2::new(1200.0, 820.0);

    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: Default::default(),
        conversations: Vec::new(),
        providers: vec![lemonade_config()],
    });

    // Opening Settings(Hardware) must emit SetHardwareTelemetryVisible { visible: true }.
    state.open_settings(SettingsTab::Hardware);
    let (_, enter_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    assert!(
        enter_cmds.iter().any(|c| matches!(
            c,
            AppCommand::SetHardwareTelemetryVisible { visible: true, .. }
        )),
        "entering Hardware tab must enable visible-only telemetry polling; got {enter_cmds:?}"
    );

    // Folding SystemInfo + SystemStats renders GPU, VRAM, storage, and open backends.
    state.apply_control_event(ControlEvent::SystemInfoUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        info: Ok(sample_system_info()),
    });
    state.apply_control_event(ControlEvent::SystemStatsUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        stats: Ok(SystemStats {
            cpu_percent: Some(14.5),
            gpu_percent: Some(32.0),
            vram_used_bytes: Some(5_164_286_771),
            vram_total_bytes: None,
            ram_used_bytes: Some(6_335_076_762),
            raw: Default::default(),
        }),
    });

    let (hw_out, idle_cmds) = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        Vec::new(),
    );
    assert!(
        !idle_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::SetHardwareTelemetryVisible { .. })),
        "staying on Hardware tab must not spam SetHardwareTelemetryVisible every frame"
    );
    let hw_labels = collect_labels(&hw_out);
    assert!(hw_labels.iter().any(|l| l.contains("AMD Radeon RX 7600")));
    assert!(hw_labels.iter().any(|l| l.contains("rocm-preview")));

    // Leaving Hardware tab by clicking "General settings tab" must immediately emit SetHardwareTelemetryVisible { visible: false }.
    let leave_cmds = click_button(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        screen,
        "General settings tab",
    );
    assert!(
        leave_cmds.iter().any(|c| matches!(
            c,
            AppCommand::SetHardwareTelemetryVisible { visible: false, .. }
        )),
        "leaving Hardware tab via General tab must immediately stop telemetry polling; got {leave_cmds:?}"
    );
}

#[test]
fn compact_viewport_models_and_hardware_scroll_without_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let compact = Vec2::new(320.0, 240.0);

    let mut state = UiViewState::default();
    state.settings.sidebar_collapsed = true;
    state.settings.font_scale = 1.40;
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: state.settings.clone(),
        conversations: Vec::new(),
        providers: vec![lemonade_config()],
    });
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: ProviderId::new("lemonade-local"),
        models: vec![make_model("Gemma-4-E4B-it-GGUF", true, true, 5.56)],
    });
    state.apply_control_event(ControlEvent::SystemInfoUpdated {
        provider_id: ProviderId::new("lemonade-local"),
        info: Ok(sample_system_info()),
    });

    // Models view at 320x240 @ 1.40x settles to zero idle repaints.
    state.active_view = ActiveView::Models;
    for step in 0..6 {
        let mut out = ctx.run_ui(
            RawInput {
                time: Some(step as f64 * 0.5),
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), compact)),
                ..Default::default()
            },
            |ui| {
                render_shell_with_cache(ui, &mut state, &info, &mut cache, &mut ime, &mut |_| {});
            },
        );
        out.textures_delta.clear();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "compact Models view requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );

    // Hardware tab at 320x240 @ 1.40x settles to zero idle repaints.
    state.open_settings(SettingsTab::Hardware);
    for step in 6..12 {
        let mut out = ctx.run_ui(
            RawInput {
                time: Some(step as f64 * 0.5),
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), compact)),
                ..Default::default()
            },
            |ui| {
                render_shell_with_cache(ui, &mut state, &info, &mut cache, &mut ime, &mut |_| {});
            },
        );
        out.textures_delta.clear();
    }
    assert!(
        !ctx.has_requested_repaint(),
        "compact Hardware tab requested continuous repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn model_options_loaded_does_not_resurrect_closed_drawer() {
    let mut state = UiViewState::default();
    let provider_id = ProviderId::new("lemonade-local");
    let model_id = ModelId::new("Gemma-4-E4B-it-GGUF");

    // Drawer is closed (None) when a late ModelOptionsLoaded event arrives.
    assert!(state.model_options_drawer.is_none());
    state.apply_control_event(ControlEvent::ModelOptionsLoaded {
        provider_id: provider_id.clone(),
        model_id: model_id.clone(),
        server_options: Some(ModelServerOptions {
            model_id: model_id.clone(),
            recipe: Some(RecipeId::new("llamacpp")),
            ctx_size: Some(8192),
            resolved_ctx_size: Some(8192),
            backend: Some(BackendId::new("vulkan")),
            device: None,
            extra_args: None,
            merge_args: None,
            saved: Default::default(),
            defaults: Default::default(),
        }),
        user_settings: None,
    });
    assert!(
        state.model_options_drawer.is_none(),
        "late ModelOptionsLoaded must not reopen a closed options drawer"
    );

    // Also verify a mismatched model response does not clobber a different open drawer.
    let mut cmds = Vec::new();
    state.open_model_options(provider_id.clone(), ModelId::new("Other-Model"), &mut cmds);
    state.apply_control_event(ControlEvent::ModelOptionsLoaded {
        provider_id,
        model_id,
        server_options: None,
        user_settings: None,
    });
    let drawer = state.model_options_drawer.as_ref().expect("drawer open");
    assert_eq!(drawer.model_id.as_str(), "Other-Model");
    assert!(
        drawer.loading,
        "stale ModelOptionsLoaded for another model must not clear loading on active drawer"
    );
}
