//! Passive Projects workspace management view (`ActiveView::Projects`):
//! clean, simplified project creation modal with native OS folder picker,
//! optional progressive-disclosure customization, and serene project cards.

use egui::{
    Align, Button, ComboBox, CornerRadius, Frame, Id, Key, Layout, Margin, Modal, RichText, Role,
    Stroke, TextEdit, Ui, Vec2, WidgetInfo,
};
use fastframe_ui::{Button as FfButton, Tag};
use kestrel_core::domain::{ModelId, ProjectRecord, ProviderId};
use kestrel_core::events::AppCommand;

use crate::icons::{Icon, icon_atom};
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
                .on_disabled_hover_text("Finish or cancel the open project dialog first");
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
            "Group related chats around a working folder with optional instructions and shared reference files.",
        )
        .color(tokens.text_secondary),
    );
    ui.add_space(16.0);

    let model_choices: Vec<(ProviderId, ModelId, String)> = state
        .providers
        .values()
        .filter(|p| p.config.enabled)
        .flat_map(|p| {
            let pid = p.config.id.clone();
            let pname = p.config.display_name.clone();
            p.models
                .iter()
                .filter(|m| m.downloaded || p.is_model_loaded(&m.id))
                .map(move |m| {
                    (
                        pid.clone(),
                        m.id.clone(),
                        format!("{} · {}", m.display_name, pname),
                    )
                })
        })
        .collect();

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
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(Icon::Folder.image(tokens.text_secondary, 20.0));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("No projects yet")
                            .strong()
                            .color(tokens.text_primary),
                    );
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Create a project to pick a working folder and keep related chats neatly organized.",
                    )
                    .small()
                    .color(tokens.text_secondary),
                );
                ui.add_space(12.0);
                let cta = ui.add(
                    FfButton::primary("Create project")
                        .icon(Icon::Plus.image(tokens.accent_text, 14.0)),
                );
                cta.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Create first project")
                });
                if cta.clicked() {
                    state.begin_new_project();
                }
            });
    } else {
        for project in visible_projects {
            render_project_card(ui, state, &project, tokens, on_command);
            ui.add_space(10.0);
        }
    }

    if state.project_draft.is_some() {
        render_project_draft_modal(ui, state, &model_choices, tokens, on_command);
    }
}

fn render_project_draft_modal(
    ui: &mut Ui,
    state: &mut UiViewState,
    model_choices: &[(ProviderId, ModelId, String)],
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut submit = false;
    let mut cancel = false;
    let mut pick_folder = false;
    let modal_w = (ui.ctx().content_rect().width() - 32.0).clamp(280.0, 480.0);

    let modal_resp = Modal::new(Id::unique("kestrel_project_draft_modal"))
        .frame(
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(20)),
        )
        .show(ui.ctx(), |ui| {
            ui.set_width(modal_w);
            let Some(draft) = state.project_draft.as_mut() else {
                return;
            };
            let is_edit = draft.editing_id.is_some();
            let title = if is_edit {
                "Edit project"
            } else {
                "Create new project"
            };

            // Title bar with close button
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(title)
                        .font(fastframe_fonts::Weight::SemiBold.font_id(17.0))
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close_btn = ui
                        .add(
                            Button::new(icon_atom(Icon::Close, 15.0, tokens.text_secondary))
                                .frame(false)
                                .min_size(Vec2::splat(26.0)),
                        )
                        .on_hover_text("Close (Esc)");
                    close_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Close project dialog")
                    });
                    if close_btn.clicked() {
                        cancel = true;
                    }
                });
            });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(12.0);

            // 1. Project name (primary field)
            ui.label(
                RichText::new("Project name")
                    .small()
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);
            let name_edit = ui.add(
                TextEdit::singleline(&mut draft.name)
                    .id_salt("kestrel_project_draft_name")
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 8))
                    .hint_text("Project name"),
            );
            name_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Project Name"));
            if name_edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                submit = true;
            }

            ui.add_space(14.0);

            // 2. Working folder (optional) — clean native picker button matching reference
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Working folder")
                        .small()
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.label(
                    RichText::new("(optional)")
                        .small()
                        .color(tokens.text_muted),
                );
            });
            ui.add_space(4.0);

            let has_folder = !draft.root_dir.trim().is_empty();
            let folder_display = if has_folder {
                draft.root_dir.trim().to_owned()
            } else {
                "Choose a folder".to_owned()
            };
            ui.horizontal(|ui| {
                let row_w = if has_folder {
                    (ui.available_width() - 34.0).max(120.0)
                } else {
                    ui.available_width()
                };
                let picker_btn = ui.add(
                    Button::new((
                        icon_atom(
                            Icon::Folder,
                            15.0,
                            if has_folder {
                                tokens.text_primary
                            } else {
                                tokens.text_secondary
                            },
                        ),
                        RichText::new(&folder_display).color(if has_folder {
                            tokens.text_primary
                        } else {
                            tokens.text_secondary
                        }),
                        egui::Atom::grow(),
                        icon_atom(Icon::ChevronRight, 14.0, tokens.text_muted),
                    ))
                    .fill(tokens.bg_input)
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(row_w, 36.0)),
                );
                picker_btn
                    .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Choose a folder"));
                if picker_btn.clicked() {
                    pick_folder = true;
                }

                if has_folder {
                    let clear_btn = ui
                        .add(
                            Button::new(icon_atom(Icon::Close, 13.0, tokens.text_muted))
                                .fill(tokens.bg_input)
                                .stroke(Stroke::new(1.0, tokens.border_subtle))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(28.0, 36.0)),
                        )
                        .on_hover_text("Clear working folder");
                    clear_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Clear working folder")
                    });
                    if clear_btn.clicked() {
                        draft.root_dir.clear();
                    }
                }
            });

            ui.add_space(12.0);

            // Quiet informative callout (honest reflection of Kestrel's actual workspace confinement)
            let callout_fill = ThemeTokens::callout_fill(ui.visuals().dark_mode);
            Frame::NONE
                .fill(callout_fill)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Work with files and commands safely")
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.label(
                        RichText::new(
                            "Tools stay confined to your folder, and every file edit or command asks for your approval.",
                        )
                        .small()
                        .color(tokens.text_secondary),
                    );
                });

            ui.add_space(10.0);

            // 3. Progressive Disclosure: optional Goal, Custom Instructions, Default Model, manual path
            let chevron = if draft.show_more_options {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let more_btn = ui.add(
                Button::new((
                    icon_atom(chevron, 13.0, tokens.text_secondary),
                    RichText::new("More options (goal, instructions, model)")
                        .small()
                        .color(tokens.text_secondary),
                ))
                .frame(false),
            );
            more_btn.widget_info(|| {
                WidgetInfo::selected(
                    Role::Button,
                    true,
                    draft.show_more_options,
                    "Toggle more project options",
                )
            });
            if more_btn.clicked() {
                draft.show_more_options = !draft.show_more_options;
            }

            if draft.show_more_options {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Folder path (manual override)")
                        .small()
                        .color(tokens.text_secondary),
                );
                let root_edit = ui.add(
                    TextEdit::singleline(&mut draft.root_dir)
                        .id_salt("kestrel_project_draft_root_dir")
                        .desired_width(f32::INFINITY)
                        .hint_text("/path/to/your-project"),
                );
                root_edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Project Root Directory")
                });

                ui.add_space(8.0);
                ui.label(RichText::new("Goal").small().color(tokens.text_secondary));
                let goal_edit = ui.add(
                    TextEdit::singleline(&mut draft.goal)
                        .id_salt("kestrel_project_draft_goal")
                        .desired_width(f32::INFINITY)
                        .hint_text("Short objective shared across every chat in this project"),
                );
                goal_edit
                    .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Project Goal"));

                ui.add_space(8.0);
                ui.label(
                    RichText::new("Custom Instructions")
                        .small()
                        .color(tokens.text_secondary),
                );
                let instr_edit = ui.add(
                    TextEdit::multiline(&mut draft.instructions)
                        .id_salt("kestrel_project_draft_instructions")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .hint_text("Optional tone, conventions, or system prompt for this project…"),
                );
                instr_edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Project Custom Instructions")
                });

                if !model_choices.is_empty() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Default Model")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let current_label = match (&draft.default_provider_id, &draft.default_model_id)
                    {
                        (Some(pid), Some(mid)) => model_choices
                            .iter()
                            .find(|(p, m, _)| p == pid && m == mid)
                            .map(|(_, _, l)| l.clone())
                            .unwrap_or_else(|| mid.to_string()),
                        _ => "Inherit active model".to_owned(),
                    };
                    ComboBox::from_id_salt("kestrel_project_draft_model")
                        .width(ui.available_width())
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
            }

            if let Some(ref err) = draft.validation_error {
                ui.add_space(8.0);
                ui.label(RichText::new(err).small().color(tokens.status_error));
            }

            ui.add_space(16.0);

            // Right-aligned desktop dialog actions: Cancel | Create / Save
            let can_submit = !draft.name.trim().is_empty();
            let primary_label = if is_edit { "Save" } else { "Create" };
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let save_btn = ui
                    .add(FfButton::primary(primary_label).disabled(!can_submit))
                    .on_disabled_hover_text("Enter a project name first");
                save_btn
                    .widget_info(|| WidgetInfo::labeled(Role::Button, can_submit, "Save Project"));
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

    if modal_resp.should_close() {
        cancel = true;
    }

    if pick_folder {
        on_command(AppCommand::OpenProjectFolderPicker);
    }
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
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.add(Icon::Folder.image(
                    if is_active {
                        tokens.accent_primary
                    } else {
                        tokens.text_secondary
                    },
                    16.0,
                ));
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
                        format!("{chat_count} chats"),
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
                ui.add_space(4.0);
                ui.label(
                    RichText::new(root)
                        .monospace()
                        .small()
                        .color(tokens.text_muted),
                );
            }

            // Quiet collapsible shared project files (keeps cards uncluttered while preserving full RAG indexing)
            if state.settings.advanced_mode || !files.is_empty() {
                ui.add_space(8.0);
                let files_header = if files.is_empty() {
                    "Shared reference files".to_owned()
                } else {
                    format!("Shared reference files ({})", files.len())
                };
                egui::CollapsingHeader::new(
                    RichText::new(files_header)
                        .small()
                        .color(tokens.text_secondary),
                )
                .id_salt(("kestrel_project_files_collapse", project.id.as_str()))
                .default_open(false)
                .show(ui, |ui| {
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
                    ui.add_space(4.0);
                    let path_draft = state
                        .project_file_path_draft
                        .entry(project.id.clone())
                        .or_default();
                    let mut submit_file = false;
                    ui.horizontal(|ui| {
                        let edit = ui.add(
                            TextEdit::singleline(path_draft)
                                .id_salt(format!("kestrel_proj_file_path_{}", project.id))
                                .desired_width(240.0)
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
            }

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                let open_btn = ui.add(FfButton::primary("Open").small());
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
