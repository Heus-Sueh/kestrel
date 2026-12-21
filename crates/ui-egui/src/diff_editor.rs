//! Integrated read-and-review Diff Editor rendered inside the Agent Workspace panel.
//!
//! Pure UI component: performs zero disk I/O and never applies changes on open or inspection.
//! All mutations dispatch explicit [`AppCommand`]s only on user clicks.

use egui::accesskit::Role;
use egui::{
    Align, Button, Color32, CornerRadius, Frame, Id, Label, Layout, Margin, RichText, ScrollArea,
    Stroke, Ui, WidgetInfo,
};
use fastframe_ui::{Button as FfButton, Tag};
use kestrel_core::domain::{StagedEdit, StagedEditStatus};
use kestrel_core::events::AppCommand;

use crate::state::{DiffViewMode, UiViewState};
use crate::theme::ThemeTokens;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiDiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone)]
struct UiDiffLine {
    kind: UiDiffLineKind,
    old_line: Option<usize>,
    new_line: Option<usize>,
    text: String,
}

#[derive(Debug, Clone)]
struct UiDiffHunk {
    index: usize,
    header: String,
    lines: Vec<UiDiffLine>,
    added: usize,
    removed: usize,
}

fn parse_hunks(unified_diff: &str) -> Vec<UiDiffHunk> {
    let mut hunks = Vec::new();
    let mut current: Option<UiDiffHunk> = None;
    let mut old_ln = 0usize;
    let mut new_ln = 0usize;

    for raw in unified_diff.lines() {
        if raw.starts_with("--- ") || raw.starts_with("+++ ") {
            continue;
        }
        if let Some((os, ns)) = parse_hunk_starts(raw) {
            if let Some(h) = current.take() {
                hunks.push(h);
            }
            old_ln = os;
            new_ln = ns;
            current = Some(UiDiffHunk {
                index: hunks.len(),
                header: raw.to_owned(),
                lines: Vec::new(),
                added: 0,
                removed: 0,
            });
            continue;
        }
        if let Some(h) = current.as_mut() {
            if let Some(rest) = raw.strip_prefix('+') {
                h.lines.push(UiDiffLine {
                    kind: UiDiffLineKind::Added,
                    old_line: None,
                    new_line: Some(new_ln),
                    text: rest.to_owned(),
                });
                h.added += 1;
                new_ln += 1;
            } else if let Some(rest) = raw.strip_prefix('-') {
                h.lines.push(UiDiffLine {
                    kind: UiDiffLineKind::Removed,
                    old_line: Some(old_ln),
                    new_line: None,
                    text: rest.to_owned(),
                });
                h.removed += 1;
                old_ln += 1;
            } else if let Some(rest) = raw.strip_prefix(' ') {
                h.lines.push(UiDiffLine {
                    kind: UiDiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    text: rest.to_owned(),
                });
                old_ln += 1;
                new_ln += 1;
            }
        }
    }
    if let Some(h) = current {
        hunks.push(h);
    }
    hunks
}

fn parse_hunk_starts(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let end = rest.find(" @@")?;
    let body = &rest[..end];
    let (old_part, new_part) = body.split_once(" +")?;
    let os = old_part
        .split_once(',')
        .map_or(old_part, |(s, _)| s)
        .parse()
        .ok()?;
    let ns = new_part
        .split_once(',')
        .map_or(new_part, |(s, _)| s)
        .parse()
        .ok()?;
    Some((os, ns))
}

fn is_binary_office_path(rel_path: &str) -> bool {
    let ext = rel_path
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(ext.as_str(), "docx" | "xlsx" | "xls" | "pptx" | "pdf")
}

/// Renders the integrated Diff Editor inside the Agent Workspace right pane for `edit`.
pub fn render_workspace_diff_editor(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    edit: &StagedEdit,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let hunks = parse_hunks(&edit.unified_diff);
    let total_added: usize = hunks.iter().map(|h| h.added).sum();
    let total_removed: usize = hunks.iter().map(|h| h.removed).sum();
    let is_pending = matches!(
        edit.status,
        StagedEditStatus::Pending | StagedEditStatus::Accepted
    );

    // 1. Header: filename + Close diff on row 1, status badge + stats + actions on row 2.
    // Separate rows avoid right_to_left colliding with left-side widgets inside horizontal_wrapped.
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let close_btn = ui.add(
                Button::new(
                    RichText::new("Close diff")
                        .small()
                        .color(tokens.text_secondary),
                )
                .frame(false),
            );
            close_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close diff view"));
            if close_btn.clicked() {
                state.staged_diff_selected_edit = None;
            }

            ui.add_space(8.0);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let file_name = edit.rel_path.rsplit('/').next().unwrap_or(&edit.rel_path);
                ui.add(
                    Label::new(RichText::new(file_name).strong().color(tokens.text_primary))
                        .truncate(),
                )
                .on_hover_text(&edit.rel_path);
            });
        });
    });

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
        let (status_bg, status_fg) = status_badge_colors(edit.status, tokens, dark_mode);
        ui.add(
            Tag::custom(
                edit.status.label(),
                status_bg,
                status_fg,
                tokens.border_subtle,
            )
            .small(),
        );

        if total_added > 0 || total_removed > 0 {
            ui.label(
                RichText::new(format!("+{total_added}"))
                    .monospace()
                    .small()
                    .color(tokens.status_ok),
            );
            ui.label(
                RichText::new(format!("-{total_removed}"))
                    .monospace()
                    .small()
                    .color(tokens.status_error),
            );
        }

        if is_pending {
            let accept_btn = ui.add(FfButton::primary("Accept & Apply").small());
            accept_btn.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    format!("Accept and apply staged edit for {}", edit.rel_path),
                )
            });
            if accept_btn.clicked() {
                on_command(AppCommand::ApplyStagedEdit {
                    edit_id: edit.id.clone(),
                });
            }

            let reject_btn = ui.add(FfButton::new("Reject").small());
            reject_btn.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    format!("Reject staged edit for {}", edit.rel_path),
                )
            });
            if reject_btn.clicked() {
                on_command(AppCommand::RejectStagedEdit {
                    edit_id: edit.id.clone(),
                });
            }
        } else if edit.status == StagedEditStatus::Applied {
            let rollback_btn = ui.add(FfButton::new("Rollback").small());
            rollback_btn.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    format!("Rollback applied edit for {}", edit.rel_path),
                )
            });
            if rollback_btn.clicked() {
                on_command(AppCommand::RollbackStagedEdit {
                    edit_id: edit.id.clone(),
                });
            }
        }
    });

    if !edit.description.trim().is_empty() {
        ui.add_space(6.0);
        ui.add(
            Label::new(
                RichText::new(&edit.description)
                    .small()
                    .color(tokens.text_secondary),
            )
            .wrap(),
        );
    }

    if edit.status == StagedEditStatus::Conflict {
        ui.add_space(6.0);
        Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(239, 68, 68, 22))
            .stroke(Stroke::new(1.0, tokens.status_error))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(
                    Label::new(
                        RichText::new(
                            "Conflict detected: this file changed on disk since the edit was staged. Review carefully or ask the agent to regenerate.",
                        )
                        .small()
                        .color(tokens.status_error),
                    )
                    .wrap(),
                );
            });
    }

    // 2. Format-aware structural summary for binary/structured documents (never raw binary text diff).
    if edit.structural_diff_summary.is_some() || is_binary_office_path(&edit.rel_path) {
        ui.add_space(10.0);
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Structured Document Diff")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(6.0);
                let summary = edit.structural_diff_summary.as_deref().unwrap_or(
                    "Binary document changes are reviewed structurally rather than as raw text lines.",
                );
                ScrollArea::vertical()
                    .id_salt(Id::unique(("kestrel_struct_diff_scroll", edit.id.as_str())))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            Label::new(RichText::new(summary).color(tokens.text_secondary)).wrap(),
                        );
                    });
            });
        return;
    }

    ui.add_space(6.0);

    // 3. Segmented diff view mode bar: Side-by-side | Inline | Original | Proposed.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for mode in [
            DiffViewMode::SideBySide,
            DiffViewMode::Inline,
            DiffViewMode::Original,
            DiffViewMode::Proposed,
        ] {
            let active = state.diff_view_mode == mode;
            let fill = if active {
                ThemeTokens::surface_selected(dark_mode)
            } else {
                tokens.bg_input
            };
            let fg = if active {
                tokens.accent_primary
            } else {
                tokens.text_secondary
            };
            let btn = ui.add(
                Button::new(RichText::new(mode.label()).small().color(fg))
                    .fill(fill)
                    .stroke(Stroke::new(
                        1.0,
                        if active {
                            tokens.accent_primary
                        } else {
                            tokens.border_subtle
                        },
                    ))
                    .corner_radius(CornerRadius::same(6)),
            );
            btn.widget_info(|| {
                WidgetInfo::selected(
                    Role::Tab,
                    true,
                    active,
                    format!("{} diff view", mode.label()),
                )
            });
            if btn.clicked() {
                state.diff_view_mode = mode;
            }
        }
    });

    ui.add_space(6.0);

    // 4. Diff body scroll area.
    let add_bg = if dark_mode {
        Color32::from_rgba_unmultiplied(34, 197, 94, 28)
    } else {
        Color32::from_rgba_unmultiplied(22, 163, 74, 24)
    };
    let del_bg = if dark_mode {
        Color32::from_rgba_unmultiplied(239, 68, 68, 30)
    } else {
        Color32::from_rgba_unmultiplied(220, 38, 38, 22)
    };

    ScrollArea::both()
        .id_salt(Id::unique((
            "kestrel_workspace_diff_scroll",
            edit.id.as_str(),
            state.diff_view_mode,
        )))
        .auto_shrink([false, false])
        .show(ui, |ui| match state.diff_view_mode {
            DiffViewMode::Original => {
                render_plain_numbered_text(
                    ui,
                    &edit.original_content,
                    "(New file — empty original)",
                    tokens,
                );
            }
            DiffViewMode::Proposed => {
                render_plain_numbered_text(ui, &edit.proposed_content, "(Empty file)", tokens);
            }
            DiffViewMode::Inline => {
                if hunks.is_empty() {
                    ui.label(
                        RichText::new("No textual line differences.")
                            .small()
                            .color(tokens.text_secondary),
                    );
                } else {
                    for hunk in &hunks {
                        render_hunk_card(
                            ui, edit, hunk, is_pending, false, add_bg, del_bg, tokens, on_command,
                        );
                        ui.add_space(8.0);
                    }
                }
            }
            DiffViewMode::SideBySide => {
                if hunks.is_empty() {
                    ui.label(
                        RichText::new("No textual line differences.")
                            .small()
                            .color(tokens.text_secondary),
                    );
                } else {
                    for hunk in &hunks {
                        render_hunk_card(
                            ui, edit, hunk, is_pending, true, add_bg, del_bg, tokens, on_command,
                        );
                        ui.add_space(8.0);
                    }
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn render_hunk_card(
    ui: &mut Ui,
    edit: &StagedEdit,
    hunk: &UiDiffHunk,
    is_pending: bool,
    side_by_side: bool,
    add_bg: Color32,
    del_bg: Color32,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Hunk header with hunk-level Accept / Reject buttons.
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(&hunk.header)
                        .monospace()
                        .small()
                        .color(tokens.text_muted),
                );
                if is_pending {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let rej = ui.add(
                            Button::new(
                                RichText::new("Reject Hunk")
                                    .small()
                                    .color(tokens.text_secondary),
                            )
                            .fill(tokens.bg_input)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(6)),
                        );
                        rej.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Reject hunk {} in {}", hunk.index + 1, edit.rel_path),
                            )
                        });
                        if rej.clicked() {
                            on_command(AppCommand::ApplyStagedHunk {
                                edit_id: edit.id.clone(),
                                hunk_index: hunk.index,
                                accept: false,
                            });
                        }

                        let acc = ui.add(
                            Button::new(
                                RichText::new("Accept Hunk").small().color(tokens.status_ok),
                            )
                            .fill(tokens.bg_input)
                            .stroke(Stroke::new(1.0, tokens.status_ok))
                            .corner_radius(CornerRadius::same(6)),
                        );
                        acc.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                true,
                                format!("Accept hunk {} in {}", hunk.index + 1, edit.rel_path),
                            )
                        });
                        if acc.clicked() {
                            on_command(AppCommand::ApplyStagedHunk {
                                edit_id: edit.id.clone(),
                                hunk_index: hunk.index,
                                accept: true,
                            });
                        }
                    });
                }
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);

            if side_by_side {
                render_hunk_side_by_side(ui, hunk, add_bg, del_bg, tokens);
            } else {
                render_hunk_inline(ui, hunk, add_bg, del_bg, tokens);
            }
        });
}

fn render_hunk_inline(
    ui: &mut Ui,
    hunk: &UiDiffHunk,
    add_bg: Color32,
    del_bg: Color32,
    tokens: &ThemeTokens,
) {
    for line in &hunk.lines {
        let (bg, prefix, fg) = match line.kind {
            UiDiffLineKind::Added => (add_bg, "+", tokens.text_primary),
            UiDiffLineKind::Removed => (del_bg, "-", tokens.text_primary),
            UiDiffLineKind::Context => (Color32::TRANSPARENT, " ", tokens.text_secondary),
        };
        Frame::NONE
            .fill(bg)
            .inner_margin(Margin::symmetric(4, 1))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let old_s = line
                        .old_line
                        .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                    let new_s = line
                        .new_line
                        .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                    ui.label(
                        RichText::new(format!("{old_s} {new_s} {prefix}"))
                            .monospace()
                            .small()
                            .color(tokens.text_muted),
                    );
                    ui.add(
                        Label::new(RichText::new(&line.text).monospace().small().color(fg))
                            .selectable(true),
                    );
                });
            });
    }
}

fn render_hunk_side_by_side(
    ui: &mut Ui,
    hunk: &UiDiffHunk,
    add_bg: Color32,
    del_bg: Color32,
    tokens: &ThemeTokens,
) {
    // Pair contiguous Removed + Added lines side-by-side cleanly.
    let mut rows: Vec<(Option<&UiDiffLine>, Option<&UiDiffLine>)> = Vec::new();
    let mut i = 0usize;
    while i < hunk.lines.len() {
        match hunk.lines[i].kind {
            UiDiffLineKind::Context => {
                rows.push((Some(&hunk.lines[i]), Some(&hunk.lines[i])));
                i += 1;
            }
            UiDiffLineKind::Removed => {
                let mut removed = Vec::new();
                while i < hunk.lines.len() && hunk.lines[i].kind == UiDiffLineKind::Removed {
                    removed.push(&hunk.lines[i]);
                    i += 1;
                }
                let mut added = Vec::new();
                while i < hunk.lines.len() && hunk.lines[i].kind == UiDiffLineKind::Added {
                    added.push(&hunk.lines[i]);
                    i += 1;
                }
                let max_len = removed.len().max(added.len());
                for idx in 0..max_len {
                    rows.push((removed.get(idx).copied(), added.get(idx).copied()));
                }
            }
            UiDiffLineKind::Added => {
                rows.push((None, Some(&hunk.lines[i])));
                i += 1;
            }
        }
    }

    let half_w = ((ui.available_width() - 10.0) * 0.5).max(120.0);
    for (left, right) in rows {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // Left (Original / Removed)
            let left_bg = match left.map(|l| l.kind) {
                Some(UiDiffLineKind::Removed) => del_bg,
                _ => Color32::TRANSPARENT,
            };
            Frame::NONE
                .fill(left_bg)
                .inner_margin(Margin::symmetric(4, 1))
                .show(ui, |ui| {
                    ui.set_width(half_w);
                    if let Some(l) = left {
                        let ln = l
                            .old_line
                            .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                        let sym = if l.kind == UiDiffLineKind::Removed {
                            "-"
                        } else {
                            " "
                        };
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{ln} {sym}"))
                                    .monospace()
                                    .small()
                                    .color(tokens.text_muted),
                            );
                            ui.add(
                                Label::new(RichText::new(&l.text).monospace().small().color(
                                    if l.kind == UiDiffLineKind::Removed {
                                        tokens.text_primary
                                    } else {
                                        tokens.text_secondary
                                    },
                                ))
                                .selectable(true),
                            );
                        });
                    } else {
                        ui.label(RichText::new(" ").monospace().small());
                    }
                });

            // Right (Proposed / Added)
            let right_bg = match right.map(|r| r.kind) {
                Some(UiDiffLineKind::Added) => add_bg,
                _ => Color32::TRANSPARENT,
            };
            Frame::NONE
                .fill(right_bg)
                .inner_margin(Margin::symmetric(4, 1))
                .show(ui, |ui| {
                    ui.set_width(half_w);
                    if let Some(r) = right {
                        let ln = r
                            .new_line
                            .map_or_else(|| "    ".to_owned(), |n| format!("{n:>4}"));
                        let sym = if r.kind == UiDiffLineKind::Added {
                            "+"
                        } else {
                            " "
                        };
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{ln} {sym}"))
                                    .monospace()
                                    .small()
                                    .color(tokens.text_muted),
                            );
                            ui.add(
                                Label::new(RichText::new(&r.text).monospace().small().color(
                                    if r.kind == UiDiffLineKind::Added {
                                        tokens.text_primary
                                    } else {
                                        tokens.text_secondary
                                    },
                                ))
                                .selectable(true),
                            );
                        });
                    } else {
                        ui.label(RichText::new(" ").monospace().small());
                    }
                });
        });
    }
}

fn render_plain_numbered_text(ui: &mut Ui, content: &str, empty_msg: &str, tokens: &ThemeTokens) {
    if content.is_empty() {
        ui.label(RichText::new(empty_msg).small().color(tokens.text_muted));
        return;
    }
    for (idx, line) in content.lines().enumerate() {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{:>4}", idx + 1))
                    .monospace()
                    .small()
                    .color(tokens.text_muted),
            );
            ui.add(
                Label::new(
                    RichText::new(line)
                        .monospace()
                        .small()
                        .color(tokens.text_primary),
                )
                .selectable(true),
            );
        });
    }
}

pub(crate) fn status_badge_colors(
    status: StagedEditStatus,
    tokens: &ThemeTokens,
    dark_mode: bool,
) -> (Color32, Color32) {
    match status {
        StagedEditStatus::Pending | StagedEditStatus::Accepted => (
            Color32::from_rgba_unmultiplied(245, 158, 11, if dark_mode { 36 } else { 28 }),
            tokens.status_warn,
        ),
        StagedEditStatus::Applied => (
            Color32::from_rgba_unmultiplied(34, 197, 94, if dark_mode { 36 } else { 28 }),
            tokens.status_ok,
        ),
        StagedEditStatus::Rejected | StagedEditStatus::RolledBack => {
            (tokens.bg_elevated, tokens.text_muted)
        }
        StagedEditStatus::Conflict => (
            Color32::from_rgba_unmultiplied(239, 68, 68, if dark_mode { 36 } else { 28 }),
            tokens.status_error,
        ),
    }
}
