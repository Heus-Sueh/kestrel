//! On-demand agent activity and read-only workspace file panel.

use std::hash::{DefaultHasher, Hash, Hasher};

use egui::{Align, Button, Layout, RichText, Role, ScrollArea, Ui, WidgetInfo};
use kestrel_core::domain::{MessageId, ProjectId};
use kestrel_core::events::{AppCommand, ToolActivityPhase};

use crate::icons::{Icon, icon_atom};
use crate::markdown::{MarkdownBlockCache, MarkdownRenderStyle};
use crate::state::{AgentPanelTab, UiViewState};
use crate::theme::ThemeTokens;

const WORKSPACE_READ_LIMIT_BYTES: usize = 256 * 1024;

pub fn render_agent_panel(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.set_min_width(280.0);
    ui.set_max_width(560.0);
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Agent workspace").color(tokens.text_primary));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close = ui
                    .add(
                        Button::new(icon_atom(Icon::Close, 14.0, tokens.text_secondary))
                            .frame(false),
                    )
                    .on_hover_text("Close agent workspace");
                close.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Close agent actions and files")
                });
                if close.clicked() {
                    state.agent_panel_open = false;
                }
            });
        });

        ui.horizontal(|ui| {
            let activity =
                ui.selectable_label(state.agent_panel_tab == AgentPanelTab::Activity, "Activity");
            activity.widget_info(|| WidgetInfo::labeled(Role::Tab, true, "Agent activity"));
            if activity.clicked() {
                state.agent_panel_tab = AgentPanelTab::Activity;
            }
            let files = ui.selectable_label(state.agent_panel_tab == AgentPanelTab::Files, "Files");
            files.widget_info(|| WidgetInfo::labeled(Role::Tab, true, "Project files"));
            if files.clicked() {
                state.agent_panel_tab = AgentPanelTab::Files;
            }
        });
        ui.separator();

        match state.agent_panel_tab {
            AgentPanelTab::Activity => render_activity(ui, state, tokens),
            AgentPanelTab::Files => {
                render_files(ui, state, tokens, md_cache, on_command);
            }
        }
    });
}

fn render_activity(ui: &mut Ui, state: &UiViewState, tokens: &ThemeTokens) {
    let conversation_id = state
        .active_chat
        .conversation
        .as_ref()
        .map(|conversation| conversation.id.clone());
    let activity: Vec<_> = state
        .tool_activity_order
        .iter()
        .filter(|(id, _)| Some(id) == conversation_id.as_ref())
        .filter_map(|key| state.tool_activity.get(key).cloned())
        .collect();

    if activity.is_empty() {
        ui.add_space(12.0);
        ui.label(
            RichText::new("Agent actions will appear here as the conversation works.")
                .color(tokens.text_secondary),
        );
        return;
    }

    ScrollArea::vertical()
        .id_salt("kestrel_agent_activity_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for item in activity {
                ui.horizontal(|ui| {
                    let (status, color) = match item.phase {
                        ToolActivityPhase::Requested => ("Queued", tokens.text_secondary),
                        ToolActivityPhase::AwaitingApproval => {
                            ("Needs approval", tokens.status_warn)
                        }
                        ToolActivityPhase::Running => ("Working", tokens.accent_primary),
                        ToolActivityPhase::Completed => ("Done", tokens.status_ok),
                        ToolActivityPhase::Denied => ("Denied", tokens.text_muted),
                        ToolActivityPhase::Failed => ("Failed", tokens.status_error),
                    };
                    ui.label(RichText::new("•").color(color));
                    ui.label(RichText::new(&item.action_summary).color(tokens.text_primary));
                    ui.add_space(6.0);
                    ui.label(RichText::new(status).small().color(color));
                });
                ui.add_space(5.0);
                ui.separator();
            }
        });
}

fn active_workspace_project(state: &UiViewState) -> Option<ProjectId> {
    state
        .active_chat
        .conversation
        .as_ref()
        .and_then(|conversation| conversation.project_id.clone())
        .or_else(|| state.active_project_id.clone())
}

fn render_files(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let Some(project_id) = active_workspace_project(state) else {
        ui.add_space(12.0);
        ui.label(
            RichText::new("Choose a project with a working folder to browse files.")
                .color(tokens.text_secondary),
        );
        return;
    };
    let project = state
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .cloned();
    if project.as_ref().and_then(|p| p.root_dir.as_ref()).is_none() {
        ui.add_space(12.0);
        ui.label(
            RichText::new("This project has no working folder yet.").color(tokens.text_secondary),
        );
        return;
    }

    let current_path = state.workspace_browser_path.clone();
    ui.horizontal(|ui| {
        if current_path != "." {
            let parent = workspace_parent(&current_path);
            let back = ui.add(Button::new("←").frame(false));
            back.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Go to parent folder"));
            if back.clicked() {
                state.workspace_browser_path = parent.clone();
                request_directory(state, &project_id, parent, on_command);
            }
        }
        ui.label(
            RichText::new(&current_path)
                .monospace()
                .small()
                .color(tokens.text_secondary),
        );
    });

    request_directory(state, &project_id, current_path.clone(), on_command);
    let key = (project_id.clone(), current_path.clone());
    let entries = state.workspace_entries.get(&key).cloned();
    match entries {
        None => {
            ui.add_space(8.0);
            ui.spinner();
            ui.label(
                RichText::new("Loading folder…")
                    .small()
                    .color(tokens.text_secondary),
            );
        }
        Some(Err(error)) => {
            ui.label(RichText::new(error).color(tokens.status_error));
        }
        Some(Ok(entries)) => {
            ScrollArea::vertical()
                .id_salt("kestrel_workspace_file_list")
                .max_height((ui.available_height() * 0.38).max(100.0))
                .show(ui, |ui| {
                    for entry in entries {
                        let is_dir = entry.ends_with('/');
                        let label = entry
                            .rsplit('/')
                            .find(|component| !component.is_empty())
                            .unwrap_or(entry.as_str());
                        let name = if is_dir {
                            format!("▸ {label}")
                        } else {
                            label.to_owned()
                        };
                        let selected = state.workspace_selected_file.as_ref()
                            == Some(&(project_id.clone(), entry.clone()));
                        let row = ui.selectable_label(selected, name);
                        row.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                if is_dir {
                                    format!("Open folder {label}")
                                } else {
                                    format!("Preview file {label}")
                                },
                            )
                        });
                        if row.clicked() {
                            if is_dir {
                                let path = entry.trim_end_matches('/').to_owned();
                                state.workspace_browser_path = path.clone();
                                request_directory(state, &project_id, path, on_command);
                            } else {
                                state.workspace_selected_file =
                                    Some((project_id.clone(), entry.clone()));
                                request_file(state, &project_id, entry, on_command);
                            }
                        }
                    }
                });
        }
    }

    if let Some((selected_project, path)) = state.workspace_selected_file.clone()
        && selected_project == project_id
    {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new(path.rsplit('/').next().unwrap_or(&path)).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new("Read only").small().color(tokens.text_muted));
            });
        });
        let file_key = (project_id.clone(), path.clone());
        match state.workspace_file_previews.get(&file_key) {
            None => {
                request_file(state, &project_id, path, on_command);
                ui.spinner();
                ui.label(
                    RichText::new("Loading preview…")
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            Some(Err(error)) => {
                ui.label(RichText::new(error).color(tokens.status_error));
            }
            Some(Ok(content)) if content.len() >= WORKSPACE_READ_LIMIT_BYTES => {
                ui.label(
                    RichText::new("Preview limited to the first 256 KiB.")
                        .small()
                        .color(tokens.text_secondary),
                );
                render_file_content(ui, state, md_cache, tokens, &path, content);
            }
            Some(Ok(content)) => render_file_content(ui, state, md_cache, tokens, &path, content),
        }
    }
}

fn render_file_content(
    ui: &mut Ui,
    state: &UiViewState,
    md_cache: &mut MarkdownBlockCache,
    tokens: &ThemeTokens,
    path: &str,
    content: &str,
) {
    let is_markdown = path.ends_with(".md") || path.ends_with(".markdown");
    ScrollArea::both()
        .id_salt(("kestrel_workspace_preview", path))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if is_markdown {
                let mut hasher = DefaultHasher::new();
                content.hash(&mut hasher);
                let message_id = MessageId::new(format!("workspace-preview:{path}"));
                md_cache.render_message(
                    ui,
                    tokens,
                    &message_id,
                    hasher.finish(),
                    content,
                    MarkdownRenderStyle {
                        dark_mode: ui.visuals().dark_mode,
                        font_scale: state.settings.font_scale,
                        wrap_width: (ui.available_width() - 18.0).max(140.0),
                    },
                );
            } else {
                ui.add(
                    egui::Label::new(
                        RichText::new(content)
                            .monospace()
                            .color(tokens.text_primary),
                    )
                    .selectable(true)
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            }
        });
}

fn workspace_parent(path: &str) -> String {
    path.rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(parent, _)| parent.to_owned())
}

fn request_directory(
    state: &mut UiViewState,
    project_id: &ProjectId,
    relative_path: String,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let key = (project_id.clone(), relative_path.clone());
    if state.workspace_entries.contains_key(&key)
        || !state.workspace_directories_loading.insert(key)
    {
        return;
    }
    on_command(AppCommand::BrowseWorkspace {
        project_id: project_id.clone(),
        relative_path,
    });
}

fn request_file(
    state: &mut UiViewState,
    project_id: &ProjectId,
    relative_path: String,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let key = (project_id.clone(), relative_path.clone());
    if state.workspace_file_previews.contains_key(&key)
        || !state.workspace_files_loading.insert(key)
    {
        return;
    }
    on_command(AppCommand::ReadWorkspaceFile {
        project_id: project_id.clone(),
        relative_path,
    });
}
