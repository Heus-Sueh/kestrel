//! Intuitive, visual `egui` Study Notebook panel for M12 / Learn Mode (`Task 97204`).
//!
//! Designed for zero jargon:
//! - Plain-language **Study sources** header with a real `Add file` button and topic field.
//! - Guided 3-step onboarding before a study plan is generated.
//! - **Path**: progress bar + interactive `Mark done` button that unlocks the next prerequisite.
//! - **Map**: real node-and-arrow concept diagram painted natively with `egui::Painter`
//!   (raw Mermaid syntax stays tucked behind a collapsed `Show Mermaid source` toggle).
//! - **Practice**: interactive flip-cards with SM-2 interval feedback (`Again/Hard/Good/Easy`).
//! - **Audio**: clear explanation + readable two-speaker script (CPU TTS optional).

use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, ProgressBar, Rect, RichText, ScrollArea, Stroke,
    StrokeKind, TextEdit, Ui, Vec2,
};
use fastframe_fonts::Weight;
use fastframe_ui::{Button as FfButton, Tab, TabBar, tab_bar_styles};
use kestrel_core::events::AppCommand;
use kestrel_core::learn::{
    AudioOverviewResult, LearnNodeKind, MasteryState, ReviewQuality, SourceRef, SourceScope,
    generate_study_pack, schedule_next_review, unlock_ready_learn_nodes,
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
                state.learn_sidebar_tab = LearnSidebarTab::Path;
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

    // 2. Clean 4-tab switcher (fits comfortably at >= 260px).
    let mut tab_idx = match state.learn_sidebar_tab {
        LearnSidebarTab::Path => 0usize,
        LearnSidebarTab::Map => 1usize,
        LearnSidebarTab::Practice => 2usize,
        LearnSidebarTab::Audio => 3usize,
    };
    let tab_resp = TabBar::new("kestrel_learn_inner_tabs", &mut tab_idx)
        .style(&tab_bar_styles::Segmented)
        .small()
        .fill()
        .tab(Tab::new("Path"))
        .tab(Tab::new("Map"))
        .tab(Tab::new("Practice"))
        .tab(Tab::new("Audio"))
        .show(ui);
    if tab_resp.changed {
        state.learn_sidebar_tab = match tab_idx {
            0 => LearnSidebarTab::Path,
            1 => LearnSidebarTab::Map,
            2 => LearnSidebarTab::Practice,
            _ => LearnSidebarTab::Audio,
        };
    }
    ui.add_space(8.0);

    ScrollArea::vertical()
        .id_salt("kestrel_learn_panel_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| match state.learn_sidebar_tab {
            LearnSidebarTab::Path => render_path_tab(ui, state, tokens, font_scale),
            LearnSidebarTab::Map => render_map_tab(ui, state, &active_sources, tokens, font_scale),
            LearnSidebarTab::Practice => render_practice_tab(ui, state, tokens, font_scale),
            LearnSidebarTab::Audio => {
                render_audio_tab(ui, state, &active_sources, tokens, font_scale, on_command)
            }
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

fn render_map_tab(
    ui: &mut Ui,
    state: &UiViewState,
    sources: &[SourceRef],
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    let Some(ref pack) = state.learn_study_pack else {
        render_onboarding_card(ui, tokens, font_scale);
        return;
    };

    // Draw a real visual node-and-arrow concept diagram natively with `egui::Painter`!
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(format!("Concept map · {}", pack.topic))
                .font(Weight::SemiBold.font_id(13.5 * font_scale))
                .color(tokens.text_primary),
        );
        ui.add_space(8.0);

        let node_w = (ui.available_width() - 12.0).clamp(160.0, 290.0);
        let node_h = 38.0;
        let gap_y = 22.0;
        let nodes: Vec<(String, MasteryState)> = pack
            .plan
            .steps
            .iter()
            .map(|s| {
                let st = pack
                    .node_meta
                    .iter()
                    .find(|m| m.task_id == s.id)
                    .map_or(MasteryState::Locked, |m| m.mastery_state);
                (s.title.clone(), st)
            })
            .collect();

        let total_h = nodes.len() as f32 * node_h + (nodes.len().saturating_sub(1)) as f32 * gap_y;
        let (canvas_rect, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), total_h.max(60.0)),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(canvas_rect);
        let center_x = canvas_rect.center().x;

        for (i, (label, mastery)) in nodes.iter().enumerate() {
            let y = canvas_rect.top() + i as f32 * (node_h + gap_y);
            let rect = Rect::from_center_size(
                Pos2::new(center_x, y + node_h * 0.5),
                Vec2::new(node_w, node_h),
            );
            let (fill, stroke_col) = match (i == 0, mastery) {
                (_, MasteryState::Mastered) => (
                    Color32::from_rgba_unmultiplied(
                        tokens.status_ok.r(),
                        tokens.status_ok.g(),
                        tokens.status_ok.b(),
                        28,
                    ),
                    tokens.status_ok,
                ),
                (true, _) | (_, MasteryState::Available) => (
                    Color32::from_rgba_unmultiplied(
                        tokens.accent_primary.r(),
                        tokens.accent_primary.g(),
                        tokens.accent_primary.b(),
                        30,
                    ),
                    tokens.accent_primary,
                ),
                _ => (tokens.bg_input, tokens.border_subtle),
            };
            painter.rect(
                rect,
                CornerRadius::same(9),
                fill,
                Stroke::new(1.2, stroke_col),
                StrokeKind::Inside,
            );
            let short_lbl = if label.chars().count() > 30 {
                format!("{}…", label.chars().take(29).collect::<String>())
            } else {
                label.clone()
            };
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                short_lbl,
                FontId::proportional(12.5 * font_scale),
                tokens.text_primary,
            );

            // Connecting arrow to the next step card.
            if i + 1 < nodes.len() {
                let p0 = Pos2::new(center_x, rect.bottom());
                let p1 = Pos2::new(center_x, rect.bottom() + gap_y);
                painter.line_segment([p0, p1], Stroke::new(1.4, tokens.border_control));
                painter.line_segment(
                    [p1, Pos2::new(center_x - 4.5, p1.y - 6.0)],
                    Stroke::new(1.4, tokens.border_control),
                );
                painter.line_segment(
                    [p1, Pos2::new(center_x + 4.5, p1.y - 6.0)],
                    Stroke::new(1.4, tokens.border_control),
                );
            }
        }

        if !sources.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Grounded in: {}",
                    sources
                        .iter()
                        .map(|s| s.label.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
                .small()
                .color(tokens.text_muted),
            );
        }
    });

    ui.add_space(6.0);
    egui::CollapsingHeader::new(
        RichText::new("Show Mermaid source")
            .small()
            .color(tokens.text_muted),
    )
    .id_salt("kestrel_learn_mermaid_source")
    .show(ui, |ui| {
        ui.label(
            RichText::new(&pack.concept_map_mermaid)
                .small()
                .monospace()
                .color(tokens.text_secondary),
        );
    });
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

fn render_audio_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    sources: &[SourceRef],
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Audio Study Summary")
                .font(Weight::SemiBold.font_id(14.0 * font_scale))
                .color(tokens.text_primary),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Creates a short two-speaker study script off the UI thread. Local CPU TTS (Piper or Kokoro) is checked in the background when generating.",
            )
            .small()
            .color(tokens.text_secondary),
        );
        ui.add_space(8.0);
        if ui
            .add(FfButton::primary("Create Study Script").small())
            .clicked()
        {
            let plan_id = PlanId::new("learn-audio");
            let scope = SourceScope::new(plan_id.clone(), true, sources.to_vec());
            let topic = if state.learn_topic_draft.trim().is_empty() {
                "Study Notebook".to_owned()
            } else {
                state.learn_topic_draft.trim().to_owned()
            };
            on_command(AppCommand::GenerateLearnAudioOverview {
                plan_id,
                topic,
                scope,
            });
        }
    });

    if let Some(ref result) = state.learn_audio_overview {
        ui.add_space(8.0);
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match result {
                AudioOverviewResult::AudioFile {
                    tts_engine,
                    output_path,
                    script_markdown,
                } => {
                    status_badge(
                        ui,
                        &format!("Audio ready ({tts_engine})"),
                        tokens.status_ok,
                        tokens,
                    );
                    ui.label(
                        RichText::new(output_path.display().to_string())
                            .small()
                            .monospace()
                            .color(tokens.text_muted),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(script_markdown)
                            .small()
                            .color(tokens.text_secondary),
                    );
                }
                AudioOverviewResult::MarkdownFallback {
                    script_markdown, ..
                } => {
                    status_badge(ui, "Readable script", tokens.accent_primary, tokens);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(script_markdown)
                            .small()
                            .color(tokens.text_secondary),
                    );
                }
            }
        });
    }
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}
