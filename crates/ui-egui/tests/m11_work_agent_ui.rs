//! M11 §38 UI & Integration Tests: Project Workbench (Chat/Artifacts/History/Sources),
//! Artifact Library filtering, Version History & Diff, Format-Aware Sandboxed Workspace Previews
//! (PDF, XLSX, PPTX, HTML, SVG, Mermaid, LaTeX), Light/Dark themes, and zero idle repaints.

use std::path::PathBuf;
use std::time::Duration;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{ConversationId, ProjectId, ProjectRecord, ThemePreference};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::resources::{
    ArtifactAcceptanceStatus, ArtifactCategory, ArtifactLifecycleStage, ArtifactValidationStatus,
    ArtifactVersionId, ArtifactVersionRecord, PreviewKind, Resource, ResourceId,
    ResourceLifecycleState, ResourceOrigin, ResourcePreviewPayload, ResourceType,
};
use kestrel_ui::app::render_shell_with_cache;
use kestrel_ui::{ActiveView, MarkdownBlockCache, ProjectWorkbenchTab, UiLaunchInfo, UiViewState};
use serde_json::json;

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m11-ui-test"),
        config_path: PathBuf::from("/tmp/kestrel-m11-ui-test/settings.toml"),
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
    let mut cmds = Vec::new();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1360.0, 860.0),
            )),
            ..Default::default()
        },
        |ui| {
            render_shell_with_cache(ui, state, info, cache, ime, &mut |cmd| cmds.push(cmd));
        },
    );
    out.textures_delta.clear();
    (out, cmds)
}

#[test]
fn project_workbench_artifact_library_and_sandboxed_previews_render_cleanly_in_light_and_dark() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::default();
    let mut ime = false;
    let mut state = UiViewState::default();

    let proj_id = ProjectId::new("proj-work-1");
    let sess_id = ConversationId::new("conv-work-1");
    let res_pdf = ResourceId::new("res-pdf-1");
    let res_xlsx = ResourceId::new("res-xlsx-1");
    let res_html = ResourceId::new("res-html-1");

    state.projects.push(ProjectRecord {
        id: proj_id.clone(),
        name: "Annual Work Project".to_owned(),
        goal: "Analyze Q1 spreadsheets and produce publication artifacts".to_owned(),
        instructions: String::new(),
        root_dir: Some("/tmp/kestrel-work-demo".to_owned()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 100,
        updated_at: 100,
    });
    state.workbench_project_id = Some(proj_id.clone());
    state.active_view = ActiveView::Projects;

    // Deliver Artifact Library versions via ControlEvent.
    state.apply_control_event(ControlEvent::ProjectArtifactVersionsLoaded {
        project_id: proj_id.clone(),
        versions: vec![
            ArtifactVersionRecord {
                version_id: ArtifactVersionId::new("ver-2"),
                resource_id: res_pdf.clone(),
                project_id: proj_id.clone(),
                session_id: Some(sess_id.clone()),
                original_filename: "q1_report.pdf".to_owned(),
                stored_path: "reports/q1_report_v2.pdf".to_owned(),
                mime_type: Some("application/pdf".to_owned()),
                category: ArtifactCategory::Report,
                version_number: 2,
                originating_task_id: None,
                parent_version_id: Some(ArtifactVersionId::new("ver-1")),
                change_description: "Added regional KPI table".to_owned(),
                validation_status: ArtifactValidationStatus::Passed,
                acceptance_status: ArtifactAcceptanceStatus::Pending,
                lifecycle_stage: ArtifactLifecycleStage::Validated,
                content_sha256: "deadbeef".to_owned(),
                provenance: json!({}),
                created_at: 200,
            },
            ArtifactVersionRecord {
                version_id: ArtifactVersionId::new("ver-3"),
                resource_id: res_html.clone(),
                project_id: proj_id.clone(),
                session_id: Some(sess_id),
                original_filename: "ops_dashboard.html".to_owned(),
                stored_path: "dashboards/ops_dashboard.html".to_owned(),
                mime_type: Some("text/html".to_owned()),
                category: ArtifactCategory::Dashboard,
                version_number: 1,
                originating_task_id: None,
                parent_version_id: None,
                change_description: "Interactive KPI dashboard".to_owned(),
                validation_status: ArtifactValidationStatus::Passed,
                acceptance_status: ArtifactAcceptanceStatus::Accepted,
                lifecycle_stage: ArtifactLifecycleStage::Accepted,
                content_sha256: "cafebabe".to_owned(),
                provenance: json!({}),
                created_at: 210,
            },
        ],
    });
    state.apply_control_event(ControlEvent::ArtifactDiffComputed {
        project_id: proj_id.clone(),
        base_version_id: ArtifactVersionId::new("ver-1"),
        target_version_id: ArtifactVersionId::new("ver-2"),
        summary: "+4 lines, -1 line changed".to_owned(),
        diff_text: "--- v1\n+++ v2\n-Old line\n+Added regional KPI table\n".to_owned(),
    });

    // Render every Project Workbench tab in both Dark and Light themes (Simple & Advanced Mode).
    for theme in [ThemePreference::Dark, ThemePreference::Light] {
        state.settings.theme = theme;
        for adv in [false, true] {
            state.settings.advanced_mode = adv;
            for tab in [
                ProjectWorkbenchTab::Artifacts,
                ProjectWorkbenchTab::History,
                ProjectWorkbenchTab::Sources,
                ProjectWorkbenchTab::Chat,
            ] {
                state.project_workbench_tab = tab;
                let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
            }
        }
    }

    // Switch to Home and exercise every new format-aware read-only preview kind.
    state.active_view = ActiveView::Home;
    for (res_id, name, kind, structured) in [
        (
            res_pdf,
            "q1_report.pdf",
            PreviewKind::Pdf,
            Some(json!({
                "sections": [
                    { "title": "Page 1", "content": "Executive summary page 1" },
                    { "title": "Page 2", "content": "Financial table page 2" }
                ]
            })),
        ),
        (
            res_xlsx,
            "sales.xlsx",
            PreviewKind::Spreadsheet,
            Some(json!({
                "sheets": [
                    { "name": "Summary", "headers": ["Metric", "Value"], "rows": [["Total", "420000"]] },
                    { "name": "Revenue", "headers": ["Region", "USD"], "rows": [["EMEA", "140000"]] }
                ]
            })),
        ),
        (
            ResourceId::new("res-pptx-1"),
            "deck.pptx",
            PreviewKind::Presentation,
            Some(json!({
                "sections": [
                    { "title": "Slide 1: Agenda", "content": "Welcome\nSpeaker Notes:\nKeep brief" }
                ]
            })),
        ),
        (
            res_html,
            "ops_dashboard.html",
            PreviewKind::HtmlSandboxed,
            Some(json!({
                "stripped_items": ["script element"]
            })),
        ),
        (
            ResourceId::new("res-svg-1"),
            "chart.svg",
            PreviewKind::SvgSandboxed,
            Some(json!({ "stripped_items": [] })),
        ),
        (
            ResourceId::new("res-mmd-1"),
            "arch.mmd",
            PreviewKind::MermaidDiagram,
            None,
        ),
        (
            ResourceId::new("res-tex-1"),
            "paper.tex",
            PreviewKind::LatexSource,
            None,
        ),
    ] {
        let resource = Resource {
            id: res_id,
            project_id: Some(proj_id.clone()),
            session_id: None,
            name: name.to_owned(),
            rel_path: Some(name.to_owned()),
            storage_key: None,
            mime_type: None,
            size_bytes: Some(1024),
            resource_type: ResourceType::GeneratedArtifact,
            origin: ResourceOrigin::AgentGenerated,
            lifecycle: ResourceLifecycleState::Created,
            staged_edit_id: None,
            task_id: None,
            version: 1,
            created_at: 200,
            updated_at: 200,
        };
        state.apply_control_event(ControlEvent::ResourcePreviewLoaded(
            ResourcePreviewPayload {
                resource,
                preview_kind: kind,
                text_content: Some("Preview content".to_owned()),
                tabular_rows: None,
                staged_diff: None,
                source_message_id: None,
                truncated: false,
                error: None,
                structured_preview: structured,
            },
        ));
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }

    // Settle layout across 4 idle frames, then confirm zero continuous idle repaints.
    let mut last_delay = Duration::ZERO;
    for _ in 0..4 {
        let (settle, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        last_delay = settle
            .viewport_output
            .values()
            .map(|o| o.repaint_delay)
            .min()
            .unwrap_or(Duration::MAX);
    }
    assert!(
        last_delay > Duration::from_secs(1),
        "M11 Work Agent UI must remain event-driven with zero idle repaint spinning (got {last_delay:?})"
    );
}
