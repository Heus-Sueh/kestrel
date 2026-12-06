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

    let avail_w = ui.available_width();
    let default_w = SIDEBAR_WIDTH.min((avail_w * 0.55).max(140.0));
    let min_w = if avail_w < 420.0 { 140.0 } else { 210.0 };

    Panel::left("kestrel_sidebar")
        .resizable(true)
        .default_size(default_w)
        .size_range(min_w..=360.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            let btn_h = (ui.text_style_height(&egui::TextStyle::Button) + 12.0).max(30.0);
            let row_h = (ui.text_style_height(&egui::TextStyle::Body) + 10.0).max(28.0);
            let small_h = (ui.text_style_height(&egui::TextStyle::Small) + 8.0).max(24.0);
            let font_scale = state.settings.font_scale.clamp(0.85, 1.60);

            // Top bar: calm brand mark + borderless Hide control.
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Kestrel")
                        .size(16.0 * font_scale)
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
                    [ui.available_width(), btn_h + 2.0],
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
            if new_chat_btn.has_focus() {
                ui.painter().rect_stroke(
                    new_chat_btn.rect,
                    CornerRadius::same(10),
                    Stroke::new(2.0, tokens.focus_ring),
                    egui::StrokeKind::Outside,
                );
            }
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
                btn_h,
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
                btn_h,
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
                btn_h,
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
                btn_h,
                matches!(state.active_view, ActiveView::Settings(_)),
                selected_fill,
                tokens,
                Some("Open Settings (Ctrl+,)"),
                || state.open_last_settings(),
            );

            ui.add_space(12.0);
            ui.label(RichText::new("Recents").small().color(tokens.text_muted));
            ui.add_space(6.0);

            let footer_height = btn_h + 16.0;
            let list_height = (ui.available_height() - footer_height).max(24.0);
            let mut deferred_select = None;
            let mut deferred_start_rename = None;
            let mut deferred_commit_rename = false;
            let mut deferred_cancel_rename = false;
            let mut deferred_delete = None;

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

                    let active_conv_id = state.active_chat.conversation.as_ref().map(|c| &c.id);
                    let renaming_id = state.sidebar_renaming.as_ref().map(|(id, _)| id.clone());

                    for summary in &state.conversations {
                        let is_selected = active_conv_id == Some(&summary.id);
                        let is_streaming = state.streaming_conversations.contains_key(&summary.id);
                        let is_renaming = renaming_id.as_ref() == Some(&summary.id);

                        ui.push_id(summary.id.as_str(), |ui| {
                            if is_renaming {
                                if let Some((_, ref mut draft)) = state.sidebar_renaming {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let edit_w =
                                            (ui.available_width() - 88.0).clamp(50.0, 220.0);
                                        let edit = ui.add(
                                            TextEdit::singleline(draft)
                                                .id_salt("sidebar_rename_input")
                                                .desired_width(edit_w),
                                        );
                                        edit.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::TextInput,
                                                true,
                                                "Rename conversation title",
                                            )
                                        });
                                        if state.focus_sidebar_rename_requested {
                                            edit.request_focus();
                                            state.focus_sidebar_rename_requested = false;
                                        }
                                        if edit.lost_focus()
                                            && ui.input(|i| i.key_pressed(Key::Enter))
                                        {
                                            deferred_commit_rename = true;
                                        }
                                        let save_btn = ui.small_button("Save");
                                        save_btn.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                true,
                                                "Save conversation rename",
                                            )
                                        });
                                        if save_btn.clicked() {
                                            deferred_commit_rename = true;
                                        }
                                        let cancel_btn = ui.small_button("Cancel");
                                        cancel_btn.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                true,
                                                "Cancel conversation rename",
                                            )
                                        });
                                        if cancel_btn.clicked() {
                                            deferred_cancel_rename = true;
                                        }
                                    });
                                }
                                ui.add_space(2.0);
                                return;
                            }

                            // Reserve width proportional to font scale so actions never clip.
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let edit_w = (36.0 * font_scale).ceil();
                                let del_w = (28.0 * font_scale).ceil();
                                let actions_width = edit_w + del_w + 10.0;
                                let row_width = (ui.available_width() - actions_width).max(48.0);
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
                                let stroke = if is_selected {
                                    Stroke::new(1.0, tokens.border_subtle)
                                } else {
                                    Stroke::NONE
                                };
                                let label = if is_selected {
                                    RichText::new(display_title)
                                        .strong()
                                        .color(tokens.text_primary)
                                } else {
                                    RichText::new(display_title).color(tokens.text_secondary)
                                };
                                let row_btn = ui
                                    .add_sized(
                                        [row_width, row_h],
                                        Button::new(label)
                                            .fill(fill)
                                            .stroke(stroke)
                                            .corner_radius(CornerRadius::same(8))
                                            .truncate(),
                                    )
                                    .on_hover_text(&summary.title);
                                if row_btn.has_focus() {
                                    ui.painter().rect_stroke(
                                        row_btn.rect,
                                        CornerRadius::same(8),
                                        Stroke::new(2.0, tokens.focus_ring),
                                        egui::StrokeKind::Outside,
                                    );
                                }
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
                                    deferred_select = Some(summary.id.clone());
                                }

                                let rename_btn = ui
                                    .add_sized(
                                        [edit_w, small_h],
                                        Button::new(
                                            RichText::new("Edit").small().color(tokens.text_muted),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text("Rename conversation");
                                if rename_btn.has_focus() {
                                    ui.painter().rect_stroke(
                                        rename_btn.rect,
                                        CornerRadius::same(4),
                                        Stroke::new(2.0, tokens.focus_ring),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                                rename_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Rename {}", summary.title),
                                    )
                                });
                                if rename_btn.clicked() {
                                    deferred_start_rename =
                                        Some((summary.id.clone(), summary.title.clone()));
                                }

                                let del_btn = ui
                                    .add_enabled(
                                        !is_streaming,
                                        Button::new(
                                            RichText::new("Del").small().color(tokens.text_muted),
                                        )
                                        .frame(false)
                                        .min_size(egui::vec2(del_w, small_h)),
                                    )
                                    .on_hover_text("Delete conversation")
                                    .on_disabled_hover_text("Stop active stream before deleting");
                                if del_btn.has_focus() {
                                    ui.painter().rect_stroke(
                                        del_btn.rect,
                                        CornerRadius::same(4),
                                        Stroke::new(2.0, tokens.focus_ring),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                                del_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        !is_streaming,
                                        format!("Delete {}", summary.title),
                                    )
                                });
                                if del_btn.clicked() {
                                    deferred_delete =
                                        Some((summary.id.clone(), summary.title.clone()));
                                }
                            });
                            ui.add_space(2.0);
                        });
                    }
                });

            if deferred_commit_rename && let Some((id, draft)) = state.sidebar_renaming.take() {
                let trimmed = draft.trim();
                if !trimmed.is_empty() {
                    on_command(AppCommand::RenameConversation {
                        conversation_id: id,
                        title: trimmed.to_owned(),
                    });
                }
            } else if deferred_cancel_rename {
                state.sidebar_renaming = None;
            }
            if let Some(conv_id) = deferred_select {
                let mut cmds = Vec::new();
                state.select_conversation(conv_id, &mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }
            if let Some(rename_pair) = deferred_start_rename {
                state.sidebar_renaming = Some(rename_pair);
                state.focus_sidebar_rename_requested = true;
            }
            if let Some((conv_id, title)) = deferred_delete {
                state.request_delete_conversation(conv_id, title);
            }

            let (footer_status_color, mut footer_status_text) = match state
                .providers
                .values()
                .find(|p| p.config.kind == kestrel_core::domain::ProviderKind::Lemonade)
                .or_else(|| state.active_provider())
            {
                Some(provider) => (
                    provider_status_color(provider, tokens),
                    provider.sidebar_status_text(),
                ),
                None => (tokens.text_muted, "Lemonade: Not probed".to_owned()),
            };
            let remote_count = state.remote_enabled_provider_count();
            if remote_count > 0 {
                footer_status_text.push_str(&format!(" · +{remote_count} remote"));
            }

            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.add_space(2.0);
                let footer_btn = ui
                    .add_sized(
                        [ui.available_width(), btn_h],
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
                if footer_btn.has_focus() {
                    ui.painter().rect_stroke(
                        footer_btn.rect,
                        CornerRadius::same(8),
                        Stroke::new(2.0, tokens.focus_ring),
                        egui::StrokeKind::Outside,
                    );
                }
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

#[expect(clippy::too_many_arguments)]
fn render_nav_item(
    ui: &mut Ui,
    label: &str,
    height: f32,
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
    let stroke = if selected {
        Stroke::new(1.0, tokens.border_subtle)
    } else {
        Stroke::NONE
    };
    let text = if selected {
        RichText::new(label).strong().color(tokens.text_primary)
    } else {
        RichText::new(label).color(tokens.text_secondary)
    };
    let mut resp = ui.add_sized(
        [ui.available_width(), height],
        Button::new(text)
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(8)),
    );
    if resp.has_focus() {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(8),
            Stroke::new(2.0, tokens.focus_ring),
            egui::StrokeKind::Outside,
        );
    }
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
