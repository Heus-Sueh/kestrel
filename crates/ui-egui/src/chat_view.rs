//! Full M3 chat workspace: conversation header, lazy model picker, system prompt & sampling
//! drawer, sticky-scroll Markdown message stream, collapsible reasoning, per-message actions,
//! inline error card, server-reported context gauge, and IME-safe composer.

use std::collections::HashSet;

use egui::{
    Align, Button, ComboBox, CornerRadius, Frame, Key, Label, Layout, Margin, Modifiers, RichText,
    Role, Stroke, TextEdit, Ui, WidgetInfo,
};
use kestrel_core::domain::{
    CapabilitySupport, InferenceStats, MessageId, MessageRole, MessageStatus, ModelId, ProviderId,
    TokenUsage,
};
use kestrel_core::events::AppCommand;

use crate::markdown::{MarkdownBlockCache, MarkdownRenderStyle};
use crate::state::{QuickStreamStatus, UiViewState};
use crate::theme::ThemeTokens;

struct PickerEntry {
    provider_id: ProviderId,
    provider_name: String,
    model_id: ModelId,
    display_name: String,
    loaded: bool,
}

/// Renders the primary Chat workspace (active persisted thread or fresh new-chat empty state).
pub fn render_chat_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    ime_composing: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    // Evict cached Markdown entries for messages no longer present in the active thread.
    let active_ids: HashSet<MessageId> = state
        .active_chat
        .messages
        .iter()
        .map(|entry| entry.message.id.clone())
        .collect();
    md_cache.retain_messages(&active_ids);

    let has_persisted_chat =
        state.active_chat.conversation.is_some() || !state.active_chat.messages.is_empty();

    if has_persisted_chat {
        render_active_conversation_header(ui, state, tokens, on_command);
        if state.active_chat.params_drawer_open {
            ui.add_space(8.0);
            render_params_drawer(ui, state, tokens, on_command);
        }
        ui.add_space(10.0);
        render_message_stream(ui, state, tokens, md_cache, on_command);
        ui.add_space(10.0);
        render_chat_composer(ui, state, tokens, ime_composing, on_command);
    } else {
        render_empty_chat_view(ui, state, tokens, ime_composing, on_command);
    }
}

fn card_frame(tokens: &ThemeTokens) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(14))
}

fn render_active_conversation_header(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let conv_id = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.clone());
    let current_title = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.title.clone())
        .unwrap_or_else(|| "New Chat".to_owned());

    ui.horizontal_wrapped(|ui| {
        if let Some(ref mut draft) = state.active_chat.renaming_title {
            let edit = ui.add(
                TextEdit::singleline(draft)
                    .desired_width(240.0)
                    .hint_text("Conversation title"),
            );
            edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Edit conversation title")
            });
            let mut commit = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if ui.small_button("Save").clicked() {
                commit = true;
            }
            let cancel = ui.small_button("Cancel").clicked();
            if commit {
                if let (Some(id), Some(title_draft)) =
                    (conv_id.clone(), state.active_chat.renaming_title.take())
                {
                    let trimmed = title_draft.trim();
                    if !trimmed.is_empty() {
                        on_command(AppCommand::RenameConversation {
                            conversation_id: id,
                            title: trimmed.to_owned(),
                        });
                    }
                }
            } else if cancel {
                state.active_chat.renaming_title = None;
            }
        } else {
            ui.heading(RichText::new(&current_title).color(tokens.text_primary));
            if conv_id.is_some() {
                let rename_btn = ui.small_button("✎").on_hover_text("Rename conversation");
                rename_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Rename active conversation")
                });
                if rename_btn.clicked() {
                    state.active_chat.renaming_title = Some(current_title);
                }
            }
        }

        ui.add_space(8.0);
        render_model_picker_combo(ui, state, tokens, "kestrel_chat_model_picker", on_command);

        let params_label = if state.active_chat.params_drawer_open {
            "Params ▾"
        } else {
            "Params ▸"
        };
        let params_btn = ui
            .add(Button::selectable(
                state.active_chat.params_drawer_open,
                params_label,
            ))
            .on_hover_text("System prompt and sampling parameters");
        params_btn.widget_info(|| {
            WidgetInfo::selected(
                Role::Button,
                true,
                state.active_chat.params_drawer_open,
                "Toggle conversation parameters drawer",
            )
        });
        if params_btn.clicked() {
            state.active_chat.params_drawer_open = !state.active_chat.params_drawer_open;
        }
    });

    ui.separator();
}

fn render_params_drawer(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    card_frame(tokens).show(ui, |ui| {
        ui.label(
            RichText::new("Conversation System Prompt & Sampling")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);

        let sys_edit = ui.add(
            TextEdit::multiline(&mut state.active_chat.system_prompt_draft)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text("System prompt override for this conversation (empty uses app default)"),
        );
        sys_edit.widget_info(|| {
            WidgetInfo::labeled(Role::TextInput, true, "Conversation system prompt")
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Temp").small().color(tokens.text_secondary));
            let t = ui.add(
                TextEdit::singleline(&mut state.active_chat.temperature_draft)
                    .desired_width(58.0)
                    .hint_text("default"),
            );
            t.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Conversation temperature")
            });

            ui.label(RichText::new("Top-P").small().color(tokens.text_secondary));
            let p = ui.add(
                TextEdit::singleline(&mut state.active_chat.top_p_draft)
                    .desired_width(58.0)
                    .hint_text("default"),
            );
            p.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Conversation top_p"));

            ui.label(
                RichText::new("Max Tokens")
                    .small()
                    .color(tokens.text_secondary),
            );
            let m = ui.add(
                TextEdit::singleline(&mut state.active_chat.max_tokens_draft)
                    .desired_width(70.0)
                    .hint_text("default"),
            );
            m.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Conversation max tokens"));

            let save_btn = ui.add(
                Button::new(RichText::new("Save").color(tokens.accent_text))
                    .fill(tokens.accent_primary),
            );
            save_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Save conversation parameters")
            });
            if save_btn.clicked() {
                let mut cmds = Vec::new();
                state.save_conversation_config(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }
        });

        if let Some(err) = &state.active_chat.params_validation_error {
            ui.add_space(4.0);
            ui.label(RichText::new(err).small().color(tokens.status_error));
        }
    });
}

fn render_message_stream(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let font_scale = state.settings.font_scale;
    let is_streaming = state.active_conversation_streaming();
    let conv_id = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.clone());
    let selected_model = state.selected_model.clone();

    let mut pending_cmds: Vec<AppCommand> = Vec::new();
    let mut start_edit: Option<(MessageId, String)> = None;
    let mut commit_edit = false;
    let mut cancel_edit = false;
    let mut request_delete: Option<(kestrel_core::domain::ConversationId, MessageId)> = None;
    let mut request_regen: Option<MessageId> = None;
    let mut request_continue: Option<MessageId> = None;

    let stream_height = (ui.available_height() - 160.0).max(120.0);
    let scroll_output = egui::ScrollArea::vertical()
        .id_salt("kestrel_chat_messages_scroll")
        .max_height(stream_height)
        .auto_shrink([false, false])
        .stick_to_bottom(state.active_chat.sticky_scroll)
        .show(ui, |ui| {
            if state.active_chat.messages.is_empty() {
                ui.add_space(12.0);
                ui.label(
                    RichText::new("Send a message below to start this conversation.")
                        .color(tokens.text_secondary),
                );
                return;
            }

            let wrap_width = (ui.available_width() - 32.0).max(160.0);
            let md_style = MarkdownRenderStyle {
                dark_mode,
                font_scale,
                wrap_width,
            };

            let msg_count = state.active_chat.messages.len();
            for idx in 0..msg_count {
                let msg_id = state.active_chat.messages[idx].message.id.clone();
                let role = state.active_chat.messages[idx].message.role;
                let status = state.active_chat.messages[idx].message.status;
                let content = state.active_chat.messages[idx].message.content.clone();
                let reasoning = state.active_chat.messages[idx].message.reasoning.clone();
                let model_label = state.active_chat.messages[idx]
                    .message
                    .model_id
                    .as_ref()
                    .map(ToString::to_string);
                let usage = state.active_chat.messages[idx].message.usage;
                let error_code = state.active_chat.messages[idx].message.error_code.clone();
                let error_message = state.active_chat.messages[idx]
                    .message
                    .error_message
                    .clone();
                let rev = state.active_chat.messages[idx].content_revision;
                let conv_provider = state
                    .active_chat
                    .conversation
                    .as_ref()
                    .and_then(|c| c.provider_id.clone());
                let conv_model = state
                    .active_chat
                    .conversation
                    .as_ref()
                    .and_then(|c| c.model_id.clone());
                let provider_for_caps = conv_provider
                    .or_else(|| selected_model.as_ref().map(|(p, _)| p.clone()))
                    .or_else(|| state.active_chat.messages[idx].message.provider_id.clone());
                let model_for_caps = conv_model
                    .or_else(|| selected_model.as_ref().map(|(_, m)| m.clone()))
                    .or_else(|| state.active_chat.messages[idx].message.model_id.clone());
                let is_leaf = idx + 1 == msg_count;
                let can_continue = is_leaf
                    && role == MessageRole::Assistant
                    && status == MessageStatus::Stopped
                    && !is_streaming
                    && match (provider_for_caps, model_for_caps) {
                        (Some(pid), Some(mid)) => {
                            state
                                .resolved_model_capabilities(&pid, &mid)
                                .supports_assistant_prefill
                                == CapabilitySupport::Supported
                        }
                        _ => false,
                    };

                let bubble_fill = match role {
                    MessageRole::User => tokens.bg_elevated,
                    _ => tokens.bg_canvas,
                };
                let bubble_stroke = match role {
                    MessageRole::User => Stroke::new(1.0, tokens.border_subtle),
                    _ => Stroke::NONE,
                };

                Frame::NONE
                    .fill(bubble_fill)
                    .stroke(bubble_stroke)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        // Role header
                        ui.horizontal_wrapped(|ui| {
                            let role_text = match role {
                                MessageRole::User => "You".to_owned(),
                                MessageRole::Assistant => match model_label {
                                    Some(ref m) => format!("Assistant · {m}"),
                                    None => "Assistant".to_owned(),
                                },
                                MessageRole::System => "System".to_owned(),
                                MessageRole::Tool => "Tool".to_owned(),
                            };
                            ui.label(
                                RichText::new(role_text)
                                    .small()
                                    .strong()
                                    .color(tokens.text_secondary),
                            );
                            if status == MessageStatus::Streaming {
                                ui.label(
                                    RichText::new("Streaming…")
                                        .small()
                                        .color(tokens.status_warn),
                                );
                            } else if status == MessageStatus::Stopped {
                                ui.label(
                                    RichText::new("Stopped")
                                        .small()
                                        .color(tokens.status_warn),
                                );
                            }
                        });

                        // Collapsible reasoning block
                        if let Some(ref reasoning_text) = reasoning
                            && !reasoning_text.is_empty()
                        {
                            ui.add_space(4.0);
                            let expanded = state.active_chat.messages[idx].reasoning_expanded;
                            let toggle_text = if expanded {
                                "▾ Reasoning"
                            } else {
                                "▸ Reasoning"
                            };
                            let toggle_btn = ui.small_button(toggle_text);
                            let toggle_label = format!("Toggle reasoning for message {msg_id}");
                            toggle_btn.widget_info(|| {
                                WidgetInfo::selected(
                                    Role::Button,
                                    true,
                                    expanded,
                                    toggle_label.clone(),
                                )
                            });
                            if toggle_btn.clicked() {
                                state.active_chat.messages[idx].reasoning_expanded = !expanded;
                            }
                            if state.active_chat.messages[idx].reasoning_expanded {
                                Frame::NONE
                                    .fill(tokens.bg_sidebar)
                                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.add(
                                            Label::new(
                                                RichText::new(reasoning_text)
                                                    .small()
                                                    .color(tokens.text_secondary),
                                            )
                                            .selectable(true),
                                        );
                                    });
                            }
                        }

                        ui.add_space(4.0);

                        // Body or inline editor
                        let is_editing_this = state
                            .active_chat
                            .editing_message
                            .as_ref()
                            .is_some_and(|(id, _)| id == &msg_id);
                        if is_editing_this {
                            if let Some((_, ref mut draft)) = state.active_chat.editing_message {
                                let edit = ui.add(
                                    TextEdit::multiline(draft)
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY),
                                );
                                edit.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::TextInput,
                                        true,
                                        format!("Edit content for message {msg_id}"),
                                    )
                                });
                            }
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let save_text = if role == MessageRole::User {
                                    "Save & Re-run"
                                } else {
                                    "Save Edit"
                                };
                                let save_btn = ui.small_button(save_text);
                                save_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Save edit for message {msg_id}"),
                                    )
                                });
                                if save_btn.clicked() {
                                    commit_edit = true;
                                }
                                let cancel_btn = ui.small_button("Cancel");
                                cancel_btn.widget_info(|| {
                                    WidgetInfo::labeled(Role::Button, true, "Cancel message edit")
                                });
                                if cancel_btn.clicked() {
                                    cancel_edit = true;
                                }
                            });
                        } else if !content.is_empty() {
                            let _ = md_cache.render_message(
                                ui, tokens, &msg_id, rev, &content, md_style,
                            );
                        } else if status == MessageStatus::Streaming {
                            ui.label(
                                RichText::new("Waiting for tokens…")
                                    .small()
                                    .color(tokens.text_muted),
                            );
                        }

                        // Inline error card
                        if status == MessageStatus::Error {
                            ui.add_space(6.0);
                            let code_str = error_code.as_deref().unwrap_or("provider_error");
                            let msg_str = error_message
                                .as_deref()
                                .unwrap_or("Generation failed before completion.");
                            Frame::NONE
                                .fill(tokens.bg_elevated)
                                .stroke(Stroke::new(1.0, tokens.status_error))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("Generation failed ({code_str})"))
                                            .small()
                                            .strong()
                                            .color(tokens.status_error),
                                    );
                                    ui.label(
                                        RichText::new(msg_str)
                                            .small()
                                            .color(tokens.text_primary),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        let retry_btn = ui.add_enabled(
                                            !is_streaming,
                                            Button::new("Retry").small(),
                                        );
                                        retry_btn.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                !is_streaming,
                                                format!("Retry message {msg_id}"),
                                            )
                                        });
                                        if retry_btn.clicked() {
                                            request_regen = Some(msg_id.clone());
                                        }

                                        let diag_btn = ui.small_button("Copy Diagnostics");
                                        diag_btn.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                true,
                                                format!("Copy diagnostics for message {msg_id}"),
                                            )
                                        });
                                        if diag_btn.clicked() {
                                            ui.ctx().copy_text(format!(
                                                "message_id={msg_id}\nerror_code={code_str}\nerror_message={msg_str}"
                                            ));
                                        }
                                    });
                                });
                        }

                        // Per-message action bar & reported telemetry
                        if !is_editing_this {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let copy_btn = ui.small_button("Copy");
                                copy_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Copy message {msg_id}"),
                                    )
                                });
                                if copy_btn.clicked() {
                                    ui.ctx().copy_text(content.clone());
                                }

                                if matches!(role, MessageRole::User | MessageRole::Assistant) {
                                    let edit_btn =
                                        ui.add_enabled(!is_streaming, Button::new("Edit").small());
                                    edit_btn.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::Button,
                                            !is_streaming,
                                            format!("Edit message {msg_id}"),
                                        )
                                    });
                                    if edit_btn.clicked() {
                                        start_edit = Some((msg_id.clone(), content.clone()));
                                    }
                                }

                                if role == MessageRole::Assistant {
                                    let regen_btn = ui.add_enabled(
                                        !is_streaming,
                                        Button::new("Regenerate").small(),
                                    );
                                    regen_btn.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::Button,
                                            !is_streaming,
                                            format!("Regenerate message {msg_id}"),
                                        )
                                    });
                                    if regen_btn.clicked() {
                                        request_regen = Some(msg_id.clone());
                                    }
                                }

                                if can_continue {
                                    let cont_btn = ui.small_button("Continue");
                                    cont_btn.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::Button,
                                            true,
                                            format!("Continue message {msg_id}"),
                                        )
                                    });
                                    if cont_btn.clicked() {
                                        request_continue = Some(msg_id.clone());
                                    }
                                }

                                if let Some(ref cid) = conv_id {
                                    let del_btn = ui.add_enabled(
                                        !is_streaming,
                                        Button::new("Delete").small(),
                                    );
                                    del_btn.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::Button,
                                            !is_streaming,
                                            format!("Delete message {msg_id}"),
                                        )
                                    });
                                    if del_btn.clicked() {
                                        request_delete = Some((cid.clone(), msg_id.clone()));
                                    }
                                }

                                if let Some(usage_summary) = usage.and_then(format_usage_footer) {
                                    ui.label(
                                        RichText::new(usage_summary)
                                            .small()
                                            .color(tokens.text_secondary),
                                    );
                                }
                            });
                        }
                    });
                ui.add_space(8.0);
            }
        });

    // Detect upward user scroll to detach sticky auto-scroll and reveal Jump-to-latest.
    let max_offset_y = (scroll_output.content_size.y - scroll_output.inner_rect.height()).max(0.0);
    let scrolled_up = ui.input(|i| i.smooth_scroll_delta.y > 0.5);
    let scroll_offset_y = scroll_output.state.clamped_offset().y;
    if scrolled_up && scroll_offset_y + 8.0 < max_offset_y {
        state.active_chat.sticky_scroll = false;
        state.active_chat.jump_to_bottom_visible = true;
    } else if !state.active_chat.sticky_scroll
        && max_offset_y > 0.0
        && scroll_offset_y + 4.0 >= max_offset_y
    {
        state.active_chat.sticky_scroll = true;
        state.active_chat.jump_to_bottom_visible = false;
    }

    if state.active_chat.jump_to_bottom_visible {
        ui.horizontal(|ui| {
            let jump_btn = ui.small_button("Jump to latest ↓");
            jump_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Jump to latest"));
            if jump_btn.clicked() {
                state.active_chat.sticky_scroll = true;
                state.active_chat.jump_to_bottom_visible = false;
            }
        });
    }

    if let Some(edit) = start_edit {
        state.active_chat.editing_message = Some(edit);
    }
    if commit_edit {
        state.submit_message_edit(&mut pending_cmds);
    } else if cancel_edit {
        state.active_chat.editing_message = None;
    }
    if let Some(mid) = request_regen {
        state.request_regenerate(mid, &mut pending_cmds);
    }
    if let Some(mid) = request_continue {
        state.request_continue(mid, &mut pending_cmds);
    }
    if let Some((cid, mid)) = request_delete {
        state.request_delete_message(cid, mid);
    }
    for cmd in pending_cmds {
        on_command(cmd);
    }
}

fn render_chat_composer(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    ime_composing: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let is_streaming = state.active_conversation_streaming() || state.is_streaming();
    let can_send = !is_streaming
        && state.selected_model.is_some()
        && !state.active_chat.composer_text.trim().is_empty();

    card_frame(tokens).show(ui, |ui| {
        // Context usage gauge (never fabricated; displayed only when server reported usage)
        if let Some(tokens_used) = state.active_chat.last_turn_tokens {
            let gauge_text = match state.active_chat.known_context_length {
                Some(ctx) => format!("Context: {tokens_used} / {ctx} tokens"),
                None => format!("Context: {tokens_used} tokens"),
            };
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let lbl = ui.label(
                        RichText::new(gauge_text.clone())
                            .small()
                            .color(tokens.text_secondary),
                    );
                    lbl.widget_info(|| WidgetInfo::labeled(Role::Label, true, gauge_text.clone()));
                });
            });
            ui.add_space(4.0);
        }

        let prompt_id = ui.make_persistent_id("kestrel_chat_composer_input");
        let composer_focused = ui.memory(|m| m.has_focus(prompt_id));
        let enter_should_send = composer_focused
            && !ime_composing
            && can_send
            && ui.input_mut(|i| {
                let plain_enter = i.events.iter().any(|ev| {
                    matches!(
                        ev,
                        egui::Event::Key {
                            key: Key::Enter,
                            pressed: true,
                            modifiers,
                            ..
                        } if !modifiers.any()
                    )
                });
                if plain_enter {
                    i.consume_key(Modifiers::NONE, Key::Enter)
                } else {
                    false
                }
            });

        let composer_resp = ui.add(
            TextEdit::multiline(&mut state.active_chat.composer_text)
                .id(prompt_id)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Type a message… (Enter sends, Shift+Enter inserts newline)"),
        );
        composer_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Prompt input"));
        if state.active_chat.focus_composer_requested {
            composer_resp.request_focus();
            state.active_chat.focus_composer_requested = false;
        }

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let mut submit_now = enter_should_send;

            let send_btn = ui.add_enabled(
                can_send,
                Button::new(RichText::new("Send").color(tokens.accent_text))
                    .fill(tokens.accent_primary),
            );
            send_btn.widget_info(|| WidgetInfo::labeled(Role::Button, can_send, "Send prompt"));
            if send_btn.clicked() {
                submit_now = true;
            }

            if is_streaming {
                let stop_btn = ui
                    .add(Button::new(
                        RichText::new("Stop").color(tokens.status_error),
                    ))
                    .on_hover_text("Stop generation (Esc)");
                stop_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Stop generation"));
                if stop_btn.clicked()
                    && let Some(cmd) = state.cancel_active_generation()
                {
                    on_command(cmd);
                }
            }

            if submit_now {
                let mut cmds = Vec::new();
                state.submit_composer(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }
        });
    });
}

fn render_empty_chat_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    ime_composing: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.heading(RichText::new("Kestrel").color(tokens.text_primary));
    ui.add_space(4.0);
    ui.label(
        RichText::new("Start a local or remote AI conversation.").color(tokens.text_secondary),
    );
    ui.add_space(12.0);

    let installed = collect_picker_entries(state);
    card_frame(tokens).show(ui, |ui| {
        ui.label(RichText::new("Model").strong().color(tokens.text_primary));
        ui.add_space(4.0);
        render_model_picker_combo(ui, state, tokens, "kestrel_empty_model_picker", on_command);

        if installed.is_empty() {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("No installed models available yet.")
                        .small()
                        .color(tokens.text_secondary),
                );
                let providers_btn = ui.button("Open Providers");
                providers_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Open Providers from Home")
                });
                if providers_btn.clicked() {
                    state.open_providers();
                }
            });
        }
    });

    ui.add_space(10.0);
    render_chat_composer(ui, state, tokens, ime_composing, on_command);

    // Backward-compatible rendering when a legacy quick_stream state is active (M2 tests).
    if state.quick_stream.status != QuickStreamStatus::Idle
        || !state.quick_stream.content.is_empty()
        || !state.quick_stream.reasoning.is_empty()
    {
        ui.add_space(10.0);
        render_legacy_quick_stream_card(ui, state, tokens);
    }

    ui.add_space(12.0);
    ui.horizontal_wrapped(|ui| {
        let providers_btn = ui.button("Providers");
        providers_btn.widget_info(|| {
            WidgetInfo::labeled(Role::Button, true, "Open Providers shortcut from Home")
        });
        if providers_btn.clicked() {
            state.open_providers();
        }
        let settings_btn = ui.button("Open Settings");
        settings_btn
            .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open Settings from Home"));
        if settings_btn.clicked() {
            state.open_last_settings();
        }
    });
}

fn render_legacy_quick_stream_card(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    card_frame(tokens).show(ui, |ui| {
        let (status_color, status_text) = match &state.quick_stream.status {
            QuickStreamStatus::Idle => (tokens.text_muted, String::new()),
            QuickStreamStatus::Streaming => (tokens.status_warn, "Streaming…".to_owned()),
            QuickStreamStatus::Completed => (tokens.status_ok, "Completed".to_owned()),
            QuickStreamStatus::Stopped => (tokens.status_warn, "Stopped".to_owned()),
            QuickStreamStatus::Failed(err) => (tokens.status_error, format!("Failed: {err}")),
        };
        if !status_text.is_empty() {
            ui.label(RichText::new(status_text).small().color(status_color));
        }
        if !state.quick_stream.submitted_prompt.is_empty() {
            ui.label(
                RichText::new(format!("Prompt: {}", state.quick_stream.submitted_prompt))
                    .small()
                    .color(tokens.text_secondary),
            );
        }
        if !state.quick_stream.reasoning.is_empty() {
            let expanded = state.quick_stream.reasoning_expanded;
            let toggle = ui.small_button(if expanded {
                "Hide Reasoning"
            } else {
                "Show Reasoning"
            });
            toggle.widget_info(|| {
                WidgetInfo::selected(Role::Button, true, expanded, "Toggle reasoning")
            });
            if toggle.clicked() {
                state.quick_stream.reasoning_expanded = !expanded;
            }
            if state.quick_stream.reasoning_expanded {
                ui.add(
                    Label::new(
                        RichText::new(&state.quick_stream.reasoning)
                            .small()
                            .color(tokens.text_secondary),
                    )
                    .selectable(true),
                );
            }
        }
        if !state.quick_stream.content.is_empty() {
            ui.add(
                Label::new(RichText::new(&state.quick_stream.content).color(tokens.text_primary))
                    .selectable(true),
            );
        }
        if let Some(stats) = state
            .quick_stream
            .stats
            .as_ref()
            .and_then(format_inference_stats)
        {
            ui.label(RichText::new(stats).small().color(tokens.text_secondary));
        }
    });
}

fn render_model_picker_combo(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    salt: &str,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let installed = collect_picker_entries(state);
    let show_provider_prefix = state.providers.len() > 1;
    let selected_text = format_selected_model_label(
        state.selected_model.as_ref(),
        &installed,
        show_provider_prefix,
    );

    let mut newly_selected: Option<(ProviderId, ModelId)> = None;
    let combo_resp = ComboBox::from_id_salt(salt)
        .width(ui.available_width().min(360.0))
        .selected_text(selected_text)
        .show_ui(ui, |ui| {
            if installed.is_empty() {
                ui.label(
                    RichText::new("No installed models. Open Providers to refresh.")
                        .color(tokens.text_muted),
                );
                return;
            }
            for item in &installed {
                let item_label = format_picker_entry_label(item, show_provider_prefix);
                let is_selected = state
                    .selected_model
                    .as_ref()
                    .is_some_and(|(p, m)| p == &item.provider_id && m == &item.model_id);
                if ui.selectable_label(is_selected, &item_label).clicked() {
                    newly_selected = Some((item.provider_id.clone(), item.model_id.clone()));
                }
            }
        });
    combo_resp
        .response
        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Model selector"));

    if let Some((pid, mid)) = newly_selected {
        state.select_model(pid.clone(), mid.clone());
        let caps = state.resolved_model_capabilities(&pid, &mid);
        state.active_chat.known_context_length = caps.context_length;

        // Lazily persist model binding on an active non-streaming conversation without loading the model.
        if !state.active_conversation_streaming()
            && let Some(conv) = state.active_chat.conversation.as_mut()
            && (conv.provider_id.as_ref() != Some(&pid) || conv.model_id.as_ref() != Some(&mid))
        {
            conv.provider_id = Some(pid.clone());
            conv.model_id = Some(mid.clone());
            on_command(AppCommand::UpdateConversationConfig {
                conversation_id: conv.id.clone(),
                provider_id: Some(pid),
                model_id: Some(mid),
                system_prompt: conv.system_prompt.clone(),
                params: conv.params.clone(),
            });
        }
    }
}

fn collect_picker_entries(state: &UiViewState) -> Vec<PickerEntry> {
    state
        .installed_models()
        .into_iter()
        .map(|(provider, model)| {
            let display_name = if model.display_name.trim().is_empty() {
                model.id.to_string()
            } else {
                model.display_name.clone()
            };
            PickerEntry {
                provider_id: provider.config.id.clone(),
                provider_name: provider.config.display_name.clone(),
                model_id: model.id.clone(),
                display_name,
                loaded: provider.is_model_loaded(&model.id),
            }
        })
        .collect()
}

fn format_picker_entry_label(entry: &PickerEntry, show_provider_prefix: bool) -> String {
    let base = if show_provider_prefix {
        format!("{} · {}", entry.provider_name, entry.display_name)
    } else {
        entry.display_name.clone()
    };
    if entry.loaded {
        format!("{base} [Loaded]")
    } else {
        base
    }
}

fn format_selected_model_label(
    selected: Option<&(ProviderId, ModelId)>,
    installed: &[PickerEntry],
    show_provider_prefix: bool,
) -> String {
    match selected {
        None => "Select a model…".to_owned(),
        Some((pid, mid)) => installed
            .iter()
            .find(|entry| &entry.provider_id == pid && &entry.model_id == mid)
            .map(|entry| format_picker_entry_label(entry, show_provider_prefix))
            .unwrap_or_else(|| mid.to_string()),
    }
}

fn format_usage_footer(usage: TokenUsage) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tps) = usage.tokens_per_second {
        parts.push(format!("{tps:.1} tok/s"));
    }
    match (usage.prompt_tokens, usage.completion_tokens) {
        (Some(prompt), Some(comp)) => parts.push(format!("{prompt} prompt / {comp} completion")),
        (Some(prompt), None) => parts.push(format!("{prompt} prompt tokens")),
        (None, Some(comp)) => parts.push(format!("{comp} completion tokens")),
        (None, None) => {}
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn format_inference_stats(stats: &InferenceStats) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tps) = stats.tokens_per_second {
        parts.push(format!("{tps:.1} tok/s"));
    }
    match (stats.prompt_tokens, stats.completion_tokens) {
        (Some(prompt), Some(comp)) => {
            parts.push(format!("{prompt} prompt / {comp} completion tokens"));
        }
        (Some(prompt), None) => parts.push(format!("{prompt} prompt tokens")),
        (None, Some(comp)) => parts.push(format!("{comp} completion tokens")),
        (None, None) => {}
    }
    if let Some(ttft) = stats.time_to_first_token_ms {
        parts.push(format!("TTFT {ttft:.0} ms"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}
