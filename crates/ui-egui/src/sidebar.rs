//! Left navigation rail, newest-first conversation list with live streaming badges,
//! inline rename/delete triggers, and primary provider connection pill.

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Key, Layout, Margin, Panel, RichText, Role,
    Stroke, TextEdit, Ui, WidgetInfo,
};
use kestrel_core::events::AppCommand;

use crate::state::{ActiveView, ProviderHealthState, ProviderUiState, UiViewState};
use crate::theme::ThemeTokens;

const SIDEBAR_WIDTH: f32 = 256.0;

/// Renders the collapsible left sidebar with navigation, conversation list, and provider status pill.
pub fn render_sidebar(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let selected_fill = ThemeTokens::surface_selected(dark_mode);
    let sidebar_frame = Frame::NONE
        .fill(tokens.bg_sidebar)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .inner_margin(Margin::symmetric(12, 12));

    Panel::left("kestrel_sidebar")
        .resizable(true)
        .default_size(SIDEBAR_WIDTH)
        .size_range(210.0..=360.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            // Top bar: calm brand mark + borderless Hide control.
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Kestrel")
                        .size(16.0 * state.settings.font_scale.clamp(0.85, 1.40))
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let toggle_resp = ui
                        .add(
                            Button::new(RichText::new("Hide").small().color(tokens.text_secondary))
                                .frame(false),
                        )
                        .on_hover_text("Collapse sidebar (Ctrl+B)");
                    toggle_resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Collapse sidebar")
                    });
                    if toggle_resp.clicked() {
                        on_command(state.toggle_sidebar());
                    }
                });
            });

            ui.add_space(10.0);

            // Claude/ChatGPT style clean New Chat action row (calm elevated pill, not loud neon).
            let new_chat_btn = ui
                .add_sized(
                    [ui.available_width(), 34.0],
                    Button::new(
                        RichText::new("+ New Chat")
                            .strong()
                            .color(tokens.text_primary),
                    )
                    .fill(tokens.bg_elevated)
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(10)),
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

            ui.add_space(8.0);

            // Calm borderless rail navigation with subtle rounded pill highlight when active.
            render_nav_item(
                ui,
                "Home",
                matches!(state.active_view, ActiveView::Home),
                selected_fill,
                tokens,
                None,
                || state.open_home(),
            );
            ui.add_space(2.0);
            render_nav_item(
                ui,
                "Models",
                matches!(state.active_view, ActiveView::Models),
                selected_fill,
                tokens,
                None,
                || {
                    let mut cmds = Vec::new();
                    state.open_models(&mut cmds);
                    for cmd in cmds {
                        on_command(cmd);
                    }
                },
            );
            ui.add_space(2.0);
            render_nav_item(
                ui,
                "Providers",
                matches!(state.active_view, ActiveView::Providers),
                selected_fill,
                tokens,
                None,
                || state.open_providers(),
            );
            ui.add_space(2.0);
            render_nav_item(
                ui,
                "Settings",
                matches!(state.active_view, ActiveView::Settings(_)),
                selected_fill,
                tokens,
                Some("Open Settings (Ctrl+,)"),
                || state.open_last_settings(),
            );

            ui.add_space(14.0);
            ui.label(RichText::new("Recents").small().color(tokens.text_muted));
            ui.add_space(6.0);

            let footer_height = 46.0;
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
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let edit_w = (ui.available_width() - 62.0).max(60.0);
                                    let edit =
                                        ui.add(TextEdit::singleline(draft).desired_width(edit_w));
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
                                    if ui.small_button("x").clicked() {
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
                            ui.add_space(2.0);
                            continue;
                        }

                        // Reserve explicit width for compact inline actions so nothing clips on the right edge.
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let actions_width = 62.0;
                            let row_width = (ui.available_width() - actions_width).max(60.0);
                            let display_title = if is_streaming {
                                format!("[...] {}", summary.title)
                            } else {
                                summary.title.clone()
                            };
                            let fill = if is_selected {
                                selected_fill
                            } else {
                                Color32::TRANSPARENT
                            };
                            let text_color = if is_selected {
                                tokens.text_primary
                            } else {
                                tokens.text_secondary
                            };
                            let row_btn = ui
                                .add_sized(
                                    [row_width, 28.0],
                                    Button::new(RichText::new(display_title).color(text_color))
                                        .fill(fill)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(8))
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

                            let rename_btn = ui
                                .add_sized(
                                    [32.0, 24.0],
                                    Button::new(
                                        RichText::new("Edit").small().color(tokens.text_muted),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("Rename conversation");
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
                                .add_enabled(
                                    !is_streaming,
                                    Button::new(
                                        RichText::new("x").small().color(tokens.text_muted),
                                    )
                                    .frame(false)
                                    .min_size(egui::vec2(20.0, 24.0)),
                                )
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
                        ui.add_space(2.0);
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
                ui.add_space(2.0);
                let footer_btn = ui
                    .add_sized(
                        [ui.available_width(), 30.0],
                        Button::new(
                            RichText::new(footer_status_text.clone())
                                .small()
                                .color(footer_status_color),
                        )
                        .fill(tokens.bg_elevated)
                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(CornerRadius::same(8))
                        .truncate(),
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
                ui.add_space(6.0);
                ui.separator();
            });
        });
}

fn render_nav_item(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    selected_fill: Color32,
    tokens: &ThemeTokens,
    hover_text: Option<&str>,
    on_click: impl FnOnce(),
) {
    let fill = if selected {
        selected_fill
    } else {
        Color32::TRANSPARENT
    };
    let text_color = if selected {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };
    let mut resp = ui.add_sized(
        [ui.available_width(), 30.0],
        Button::new(RichText::new(label).color(text_color))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8)),
    );
    if let Some(hint) = hover_text {
        resp = resp.on_hover_text(hint);
    }
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, label));
    if resp.clicked() {
        on_click();
    }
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
