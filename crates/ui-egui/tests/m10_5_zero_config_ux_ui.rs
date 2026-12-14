//! M10.5 UI tests proving Simplicity-First UX Principle:
//! - Default Simple Mode (`advanced_mode == false`): clean sidebar, zero-config 1-click starter
//!   model onboarding, friendly error translation, hidden technical diagnostics, 0 idle repaints.
//! - Progressive Disclosure (`advanced_mode == true`): unlocks Providers, Skills, Context Inspector,
//!   and developer controls cleanly with 0 idle repaints.

use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, AssistantId, AssistantProfile, HostHardwareProfile, ManagedRuntimeStatus,
    RuntimeLifecycleState, SamplingParams, SkillRecord, SkillScope,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::UiViewState;

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m10-5-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m10-5-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

#[test]
fn m10_5_simple_chat_exposes_assistant_choice_and_skill_autocomplete_without_authoring_nav() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.assistants.push(AssistantProfile {
        id: AssistantId::new("rust-reviewer"),
        name: "Rust Reviewer".into(),
        description: "Review Rust code".into(),
        system_prompt: "Review Rust carefully".into(),
        default_provider_id: None,
        default_model_id: None,
        params: SamplingParams::default(),
        created_at: 1,
        updated_at: 1,
    });
    state.apply_control_event(ControlEvent::SkillsUpdated(vec![SkillRecord {
        id: SkillRecord::scoped_id(&SkillScope::Global, "rust-audit"),
        slug: "rust-audit".into(),
        name: "Rust Audit".into(),
        description: "Audit Rust changes".into(),
        scope: SkillScope::Global,
        source_dir: String::new(),
        body: "Check for unsafe code".into(),
        tags: Vec::new(),
        references: Vec::new(),
        enabled: true,
        updated_at: 1,
    }]));
    state.active_chat.composer_text = "@rust".into();

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let labels = collect_labels(&out);

    assert!(
        labels
            .iter()
            .any(|label| label == "Start chat with assistant Rust Reviewer"),
        "Simple Mode should let a new chat start with an assistant: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "Use skill @rust-audit"),
        "typing @rust should suggest enabled skills: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "Skills")
            && labels.iter().any(|label| label == "Assistants"),
        "Simple Mode keeps Skills and Assistants accessible in navigation: {labels:?}"
    );
    assert!(
        !labels.iter().any(|label| label == "Providers"),
        "Simple Mode still keeps technical Providers out of navigation: {labels:?}"
    );
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1240.0, 820.0),
            )),
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| emitted.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, emitted)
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

#[test]
fn m10_5_simple_mode_first_run_onboarding_and_progressive_disclosure_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(), // advanced_mode == false (Simple Mode default!)
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    assert!(!state.settings.advanced_mode);

    state.apply_control_event(ControlEvent::HostHardwareDetected(HostHardwareProfile {
        total_ram_gib: 16.0,
        gpu_name: Some("Vulkan GPU".into()),
        vram_gib: Some(8.0),
        recommended_backend: "vulkan".into(),
    }));
    state.apply_control_event(ControlEvent::ManagedRuntimeStatusUpdated(
        ManagedRuntimeStatus {
            state: RuntimeLifecycleState::RunningManaged,
            endpoint_url: "http://127.0.0.1:13305".into(),
            backend: "vulkan".into(),
            binary_path: Some("/opt/lemond".into()),
            message: "Local AI engine ready.".into(),
            can_restart: true,
        },
    ));
    state.apply_control_event(ControlEvent::SkillsUpdated(vec![SkillRecord {
        id: SkillRecord::scoped_id(&SkillScope::Global, "rust-audit"),
        slug: "rust-audit".into(),
        name: "Rust Audit".into(),
        description: "Audit".into(),
        scope: SkillScope::Global,
        source_dir: String::new(),
        body: "Audit body".into(),
        tags: Vec::new(),
        references: Vec::new(),
        enabled: true,
        updated_at: 1,
    }]));

    // Technical socket error is translated to calm human guidance in Simple Mode,
    // and clears automatically once the local engine connects cleanly.
    state.apply_control_event(ControlEvent::ErrorBanner(
        "ECONNREFUSED connecting to 127.0.0.1:13305".into(),
    ));
    assert!(
        state
            .error_banner
            .as_deref()
            .is_some_and(|m| m.contains("Restart Engine"))
    );
    state.apply_control_event(ControlEvent::ProviderHealthUpdated {
        provider_id: kestrel_core::domain::ProviderId::new("lemonade-local"),
        status: Ok(kestrel_core::domain::ProviderStatus {
            healthy: true,
            version: Some("1.0".into()),
            loaded_models: Vec::new(),
            max_loaded_models: None,
        }),
        unreachable_hint: None,
    });
    assert!(
        state.error_banner.is_none(),
        "stale local-engine connection error banner must clear automatically once provider connects"
    );

    // 1. Simple Mode hides technical nav & composer clutter, and shows 1-click Starter Onboarding!
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_simple, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let simple_labels = collect_labels(&out_simple);
    assert!(
        simple_labels
            .iter()
            .any(|l| l == "Download starter model Balanced"),
        "Simple Mode empty Home must expose 1-click starter model CTA: {simple_labels:?}"
    );
    assert!(
        simple_labels.iter().any(|l| l == "Assistants"),
        "Simple Mode sidebar must keep Assistants accessible"
    );
    assert!(
        simple_labels.iter().any(|l| l == "Skills"),
        "Simple Mode sidebar must keep Skills accessible"
    );
    assert!(
        !simple_labels.iter().any(|l| l == "Providers"),
        "Simple Mode sidebar must hide Providers"
    );
    assert!(
        !simple_labels.iter().any(|l| l == "Insert skill mention"),
        "Simple Mode composer must hide technical @Skill control"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "Simple Mode onboarding must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    // 2. Clicking 1-click starter install dispatches InstallStarterModel cleanly.
    let recs = state.starter_model_recommendations();
    let mut cmds = Vec::new();
    state.install_starter_model(recs[1].model_id.clone(), &mut cmds);
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::InstallStarterModel { model_id, .. }] if model_id == &recs[1].model_id
    ));

    // 3. Enabling Progressive Disclosure (`set_advanced_mode(true)`) unlocks Providers & @Skill.
    let update_cmd = state.set_advanced_mode(true);
    assert!(matches!(
        update_cmd,
        AppCommand::UpdateSettings(s) if s.advanced_mode
    ));
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_adv, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let adv_labels = collect_labels(&out_adv);
    assert!(
        adv_labels.iter().any(|l| l == "Providers"),
        "Advanced Mode must unlock Providers in sidebar"
    );
    assert!(
        adv_labels.iter().any(|l| l == "Insert skill mention"),
        "Advanced Mode must unlock @Skill in composer"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "Advanced Mode must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn m10_5_single_installed_model_auto_defaults_and_shows_loading_progress_on_first_send() {
    use kestrel_core::domain::{
        ConversationId, ConversationRecord, Message, MessageId, MessageRole, MessageStatus,
        ModelCapabilities, ModelId, ModelInfo, ModelLoadState, ProviderConfig, ProviderId,
        ProviderKind, SamplingParams,
    };

    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    let pid = ProviderId::new("lemonade-local");
    let mid = ModelId::new("gemma-4-e4b");
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: vec![ProviderConfig {
            id: pid.clone(),
            kind: ProviderKind::Lemonade,
            display_name: "Lemonade Local".into(),
            base_url: "http://127.0.0.1:13305".into(),
            api_prefix: "/v1".into(),
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: Default::default(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            enabled: true,
            created_at: 1,
            updated_at: 1,
        }],
    });

    // 1. Listing a single installed/downloaded model automatically makes it the default without emitting LoadModel.
    state.apply_control_event(ControlEvent::ModelsListed {
        provider_id: pid.clone(),
        models: vec![ModelInfo {
            id: mid.clone(),
            provider_id: pid.clone(),
            display_name: "Gemma 4 E4B".into(),
            recipe: None,
            backend: None,
            size_bytes: None,
            downloaded: true,
            loaded: false,
            labels: Vec::new(),
            capabilities: ModelCapabilities {
                context_length: Some(8192),
                ..ModelCapabilities::default()
            },
        }],
    });
    assert_eq!(
        state.selected_model,
        Some((pid.clone(), mid.clone())),
        "sole installed/downloaded model must become the default selection automatically"
    );

    let (_, emitted_idle) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(
        emitted_idle.is_empty(),
        "auto-selecting the sole model must stay lazy and never eagerly load before first message"
    );

    // 2. First message starts streaming while the model transitions to Loading -> visible progress!
    let cid = ConversationId::new("conv-first-load");
    let uid = MessageId::new("u-1");
    let aid = MessageId::new("a-1");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: cid.clone(),
            title: "First chat".into(),
            provider_id: Some(pid.clone()),
            model_id: Some(mid.clone()),
            assistant_id: None,
            project_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            active_leaf_message_id: Some(aid.clone()),
            created_at: 1,
            updated_at: 1,
        },
        messages: vec![
            Message {
                id: uid.clone(),
                conversation_id: cid.clone(),
                parent_id: None,
                role: MessageRole::User,
                content: "Hello!".into(),
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: Some(pid.clone()),
                model_id: Some(mid.clone()),
                usage: None,
                error_code: None,
                error_message: None,
                metadata: Default::default(),
                created_at: 1,
                completed_at: Some(1),
            },
            Message {
                id: aid.clone(),
                conversation_id: cid.clone(),
                parent_id: Some(uid),
                role: MessageRole::Assistant,
                content: String::new(),
                reasoning: None,
                status: MessageStatus::Streaming,
                provider_id: Some(pid.clone()),
                model_id: Some(mid.clone()),
                usage: None,
                error_code: None,
                error_message: None,
                metadata: Default::default(),
                created_at: 2,
                completed_at: None,
            },
        ],
    });
    state.apply_control_event(ControlEvent::GenerationStarted {
        conversation_id: cid.clone(),
        message_id: aid.clone(),
        provider_id: pid.clone(),
        model_id: mid.clone(),
    });
    state.apply_control_event(ControlEvent::ModelLoadStateChanged {
        provider_id: pid.clone(),
        model_id: Some(mid.clone()),
        state: ModelLoadState::Loading,
    });

    let (out_loading, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let loading_labels = collect_labels(&out_loading);
    assert!(
        loading_labels
            .iter()
            .any(|l| l.contains("Loading Gemma 4 E4B into memory")),
        "first message on unloaded model must display visible loading progress: {loading_labels:?}"
    );

    // 3. Once loaded + completed, loading progress disappears and idle repaints return to zero.
    state.apply_control_event(ControlEvent::ModelLoadStateChanged {
        provider_id: pid,
        model_id: Some(mid),
        state: ModelLoadState::Loaded,
    });
    state.apply_control_event(ControlEvent::GenerationCompleted {
        conversation_id: cid,
        message_id: aid,
    });
    state.active_chat.jump_to_bottom_visible = true;
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_done, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let done_labels = collect_labels(&out_done);
    assert!(
        !done_labels.iter().any(|l| l.contains("Jump to latest v")),
        "Jump to latest button must use SVG arrow icon, never literal 'v' character: {done_labels:?}"
    );
    assert!(
        done_labels.iter().any(|l| l == "Jump to latest"),
        "Jump to latest button must remain accessible: {done_labels:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "after loading completes, UI must return to 0 idle repaints: {:?}",
        ctx.repaint_causes()
    );
}
