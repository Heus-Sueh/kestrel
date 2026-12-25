use std::sync::{Arc, Mutex};

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{AppSettings, ProjectId, ProjectRecord};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryCandidate, MemoryCapturePolicy, MemoryId,
    MemoryKind, MemoryRecord, MemoryScopeFilter, normalize_content_sha256,
};
use kestrel_core::state_store::EvidenceRef;
use kestrel_ui::memory_view::render_memory_view;
use kestrel_ui::state::{ActiveView, MemoryViewTab, UiViewState};
use kestrel_ui::theme::{ThemeTokens, apply_theme};

fn sample_state() -> UiViewState {
    let mut state = UiViewState::default();
    let pid = ProjectId::new("proj-m13");
    state.projects.push(ProjectRecord {
        id: pid.clone(),
        name: "Kestrel".into(),
        goal: "Fast native desktop AI".into(),
        instructions: String::new(),
        root_dir: None,
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 100,
        updated_at: 100,
    });
    state.active_project_id = Some(pid.clone());
    state.active_view = ActiveView::Memory;
    state.memory_loaded_once = true;
    state.settings = AppSettings::default();
    state.apply_control_event(ControlEvent::MemoriesLoaded {
        scope: MemoryScopeFilter::GlobalAndProject(pid.clone()),
        memories: vec![
            MemoryRecord {
                id: MemoryId::new("m1"),
                kind: MemoryKind::Global,
                project_id: None,
                category: kestrel_core::memory::MemoryCategory::TechnicalContext,
                origin: kestrel_core::memory::MemoryOrigin::Explicit,
                durability: kestrel_core::memory::MemoryDurability::Permanent,
                confidence: 1.0,
                revision: 1,
                source_observation_ids: Vec::new(),
                title: "GPU limit".into(),
                content: "RX 7600 8 GB VRAM — serialize local inference.".into(),
                content_sha256: normalize_content_sha256(
                    "RX 7600 8 GB VRAM — serialize local inference.",
                ),
                source_ref: "user:manual".into(),
                evidence_ref: Some(EvidenceRef::UserConfirmed),
                pinned: true,
                conflict_group_id: Some("cg-1".into()),
                expires_at: None,
                access_count: 3,
                last_used_at: Some(150),
                created_at: 100,
                updated_at: 150,
            },
            MemoryRecord {
                id: MemoryId::new("m2"),
                kind: MemoryKind::Global,
                project_id: None,
                category: kestrel_core::memory::MemoryCategory::TechnicalContext,
                origin: kestrel_core::memory::MemoryOrigin::Inferred,
                durability: kestrel_core::memory::MemoryDurability::Permanent,
                confidence: 0.8,
                revision: 1,
                source_observation_ids: Vec::new(),
                title: "GPU limit alt".into(),
                content: "Do not serialize local inference.".into(),
                content_sha256: normalize_content_sha256("Do not serialize local inference."),
                source_ref: "user:manual".into(),
                evidence_ref: Some(EvidenceRef::UserConfirmed),
                pinned: false,
                conflict_group_id: Some("cg-1".into()),
                expires_at: None,
                access_count: 1,
                last_used_at: None,
                created_at: 120,
                updated_at: 120,
            },
        ],
    });
    state.apply_control_event(ControlEvent::DecisionsLoaded {
        project_id: pid.clone(),
        decisions: vec![DecisionRecord {
            id: DecisionId::new("d1"),
            project_id: pid,
            title: "Use rustls".into(),
            summary: "Standardize on rustls without OpenSSL.".into(),
            rationale: "Lean cross-platform TLS".into(),
            status: DecisionStatus::Active,
            superseded_by: None,
            source_ref: "user:manual".into(),
            evidence_ref: Some(EvidenceRef::UserConfirmed),
            created_at: 100,
            updated_at: 100,
        }],
    });
    state
}

#[test]
fn memory_inspector_renders_dark_light_zero_idle_repaints_and_accesskit() {
    for (name, tokens) in [
        ("dark", ThemeTokens::dark()),
        ("light", ThemeTokens::light()),
    ] {
        let ctx = Context::default();
        ctx.enable_accesskit();
        let mut state = sample_state();
        apply_theme(&ctx, &state.settings);
        let cmds: Arc<Mutex<Vec<AppCommand>>> = Arc::new(Mutex::new(Vec::new()));
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(980.0, 680.0),
            )),
            ..Default::default()
        };
        let cmds_ref = Arc::clone(&cmds);
        let mut out1_has_accesskit = false;
        let mut last_out = None;
        for step in 0..4 {
            raw.time = Some(f64::from(step));
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                // Mirror app.rs's outer `kestrel_workspace_scroll` to catch nested ScrollArea clipping.
                egui::ScrollArea::vertical()
                    .id_salt("test_outer_workspace_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        render_memory_view(ui, &mut state, &tokens, &mut |cmd| {
                            cmds_ref.lock().unwrap().push(cmd);
                        });
                    });
            });
            out.textures_delta.clear();
            if step == 0 {
                out1_has_accesskit = out.platform_output.accesskit_update.is_some();
            }
            last_out = Some(out);
        }
        assert!(out1_has_accesskit, "{name}: AccessKit tree must be emitted");
        let settled = last_out.expect("settled frame");
        let painted_texts: Vec<String> = settled
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect();
        for expected in [
            "Add verified memory",
            "Save memory",
            "GPU limit",
            "Explicit",
            "Inferred",
            "Audit",
            "Export MD",
            "Import MD",
            "Edit",
            "Delete",
            "Not a conflict",
        ] {
            assert!(
                painted_texts.iter().any(|t| t.contains(expected)),
                "{name}: expected '{expected}' to be painted without clipping (got: {painted_texts:?})"
            );
        }
        let max_y = settled
            .shapes
            .iter()
            .filter(|c| matches!(c.shape, egui::Shape::Text(_)))
            .map(|c| c.shape.visual_bounding_rect().bottom())
            .fold(0.0_f32, f32::max);
        assert!(
            max_y > 280.0,
            "{name}: Memory Inspector must not collapse vertically (max_y={max_y})"
        );
        assert!(
            !settled
                .viewport_output
                .values()
                .any(|v| v.repaint_delay.is_zero()),
            "{name}: Memory Inspector must settle with zero continuous idle repaints"
        );

        // Decisions sub-tab also renders cleanly with zero idle repaints.
        state.memory_view_tab = MemoryViewTab::Decisions;
        let mut dec_out = None;
        for step in 4..8 {
            raw.time = Some(f64::from(step));
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("test_outer_workspace_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        render_memory_view(ui, &mut state, &tokens, &mut |_| {});
                    });
            });
            out.textures_delta.clear();
            dec_out = Some(out);
        }
        let dec_settled = dec_out.expect("decisions settled frame");
        let dec_texts: Vec<String> = dec_settled
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect();
        for expected in ["Project:", "Kestrel", "Supersede", "Deprecate", "Delete"] {
            assert!(
                dec_texts.iter().any(|t| t.contains(expected)),
                "{name}: Decisions tab missing '{expected}' (got: {dec_texts:?})"
            );
        }
        assert!(
            !dec_settled
                .viewport_output
                .values()
                .any(|v| v.repaint_delay.is_zero()),
            "{name}: Decisions tab must settle with zero idle repaints"
        );
    }
}

#[test]
fn memory_event_folding_and_default_policy_are_ask() {
    let mut state = UiViewState::default();
    assert_eq!(
        state.settings.memory_capture_policy,
        MemoryCapturePolicy::Ask
    );
    let cand = MemoryCandidate {
        id: "cand-1".into(),
        kind: MemoryKind::Episodic,
        project_id: None,
        conversation_id: None,
        category: kestrel_core::memory::MemoryCategory::ProjectContext,
        origin: kestrel_core::memory::MemoryOrigin::Inferred,
        durability: kestrel_core::memory::MemoryDurability::Permanent,
        confidence: 0.9,
        is_explicit_request: false,
        supersedes_memory_id: None,
        title: "Fix cargo build".into(),
        content: "Passed --offline".into(),
        source_ref: "conv:1:tool:2".into(),
        evidence_ref: Some(EvidenceRef::CommandSuccess {
            command_id: "c2".into(),
            exit_code: 0,
        }),
        created_at: 200,
    };
    state.apply_control_event(ControlEvent::MemoryCandidateSuggested { candidate: cand });
    assert_eq!(state.pending_memory_candidates.len(), 1);
    state.apply_control_event(ControlEvent::MemoryCandidateResolved {
        candidate_id: "cand-1".into(),
    });
    assert!(state.pending_memory_candidates.is_empty());
}
