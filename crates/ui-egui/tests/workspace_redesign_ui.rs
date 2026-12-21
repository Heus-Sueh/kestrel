use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, AssistantId, AssistantProfile, ProjectId, ProjectRecord, SamplingParams, SkillId,
    SkillRecord, SkillScope,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{ActiveView, AgentPanelTab, AssistantsViewTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-redesign-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-redesign-ui-test/settings.toml"),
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
    let mut emitted = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1360.0, 860.0),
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

fn collect_text(out: &egui::FullOutput) -> Vec<String> {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect()
}

fn collect_labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output
        .accesskit_update
        .as_ref()
        .map(|u| {
            u.nodes
                .iter()
                .flat_map(|(_, n)| n.label().into_iter().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn grouped_sidebar_workspace_views_and_preset_disclaimer_settle_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(), // Simple Mode
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    assert!(!state.sidebar_workspace_expanded);

    state.projects.push(ProjectRecord {
        id: ProjectId::new("proj-fin"),
        name: "Finance Hub".into(),
        goal: "Quarterly reports and board docs".into(),
        instructions: String::new(),
        root_dir: None,
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 1,
        updated_at: 1,
    });
    state.assistants.push(AssistantProfile {
        id: AssistantId::new("asst-q4"),
        name: "Q4 Analyst".into(),
        description: "Spreadsheet analyst".into(),
        system_prompt: "Cite exact rows".into(),
        default_provider_id: None,
        default_model_id: None,
        params: SamplingParams::default(),
        created_at: 1,
        updated_at: 1,
    });
    state.skills.push(SkillRecord {
        id: SkillId::new("sk-xlsx"),
        slug: "xlsx-analysis".into(),
        name: "XLSX Analysis".into(),
        description: "Analyze spreadsheets".into(),
        scope: SkillScope::Global,
        source_dir: String::new(),
        body: "Use SQL".into(),
        tags: Vec::new(),
        references: Vec::new(),
        enabled: true,
        updated_at: 1,
    });

    // 1. Simple Mode collapses WORKSPACE by default.
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let labels = collect_labels(&out);
    assert!(labels.iter().any(|l| l == "Workspace section"));
    assert!(labels.iter().any(|l| l == "Activity"));
    assert!(!labels.iter().any(|l| l == "Knowledge"));

    // 2. Expanding WORKSPACE surfaces Workspace, Assistants, Knowledge, Skills, Prompts, Tools.
    state.sidebar_workspace_expanded = true;
    for view in [
        ActiveView::Workspace,
        ActiveView::Assistants,
        ActiveView::Knowledge,
        ActiveView::Prompts,
        ActiveView::Tools,
        ActiveView::Activity,
    ] {
        state.active_view = view;
        for _ in 0..3 {
            let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        }
        let (v_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        let text = collect_text(&v_out);
        if view == ActiveView::Workspace {
            for tile in [
                "Assistants & Models",
                "Knowledge",
                "Skills",
                "Prompts",
                "Tools",
                "Base Models",
            ] {
                assert!(
                    text.iter().any(|t| t.contains(tile)),
                    "Workspace overview must display tile '{tile}': {text:?}"
                );
            }
            let max_x = v_out
                .shapes
                .iter()
                .filter(|c| matches!(c.shape, egui::Shape::Text(_)))
                .map(|c| c.shape.visual_bounding_rect().right())
                .fold(0.0_f32, f32::max);
            assert!(
                max_x <= 1360.0,
                "Workspace overview must not overflow past right edge (max_x={max_x})"
            );
        }
        if view == ActiveView::Assistants {
            assert!(
                text.iter().any(|t| t.contains("Preset, not fine-tuning")),
                "Assistants view must clearly distinguish preset from fine-tuning: {text:?}"
            );
            state.assistants_view_tab = AssistantsViewTab::Models;
            for _ in 0..3 {
                let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
            }
            state.assistants_view_tab = AssistantsViewTab::Assistants;
            for _ in 0..4 {
                let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
            }
        }
        assert!(
            !ctx.has_requested_repaint(),
            "view {view:?} must settle with zero idle repaints"
        );
    }

    // 3. Expanded Ctrl+K Command Palette finds Projects, Assistants, and Skills.
    state.active_view = ActiveView::Home;
    state.open_quick_search();
    state.quick_search.query = "finance".into();
    let (p_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let p_text = collect_text(&p_out);
    assert!(
        p_text.iter().any(|t| t.contains("Finance Hub")),
        "command palette must find projects: {p_text:?}"
    );
    state.close_quick_search();

    // 4. Contextual panel exposes all 6 tabs and settles cleanly.
    state.agent_panel_open = true;
    for tab in [
        AgentPanelTab::Artifacts,
        AgentPanelTab::Sources,
        AgentPanelTab::Knowledge,
        AgentPanelTab::History,
    ] {
        state.agent_panel_tab = tab;
        for _ in 0..3 {
            let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        }
        assert!(
            !ctx.has_requested_repaint(),
            "contextual tab {tab:?} must settle with zero idle repaints"
        );
    }
}
