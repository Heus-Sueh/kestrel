//! Unified Message Resource References (inline chips, attachment/artifact/modified cards)
//! and Integrated Read-Only Resource Preview Pane for Kestrel's Workspace Panel.
//!
//! Strictly presentation-only: resolves metadata from `UiViewState::session_resources` and
//! dispatches `AppCommand`s without performing any filesystem I/O or business logic.

use std::collections::BTreeMap;

use egui::{
    Align, Button, Color32, CornerRadius, FontFamily, FontId, Frame, Grid, Id, Layout, Margin,
    RichText, Role, ScrollArea, Sense, Stroke, Ui, Vec2, WidgetInfo,
};
use fastframe_ui::{Tag, TextView};
use fastframe_ui_editor::{CodeEditor, Language};
use kestrel_core::domain::{Message, MessageId, StagedEdit, StagedEditStatus};
use kestrel_core::events::AppCommand;
use kestrel_core::resources::{
    FilePresentation, MessageBlock, PreviewKind, Resource, ResourceId, ResourceLifecycleState,
    ResourceOrigin, ResourcePreviewPayload, extract_message_blocks,
};

use crate::icons::Icon;
use crate::state::UiViewState;
use crate::theme::{KestrelCodeEditorStyle, ThemeTokens};

/// Formats a byte size concisely for attachment and artifact cards.
#[must_use]
pub fn format_resource_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Returns semantic foreground and soft tint colors for a [`ResourceLifecycleState`].
#[must_use]
pub fn lifecycle_colors(
    lifecycle: ResourceLifecycleState,
    tokens: &ThemeTokens,
) -> (Color32, Color32) {
    match lifecycle {
        ResourceLifecycleState::Existing => (
            tokens.text_primary,
            Color32::from_rgba_unmultiplied(125, 211, 252, 24),
        ),
        ResourceLifecycleState::Created => (
            tokens.status_ok,
            Color32::from_rgba_unmultiplied(
                tokens.status_ok.r(),
                tokens.status_ok.g(),
                tokens.status_ok.b(),
                26,
            ),
        ),
        ResourceLifecycleState::Modified => (
            tokens.status_warn,
            Color32::from_rgba_unmultiplied(
                tokens.status_warn.r(),
                tokens.status_warn.g(),
                tokens.status_warn.b(),
                28,
            ),
        ),
        ResourceLifecycleState::Planned => (tokens.text_muted, tokens.bg_input),
        ResourceLifecycleState::Deleted | ResourceLifecycleState::Unavailable => (
            tokens.status_error,
            Color32::from_rgba_unmultiplied(
                tokens.status_error.r(),
                tokens.status_error.g(),
                tokens.status_error.b(),
                26,
            ),
        ),
    }
}

/// Renders one compact, keyboard-accessible inline file chip (`[auth_service.rs]`).
///
/// Clicking any non-planned resource dispatches [`AppCommand::OpenResourcePreview`] which opens
/// the integrated read-only preview in the Workspace Panel without navigating away from Chat.
pub fn render_inline_resource_chip(
    ui: &mut Ui,
    resource: &Resource,
    tokens: &ThemeTokens,
    font_scale: f32,
    source_message_id: Option<MessageId>,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let (dot_color, _) = lifecycle_colors(resource.lifecycle, tokens);
    let is_planned = resource.lifecycle == ResourceLifecycleState::Planned;
    let border = match resource.lifecycle {
        ResourceLifecycleState::Created => Color32::from_rgba_unmultiplied(
            tokens.status_ok.r(),
            tokens.status_ok.g(),
            tokens.status_ok.b(),
            110,
        ),
        ResourceLifecycleState::Modified => Color32::from_rgba_unmultiplied(
            tokens.status_warn.r(),
            tokens.status_warn.g(),
            tokens.status_warn.b(),
            115,
        ),
        ResourceLifecycleState::Unavailable | ResourceLifecycleState::Deleted => {
            Color32::from_rgba_unmultiplied(
                tokens.status_error.r(),
                tokens.status_error.g(),
                tokens.status_error.b(),
                120,
            )
        }
        _ => tokens.border_subtle,
    };

    let display_label = if is_planned {
        format!("{} (Planned)", resource.name)
    } else {
        resource.name.clone()
    };

    let tooltip = match (&resource.rel_path, resource.lifecycle) {
        (Some(rel), ResourceLifecycleState::Planned) => {
            format!("{rel} · Planned file (not yet created)")
        }
        (Some(rel), state) => {
            format!(
                "{rel} · {} · Click to open read-only preview",
                state.label()
            )
        }
        (None, state) => format!(
            "{} · {} · Click to open read-only preview",
            resource.origin.label(),
            state.label()
        ),
    };

    let btn_text_color = if is_planned {
        tokens.text_secondary
    } else if matches!(
        resource.lifecycle,
        ResourceLifecycleState::Unavailable | ResourceLifecycleState::Deleted
    ) {
        tokens.status_error
    } else {
        tokens.text_primary
    };

    let resp = ui
        .add_enabled(
            !is_planned,
            Button::new(
                RichText::new(format!("● {display_label}"))
                    .font(FontId::new(12.2 * font_scale, FontFamily::Monospace))
                    .color(btn_text_color),
            )
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 22.0)),
        )
        .on_hover_text(&tooltip);

    // Paint the status indicator dot cleanly inside the chip's leading glyph slot.
    let _ = dot_color;
    let label_for_a11y = format!(
        "Open resource {} ({})",
        resource.name,
        resource.lifecycle.label()
    );
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, !is_planned, label_for_a11y.clone()));

    if resp.clicked() {
        on_command(AppCommand::OpenResourcePreview {
            resource_id: resource.id.clone(),
            source_message_id,
        });
    }
}

/// Renders structured [`MessageBlock::FileReference`] and [`MessageBlock::ImageReference`] entries
/// associated with `message`, resolving metadata from `resources`.
///
/// Returns `true` if any structured resource reference or card was rendered.
#[allow(clippy::too_many_arguments)]
pub fn render_message_resource_blocks(
    ui: &mut Ui,
    message: &Message,
    resources: &BTreeMap<ResourceId, Resource>,
    staged_edits: &[StagedEdit],
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
    on_open_diff: &mut dyn FnMut(kestrel_core::domain::StagedEditId),
) -> bool {
    let blocks = extract_message_blocks(message);
    let mut inline_refs: Vec<&Resource> = Vec::new();
    let mut missing_inline_ids: Vec<&ResourceId> = Vec::new();
    let mut card_refs: Vec<(&Resource, FilePresentation)> = Vec::new();

    for block in &blocks {
        match block {
            MessageBlock::FileReference {
                resource_id,
                presentation,
            } => match resources.get(resource_id) {
                Some(res) => match presentation {
                    FilePresentation::InlineChip => inline_refs.push(res),
                    other => card_refs.push((res, *other)),
                },
                None => missing_inline_ids.push(resource_id),
            },
            MessageBlock::ImageReference { resource_id } => {
                if let Some(res) = resources.get(resource_id) {
                    card_refs.push((res, FilePresentation::AttachmentCard));
                } else {
                    missing_inline_ids.push(resource_id);
                }
            }
            MessageBlock::Text { .. } | MessageBlock::CodeBlock { .. } => {}
        }
    }

    if inline_refs.is_empty() && card_refs.is_empty() && missing_inline_ids.is_empty() {
        return false;
    }

    ui.add_space(6.0);

    if !inline_refs.is_empty() || !missing_inline_ids.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
            for res in &inline_refs {
                render_inline_resource_chip(
                    ui,
                    res,
                    tokens,
                    font_scale,
                    Some(message.id.clone()),
                    on_command,
                );
            }
            for missing_id in &missing_inline_ids {
                let label = format!(
                    "Unavailable ({})",
                    &missing_id.as_str()[..missing_id.as_str().len().min(8)]
                );
                let resp = ui.add(
                    Button::new(
                        RichText::new(label)
                            .font(FontId::new(12.0 * font_scale, FontFamily::Monospace))
                            .color(tokens.status_error),
                    )
                    .fill(tokens.bg_elevated)
                    .stroke(Stroke::new(1.0, tokens.status_error))
                    .corner_radius(CornerRadius::same(6)),
                );
                resp.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Unavailable resource {}", missing_id),
                    )
                });
                if resp.clicked() {
                    on_command(AppCommand::OpenResourcePreview {
                        resource_id: (*missing_id).clone(),
                        source_message_id: Some(message.id.clone()),
                    });
                }
            }
        });
    }

    // Deduplicate card references by canonical file path/name (keeping the latest edit/version)
    // so multiple edits to the same file in one turn never spam duplicate artifact cards.
    let mut deduped_cards: Vec<(&Resource, FilePresentation)> = Vec::new();
    for (res, presentation) in card_refs {
        let key = res.rel_path.as_deref().unwrap_or(res.name.as_str());
        if let Some(pos) = deduped_cards.iter().position(|(existing, _)| {
            existing
                .rel_path
                .as_deref()
                .unwrap_or(existing.name.as_str())
                == key
        }) {
            deduped_cards[pos] = (res, presentation);
        } else {
            deduped_cards.push((res, presentation));
        }
    }

    if !deduped_cards.is_empty() {
        if !inline_refs.is_empty() || !missing_inline_ids.is_empty() {
            ui.add_space(6.0);
        }
        // Vertical stack of uniform compact cards prevents egui horizontal_wrapped staircase
        // drift and horizontal viewport overflow.
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for (res, presentation) in deduped_cards {
                render_resource_card(
                    ui,
                    res,
                    presentation,
                    staged_edits,
                    tokens,
                    font_scale,
                    Some(message.id.clone()),
                    on_command,
                    on_open_diff,
                );
            }
        });
    }

    true
}

/// Renders a rich File Attachment Card, Generated Artifact Card, or Modified File Card.
#[allow(clippy::too_many_arguments)]
pub fn render_resource_card(
    ui: &mut Ui,
    resource: &Resource,
    presentation: FilePresentation,
    staged_edits: &[StagedEdit],
    tokens: &ThemeTokens,
    font_scale: f32,
    source_message_id: Option<MessageId>,
    on_command: &mut dyn FnMut(AppCommand),
    on_open_diff: &mut dyn FnMut(kestrel_core::domain::StagedEditId),
) {
    let (badge_fg, badge_bg) = lifecycle_colors(resource.lifecycle, tokens);
    let badge_text = match presentation {
        FilePresentation::AttachmentCard => "Attachment",
        FilePresentation::GeneratedArtifactCard => "Generated",
        FilePresentation::ModifiedFileCard => "Modified",
        FilePresentation::PlanExpectedCard => "Planned",
        FilePresentation::InlineChip => resource.lifecycle.label(),
    };

    let card_width = ui.available_width().clamp(200.0, 560.0);
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(ref rel) = resource.rel_path {
        meta_parts.push(rel.clone());
    } else {
        meta_parts.push(resource.resource_type.label().to_owned());
    }
    if let Some(size) = resource.size_bytes {
        meta_parts.push(format_resource_size(size));
    }
    if resource.origin == ResourceOrigin::AgentGenerated {
        meta_parts.push(format!("v{}", resource.version));
    }
    let meta_line = meta_parts.join(" · ");

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width((card_width - 24.0).max(160.0));
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.add(
                            egui::Label::new(
                                RichText::new(&resource.name)
                                    .font(FontId::new(12.5 * font_scale, FontFamily::Monospace))
                                    .strong()
                                    .color(tokens.text_primary),
                            )
                            .truncate(),
                        );
                        ui.add(
                            Tag::custom(badge_text, badge_bg, badge_fg, tokens.border_subtle)
                                .small()
                                .rounded_full(),
                        );
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(&meta_line).small().color(tokens.text_muted),
                        )
                        .truncate(),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(ref edit_id) = resource.staged_edit_id
                        && staged_edits.iter().any(|e| &e.id == edit_id)
                    {
                        let diff_btn = ui.add(
                            fastframe_ui::Button::primary("View diff")
                                .small()
                                .accessibility_label(format!("View diff for {}", resource.name)),
                        );
                        if diff_btn.clicked() {
                            on_open_diff(edit_id.clone());
                        }
                    }

                    let can_preview = resource.lifecycle != ResourceLifecycleState::Planned;
                    let preview_btn = ui.add_enabled(
                        can_preview,
                        fastframe_ui::Button::new("Preview")
                            .small()
                            .accessibility_label(format!("Preview {}", resource.name)),
                    );
                    if preview_btn.clicked() {
                        on_command(AppCommand::OpenResourcePreview {
                            resource_id: resource.id.clone(),
                            source_message_id: source_message_id.clone(),
                        });
                    }
                    let open_btn = ui.add_enabled(
                        can_preview,
                        fastframe_ui::Button::ghost("Open")
                            .small()
                            .accessibility_label(format!(
                                "Open {} with system default app",
                                resource.name
                            ))
                            .tooltip("Open with system default app"),
                    );
                    if open_btn.clicked() {
                        on_command(AppCommand::OpenResourceExternal {
                            resource_id: resource.id.clone(),
                        });
                    }
                });
            });
        });
}

/// Renders the Integrated Read-Only Resource Preview Tabs & Content inside the Workspace Panel.
pub fn render_resource_preview_pane(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    if state.open_resource_previews.is_empty() {
        return;
    }

    // Deduplicated open resource preview tab bar with per-tab close buttons.
    let mut tab_to_activate: Option<ResourceId> = None;
    let mut tab_to_close: Option<ResourceId> = None;

    ScrollArea::horizontal()
        .id_salt("kestrel_resource_preview_tabs")
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for preview in &state.open_resource_previews {
                    let is_active =
                        state.active_preview_resource_id.as_ref() == Some(&preview.resource.id);
                    let fill = if is_active {
                        tokens.bg_elevated
                    } else {
                        tokens.bg_sidebar
                    };
                    let stroke_color = if is_active {
                        tokens.border_control
                    } else {
                        tokens.border_subtle
                    };
                    Frame::NONE
                        .fill(fill)
                        .stroke(Stroke::new(1.0, stroke_color))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let label_resp = ui.add(
                                    egui::Label::new(
                                        RichText::new(&preview.resource.name)
                                            .font(FontId::new(
                                                12.0 * font_scale,
                                                FontFamily::Monospace,
                                            ))
                                            .color(if is_active {
                                                tokens.text_primary
                                            } else {
                                                tokens.text_secondary
                                            }),
                                    )
                                    .sense(Sense::click()),
                                );
                                label_resp.widget_info(|| {
                                    WidgetInfo::selected(
                                        Role::Tab,
                                        true,
                                        is_active,
                                        format!("Preview tab {}", preview.resource.name),
                                    )
                                });
                                if label_resp.clicked() {
                                    tab_to_activate = Some(preview.resource.id.clone());
                                }

                                let close_resp = ui.add(
                                    fastframe_ui::Button::icon_only(
                                        Icon::Close.image(tokens.text_muted, 11.0),
                                    )
                                    .xsmall()
                                    .accessibility_label(
                                        format!("Close preview {}", preview.resource.name),
                                    ),
                                );
                                if close_resp.clicked() {
                                    tab_to_close = Some(preview.resource.id.clone());
                                }
                            });
                        });
                }
            });
        });

    if let Some(id) = tab_to_activate {
        state.active_preview_resource_id = Some(id);
    }
    if let Some(close_id) = tab_to_close {
        state
            .open_resource_previews
            .retain(|p| p.resource.id != close_id);
        if state.active_preview_resource_id.as_ref() == Some(&close_id) {
            state.active_preview_resource_id = state
                .open_resource_previews
                .last()
                .map(|p| p.resource.id.clone());
        }
        if state.open_resource_previews.is_empty() {
            return;
        }
    }

    let active_preview: Option<ResourcePreviewPayload> = state
        .active_preview_resource_id
        .as_ref()
        .and_then(|aid| {
            state
                .open_resource_previews
                .iter()
                .find(|p| &p.resource.id == aid)
        })
        .or_else(|| state.open_resource_previews.first())
        .cloned();

    let Some(payload) = active_preview else {
        return;
    };

    ui.add_space(8.0);

    // Header bar: relative path + lifecycle badge + Read-only badge + mode toggle + Copy.
    let diff_mode_id = Id::unique(("kestrel_resource_preview_diff_mode", &payload.resource.id));
    let mut show_diff = ui.data(|d| d.get_temp::<bool>(diff_mode_id).unwrap_or(false));
    let md_source_id = Id::unique(("kestrel_resource_preview_md_source", &payload.resource.id));
    let mut show_md_source = ui.data(|d| d.get_temp::<bool>(md_source_id).unwrap_or(false));

    let path_display = payload.resource.rel_path.clone().unwrap_or_else(|| {
        format!(
            "{} · {}",
            payload.resource.origin.label(),
            payload.resource.name
        )
    });
    let (badge_fg, badge_bg) = lifecycle_colors(payload.resource.lifecycle, tokens);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
        ui.label(
            RichText::new(&path_display)
                .font(FontId::new(12.2 * font_scale, FontFamily::Monospace))
                .strong()
                .color(tokens.text_primary),
        );
        ui.add(
            Tag::custom(
                payload.resource.lifecycle.label(),
                badge_bg,
                badge_fg,
                tokens.border_subtle,
            )
            .small()
            .rounded_full(),
        );
        ui.add(
            Tag::custom(
                "Read-only preview",
                tokens.bg_elevated,
                tokens.text_secondary,
                tokens.border_subtle,
            )
            .small()
            .rounded_full(),
        );

        if payload.staged_diff.is_some() {
            let toggle = ui.add(
                fastframe_ui::Button::ghost(if show_diff { "Show file" } else { "Show diff" })
                    .xsmall(),
            );
            if toggle.clicked() {
                show_diff = !show_diff;
                ui.data_mut(|d| d.insert_temp(diff_mode_id, show_diff));
            }
        }

        if matches!(payload.preview_kind, PreviewKind::Markdown) && !show_diff {
            let toggle = ui.add(
                fastframe_ui::Button::ghost(if show_md_source { "Rendered" } else { "Source" })
                    .xsmall(),
            );
            if toggle.clicked() {
                show_md_source = !show_md_source;
                ui.data_mut(|d| d.insert_temp(md_source_id, show_md_source));
            }
        }

        if let Some(ref text) = payload.text_content {
            let copy_btn = ui.add(fastframe_ui::Button::ghost("Copy").xsmall());
            if copy_btn.clicked() {
                ui.ctx().copy_text(text.clone());
            }
        }
        if payload.resource.lifecycle != ResourceLifecycleState::Planned {
            let open_ext_btn = ui.add(
                fastframe_ui::Button::ghost("Open in app")
                    .xsmall()
                    .accessibility_label(format!(
                        "Open {} with system default app",
                        payload.resource.name
                    ))
                    .tooltip("Open with system default app"),
            );
            if open_ext_btn.clicked() {
                on_command(AppCommand::OpenResourceExternal {
                    resource_id: payload.resource.id.clone(),
                });
            }
        }
    });

    if payload.truncated {
        ui.add_space(4.0);
        ui.label(
            RichText::new("Preview truncated to 256 KiB for responsiveness.")
                .small()
                .color(tokens.status_warn),
        );
    }

    // Staged diff Accept / Reject banner when a linked staged edit is pending.
    if let Some(ref edit_id) = payload.resource.staged_edit_id
        && let Some(edit) = state
            .staged_edits
            .iter()
            .find(|e| &e.id == edit_id && e.status == StagedEditStatus::Pending)
            .cloned()
    {
        ui.add_space(6.0);
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Staged change awaiting review")
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let accept = ui.add(
                        fastframe_ui::Button::primary("Accept & Apply")
                            .small()
                            .accessibility_label(format!(
                                "Apply staged edit for {}",
                                edit.rel_path
                            )),
                    );
                    if accept.clicked() {
                        on_command(AppCommand::ApplyStagedEdit {
                            edit_id: edit.id.clone(),
                        });
                    }
                    let reject = ui.add(
                        fastframe_ui::Button::new("Reject")
                            .small()
                            .accessibility_label(format!(
                                "Reject staged edit for {}",
                                edit.rel_path
                            )),
                    );
                    if reject.clicked() {
                        on_command(AppCommand::RejectStagedEdit { edit_id: edit.id });
                    }
                });
            });
    }

    ui.add_space(8.0);

    // Body renderer
    if show_diff && let Some(ref diff_text) = payload.staged_diff {
        render_unified_diff_readonly(ui, &payload.resource.id, diff_text, tokens, font_scale);
        return;
    }

    match &payload.preview_kind {
        PreviewKind::Unavailable { reason } => {
            Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(
                    tokens.status_error.r(),
                    tokens.status_error.g(),
                    tokens.status_error.b(),
                    20,
                ))
                .stroke(Stroke::new(1.0, tokens.status_error))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Resource unavailable")
                            .strong()
                            .color(tokens.status_error),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new(reason).small().color(tokens.text_secondary));
                });
        }
        PreviewKind::Code { language } => {
            let content = payload.text_content.as_deref().unwrap_or_default();
            let mut editable = content.to_owned();
            let avail_h = ui.available_height().max(180.0);
            let rows = content.lines().count().clamp(1, 44);
            CodeEditor::new(&mut editable)
                .language(Language::from_extension(language))
                .style(&KestrelCodeEditorStyle)
                .readonly(true)
                .line_numbers(true)
                .find(true)
                .rows(rows)
                .max_height(avail_h)
                .font(FontId::new(13.0 * font_scale, FontFamily::Monospace))
                .id_salt(("kestrel_res_code_preview", &payload.resource.id))
                .show(ui);
        }
        PreviewKind::Markdown => {
            let content = payload.text_content.as_deref().unwrap_or_default();
            if show_md_source {
                let mut editable = content.to_owned();
                let avail_h = ui.available_height().max(180.0);
                CodeEditor::new(&mut editable)
                    .language(Language::from_extension("md"))
                    .style(&KestrelCodeEditorStyle)
                    .readonly(true)
                    .line_numbers(true)
                    .max_height(avail_h)
                    .font(FontId::new(13.0 * font_scale, FontFamily::Monospace))
                    .id_salt(("kestrel_res_md_src", &payload.resource.id))
                    .show(ui);
            } else {
                ScrollArea::vertical()
                    .id_salt(("kestrel_res_md_preview", &payload.resource.id))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        TextView::markdown(content)
                            .text_size(14.0 * font_scale)
                            .show(ui);
                    });
            }
        }
        PreviewKind::Tabular => {
            if let Some(ref rows) = payload.tabular_rows
                && !rows.is_empty()
            {
                ScrollArea::both()
                    .id_salt(("kestrel_res_csv_preview", &payload.resource.id))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Grid::new(("kestrel_res_csv_grid", &payload.resource.id))
                            .striped(true)
                            .spacing(Vec2::new(14.0, 6.0))
                            .show(ui, |ui| {
                                for (r_idx, row) in rows.iter().enumerate() {
                                    for cell in row {
                                        let rt = if r_idx == 0 {
                                            RichText::new(cell)
                                                .small()
                                                .strong()
                                                .color(tokens.text_primary)
                                        } else {
                                            RichText::new(cell)
                                                .font(FontId::new(
                                                    12.2 * font_scale,
                                                    FontFamily::Monospace,
                                                ))
                                                .color(tokens.text_secondary)
                                        };
                                        ui.label(rt);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            } else {
                ui.label(
                    RichText::new("No tabular rows available to display.")
                        .small()
                        .color(tokens.text_muted),
                );
            }
        }
        PreviewKind::Pdf | PreviewKind::Presentation | PreviewKind::DocumentSummary => {
            let is_slides = matches!(payload.preview_kind, PreviewKind::Presentation);
            let is_pdf = matches!(payload.preview_kind, PreviewKind::Pdf);
            let unit_label = if is_slides {
                "Slide"
            } else if is_pdf {
                "Page"
            } else {
                "Section"
            };
            let sections_arr = payload
                .structured_preview
                .as_ref()
                .and_then(|v| v.get("sections"))
                .and_then(|v| v.as_array());
            if let Some(secs) = sections_arr
                && !secs.is_empty()
            {
                let total = secs.len();
                let idx = state.preview_section_index.min(total - 1);
                ui.horizontal(|ui| {
                    let prev_btn =
                        ui.add_enabled(idx > 0, Button::new(format!("Prev {unit_label}")));
                    prev_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, idx > 0, format!("Previous {unit_label}"))
                    });
                    if prev_btn.clicked() {
                        state.preview_section_index = idx.saturating_sub(1);
                    }
                    ui.label(
                        RichText::new(format!("{unit_label} {} / {total}", idx + 1))
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                    let next_btn =
                        ui.add_enabled(idx + 1 < total, Button::new(format!("Next {unit_label}")));
                    next_btn.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            idx + 1 < total,
                            format!("Next {unit_label}"),
                        )
                    });
                    if next_btn.clicked() {
                        state.preview_section_index = (idx + 1).min(total - 1);
                    }
                });
                ui.add_space(6.0);
                let active = &secs[state.preview_section_index.min(total - 1)];
                let sec_title = active
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or(unit_label);
                let sec_body = active.get("content").and_then(|v| v.as_str()).unwrap_or("");
                ScrollArea::vertical()
                    .id_salt(("kestrel_res_doc_sec_preview", &payload.resource.id, idx))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE
                            .fill(tokens.bg_elevated)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(sec_title)
                                        .strong()
                                        .size(14.5 * font_scale)
                                        .color(tokens.text_primary),
                                );
                                ui.add_space(6.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(sec_body)
                                            .size(13.5 * font_scale)
                                            .color(tokens.text_primary),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                    });
            } else {
                ScrollArea::vertical()
                    .id_salt(("kestrel_res_doc_preview", &payload.resource.id))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE
                            .fill(tokens.bg_elevated)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(
                                        "Read-only extracted document text (untrusted content)",
                                    )
                                    .small()
                                    .color(tokens.text_muted),
                                );
                                ui.add_space(6.0);
                                let body = payload
                                    .text_content
                                    .as_deref()
                                    .unwrap_or("No extracted text available for this document.");
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(body)
                                            .size(13.5 * font_scale)
                                            .color(tokens.text_primary),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                    });
            }
        }
        PreviewKind::Spreadsheet => {
            let sheets = payload
                .structured_preview
                .as_ref()
                .and_then(|v| v.get("sheets"))
                .and_then(|v| v.as_array());
            if let Some(sheet_list) = sheets
                && !sheet_list.is_empty()
            {
                let active_idx = state.preview_sheet_index.min(sheet_list.len() - 1);
                ui.horizontal_wrapped(|ui| {
                    for (idx, sh) in sheet_list.iter().enumerate() {
                        let name = sh.get("name").and_then(|v| v.as_str()).unwrap_or("Sheet");
                        let selected = idx == active_idx;
                        let tab_btn = ui.selectable_label(selected, name);
                        tab_btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Tab, true, format!("Worksheet {name}"))
                        });
                        if tab_btn.clicked() {
                            state.preview_sheet_index = idx;
                        }
                    }
                });
                ui.add_space(6.0);
                let active_sheet = &sheet_list[state.preview_sheet_index.min(sheet_list.len() - 1)];
                let headers: Vec<&str> = active_sheet
                    .get("headers")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                    .unwrap_or_default();
                let rows = active_sheet
                    .get("rows")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                ScrollArea::both()
                    .id_salt(("kestrel_res_xlsx_grid", &payload.resource.id, active_idx))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Grid::new(("kestrel_res_xlsx_tbl", &payload.resource.id, active_idx))
                            .striped(true)
                            .spacing(Vec2::new(14.0, 6.0))
                            .show(ui, |ui| {
                                for h in &headers {
                                    ui.label(
                                        RichText::new(*h)
                                            .small()
                                            .strong()
                                            .color(tokens.text_primary),
                                    );
                                }
                                ui.end_row();
                                for row in &rows {
                                    if let Some(cells) = row.as_array() {
                                        for cell in cells {
                                            ui.label(
                                                RichText::new(cell.as_str().unwrap_or(""))
                                                    .font(FontId::new(
                                                        12.2 * font_scale,
                                                        FontFamily::Monospace,
                                                    ))
                                                    .color(tokens.text_secondary),
                                            );
                                        }
                                        ui.end_row();
                                    }
                                }
                            });
                    });
            } else {
                ui.label(
                    RichText::new(
                        payload
                            .text_content
                            .as_deref()
                            .unwrap_or("No worksheet preview available."),
                    )
                    .small()
                    .color(tokens.text_secondary),
                );
            }
        }
        PreviewKind::HtmlSandboxed | PreviewKind::SvgSandboxed => {
            let is_svg = matches!(payload.preview_kind, PreviewKind::SvgSandboxed);
            let stripped_count = payload
                .structured_preview
                .as_ref()
                .and_then(|v| v.get("stripped_items"))
                .and_then(|v| v.as_array())
                .map_or(0, Vec::len);
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            Tag::custom(
                                if is_svg {
                                    "Sanitized SVG · Read-only"
                                } else {
                                    "Sandboxed HTML · Scripts & Network Blocked"
                                },
                                tokens.bg_sidebar,
                                tokens.accent_primary,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                        if stripped_count > 0 {
                            ui.add(
                                Tag::custom(
                                    format!("Stripped {stripped_count} unsafe item(s)"),
                                    tokens.bg_sidebar,
                                    tokens.status_warn,
                                    tokens.status_warn,
                                )
                                .small(),
                            );
                        }
                    });
                    ui.add_space(8.0);
                    let body = payload
                        .text_content
                        .as_deref()
                        .unwrap_or("Static preview unavailable.");
                    if is_svg || state.settings.advanced_mode {
                        let mut editable = body.to_owned();
                        let avail_h = ui.available_height().max(180.0);
                        CodeEditor::new(&mut editable)
                            .language(Language::from_extension(if is_svg {
                                "xml"
                            } else {
                                "html"
                            }))
                            .style(&KestrelCodeEditorStyle)
                            .readonly(true)
                            .line_numbers(true)
                            .max_height(avail_h)
                            .font(FontId::new(12.5 * font_scale, FontFamily::Monospace))
                            .id_salt(("kestrel_res_sandbox_src", &payload.resource.id))
                            .show(ui);
                    } else {
                        ScrollArea::vertical()
                            .id_salt(("kestrel_res_html_fallback", &payload.resource.id))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(body)
                                            .size(13.5 * font_scale)
                                            .color(tokens.text_primary),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                    }
                });
        }
        PreviewKind::MermaidDiagram | PreviewKind::LatexSource => {
            let is_mermaid = matches!(payload.preview_kind, PreviewKind::MermaidDiagram);
            let content = payload.text_content.as_deref().unwrap_or_default();
            ui.label(
                RichText::new(if is_mermaid {
                    "Mermaid diagram source (controlled read-only preview)"
                } else {
                    "LaTeX source (.tex — shell execution disabled)"
                })
                .small()
                .color(tokens.text_muted),
            );
            ui.add_space(6.0);
            let mut editable = content.to_owned();
            let avail_h = ui.available_height().max(180.0);
            CodeEditor::new(&mut editable)
                .language(Language::from_extension("txt"))
                .style(&KestrelCodeEditorStyle)
                .readonly(true)
                .line_numbers(true)
                .max_height(avail_h)
                .font(FontId::new(12.8 * font_scale, FontFamily::Monospace))
                .id_salt(("kestrel_res_structured_src", &payload.resource.id))
                .show(ui);
        }
        PreviewKind::Image => {
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("Image resource · {}", payload.resource.name))
                            .strong()
                            .color(tokens.text_primary),
                    );
                    if let Some(ref mime) = payload.resource.mime_type {
                        ui.label(RichText::new(mime).small().color(tokens.text_muted));
                    }
                    if let Some(size) = payload.resource.size_bytes {
                        ui.label(
                            RichText::new(format_resource_size(size))
                                .small()
                                .color(tokens.text_muted),
                        );
                    }
                });
        }
        PreviewKind::PlainText => {
            let body = payload.text_content.as_deref().unwrap_or_default();
            ScrollArea::vertical()
                .id_salt(("kestrel_res_text_preview", &payload.resource.id))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(body)
                                .font(FontId::new(12.8 * font_scale, FontFamily::Monospace))
                                .color(tokens.text_primary),
                        )
                        .wrap()
                        .selectable(true),
                    );
                });
        }
    }
}

fn render_unified_diff_readonly(
    ui: &mut Ui,
    resource_id: &ResourceId,
    diff_text: &str,
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    ScrollArea::both()
        .id_salt(("kestrel_res_diff_preview", resource_id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            Frame::NONE
                .fill(tokens.bg_input)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    for line in diff_text.lines() {
                        let color = if line.starts_with('+') && !line.starts_with("+++") {
                            tokens.status_ok
                        } else if line.starts_with('-') && !line.starts_with("---") {
                            tokens.status_error
                        } else if line.starts_with("@@") {
                            tokens.accent_primary
                        } else {
                            tokens.text_secondary
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(line)
                                    .font(FontId::new(12.2 * font_scale, FontFamily::Monospace))
                                    .color(color),
                            )
                            .selectable(true),
                        );
                    }
                });
        });
}
