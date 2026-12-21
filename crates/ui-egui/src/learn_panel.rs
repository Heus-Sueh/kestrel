//! Intuitive, visual `egui` Study Notebook panel for M12 / Learn Mode (`Task 97204`).
//!
//! Streamlined 3-tab panel matching `Learn Workspace`: **Guide**, **Flashcards**, **Quiz**.

use egui::{ProgressBar, RichText, ScrollArea, TextEdit, Ui};
use fastframe_fonts::Weight;
use fastframe_ui::{Button as FfButton, Tab, TabBar, tab_bar_styles};
use kestrel_core::events::AppCommand;
use kestrel_core::learn::{
    LearnNodeKind, MasteryState, ReviewQuality, SourceRef, SourceScope, generate_study_pack,
    schedule_next_review, unlock_ready_learn_nodes,
};
use kestrel_core::plan_mode::PlanId;

use crate::components::{resource_card_frame, status_badge};
use crate::icons::Icon;
use crate::state::{LearnSidebarTab, UiViewState};
use crate::theme::ThemeTokens;

/// Renders the clean, self-contained M12 `Study Notebook` sidebar workspace.
pub fn render_learn_panel(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);

    let active_sources: Vec<SourceRef> = state
        .active_project_id
        .as_ref()
        .and_then(|pid| state.project_files.get(pid))
        .map(|files| {
            files
                .iter()
                .enumerate()
                .map(|(i, f)| SourceRef {
                    id: format!("src-{:02}", i + 1),
                    path: std::path::PathBuf::from(&f.rel_path),
                    content_hash: f.sha256.clone(),
                    label: f.filename.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    // 1. Plain-language Study sources & Create Study Plan card.
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.add(Icon::BookOpen.image(tokens.accent_primary, 15.0));
            ui.label(
                RichText::new("Study sources")
                    .font(Weight::SemiBold.font_id(13.5 * font_scale))
                    .color(tokens.text_primary),
            );
            let pill = if active_sources.is_empty() {
                "No files yet".to_owned()
            } else if active_sources.len() == 1 {
                "1 file".to_owned()
            } else {
                format!("{} files", active_sources.len())
            };
            status_badge(
                ui,
                &pill,
                if active_sources.is_empty() {
                    tokens.text_muted
                } else {
                    tokens.status_ok
                },
                tokens,
            );
        });

        ui.add_space(6.0);
        ui.add(
            TextEdit::singleline(&mut state.learn_topic_draft)
                .id_salt("kestrel_learn_topic_input")
                .hint_text("What do you want to learn? (e.g. Python)")
                .desired_width(ui.available_width()),
        );
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui
                .add(FfButton::primary("Create Study Plan").small())
                .clicked()
            {
                let plan_id = PlanId::new(
                    state
                        .active_chat
                        .conversation
                        .as_ref()
                        .map(|c| format!("learn-{}", c.id.as_str()))
                        .unwrap_or_else(|| "learn-notebook".to_owned()),
                );
                let scope = SourceScope::new(plan_id, true, active_sources.clone());
                let now = now_unix_secs();
                let pack = generate_study_pack(&state.learn_topic_draft, &scope, now);
                state.learn_study_pack = Some(pack);
                state.learn_active_flashcard_idx = 0;
                state.learn_flashcard_flipped = false;
                state.learn_sidebar_tab = LearnSidebarTab::Guide;
            }
            if ui
                .add(FfButton::new("Add file").small())
                .on_hover_text("Attach a PDF, note, or code file to study from")
                .clicked()
            {
                on_command(AppCommand::OpenAttachmentPicker {
                    allow_images: state.active_model_supports_vision(),
                });
            }
        });
    });

    ui.add_space(8.0);

    // 2. Clean 3-tab switcher (fits comfortably at >= 260px).
    let mut tab_idx = match state.learn_sidebar_tab {
        LearnSidebarTab::Guide => 0usize,
        LearnSidebarTab::Flashcards => 1usize,
        LearnSidebarTab::Quiz => 2usize,
    };
    let tab_resp = TabBar::new("kestrel_learn_inner_tabs", &mut tab_idx)
        .style(&tab_bar_styles::Segmented)
        .small()
        .fill()
        .tab(Tab::new("Guide"))
        .tab(Tab::new("Flashcards"))
        .tab(Tab::new("Quiz"))
        .show(ui);
    if tab_resp.changed {
        state.learn_sidebar_tab = match tab_idx {
            0 => LearnSidebarTab::Guide,
            1 => LearnSidebarTab::Flashcards,
            _ => LearnSidebarTab::Quiz,
        };
    }
    ui.add_space(8.0);

    ScrollArea::vertical()
        .id_salt("kestrel_learn_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| match state.learn_sidebar_tab {
            LearnSidebarTab::Guide => render_path_tab(ui, state, tokens, font_scale),
            LearnSidebarTab::Flashcards => render_practice_tab(ui, state, tokens, font_scale),
            LearnSidebarTab::Quiz => render_practice_tab(ui, state, tokens, font_scale),
        });
}

fn render_onboarding_card(ui: &mut Ui, tokens: &ThemeTokens, font_scale: f32) {
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("How Learn Mode works")
                .font(Weight::SemiBold.font_id(14.5 * font_scale))
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);
        for (num, title, desc) in [
            (
                "1",
                "Pick a topic or file",
                "Type a subject above or click Add file to study from your own PDFs or notes.",
            ),
            (
                "2",
                "Create a Study Plan",
                "Builds a step-by-step path, visual concept map, and practice flashcards.",
            ),
            (
                "3",
                "Learn without spoilers",
                "Ask the tutor in chat — it gives gentle hints and never edits your files.",
            ),
        ] {
            ui.horizontal(|ui| {
                status_badge(ui, num, tokens.accent_primary, tokens);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(title)
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.label(RichText::new(desc).small().color(tokens.text_secondary));
                });
            });
            ui.add_space(5.0);
        }
    });
}

fn render_path_tab(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens, font_scale: f32) {
    let Some(ref mut pack) = state.learn_study_pack else {
        render_onboarding_card(ui, tokens, font_scale);
        return;
    };

    let total = pack.plan.steps.len().max(1);
    let mastered = pack
        .node_meta
        .iter()
        .filter(|m| m.mastery_state == MasteryState::Mastered)
        .count();
    let frac = mastered as f32 / total as f32;

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{mastered} of {} mastered", pack.plan.steps.len()))
                .small()
                .strong()
                .color(tokens.text_primary),
        );
    });
    ui.add_space(4.0);
    ui.add(
        ProgressBar::new(frac)
            .desired_height(6.0)
            .fill(tokens.accent_primary),
    );
    ui.add_space(8.0);

    let mut mark_done_id: Option<String> = None;
    for step in &pack.plan.steps {
        let meta = pack.node_meta.iter().find(|m| m.task_id == step.id);
        let (kind_lbl, mastery, color) = match meta {
            Some(m) => {
                let c = match m.mastery_state {
                    MasteryState::Mastered => tokens.status_ok,
                    MasteryState::InProgress => tokens.status_warn,
                    MasteryState::Available => tokens.accent_primary,
                    MasteryState::Locked => tokens.text_muted,
                };
                (m.node_kind.label(), m.mastery_state, c)
            }
            None => (
                LearnNodeKind::Concept.label(),
                MasteryState::Locked,
                tokens.text_muted,
            ),
        };
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("{}. {}", step.order, step.title))
                        .strong()
                        .color(tokens.text_primary),
                );
                status_badge(ui, mastery.label(), color, tokens);
            });
            ui.label(RichText::new(kind_lbl).small().color(tokens.text_muted));
            if mastery == MasteryState::Available || mastery == MasteryState::InProgress {
                ui.add_space(4.0);
                if ui.add(FfButton::ghost("Mark done").small()).clicked() {
                    mark_done_id = Some(step.id.clone());
                }
            }
        });
        ui.add_space(6.0);
    }

    if let Some(id) = mark_done_id {
        if let Some(m) = pack.node_meta.iter_mut().find(|m| m.task_id == id) {
            m.mastery_state = MasteryState::Mastered;
            m.attempts = m.attempts.saturating_add(1);
            m.last_verified_at = Some(now_unix_secs());
        }
        unlock_ready_learn_nodes(&pack.plan, &mut pack.node_meta);
    }
}

fn render_practice_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    let Some(ref mut pack) = state.learn_study_pack else {
        render_onboarding_card(ui, tokens, font_scale);
        return;
    };

    if pack.flashcards.is_empty() {
        return;
    }
    let idx = state
        .learn_active_flashcard_idx
        .min(pack.flashcards.len() - 1);
    let card_total = pack.flashcards.len();

    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("Card {} of {card_total}", idx + 1))
                    .strong()
                    .color(tokens.text_primary),
            );
            status_badge(
                ui,
                &pack.flashcards[idx].source_ref,
                tokens.accent_primary,
                tokens,
            );
            if pack.flashcards[idx].repetitions > 0 {
                status_badge(
                    ui,
                    &format!("Next: {}d", pack.flashcards[idx].interval_days),
                    tokens.status_ok,
                    tokens,
                );
            }
        });
        ui.add_space(10.0);
        let body = if state.learn_flashcard_flipped {
            &pack.flashcards[idx].back
        } else {
            &pack.flashcards[idx].front
        };
        ui.label(
            RichText::new(if state.learn_flashcard_flipped {
                "Answer"
            } else {
                "Question"
            })
            .small()
            .color(tokens.text_muted),
        );
        ui.add_space(2.0);
        ui.label(RichText::new(body).color(tokens.text_primary));
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(
                    FfButton::new(if state.learn_flashcard_flipped {
                        "Show question"
                    } else {
                        "Show answer"
                    })
                    .small(),
                )
                .clicked()
            {
                state.learn_flashcard_flipped = !state.learn_flashcard_flipped;
            }
            if state.learn_flashcard_flipped {
                let now = now_unix_secs();
                for (lbl, q) in [
                    ("Again", ReviewQuality::Again),
                    ("Hard", ReviewQuality::Hard),
                    ("Good", ReviewQuality::Good),
                    ("Easy", ReviewQuality::Easy),
                ] {
                    if ui.add(FfButton::ghost(lbl).small()).clicked() {
                        schedule_next_review(&mut pack.flashcards[idx], q, now);
                        state.learn_active_flashcard_idx = (idx + 1) % card_total;
                        state.learn_flashcard_flipped = false;
                    }
                }
            }
        });
    });
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}
