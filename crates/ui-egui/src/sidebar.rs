//! Left navigation rail, newest-first conversation list with live streaming badges,
//! inline rename/delete triggers, and primary provider connection pill.

use egui::{
    Align, Button, Color32, Frame, Key, Layout, Margin, Panel, RichText, Role, Stroke, TextEdit,
    Ui, WidgetInfo,
};
use kestrel_core::events::AppCommand;

use crate::state::{ActiveView, ProviderHealthState, ProviderUiState, UiViewState};
use crate::theme::ThemeTokens;

const SIDEBAR_WIDTH: f32 = 240.0;

/// Renders the collapsible left sidebar with navigation, conversation list, and provider status pill.
pub fn render_sidebar(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let sidebar_frame = Frame::NONE
        .fill(tokens.bg_sidebar)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .inner_margin(Margin::same(12));

    Panel::left("kestrel_sidebar")
        .resizable(true)
        .default_size(SIDEBAR_WIDTH)
        .size_range(190.0..=360.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Kestrel")
                        .heading()
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let toggle_resp = ui.button("Hide").on_hover_text("Collapse sidebar (Ctrl+B)");
                    toggle_resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Collapse sidebar")
                    });
                    if toggle_resp.clicked() {
                        on_command(state.toggle_sidebar());
                    }
                });
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);

            let new_chat_btn = ui
                .add_sized(
                    [ui.available_width(), 32.0],
                    Button::new(RichText::new("+ New Chat").color(tokens.accent_text))
                        .fill(tokens.accent_primary),
                )
                .on_hover_text("Start a new conversation (Ctrl+N)");
            new_chat_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "New Chat"));
            if new_chat_btn.clicked() {
                let mut cmds = Vec::new();
                state.begin_new_chat(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }

            ui.add_space(6.0);

            let home_selected = matches!(state.active_view, ActiveView::Home);
            let home_resp = ui.add_sized(
                [ui.available_width(), 30.0],
                Button::selectable(home_selected, "Home"),
            );
            home_resp
                .widget_info(|| WidgetInfo::selected(Role::Button, true, home_selected, "Home"));
            if home_resp.clicked() {
                state.open_home();
            }

            ui.add_space(4.0);

            let providers_selected = matches!(state.active_view, ActiveView::Providers);
            let providers_resp = ui.add_sized(
                [ui.available_width(), 30.0],
                Button::selectable(providers_selected, "Providers"),
            );
            providers_resp.widget_info(|| {
                WidgetInfo::selected(Role::Button, true, providers_selected, "Providers")
            });
            if providers_resp.clicked() {
                state.open_providers();
            }

            ui.add_space(4.0);

            let settings_selected = matches!(state.active_view, ActiveView::Settings(_));
            let settings_resp = ui
                .add_sized(
                    [ui.available_width(), 30.0],
                    Button::selectable(settings_selected, "Settings"),
                )
                .on_hover_text("Open Settings (Ctrl+,)");
            settings_resp.widget_info(|| {
                WidgetInfo::selected(Role::Button, true, settings_selected, "Settings")
            });
            if settings_resp.clicked() {
                state.open_last_settings();
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);

            ui.label(
                RichText::new("CONVERSATIONS")
                    .small()
                    .strong()
                    .color(tokens.text_muted),
            );
            ui.add_space(4.0);

            let footer_height = 42.0;
            let list_height = (ui.available_height() - footer_height).max(40.0);
            egui::ScrollArea::vertical()
                .id_salt("kestrel_sidebar_conversations")
                .max_height(list_height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if state.conversations.is_empty() {
                        ui.label(
                            RichText::new("No conversations yet.")
                                .small()
                                .color(tokens.text_muted),
                        );
                        return;
                    }

                    let active_conv_id = state
                        .active_chat
                        .conversation
                        .as_ref()
                        .map(|c| c.id.clone());
                    let summaries = state.conversations.clone();

                    for summary in summaries {
                        let is_selected = active_conv_id.as_ref() == Some(&summary.id);
                        let is_streaming = state.is_conversation_streaming(&summary.id);

                        let is_renaming = state
                            .sidebar_renaming
                            .as_ref()
                            .is_some_and(|(id, _)| id == &summary.id);

                        if is_renaming {
                            let mut commit = false;
                            let mut cancel = false;
                            if let Some((_, ref mut draft)) = state.sidebar_renaming {
                                ui.horizontal(|ui| {
                                    let edit = ui
                                        .add(TextEdit::singleline(draft).desired_width(
                                            (ui.available_width() - 56.0).max(60.0),
                                        ));
                                    edit.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::TextInput,
                                            true,
                                            "Rename conversation title",
                                        )
                                    });
                                    if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
                                    {
                                        commit = true;
                                    }
                                    if ui.small_button("OK").clicked() {
                                        commit = true;
                                    }
                                    if ui.small_button("×").clicked() {
                                        cancel = true;
                                    }
                                });
                            }
                            if commit && let Some((id, draft)) = state.sidebar_renaming.take() {
                                let trimmed = draft.trim();
                                if !trimmed.is_empty() {
                                    on_command(AppCommand::RenameConversation {
                                        conversation_id: id,
                                        title: trimmed.to_owned(),
                                    });
                                }
                            } else if cancel {
                                state.sidebar_renaming = None;
                            }
                            continue;
                        }

                        ui.horizontal(|ui| {
                            let display_title = if is_streaming {
                                format!("[…] {}", summary.title)
                            } else {
                                summary.title.clone()
                            };
                            let row_width = (ui.available_width() - 54.0).max(60.0);
                            let row_btn = ui
                                .add_sized(
                                    [row_width, 26.0],
                                    Button::selectable(is_selected, display_title.clone())
                                        .truncate(),
                                )
                                .on_hover_text(summary.title.clone());
                            row_btn.widget_info(|| {
                                WidgetInfo::selected(
                                    Role::Button,
                                    true,
                                    is_selected,
                                    if is_streaming {
                                        format!("Conversation {} (Streaming)", summary.title)
                                    } else {
                                        format!("Conversation {}", summary.title)
                                    },
                                )
                            });
                            if row_btn.clicked() {
                                let mut cmds = Vec::new();
                                state.select_conversation(summary.id.clone(), &mut cmds);
                                for cmd in cmds {
                                    on_command(cmd);
                                }
                            }

                            let rename_btn =
                                ui.small_button("✎").on_hover_text("Rename conversation");
                            rename_btn.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    true,
                                    format!("Rename {}", summary.title),
                                )
                            });
                            if rename_btn.clicked() {
                                state.sidebar_renaming =
                                    Some((summary.id.clone(), summary.title.clone()));
                            }

                            let del_btn = ui
                                .add_enabled(!is_streaming, Button::new("×").small())
                                .on_hover_text(if is_streaming {
                                    "Stop active stream before deleting"
                                } else {
                                    "Delete conversation"
                                });
                            del_btn.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    !is_streaming,
                                    format!("Delete {}", summary.title),
                                )
                            });
                            if del_btn.clicked() {
                                state.request_delete_conversation(
                                    summary.id.clone(),
                                    summary.title.clone(),
                                );
                            }
                        });
                    }
                });

            let (footer_status_color, footer_status_text) = match state.active_provider() {
                Some(provider) => (
                    provider_status_color(provider, tokens),
                    provider.sidebar_status_text(),
                ),
                None => (tokens.text_muted, "Lemonade: Not probed".to_owned()),
            };

            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.add_space(4.0);
                let footer_btn = ui
                    .add_sized(
                        [ui.available_width(), 28.0],
                        Button::new(
                            RichText::new(footer_status_text.clone())
                                .small()
                                .color(footer_status_color),
                        ),
                    )
                    .on_hover_text("Open Providers");
                footer_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Provider status: {footer_status_text}"),
                    )
                });
                if footer_btn.clicked() {
                    state.open_providers();
                }
                ui.separator();
            });
        });
}

fn provider_status_color(provider: &ProviderUiState, tokens: &ThemeTokens) -> Color32 {
    if provider.probing {
        return tokens.status_warn;
    }
    match &provider.health {
        ProviderHealthState::NotProbed => tokens.text_muted,
        ProviderHealthState::Connected(_) => tokens.status_ok,
        ProviderHealthState::Error {
            unreachable_hint, ..
        } => {
            if unreachable_hint.is_some() {
                tokens.status_warn
            } else {
                tokens.status_error
            }
        }
    }
}
