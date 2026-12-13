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

fn click_accesskit_label(out: &egui::FullOutput, label: &str) -> Vec<Event> {
    let bounds = out
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|update| {
            update
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
        })
        .unwrap_or_else(|| panic!("AccessKit node {label:?} is present with bounds"));
    let pointer = egui::pos2(
        ((bounds.x0 + bounds.x1) * 0.5) as f32,
        ((bounds.y0 + bounds.y1) * 0.5) as f32,
    );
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
    // Button must be icon-only (no "Agent" text) and anchored on the top right.
    assert!(
        !out.shapes.iter().any(|clipped| matches!(
            &clipped.shape,
            egui::Shape::Text(shape) if shape.galley.job.text == "Agent"
        )),
        "Agent workspace toggle should be icon-only with no 'Agent' label"
    );
    let toggle_bounds = out
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|update| {
            update
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some("Open agent actions and files"))
                .and_then(|(_, node)| node.bounds())
        })
        .expect("workspace toggle has AccessKit bounds");
    assert!(
        toggle_bounds.x0 > 900.0 && toggle_bounds.y0 < 80.0,
        "workspace icon toggle should sit on the top right of the chat header: {toggle_bounds:?}"
    );
    let _ = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        Vec2::new(1200.0, 800.0),
        click_accesskit_label(&out, "Open agent actions and files"),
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
        click_accesskit_label(&closed_view, "Open agent actions and files"),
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

#[test]
fn m10_5_agent_panel_does_not_clip_and_renders_code_editor_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let project_id = ProjectId::new("code-workspace");
    state.projects.push(ProjectRecord {
        id: project_id.clone(),
        name: "test".into(),
        goal: String::new(),
        instructions: String::new(),
        root_dir: Some("/tmp/test-project".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    });
    state.active_project_id = Some(project_id.clone());
    state.agent_panel_open = true;
    state.agent_panel_tab = kestrel_ui::state::AgentPanelTab::Files;
    state.apply_control_event(ControlEvent::WorkspaceEntriesLoaded {
        project_id: project_id.clone(),
        relative_path: ".".into(),
        entries: Ok(vec!["db_manager.py".into(), "test.md".into()]),
    });
    state.workspace_selected_file = Some((project_id.clone(), "db_manager.py".into()));
    state.apply_control_event(ControlEvent::WorkspaceFileLoaded {
        project_id: project_id.clone(),
        relative_path: "db_manager.py".into(),
        content: Ok("def connect(path: str) -> str:\n    return path\n".into()),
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
    let viewport = Vec2::new(1280.0, 800.0);

    let mut out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    for _ in 0..4 {
        out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }

    // Collect every text shape (recursively) along with its painted clip_rect.
    fn collect_text_bounds(
        clip_rect: Rect,
        shape: &egui::Shape,
        out: &mut Vec<(String, Rect, Rect)>,
    ) {
        match shape {
            egui::Shape::Text(text) => {
                let rect = Rect::from_min_size(text.pos, text.galley.size());
                out.push((text.galley.job.text.clone(), rect, clip_rect));
            }
            egui::Shape::Vec(inner) => {
                for s in inner {
                    collect_text_bounds(clip_rect, s, out);
                }
            }
            _ => {}
        }
    }

    let mut text_bounds = Vec::new();
    for clipped in &out.shapes {
        collect_text_bounds(clipped.clip_rect, &clipped.shape, &mut text_bounds);
    }

    // Heading "Agent workspace" must start cleanly inside its clip rect (not clipped on the left!).
    let (_, heading_rect, heading_clip) = text_bounds
        .iter()
        .find(|(text, _, _)| text == "Agent workspace")
        .expect("Agent workspace heading is painted");
    assert!(
        heading_rect.left() >= heading_clip.left() + 8.0,
        "Agent workspace heading clipped on left: rect={heading_rect:?}, clip={heading_clip:?}"
    );

    // "Read only" tag must stay strictly inside the viewport right edge (not clipped as "Read o").
    let (_, readonly_rect, readonly_clip) = text_bounds
        .iter()
        .find(|(text, _, _)| text == "Read only")
        .expect("Read only tag is painted");
    assert!(
        readonly_rect.right() <= viewport.x && readonly_rect.right() <= readonly_clip.right() + 1.0,
        "Read only tag clipped on right: rect={readonly_rect:?}, clip={readonly_clip:?}"
    );

    // File code content is rendered via CodeEditor (with line numbers and source text)
    // side-by-side to the right of the file explorer (not below it).
    let (_, tree_item_rect, _) = text_bounds
        .iter()
        .find(|(text, _, _)| text == "test.md")
        .expect("file tree item 'test.md' is painted");
    let (_, preview_code_rect, _) = text_bounds
        .iter()
        .find(|(text, _, _)| text.contains("def connect"))
        .expect("Python preview should render source code inside CodeEditor");
    assert!(
        preview_code_rect.left() > tree_item_rect.right(),
        "file preview should open to the right of the file tree, not below it: tree={tree_item_rect:?}, preview={preview_code_rect:?}"
    );

    // Button copy stays icon-only (no "Agent" or "Agent panel open" text).
    assert!(
        !text_bounds
            .iter()
            .any(|(text, _, _)| text == "Agent" || text == "Agent panel open"),
        "Header toggle should be icon-only without 'Agent' text"
    );

    // Settled CodeEditor + Agent Panel must emit zero idle repaints.
    assert!(
        !ctx.has_requested_repaint(),
        "Settled Agent Panel with CodeEditor requested repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn m10_5_agent_panel_renders_markdown_via_text_view_with_resizable_split_and_source_toggle() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let project_id = ProjectId::new("md-workspace");
    state.projects.push(ProjectRecord {
        id: project_id.clone(),
        name: "docs".into(),
        goal: String::new(),
        instructions: String::new(),
        root_dir: Some("/tmp/docs-project".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    });
    state.active_project_id = Some(project_id.clone());
    state.agent_panel_open = true;
    state.agent_panel_tab = kestrel_ui::state::AgentPanelTab::Files;
    state.apply_control_event(ControlEvent::WorkspaceEntriesLoaded {
        project_id: project_id.clone(),
        relative_path: ".".into(),
        entries: Ok(vec!["guide.md".into(), "main.py".into()]),
    });
    state.workspace_selected_file = Some((project_id.clone(), "guide.md".into()));
    state.apply_control_event(ControlEvent::WorkspaceFileLoaded {
        project_id: project_id.clone(),
        relative_path: "guide.md".into(),
        content: Ok(
            "# Guia do Projeto\n\n- Primeiro passo\n- Segundo passo\n\n| Arquivo | Uso |\n| --- | --- |\n| `main.py` | Entrada |\n"
                .into(),
        ),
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
    let viewport = Vec2::new(1280.0, 800.0);

    let mut out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    for _ in 0..4 {
        out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }

    let painted: Vec<String> = out
        .shapes
        .iter()
        .flat_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => vec![text.galley.job.text.clone()],
            _ => Vec::new(),
        })
        .collect();
    assert!(
        painted.iter().any(|t| t.contains("Guia do Projeto")),
        "TextView should render Markdown heading: {painted:?}"
    );
    assert!(
        painted.iter().any(|t| t.contains("Primeiro passo")),
        "TextView should render Markdown list item: {painted:?}"
    );
    assert!(
        painted.iter().any(|t| t.contains("Entrada")),
        "TextView should render Markdown table cell: {painted:?}"
    );

    let a11y = labels(&out);
    assert!(
        a11y.iter().any(|l| l == "Resize"),
        "ResizablePanelGroup splitter should be exposed in AccessKit: {a11y:?}"
    );
    assert!(
        a11y.iter().any(|l| l == "Switch guide.md to Source"),
        "Markdown preview should expose Source toggle: {a11y:?}"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "Settled TextView + ResizablePanelGroup requested repaint: {:?}",
        ctx.repaint_causes()
    );

    // Clicking "Source" switches guide.md to CodeEditor source view cleanly.
    let (source_out, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        viewport,
        click_text(&ctx, &out, "Source"),
    );
    let _ = source_out;
    let settled_source = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    assert!(
        labels(&settled_source)
            .iter()
            .any(|l| l == "Switch guide.md to Preview"),
        "Source mode should expose Preview toggle"
    );
}

#[test]
fn m10_5_agent_panel_file_tree_lazy_expands_subdirectories_without_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let project_id = ProjectId::new("tree-workspace");
    state.projects.push(ProjectRecord {
        id: project_id.clone(),
        name: "repo".into(),
        goal: String::new(),
        instructions: String::new(),
        root_dir: Some("/tmp/repo-project".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    });
    state.active_project_id = Some(project_id.clone());
    state.agent_panel_open = true;
    state.agent_panel_tab = kestrel_ui::state::AgentPanelTab::Files;
    state.apply_control_event(ControlEvent::WorkspaceEntriesLoaded {
        project_id: project_id.clone(),
        relative_path: ".".into(),
        entries: Ok(vec!["src/".into(), "README.md".into()]),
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
    let viewport = Vec2::new(1280.0, 800.0);

    let root_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let (_, expand_cmds) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        viewport,
        click_text(&ctx, &root_out, "src"),
    );
    assert!(
        expand_cmds.iter().any(|cmd| matches!(
            cmd,
            AppCommand::BrowseWorkspace { project_id: pid, relative_path }
                if pid == &project_id && relative_path == "src"
        )),
        "expanding folder in Tree should lazily request BrowseWorkspace for 'src': {expand_cmds:?}"
    );

    state.apply_control_event(ControlEvent::WorkspaceEntriesLoaded {
        project_id: project_id.clone(),
        relative_path: "src".into(),
        entries: Ok(vec!["src/lib.rs".into()]),
    });

    let mut settled = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    for _ in 0..3 {
        settled = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }

    assert!(
        settled.shapes.iter().any(|clipped| matches!(
            &clipped.shape,
            egui::Shape::Text(text) if text.galley.job.text == "lib.rs"
        )),
        "expanded Tree folder should render child file 'lib.rs'"
    );
    assert!(
        !ctx.has_requested_repaint(),
        "settled Tree requested idle repaint: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn m10_5_sidebar_project_chat_recognizes_workspace_files_and_first_turn_binds_project() {
    use kestrel_core::domain::{
        ConversationRecord, ConversationSummary, ModelId, ProviderId, SamplingParams,
    };

    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let project_id = ProjectId::new("proj-sidebar-test");
    let conv_id = ConversationId::new("conv-in-project");

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: vec![ConversationSummary {
            id: conv_id.clone(),
            title: "Project Chat".into(),
            project_id: Some(project_id.clone()),
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            active_leaf_message_id: None,
            archived: false,
            created_at: 10,
            updated_at: 20,
        }],
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ProjectsUpdated(vec![ProjectRecord {
        id: project_id.clone(),
        name: "test".into(),
        goal: String::new(),
        instructions: String::new(),
        root_dir: Some("/tmp/kestrel-test-project".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    }]));

    // 1. Starting fresh with active_project_id == None (never visiting Projects page),
    // clicking a project chat in the sidebar loads it and hydrates project files & skills.
    assert!(state.active_project_id.is_none());
    let mut select_cmds = Vec::new();
    state.select_conversation(conv_id.clone(), &mut select_cmds);
    assert!(select_cmds.iter().any(|cmd| matches!(
        cmd,
        AppCommand::LoadConversation { conversation_id } if conversation_id == &conv_id
    )));
    assert!(select_cmds.iter().any(|cmd| matches!(
        cmd,
        AppCommand::LoadProjectFiles { project_id: pid } if pid == &project_id
    )));

    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Project Chat".into(),
            project_id: Some(project_id.clone()),
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 10,
            updated_at: 20,
        },
        messages: Vec::new(),
    });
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
    let viewport = Vec2::new(1280.0, 800.0);

    let (out, cmds) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        viewport,
        Vec::new(),
    );
    assert!(
        cmds.iter().any(|cmd| matches!(
            cmd,
            AppCommand::BrowseWorkspace { project_id: pid, relative_path }
                if pid == &project_id && relative_path == "."
        )),
        "opening Agent workspace on a sidebar project chat must immediately browse its folder: {cmds:?}"
    );
    let all_labels = labels(&out);
    assert!(
        all_labels
            .iter()
            .any(|l| l == "Remove project from this chat")
            && out.shapes.iter().any(|clipped| matches!(
                &clipped.shape,
                egui::Shape::Text(text) if text.galley.job.text == "test"
            )),
        "chat header should show the conversation's project chip even when active_project_id is None: {all_labels:?}"
    );
    assert!(
        !out.shapes.iter().any(|clipped| matches!(
            &clipped.shape,
            egui::Shape::Text(text) if text.galley.job.text == "No project selected"
        )),
        "Agent workspace must not show 'No project selected' for a project chat"
    );

    // 2. Starting a brand-new chat while inside an active project binds project_id on first send.
    state.active_project_id = Some(project_id.clone());
    let mut new_chat_cmds = Vec::new();
    state.begin_new_chat(&mut new_chat_cmds);
    state.selected_model = Some((ProviderId::new("lemonade"), ModelId::new("gemma-4")));
    state.active_chat.composer_text = "Crie um README".into();
    let mut send_cmds = Vec::new();
    state.submit_composer(&mut send_cmds);
    assert!(
        matches!(
            send_cmds.as_slice(),
            [AppCommand::SendMessageWithImages {
                conversation_id: None,
                project_id: Some(pid),
                content,
                images,
                ..
            }] if pid == &project_id && content == "Crie um README" && images.is_empty()
        ),
        "first message inside an active project must carry project_id: {send_cmds:?}"
    );

    // 3. An existing unassigned chat offers one-click project attachment inside Agent workspace.
    state.active_project_id = None;
    let orphan_id = ConversationId::new("conv-orphan");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: orphan_id.clone(),
            title: "Orphan Chat".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 10,
            updated_at: 20,
        },
        messages: Vec::new(),
    });
    let (orphan_out, _) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        viewport,
        Vec::new(),
    );
    assert!(
        labels(&orphan_out)
            .iter()
            .any(|l| l == "Attach project test"),
        "unassigned chat should offer quick attach for folder projects: {:?}",
        labels(&orphan_out)
    );
    let (_, attach_cmds) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        viewport,
        click_accesskit_label(&orphan_out, "Attach project test"),
    );
    assert!(
        attach_cmds.iter().any(|cmd| matches!(
            cmd,
            AppCommand::AssignConversationProject {
                conversation_id,
                project_id: Some(pid),
            } if conversation_id == &orphan_id && pid == &project_id
        )),
        "clicking Attach project should persist AssignConversationProject: {attach_cmds:?}"
    );
}

#[test]
fn m10_5_streaming_prose_shows_live_agent_working_feedback_and_simplified_approval_dialog() {
    use kestrel_core::domain::{
        ConversationRecord, McpServerId, Message, MessageId, MessageRole, MessageStatus, ModelId,
        PendingToolApproval, ProviderId, SamplingParams,
    };
    use kestrel_core::events::ToolActivityPhase;

    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let conv_id = ConversationId::new("conv-working-feedback");
    let msg_id = MessageId::new("m-asst-streaming");

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Portfolio".into(),
            project_id: None,
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            assistant_id: None,
            active_leaf_message_id: Some(msg_id.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1,
        },
        messages: vec![Message {
            id: msg_id.clone(),
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::Assistant,
            content: "Vou prosseguir com a criação do arquivo.".into(),
            reasoning: None,
            status: MessageStatus::Streaming,
            provider_id: Some(ProviderId::new("lemonade")),
            model_id: Some(ModelId::new("gemma-4")),
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 1,
            completed_at: None,
        }],
    });
    state.apply_control_event(ControlEvent::ToolActivityUpdated {
        conversation_id: conv_id.clone(),
        tool_call_id: "call_1".into(),
        server_name: "Agent".into(),
        tool_name: "propose_edit".into(),
        action_summary: "Preparing file edit…".into(),
        phase: ToolActivityPhase::Requested,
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
    let viewport = Vec2::new(1200.0, 800.0);

    // 1. Live working feedback renders below already-streamed prose while preparing a tool call.
    let working_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let working_text: Vec<&str> = working_out
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        working_text.contains(&"Preparing file edit…"),
        "expected live working feedback pill beneath streamed prose: {working_text:?}"
    );

    // 2. Simplified approval dialog shows plain human intent & file summary without raw JSON wall.
    state.apply_control_event(ControlEvent::ToolApprovalRequested(PendingToolApproval {
        approval_id: "appr-html".into(),
        conversation_id: conv_id.clone(),
        tool_call_id: "call_1".into(),
        server_id: McpServerId::new("native-coding"),
        server_name: "Coding Agent".into(),
        tool_name: "propose_edit".into(),
        qualified_name: "native__coding__propose_edit".into(),
        arguments_pretty: r#"{
  "path": "portfolio.html",
  "description": "Portfolio page in pastel beige",
  "proposed_content": "<!DOCTYPE html>\n<html><body>Hi</body></html>"
}"#
        .into(),
    }));
    let dialog_out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    let dialog_text: Vec<&str> = dialog_out
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        })
        .collect();
    for expected in [
        "Allow file edit?",
        "Coding Agent wants to edit portfolio.html",
        "portfolio.html",
        "Portfolio page in pastel beige",
        "Preview content (2 lines)",
        "Details",
        "Allow once",
        "Deny",
    ] {
        assert!(
            dialog_text.contains(&expected),
            "simplified approval dialog missing {expected:?}; saw {dialog_text:?}"
        );
    }
    assert!(
        !dialog_text
            .iter()
            .any(|t| t.contains("Server: Coding Agent")),
        "redundant Server line should be removed from approval dialog"
    );

    // 3. After completion & dismissal, UI settles back to zero idle repaints.
    state.pending_tool_approvals.clear();
    state.apply_control_event(ControlEvent::ToolActivityUpdated {
        conversation_id: conv_id.clone(),
        tool_call_id: "call_1".into(),
        server_name: "Coding Agent".into(),
        tool_name: "propose_edit".into(),
        action_summary: "Proposed edit portfolio.html".into(),
        phase: ToolActivityPhase::Completed,
    });
    state.active_chat.messages[0].message.status = MessageStatus::Completed;
    for _ in 0..4 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }
    assert!(
        !ctx.has_requested_repaint(),
        "completed turn must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
}

#[test]
fn m10_6a_agent_panel_displays_goal_contract_plan_approval_and_settles_zero_idle_repaints() {
    use kestrel_core::domain::{ConversationRecord, SamplingParams};
    use kestrel_core::goal_integrity::{
        DriftFinding, DriftKind, DriftReport, DriftSeverity, ExecutionPlanProposal, GoalContract,
        GoalScope, OmissionReport, ProposedPlanStep,
    };

    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let conv_id = ConversationId::new("conv-m10-6a-ui");

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Plan Mode Session".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1,
        },
        messages: Vec::new(),
    });

    let mut contract = GoalContract::new(
        Some(conv_id.clone()),
        None,
        "Ship deterministic PolicyGate",
        GoalScope::default(),
        Vec::new(),
        Vec::new(),
        true,
    );
    contract
        .propose_plan(ExecutionPlanProposal {
            plan_id: "plan-ui-1".into(),
            summary: "Add goal_integrity.rs and wire runtime".into(),
            steps: vec![ProposedPlanStep {
                id: "s1".into(),
                title: "Create PolicyGate".into(),
                tool_hint: Some("propose_edit".into()),
                target_paths: vec!["crates/core/src/goal_integrity.rs".into()],
                mutating: true,
                completed: false,
            }],
            approved: false,
            approved_at: None,
        })
        .unwrap();

    state.apply_control_event(ControlEvent::GoalContractUpdated {
        conversation_id: conv_id.clone(),
        contract: Some(contract),
        drift: Some(DriftReport {
            drift_score: 0.45,
            findings: vec![DriftFinding {
                severity: DriftSeverity::Violation,
                kind: DriftKind::PathOutsideScope,
                detail: "Touched migrations/001.sql outside scope".into(),
            }],
        }),
        omissions: Some(OmissionReport {
            complete: false,
            missing_criteria: vec!["Run workspace tests".into()],
            skipped_plan_steps: Vec::new(),
            unreturned_subgoals: Vec::new(),
        }),
    });

    state.agent_panel_open = true;
    state.agent_panel_tab = kestrel_ui::state::AgentPanelTab::Activity;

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
    let viewport = Vec2::new(1280.0, 800.0);

    let mut out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    for _ in 0..3 {
        out = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime, viewport);
    }

    let text: Vec<&str> = out
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains(&"Ship deterministic PolicyGate"));
    assert!(text.contains(&"Awaiting plan approval"));
    assert!(text.contains(&"Approve plan"));
    assert!(
        !ctx.has_requested_repaint(),
        "Activity panel with Goal Contract must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    let (_, approve_cmds) = run_frame_with_events(
        &ctx,
        &mut state,
        &info,
        &mut cache,
        &mut ime,
        viewport,
        click_accesskit_label(&out, "Approve plan"),
    );
    assert!(
        approve_cmds.iter().any(|cmd| matches!(
            cmd,
            AppCommand::ApproveGoalPlan { conversation_id } if conversation_id == &conv_id
        )),
        "clicking Approve plan should dispatch ApproveGoalPlan: {approve_cmds:?}"
    );
}
