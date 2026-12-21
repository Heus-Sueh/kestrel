//! Acceptance tests for Task 97210 — `Learn` Sidebar Route, `Learn Home`,
//! `Learn Workspace`, and Auto-Harness composer cleanup.

use std::path::PathBuf;

use egui::{Context, RawInput, Rect, Vec2};
use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, SamplingParams,
};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::harness::HarnessId;
use kestrel_core::learn::{
    LearnNotebookSnapshot, SourceRef, SourceScope, derive_notebook_summary, generate_study_pack,
};
use kestrel_core::plan_mode::PlanId;
use kestrel_ui::app::{UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::{LearnSidebarTab, UiViewState};

fn launch_info() -> UiLaunchInfo {
    UiLaunchInfo {
        data_dir: PathBuf::from("/tmp/kestrel-m17-learn-ui"),
        config_path: PathBuf::from("/tmp/kestrel-m17-learn-ui/settings.toml"),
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

fn sample_notebook(id: &str, title: &str) -> LearnNotebookSnapshot {
    let plan_id = PlanId::new(id);
    let scope = SourceScope::new(
        plan_id.clone(),
        true,
        vec![SourceRef {
            id: "src-01".into(),
            path: PathBuf::from("notes/rust_ownership.md"),
            content_hash: "deadbeef".into(),
            label: "rust_ownership.md".into(),
        }],
    );
    let mut pack = generate_study_pack(title, &scope, 100);
    pack.flashcards = vec![
        kestrel_core::learn::Flashcard {
            id: format!("fc-{plan_id}-1"),
            plan_id: plan_id.clone(),
            front: format!("Conceito 1 de {title}?"),
            back: "Definição ancorada na fonte [src-01].".into(),
            difficulty: 1,
            source_ref: "src-01".into(),
            ease_factor: 2.5,
            interval_days: 1,
            repetitions: 0,
            due_at: 100,
            last_correct: None,
        },
        kestrel_core::learn::Flashcard {
            id: format!("fc-{plan_id}-2"),
            plan_id,
            front: format!("Conceito 2 de {title}?"),
            back: "Regra prática extraída da fonte [src-01].".into(),
            difficulty: 2,
            source_ref: "src-01".into(),
            ease_factor: 2.5,
            interval_days: 1,
            repetitions: 0,
            due_at: 100,
            last_correct: None,
        },
    ];
    let summary = derive_notebook_summary(&scope, &pack, None, None, 200);
    LearnNotebookSnapshot {
        summary,
        scope,
        pack,
        audio_overview: None,
    }
}

#[test]
fn learn_home_shows_banner_quick_actions_grid_and_empty_filter_with_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.open_learn();

    // Empty state before any notebooks exist.
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (empty_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let empty_text = collect_text(&empty_out);
    assert!(empty_text.iter().any(|t| t == "Learn"));
    assert!(empty_text.iter().any(|t| t == "+ Novo Caderno"));
    assert!(empty_text.iter().any(|t| t == "Novo Caderno"));
    assert!(empty_text.iter().any(|t| t == "Trilha de Projeto"));
    assert!(empty_text.iter().any(|t| t == "Aprender do Workspace"));
    assert!(
        empty_text
            .iter()
            .any(|t| t.contains("Nenhum caderno criado"))
    );
    assert!(!ctx.has_requested_repaint());

    // Hydrate notebooks with due flashcards -> Daily Review banner & 2-col cards appear.
    let nb1 = sample_notebook("learn-1", "Rust Ownership");
    let nb2 = sample_notebook("learn-2", "SQL Analytics");
    let due = nb1.summary.due_flashcards + nb2.summary.due_flashcards;
    assert!(due > 0);
    state.apply_control_event(ControlEvent::LearnNotebooksLoaded {
        notebooks: vec![nb1, nb2],
        total_due_flashcards: due,
    });
    for _ in 0..3 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (loaded_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let loaded_text = collect_text(&loaded_out);
    assert!(
        loaded_text
            .iter()
            .any(|t| t.contains("Revisão diária") && t.contains(&due.to_string())),
        "expected daily review banner: {loaded_text:?}"
    );
    assert!(loaded_text.iter().any(|t| t == "Revisar agora"));
    assert!(loaded_text.iter().any(|t| t == "Rust Ownership"));
    assert!(loaded_text.iter().any(|t| t == "SQL Analytics"));
    assert!(!ctx.has_requested_repaint());

    // Search filter with zero matches shows clean empty state.
    state.learn_search_query = "zzz-no-match".to_owned();
    for _ in 0..2 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (filter_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let filter_text = collect_text(&filter_out);
    assert!(
        filter_text
            .iter()
            .any(|t| t.contains("Nenhum caderno encontrado"))
    );
    assert!(!ctx.has_requested_repaint());

    // Delete flow: confirmation banner + ControlEvent::LearnNotebookDeleted clears notebook cleanly.
    state.learn_search_query.clear();
    state.learn_confirm_delete = Some(PlanId::new("learn-1"));
    for _ in 0..2 {
        let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    }
    let (confirm_out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
    let confirm_text = collect_text(&confirm_out);
    assert!(confirm_text.iter().any(|t| t == "Apagar caderno?"));
    assert!(confirm_text.iter().any(|t| t == "Apagar"));
    state.apply_control_event(ControlEvent::LearnNotebookDeleted {
        plan_id: PlanId::new("learn-1"),
    });
    assert_eq!(state.learn_notebooks.len(), 1);
    assert!(!ctx.has_requested_repaint());
}

#[test]
fn learn_workspace_renders_top_strip_citations_hint_bar_and_four_tabs_zero_idle_repaints() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let info = launch_info();
    let mut cache = MarkdownBlockCache::new();
    let mut ime = false;
    let mut state = UiViewState::default();

    let conv_id = ConversationId::new("c-learn-ws");
    let msg_id = MessageId::new("m-learn-ws");
    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: Vec::new(),
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: conv_id.clone(),
            title: "Estudo Rust".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: Some(msg_id.clone()),
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 1,
            updated_at: 1,
        },
        messages: vec![Message {
            id: msg_id,
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::Assistant,
            content: "**Sintaxe básica**\nVeja a regra de empréstimo em [src-01, p.12] e use `let x = 1;`.".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: Default::default(),
            created_at: 1,
            completed_at: Some(1),
        }],
    });
    state.apply_control_event(ControlEvent::HarnessSelected {
        conversation_id: conv_id,
        harness: HarnessId::Learn,
        explicit: true,
    });

    let nb = sample_notebook("learn-ws-1", "Rust Ownership");
    state.apply_control_event(ControlEvent::LearnNotebookOpened {
        notebook: Box::new(nb),
    });
    state.learn_status_notice = Some(
        "Material gerado e salvo: 5 lições, 5 flashcards e mapa conceitual (1 fonte(s))."
            .to_owned(),
    );

    for tab in [
        LearnSidebarTab::Guide,
        LearnSidebarTab::Flashcards,
        LearnSidebarTab::Quiz,
    ] {
        state.learn_sidebar_tab = tab;
        for _ in 0..4 {
            let _ = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        }
        let (out, _) = run_frame(&ctx, &mut state, &info, &mut cache, &mut ime);
        let text = collect_text(&out);
        assert!(text.iter().any(|t| t.contains("Voltar para Learn")));
        assert!(text.iter().any(|t| t.contains("Fontes (1)")));
        assert!(text.iter().any(|t| t == "Gerar Material"));
        assert!(text.iter().any(|t| t == "Modo Socrático"));
        assert!(
            text.iter().any(|t| t.contains("Sintaxe básica"))
                && !text.iter().any(|t| t.contains("**Sintaxe básica**")),
            "Learn tutor must render Markdown via MarkdownBlockCache instead of raw asterisks: {text:?}"
        );
        assert!(
            text.iter().any(|t| t.contains("Material gerado e salvo")),
            "expected visible Gerar Material feedback notice: {text:?}"
        );
        assert!(text.iter().any(|t| t == "[src-01, p.12]"));
        // Hint bar stays hidden until a lesson is actively selected.
        assert!(!text.iter().any(|t| t == "Pedir dica leve"));
        assert!(text.iter().any(|t| t == "Guia"));
        assert!(text.iter().any(|t| t == "Flashcards"));
        assert!(text.iter().any(|t| t == "Quiz"));
        // Fake/disconnected tabs must never appear.
        assert!(!text.iter().any(|t| t == "Widget"));
        assert!(!text.iter().any(|t| t == "SQL"));
        assert!(!text.iter().any(|t| t == "Código"));
        assert!(
            !text
                .iter()
                .any(|t| t.contains("confiabilidade do Learn Mode")),
            "Quiz must never show hardcoded Kestrel trivia: {text:?}"
        );
        assert!(
            !ctx.has_requested_repaint(),
            "Learn Workspace tab {tab:?} must settle with zero idle repaints"
        );
    }
}

#[test]
fn learn_notebook_conversations_stay_hidden_from_sidebar_and_tabs() {
    let mut state = UiViewState::default();
    let regular_id = ConversationId::new("c-regular");
    let learn_conv_id = ConversationId::new("c-learn-hidden");

    let mut nb = sample_notebook("learn-hidden-1", "Álgebra Linear");
    nb.summary.conversation_id = Some(learn_conv_id.clone());
    nb.pack.plan.session_id = Some(learn_conv_id.clone());

    state.apply_control_event(ControlEvent::InitialStateLoaded {
        settings: AppSettings::default(),
        conversations: vec![
            kestrel_core::domain::ConversationSummary {
                id: regular_id.clone(),
                title: "Chat normal".into(),
                project_id: None,
                provider_id: None,
                model_id: None,
                active_leaf_message_id: None,
                archived: false,
                created_at: 1,
                updated_at: 1,
            },
            kestrel_core::domain::ConversationSummary {
                id: learn_conv_id.clone(),
                title: "Álgebra Linear".into(),
                project_id: None,
                provider_id: None,
                model_id: None,
                active_leaf_message_id: None,
                archived: false,
                created_at: 2,
                updated_at: 2,
            },
        ],
        providers: Vec::new(),
    });
    state.apply_control_event(ControlEvent::LearnNotebookOpened {
        notebook: Box::new(nb),
    });
    state.apply_control_event(ControlEvent::ConversationLoaded {
        conversation: ConversationRecord {
            id: learn_conv_id.clone(),
            title: "Álgebra Linear".into(),
            project_id: None,
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 2,
            updated_at: 2,
        },
        messages: Vec::new(),
    });

    let visible: Vec<&str> = state
        .visible_conversations_for_sidebar()
        .into_iter()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(visible, vec![regular_id.as_str()]);
    assert!(
        !state.open_session_tabs.contains(&learn_conv_id),
        "Learn notebook conversation must not appear in global session tabs"
    );
}
