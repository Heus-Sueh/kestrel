//! Native Agent Skills (`SKILL.md`) & Parameterized Prompt Templates management view.
//!
//! Strictly passive UI: mutates `UiViewState` drafts and emits `AppCommand`s; performs zero
//! filesystem, SQLite, or network I/O on the UI thread.

use egui::accesskit::Role;
use egui::{Frame, RichText, TextEdit, Ui, WidgetInfo};
use kestrel_core::domain::SkillScope;
use kestrel_core::events::AppCommand;
use kestrel_core::skills::extract_template_variables;

use crate::state::{ActiveView, SkillsViewTab, UiViewState};
use crate::theme::ThemeTokens;

/// Renders the full Skills & Prompt Templates workspace view.
pub fn render_skills_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Skills & Prompt Templates")
                .heading()
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(12.0);
        let skills_tab = ui.selectable_label(
            state.skills_view_tab == SkillsViewTab::Skills,
            format!("Agent Skills ({})", state.skills.len()),
        );
        skills_tab.widget_info(|| {
            WidgetInfo::selected(
                Role::Tab,
                true,
                state.skills_view_tab == SkillsViewTab::Skills,
                "Agent Skills tab",
            )
        });
        if skills_tab.clicked() {
            state.skills_view_tab = SkillsViewTab::Skills;
        }

        let templates_tab = ui.selectable_label(
            state.skills_view_tab == SkillsViewTab::Templates,
            format!("Prompt Templates ({})", state.prompt_templates.len()),
        );
        templates_tab.widget_info(|| {
            WidgetInfo::selected(
                Role::Tab,
                true,
                state.skills_view_tab == SkillsViewTab::Templates,
                "Prompt Templates tab",
            )
        });
        if templates_tab.clicked() {
            state.skills_view_tab = SkillsViewTab::Templates;
        }
    });

    ui.label(
        RichText::new(
            "Load open Agent Skills (SKILL.md + references/scripts/assets) globally or per-project, invoke via @slug or auto-match, and reuse parameterized {{variable}} templates.",
        )
        .small()
        .color(tokens.text_secondary),
    );
    ui.add_space(10.0);

    match state.skills_view_tab {
        SkillsViewTab::Skills => render_skills_tab(ui, state, tokens, on_command),
        SkillsViewTab::Templates => render_templates_tab(ui, state, tokens, on_command),
    }
}

fn render_skills_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let has_active_project_root = state.active_project_has_root_dir();

    ui.horizontal_wrapped(|ui| {
        let new_btn = ui.button("New Skill");
        new_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "New Skill"));
        if new_btn.clicked() {
            state.begin_new_skill();
        }

        let reload_btn = ui.button("Reload Skills");
        reload_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Reload Skills"));
        if reload_btn.clicked() {
            on_command(AppCommand::ReloadSkills {
                project_id: state.active_project_id.clone(),
            });
        }
    });

    ui.add_space(8.0);

    // Install external Agent Skill package directory card.
    card_frame(tokens).show(ui, |ui| {
        ui.label(
            RichText::new("Install External Skill Package")
                .strong()
                .color(tokens.text_primary),
        );
        ui.label(
            RichText::new("Point to a local directory containing SKILL.md (plus optional references/, scripts/, assets/).")
                .small()
                .color(tokens.text_muted),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let input = ui.add(
                TextEdit::singleline(&mut state.skill_install_path_draft)
                    .hint_text("/path/to/external-skill-folder")
                    .desired_width(320.0),
            );
            input.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "External skill directory path")
            });
            ui.checkbox(&mut state.skill_install_to_project, "Install to active project")
                .on_hover_text("Requires an active project with a local root directory configured");
            if !has_active_project_root {
                state.skill_install_to_project = false;
            }
            let can_install = !state.skill_install_path_draft.trim().is_empty();
            let install_btn = ui.add_enabled(can_install, egui::Button::new("Install Skill"));
            install_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, can_install, "Install Skill")
            });
            if install_btn.clicked() {
                let mut cmds = Vec::new();
                state.submit_install_skill(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }
        });
    });

    ui.add_space(10.0);

    // Create / Edit Skill draft form.
    if state.skill_draft.is_some() {
        let mut save_clicked = false;
        let mut cancel_clicked = false;
        card_frame(tokens).show(ui, |ui| {
            if let Some(draft) = state.skill_draft.as_mut() {
                ui.label(
                    RichText::new(if draft.is_edit {
                        "Edit Agent Skill (SKILL.md)"
                    } else {
                        "Create Agent Skill (SKILL.md)"
                    })
                    .strong()
                    .color(tokens.text_primary),
                );
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Slug (@handle):")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let slug_edit = ui.add_enabled(
                        !draft.is_edit,
                        TextEdit::singleline(&mut draft.slug)
                            .hint_text("rust-reviewer")
                            .desired_width(160.0),
                    );
                    slug_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, !draft.is_edit, "Skill slug")
                    });

                    ui.label(RichText::new("Name:").small().color(tokens.text_secondary));
                    let name_edit = ui.add(
                        TextEdit::singleline(&mut draft.name)
                            .hint_text("Rust Code Reviewer")
                            .desired_width(200.0),
                    );
                    name_edit
                        .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Skill name"));
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Description:")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let desc_edit = ui.add(
                        TextEdit::singleline(&mut draft.description)
                            .hint_text("When should Kestrel automatically pick this skill?")
                            .desired_width(360.0),
                    );
                    desc_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Skill description")
                    });
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Tags (comma-separated):")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let tags_edit = ui.add(
                        TextEdit::singleline(&mut draft.tags_csv)
                            .hint_text("rust, clippy, review")
                            .desired_width(240.0),
                    );
                    tags_edit
                        .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Skill tags"));
                    if has_active_project_root && !draft.is_edit {
                        ui.checkbox(&mut draft.scope_is_project, "Project-scoped");
                    }
                });

                ui.add_space(6.0);
                ui.label(
                    RichText::new("Instructions (Markdown body):")
                        .small()
                        .color(tokens.text_secondary),
                );
                let body_edit = ui.add(
                    TextEdit::multiline(&mut draft.body)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY)
                        .hint_text(
                            "Write step-by-step instructions, checklists, and guardrails...",
                        ),
                );
                body_edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Skill instructions")
                });

                if let Some(ref err) = draft.validation_error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).small().color(tokens.status_error));
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let save_btn = ui.button("Save Skill");
                    save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save Skill"));
                    if save_btn.clicked() {
                        save_clicked = true;
                    }
                    let cancel_btn = ui.button("Cancel");
                    cancel_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Cancel skill edit")
                    });
                    if cancel_btn.clicked() {
                        cancel_clicked = true;
                    }
                });
            }
        });
        if save_clicked {
            let mut cmds = Vec::new();
            state.submit_skill_draft(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        } else if cancel_clicked {
            state.skill_draft = None;
        }
        ui.add_space(10.0);
    }

    // Discovered skills list.
    if state.skills.is_empty() {
        card_frame(tokens).show(ui, |ui| {
            ui.label(
                RichText::new("No Agent Skills discovered yet.")
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.label(
                RichText::new(
                    "Create a skill above or install a SKILL.md package into global (<data_dir>/skills/) or project (<root>/.kestrel/skills/ or .agents/skills/) scope.",
                )
                .small()
                .color(tokens.text_secondary),
            );
        });
        return;
    }

    let skills_snapshot: Vec<_> = state
        .skills
        .iter()
        .filter(|skill| {
            state.settings.advanced_mode || !kestrel_core::builtin_skills::is_builtin_skill(skill)
        })
        .cloned()
        .collect();
    for skill in &skills_snapshot {
        let is_builtin = kestrel_core::builtin_skills::is_builtin_skill(skill);
        card_frame(tokens).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut enabled = skill.enabled;
                let cb = ui.checkbox(&mut enabled, "");
                cb.widget_info(|| {
                    WidgetInfo::selected(
                        Role::CheckBox,
                        true,
                        enabled,
                        format!("Enable skill {}", skill.slug),
                    )
                });
                if cb.changed() {
                    on_command(AppCommand::SetSkillEnabled {
                        skill_id: skill.id.clone(),
                        enabled,
                    });
                }

                ui.label(
                    RichText::new(format!("@{}", skill.slug))
                        .strong()
                        .color(tokens.accent_primary),
                );
                ui.label(
                    RichText::new(&skill.name)
                        .strong()
                        .color(tokens.text_primary),
                );
                let scope_badge = if is_builtin {
                    "Built-in"
                } else {
                    match &skill.scope {
                        SkillScope::Global => "Global",
                        SkillScope::Project(_) => "Project",
                    }
                };
                ui.label(
                    RichText::new(format!("[{scope_badge}]"))
                        .small()
                        .color(tokens.text_muted),
                );

                let is_pinned = state
                    .settings
                    .pinned_skills
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&skill.slug));
                let pin_btn = ui.add(
                    fastframe_ui::Button::new(if is_pinned { "Pinned" } else { "Pin" }).small(),
                );
                pin_btn.widget_info(|| {
                    WidgetInfo::selected(
                        Role::CheckBox,
                        true,
                        is_pinned,
                        format!("Pin skill {}", skill.slug),
                    )
                });
                if pin_btn.clicked() {
                    if is_pinned {
                        state
                            .settings
                            .pinned_skills
                            .retain(|s| !s.eq_ignore_ascii_case(&skill.slug));
                    } else {
                        state.settings.pinned_skills.push(skill.slug.clone());
                    }
                    on_command(AppCommand::UpdateSettings(state.settings.clone()));
                }

                let use_btn = ui.add(fastframe_ui::Button::new("Use in Chat").small());
                use_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Use skill @{}", skill.slug))
                });
                if use_btn.clicked() {
                    state.insert_skill_mention(&skill.slug);
                    state.active_view = ActiveView::Home;
                }

                let edit_btn = ui.add_enabled(!is_builtin, egui::Button::new("Edit").small());
                edit_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        !is_builtin,
                        format!("Edit skill {}", skill.slug),
                    )
                });
                if !is_builtin && edit_btn.clicked() {
                    state.begin_edit_skill(skill);
                }

                let del_btn = ui.add_enabled(!is_builtin, egui::Button::new("Delete").small());
                del_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        !is_builtin,
                        format!("Delete skill {}", skill.slug),
                    )
                });
                if !is_builtin && del_btn.clicked() {
                    on_command(AppCommand::DeleteSkill {
                        scope: skill.scope.clone(),
                        slug: skill.slug.clone(),
                    });
                }
            });

            if !skill.description.is_empty() {
                ui.label(
                    RichText::new(&skill.description)
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            if !skill.tags.is_empty() {
                ui.label(
                    RichText::new(format!("Tags: {}", skill.tags.join(", ")))
                        .small()
                        .color(tokens.text_muted),
                );
            }
            if !skill.references.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Auxiliary files:")
                            .small()
                            .color(tokens.text_muted),
                    );
                    for rf in &skill.references {
                        let ref_btn = ui.add(fastframe_ui::Button::new(&rf.rel_path).small());
                        ref_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("View reference {}", rf.rel_path),
                            )
                        });
                        if ref_btn.clicked() {
                            on_command(AppCommand::LoadSkillReference {
                                skill_id: skill.id.clone(),
                                rel_path: rf.rel_path.clone(),
                            });
                        }
                    }
                });
            }
        });
        ui.add_space(6.0);
    }

    if let Some((_, rel_path, content)) = state.skill_reference_preview.clone() {
        ui.add_space(6.0);
        card_frame(tokens).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Reference preview: {rel_path}"))
                        .strong()
                        .color(tokens.text_primary),
                );
                let close_btn = ui.add(fastframe_ui::Button::new("Close").small());
                close_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Close reference preview")
                });
                if close_btn.clicked() {
                    state.skill_reference_preview = None;
                }
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("kestrel_skill_ref_preview_scroll")
                .max_height(180.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(content)
                            .monospace()
                            .small()
                            .color(tokens.text_secondary),
                    );
                });
        });
    }
}

pub(crate) fn render_templates_tab(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let new_btn = ui.button("New Template");
    new_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "New Template"));
    if new_btn.clicked() {
        state.begin_new_template();
    }
    ui.add_space(8.0);

    if state.template_draft.is_some() {
        let mut save_clicked = false;
        let mut cancel_clicked = false;
        card_frame(tokens).show(ui, |ui| {
            if let Some(draft) = state.template_draft.as_mut() {
                ui.label(
                    RichText::new("Prompt Template Editor ({{variable}} or {{variable|default}})")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Name:").small().color(tokens.text_secondary));
                    let name_edit = ui.add(
                        TextEdit::singleline(&mut draft.name)
                            .hint_text("Bug Triage Report")
                            .desired_width(200.0),
                    );
                    name_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Template name")
                    });

                    ui.label(
                        RichText::new("Category:")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let cat_edit = ui.add(
                        TextEdit::singleline(&mut draft.category)
                            .hint_text("Coding / Work")
                            .desired_width(130.0),
                    );
                    cat_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Template category")
                    });

                    ui.label(
                        RichText::new("Optional @skill:")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let sk_edit = ui.add(
                        TextEdit::singleline(&mut draft.skill_slug)
                            .hint_text("rust-reviewer")
                            .desired_width(130.0),
                    );
                    sk_edit.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Template linked skill")
                    });
                });

                ui.add_space(4.0);
                let desc_edit = ui.add(
                    TextEdit::singleline(&mut draft.description)
                        .hint_text("Short description")
                        .desired_width(f32::INFINITY),
                );
                desc_edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Template description")
                });

                ui.add_space(4.0);
                let body_edit = ui.add(
                    TextEdit::multiline(&mut draft.body)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY)
                        .hint_text("Analyze {{target}} focusing on {{focus|correctness}}..."),
                );
                body_edit
                    .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Template body"));

                let detected_vars: Vec<String> = extract_template_variables(&draft.body)
                    .into_iter()
                    .map(|v| match v.default_value {
                        Some(d) => format!("{} (default: {})", v.name, d),
                        None => v.name,
                    })
                    .collect();
                if !detected_vars.is_empty() {
                    ui.label(
                        RichText::new(format!("Detected variables: {}", detected_vars.join(", ")))
                            .small()
                            .color(tokens.accent_primary),
                    );
                }

                if let Some(ref err) = draft.validation_error {
                    ui.label(RichText::new(err).small().color(tokens.status_error));
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let save_btn = ui.button("Save Template");
                    save_btn
                        .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save Template"));
                    if save_btn.clicked() {
                        save_clicked = true;
                    }
                    let cancel_btn = ui.button("Cancel");
                    cancel_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Cancel template edit")
                    });
                    if cancel_btn.clicked() {
                        cancel_clicked = true;
                    }
                });
            }
        });
        if save_clicked {
            let mut cmds = Vec::new();
            state.submit_template_draft(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        } else if cancel_clicked {
            state.template_draft = None;
        }
        ui.add_space(10.0);
    }

    if state.prompt_templates.is_empty() {
        card_frame(tokens).show(ui, |ui| {
            ui.label(
                RichText::new("No prompt templates saved yet.")
                    .strong()
                    .color(tokens.text_primary),
            );
        });
        return;
    }

    let templates_snapshot = state.prompt_templates.clone();
    for tpl in &templates_snapshot {
        card_frame(tokens).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&tpl.name).strong().color(tokens.text_primary));
                if !tpl.category.is_empty() {
                    ui.label(
                        RichText::new(format!("[{}]", tpl.category))
                            .small()
                            .color(tokens.text_muted),
                    );
                }
                if let Some(ref slug) = tpl.skill_slug {
                    ui.label(
                        RichText::new(format!("@{slug}"))
                            .small()
                            .color(tokens.accent_primary),
                    );
                }

                let use_btn = ui.add(fastframe_ui::Button::new("Apply in Chat").small());
                use_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Apply template {}", tpl.name))
                });
                if use_btn.clicked() {
                    state.open_apply_template(tpl.id.clone());
                }

                let edit_btn = ui.add(fastframe_ui::Button::new("Edit").small());
                edit_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Edit template {}", tpl.name))
                });
                if edit_btn.clicked() {
                    state.begin_edit_template(tpl);
                }

                let del_btn = ui.add(
                    egui::Button::new(RichText::new("Delete").small().color(tokens.status_error))
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(egui::Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(egui::CornerRadius::same(8))
                        .min_size(egui::vec2(0.0, 26.0)),
                );
                del_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Delete template {}", tpl.name))
                });
                if del_btn.clicked() {
                    on_command(AppCommand::DeletePromptTemplate {
                        template_id: tpl.id.clone(),
                    });
                }
            });

            if !tpl.description.is_empty() {
                ui.label(
                    RichText::new(&tpl.description)
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            if !tpl.variables.is_empty() {
                ui.label(
                    RichText::new(format!("Variables: {}", tpl.variables.join(", ")))
                        .small()
                        .color(tokens.text_muted),
                );
            }
        });
        ui.add_space(6.0);
    }
}

fn card_frame(tokens: &ThemeTokens) -> Frame {
    tokens.card_frame()
}
