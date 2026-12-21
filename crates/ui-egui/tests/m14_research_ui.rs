use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{AppSettings, ConversationId, ModelId, ProviderId};
use kestrel_core::events::AppCommand;
use kestrel_core::harness::HarnessId;
use kestrel_core::research::{
    ResearchBudget, ResearchBudgetUsed, ResearchSessionId, ResearchSessionRecord,
    ResearchSessionStatus, ResearchStage, ResearchSummary, RetrievalMode,
};
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::UiViewState;

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m14-ui"),
        config_path: PathBuf::from("/tmp/kestrel-m14-ui/settings.toml"),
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
                Vec2::new(1280.0, 860.0),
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

fn collect_text(out: &egui::FullOutput) -> String {
    out.shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn slash_research_with_topic_starts_job_and_bare_switches_harness() {
    let mut state = UiViewState::default();
    state.selected_model = Some((ProviderId::new("lemonade"), ModelId::new("m1")));
    let cid = ConversationId::new("conv-r1");
    state.active_chat.conversation = Some(kestrel_core::domain::ConversationRecord {
        id: cid.clone(),
        title: "Research test".to_owned(),
        project_id: None,
        provider_id: Some(ProviderId::new("lemonade")),
        model_id: Some(ModelId::new("m1")),
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: Default::default(),
        archived: false,
        created_at: 0,
        updated_at: 0,
    });

    state.active_chat.composer_text = "/research quantum error correction".to_owned();
    let mut cmds = Vec::new();
    state.submit_composer(&mut cmds);
    assert!(cmds.iter().any(|c| matches!(
        c,
        AppCommand::StartDeepResearch { topic, .. } if topic == "quantum error correction"
    )));

    state.active_chat.composer_text = "/research".to_owned();
    let mut cmds2 = Vec::new();
    state.submit_composer(&mut cmds2);
    assert_eq!(state.active_harnesses.get(&cid), Some(&HarnessId::Research));
    assert!(cmds2.iter().any(|c| matches!(
        c,
        AppCommand::SetHarnessMode {
            harness: Some(HarnessId::Research),
            ..
        }
    )));
}

#[test]
fn research_card_simple_vs_advanced_and_zero_idle_repaints() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::default();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings = AppSettings {
        advanced_mode: false,
        ..AppSettings::default()
    };
    state.research_sessions.push(ResearchSessionRecord {
        id: ResearchSessionId::new("rs-1"),
        project_id: None,
        conversation_id: None,
        job_id: None,
        provider_id: ProviderId::new("lemonade"),
        model_id: ModelId::new("m1"),
        topic: "Local RAG benchmarks".to_owned(),
        status: ResearchSessionStatus::Completed,
        current_stage: ResearchStage::PersistArtifacts,
        retrieval_mode: RetrievalMode::Hybrid,
        sub_queries: vec!["sqlite fts5 rrf".to_owned()],
        executed_queries: vec!["sqlite fts5 rrf".to_owned()],
        pending_urls: Vec::new(),
        budget: ResearchBudget::default(),
        budget_used: ResearchBudgetUsed {
            sub_queries: 1,
            searches: 1,
            pages: 3,
        },
        report_markdown: "# Research Report: Local RAG benchmarks\nGrounded summary [S1]."
            .to_owned(),
        report_artifact_version_id: None,
        summary: ResearchSummary {
            total_sources: 3,
            supported_claims: 2,
            high_confidence_claims: 1,
            medium_confidence_claims: 1,
            contradicted_claims: 1,
            unsupported_claims: 0,
        },
        error_message: None,
        created_at: 100,
        updated_at: 101,
        completed_at: Some(101),
    });

    // Simple Mode hides internal retrieval_mode / sub_queries.
    let (out_simple, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let simple_text = collect_text(&out_simple);
    assert!(simple_text.contains("Local RAG benchmarks"));
    assert!(simple_text.contains("3 sources, 2 verified, 1 contradicted, 0 unsupported"));
    assert!(!simple_text.contains("sqlite fts5 rrf"));
    assert!(!simple_text.contains("Retrieval:"));

    // Advanced Mode exposes retrieval mode, budget usage, and sub-queries.
    state.settings.advanced_mode = true;
    let (out_adv, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let adv_text = collect_text(&out_adv);
    assert!(adv_text.contains("Retrieval: hybrid"));
    assert!(adv_text.contains("sqlite fts5 rrf"));

    // Settled idle frames (after layout settle from toggling advanced_mode) request no repaint loop.
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let (out_idle, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let repaint_after = out_idle
        .viewport_output
        .values()
        .map(|v| v.repaint_delay)
        .min()
        .unwrap_or(std::time::Duration::MAX);
    assert!(
        repaint_after >= std::time::Duration::from_secs(1),
        "expected zero idle repaint loop, got {repaint_after:?}"
    );
}

#[test]
fn failed_or_multiline_research_card_truncates_shows_error_hides_exports_and_dismisses() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::default();
    let mut ime = false;
    let mut state = UiViewState::default();
    state.settings = AppSettings {
        advanced_mode: false,
        ..AppSettings::default()
    };
    let sid = ResearchSessionId::new("rs-fail");
    state.research_sessions.push(ResearchSessionRecord {
        id: sid.clone(),
        project_id: None,
        conversation_id: None,
        job_id: None,
        provider_id: ProviderId::new("lemonade"),
        model_id: ModelId::new("m1"),
        topic: "First line of a very long multi-line prompt\n\nSecond paragraph that must not expand the card forever and ever and ever".to_owned(),
        status: ResearchSessionStatus::Failed,
        current_stage: ResearchStage::Index,
        retrieval_mode: RetrievalMode::Fts5Only,
        sub_queries: Vec::new(),
        executed_queries: Vec::new(),
        pending_urls: Vec::new(),
        budget: ResearchBudget::default(),
        budget_used: ResearchBudgetUsed::default(),
        report_markdown: String::new(),
        report_artifact_version_id: None,
        summary: ResearchSummary::default(),
        error_message: Some("Web search rate-limited by Exa free tier".to_owned()),
        created_at: 100,
        updated_at: 101,
        completed_at: Some(101),
    });

    let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let txt = collect_text(&out);
    assert!(txt.contains("Web search rate-limited by Exa free tier"));
    assert!(txt.contains("Dismiss"));
    assert!(!txt.contains("Saving report"));
    assert!(!txt.contains("Export PDF"));
    assert!(!txt.contains("forever and ever"));

    state.dismissed_research_ids.insert(sid);
    let (out_after, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    assert!(!collect_text(&out_after).contains("Deep Research"));

    // Terminal orphan sessions loaded from SQLite on restart stay hidden on New Chat.
    let mut restarted = UiViewState::default();
    let old_orphan = ResearchSessionRecord {
        id: ResearchSessionId::new("rs-old-orphan"),
        project_id: None,
        conversation_id: None,
        job_id: None,
        provider_id: ProviderId::new("lemonade"),
        model_id: ModelId::new("m1"),
        topic: "Old finished run".to_owned(),
        status: ResearchSessionStatus::Completed,
        current_stage: ResearchStage::PersistArtifacts,
        retrieval_mode: RetrievalMode::Fts5Only,
        sub_queries: Vec::new(),
        executed_queries: Vec::new(),
        pending_urls: Vec::new(),
        budget: ResearchBudget::default(),
        budget_used: ResearchBudgetUsed::default(),
        report_markdown: String::new(),
        report_artifact_version_id: None,
        summary: ResearchSummary::default(),
        error_message: None,
        created_at: 100,
        updated_at: 101,
        completed_at: Some(101),
    };
    restarted.apply_control_event(kestrel_core::events::ControlEvent::ResearchSessionsLoaded(
        vec![old_orphan],
    ));
    let (out_restart, _) = run_frame(&ctx, &mut restarted, &info, &mut cache, &mut ime);
    assert!(!collect_text(&out_restart).contains("Old finished run"));
}
