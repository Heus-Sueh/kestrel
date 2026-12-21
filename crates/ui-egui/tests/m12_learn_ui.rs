use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{AppSettings, ConversationId, ConversationRecord, SamplingParams};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::harness::HarnessId;
use kestrel_core::learn::{SourceRef, SourceScope, generate_study_pack};
use kestrel_core::plan_mode::PlanId;
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{AgentPanelTab, LearnSidebarTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m12-learn-ui"),
        config_path: PathBuf::from("/tmp/kestrel-m12-learn-ui/settings.toml"),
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
                Vec2::new(1360.0, 900.0),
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

#[test]
fn learn_mode_hint_chips_and_four_sidebar_tabs_settle_zero_idle_repaints() {
    let ctx = Context::default();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();

    let conv_id = ConversationId::new("conv-learn-ui");
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Rust Study".into(),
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
    state.apply_control_event(ControlEvent::HarnessSelected {
        conversation_id: conv_id,
        harness: HarnessId::Learn,
        explicit: true,
    });

    let scope = SourceScope::new(
        PlanId::new("learn-ui"),
        true,
        vec![SourceRef {
            id: "src-01".into(),
            path: PathBuf::from("rust_book.md"),
            content_hash: "1234".into(),
            label: "rust_book.md".into(),
        }],
    );
    state.learn_study_pack = Some(generate_study_pack("Rust Ownership", &scope, 1));
    state.agent_panel_open = true;
    state.agent_panel_tab = AgentPanelTab::Learn;

    for tab in [
        LearnSidebarTab::Path,
        LearnSidebarTab::Map,
        LearnSidebarTab::Practice,
        LearnSidebarTab::Audio,
    ] {
        state.learn_sidebar_tab = tab;
        for _ in 0..4 {
            let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        }
        let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        let text = collect_text(&out);
        assert!(
            text.iter().any(|t| t.contains("Give me a hint")),
            "Learn mode must display Socratic hint chips: {text:?}"
        );
        assert!(
            text.iter().any(|t| t.contains("Study Notebook")),
            "Learn panel must show dedicated Study Notebook header: {text:?}"
        );
        assert!(
            !ctx.has_requested_repaint(),
            "Learn sidebar tab {tab:?} must settle with zero idle repaints"
        );
    }
}
