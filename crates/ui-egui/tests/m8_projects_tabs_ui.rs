use std::path::PathBuf;

use egui::{Context, Event, PointerButton, RawInput, Rect, Vec2};
use kestrel_core::context::{
    ContextAssemblyReport, ContextCategoryTokens, ContextItemDisposition, ContextTaskProfile,
    ContextTraceEntry,
};
use kestrel_core::domain::{
    AppSettings, BackgroundJobId, BackgroundJobRecord, BackgroundJobStatus, ConversationId,
    ConversationRecord, ConversationSummary, Message, MessageId, MessageRole, MessageStatus,
    ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord, SamplingParams,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m8-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m8-ui-test/settings.toml"),
        measure_startup_origin: None,
        measure_frames: false,
        lemonade_binary_detected: false,
        on_open_folder: Box::new(|_| Ok(())),
    }
}

fn run_frame(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
) -> (egui::FullOutput, Vec<AppCommand>) {
    run_frame_with_events(ctx, state, info, cache, ime, Vec::new())
}

fn run_frame_with_events(
    ctx: &Context,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    cache: &mut MarkdownBlockCache,
    ime: &mut bool,
    events: Vec<Event>,
) -> (egui::FullOutput, Vec<AppCommand>) {
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1240.0, 820.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| emitted.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, emitted)
}

#[test]
fn project_folder_button_dispatches_folder_picker_command() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    state.open_projects();
    state.begin_new_project();

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(
        out.platform_output
            .accesskit_update
            .as_ref()
            .is_some_and(|update| {
                update
                    .nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some("Choose a folder"))
            })
    );
    let pointer = out
        .shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.job.text == "Choose a folder" => {
                Some(text.pos + text.galley.rect.size() * 0.5)
            }
            _ => None,
        })
        .expect("folder button label is painted");
    let click = vec![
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
    ];

    let (_, commands) = run_frame_with_events(&ctx, &mut state, &info, &mut cache, &mut ime, click);
    assert!(matches!(
        commands.as_slice(),
        [AppCommand::OpenProjectFolderPicker]
    ));
}

#[test]
fn project_folder_selection_infers_name_and_saves_a_short_workspace_draft() {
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
    state.open_projects();
    state.begin_new_project();
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let labels: Vec<String> = out
        .platform_output
        .accesskit_update
        .as_ref()
        .map(|update| {
            update
                .nodes
                .iter()
                .flat_map(|(_, node)| node.label().into_iter().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    assert!(labels.iter().any(|label| label == "Choose a folder"));
    assert!(
        labels
            .iter()
            .any(|label| label == "Toggle more project options")
    );
    assert!(!labels.iter().any(|label| label == "Project Goal"));

    let selected = PathBuf::from("/tmp/kestrel-workspaces/notes-project");
    state.apply_control_event(ControlEvent::ProjectFolderPicked {
        path: selected.clone(),
    });
    let draft = state.project_draft.as_ref().unwrap();
    assert_eq!(draft.name, "notes-project");
    assert_eq!(draft.root_dir, selected.display().to_string());
    assert!(!draft.show_more_options);

    let mut commands = Vec::new();
    state.submit_project_draft(&mut commands);
    assert!(matches!(
        commands.as_slice(),
        [AppCommand::UpsertProject(project)]
            if project.name == "notes-project"
                && project.root_dir.as_deref() == Some("/tmp/kestrel-workspaces/notes-project")
    ));
}

#[test]
fn m8_ui_projects_view_session_tabs_fork_and_background_jobs_settle_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut state = UiViewState::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;

    let pid = ProjectId::new("proj-ui-1");
    let c1 = ConversationId::new("conv-tab-1");
    let c2 = ConversationId::new("conv-tab-2");

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: vec![
            ConversationSummary {
                id: c1.clone(),
                title: "Architecture Discussion".into(),
                project_id: Some(pid.clone()),
                provider_id: None,
                model_id: None,
                active_leaf_message_id: None,
                archived: false,
                created_at: 10,
                updated_at: 20,
            },
            ConversationSummary {
                id: c2.clone(),
                title: "Benchmark Notes".into(),
                project_id: Some(pid.clone()),
                provider_id: None,
                model_id: None,
                active_leaf_message_id: None,
                archived: false,
                created_at: 15,
                updated_at: 25,
            },
        ],
        providers: Vec::new(),
    });

    state.apply_control_event(ControlEvent::ProjectsUpdated(vec![ProjectRecord {
        id: pid.clone(),
        name: "Alpha Workspace".into(),
        goal: "Ship M8 cleanly".into(),
        instructions: "Be concise and evidence-driven.".into(),
        root_dir: Some("/home/user/alpha".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    }]));
    state.apply_control_event(ControlEvent::ProjectFilesUpdated {
        project_id: pid.clone(),
        files: vec![ProjectFileRecord {
            id: ProjectFileId::new("pf-1"),
            project_id: pid.clone(),
            filename: "roadmap.md".into(),
            mime_type: "text/markdown".into(),
            size_bytes: 512,
            sha256: "sha1".into(),
            rel_path: "blobs/sha1".into(),
            created_at: 5,
        }],
    });
    state.apply_control_event(ControlEvent::BackgroundJobsUpdated(vec![
        BackgroundJobRecord {
            id: BackgroundJobId::new("job-1"),
            project_id: Some(pid.clone()),
            conversation_id: None,
            kind: "index_project_file".into(),
            title: "Index roadmap.md".into(),
            status: BackgroundJobStatus::Running,
            progress: 0.6,
            summary: "Extracting chunks…".into(),
            error_message: None,
            checkpoint_json: "{}".parse().unwrap(),
            created_at: 5,
            updated_at: 6,
            completed_at: None,
        },
    ]));
    assert_eq!(state.active_background_job_count(), 1);

    // 1. Projects view renders with AccessKit 'New Project' button and submits valid project draft.
    state.open_projects();
    state.begin_new_project();
    if let Some(d) = state.project_draft.as_mut() {
        d.name = "Beta Workspace".into();
        d.goal = "Analyze specs".into();
        d.instructions = "Respond in Portuguese.".into();
    }
    let mut cmds = Vec::new();
    state.submit_project_draft(&mut cmds);
    assert!(matches!(
        cmds.as_slice(),
        [AppCommand::UpsertProject(p)] if p.name == "Beta Workspace"
    ));

    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out_proj, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let has_new_proj_btn = out_proj
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("New Project"))
        });
    assert!(has_new_proj_btn, "expected AccessKit label 'New Project'");
    assert!(
        !ctx.has_requested_repaint(),
        "Projects view must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    // 2. Open two session tabs in chat view + Background Jobs modal -> Fork action & zero idle repaints.
    state.active_view = ActiveView::Home;
    state.active_project_id = Some(pid.clone());
    let m1 = MessageId::new("m-fork-target");
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: c1.clone(),
            title: "Architecture Discussion".into(),
            project_id: Some(pid.clone()),
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: Some(m1.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 10,
            updated_at: 20,
        },
        messages: vec![Message {
            id: m1.clone(),
            conversation_id: c1.clone(),
            parent_id: None,
            role: MessageRole::Assistant,
            content: "Here is proposal A.".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: "{}".parse().unwrap(),
            created_at: 11,
            completed_at: Some(11),
        }],
    });
    state.open_session_tabs.push(c2.clone());
    assert_eq!(state.open_session_tabs.len(), 2);

    let mut fork_cmds = Vec::new();
    state.fork_from_message(c1.clone(), m1, &mut fork_cmds);
    assert!(matches!(
        fork_cmds.as_slice(),
        [AppCommand::ForkConversationFromMessage { conversation_id, .. }] if conversation_id == &c1
    ));

    state.jobs_drawer_open = true;
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(
        !ctx.has_requested_repaint(),
        "Chat with session tabs + jobs modal must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );

    // 3. Context Observability & Context Inspector modal (Advanced Mode, 2 turns) + AccessKit + 0 idle repaints.
    state.settings.advanced_mode = true;
    state.jobs_drawer_open = false;
    state.apply_control_event(ControlEvent::ContextAssembled {
        conversation_id: c1.clone(),
        report: ContextAssemblyReport {
            turn_index: 1,
            created_at: 21,
            profile: ContextTaskProfile::RagFocused,
            profile_reason: "RAG-focused: prioritizes project knowledge chunks".into(),
            max_context_tokens: 4096,
            budget_tokens: 3072,
            remaining_budget_tokens: 2400,
            estimated_prompt_tokens: 672,
            category_tokens: ContextCategoryTokens {
                system_and_project: 120,
                tools_schema: 0,
                rag_context: 240,
                recent_history: 312,
                retrieved_history: 0,
                compressed_summary: 0,
                output_reserve: 1024,
            },
            pruned_tool_messages: 0,
            compressed_messages: 0,
            retrieved_historical_messages: 0,
            injected_rag_chunks: 1,
            deduplicated_chunks: 0,
            trace: vec![ContextTraceEntry {
                category: "rag".into(),
                label: "roadmap.md #1".into(),
                tokens: 240,
                disposition: ContextItemDisposition::Included,
                reason: "Top lexical match from project files".into(),
            }],
            ..Default::default()
        },
    });
    state.apply_control_event(ControlEvent::ContextAssembled {
        conversation_id: c1.clone(),
        report: ContextAssemblyReport {
            turn_index: 2,
            created_at: 22,
            profile: ContextTaskProfile::ToolHeavy,
            profile_reason: "Tool-heavy: reserves tool schemas and tightens tool pruning".into(),
            max_context_tokens: 4096,
            budget_tokens: 2800,
            remaining_budget_tokens: 1950,
            estimated_prompt_tokens: 850,
            category_tokens: ContextCategoryTokens {
                system_and_project: 120,
                tools_schema: 272,
                rag_context: 140,
                recent_history: 590,
                retrieved_history: 0,
                compressed_summary: 0,
                output_reserve: 1024,
            },
            pruned_tool_messages: 1,
            compressed_messages: 0,
            retrieved_historical_messages: 0,
            injected_rag_chunks: 1,
            deduplicated_chunks: 0,
            trace: vec![ContextTraceEntry {
                category: "tool_output".into(),
                label: "Historical tool output #2".into(),
                tokens: 180,
                disposition: ContextItemDisposition::Pruned,
                reason: "Trimmed oversized historical tool output".into(),
            }],
            ..Default::default()
        },
    });
    assert_eq!(state.active_chat.context_history.len(), 2);

    let (out_chat, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let has_inspect_btn = out_chat
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|u| {
            u.nodes
                .iter()
                .any(|(_, n)| n.label() == Some("Open Context Inspector"))
        });
    assert!(
        has_inspect_btn,
        "expected AccessKit label 'Open Context Inspector'"
    );

    state.context_inspector_open = true;
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(
        !ctx.has_requested_repaint(),
        "Context Inspector modal must settle with zero idle repaints: {:?}",
        ctx.repaint_causes()
    );
    state.context_inspector_open = false;

    // 4. Closing active tab switches cleanly to the remaining tab.
    let mut close_cmds = Vec::new();
    state.close_session_tab(&c1, &mut close_cmds);
    assert_eq!(state.open_session_tabs, vec![c2.clone()]);
    assert!(matches!(
        close_cmds.as_slice(),
        [AppCommand::LoadConversation { conversation_id }] if conversation_id == &c2
    ));
}
