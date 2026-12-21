//! `Learn Home` (`ActiveView::Learn`, `LearnViewMode::Home`) — Task 97210.
//!
//! Pure passive view consuming `UiViewState::learn_notebooks` and dispatching
//! typed `AppCommand::DispatchLearnHomeAction` commands off the UI thread.

use egui::accesskit::Role;
use egui::{
    Align, CornerRadius, Frame, Layout, Margin, ProgressBar, RichText, Stroke, TextEdit, Ui, Vec2,
    WidgetInfo,
};
use fastframe_fonts::Weight;
use fastframe_ui::{Button as FfButton, Empty};
use kestrel_core::events::AppCommand;
use kestrel_core::learn::{LearnHomeAction, LearnNotebookSnapshot};

use crate::components::{page_header, resource_card_frame, status_badge};
use crate::icons::Icon;
use crate::state::{LearnCreateMode, UiViewState};
use crate::theme::ThemeTokens;

/// Renders Screen 1 (`Learn Home`) inside the main canvas.
pub fn render_learn_home(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);

    // Header: title, short description, and primary '+ New Notebook' action.
    page_header(
        ui,
        "Learn",
        "Source-grounded notebooks, guided practice paths, and local review with zero extra VRAM.",
        tokens,
        |ui| {
            let new_btn = ui.add(FfButton::primary("+ New Notebook"));
            new_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Create new study notebook")
            });
            if new_btn.clicked() {
                state.learn_create_mode = Some(LearnCreateMode::SourceNotebook);
                state.learn_create_topic.clear();
            }
        },
    );

    ui.add_space(10.0);

    // Daily Review Banner (visible strictly when total_due_flashcards > 0).
    let due_total = state.learn_total_due_flashcards;
    if due_total > 0 {
        let dark = ui.visuals().dark_mode;
        let fill = tokens.accent_tint(dark);
        Frame::NONE
            .fill(fill)
            .stroke(Stroke::new(1.0, tokens.accent_primary))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(Icon::BookOpen.image(tokens.accent_primary, 16.0));
                    ui.add_space(6.0);
                    let card_word = if due_total == 1 {
                        "card due"
                    } else {
                        "cards due"
                    };
                    ui.label(
                        RichText::new(format!("Daily review: {due_total} {card_word}"))
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let rev_btn = ui.add(FfButton::primary("Review now").small());
                        rev_btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, "Review due flashcards")
                        });
                        if rev_btn.clicked() {
                            state.learn_sidebar_tab = crate::state::LearnSidebarTab::Flashcards;
                            on_command(AppCommand::DispatchLearnHomeAction(
                                LearnHomeAction::StartDailyReview,
                            ));
                        }
                    });
                });
            });
        ui.add_space(14.0);
    }

    // Inline notebook creation card when user picks a Quick Action or '+ New Notebook'.
    if let Some(mode) = state.learn_create_mode {
        render_create_notebook_card(ui, state, mode, tokens, font_scale, on_command);
        ui.add_space(14.0);
    }

    // Quick Actions (3 balanced cards).
    ui.label(
        RichText::new("Quick actions")
            .font(Weight::SemiBold.font_id(15.0 * font_scale))
            .color(tokens.text_primary),
    );
    ui.add_space(6.0);
    let avail_w = ui.available_width();
    let cols = if avail_w >= 640.0 { 3 } else { 1 };
    let spacing = 10.0;
    let card_w = if cols == 3 {
        ((avail_w - spacing * 2.0) / 3.0).max(160.0)
    } else {
        avail_w
    };

    let actions = [
        (
            LearnCreateMode::SourceNotebook,
            Icon::BookOpen,
            "New Notebook",
            "Gather PDFs, notes, CSVs, or code into a closed notebook with verifiable citations.",
            "Create notebook",
        ),
        (
            LearnCreateMode::ProjectPath,
            Icon::LayoutGrid,
            "Project Path",
            "Hands-on sequential steps ending in a verified workspace project.",
            "Create path",
        ),
        (
            LearnCreateMode::FromWorkspace,
            Icon::Terminal,
            "Learn from Workspace",
            "Turn a project file or test failure into a guided micro-exercise.",
            "Use workspace",
        ),
    ];

    if cols == 3 {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = spacing;
            for (mode, icon, title, desc, cta) in actions {
                ui.allocate_ui_with_layout(
                    Vec2::new(card_w, 128.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        render_quick_action_card(
                            ui, state, mode, icon, title, desc, cta, tokens, font_scale,
                        );
                    },
                );
            }
        });
    } else {
        for (mode, icon, title, desc, cta) in actions {
            render_quick_action_card(ui, state, mode, icon, title, desc, cta, tokens, font_scale);
            ui.add_space(8.0);
        }
    }

    ui.add_space(18.0);

    // Continue studying: header + search filter.
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Continue studying")
                .font(Weight::SemiBold.font_id(15.0 * font_scale))
                .color(tokens.text_primary),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let search_resp = ui.add(
                TextEdit::singleline(&mut state.learn_search_query)
                    .id_salt("kestrel_learn_home_search")
                    .hint_text("Filter notebooks…")
                    .desired_width(220.0),
            );
            search_resp.widget_info(|| WidgetInfo::labeled(Role::Search, true, "Filter notebooks"));
        });
    });
    ui.add_space(8.0);

    let query = state.learn_search_query.trim().to_ascii_lowercase();
    let filtered: Vec<LearnNotebookSnapshot> = state
        .learn_notebooks
        .iter()
        .filter(|nb| {
            query.is_empty()
                || nb.summary.title.to_ascii_lowercase().contains(&query)
                || nb
                    .scope
                    .sources
                    .iter()
                    .any(|s| s.label.to_ascii_lowercase().contains(&query))
        })
        .cloned()
        .collect();

    if state.learn_notebooks.is_empty() {
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                Empty::new()
                    .icon(Icon::BookOpen.image(tokens.text_muted, 24.0))
                    .title("No notebooks yet")
                    .description(
                        "Click \"+ New Notebook\" or choose one of the quick actions above to start a guided study path.",
                    )
                    .min_height(150.0),
            );
        });
        return;
    }

    if filtered.is_empty() {
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                Empty::new()
                    .icon(Icon::Search.image(tokens.text_muted, 22.0))
                    .title("No matching notebooks")
                    .description("Try another search term or clear the filter.")
                    .min_height(120.0),
            );
        });
        return;
    }

    // Responsive 2-column grid of Study Notebook cards.
    let grid_cols = if ui.available_width() >= 580.0 { 2 } else { 1 };
    let grid_gap = 12.0;
    let nb_card_w = if grid_cols == 2 {
        ((ui.available_width() - grid_gap) * 0.5).max(240.0)
    } else {
        ui.available_width()
    };

    for chunk in filtered.chunks(grid_cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = grid_gap;
            for nb in chunk {
                ui.allocate_ui_with_layout(
                    Vec2::new(nb_card_w, 136.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        render_notebook_card(ui, state, nb, tokens, font_scale, on_command);
                    },
                );
            }
        });
        ui.add_space(grid_gap);
    }
}

fn render_create_notebook_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    mode: LearnCreateMode,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let heading = match mode {
        LearnCreateMode::SourceNotebook => "New Source Notebook",
        LearnCreateMode::ProjectPath => "New Project Path",
        LearnCreateMode::FromWorkspace => "Learn from Workspace",
    };
    let hint = match mode {
        LearnCreateMode::SourceNotebook => "e.g. Compiler Architecture, Intermediate SQL…",
        LearnCreateMode::ProjectPath => "e.g. Build a Rust CLI, Refactor REST API…",
        LearnCreateMode::FromWorkspace => {
            "e.g. Understand the borrow checker error in this module…"
        }
    };

    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(heading)
                .font(Weight::SemiBold.font_id(14.5 * font_scale))
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);
        let input = ui.add(
            TextEdit::singleline(&mut state.learn_create_topic)
                .id_salt("kestrel_learn_create_topic")
                .hint_text(hint)
                .desired_width(ui.available_width()),
        );
        input.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Notebook topic"));
        ui.add_space(8.0);
        // Sources (PDF, Markdown, TXT, CSV, code) picked at notebook creation time.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            let add_src_btn = ui.add(
                FfButton::new("Add sources")
                    .icon(Icon::Paperclip.image(tokens.text_secondary, 13.0))
                    .small(),
            );
            add_src_btn.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    "Add PDF, Markdown, or code when creating the notebook",
                )
            });
            if add_src_btn.clicked() {
                on_command(AppCommand::OpenLearnCreateSourcePicker);
            }
            if state.learn_create_sources.is_empty() {
                ui.label(
                    RichText::new("Optional now — PDF, Markdown, TXT, CSV, or code.")
                        .small()
                        .color(tokens.text_muted),
                );
            } else {
                let mut remove_idx = None;
                for (idx, path) in state.learn_create_sources.iter().enumerate() {
                    let fname = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("source");
                    let chip = ui.add(FfButton::ghost(format!("{fname} ×")).small());
                    if chip.clicked() {
                        remove_idx = Some(idx);
                    }
                }
                if let Some(idx) = remove_idx {
                    state.learn_create_sources.remove(idx);
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Model:").small().color(tokens.text_secondary));
            crate::learn_workspace::render_learn_model_picker(
                ui,
                state,
                tokens,
                "kestrel_learn_create_model_picker",
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("Language:")
                    .small()
                    .color(tokens.text_secondary),
            );
            crate::learn_workspace::render_learn_language_picker(
                ui,
                state,
                "kestrel_learn_create_lang_picker",
            );
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let cta_label = if state.learn_create_sources.is_empty() {
                "Create & open"
            } else {
                "Create with sources"
            };
            let create = ui.add(FfButton::primary(cta_label).small());
            create.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Create and open notebook")
            });
            if create.clicked() {
                let topic = state.learn_create_topic.trim().to_owned();
                let project_id = state.active_project_id.clone();
                let source_paths = std::mem::take(&mut state.learn_create_sources);
                let has_sources = !source_paths.is_empty();
                let action = match mode {
                    LearnCreateMode::SourceNotebook => LearnHomeAction::CreateSourceNotebook {
                        topic,
                        project_id,
                        source_paths,
                    },
                    LearnCreateMode::ProjectPath => {
                        LearnHomeAction::CreateProjectPath { topic, project_id }
                    }
                    LearnCreateMode::FromWorkspace => LearnHomeAction::LearnFromWorkspace {
                        topic,
                        project_id,
                        source_path: source_paths
                            .first()
                            .and_then(|p| p.to_str().map(str::to_owned)),
                    },
                };
                state.learn_auto_generate_on_open = has_sources;
                state.learn_create_mode = None;
                state.learn_create_topic.clear();
                on_command(AppCommand::DispatchLearnHomeAction(action));
            }
            if ui.add(FfButton::ghost("Cancel").small()).clicked() {
                state.learn_create_mode = None;
                state.learn_create_sources.clear();
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn render_quick_action_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    mode: LearnCreateMode,
    icon: Icon,
    title: &str,
    desc: &str,
    cta: &str,
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.add(icon.image(tokens.accent_primary, 16.0));
            ui.label(
                RichText::new(title)
                    .font(Weight::SemiBold.font_id(13.5 * font_scale))
                    .color(tokens.text_primary),
            );
        });
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(desc).small().color(tokens.text_secondary)).wrap());
        ui.add_space(8.0);
        let btn = ui.add(FfButton::new(cta).small());
        btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, title));
        if btn.clicked() {
            state.learn_create_mode = Some(mode);
            state.learn_create_topic.clear();
        }
    });
}

fn render_notebook_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    nb: &LearnNotebookSnapshot,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let s = &nb.summary;
    let total = s.total_lessons.max(1);
    let frac = (s.mastered_lessons as f32 / total as f32).clamp(0.0, 1.0);

    resource_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if s.due_flashcards > 0 {
                    status_badge(
                        ui,
                        &format!("{} due", s.due_flashcards),
                        tokens.status_warn,
                        tokens,
                    );
                }
                ui.add_space(6.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&s.title)
                                .font(Weight::SemiBold.font_id(14.0 * font_scale))
                                .color(tokens.text_primary),
                        )
                        .truncate(),
                    );
                });
            });
        });
        ui.add_space(4.0);
        let sources_lbl = if s.source_count == 1 {
            "1 source".to_owned()
        } else {
            format!("{} sources", s.source_count)
        };
        let streak_lbl = if s.streak_days == 1 {
            "1-day streak".to_owned()
        } else {
            format!("{}-day streak", s.streak_days)
        };
        ui.label(
            RichText::new(format!(
                "{sources_lbl}  ·  {}/{} lessons  ·  {streak_lbl}",
                s.mastered_lessons, s.total_lessons
            ))
            .small()
            .color(tokens.text_secondary),
        );
        ui.add_space(6.0);
        ui.add(
            ProgressBar::new(frac)
                .desired_height(6.0)
                .fill(tokens.accent_primary),
        );
        ui.add_space(8.0);
        let confirming_delete = state.learn_confirm_delete.as_ref() == Some(&s.plan_id);
        if confirming_delete {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Delete notebook?")
                        .small()
                        .strong()
                        .color(tokens.status_error),
                );
                let confirm_btn = ui.add(FfButton::destructive("Delete").small());
                confirm_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Confirm delete {}", s.title))
                });
                if confirm_btn.clicked() {
                    state.learn_confirm_delete = None;
                    on_command(AppCommand::DeleteLearnNotebook {
                        plan_id: s.plan_id.clone(),
                    });
                }
                if ui.add(FfButton::ghost("Cancel").small()).clicked() {
                    state.learn_confirm_delete = None;
                }
            });
        } else {
            ui.horizontal(|ui| {
                let open_btn = ui.add(FfButton::new("Open notebook").small());
                open_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Open notebook {}", s.title))
                });
                if open_btn.clicked() {
                    state.open_learn_workspace(s.plan_id.clone());
                    on_command(AppCommand::DispatchLearnHomeAction(
                        LearnHomeAction::OpenNotebook {
                            plan_id: s.plan_id.clone(),
                        },
                    ));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let del_btn = ui.add(
                        FfButton::icon_only(Icon::Trash.image(tokens.text_muted, 14.0))
                            .small()
                            .accessibility_label(format!("Delete notebook {}", s.title))
                            .tooltip("Delete notebook"),
                    );
                    if del_btn.clicked() {
                        state.learn_confirm_delete = Some(s.plan_id.clone());
                    }
                });
            });
        }
    });
}
