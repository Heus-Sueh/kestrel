use std::path::PathBuf;

use egui::{Context, Event, PointerButton, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, ConversationId, ProjectId, ProjectRecord, ToolApprovalMode,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, SettingsTab, UiViewState};

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
) -> egui::FullOutput {
    run_frame_with_events(ctx, state, info, cache, ime, size, Vec::new()).0
}

fn run_frame_with_events(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    size: Vec2,
    events: Vec<Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut commands = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |command| {
                commands.push(command);
            });
        },
    );
    out.textures_delta.clear();
    (out, commands)
}

fn click_text(ctx: &Context, out: &egui::FullOutput, text: &str) -> Vec<Event> {
    let pointer = out
        .shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(shape) if shape.galley.job.text == text => {
                Some(shape.pos + shape.galley.rect.size() * 0.5)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("text {text:?} is painted"));
    let _ = ctx;
    vec![
        Event::PointerMoved(pointer),
        Event::PointerButton {
            pos: pointer,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
        Event::PointerButton {
            pos: pointer,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output
        .accesskit_update
        .as_ref()
        .map(|update| {
            update
                .nodes
                .iter()
                .flat_map(|(_, node)| node.label().into_iter().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn m10_5_chat_offers_on_demand_agent_panel_button_in_simple_mode() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    let info = UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-agent-panel-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-agent-panel-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    };
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let out = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
    );
    assert!(
        labels(&out)
            .iter()
            .any(|label| label == "Open agent actions and files"),
        "Simple Mode should expose the on-demand activity/files panel: {:?}",
        labels(&out)
    );
    let _ = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        click_text(&ctx, &out, "Agent"),
    );
    assert!(state.agent_panel_open, "the chat control opens the panel");
}

#[test]
fn chat_header_owns_project_context_without_model_picker_or_session_tabs() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    state.projects.push(ProjectRecord {
        id: ProjectId::new("workspace"),
        name: "Workspace Alpha".into(),
        goal: String::new(),
        instructions: String::new(),
        root_dir: None,
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    });
    state.active_project_id = Some(ProjectId::new("workspace"));
    state.open_session_tabs.push(ConversationId::new("old-tab"));
    let info = UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-agent-panel-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-agent-panel-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    };
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let out = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
    );
    let labels = labels(&out);
    let painted_text = out
        .shapes
        .iter()
        .flat_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => vec![text.galley.job.text.clone()],
            _ => Vec::new(),
        })
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        painted_text.contains("Workspace Alpha"),
        "active project should appear in the chat header: {painted_text}"
    );
    assert!(!painted_text.contains("Project:"));
    assert!(!labels.iter().any(|label| label == "Model selector"));
    assert!(!labels.iter().any(|label| label.starts_with("Session tab ")));
}

#[test]
fn m10_5_files_tab_browses_project_and_renders_read_only_markdown_preview() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let project_id = ProjectId::new("agent-workspace");
    state.projects.push(ProjectRecord {
        id: project_id.clone(),
        name: "Workspace".into(),
        goal: String::new(),
        instructions: String::new(),
        root_dir: Some("/tmp/project".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    });
    state.active_project_id = Some(project_id.clone());
    state.agent_panel_open = true;
    state.agent_panel_tab = kestrel_ui::state::AgentPanelTab::Files;
    let info = UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-agent-panel-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-agent-panel-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    };
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let (_first_frame, first_commands) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        Vec::new(),
    );
    assert!(first_commands.iter().any(|command| matches!(
        command,
        AppCommand::BrowseWorkspace { project_id: id, relative_path }
            if id == &project_id && relative_path == "."
    )));

    state.apply_control_event(ControlEvent::WorkspaceEntriesLoaded {
        project_id: project_id.clone(),
        relative_path: ".".into(),
        entries: Ok(vec!["README.md".into(), "src/".into()]),
    });
    let (file_list, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        Vec::new(),
    );
    let (_, read_commands) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        click_text(&ctx, &file_list, "README.md"),
    );
    assert!(read_commands.iter().any(|command| matches!(
        command,
        AppCommand::ReadWorkspaceFile { project_id: id, relative_path }
            if id == &project_id && relative_path == "README.md"
    )));

    state.apply_control_event(ControlEvent::WorkspaceFileLoaded {
        project_id: project_id.clone(),
        relative_path: "README.md".into(),
        content: Ok("# Project notes\n\nRead-only preview.".into()),
    });
    let (preview, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        Vec::new(),
    );
    assert!(
        preview.shapes.iter().any(|clipped| matches!(
            &clipped.shape,
            egui::Shape::Text(shape) if shape.galley.job.text == "Read only"
        )),
        "preview should be visibly read-only: {:?}",
        labels(&preview)
    );
    assert!(preview.shapes.iter().any(|clipped| matches!(
        &clipped.shape,
        egui::Shape::Text(shape) if shape.galley.job.text.contains("Project notes")
    )));

    state.apply_control_event(ControlEvent::WorkspaceFileLoaded {
        project_id: project_id.clone(),
        relative_path: "README.md".into(),
        content: Err("This file cannot be previewed.".into()),
    });
    let (error_view, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        Vec::new(),
    );
    assert!(error_view.shapes.iter().any(|clipped| matches!(
        &clipped.shape,
        egui::Shape::Text(shape) if shape.galley.job.text == "This file cannot be previewed."
    )));

    assert!(labels(&error_view).contains(&"Close agent actions and files".into()));
    state.agent_panel_open = false;
    let (closed_view, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        Vec::new(),
    );
    let _ = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        click_text(&ctx, &closed_view, "Agent"),
    );
    assert!(state.agent_panel_open);
    assert_eq!(
        state.agent_panel_tab,
        kestrel_ui::state::AgentPanelTab::Files
    );
}

#[test]
fn m10_5_general_settings_expose_safe_read_approval_mode() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    state.active_view = ActiveView::Settings(SettingsTab::General);
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    let info = UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-agent-panel-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-agent-panel-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    };
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let (out, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        Vec::new(),
    );
    assert!(
        labels(&out)
            .iter()
            .any(|label| label == "Auto-approve safe project reads"),
        "approval mode should be discoverable in General settings: {:?}",
        labels(&out)
    );
    let (_, commands) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        click_text(&ctx, &out, "Auto-approve safe project reads"),
    );
    assert!(commands.iter().any(|command| matches!(
        command,
        AppCommand::UpdateSettings(settings)
            if settings.tool_approval_mode == ToolApprovalMode::AutoApproveSafeReads
    )));
    let safe_mode_out = run_frame(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
    );
    let (_, commands) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        click_text(&ctx, &safe_mode_out, "Ask for every action"),
    );
    assert!(commands.iter().any(|command| matches!(
        command,
        AppCommand::UpdateSettings(settings)
            if settings.tool_approval_mode == ToolApprovalMode::AskEveryAction
    )));
}
