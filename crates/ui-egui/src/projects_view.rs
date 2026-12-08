//! Passive Projects workspace management view (`ActiveView::Projects`):
//! create, edit, archive, delete projects, manage shared indexed files, and launch scoped sessions.

use egui::{
    Align, ComboBox, CornerRadius, Frame, Layout, Margin, RichText, Role, Stroke, TextEdit, Ui,
    WidgetInfo,
};
use fastframe_ui::{Button as FfButton, Tag};
use kestrel_core::domain::{ModelId, ProjectRecord, ProviderId};
use kestrel_core::events::AppCommand;

use crate::icons::Icon;
use crate::state::{ActiveView, UiViewState};
use crate::theme::ThemeTokens;

/// Renders the Projects management view.
pub fn render_projects_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let is_editing = state.project_draft.is_some();

    ui.horizontal_wrapped(|ui| {
        ui.heading(RichText::new("Projects").color(tokens.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let new_btn = ui
                .add(
                    FfButton::primary("New Project")
                        .icon(Icon::Plus.image(tokens.accent_text, 14.0))
                        .disabled(is_editing),
                )
                .on_disabled_hover_text("Finish or cancel the current project form first");
            new_btn.widget_info(|| WidgetInfo::labeled(Role::Button, !is_editing, "New Project"));
            if new_btn.clicked() {
                state.begin_new_project();
            }

            let show_arch_cb = ui.checkbox(&mut state.show_archived_projects, "Show archived");
            show_arch_cb.widget_info(|| {
                WidgetInfo::labeled(Role::CheckBox, true, "Show archived projects")
            });
        });
    });

    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Organize conversations into independent projects with custom instructions, goals, and shared indexed files for automatic lexical RAG.",
        )
        .color(tokens.text_secondary),
    );
    ui.add_space(14.0);

    let model_choices: Vec<(ProviderId, ModelId, String)> = state
        .providers
        .values()
        .filter(|p| p.config.enabled)
        .flat_map(|p| {
            let pid = p.config.id.clone();
            let pname = p.config.display_name.clone();
            p.models.iter().map(move |m| {
                (
                    pid.clone(),
                    m.id.clone(),
                    format!("{} · {}", m.display_name, pname),
                )
            })
        })
        .collect();

    if state.project_draft.is_some() {
        render_project_draft_editor(ui, state, &model_choices, tokens, on_command);
        ui.add_space(14.0);
    }

    let visible_projects: Vec<ProjectRecord> = state
        .projects
        .iter()
        .filter(|p| state.show_archived_projects || !p.archived)
        .cloned()
        .collect();

    if visible_projects.is_empty() {
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("No workspace projects yet.")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Create a project to keep goals, custom instructions, shared reference documents, and tabbed chat sessions neatly separated.",
                    )
                    .small()
                    .color(tokens.text_secondary),
                );
            });
        return;
    }

    for project in visible_projects {
        render_project_card(ui, state, &project, tokens, on_command);
        ui.add_space(10.0);
    }
}

fn render_project_draft_editor(
    ui: &mut Ui,
    state: &mut UiViewState,
    model_choices: &[(ProviderId, ModelId, String)],
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut submit = false;
    let mut cancel = false;

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.accent_primary))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            let Some(draft) = state.project_draft.as_mut() else {
                return;
            };
            let title = if draft.editing_id.is_some() {
                "Edit Project"
            } else {
                "New Project"
            };
            ui.label(RichText::new(title).strong().color(tokens.text_primary));
            ui.add_space(8.0);

            ui.label(RichText::new("Name").small().color(tokens.text_secondary));
            let name_edit = ui.add(
                TextEdit::singleline(&mut draft.name)
                    .id_salt("kestrel_project_draft_name")
                    .desired_width(340.0)
                    .hint_text("Q4 Launch, Rust Compiler Study, Client Proposal…"),
            );
            name_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Project Name"));

            ui.add_space(6.0);
            ui.label(RichText::new("Goal").small().color(tokens.text_secondary));
            let goal_edit = ui.add(
                TextEdit::singleline(&mut draft.goal)
                    .id_salt("kestrel_project_draft_goal")
                    .desired_width(480.0)
                    .hint_text("Concise objective shared across every session in this project"),
            );
            goal_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Project Goal"));

            ui.add_space(6.0);
            ui.label(
                RichText::new("Custom Instructions")
                    .small()
                    .color(tokens.text_secondary),
            );
            let instr_edit = ui.add(
                TextEdit::multiline(&mut draft.instructions)
                    .id_salt("kestrel_project_draft_instructions")
                    .desired_rows(4)
                    .desired_width(480.0)
                    .hint_text(
                        "Project-specific system prompt, tone, constraints, and conventions…",
                    ),
            );
            instr_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Project Custom Instructions")
            });

            ui.add_space(6.0);
            ui.label(
                RichText::new("Workspace Root Directory (optional)")
                    .small()
                    .color(tokens.text_secondary),
            );
            let root_edit = ui.add(
                TextEdit::singleline(&mut draft.root_dir)
                    .id_salt("kestrel_project_draft_root_dir")
                    .desired_width(420.0)
                    .hint_text("/home/user/Work/my-repo"),
            );
            root_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Project Root Directory")
            });

            if !model_choices.is_empty() {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Default Model (optional)")
                        .small()
                        .color(tokens.text_secondary),
                );
                let current_label = match (&draft.default_provider_id, &draft.default_model_id) {
                    (Some(pid), Some(mid)) => model_choices
                        .iter()
                        .find(|(p, m, _)| p == pid && m == mid)
                        .map(|(_, _, l)| l.clone())
                        .unwrap_or_else(|| mid.to_string()),
                    _ => "Inherit active model".to_owned(),
                };
                ComboBox::from_id_salt("kestrel_project_draft_model")
                    .selected_text(current_label)
                    .show_ui(ui, |ui| {
                        let none_selected = draft.default_model_id.is_none();
                        if ui
                            .selectable_label(none_selected, "Inherit active model")
                            .clicked()
                        {
                            draft.default_provider_id = None;
                            draft.default_model_id = None;
                        }
                        for (pid, mid, label) in model_choices {
                            let is_sel = draft.default_provider_id.as_ref() == Some(pid)
                                && draft.default_model_id.as_ref() == Some(mid);
                            if ui.selectable_label(is_sel, label).clicked() {
                                draft.default_provider_id = Some(pid.clone());
                                draft.default_model_id = Some(mid.clone());
                            }
                        }
                    });
            }

            if let Some(ref err) = draft.validation_error {
                ui.add_space(6.0);
                ui.label(RichText::new(err).small().color(tokens.status_error));
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let save_btn = ui.add(FfButton::primary("Save Project"));
                save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save Project"));
                if save_btn.clicked() {
                    submit = true;
                }

                let cancel_btn = ui.add(FfButton::new("Cancel"));
                cancel_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Cancel Project Editor")
                });
                if cancel_btn.clicked() {
                    cancel = true;
                }
            });
        });

    if submit {
        let mut cmds = Vec::new();
        state.submit_project_draft(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    } else if cancel {
        state.cancel_project_draft();
    }
}

fn render_project_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    project: &ProjectRecord,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let is_active = state.active_project_id.as_ref() == Some(&project.id);
    let chat_count = state.conversation_count_for_project(&project.id);
    let files = state
        .project_files
        .get(&project.id)
        .cloned()
        .unwrap_or_default();
    let border = if is_active {
        tokens.accent_primary
    } else {
        tokens.border_subtle
    };

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&project.name)
                        .strong()
                        .color(tokens.text_primary),
                );
                if is_active {
                    ui.add(
                        Tag::custom(
                            "Active",
                            tokens.bg_sidebar,
                            tokens.status_ok,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                }
                if project.archived {
                    ui.add(
                        Tag::custom(
                            "Archived",
                            tokens.bg_sidebar,
                            tokens.status_warn,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                }
                ui.add(
                    Tag::custom(
                        format!("{chat_count} chats · {} files", files.len()),
                        tokens.bg_sidebar,
                        tokens.text_secondary,
                        tokens.border_subtle,
                    )
                    .small(),
                );
            });

            if !project.goal.trim().is_empty() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(&project.goal)
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            if let Some(ref root) = project.root_dir {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("Root: {root}"))
                        .monospace()
                        .small()
                        .color(tokens.text_muted),
                );
            }

            // Shared project files (indexed for lexical RAG)
            ui.add_space(8.0);
            Frame::NONE
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Shared Project Files (Indexed for RAG)")
                            .small()
                            .strong()
                            .color(tokens.text_secondary),
                    );
                    if !files.is_empty() {
                        ui.add_space(4.0);
                        for f in &files {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(&f.filename)
                                        .monospace()
                                        .small()
                                        .color(tokens.text_primary),
                                );
                                ui.label(
                                    RichText::new(format!("({} B)", f.size_bytes))
                                        .small()
                                        .color(tokens.text_muted),
                                );
                                let rm_btn = ui.small_button("Remove");
                                rm_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Remove project file {}", f.filename),
                                    )
                                });
                                if rm_btn.clicked() {
                                    let mut cmds = Vec::new();
                                    state.delete_project_file(
                                        project.id.clone(),
                                        f.id.clone(),
                                        &mut cmds,
                                    );
                                    for cmd in cmds {
                                        on_command(cmd);
                                    }
                                }
                            });
                        }
                    }
                    ui.add_space(6.0);
                    let path_draft = state
                        .project_file_path_draft
                        .entry(project.id.clone())
                        .or_default();
                    let mut submit_file = false;
                    ui.horizontal(|ui| {
                        let edit = ui.add(
                            TextEdit::singleline(path_draft)
                                .id_salt(format!("kestrel_proj_file_path_{}", project.id))
                                .desired_width(260.0)
                                .hint_text("/path/to/spec.md or notes.pdf"),
                        );
                        edit.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::TextInput,
                                true,
                                format!("Shared file path for project {}", project.name),
                            )
                        });
                        let add_btn = ui.add(FfButton::new("Index File").small());
                        add_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Index file into project {}", project.name),
                            )
                        });
                        if add_btn.clicked() {
                            submit_file = true;
                        }
                    });
                    if submit_file {
                        let mut cmds = Vec::new();
                        state.submit_project_file_path(&project.id, &mut cmds);
                        for cmd in cmds {
                            on_command(cmd);
                        }
                    }
                });

            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                let open_btn = ui.add(FfButton::primary("Open Workspace").small());
                open_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Open project {}", project.name),
                    )
                });
                if open_btn.clicked() {
                    let mut cmds = Vec::new();
                    state.select_project(Some(project.id.clone()), &mut cmds);
                    state.active_view = ActiveView::Home;
                    for cmd in cmds {
                        on_command(cmd);
                    }
                }

                let new_sess_btn = ui.add(
                    FfButton::new("New Session")
                        .icon(Icon::Plus.image(tokens.text_primary, 13.0))
                        .small(),
                );
                new_sess_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("New session in project {}", project.name),
                    )
                });
                if new_sess_btn.clicked() {
                    let mut cmds = Vec::new();
                    state.select_project(Some(project.id.clone()), &mut cmds);
                    state.new_session_in_project(Some(project.id.clone()), &mut cmds);
                    for cmd in cmds {
                        on_command(cmd);
                    }
                }

                let edit_btn = ui.add(FfButton::new("Edit").small());
                edit_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Edit project {}", project.name),
                    )
                });
                if edit_btn.clicked() {
                    state.begin_edit_project(project);
                }

                let arch_label = if project.archived {
                    "Unarchive"
                } else {
                    "Archive"
                };
                let arch_btn = ui.add(FfButton::new(arch_label).small());
                arch_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("{arch_label} project {}", project.name),
                    )
                });
                if arch_btn.clicked() {
                    on_command(AppCommand::ArchiveProject {
                        project_id: project.id.clone(),
                        archived: !project.archived,
                    });
                }

                let del_btn = ui.add(FfButton::destructive("Delete").small());
                del_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Delete project {}", project.name),
                    )
                });
                if del_btn.clicked() {
                    state.request_delete_project(project.id.clone(), project.name.clone());
                }
            });
        });
}
