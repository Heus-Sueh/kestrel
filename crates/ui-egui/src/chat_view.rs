//! Full M3 chat workspace styled after Claude Desktop & ChatGPT Desktop:
//! calm minimal header, centered 760px reading column, docked floating composer,
//! right-aligned user pills, borderless editorial assistant prose, collapsible
//! reasoning, per-message ghost actions, inline error card, server-reported
//! context gauge, and IME-safe composer.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use egui::{
    Align, Button, Color32, ComboBox, CornerRadius, Frame, Id, Key, Label, Layout, Margin,
    Modifiers, Panel, RichText, Role, Stroke, TextEdit, Ui, Vec2, WidgetInfo,
};
use fastframe_ui::{
    Attachment, Disclosure, DragStyle, DropConfiguration, DropState, Size, drag_styles,
};
use kestrel_core::chat_service::unix_timestamp_secs;
use kestrel_core::domain::{
    CapabilitySupport, ConversationId, ExportFormat, InferenceStats, MessageId, MessageRole,
    MessageStatus, ModelId, ProviderId,
};
use kestrel_core::events::{AppCommand, ToolActivityPhase};
use kestrel_core::export::suggested_export_filename;

use crate::activity_view::{
    ActivityCardActions, render_approval_status_card, render_developer_trace_panel,
    render_execution_error_card, render_inference_metrics_panel, render_tool_activity_group,
};
use crate::icons::{Icon, icon_atom};
use crate::markdown::{MarkdownBlockCache, MarkdownRenderStyle};
use crate::plan_view::render_execution_plan_card;
use crate::resource_view::render_message_resource_blocks;
use crate::state::{AgentPanelTab, QuickStreamStatus, UiViewState};
use crate::theme::ThemeTokens;
use crate::virtual_list::VirtualLayoutKey;
use kestrel_core::presentation::{
    ApprovalRequestView, DeveloperTraceView, InferenceMetricsView, VisibilityMode,
    project_task_group, translate_execution_error,
};

const MAX_CHAT_WIDTH: f32 = 760.0;
const COMPACT_HEIGHT_THRESHOLD: f32 = 360.0;

struct PickerEntry {
    provider_id: ProviderId,
    provider_name: String,
    model_id: ModelId,
    display_name: String,
    loaded: bool,
}

fn user_facing_tool_summary(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "Agent action"
    } else {
        trimmed
    }
}

struct SkillMention {
    range: Range<usize>,
    query: String,
    trigger: char,
}

fn skill_mention_at_cursor(text: &str, cursor_char: usize) -> Option<SkillMention> {
    let cursor_byte = text
        .char_indices()
        .nth(cursor_char)
        .map_or(text.len(), |(byte, _)| byte);
    let before_cursor = &text[..cursor_byte];
    // Support canonical `$slug` (Skills) alongside backward-compatible `@slug`.
    let mention_start = before_cursor
        .rfind('$')
        .into_iter()
        .chain(before_cursor.rfind('@'))
        .max()?;
    let trigger = text[mention_start..].chars().next()?;
    if let Some(previous) = text[..mention_start].chars().next_back()
        && !(previous.is_whitespace() || "([{,;".contains(previous))
    {
        return None;
    }

    let query = &text[mention_start + trigger.len_utf8()..cursor_byte];
    if !query
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return None;
    }

    let after_cursor = &text[cursor_byte..];
    let suffix_len = after_cursor
        .find(char::is_whitespace)
        .unwrap_or(after_cursor.len());
    Some(SkillMention {
        range: mention_start..cursor_byte + suffix_len,
        query: query.to_ascii_lowercase(),
        trigger,
    })
}

/// Renders the primary Chat workspace (active persisted thread or fresh new-chat empty state).
#[expect(clippy::too_many_arguments)]
pub fn render_chat_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    exports_dir: &Path,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    ime_composing: &mut bool,
    ime_active_this_frame: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    // Evict cached Markdown entries for messages no longer present in the active thread.
    let mut active_ids: HashSet<MessageId> = state
        .active_chat
        .messages
        .iter()
        .map(|entry| entry.message.id.clone())
        .collect();
    if let Some(ref preview_id) = state.research_report_preview_id {
        active_ids.insert(MessageId::from(format!(
            "research-report:{}",
            preview_id.as_str()
        )));
    }
    md_cache.retain_messages(&active_ids);

    // Handle drag-and-drop files (photos, PDFs, documents & code) anywhere over the chat view
    // with zero UI disk I/O: we only stage paths here; `kestrel-core` reads & validates off-thread.
    let dropped_files = ui.input(|i| i.raw.dropped_files.clone());
    if !dropped_files.is_empty() {
        let paths: Vec<PathBuf> = dropped_files
            .into_iter()
            .map(|f| f.path().to_path_buf())
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if !paths.is_empty() {
            state.stage_attachment_files(paths);
        }
    }

    let chat_area_rect = ui.max_rect();
    let hovered_count = ui.input(|i| i.raw.hovered_files.len());
    let supports_vision = state.active_model_supports_vision();

    let show_active_thread = (!state.active_chat.ephemeral
        && state.active_chat.conversation.is_some())
        || !state.active_chat.messages.is_empty();

    let show_session_tabs = state.open_session_tabs.len() > 1;
    let is_compact = ui.available_height() < COMPACT_HEIGHT_THRESHOLD;
    if show_session_tabs && !is_compact {
        render_session_tabs_panel(ui, state, tokens, on_command);
    }

    if show_active_thread {
        render_active_chat_layout(
            ui,
            state,
            exports_dir,
            tokens,
            md_cache,
            ime_composing,
            ime_active_this_frame,
            show_session_tabs && is_compact,
            on_command,
        );
    } else {
        render_empty_chat_view(
            ui,
            state,
            exports_dir,
            tokens,
            md_cache,
            ime_composing,
            ime_active_this_frame,
            show_session_tabs && is_compact,
            on_command,
        );
    }

    if hovered_count > 0 && !state.active_chat.ephemeral {
        render_chat_drop_overlay(ui, chat_area_rect, hovered_count, supports_vision, tokens);
    }
}

fn render_chat_drop_overlay(
    ui: &Ui,
    rect: egui::Rect,
    hovered_count: usize,
    supports_vision: bool,
    tokens: &ThemeTokens,
) {
    let scrim = ThemeTokens::drop_scrim(ui.visuals().dark_mode);
    let headline = if hovered_count > 1 {
        format!("Drop {hovered_count} files to attach")
    } else {
        "Drop files to attach".to_owned()
    };
    let subtitle = if supports_vision {
        "Photos (PNG, JPEG, WebP, GIF), PDFs, and text/code documents"
    } else {
        "PDFs and text/code documents (select a vision model for photos)"
    };

    egui::Area::new(Id::unique("kestrel_chat_drop_overlay"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .fixed_pos(rect.min)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());
            let inner = rect.shrink(16.0);
            ui.painter().rect_filled(rect, CornerRadius::ZERO, scrim);
            let drop_cfg = DropConfiguration::new(
                inner,
                DropState {
                    hovered: true,
                    refused: false,
                },
                ui.painter().clone(),
            );
            drag_styles::Standard.paint_drop(ui, &drop_cfg);
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(Icon::Paperclip.image(tokens.accent_primary, 28.0));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(headline)
                            .heading()
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new(subtitle).small().color(tokens.text_secondary));
                });
            });
        });
}

#[expect(clippy::too_many_arguments)]
fn render_active_chat_layout(
    ui: &mut Ui,
    state: &mut UiViewState,
    exports_dir: &Path,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    ime_composing: &mut bool,
    ime_active_this_frame: bool,
    show_compact_tabs: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let is_compact = ui.available_height() < COMPACT_HEIGHT_THRESHOLD;
    let conv_scroll_key = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.as_str().to_owned());
    if is_compact {
        // Ultra-compact viewport fallback (e.g., 320x240 @ 1.40x): keep everything scrollable.
        egui::ScrollArea::vertical()
            .id_salt(("kestrel_compact_chat_scroll", conv_scroll_key))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::NONE.inner_margin(Margin::same(12)).show(ui, |ui| {
                    if show_compact_tabs {
                        render_session_tabs_contents(ui, state, tokens, on_command);
                        ui.add_space(6.0);
                    }
                    render_active_conversation_header_contents(
                        ui,
                        state,
                        exports_dir,
                        tokens,
                        on_command,
                    );
                    if state.active_chat.params_drawer_open {
                        ui.add_space(8.0);
                        render_params_drawer(ui, state, tokens, on_command);
                    }
                    ui.add_space(8.0);
                    render_message_stream(ui, state, tokens, md_cache, Some(140.0), on_command);
                    ui.add_space(8.0);
                    render_active_research_card(
                        ui,
                        state,
                        exports_dir,
                        tokens,
                        md_cache,
                        on_command,
                    );
                    render_floating_composer(
                        ui,
                        state,
                        tokens,
                        ime_composing,
                        ime_active_this_frame,
                        false,
                        on_command,
                    );
                });
            });
        return;
    }

    // Prototype-aligned 50px chat header with subtle 1px bottom border, title, project pill,
    // Plan Mode status badge, and right-aligned icon-only ghost controls.
    let header_frame = Frame::NONE
        .fill(tokens.bg_canvas)
        .inner_margin(Margin::symmetric(20, 11));
    Panel::top("kestrel_chat_header")
        .frame(header_frame)
        .show_separator_line(true)
        .show(ui, |ui| {
            render_active_conversation_header_contents(ui, state, exports_dir, tokens, on_command);
        });

    // 2. Optional collapsible system prompt & sampling drawer directly beneath header.
    if state.active_chat.params_drawer_open {
        let drawer_frame = Frame::NONE
            .fill(tokens.bg_canvas)
            .inner_margin(Margin::symmetric(20, 8));
        Panel::top("kestrel_chat_params_drawer")
            .frame(drawer_frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                render_centered_column(ui, MAX_CHAT_WIDTH, 0.0, |ui| {
                    render_params_drawer(ui, state, tokens, on_command);
                });
            });
    }

    // 3. Docked floating composer at bottom (always visible, never clipped).
    let dock_frame = Frame::NONE.fill(tokens.bg_canvas).inner_margin(Margin {
        left: 20,
        right: 20,
        top: 6,
        bottom: 14,
    });
    Panel::bottom("kestrel_chat_composer_dock")
        .frame(dock_frame)
        .show_separator_line(false)
        .show(ui, |ui| {
            render_centered_column(ui, MAX_CHAT_WIDTH, 0.0, |ui| {
                if state.active_chat.jump_to_bottom_visible {
                    ui.vertical_centered(|ui| {
                        let jump_btn = ui.add(
                            Button::new((
                                RichText::new("Jump to latest")
                                    .small()
                                    .color(tokens.text_primary),
                                icon_atom(Icon::ArrowDown, 13.0, tokens.text_primary),
                            ))
                            .fill(tokens.bg_elevated)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(12)),
                        );
                        if jump_btn.has_focus() {
                            draw_focus_ring(ui, jump_btn.rect, 12, tokens);
                        }
                        jump_btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, "Jump to latest")
                        });
                        if jump_btn.clicked() {
                            state.active_chat.sticky_scroll = true;
                            state.active_chat.pending_scroll_to_bottom = true;
                            state.active_chat.jump_to_bottom_visible = false;
                        }
                    });
                    ui.add_space(6.0);
                }
                render_active_research_card(ui, state, exports_dir, tokens, md_cache, on_command);
                render_floating_composer(
                    ui,
                    state,
                    tokens,
                    ime_composing,
                    ime_active_this_frame,
                    false,
                    on_command,
                );
            });
        });

    // 4. Middle message stream fills 100% of remaining vertical space between header and composer.
    render_message_stream(ui, state, tokens, md_cache, None, on_command);
}

fn compact_single_line_topic(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let head: String = collapsed.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn render_active_research_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    exports_dir: &Path,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let active_cid = state.active_chat.conversation.as_ref().map(|c| &c.id);
    let active_pid = state.active_project_id.as_ref();
    let Some(idx) = state.research_sessions.iter().position(|s| {
        if state.dismissed_research_ids.contains(&s.id) {
            return false;
        }
        if let Some(cid) = active_cid
            && s.conversation_id.as_ref() == Some(cid)
        {
            return true;
        }
        if let Some(pid) = active_pid
            && s.project_id.as_ref() == Some(pid)
        {
            return true;
        }
        active_cid.is_none() && s.conversation_id.is_none() && active_pid.is_none()
    }) else {
        return;
    };
    let rec = state.research_sessions[idx].clone();
    let preview_open = state.research_report_preview_id.as_ref() == Some(&rec.id);
    let topic_summary = compact_single_line_topic(&rec.topic, 96);
    let status_color = match rec.status {
        kestrel_core::research::ResearchSessionStatus::Failed => tokens.status_error,
        kestrel_core::research::ResearchSessionStatus::Completed
            if rec.summary.total_sources > 0 =>
        {
            tokens.status_ok
        }
        _ => tokens.accent_primary,
    };
    let status_line = if rec.status.is_terminal() {
        if rec.summary.total_sources == 0 {
            match rec.status {
                kestrel_core::research::ResearchSessionStatus::Failed => {
                    "No sources retrieved — check search provider or rate limit".to_owned()
                }
                _ => "0 sources found".to_owned(),
            }
        } else {
            format!(
                "{} sources, {} verified, {} contradicted, {} unsupported",
                rec.summary.total_sources,
                rec.summary.supported_claims,
                rec.summary.contradicted_claims,
                rec.summary.unsupported_claims,
            )
        }
    } else {
        format!(
            "{} — {} sources, {} verified, {} contradicted, {} unsupported",
            rec.current_stage.label(),
            rec.summary.total_sources,
            rec.summary.supported_claims,
            rec.summary.contradicted_claims,
            rec.summary.unsupported_claims,
        )
    };

    card_frame(tokens)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Deep Research")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.label(RichText::new(rec.status.label()).color(status_color));
                if rec.status.is_terminal() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let dismiss = ui
                            .add(fastframe_ui::Button::ghost("Dismiss").small())
                            .on_hover_text("Hide this research card");
                        if dismiss.clicked() {
                            state.dismissed_research_ids.insert(rec.id.clone());
                            if preview_open {
                                state.research_report_preview_id = None;
                            }
                        }
                    });
                }
            });
            ui.add_space(2.0);
            ui.label(RichText::new(&topic_summary).color(tokens.text_secondary))
                .on_hover_text(&rec.topic);
            ui.add_space(4.0);
            ui.label(
                RichText::new(&status_line)
                    .small()
                    .color(tokens.text_secondary),
            );
            if let Some(ref err_msg) = rec.error_message
                && !err_msg.trim().is_empty()
            {
                ui.add_space(2.0);
                ui.label(RichText::new(err_msg).small().color(tokens.status_error));
            }
            if state.settings.advanced_mode {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "Retrieval: {} | Budget: {}/{} searches, {}/{} pages | Sub-queries: {}",
                        rec.retrieval_mode.as_str(),
                        rec.budget_used.searches,
                        rec.budget.max_searches,
                        rec.budget_used.pages,
                        rec.budget.max_pages,
                        if rec.sub_queries.is_empty() {
                            "none".to_owned()
                        } else {
                            rec.sub_queries.join(", ")
                        },
                    ))
                    .small()
                    .color(tokens.text_muted),
                );
            }
            if let Some(ref notice) = state.research_status_notice {
                ui.add_space(2.0);
                ui.label(RichText::new(notice).small().color(tokens.accent_primary));
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if !rec.report_markdown.is_empty() && rec.summary.total_sources > 0 {
                    let toggle_lbl = if preview_open {
                        "Hide report"
                    } else {
                        "Open report"
                    };
                    if ui
                        .add(fastframe_ui::Button::new(toggle_lbl).small())
                        .clicked()
                    {
                        state.research_report_preview_id = if preview_open {
                            None
                        } else {
                            Some(rec.id.clone())
                        };
                    }
                    for (label, fmt) in [
                        (
                            "Export MD",
                            kestrel_core::research::ResearchExportFormat::Markdown,
                        ),
                        (
                            "Export JSON",
                            kestrel_core::research::ResearchExportFormat::Json,
                        ),
                        (
                            "Export PDF",
                            kestrel_core::research::ResearchExportFormat::Pdf,
                        ),
                    ] {
                        if ui.add(fastframe_ui::Button::ghost(label).small()).clicked() {
                            let filename =
                                format!("research-{}.{}", rec.id.as_str(), fmt.extension());
                            on_command(AppCommand::ExportResearchReport {
                                session_id: rec.id.clone(),
                                format: fmt,
                                destination_path: exports_dir.join(filename),
                            });
                        }
                    }
                }
                if rec.status == kestrel_core::research::ResearchSessionStatus::Running
                    && let Some(job_id) = rec.job_id.clone()
                    && ui
                        .add(fastframe_ui::Button::new("Cancel").small())
                        .clicked()
                {
                    on_command(AppCommand::CancelBackgroundJob { job_id });
                }
                if matches!(
                    rec.status,
                    kestrel_core::research::ResearchSessionStatus::Cancelled
                        | kestrel_core::research::ResearchSessionStatus::Failed
                ) && ui
                    .add(fastframe_ui::Button::new("Resume").small())
                    .clicked()
                {
                    on_command(AppCommand::ResumeDeepResearch {
                        session_id: rec.id.clone(),
                        additional_query: None,
                        extra_budget: None,
                    });
                }
            });
            if preview_open && !rec.report_markdown.is_empty() {
                ui.add_space(6.0);
                let report_msg_id = MessageId::from(format!("research-report:{}", rec.id.as_str()));
                let report_rev = rec.report_markdown.len() as u64;
                let dark_mode = ui.visuals().dark_mode;
                let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
                egui::ScrollArea::vertical()
                    .id_salt(("research_report_preview", rec.id.as_str()))
                    .max_height(260.0)
                    .show(ui, |ui| {
                        let wrap_width = ui.available_width().max(120.0);
                        md_cache.render_message(
                            ui,
                            tokens,
                            &report_msg_id,
                            report_rev,
                            &rec.report_markdown,
                            MarkdownRenderStyle {
                                dark_mode,
                                font_scale,
                                wrap_width,
                            },
                        );
                    });
            }
        });
    ui.add_space(6.0);
}

fn render_centered_column(
    ui: &mut Ui,
    max_width: f32,
    horizontal_pad: f32,
    add_contents: impl FnOnce(&mut Ui),
) {
    let available_w = ui.available_width();
    let pad = if available_w < 360.0 {
        horizontal_pad.min(8.0)
    } else {
        horizontal_pad
    };
    let col_w = (available_w - 2.0 * pad)
        .min(max_width)
        .max(available_w.min(120.0))
        .min(available_w);
    let side_pad = ((available_w - col_w) * 0.5).max(0.0);

    let prev_spacing_x = ui.spacing().item_spacing.x;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if side_pad > 0.0 {
            ui.add_space(side_pad);
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.x = prev_spacing_x;
            ui.set_width(col_w);
            add_contents(ui);
        });
    });
}

fn card_frame(tokens: &ThemeTokens) -> Frame {
    tokens.card_frame()
}

fn render_expand_sidebar_button(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    if state.settings.sidebar_collapsed {
        let expand_resp = ui
            .add(
                Button::new(
                    RichText::new("Sidebar")
                        .small()
                        .color(tokens.text_secondary),
                )
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8)),
            )
            .on_hover_text("Expand sidebar (Ctrl+B)");
        if expand_resp.has_focus() {
            draw_focus_ring(ui, expand_resp.rect, 8, tokens);
        }
        expand_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Expand sidebar"));
        if expand_resp.clicked() {
            on_command(state.toggle_sidebar());
        }
        ui.add_space(6.0);
    }
}

fn render_agent_panel_toggle(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let tooltip = if state.agent_panel_open {
        "Hide agent activity and workspace files"
    } else {
        "Show agent activity and workspace files"
    };
    let access_label = if state.agent_panel_open {
        "Close agent actions and files"
    } else {
        "Open agent actions and files"
    };
    let icon_color = if state.agent_panel_open {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };
    let response = ui.add(
        fastframe_ui::Button::icon_only(Icon::Columns2.image(icon_color, 15.0))
            .small()
            .selected(state.agent_panel_open)
            .accessibility_label(access_label)
            .tooltip(tooltip),
    );
    if response.clicked() {
        state.agent_panel_open = !state.agent_panel_open;
        if state.agent_panel_open && state.agent_panel_tab == AgentPanelTab::Files {
            state.workspace_browser_path = ".".into();
        }
    }
}

fn render_active_conversation_header_contents(
    ui: &mut Ui,
    state: &mut UiViewState,
    exports_dir: &Path,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let mut deferred_delete: Option<(ConversationId, String)> = None;
    let mut deferred_rename: Option<(ConversationId, String)> = None;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if state.settings.sidebar_collapsed {
            render_expand_sidebar_button(ui, state, tokens, on_command);
        }

        let mut persisted_conv = None;
        if state.active_chat.ephemeral {
            let accent_fg = ui.visuals().hyperlink_color;
            ui.add(
                fastframe_ui::Tag::custom(
                    "Temporary · Not saved to disk",
                    tokens.bg_input,
                    accent_fg,
                    tokens.border_focus,
                )
                .small()
                .rounded_full(),
            );
            let discard_btn = ui.add(
                fastframe_ui::Button::new("Discard")
                    .small()
                    .tooltip("Discard temporary chat from memory"),
            );
            discard_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Discard temporary chat"));
            if discard_btn.clicked() {
                let mut cmds = Vec::new();
                state.discard_temporary_chat(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }
        } else if let Some(conv) = state.active_chat.conversation.clone() {
            let max_title_w = (ui.available_width() - 220.0).clamp(140.0, 560.0);
            ui.allocate_ui_with_layout(
                Vec2::new(max_title_w, 26.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let title_lbl = ui.add(
                        Label::new(
                            RichText::new(&conv.title)
                                .font(fastframe_fonts::Weight::SemiBold.font_id(14.5 * font_scale))
                                .color(tokens.text_primary),
                        )
                        .truncate(),
                    );
                    title_lbl.widget_info(|| {
                        WidgetInfo::labeled(Role::Label, true, format!("Chat: {}", conv.title))
                    });
                    if let Some(plan) = state.execution_plans.get(&conv.id) {
                        let plan_badge = match plan.state {
                            kestrel_core::plan_mode::PlanLifecycleState::Review => {
                                format!("Plan Mode · Review (Rev {})", plan.revision)
                            }
                            other => format!("Plan Mode · {}", other.label()),
                        };
                        let accent_bg = ThemeTokens::tint(tokens.accent_primary, 36);
                        ui.add(
                            fastframe_ui::Tag::custom(
                                plan_badge,
                                accent_bg,
                                tokens.accent_primary,
                                tokens.border_subtle,
                            )
                            .small()
                            .rounded_full(),
                        );
                    } else if state
                        .goal_contracts
                        .get(&conv.id)
                        .is_some_and(|g| g.plan_mode)
                    {
                        let accent_bg = ThemeTokens::tint(tokens.accent_primary, 36);
                        ui.add(
                            fastframe_ui::Tag::custom(
                                "Plan Mode · Active",
                                accent_bg,
                                tokens.accent_primary,
                                tokens.border_subtle,
                            )
                            .small()
                            .rounded_full(),
                        );
                    }
                    if let Some(assistant_name) = conv
                        .assistant_id
                        .as_deref()
                        .and_then(|aid| state.assistants.iter().find(|a| a.id.as_str() == aid))
                        .map(|a| a.name.clone())
                    {
                        ui.add(
                            fastframe_ui::Tag::custom(
                                assistant_name,
                                tokens.bg_input,
                                tokens.text_secondary,
                                tokens.border_subtle,
                            )
                            .small()
                            .rounded_full(),
                        );
                    }
                },
            );
            persisted_conv = Some(conv);
        }

        if let Some(proj_name) = state.active_project().map(|p| p.name.clone()) {
            let dark_mode = ui.visuals().dark_mode;
            let proj_btn = ui
                .add(
                    Button::new(
                        RichText::new(proj_name.clone())
                            .small()
                            .strong()
                            .color(tokens.accent_primary),
                    )
                    .fill(tokens.accent_tint(dark_mode))
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(12))
                    .min_size(Vec2::new(0.0, 24.0)),
                )
                .on_hover_text("Active project — click to manage projects");
            proj_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, format!("Active project: {proj_name}"))
            });
            if proj_btn.clicked() {
                state.open_projects();
            }
        }

        if state.installed_models().len() > 1 || state.settings.advanced_mode {
            render_model_picker_combo(ui, state, tokens, "kestrel_chat_model_picker", on_command);
        }

        // Right-aligned ChatGPT-style icon-only ghost controls: [... ] [Share] [Sliders] [Panel]
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            render_agent_panel_toggle(ui, state, tokens);

            let params_open = state.active_chat.params_drawer_open;
            let params_icon_color = if params_open {
                tokens.text_primary
            } else {
                tokens.text_secondary
            };
            let params_btn = ui.add(
                fastframe_ui::Button::icon_only(Icon::Sliders.image(params_icon_color, 15.0))
                    .small()
                    .selected(params_open)
                    .accessibility_label("Toggle conversation parameters")
                    .tooltip("Chat instructions & parameters"),
            );
            if params_btn.clicked() {
                state.active_chat.params_drawer_open = !state.active_chat.params_drawer_open;
            }

            if let Some(conv) = persisted_conv {
                let export_resp = egui::containers::menu::MenuButton::from_button(
                    Button::new(icon_atom(Icon::Share, 15.0, tokens.text_secondary))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::splat(26.0)),
                )
                .ui(ui, |ui| {
                    let copy_md = ui.button("Copy Markdown");
                    copy_md.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Copy conversation as Markdown")
                    });
                    if copy_md.clicked() {
                        let mut cmds = Vec::new();
                        state.request_export_conversation(
                            conv.id.clone(),
                            ExportFormat::Markdown,
                            None,
                            &mut cmds,
                        );
                        for cmd in cmds {
                            on_command(cmd);
                        }
                        ui.close();
                    }

                    let copy_json = ui.button("Copy JSON");
                    copy_json.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Copy conversation as JSON")
                    });
                    if copy_json.clicked() {
                        let mut cmds = Vec::new();
                        state.request_export_conversation(
                            conv.id.clone(),
                            ExportFormat::Json,
                            None,
                            &mut cmds,
                        );
                        for cmd in cmds {
                            on_command(cmd);
                        }
                        ui.close();
                    }

                    ui.separator();

                    let save_md = ui.button("Save Markdown to Exports");
                    save_md.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Save Markdown export file")
                    });
                    if save_md.clicked() {
                        let file = suggested_export_filename(
                            &conv.title,
                            ExportFormat::Markdown,
                            unix_timestamp_secs(),
                        );
                        let mut cmds = Vec::new();
                        state.request_export_conversation(
                            conv.id.clone(),
                            ExportFormat::Markdown,
                            Some(exports_dir.join(file)),
                            &mut cmds,
                        );
                        for cmd in cmds {
                            on_command(cmd);
                        }
                        ui.close();
                    }

                    let save_json = ui.button("Save JSON to Exports");
                    save_json.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Save JSON export file")
                    });
                    if save_json.clicked() {
                        let file = suggested_export_filename(
                            &conv.title,
                            ExportFormat::Json,
                            unix_timestamp_secs(),
                        );
                        let mut cmds = Vec::new();
                        state.request_export_conversation(
                            conv.id.clone(),
                            ExportFormat::Json,
                            Some(exports_dir.join(file)),
                            &mut cmds,
                        );
                        for cmd in cmds {
                            on_command(cmd);
                        }
                        ui.close();
                    }
                })
                .0
                .on_hover_text("Export conversation");
                export_resp
                    .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Export conversation"));

                let more_resp = egui::containers::menu::MenuButton::from_button(
                    Button::new(icon_atom(Icon::MoreHorizontal, 15.0, tokens.text_secondary))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::splat(26.0)),
                )
                .ui(ui, |ui| {
                    let rename_btn = ui.button("Rename chat");
                    if rename_btn.clicked() {
                        deferred_rename = Some((conv.id.clone(), conv.title.clone()));
                        ui.close();
                    }
                    if state.settings.advanced_mode && !state.active_chat.context_history.is_empty()
                    {
                        let inspect_btn = ui.button("Context Inspector");
                        if inspect_btn.clicked() {
                            state.context_inspector_open = true;
                            ui.close();
                        }
                    }
                    ui.separator();
                    let del_btn =
                        ui.button(RichText::new("Delete chat").color(tokens.status_error));
                    if del_btn.clicked() {
                        deferred_delete = Some((conv.id.clone(), conv.title.clone()));
                        ui.close();
                    }
                })
                .0
                .on_hover_text("More chat options");
                more_resp
                    .widget_info(|| WidgetInfo::labeled(Role::Button, true, "More chat options"));
            }
        });
    });

    if let Some((cid, title)) = deferred_rename {
        state.sidebar_renaming = Some((cid, title));
        state.focus_sidebar_rename_requested = true;
    }
    if let Some((cid, title)) = deferred_delete {
        state.request_delete_conversation(cid, title);
    }
}

fn render_params_drawer(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let conv_scope = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.as_str().to_owned());
    card_frame(tokens).show(ui, |ui| {
        ui.push_id(("kestrel_params_drawer", conv_scope), |ui| {
            ui.label(
                RichText::new("Conversation System Prompt & Sampling")
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(6.0);

            let sys_edit = ui.add(
                TextEdit::multiline(&mut state.active_chat.system_prompt_draft)
                    .id_salt("params_system_prompt")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text(
                        "System prompt override for this conversation (empty uses app default)",
                    ),
            );
            sys_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Conversation system prompt")
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Temp").small().color(tokens.text_secondary));
                let t = ui.add(
                    TextEdit::singleline(&mut state.active_chat.temperature_draft)
                        .id_salt("params_temperature")
                        .desired_width(58.0)
                        .hint_text("default"),
                );
                t.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Conversation temperature")
                });

                ui.label(RichText::new("Top-P").small().color(tokens.text_secondary));
                let p = ui.add(
                    TextEdit::singleline(&mut state.active_chat.top_p_draft)
                        .id_salt("params_top_p")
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
                        .id_salt("params_max_tokens")
                        .desired_width(70.0)
                        .hint_text("default"),
                );
                m.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Conversation max tokens")
                });

                let save_btn = ui.add(
                    Button::new(RichText::new("Save").strong().color(tokens.accent_text))
                        .fill(tokens.accent_primary)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8)),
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
    });
}

fn render_message_stream(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    explicit_max_height: Option<f32>,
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
    let mut request_fork: Option<(kestrel_core::domain::ConversationId, MessageId)> = None;
    let mut request_save_memory: Option<(kestrel_core::domain::ConversationId, MessageId, String)> =
        None;
    let mut request_regen: Option<MessageId> = None;
    let mut request_continue: Option<MessageId> = None;
    let mut request_branch_switch: Option<MessageId> = None;
    let mut open_diff_edit_id: Option<kestrel_core::domain::StagedEditId> = None;
    let mut activity_actions = ActivityCardActions::default();
    let is_ephemeral = state.active_chat.ephemeral;

    let scroll_to_bottom_now = state.active_chat.pending_scroll_to_bottom;
    state.active_chat.pending_scroll_to_bottom = false;
    let conv_scroll_id = conv_id.as_ref().map(|c| c.as_str().to_owned());
    let mut scroll_area = egui::ScrollArea::vertical()
        .id_salt(("kestrel_chat_messages_scroll", conv_scroll_id.clone()))
        .auto_shrink([false, false])
        .stick_to_bottom(state.active_chat.sticky_scroll);
    if let Some(max_h) = explicit_max_height {
        scroll_area = scroll_area.max_height(max_h);
    }

    const TOP_PAD: f32 = 14.0;
    let wheel_scrolled_up = ui.input(|i| {
        i.smooth_scroll_delta.y > 0.5
            || i.events
                .iter()
                .any(|ev| matches!(ev, egui::Event::MouseWheel { delta, .. } if delta.y > 0.5))
    });
    let user_scroll_input = wheel_scrolled_up
        || ui.input(|i| {
            i.pointer.any_down() || i.key_pressed(Key::PageUp) || i.key_pressed(Key::Home)
        });
    let scroll_output = scroll_area.show_viewport(ui, |ui, viewport| {
        ui.add_space(TOP_PAD);
        render_centered_column(ui, MAX_CHAT_WIDTH, 20.0, |ui| {
            if state.active_chat.messages.is_empty() {
                md_cache.virtual_list.record_frame_counts(0, 0);
                ui.add_space(32.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Send a message below to start this conversation.")
                            .color(tokens.text_secondary),
                    );
                });
                return;
            }

            let col_width = ui.available_width();
            let msg_count = state.active_chat.messages.len();
            let editing_id = state
                .active_chat
                .editing_message
                .as_ref()
                .map(|(id, _)| id.clone());
            let layout_key =
                VirtualLayoutKey::new(conv_id.clone(), col_width, font_scale, dark_mode);
            let plan = md_cache.virtual_list.prepare(
                layout_key,
                &state.active_chat.messages,
                editing_id.as_ref(),
                &state.active_chat.branch_siblings,
                col_width,
                font_scale,
            );

            let Some(visible_range) = plan.visible_range(
                viewport.min.y,
                viewport.max.y,
                TOP_PAD,
                scroll_to_bottom_now || (state.active_chat.sticky_scroll && !user_scroll_input),
            ) else {
                md_cache.virtual_list.record_frame_counts(0, msg_count);
                return;
            };
            let first_idx = *visible_range.start();
            let last_idx = *visible_range.end();
            let top_spacer = plan.top_spacer(first_idx);
            if top_spacer > 0.0 {
                ui.add_space(top_spacer);
            }

            let mut rendered_count = 0usize;
            for idx in first_idx..=last_idx {
                rendered_count += 1;
                let y0 = ui.cursor().top();
                let msg_id = state.active_chat.messages[idx].message.id.clone();
                let branch_info = if is_ephemeral {
                    None
                } else {
                    state.active_chat.branch_siblings.get(&msg_id).cloned()
                };
                let role = state.active_chat.messages[idx].message.role;
                let status = state.active_chat.messages[idx].message.status;
                let content = state.active_chat.messages[idx].message.content.clone();
                let reasoning = state.active_chat.messages[idx].message.reasoning.clone();
                ui.push_id(msg_id.as_str(), |ui| {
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
                let msg_metadata = state.active_chat.messages[idx].message.metadata.clone();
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
                let can_continue = !is_ephemeral
                    && is_leaf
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

                let is_editing_this = state
                    .active_chat
                    .editing_message
                    .as_ref()
                    .is_some_and(|(id, _)| id == &msg_id);

                if role == MessageRole::User {
                    let msg_attachments = state.attachment_badges_for_message(&msg_id);
                    // ChatGPT/Claude-inspired right-aligned warm rounded user bubble.
                    let max_user_w = if is_editing_this {
                        col_width
                    } else {
                        (col_width * 0.82).max(200.0).min(col_width)
                    };
                    let md_style = MarkdownRenderStyle {
                        dark_mode,
                        font_scale,
                        wrap_width: (max_user_w - 32.0).max(140.0),
                    };

                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        Frame::NONE
                            .fill(ThemeTokens::user_bubble_fill(dark_mode))
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(16))
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                    ui.set_max_width((max_user_w - 32.0).max(140.0));
                                    if !msg_attachments.is_empty() {
                                        let raw_atts = state
                                            .active_chat
                                            .attachments
                                            .get(&msg_id)
                                            .cloned()
                                            .unwrap_or_default();
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                                            for (att_idx, (filename, _mime, size_bytes)) in
                                                msg_attachments.iter().enumerate()
                                            {
                                                let att_resp = Attachment::new(filename)
                                                    .bytes(*size_bytes)
                                                    .size(Size::Small)
                                                    .id_salt(("msg_att", msg_id.as_str(), att_idx))
                                                    .show(ui);
                                                if att_resp.response.clicked()
                                                    && let Some(att) = raw_atts.get(att_idx)
                                                {
                                                    pending_cmds.push(
                                                        AppCommand::OpenResourcePreview {
                                                            resource_id:
                                                                kestrel_core::resources::ResourceId::new(
                                                                    att.id.as_str(),
                                                                ),
                                                            source_message_id: Some(msg_id.clone()),
                                                        },
                                                    );
                                                }
                                            }
                                        });
                                        if !content.is_empty() || is_editing_this {
                                            ui.add_space(6.0);
                                        }
                                    }
                                    if is_editing_this {
                                        render_inline_message_editor(
                                            ui,
                                            state,
                                            &msg_id,
                                            role,
                                            &mut commit_edit,
                                            &mut cancel_edit,
                                        );
                                    } else if !content.is_empty() {
                                        let md_resp = md_cache.render_message(
                                            ui, tokens, &msg_id, rev, &content, md_style,
                                        );
                                        if let Some(url) = md_resp.opened_url {
                                            pending_cmds.push(AppCommand::OpenExternalUrl { url });
                                        }
                                    }
                                    if !is_editing_this {
                                        let msg_snapshot =
                                            state.active_chat.messages[idx].message.clone();
                                        render_message_resource_blocks(
                                            ui,
                                            &msg_snapshot,
                                            &state.session_resources,
                                            &state.staged_edits,
                                            tokens,
                                            font_scale,
                                            &mut |cmd| pending_cmds.push(cmd),
                                            &mut |edit_id| open_diff_edit_id = Some(edit_id),
                                        );
                                    }
                                });
                            });
                    });

                    if !is_editing_this {
                        ui.add_space(3.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if !is_ephemeral && let Some(ref cid) = conv_id {
                                let del_btn = ghost_action_button(
                                    ui,
                                    "Delete",
                                    !is_streaming,
                                    tokens,
                                    format!("Delete message {msg_id}"),
                                );
                                if del_btn.clicked() {
                                    request_delete = Some((cid.clone(), msg_id.clone()));
                                }
                            }
                            if !is_ephemeral {
                                let edit_btn = ghost_action_button(
                                    ui,
                                    "Edit",
                                    !is_streaming,
                                    tokens,
                                    format!("Edit message {msg_id}"),
                                );
                                if edit_btn.clicked() {
                                    start_edit = Some((msg_id.clone(), content.clone()));
                                }
                            }
                            let copy_btn = ghost_action_button(
                                ui,
                                "Copy",
                                true,
                                tokens,
                                format!("Copy message {msg_id}"),
                            );
                            if copy_btn.clicked() {
                                ui.ctx().copy_text(content.clone());
                            }
                            if let Some(ref branch) = branch_info {
                                render_branch_switcher(
                                    ui,
                                    &msg_id,
                                    branch,
                                    !is_streaming,
                                    tokens,
                                    &mut request_branch_switch,
                                );
                            }
                        });
                    }

                    ui.add_space(16.0);
                    return;
                }

                if role == MessageRole::Tool {
                    // Task 97210 / Chat Presentation Layer: MessageRole::Tool rows are always
                    // merged into the owning AssistantTurn's ToolActivityGroup (never standalone).
                    return;
                }

                let vis_mode = VisibilityMode::from_advanced_mode(state.settings.advanced_mode);
                let is_advanced = vis_mode == VisibilityMode::Advanced;

                let conv_has_agent_task = conv_id.as_ref().is_some_and(|cid| {
                    state.agent_task_order.iter().any(|tid| {
                        state
                            .agent_tasks
                            .get(tid)
                            .is_some_and(|t| t.session_id.as_ref() == Some(cid))
                    })
                });
                let has_tool_calls = msg_metadata
                    .get("tool_calls")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| !a.is_empty());

                // Fold empty intermediate multi-round Assistant(tool_calls) rows cleanly:
                // - When the conversation already has an AgentTask card (`Completed (N actions)`),
                //   skip intermediate tool-call-only rows completely in Simple Mode (avoiding
                //   duplicate `Tool activity` cards and noisy repeated `> Reasoning` buttons).
                // - Without an AgentTask, preserve legacy `tool_activity` rows (e.g. standalone MCP).
                let has_legacy_tool_activity = conv_id.as_ref().is_some_and(|cid| {
                    msg_metadata
                        .get("tool_calls")
                        .and_then(|v| v.as_array())
                        .is_some_and(|calls| {
                            calls.iter().any(|call| {
                                call.get("id")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|id| {
                                        state
                                            .tool_activity
                                            .contains_key(&(cid.clone(), id.to_owned()))
                                    })
                            })
                        })
                });
                let fold_intermediate_for_task = conv_has_agent_task
                    && !is_leaf
                    && role == MessageRole::Assistant
                    && content.trim().is_empty()
                    && status != MessageStatus::Error
                    && status != MessageStatus::Streaming
                    && has_tool_calls
                    && !is_advanced;
                if fold_intermediate_for_task
                    || (role == MessageRole::Assistant
                        && content.trim().is_empty()
                        && reasoning.as_deref().is_none_or(|r| r.trim().is_empty())
                        && status != MessageStatus::Error
                        && status != MessageStatus::Streaming
                        && (!has_legacy_tool_activity || conv_has_agent_task)
                        && has_tool_calls)
                {
                    return;
                }

                // Assistant / System: full-width calm editorial prose directly on canvas.
                let md_style = MarkdownRenderStyle {
                    dark_mode,
                    font_scale,
                    wrap_width: (col_width - 8.0).max(160.0),
                };

                let row_rect_id = egui::Id::unique(("kestrel_msg_row_rect", msg_id.as_str()));
                let row_resp = Frame::NONE
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(Margin::symmetric(4, 2))
                    .show(ui, |ui| {
                        // Clean header: hide internal model ID in Simple Mode; show in Advanced Mode.
                        if is_advanced
                            || status == MessageStatus::Streaming
                            || status == MessageStatus::Stopped
                            || role != MessageRole::Assistant
                        {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if is_advanced || role != MessageRole::Assistant {
                                    let role_text = match role {
                                        MessageRole::Assistant => match model_label {
                                            Some(ref m) => format!("Assistant · {m}"),
                                            None => "Assistant".to_owned(),
                                        },
                                        MessageRole::System => "System".to_owned(),
                                        MessageRole::Tool => "Tool".to_owned(),
                                        MessageRole::User => "You".to_owned(),
                                    };
                                    ui.label(
                                        RichText::new(role_text)
                                            .small()
                                            .strong()
                                            .color(tokens.text_secondary),
                                    );
                                }
                                if status == MessageStatus::Streaming {
                                    ui.add(
                                        fastframe_ui::Tag::custom(
                                            "Streaming…",
                                            tokens.bg_elevated,
                                            tokens.status_warn,
                                            tokens.border_subtle,
                                        )
                                        .small(),
                                    );
                                } else if status == MessageStatus::Stopped {
                                    ui.add(
                                        fastframe_ui::Tag::custom(
                                            "Stopped",
                                            tokens.bg_elevated,
                                            tokens.status_warn,
                                            tokens.border_subtle,
                                        )
                                        .small(),
                                    );
                                }
                            });
                        }

                        // Collapsible reasoning disclosure powered by fastframe-ui Disclosure
                        if let Some(ref reasoning_text) = reasoning
                            && !reasoning_text.is_empty()
                        {
                            ui.add_space(6.0);
                            let mut expanded = state.active_chat.messages[idx].reasoning_expanded;
                            Disclosure::new("Reasoning")
                                .id_salt(("kestrel_reasoning_disclosure", msg_id.as_str()))
                                .open(&mut expanded)
                                .gap(6.0)
                                .show_with_header(
                                    ui,
                                    |ui, open| {
                                        let chevron = if *open {
                                            Icon::ChevronDown
                                        } else {
                                            Icon::ChevronRight
                                        };
                                        let toggle_btn = ui.add(
                                            Button::new((
                                                icon_atom(chevron, 12.0, tokens.text_secondary),
                                                RichText::new("Reasoning")
                                                    .small()
                                                    .color(tokens.text_secondary),
                                            ))
                                            .fill(tokens.bg_elevated)
                                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                                            .corner_radius(CornerRadius::same(8)),
                                        );
                                        let toggle_label =
                                            format!("Toggle reasoning for message {msg_id}");
                                        if toggle_btn.has_focus() {
                                            draw_focus_ring(ui, toggle_btn.rect, 8, tokens);
                                        }
                                        let is_open = *open;
                                        toggle_btn.widget_info(|| {
                                            WidgetInfo::selected(
                                                Role::Button,
                                                true,
                                                is_open,
                                                toggle_label.clone(),
                                            )
                                        });
                                        if toggle_btn.clicked() {
                                            *open = !*open;
                                        }
                                    },
                                    |ui| {
                                        Frame::NONE
                                            .fill(tokens.bg_sidebar)
                                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                                            .corner_radius(CornerRadius::same(10))
                                            .inner_margin(Margin::symmetric(12, 10))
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
                                    },
                                );
                            state.active_chat.messages[idx].reasoning_expanded = expanded;
                        }

                        ui.add_space(6.0);

                        let linked_task = conv_id.as_ref().and_then(|cid| {
                            // Always anchor any currently active agent task to the bottom leaf
                            // message so live progress stays visible across multi-round tool loops.
                            let active_for_conv = state
                                .agent_task_order
                                .iter()
                                .rev()
                                .filter_map(|tid| state.agent_tasks.get(tid))
                                .find(|task| {
                                    task.session_id.as_ref() == Some(cid) && task.state.is_active()
                                })
                                .cloned();
                            if is_leaf && active_for_conv.is_some() {
                                return active_for_conv;
                            }
                            let active_id = active_for_conv.as_ref().map(|t| &t.task_id);
                            state
                                .agent_task_order
                                .iter()
                                .rev()
                                .filter_map(|tid| state.agent_tasks.get(tid))
                                .find(|task| {
                                    task.session_id.as_ref() == Some(cid)
                                        && active_id != Some(&task.task_id)
                                        && (task.message_id.as_ref() == Some(&msg_id)
                                            || (is_leaf && task.message_id.is_none()))
                                })
                                .cloned()
                        });
                        let has_rendered_activity_card = if let Some(ref task) = linked_task
                            && (task.state.is_active()
                                || !task.steps.is_empty()
                                || !task.tools.is_empty()
                                || !task.partial_results.is_empty()
                                || !task.artifacts.is_empty()
                                || task.error_message.is_some()
                                || task.interrupted_by_restart)
                        {
                            let mut raw_args = std::collections::HashMap::new();
                            if is_advanced
                                && let Some(calls) = msg_metadata
                                    .get("tool_calls")
                                    .and_then(|v| v.as_array())
                            {
                                for call in calls {
                                    if let Some(id) = call.get("id").and_then(|v| v.as_str())
                                        && let Some(val) = call
                                            .get("function")
                                            .and_then(|f| f.get("arguments"))
                                            .or_else(|| call.get("arguments"))
                                    {
                                        let txt = match val.as_str() {
                                            Some(s) => s.to_owned(),
                                            None => val.to_string(),
                                        };
                                        if !txt.is_empty() {
                                            raw_args.insert(id.to_owned(), txt);
                                        }
                                    }
                                }
                            }
                            let group = project_task_group(task, &raw_args, vis_mode);
                            let expanded = state.expanded_activity_tasks.contains(&task.task_id);
                            render_tool_activity_group(
                                ui,
                                &group,
                                expanded,
                                vis_mode,
                                tokens,
                                font_scale,
                                false,
                                &mut activity_actions,
                            );
                            // Non-collapsed read-only ApprovalRequest status card outside collapse box.
                            for approval in task.approvals.iter().filter(|a| !a.resolved) {
                                ui.add_space(6.0);
                                let card = ApprovalRequestView {
                                    approval_id: approval.approval_id.clone(),
                                    title: approval.title.clone(),
                                    description: approval.description.clone(),
                                    tool_call_id: is_advanced
                                        .then(|| approval.tool_call_id.clone())
                                        .flatten(),
                                };
                                render_approval_status_card(ui, &card, vis_mode, tokens, font_scale);
                            }
                            if !content.is_empty() {
                                ui.add_space(10.0);
                            }
                            true
                        } else {
                            false
                        };

                        if is_editing_this {
                            render_inline_message_editor(
                                ui,
                                state,
                                &msg_id,
                                role,
                                &mut commit_edit,
                                &mut cancel_edit,
                            );
                        } else if !content.is_empty() {
                            let md_resp = md_cache.render_message(
                                ui, tokens, &msg_id, rev, &content, md_style,
                            );
                            if let Some(url) = md_resp.opened_url {
                                pending_cmds.push(AppCommand::OpenExternalUrl { url });
                            }
                        } else if !has_rendered_activity_card
                            && !conv_has_agent_task
                            && let Some(calls) = msg_metadata
                                .get("tool_calls")
                                .and_then(|v| v.as_array())
                                .filter(|arr| !arr.is_empty())
                        {
                            Frame::NONE
                                .fill(tokens.bg_elevated)
                                .stroke(Stroke::new(1.0, tokens.border_subtle))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    let any_active = calls.iter().any(|call| {
                                        let Some(call_id) = call.get("id").and_then(|v| v.as_str())
                                        else {
                                            return false;
                                        };
                                        conv_id
                                            .as_ref()
                                            .and_then(|cid| {
                                                state
                                                    .tool_activity
                                                    .get(&(cid.clone(), call_id.to_owned()))
                                            })
                                            .is_some_and(|act| {
                                                matches!(
                                                    act.phase,
                                                    ToolActivityPhase::Requested
                                                        | ToolActivityPhase::AwaitingApproval
                                                        | ToolActivityPhase::Running
                                                )
                                            })
                                    });
                                    let header_text = if any_active || status == MessageStatus::Streaming {
                                        "Working…"
                                    } else {
                                        "Tool activity"
                                    };
                                    ui.label(
                                        RichText::new(header_text)
                                            .small()
                                            .color(tokens.text_secondary),
                                    );
                                    for call in calls {
                                        let call_id = call.get("id").and_then(|v| v.as_str());
                                        let Some(call_id) = call_id else {
                                            continue;
                                        };
                                        let activity = conv_id.as_ref().and_then(|conv_id| {
                                            state
                                                .tool_activity
                                                .get(&(conv_id.clone(), call_id.to_owned()))
                                        });
                                        if let Some(activity) = activity {
                                            let status = match activity.phase {
                                                ToolActivityPhase::Requested => "Queued",
                                                ToolActivityPhase::AwaitingApproval => {
                                                    "Waiting for approval"
                                                }
                                                ToolActivityPhase::Running => "Running",
                                                ToolActivityPhase::Completed => "Completed",
                                                ToolActivityPhase::Denied => "Denied",
                                                ToolActivityPhase::Failed => "Failed",
                                            };
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(
                                                    RichText::new(user_facing_tool_summary(
                                                        &activity.action_summary,
                                                    ))
                                                    .small()
                                                    .color(tokens.text_primary),
                                                );
                                                ui.label(
                                                    RichText::new(status)
                                                        .small()
                                                        .color(tokens.text_secondary),
                                                );
                                            });
                                        } else {
                                            ui.label(
                                                RichText::new("Starting…")
                                                    .small()
                                                    .color(tokens.text_secondary),
                                            );
                                        }
                                    }
                                });
                        } else if !has_rendered_activity_card && status == MessageStatus::Streaming {
                            if let Some(loading_name) = state.active_loading_model_label() {
                                Frame::NONE
                                    .fill(tokens.bg_elevated)
                                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            let lbl_text = format!(
                                                "Loading {loading_name} into memory…"
                                            );
                                            let lbl = ui.label(
                                                RichText::new(&lbl_text)
                                                    .small()
                                                    .strong()
                                                    .color(tokens.text_primary),
                                            );
                                            lbl.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::Label,
                                                    true,
                                                    lbl_text.clone(),
                                                )
                                            });
                                        });
                                        ui.add_space(4.0);
                                        ui.add(
                                            egui::ProgressBar::new(0.35)
                                                .desired_width(220.0)
                                                .desired_height(6.0)
                                                .animate(true),
                                        );
                                    });
                            } else {
                                ui.label(
                                    RichText::new("Thinking…").small().color(tokens.text_muted),
                                );
                            }
                        }

                        // Structured MessageBlock resource references & cards (inline chips, artifacts, modified files).
                        if !is_editing_this {
                            let msg_snapshot = state.active_chat.messages[idx].message.clone();
                            render_message_resource_blocks(
                                ui,
                                &msg_snapshot,
                                &state.session_resources,
                                &state.staged_edits,
                                tokens,
                                font_scale,
                                &mut |cmd| pending_cmds.push(cmd),
                                &mut |edit_id| open_diff_edit_id = Some(edit_id),
                            );
                        }

                        // Plain-language inline error card (raw code/details hidden in Simple Mode).
                        if status == MessageStatus::Error {
                            ui.add_space(8.0);
                            let code_str = error_code.as_deref();
                            let msg_str = error_message
                                .as_deref()
                                .unwrap_or("Generation failed before completion.");
                            let err_view =
                                translate_execution_error(code_str, msg_str, false, vis_mode);
                            let copy_ctx = ui.ctx().clone();
                            let err_action = render_execution_error_card(
                                ui,
                                &err_view,
                                vis_mode,
                                tokens,
                                font_scale,
                                !is_streaming,
                            );
                            if err_action.retry {
                                request_regen = Some(msg_id.clone());
                            }
                            if err_action.copy_diagnostics {
                                let diag = format!(
                                    "message_id={msg_id}\nerror_code={}\nerror={msg_str}",
                                    code_str.unwrap_or("provider_error")
                                );
                                copy_ctx.copy_text(diag);
                            }
                        }

                        // Option A: fixed reserved 26px hover action strip (alpha = 0.0 outside hover/focus)
                        // ensuring strictly zero vertical layout shift.
                        if !is_editing_this {
                            ui.add_space(4.0);
                            let menu_id = egui::Id::unique(("kestrel_msg_more", msg_id.as_str()));
                            let prev_row_rect =
                                ui.ctx().data(|d| d.get_temp::<egui::Rect>(row_rect_id));
                            let menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id);
                            let hovered = prev_row_rect
                                .zip(ui.input(|i| i.pointer.hover_pos()))
                                .is_some_and(|(r, p)| r.contains(p));
                            let focus_state_id =
                                egui::Id::unique(("kestrel_msg_strip_focus", msg_id.as_str()));
                            let prev_focused = ui
                                .ctx()
                                .data(|d| d.get_temp::<bool>(focus_state_id))
                                .unwrap_or(false);
                            let revealed = hovered || prev_focused || menu_open || can_continue;

                            let mut any_strip_focused = false;
                            ui.allocate_ui_with_layout(
                                Vec2::new(ui.available_width(), 26.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_min_height(26.0);
                                    ui.set_opacity(if revealed { 1.0 } else { 0.0 });
                                    ui.spacing_mut().item_spacing.x = 6.0;

                                    let copy_btn = ghost_action_button(
                                        ui,
                                        "Copy",
                                        true,
                                        tokens,
                                        format!("Copy message {msg_id}"),
                                    );
                                    any_strip_focused |= copy_btn.has_focus();
                                    if copy_btn.clicked() {
                                        ui.ctx().copy_text(content.clone());
                                    }

                                    if !is_ephemeral {
                                        let edit_btn = ghost_action_button(
                                            ui,
                                            "Edit",
                                            !is_streaming,
                                            tokens,
                                            format!("Edit message {msg_id}"),
                                        );
                                        any_strip_focused |= edit_btn.has_focus();
                                        if edit_btn.clicked() {
                                            start_edit = Some((msg_id.clone(), content.clone()));
                                        }
                                    }

                                    if role == MessageRole::Assistant {
                                        let regen_btn = ghost_action_button(
                                            ui,
                                            "Regenerate",
                                            !is_streaming,
                                            tokens,
                                            format!("Regenerate message {msg_id}"),
                                        );
                                        any_strip_focused |= regen_btn.has_focus();
                                        if regen_btn.clicked() {
                                            request_regen = Some(msg_id.clone());
                                        }
                                    }

                                    if can_continue {
                                        let cont_btn = ui.add(
                                            Button::new(
                                                RichText::new("Continue")
                                                    .small()
                                                    .color(tokens.accent_text),
                                            )
                                            .fill(tokens.accent_primary)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(CornerRadius::same(8)),
                                        );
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

                                    if (!is_ephemeral && conv_id.is_some())
                                        || status == MessageStatus::Error
                                    {
                                        let more_btn = ui.add(
                                            Button::new(
                                                RichText::new("⋯")
                                                    .small()
                                                    .color(tokens.text_secondary),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(CornerRadius::same(6)),
                                        );
                                        more_btn.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                true,
                                                format!("More actions for message {msg_id}"),
                                            )
                                        });
                                        any_strip_focused |= more_btn.has_focus();
                                        egui::Popup::menu(&more_btn)
                                            .id(menu_id)
                                            .show(|ui| {
                                                if !is_ephemeral && let Some(ref cid) = conv_id {
                                                    if ui
                                                        .add_enabled(
                                                            !is_streaming,
                                                            Button::new("Fork").frame(false),
                                                        )
                                                        .clicked()
                                                    {
                                                        request_fork =
                                                            Some((cid.clone(), msg_id.clone()));
                                                        ui.close();
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !is_streaming,
                                                            Button::new("Save to memory")
                                                                .frame(false),
                                                        )
                                                        .clicked()
                                                    {
                                                        request_save_memory = Some((
                                                            cid.clone(),
                                                            msg_id.clone(),
                                                            content.clone(),
                                                        ));
                                                        ui.close();
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !is_streaming,
                                                            Button::new("Delete").frame(false),
                                                        )
                                                        .clicked()
                                                    {
                                                        request_delete =
                                                            Some((cid.clone(), msg_id.clone()));
                                                        ui.close();
                                                    }
                                                }
                                                if status == MessageStatus::Error
                                                    && ui
                                                        .add(
                                                            Button::new("Copy Diagnostics")
                                                                .frame(false),
                                                        )
                                                        .clicked()
                                                {
                                                    let diag = format!(
                                                        "message_id={msg_id}\nerror_code={}\nerror={}",
                                                        error_code.as_deref().unwrap_or("provider_error"),
                                                        error_message.as_deref().unwrap_or("")
                                                    );
                                                    ui.ctx().copy_text(diag);
                                                    ui.close();
                                                }
                                            });
                                    }

                                    if let Some(ref branch) = branch_info {
                                        ui.set_opacity(1.0);
                                        render_branch_switcher(
                                            ui,
                                            &msg_id,
                                            branch,
                                            !is_streaming,
                                            tokens,
                                            &mut request_branch_switch,
                                        );
                                    }
                                },
                            );
                            ui.ctx()
                                .data_mut(|d| d.insert_temp(focus_state_id, any_strip_focused));

                            // Inference metrics & developer trace strictly in Advanced Mode.
                            if is_advanced {
                                if let Some(u) = usage {
                                    let metrics = InferenceMetricsView {
                                        provider_id: None,
                                        model_id: model_label.clone().map(kestrel_core::domain::ModelId::new),
                                        prompt_tokens: u.prompt_tokens,
                                        completion_tokens: u.completion_tokens,
                                        tokens_per_second: u.tokens_per_second,
                                        total_duration_ms: None,
                                        ttft_ms: None,
                                        context_utilization: None,
                                    };
                                    render_inference_metrics_panel(ui, &metrics, tokens);
                                }
                                if let Some(ref task) = linked_task {
                                    let trace = DeveloperTraceView {
                                        task_id: task.task_id.clone(),
                                        last_sequence: task.last_sequence,
                                        timeline_event_count: task.timeline_event_count,
                                        status_source: task.status_source,
                                        raw_error_code: error_code.clone(),
                                        recovery_attempts: None,
                                    };
                                    render_developer_trace_panel(ui, &trace, tokens);
                                }
                            }
                        }
                    });
                ui.ctx()
                    .data_mut(|d| d.insert_temp(row_rect_id, row_resp.response.rect));
                ui.add_space(18.0);
                });
                let y1 = ui.cursor().top();
                md_cache
                    .virtual_list
                    .record_measured(msg_id, plan.sig(idx), y1 - y0);
            }

            let bottom_spacer = plan.bottom_spacer(last_idx);
            if bottom_spacer > 0.0 {
                ui.add_space(bottom_spacer);
            }
            if let Some(ref cid) = conv_id
                && let Some(active_plan) = state.execution_plans.get(cid).cloned()
            {
                ui.add_space(4.0);
                render_execution_plan_card(
                    ui,
                    &active_plan,
                    state,
                    tokens,
                    font_scale,
                    &mut |cmd| pending_cmds.push(cmd),
                );
                ui.add_space(12.0);
            }
            md_cache
                .virtual_list
                .record_frame_counts(rendered_count, msg_count);
        });
        ui.add_space(10.0);
        if scroll_to_bottom_now {
            ui.scroll_to_rect_animation(
                egui::Rect::from_min_size(ui.cursor().min, Vec2::splat(1.0)),
                Some(Align::BOTTOM),
                egui::style::ScrollAnimation::none(),
            );
        }
    });

    // Detect upward wheel scroll OR manual user drag/key upward to detach sticky auto-scroll.
    // Gated on user input so virtual height re-estimates above the viewport never falsely detach.
    let max_offset_y = (scroll_output.content_size.y - scroll_output.inner_rect.height()).max(0.0);
    let scroll_offset_y = scroll_output.state.clamped_offset().y;
    let prev_offset_key = Id::unique(("kestrel_chat_prev_scroll_y", conv_scroll_id));
    let prev_offset_y = ui.ctx().data(|d| d.get_temp::<f32>(prev_offset_key));
    ui.ctx()
        .data_mut(|d| d.insert_temp(prev_offset_key, scroll_offset_y));

    if !scroll_to_bottom_now {
        let pointer_in_chat = ui.input(|i| {
            i.pointer
                .interact_pos()
                .or(i.pointer.hover_pos())
                .is_none_or(|p| scroll_output.inner_rect.contains(p))
        });
        let chat_wheel_up = wheel_scrolled_up && pointer_in_chat;
        let dragged_up =
            user_scroll_input && prev_offset_y.is_some_and(|prev| prev - scroll_offset_y > 1.5);
        if (chat_wheel_up || dragged_up) && scroll_offset_y + 8.0 < max_offset_y {
            let was_sticky = state.active_chat.sticky_scroll;
            state.active_chat.sticky_scroll = false;
            state.active_chat.jump_to_bottom_visible = true;
            if was_sticky {
                // Ensure the newly revealed viewport slice paints immediately on single-step jumps.
                ui.ctx().request_repaint();
            }
        } else if !state.active_chat.sticky_scroll
            && max_offset_y > 0.0
            && scroll_offset_y + 4.0 >= max_offset_y
        {
            state.active_chat.sticky_scroll = true;
            state.active_chat.jump_to_bottom_visible = false;
        }
    }

    if let Some(edit) = start_edit {
        state.active_chat.editing_message = Some(edit);
        state.active_chat.focus_edit_requested = true;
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
    if let Some((cid, mid)) = request_fork {
        state.fork_from_message(cid, mid, &mut pending_cmds);
    }
    if let Some((cid, mid, text)) = request_save_memory {
        let pid = state.active_project().map(|p| p.id.clone());
        pending_cmds.push(AppCommand::SaveMessageToMemory {
            project_id: pid,
            conversation_id: Some(cid.clone()),
            title: String::new(),
            content: text,
            source_ref: format!("conv:{cid}:msg:{mid}"),
        });
        state.memory_status_notice = Some("Saved message to memory.".to_owned());
    }
    if let Some((cid, mid)) = request_delete {
        state.request_delete_message(cid, mid);
    }
    if let Some(target_id) = request_branch_switch {
        state.request_switch_branch(target_id, &mut pending_cmds);
    }
    if let Some(tid) = activity_actions.toggle_expand
        && !state.expanded_activity_tasks.remove(&tid)
    {
        state.expanded_activity_tasks.insert(tid);
    }
    if let Some(tid) = activity_actions.cancel_task
        && let Some(task) = state.agent_tasks.get(&tid)
    {
        if let Some(ref cid) = task.session_id {
            pending_cmds.push(AppCommand::CancelGeneration {
                conversation_id: cid.clone(),
            });
        } else {
            pending_cmds.push(AppCommand::CancelBackgroundJob {
                job_id: kestrel_core::domain::BackgroundJobId::new(tid.as_str()),
            });
        }
    }
    if activity_actions.open_staged_diffs {
        state.open_workspace_diff(None);
    }
    if let Some(edit_id) = open_diff_edit_id {
        state.open_workspace_diff(Some(edit_id));
    }
    for cmd in pending_cmds {
        on_command(cmd);
    }
}

fn render_branch_switcher(
    ui: &mut Ui,
    msg_id: &MessageId,
    branch: &kestrel_core::domain::MessageBranchInfo,
    enabled: bool,
    tokens: &ThemeTokens,
    out_target: &mut Option<MessageId>,
) {
    let total = branch.sibling_ids.len();
    if total <= 1 {
        return;
    }
    let idx = branch.active_index.min(total - 1);
    let can_prev = enabled && idx > 0;
    let can_next = enabled && idx + 1 < total;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let prev_btn = ui
            .add_enabled(
                can_prev,
                Button::new(icon_atom(
                    Icon::ChevronLeft,
                    12.0,
                    if can_prev {
                        tokens.text_secondary
                    } else {
                        tokens.border_subtle
                    },
                ))
                .frame(false)
                .min_size(Vec2::splat(20.0)),
            )
            .on_hover_text("Previous version");
        if prev_btn.has_focus() {
            draw_focus_ring(ui, prev_btn.rect, 5, tokens);
        }
        prev_btn.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                can_prev,
                format!("Previous version for message {msg_id}"),
            )
        });
        if prev_btn.clicked() && idx > 0 {
            *out_target = Some(branch.sibling_ids[idx - 1].clone());
        }

        let counter_text = format!("{} / {}", idx + 1, total);
        let counter_lbl = ui.label(
            RichText::new(counter_text.clone())
                .small()
                .color(tokens.text_muted),
        );
        counter_lbl.widget_info(|| {
            WidgetInfo::labeled(
                Role::Label,
                true,
                format!("Version {counter_text} for message {msg_id}"),
            )
        });

        let next_btn = ui
            .add_enabled(
                can_next,
                Button::new(icon_atom(
                    Icon::ChevronRight,
                    12.0,
                    if can_next {
                        tokens.text_secondary
                    } else {
                        tokens.border_subtle
                    },
                ))
                .frame(false)
                .min_size(Vec2::splat(20.0)),
            )
            .on_hover_text("Next version");
        if next_btn.has_focus() {
            draw_focus_ring(ui, next_btn.rect, 5, tokens);
        }
        next_btn.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                can_next,
                format!("Next version for message {msg_id}"),
            )
        });
        if next_btn.clicked() && idx + 1 < total {
            *out_target = Some(branch.sibling_ids[idx + 1].clone());
        }
    });
}

fn draw_focus_ring(ui: &Ui, rect: egui::Rect, radius: u8, tokens: &ThemeTokens) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(2.0, tokens.focus_ring),
        egui::StrokeKind::Outside,
    );
}

fn ghost_action_button(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    tokens: &ThemeTokens,
    access_label: String,
) -> egui::Response {
    let color = if enabled {
        tokens.text_muted
    } else {
        tokens.border_subtle
    };
    let resp = ui
        .add_enabled(
            enabled,
            Button::new(RichText::new(label).small().color(color)).frame(false),
        )
        .on_disabled_hover_text("Unavailable while generation is in progress");
    if resp.has_focus() {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(4),
            Stroke::new(2.0, tokens.focus_ring),
            egui::StrokeKind::Outside,
        );
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, access_label.clone()));
    resp
}

fn render_inline_message_editor(
    ui: &mut Ui,
    state: &mut UiViewState,
    msg_id: &MessageId,
    role: MessageRole,
    commit_edit: &mut bool,
    cancel_edit: &mut bool,
) {
    let mut can_save = false;
    if let Some((_, ref mut draft)) = state.active_chat.editing_message {
        let edit = ui.add(
            TextEdit::multiline(draft)
                .id_salt("inline_message_editor")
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
        if state.active_chat.focus_edit_requested {
            edit.request_focus();
            state.active_chat.focus_edit_requested = false;
        }
        can_save = !draft.trim().is_empty();
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let cancel_btn = ui.add(fastframe_ui::Button::new("Cancel").small());
        cancel_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Cancel message edit"));
        if cancel_btn.clicked() {
            *cancel_edit = true;
        }
        let save_text = if role == MessageRole::User {
            "Save & Re-run"
        } else {
            "Save Edit"
        };
        let save_btn = ui
            .add_enabled(can_save, Button::new(save_text).small())
            .on_disabled_hover_text("Message cannot be empty");
        save_btn.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                can_save,
                format!("Save edit for message {msg_id}"),
            )
        });
        if save_btn.clicked() {
            *commit_edit = true;
        }
    });
}

fn render_floating_composer(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    ime_composing: &mut bool,
    ime_active_this_frame: bool,
    is_empty_home: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let is_streaming = state.active_conversation_streaming() || state.is_streaming();
    let has_model = state.selected_model.is_some();
    let supports_vision = state.active_model_supports_vision();
    let has_staged_attachments = !state.active_chat.staged_images.is_empty();
    let has_staged_raster_images = state.active_chat.staged_images.iter().any(|i| i.is_image);
    let can_send = has_model
        && !is_streaming
        && (!state.active_chat.composer_text.trim().is_empty() || has_staged_attachments)
        && (!has_staged_raster_images || supports_vision);
    let dragging_files = ui.input(|i| !i.raw.hovered_files.is_empty());

    let prompt_id = ui.make_persistent_id("kestrel_chat_composer_input");
    let composer_focused = ui.memory(|m| m.has_focus(prompt_id));
    let composer_stroke = if dragging_files && !state.active_chat.ephemeral {
        Stroke::new(2.0, tokens.accent_primary)
    } else if composer_focused {
        Stroke::new(2.0, tokens.border_focus)
    } else {
        Stroke::new(1.0, tokens.border_subtle)
    };
    let composer_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(composer_stroke)
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::symmetric(16, 12));

    // M13: Non-blocking Ask-mode memory candidate card & AutoWithBadge chip.
    // Strictly hidden in TemporaryChat (zero memory read/write isolation).
    if !state.active_chat.ephemeral {
        let active_pid = state.active_project().map(|p| p.id.clone());
        if let Some(cand) = state
            .pending_memory_candidates
            .iter()
            .find(|c| c.project_id == active_pid)
            .cloned()
        {
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.accent_primary.gamma_multiply(0.55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let prompt_label =
                            if cand.origin == kestrel_core::memory::MemoryOrigin::Inferred {
                                format!(
                                    "Recurring preference detected: {} — save as preference?",
                                    cand.title
                                )
                            } else if cand.evidence_ref.is_some() {
                                format!("Save verified memory? {}", cand.title)
                            } else {
                                format!("Save preference to memory? {}", cand.title)
                            };
                        ui.label(
                            RichText::new(prompt_label)
                                .size(12.0)
                                .color(tokens.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                on_command(AppCommand::DismissMemoryCandidate {
                                    candidate_id: cand.id.clone(),
                                });
                            }
                            if ui.button("Save").clicked() {
                                on_command(AppCommand::ApproveMemoryCandidate {
                                    candidate_id: cand.id.clone(),
                                    active_project_id: active_pid.clone(),
                                });
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        } else if let Some(saved) = state.last_auto_saved_memory.clone() {
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Saved to memory: {}", saved.title))
                                .size(12.0)
                                .color(tokens.text_secondary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                state.last_auto_saved_memory = None;
                            }
                            if ui.button("Undo").clicked() {
                                state.last_auto_saved_memory = None;
                                on_command(AppCommand::DeleteMemory { id: saved.id });
                            }
                            if ui.button("Inspect").clicked() {
                                state.last_auto_saved_memory = None;
                                state.open_memory();
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }
    }

    let pending_diff_count = state.pending_staged_edit_count();
    if pending_diff_count > 0 && !is_empty_home {
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add(Icon::FileText.image(tokens.status_warn, 14.0));
                    let summary_txt = if pending_diff_count == 1 {
                        "1 staged change ready for review".to_owned()
                    } else {
                        format!("{pending_diff_count} staged changes ready for review")
                    };
                    ui.label(
                        RichText::new(summary_txt)
                            .small()
                            .color(tokens.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let review_btn = ui.add(
                            Button::new(
                                RichText::new("Review in Workspace")
                                    .small()
                                    .strong()
                                    .color(tokens.accent_primary),
                            )
                            .fill(ThemeTokens::surface_selected(dark_mode))
                            .stroke(Stroke::new(1.0, tokens.accent_primary))
                            .corner_radius(CornerRadius::same(8)),
                        );
                        review_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                "Review staged changes in Agent Workspace",
                            )
                        });
                        if review_btn.clicked() {
                            state.open_workspace_diff(None);
                        }
                    });
                });
            });
        ui.add_space(6.0);
    }

    composer_frame.show(ui, |ui| {
        if !state.active_chat.staged_images.is_empty() {
            let mut remove_idx: Option<usize> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                for (idx, item) in state.active_chat.staged_images.iter().enumerate() {
                    let mut att = Attachment::new(&item.filename)
                        .size(Size::Small)
                        .removable(true)
                        .id_salt(("staged_att", idx, item.filename.as_str()));
                    if let Some(sz) = item.size_bytes {
                        att = att.bytes(sz);
                    }
                    let resp = att.show(ui);
                    if resp.remove_clicked {
                        remove_idx = Some(idx);
                    }
                }
            });
            if let Some(idx) = remove_idx {
                state.remove_staged_image(idx);
            }
            ui.add_space(8.0);
        }
        // Ctrl+V / Cmd+V in the chat composer checks OS clipboard off-thread for screenshots
        // or copied file URIs (`text/uri-list`) while allowing normal plain-text paste untouched.
        let paste_hotkey = composer_focused
            && has_model
            && !is_streaming
            && !state.active_chat.ephemeral
            && ui.input(|i| {
                i.events.iter().any(|ev| {
                    matches!(
                        ev,
                        egui::Event::Key {
                            key: Key::V,
                            pressed: true,
                            modifiers,
                            ..
                        } if modifiers.command && !modifiers.shift && !modifiers.alt
                    )
                })
            });
        if paste_hotkey {
            on_command(AppCommand::PasteClipboardAttachments {
                allow_images: supports_vision,
            });
        }
        // ArrowUp on an empty focused composer recalls the last submitted prompt.
        if composer_focused
            && state.active_chat.composer_text.is_empty()
            && !ime_active_this_frame
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp))
        {
            let _ = state.recall_previous_prompt();
        }

        let plain_enter_consumed = composer_focused
            && (can_send || ime_active_this_frame)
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
        let enter_should_send = plain_enter_consumed && !ime_active_this_frame && can_send;

        let hint = if state.active_chat.ephemeral {
            "Ask Kestrel in Temporary Chat… (not saved to disk)"
        } else {
            "Ask Kestrel… (Enter sends, Shift+Enter inserts newline)"
        };
        let composer_output = TextEdit::multiline(&mut state.active_chat.composer_text)
            .id(prompt_id)
            .frame(Frame::NONE)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .hint_text(hint)
            .show(ui);
        let composer_resp = composer_output.response;
        composer_resp.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Prompt input"));
        let completion_cursor = composer_output
            .cursor_range
            .filter(|range| range.is_empty())
            .map(|range| range.primary.index.into())
            .or_else(|| {
                egui::text_edit::TextEditState::load(ui.ctx(), prompt_id)
                    .and_then(|edit_state| edit_state.cursor.char_range())
                    .filter(|range| range.is_empty())
                    .map(|range| range.primary.index.into())
            })
            .unwrap_or_else(|| state.active_chat.composer_text.chars().count());
        let slash_suggestions = kestrel_core::slash_commands::slash_command_suggestions(
            &state.active_chat.composer_text,
        );
        if !slash_suggestions.is_empty() {
            let mut picked_trigger: Option<String> = None;
            if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Tab)) {
                picked_trigger = slash_suggestions
                    .first()
                    .map(|spec| spec.trigger.to_owned());
            }
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for spec in &slash_suggestions {
                        let row = ui.add(
                            Button::new((
                                RichText::new(spec.trigger)
                                    .monospace()
                                    .strong()
                                    .color(tokens.text_primary),
                                RichText::new(spec.description)
                                    .small()
                                    .color(tokens.text_muted),
                            ))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(ui.available_width(), 24.0)),
                        );
                        if row.clicked() {
                            picked_trigger = Some(spec.trigger.to_owned());
                        }
                    }
                });
            if let Some(trigger) = picked_trigger {
                state.active_chat.composer_text = format!("{trigger} ");
            }
        }
        let completion = skill_mention_at_cursor(
            &state.active_chat.composer_text,
            completion_cursor,
        );
        let suggestions: Vec<_> = if let Some(mention) = completion.as_ref() {
            state
                .skills
                .iter()
                .filter(|skill| {
                    skill.enabled
                        && (state.settings.advanced_mode
                            || !kestrel_core::builtin_skills::is_builtin_skill(skill))
                        && match &skill.scope {
                            kestrel_core::domain::SkillScope::Global => true,
                            kestrel_core::domain::SkillScope::Project(project_id) => {
                                state.active_project_id.as_ref() == Some(project_id)
                            }
                        }
                        && skill.slug.starts_with(&mention.query)
                })
                .take(50)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut picked_skill: Option<String> = None;
        if !suggestions.is_empty()
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Tab))
        {
            picked_skill = suggestions.first().map(|skill| skill.slug.clone());
        }
        if !suggestions.is_empty() {
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(8, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(if completion.as_ref().is_some_and(|m| m.trigger == '$') {
                                "Add a skill ($)"
                            } else {
                                "Add a skill (tip: $slug also works)"
                            })
                            .small()
                            .strong()
                            .color(tokens.text_secondary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} available · Tab to insert",
                                    suggestions.len()
                                ))
                                .small()
                                .color(tokens.text_muted),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    let desired_list_h = (suggestions.len() as f32 * 64.0).clamp(64.0, 240.0);
                    egui::ScrollArea::vertical()
                        .id_salt("kestrel_skill_picker_scroll")
                        .min_scrolled_height(desired_list_h)
                        .max_height(240.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let total = suggestions.len();
                            for (skill_idx, skill) in suggestions.iter().enumerate() {
                                let short_desc = truncate_skill_desc(&skill.description, 128);
                                let row_resp = Frame::NONE
                                    .fill(tokens.bg_canvas)
                                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new(format!("@{}", skill.slug))
                                                .font(egui::FontId::new(
                                                    12.8 * state.settings.font_scale.clamp(0.85, 1.60),
                                                    egui::FontFamily::Monospace,
                                                ))
                                                .strong()
                                                .color(tokens.text_primary),
                                        );
                                        if !short_desc.is_empty() {
                                            ui.add_space(2.0);
                                            ui.add(
                                                Label::new(
                                                    RichText::new(&short_desc)
                                                        .small()
                                                        .color(tokens.text_secondary),
                                                )
                                                .wrap(),
                                            );
                                        }
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if row_resp.hovered() {
                                    ui.painter().rect_stroke(
                                        row_resp.rect,
                                        CornerRadius::same(8),
                                        Stroke::new(1.0, tokens.border_control),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                row_resp.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Use skill @{}", skill.slug),
                                    )
                                });
                                if row_resp.clicked() {
                                    picked_skill = Some(skill.slug.clone());
                                }
                                if skill_idx + 1 < total {
                                    ui.add_space(6.0);
                                }
                            }
                        });
                });
        }
        if let (Some(mention), Some(slug)) = (completion, picked_skill) {
            let text = &mut state.active_chat.composer_text;
            let mut replacement = format!("{}{slug}", mention.trigger);
            if !text[mention.range.end..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace)
            {
                replacement.push(' ');
            }
            text.replace_range(mention.range, &replacement);
        }
        if composer_resp.lost_focus() {
            *ime_composing = false;
        }
        if state.active_chat.focus_composer_requested {
            composer_resp.request_focus();
            state.active_chat.focus_composer_requested = false;
        }

        ui.add_space(8.0);

        // Progressive Socratic hint chips when `Learn` harness is active (clean English matching UI).
        if state.active_harness() == kestrel_core::harness::HarnessId::Learn {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (label, prompt) in [
                    (
                        "Give me a hint",
                        "Give me only a gentle hint (L1 Nudge), without giving away the full answer.",
                    ),
                    (
                        "Explain the concept",
                        "Explain the underlying concept using only my study sources with inline citations like [src-01].",
                    ),
                    (
                        "Check my answer",
                        "Check my answer against the study sources and point out what is right or missing.",
                    ),
                ] {
                    let chip = ui.add(
                        Button::new(RichText::new(label).small().color(tokens.text_secondary))
                            .fill(tokens.bg_input)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(12)),
                    );
                    if chip.clicked() {
                        state.active_chat.composer_text = prompt.to_owned();
                    }
                }
                let open_learn = ui.add(
                    Button::new(
                        RichText::new("Study Notebook")
                            .small()
                            .color(tokens.accent_primary),
                    )
                    .fill(ThemeTokens::tint(tokens.accent_primary, 32))
                    .stroke(Stroke::new(
                        1.0,
                        ThemeTokens::tint(tokens.accent_primary, 128),
                    ))
                    .corner_radius(CornerRadius::same(12)),
                );
                if open_learn.clicked() {
                    state.open_learn();
                    on_command(AppCommand::LoadLearnNotebooks);
                }
            });
            ui.add_space(6.0);
        }

        // Reference-inspired integrated bottom action row: Attach files on left + Send/Stop on right.
        let mut submit_now = enter_should_send;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;

            let can_attach = has_model && !is_streaming && !state.active_chat.ephemeral;
            let attach_hover = if supports_vision {
                "Attach photos, PDFs, or documents (choose one or more files, or drag & drop)"
            } else {
                "Attach PDFs or documents (choose one or more files, or drag & drop; pick a vision model for photos)"
            };
            let attach_disabled_reason = if !has_model {
                "Select a model first"
            } else if is_streaming {
                "Stop active generation before attaching files"
            } else {
                "Temporary Chat does not read files from disk; switch to a regular chat to attach files"
            };
            let attach_btn = ui
                .add_enabled(
                    can_attach,
                    Button::new(icon_atom(
                        Icon::Paperclip,
                        15.0,
                        if can_attach {
                            tokens.text_secondary
                        } else {
                            tokens.text_muted
                        },
                    ))
                    .fill(tokens.bg_input)
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(14))
                    .min_size(Vec2::splat(28.0)),
                )
                .on_hover_text(attach_hover)
                .on_disabled_hover_text(attach_disabled_reason);
            if attach_btn.has_focus() {
                ui.painter().rect_stroke(
                    attach_btn.rect,
                    CornerRadius::same(14),
                    Stroke::new(2.0, tokens.focus_ring),
                    egui::StrokeKind::Outside,
                );
            }
            attach_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, can_attach, "Attach files")
            });
            if attach_btn.clicked() {
                on_command(AppCommand::OpenAttachmentPicker {
                    allow_images: supports_vision,
                });
            }

            // Native Web Search toggle pill (gates web__search & web__fetch_page tools).
            let web_enabled = state.settings.web_search_enabled;
            let active_tint = ThemeTokens::tint(tokens.accent_primary, 32);
            let active_border = ThemeTokens::tint(tokens.accent_primary, 128);
            let web_fg = if web_enabled {
                tokens.accent_primary
            } else {
                tokens.text_secondary
            };
            let web_btn = ui
                .add(
                    Button::new(icon_atom(Icon::Globe, 15.0, web_fg))
                        .fill(if web_enabled {
                            active_tint
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(if web_enabled {
                            Stroke::new(1.0, active_border)
                        } else {
                            Stroke::NONE
                        })
                        .corner_radius(CornerRadius::same(14))
                        .min_size(Vec2::splat(28.0)),
                )
                .on_hover_text(if web_enabled {
                    "Web search enabled — model can search the web and fetch pages"
                } else {
                    "Search the web — enable internet search tools for chat"
                });
            if web_btn.has_focus() {
                ui.painter().rect_stroke(
                    web_btn.rect,
                    CornerRadius::same(14),
                    Stroke::new(2.0, tokens.focus_ring),
                    egui::StrokeKind::Outside,
                );
            }
            web_btn.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, web_enabled, "Web search"));
            if web_btn.clicked() {
                state.settings.web_search_enabled = !web_enabled;
                on_command(AppCommand::UpdateSettings(state.settings.clone()));
            }

            // Plan Mode toggle pill (moved from Agent workspace sidebar into the composer bar).
            let persisted_cid = state
                .active_chat
                .conversation
                .as_ref()
                .filter(|_| !state.active_chat.ephemeral)
                .map(|c| c.id.clone());
            let can_plan = !state.active_chat.ephemeral;
            let plan_enabled = if persisted_cid.is_some() {
                state.active_goal_contract().is_some_and(|g| g.plan_mode)
            } else {
                state.active_chat.pending_plan_mode
            };
            let plan_fg = if !can_plan {
                tokens.text_muted
            } else if plan_enabled {
                tokens.accent_primary
            } else {
                tokens.text_secondary
            };
            let plan_btn = ui
                .add_enabled(
                    can_plan,
                    Button::new(icon_atom(Icon::Lightbulb, 15.0, plan_fg))
                        .fill(if plan_enabled && can_plan {
                            active_tint
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(if plan_enabled && can_plan {
                            Stroke::new(1.0, active_border)
                        } else {
                            Stroke::NONE
                        })
                        .corner_radius(CornerRadius::same(14))
                        .min_size(Vec2::splat(28.0)),
                )
                .on_hover_text(if plan_enabled {
                    "Plan mode enabled — agent proposes a plan for approval before edits"
                } else {
                    "Plan mode — require plan approval before edits"
                })
                .on_disabled_hover_text("Plan mode is unavailable in Temporary Chat");
            if plan_btn.has_focus() {
                ui.painter().rect_stroke(
                    plan_btn.rect,
                    CornerRadius::same(14),
                    Stroke::new(2.0, tokens.focus_ring),
                    egui::StrokeKind::Outside,
                );
            }
            plan_btn.widget_info(|| {
                WidgetInfo::selected(Role::CheckBox, can_plan, plan_enabled, "Plan mode")
            });
            if plan_btn.clicked() {
                let next_enabled = !plan_enabled;
                if let Some(cid) = persisted_cid {
                    on_command(AppCommand::SetGoalPlanMode {
                        conversation_id: cid,
                        enabled: next_enabled,
                    });
                } else {
                    state.active_chat.pending_plan_mode = next_enabled;
                    on_command(AppCommand::SetPendingPlanMode {
                        enabled: next_enabled,
                    });
                }
            }

            // Task 97210: Primary chat composer stays free of manual Chat/Code/Work/Learn mode toggles.
            // Specialized harnesses route automatically in `kestrel-core`; show only a subtle
            // non-interactive status pill when engaged, and keep manual override inside Advanced Mode.
            if let Some(ref cid) = state.active_chat.conversation.as_ref().map(|c| c.id.clone())
                && !state.active_chat.ephemeral
            {
                let active_harness = state.active_harness();
                let is_explicit = state.is_active_harness_explicit();
                if state.settings.advanced_mode {
                    let h_label = if is_explicit {
                        active_harness.label().to_owned()
                    } else {
                        format!("Auto ({})", active_harness.label())
                    };
                    let h_icon = match active_harness {
                        kestrel_core::harness::HarnessId::Chat => Icon::MessageSquare,
                        kestrel_core::harness::HarnessId::Code => Icon::Code,
                        kestrel_core::harness::HarnessId::Work => Icon::FileText,
                        kestrel_core::harness::HarnessId::Research => Icon::Search,
                        kestrel_core::harness::HarnessId::Learn => Icon::BookOpen,
                    };
                    let h_fg = if active_harness != kestrel_core::harness::HarnessId::Chat {
                        tokens.accent_primary
                    } else {
                        tokens.text_secondary
                    };
                    let h_btn = ui
                        .add(
                            Button::new(icon_atom(h_icon, 15.0, h_fg))
                                .fill(if active_harness != kestrel_core::harness::HarnessId::Chat {
                                    active_tint
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(if active_harness != kestrel_core::harness::HarnessId::Chat {
                                    Stroke::new(1.0, active_border)
                                } else {
                                    Stroke::NONE
                                })
                                .corner_radius(CornerRadius::same(14))
                                .min_size(Vec2::splat(28.0)),
                        )
                        .on_hover_text(format!(
                            "Harness override (Advanced Mode): {h_label}"
                        ));
                    if h_btn.has_focus() {
                        ui.painter().rect_stroke(
                            h_btn.rect,
                            CornerRadius::same(14),
                            Stroke::new(2.0, tokens.focus_ring),
                            egui::StrokeKind::Outside,
                        );
                    }
                    h_btn.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::ComboBox,
                            true,
                            format!("Execution harness: {}", active_harness.label()),
                        )
                    });
                    let mut picked_harness: Option<Option<kestrel_core::harness::HarnessId>> = None;
                    egui::Popup::menu(&h_btn).show(|ui| {
                        ui.set_min_width(210.0);
                        let auto_item =
                            ui.selectable_label(!is_explicit, "Auto (route deterministically)");
                        if auto_item.clicked() {
                            picked_harness = Some(None);
                            ui.close();
                        }
                        ui.separator();
                        for h in kestrel_core::harness::HarnessId::all() {
                            let profile = kestrel_core::harness::HarnessProfile::for_id(*h);
                            let selected = is_explicit && active_harness == *h;
                            let item = ui
                                .selectable_label(selected, profile.label)
                                .on_hover_text(profile.short_description);
                            if item.clicked() {
                                picked_harness = Some(Some(*h));
                                ui.close();
                            }
                        }
                    });
                    if let Some(choice) = picked_harness {
                        if let Some(h) = choice {
                            state.active_harnesses.insert(cid.clone(), h);
                            state.harness_explicit.insert(cid.clone(), true);
                            if h == kestrel_core::harness::HarnessId::Learn {
                                state.open_learn();
                                on_command(AppCommand::LoadLearnNotebooks);
                            }
                        } else {
                            state.harness_explicit.insert(cid.clone(), false);
                        }
                        on_command(AppCommand::SetHarnessMode {
                            conversation_id: cid.clone(),
                            harness: choice,
                        });
                    }
                } else if let Some(status_text) = match active_harness {
                    kestrel_core::harness::HarnessId::Chat => None,
                    kestrel_core::harness::HarnessId::Code => Some("Analisando código"),
                    kestrel_core::harness::HarnessId::Work => Some("Analisando documento"),
                    kestrel_core::harness::HarnessId::Research => Some("Pesquisando fontes"),
                    kestrel_core::harness::HarnessId::Learn => Some("Modo Socrático"),
                } {
                    crate::components::status_badge(
                        ui,
                        status_text,
                        tokens.text_secondary,
                        tokens,
                    );
                }
            }

            // Unified Approval Mode selector pill + popover (A1: bottom composer toolbar).
            {
                let effective_mode = state.effective_approval_mode();
                let active_project_id = state.active_approval_project_id();
                let scope_label = active_project_id
                    .as_ref()
                    .and_then(|pid| {
                        state
                            .projects
                            .iter()
                            .find(|p| &p.id == pid)
                            .map(|p| format!("Project: {}", p.name))
                    })
                    .unwrap_or_else(|| "App default".to_owned());
                let (mode_icon, mode_fg, mode_fill, mode_stroke) = match effective_mode {
                    kestrel_core::domain::ToolApprovalMode::AskEveryAction => (
                        Icon::Sliders,
                        tokens.text_secondary,
                        Color32::TRANSPARENT,
                        Stroke::NONE,
                    ),
                    kestrel_core::domain::ToolApprovalMode::AutoApproveSafeReads => (
                        Icon::CircleCheck,
                        tokens.accent_primary,
                        active_tint,
                        Stroke::new(1.0, active_border),
                    ),
                    kestrel_core::domain::ToolApprovalMode::FullAccess => (
                        Icon::CircleAlert,
                        tokens.status_warn,
                        tokens.warn_tint(dark_mode),
                        Stroke::new(1.0, tokens.status_warn),
                    ),
                };
                let mode_btn = ui
                    .add(
                        Button::new(icon_atom(mode_icon, 15.0, mode_fg))
                            .fill(mode_fill)
                            .stroke(mode_stroke)
                            .corner_radius(CornerRadius::same(14))
                            .min_size(Vec2::splat(28.0)),
                    )
                    .on_hover_text(format!(
                        "{} ({scope_label}) — {}",
                        effective_mode.label(),
                        effective_mode.short_description()
                    ));
                if mode_btn.has_focus() {
                    ui.painter().rect_stroke(
                        mode_btn.rect,
                        CornerRadius::same(14),
                        Stroke::new(2.0, tokens.focus_ring),
                        egui::StrokeKind::Outside,
                    );
                }
                mode_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::ComboBox,
                        true,
                        format!("Approval mode: {}", effective_mode.label()),
                    )
                });
                let mut chosen_mode: Option<kestrel_core::domain::ToolApprovalMode> = None;
                let popup_anchor = egui::Rect::from_min_max(
                    egui::pos2(mode_btn.rect.left(), composer_resp.rect.top() - 12.0),
                    egui::pos2(mode_btn.rect.right(), mode_btn.rect.bottom()),
                );
                egui::Popup::menu(&mode_btn)
                    .anchor(egui::PopupAnchor::ParentRect(popup_anchor))
                    .align(egui::RectAlign::TOP_START)
                    .gap(8.0)
                    .show(|ui| {
                        ui.set_min_width(300.0);
                        ui.label(
                            RichText::new("How should Kestrel actions be approved?")
                                .small()
                                .strong()
                                .color(tokens.text_secondary),
                        );
                        ui.label(
                            RichText::new(format!("Scope: {scope_label}"))
                                .small()
                                .color(tokens.text_muted),
                        );
                        ui.add_space(6.0);
                        for option in [
                            kestrel_core::domain::ToolApprovalMode::AskEveryAction,
                            kestrel_core::domain::ToolApprovalMode::AutoApproveSafeReads,
                            kestrel_core::domain::ToolApprovalMode::FullAccess,
                        ] {
                            let is_selected = effective_mode == option;
                            let title_color = if option.is_full_access() {
                                tokens.status_warn
                            } else {
                                tokens.text_primary
                            };
                            let desc_color = if option.is_full_access() {
                                tokens.status_warn
                            } else {
                                tokens.text_secondary
                            };
                            let row = Frame::NONE
                                .fill(if is_selected {
                                    tokens.accent_tint(dark_mode)
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(Stroke::new(
                                    if is_selected { 1.5 } else { 1.0 },
                                    if is_selected {
                                        tokens.accent_primary
                                    } else {
                                        Color32::TRANSPARENT
                                    },
                                ))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(8, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let opt_icon = match option {
                                            kestrel_core::domain::ToolApprovalMode::AskEveryAction => {
                                                Icon::Sliders
                                            }
                                            kestrel_core::domain::ToolApprovalMode::AutoApproveSafeReads => {
                                                Icon::CircleCheck
                                            }
                                            kestrel_core::domain::ToolApprovalMode::FullAccess => {
                                                Icon::CircleAlert
                                            }
                                        };
                                        ui.add(opt_icon.image(title_color, 14.0));
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(option.label())
                                                    .strong()
                                                    .small()
                                                    .color(title_color),
                                            );
                                            ui.add(
                                                Label::new(
                                                    RichText::new(option.short_description())
                                                        .small()
                                                        .color(desc_color),
                                                )
                                                .wrap(),
                                            );
                                        });
                                        if is_selected {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let (dot_rect, _) = ui.allocate_exact_size(
                                                        egui::Vec2::splat(10.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    ui.painter().circle_filled(
                                                        dot_rect.center(),
                                                        3.5,
                                                        tokens.accent_primary,
                                                    );
                                                },
                                            );
                                        }
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            row.widget_info(|| {
                                WidgetInfo::selected(
                                    Role::MenuItem,
                                    true,
                                    is_selected,
                                    format!("Set approval mode to {}", option.label()),
                                )
                            });
                            if row.clicked() {
                                chosen_mode = Some(option);
                                ui.close();
                            }
                            ui.add_space(3.0);
                        }
                        ui.separator();
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(
                                "Deletions, external sharing, permission changes, and sandbox boundaries always remain protected.",
                            )
                            .small()
                            .color(tokens.text_muted),
                        );
                    });
                if let Some(next_mode) = chosen_mode {
                    if next_mode.is_full_access() && !effective_mode.is_full_access() {
                        state.pending_full_access_confirm = Some(active_project_id);
                    } else if next_mode != effective_mode {
                        on_command(AppCommand::SetApprovalMode {
                            project_id: active_project_id,
                            mode: next_mode,
                            confirmed_full_access: false,
                        });
                    }
                }
            }

            if state.settings.advanced_mode && !state.skills.is_empty() {
                let enabled_skills: Vec<String> = state
                    .skills
                    .iter()
                    .filter(|s| s.enabled)
                    .map(|s| s.slug.clone())
                    .collect();
                if !enabled_skills.is_empty() {
                    let skill_btn = ui
                        .add(
                            Button::new(RichText::new("@Skill").small().color(tokens.text_secondary))
                                .fill(tokens.bg_input)
                                .stroke(Stroke::new(1.0, tokens.border_subtle))
                                .corner_radius(CornerRadius::same(14))
                                .min_size(Vec2::new(0.0, 28.0)),
                        )
                        .on_hover_text("Insert an explicit @skill invocation into the composer");
                    skill_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Insert skill mention")
                    });
                    let mut picked_slug: Option<String> = None;
                    egui::Popup::menu(&skill_btn).show(|ui| {
                        for slug in &enabled_skills {
                            let item = ui.button(format!("@{slug}"));
                            if item.clicked() {
                                picked_slug = Some(slug.clone());
                            }
                        }
                    });
                    if let Some(slug) = picked_slug {
                        state.insert_skill_mention(&slug);
                    }
                }
            }

            if state.settings.advanced_mode && !state.prompt_templates.is_empty() {
                let templates_snapshot: Vec<(kestrel_core::domain::PromptTemplateId, String)> =
                    state
                        .prompt_templates
                        .iter()
                        .map(|t| (t.id.clone(), t.name.clone()))
                        .collect();
                let tpl_btn = ui
                    .add(
                        Button::new(RichText::new("Templates").small().color(tokens.text_secondary))
                            .fill(tokens.bg_input)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(14))
                            .min_size(Vec2::new(0.0, 28.0)),
                    )
                    .on_hover_text("Apply a reusable parameterized Prompt Template");
                tpl_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Apply prompt template")
                });
                let mut picked_tpl: Option<kestrel_core::domain::PromptTemplateId> = None;
                egui::Popup::menu(&tpl_btn).show(|ui| {
                    for (tid, tname) in &templates_snapshot {
                        let item = ui.button(tname);
                        if item.clicked() {
                            picked_tpl = Some(tid.clone());
                        }
                    }
                });
                if let Some(tid) = picked_tpl {
                    state.open_apply_template(tid);
                }
            }

            if is_empty_home {
                let is_temp = state.active_chat.ephemeral;
                let temp_fg = if is_temp {
                    tokens.text_primary
                } else {
                    tokens.text_secondary
                };
                let temp_btn = ui
                    .add(
                        Button::new((
                            icon_atom(Icon::TemporaryChat, 14.0, temp_fg),
                            RichText::new("Temporary").small().color(temp_fg),
                        ))
                        .fill(if is_temp {
                            ThemeTokens::surface_selected(dark_mode)
                        } else {
                            tokens.bg_input
                        })
                        .stroke(Stroke::new(
                            1.0,
                            if is_temp {
                                tokens.border_focus
                            } else {
                                tokens.border_subtle
                            },
                        ))
                        .corner_radius(CornerRadius::same(14))
                        .min_size(Vec2::new(0.0, 28.0)),
                    )
                    .on_hover_text("Memory-only chat: never written to SQLite or search");
                if temp_btn.has_focus() {
                    ui.painter().rect_stroke(
                        temp_btn.rect,
                        CornerRadius::same(14),
                        Stroke::new(2.0, tokens.focus_ring),
                        egui::StrokeKind::Outside,
                    );
                }
                temp_btn.widget_info(|| {
                    WidgetInfo::selected(Role::Button, true, is_temp, "Toggle temporary chat mode")
                });
                if temp_btn.clicked() {
                    let mut cmds = Vec::new();
                    if is_temp {
                        state.discard_temporary_chat(&mut cmds);
                    } else {
                        state.begin_temporary_chat(&mut cmds);
                    }
                    for cmd in cmds {
                        on_command(cmd);
                    }
                }
            } else if state.settings.advanced_mode
                && let Some(tokens_used) = state.active_chat.last_turn_tokens
            {
                let gauge_text = match state.active_chat.known_context_length {
                    Some(window) => format!("Context: {tokens_used} / {window} tokens"),
                    None => format!("Context: {tokens_used} tokens"),
                };
                let lbl = ui.label(
                    RichText::new(gauge_text.clone())
                        .small()
                        .color(tokens.text_muted),
                );
                lbl.widget_info(|| WidgetInfo::labeled(Role::Label, true, gauge_text.clone()));
                if let Some(last_report) = state.active_chat.context_history.last() {
                    let inspect_btn = ui
                        .add(
                            Button::new(
                                RichText::new(format!("Inspect ({})", last_report.profile.label()))
                                    .small()
                                    .color(tokens.accent_primary),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(10)),
                        )
                        .on_hover_text(
                            "Open Context Inspector (token breakdown, RAG, pruning, history)",
                        );
                    inspect_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Open Context Inspector")
                    });
                    if inspect_btn.clicked() {
                        state.context_inspector_turn_index =
                            Some(state.active_chat.context_history.len().saturating_sub(1));
                        state.context_inspector_open = true;
                    }
                }
            } else if state.settings.advanced_mode
                && let Some(last_report) = state.active_chat.context_history.last()
            {
                let gauge_text = format!(
                    "Context: ~{} / {} tokens",
                    last_report.estimated_prompt_tokens, last_report.max_context_tokens
                );
                let lbl = ui.label(
                    RichText::new(gauge_text.clone())
                        .small()
                        .color(tokens.text_muted),
                );
                lbl.widget_info(|| WidgetInfo::labeled(Role::Label, true, gauge_text.clone()));
                let inspect_btn = ui
                    .add(
                        Button::new(
                            RichText::new(format!("Inspect ({})", last_report.profile.label()))
                                .small()
                                .color(tokens.accent_primary),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(CornerRadius::same(10)),
                    )
                    .on_hover_text(
                        "Open Context Inspector (token breakdown, RAG, pruning, history)",
                    );
                inspect_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Open Context Inspector")
                });
                if inspect_btn.clicked() {
                    state.context_inspector_turn_index =
                        Some(state.active_chat.context_history.len().saturating_sub(1));
                    state.context_inspector_open = true;
                }
            } else if let Some(loading_name) = state.active_loading_model_label() {
                ui.spinner();
                ui.label(
                    RichText::new(format!("Loading {loading_name}…"))
                        .small()
                        .color(tokens.accent_primary),
                );
            } else if !has_model {
                ui.label(
                    RichText::new("Select a model to send.")
                        .small()
                        .color(tokens.text_muted),
                );
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if is_streaming {
                    let stop_btn = ui
                        .add(
                            Button::new(icon_atom(Icon::StopSquare, 14.0, tokens.status_error))
                                .fill(tokens.bg_sidebar)
                                .stroke(Stroke::new(1.0, tokens.status_error))
                                .corner_radius(CornerRadius::same(16))
                                .min_size(Vec2::splat(32.0)),
                        )
                        .on_hover_text("Stop generation (Esc)");
                    if stop_btn.has_focus() {
                        ui.painter().rect_stroke(
                            stop_btn.rect,
                            CornerRadius::same(16),
                            Stroke::new(2.0, tokens.focus_ring),
                            egui::StrokeKind::Outside,
                        );
                    }
                    stop_btn
                        .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Stop generation"));
                    if stop_btn.clicked()
                        && let Some(cmd) = state.cancel_active_generation()
                    {
                        on_command(cmd);
                    }
                }

                let disabled_reason = if is_streaming {
                    "Stop active generation before sending"
                } else if !has_model {
                    "Select an installed model first"
                } else if has_staged_raster_images && !supports_vision {
                    "Current model does not support vision; remove images or choose a vision model"
                } else {
                    "Enter a message or attach a file to send"
                };
                let send_fill = if can_send {
                    tokens.accent_primary
                } else {
                    tokens.bg_input
                };
                let send_fg = if can_send {
                    tokens.accent_text
                } else {
                    tokens.text_muted
                };
                let send_btn = ui
                    .add_enabled(
                        can_send,
                        Button::new(icon_atom(Icon::SendArrow, 15.0, send_fg))
                            .fill(send_fill)
                            .stroke(if can_send {
                                Stroke::NONE
                            } else {
                                Stroke::new(1.0, tokens.border_subtle)
                            })
                            .corner_radius(CornerRadius::same(16))
                            .min_size(Vec2::splat(32.0)),
                    )
                    .on_hover_text("Send message (Enter)")
                    .on_disabled_hover_text(disabled_reason);
                if send_btn.has_focus() {
                    ui.painter().rect_stroke(
                        send_btn.rect,
                        CornerRadius::same(16),
                        Stroke::new(2.0, tokens.focus_ring),
                        egui::StrokeKind::Outside,
                    );
                }
                send_btn.widget_info(|| WidgetInfo::labeled(Role::Button, can_send, "Send prompt"));
                if send_btn.clicked() {
                    submit_now = true;
                }
            });
        });

        if submit_now {
            let mut cmds = Vec::new();
            state.submit_composer(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        }
    });
}

#[expect(clippy::too_many_arguments)]
fn render_empty_chat_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    exports_dir: &Path,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    ime_composing: &mut bool,
    ime_active_this_frame: bool,
    show_compact_tabs: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let available_h = ui.available_height();
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);

    egui::ScrollArea::vertical()
        .id_salt("kestrel_empty_chat_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            Frame::NONE.inner_margin(Margin::same(16)).show(ui, |ui| {
                if show_compact_tabs {
                    render_session_tabs_contents(ui, state, tokens, on_command);
                    ui.add_space(6.0);
                }
                // Reference-inspired quiet top bar: floating model selector pill on the top-left.
                ui.horizontal_wrapped(|ui| {
                    if state.settings.sidebar_collapsed {
                        render_expand_sidebar_button(ui, state, tokens, on_command);
                    }
                    if let Some(proj_name) = state.active_project().map(|p| p.name.clone()) {
                        let dark_mode = ui.visuals().dark_mode;
                        let proj_btn = ui
                            .add(
                                Button::new(
                                    RichText::new(proj_name.clone())
                                        .small()
                                        .strong()
                                        .color(tokens.accent_primary),
                                )
                                .fill(tokens.accent_tint(dark_mode))
                                .stroke(Stroke::new(1.0, tokens.border_subtle))
                                .corner_radius(CornerRadius::same(12))
                                .min_size(Vec2::new(0.0, 24.0)),
                            )
                            .on_hover_text("Active project — click to manage projects");
                        proj_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Active project: {proj_name}"),
                            )
                        });
                        if proj_btn.clicked() {
                            state.open_projects();
                        }
                    }
                    if state.installed_models().len() > 1 || state.settings.advanced_mode {
                        render_model_picker_combo(
                            ui,
                            state,
                            tokens,
                            "kestrel_empty_model_picker",
                            on_command,
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        render_agent_panel_toggle(ui, state, tokens);
                        if state.active_chat.ephemeral {
                            let accent_fg = ui.visuals().hyperlink_color;
                            let badge = ui.label(
                                RichText::new("Temporary Chat · Not saved to disk")
                                    .small()
                                    .strong()
                                    .color(accent_fg),
                            );
                            badge.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Label,
                                    true,
                                    "Temporary chat memory-only indicator",
                                )
                            });
                        }
                    });
                });

                // Generous vertical centering on desktop viewports, compact on small screens.
                if available_h >= 420.0 {
                    let top_pad = ((available_h - 320.0) * 0.30).clamp(24.0, 160.0);
                    ui.add_space(top_pad);
                } else {
                    ui.add_space(10.0);
                }

                render_centered_column(ui, MAX_CHAT_WIDTH, 16.0, |ui| {
                    ui.vertical_centered(|ui| {
                        let heading = if state.active_chat.ephemeral {
                            "Temporary Chat"
                        } else {
                            "How can I help you today?"
                        };
                        ui.label(
                            RichText::new(heading)
                                .font(fastframe_fonts::Weight::SemiBold.font_id(28.0 * font_scale))
                                .color(tokens.text_primary),
                        );
                        if state.active_chat.ephemeral {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Messages stay in memory only and are never saved to SQLite or search.",
                                )
                                .small()
                                .color(tokens.text_secondary),
                            );
                        }
                    });

                    ui.add_space(18.0);

                    render_active_research_card(ui, state, exports_dir, tokens, md_cache, on_command);
                    render_floating_composer(
                        ui,
                        state,
                        tokens,
                        ime_composing,
                        ime_active_this_frame,
                        true,
                        on_command,
                    );

                    if state.active_chat.params_drawer_open {
                        ui.add_space(10.0);
                        render_params_drawer(ui, state, tokens, on_command);
                    }

                    if !state.active_chat.ephemeral
                        && !state.assistants.is_empty()
                    {
                        ui.add_space(12.0);
                        let mut toggled_assistant: Option<
                            Option<kestrel_core::domain::AssistantProfile>,
                        > = None;
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Start with assistant:")
                                    .small()
                                    .color(tokens.text_muted),
                            );
                            for assistant in state.assistants.iter().take(6) {
                                let is_selected = state
                                    .active_chat
                                    .pending_assistant_id
                                    .as_ref()
                                    .is_some_and(|aid| aid == &assistant.id);
                                let widget = if is_selected {
                                    fastframe_ui::Button::primary(&assistant.name).small()
                                } else {
                                    fastframe_ui::Button::ghost(&assistant.name).small()
                                };
                                let btn = ui.add(widget);
                                btn.widget_info(|| {
                                    WidgetInfo::selected(
                                        Role::Button,
                                        true,
                                        is_selected,
                                        format!("Start chat with assistant {}", assistant.name),
                                    )
                                });
                                if btn.clicked() {
                                    if is_selected {
                                        toggled_assistant = Some(None);
                                    } else {
                                        toggled_assistant = Some(Some(assistant.clone()));
                                    }
                                }
                            }
                        });
                        match toggled_assistant {
                            Some(Some(profile)) => {
                                let mut cmds = Vec::new();
                                state.start_chat_with_assistant(&profile, &mut cmds);
                                for cmd in cmds {
                                    on_command(cmd);
                                }
                            }
                            Some(None) => {
                                state.active_chat.pending_assistant_id = None;
                            }
                            None => {}
                        }
                    }

                    // Backward-compatible rendering when a legacy quick_stream state is active (M2 tests).
                    if state.quick_stream.status != QuickStreamStatus::Idle
                        || !state.quick_stream.content.is_empty()
                        || !state.quick_stream.reasoning.is_empty()
                    {
                        ui.add_space(14.0);
                        render_legacy_quick_stream_card(ui, state, tokens);
                    }

                    let has_installed_models = state.has_any_installed_model();
                    if !has_installed_models {
                        ui.add_space(12.0);
                        render_first_run_starter_onboarding(ui, state, tokens, on_command);
                    }
                });
            });
        });
}

fn render_first_run_starter_onboarding(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Get Started in One Click")
                .strong()
                .color(tokens.text_primary),
        );
        ui.label(
            RichText::new(format!(
                "Download a private local AI model sized for your computer ({:.0} GB RAM · {} backend) and start chatting right away.",
                state.host_hardware.total_ram_gib, state.host_hardware.recommended_backend
            ))
            .small()
            .color(tokens.text_secondary),
        );

        if let Some(ref rt) = state.managed_runtime {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let color = if rt.state.is_ready() {
                    tokens.status_ok
                } else {
                    tokens.status_warn
                };
                ui.label(
                    RichText::new(rt.state.friendly_label())
                        .small()
                        .strong()
                        .color(color),
                );
                if !rt.message.is_empty() && !rt.state.is_ready() {
                    ui.label(
                        RichText::new(&rt.message)
                            .small()
                            .color(tokens.text_muted),
                    );
                }
                if !rt.state.is_ready() && rt.can_restart {
                    let restart_btn = ui.add(fastframe_ui::Button::new("Restart Engine").small());
                    restart_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Restart local AI engine")
                    });
                    if restart_btn.clicked() {
                        let mut cmds = Vec::new();
                        state.restart_managed_runtime(&mut cmds);
                        for cmd in cmds {
                            on_command(cmd);
                        }
                    }
                }
            });
        }

        ui.add_space(8.0);
        let recs = state.starter_model_recommendations();
        let mut chosen_model: Option<kestrel_core::domain::ModelId> = None;

        for rec in &recs {
            let active_pull = state
                .active_pulls
                .iter()
                .find(|((_, mid), _)| mid == &rec.model_id)
                .map(|(_, pull)| pull.clone());

            Frame::NONE
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(
                    1.0,
                    if rec.recommended {
                        tokens.accent_primary
                    } else {
                        tokens.border_subtle
                    },
                ))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                rec.tier.label(),
                                rec.display_name
                            ))
                            .strong()
                            .color(tokens.text_primary),
                        );
                        ui.label(
                            RichText::new(&rec.size_label)
                                .small()
                                .color(tokens.text_muted),
                        );
                        if rec.recommended {
                            ui.label(
                                RichText::new("[Recommended]")
                                    .small()
                                    .strong()
                                    .color(tokens.accent_primary),
                            );
                        } else if !rec.fits_hardware {
                            ui.label(
                                RichText::new(format!("[Needs {:.0} GB+ RAM]", rec.min_ram_gib))
                                    .small()
                                    .color(tokens.status_warn),
                            );
                        }
                    });
                    ui.label(
                        RichText::new(&rec.summary)
                            .small()
                            .color(tokens.text_secondary),
                    );
                    ui.add_space(4.0);
                    if let Some(pull) = active_pull {
                        let pct = pull.percent.unwrap_or(0.0).clamp(0.0, 100.0);
                        ui.label(
                            RichText::new(format!("Downloading… {:.0}% ({})", pct, pull.status))
                                .small()
                                .color(tokens.accent_primary),
                        );
                    } else {
                        let btn = ui.add(fastframe_ui::Button::primary("Download & Chat").small());
                        btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Download starter model {}", rec.tier.label()),
                            )
                        });
                        if btn.clicked() {
                            chosen_model = Some(rec.model_id.clone());
                        }
                    }
                });
            ui.add_space(6.0);
        }

        if let Some(model_id) = chosen_model {
            let mut cmds = Vec::new();
            state.install_starter_model(model_id, &mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        }

        if state.settings.advanced_mode {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let providers_btn = ui.add(fastframe_ui::Button::new("Open Providers").small());
                providers_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Open Providers from Home")
                });
                if providers_btn.clicked() {
                    state.open_providers();
                }
            });
        }
    });
}

fn render_legacy_quick_stream_card(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    card_frame(tokens).show(ui, |ui| {
        let loading_model = state.active_loading_model_label();
        let (status_color, status_text) = match &state.quick_stream.status {
            QuickStreamStatus::Idle => (tokens.text_muted, String::new()),
            QuickStreamStatus::Streaming => {
                if let Some(ref name) = loading_model {
                    (
                        tokens.accent_primary,
                        format!("Loading {name} into memory…"),
                    )
                } else {
                    (tokens.status_warn, "Streaming…".to_owned())
                }
            }
            QuickStreamStatus::Completed => (tokens.status_ok, "Completed".to_owned()),
            QuickStreamStatus::Stopped => (tokens.status_warn, "Stopped".to_owned()),
            QuickStreamStatus::Failed(err) => (tokens.status_error, format!("Failed: {err}")),
        };
        if !status_text.is_empty() {
            ui.horizontal(|ui| {
                if loading_model.is_some()
                    && matches!(state.quick_stream.status, QuickStreamStatus::Streaming)
                {
                    ui.spinner();
                }
                ui.label(RichText::new(status_text).small().color(status_color));
            });
            if loading_model.is_some()
                && matches!(state.quick_stream.status, QuickStreamStatus::Streaming)
            {
                ui.add(
                    egui::ProgressBar::new(0.35)
                        .desired_width(220.0)
                        .desired_height(6.0)
                        .animate(true),
                );
            }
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
            let toggle = ui.add(
                fastframe_ui::Button::new(if expanded {
                    "Hide Reasoning"
                } else {
                    "Show Reasoning"
                })
                .small(),
            );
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
    let show_provider_prefix = state
        .providers
        .values()
        .filter(|p| p.config.enabled)
        .count()
        > 1;
    let selected_text = resolve_selected_model_label(state, show_provider_prefix);

    let mut newly_selected: Option<(ProviderId, ModelId)> = None;
    let selected_text_for_a11y = selected_text.clone();
    let combo_resp = ComboBox::from_id_salt(salt)
        .width(ui.available_width().min(300.0))
        .selected_text(selected_text)
        .show_ui(ui, |ui| {
            let installed = collect_picker_entries(state);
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
    combo_resp.response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ComboBox, true, "Model selector");
        info.current_text_value = Some(selected_text_for_a11y.clone());
        info
    });

    if let Some((pid, mid)) = newly_selected {
        state.select_model(pid.clone(), mid.clone());
        let caps = state.resolved_model_capabilities(&pid, &mid);
        state.active_chat.known_context_length = caps.context_length;

        // Lazily persist model binding on an active non-streaming persisted conversation.
        if !state.active_conversation_streaming()
            && let Some(conv) = state.active_chat.conversation.as_mut()
            && (conv.provider_id.as_ref() != Some(&pid) || conv.model_id.as_ref() != Some(&mid))
        {
            conv.provider_id = Some(pid.clone());
            conv.model_id = Some(mid.clone());
            if !state.active_chat.ephemeral {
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
}

fn collect_picker_entries(state: &UiViewState) -> Vec<PickerEntry> {
    state
        .installed_chat_models()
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
                loaded: provider.config.kind == kestrel_core::domain::ProviderKind::Lemonade
                    && model.loaded,
            }
        })
        .collect()
}

fn format_picker_entry_label(entry: &PickerEntry, include_provider: bool) -> String {
    let base = if include_provider {
        format!("{} / {}", entry.provider_name, entry.display_name)
    } else {
        entry.display_name.clone()
    };
    if entry.loaded {
        format!("{base} [Loaded]")
    } else {
        base
    }
}

fn resolve_selected_model_label(state: &UiViewState, include_provider: bool) -> String {
    let Some((pid, mid)) = state.selected_model.as_ref() else {
        return "Select a model…".to_owned();
    };
    let Some(provider) = state.providers.get(pid) else {
        return mid.to_string();
    };
    if !provider.config.enabled {
        return "Select a model…".to_owned();
    }
    let Some(model) = provider
        .models
        .iter()
        .find(|m| &m.id == mid && (m.downloaded || provider.is_model_loaded(&m.id)))
    else {
        return mid.to_string();
    };
    let display = if model.display_name.trim().is_empty() {
        model.id.as_str()
    } else {
        model.display_name.as_str()
    };
    let base = if include_provider {
        format!("{} / {display}", provider.config.display_name)
    } else {
        display.to_owned()
    };
    if provider.config.kind == kestrel_core::domain::ProviderKind::Lemonade
        && (model.loaded || provider.is_model_loaded(&model.id))
    {
        format!("{base} [Loaded]")
    } else {
        base
    }
}

fn format_inference_stats(stats: &InferenceStats) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tps) = stats.tokens_per_second
        && tps.is_finite()
        && tps > 0.0
    {
        parts.push(format!("{tps:.1} tok/s"));
    }
    match (stats.prompt_tokens, stats.completion_tokens) {
        (Some(p), Some(c)) => parts.push(format!("{p} prompt / {c} completion tokens")),
        (Some(p), None) => parts.push(format!("{p} prompt tokens")),
        (None, Some(c)) => parts.push(format!("{c} completion tokens")),
        (None, None) => {}
    }
    if let Some(ttft) = stats.time_to_first_token_ms
        && ttft.is_finite()
        && ttft >= 0.0
    {
        parts.push(format!("TTFT {ttft:.0} ms"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn render_session_tabs_panel(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let bar_frame = Frame::NONE.fill(tokens.bg_canvas).inner_margin(Margin {
        left: 14,
        right: 14,
        top: 6,
        bottom: 6,
    });
    let resp = Panel::top("kestrel_session_tabs_bar")
        .frame(bar_frame)
        .show_separator_line(false)
        .min_size(34.0)
        .show(ui, |ui| {
            render_session_tabs_contents(ui, state, tokens, on_command);
        });
    // Quiet hairline divider strictly along the bottom edge of the tab strip.
    let rect = resp.response.rect;
    ui.painter().line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, tokens.border_subtle),
    );
}

fn render_session_tabs_contents(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let tabs = state.open_session_tabs.clone();
    let active_id = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.clone());
    let mut select_tab = None;
    let mut close_tab = None;
    let mut new_tab = false;

    egui::ScrollArea::horizontal()
        .id_salt("kestrel_session_tabs_scroll")
        .auto_shrink([false, true])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for cid in &tabs {
                    let is_active = active_id.as_ref() == Some(cid);
                    let is_streaming = state.streaming_conversations.contains_key(cid);
                    let raw_title = state
                        .conversations
                        .iter()
                        .find(|c| &c.id == cid)
                        .map(|c| c.title.as_str())
                        .or_else(|| {
                            state
                                .active_chat
                                .conversation
                                .as_ref()
                                .filter(|c| &c.id == cid)
                                .map(|c| c.title.as_str())
                        })
                        .unwrap_or("New chat");
                    let short_title: String = if raw_title.chars().count() > 22 {
                        format!("{}…", raw_title.chars().take(21).collect::<String>())
                    } else {
                        raw_title.to_owned()
                    };

                    let fill = if is_active {
                        ThemeTokens::surface_selected(dark_mode)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let stroke = if is_active {
                        Stroke::new(1.0, tokens.border_subtle)
                    } else {
                        Stroke::NONE
                    };

                    Frame::NONE
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                if is_streaming {
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(7.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(
                                        dot_rect.center(),
                                        3.0,
                                        tokens.status_ok,
                                    );
                                }
                                let tab_btn = ui
                                    .add(
                                        Button::new(RichText::new(&short_title).small().color(
                                            if is_active {
                                                tokens.text_primary
                                            } else {
                                                tokens.text_secondary
                                            },
                                        ))
                                        .frame(false)
                                        .min_size(Vec2::new(0.0, 20.0)),
                                    )
                                    .on_hover_text(raw_title);
                                if tab_btn.has_focus() {
                                    draw_focus_ring(ui, tab_btn.rect, 6, tokens);
                                }
                                tab_btn.widget_info(|| {
                                    WidgetInfo::selected(
                                        Role::Tab,
                                        true,
                                        is_active,
                                        format!("Session tab {raw_title}"),
                                    )
                                });
                                if tab_btn.clicked() && !is_active {
                                    select_tab = Some(cid.clone());
                                }
                                let close_btn = ui
                                    .add(
                                        Button::new(icon_atom(
                                            Icon::Close,
                                            11.0,
                                            if is_active {
                                                tokens.text_secondary
                                            } else {
                                                tokens.text_muted
                                            },
                                        ))
                                        .frame(false)
                                        .min_size(Vec2::splat(18.0)),
                                    )
                                    .on_hover_text("Close tab");
                                if close_btn.has_focus() {
                                    draw_focus_ring(ui, close_btn.rect, 4, tokens);
                                }
                                close_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Close session tab {raw_title}"),
                                    )
                                });
                                if close_btn.clicked() {
                                    close_tab = Some(cid.clone());
                                }
                            });
                        });
                }

                let add_tab_btn = ui
                    .add(
                        Button::new(icon_atom(Icon::Plus, 13.0, tokens.text_secondary))
                            .frame(false)
                            .min_size(Vec2::splat(26.0)),
                    )
                    .on_hover_text("New session tab");
                if add_tab_btn.has_focus() {
                    draw_focus_ring(ui, add_tab_btn.rect, 6, tokens);
                }
                add_tab_btn
                    .widget_info(|| WidgetInfo::labeled(Role::Button, true, "New session tab"));
                if add_tab_btn.clicked() {
                    new_tab = true;
                }
            });
        });

    let mut cmds = Vec::new();
    if let Some(cid) = select_tab {
        state.select_conversation(cid, &mut cmds);
    }
    if let Some(cid) = close_tab {
        state.close_session_tab(&cid, &mut cmds);
    }
    if new_tab {
        let pid = state.active_project_id.clone();
        state.new_session_in_project(pid, &mut cmds);
    }
    for cmd in cmds {
        on_command(cmd);
    }
}

fn truncate_skill_desc(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single_line.chars().count();
    if count <= max_chars {
        single_line
    } else {
        let mut clipped: String = single_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        clipped.push('…');
        clipped
    }
}
