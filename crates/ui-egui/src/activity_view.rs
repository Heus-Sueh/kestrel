//! Reusable Real-Time Agent Activity & Tool Activity UI components (`kestrel-ui`).
//!
//! Renders pure [`AgentTaskProjection`] state with zero business logic, zero I/O,
//! zero provider-specific types, full AccessKit labels, and strictly zero idle repaints
//! when no task or tool is actively running.

use std::collections::HashSet;

use egui::{
    Align, Button, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, RichText,
    Role, Sense, Stroke, Ui, Vec2, WidgetInfo,
};
use fastframe_ui::Tag;
use kestrel_core::activity::{
    ActivityState, ActivityStepView, AgentTaskId, AgentTaskProjection, ProgressIndicator,
    ToolActivityView,
};
use kestrel_core::presentation::{
    ApprovalRequestView, DeveloperTraceView, ExecutionErrorView, InferenceMetricsView,
    ToolActivityGroupView, ToolActivityItemView, VisibilityMode, should_auto_expand_group,
};

use crate::icons::{Icon, icon_atom};
use crate::theme::ThemeTokens;

/// Deferred user actions collected while rendering one or more [`AgentTaskProjection`] cards.
#[derive(Debug, Default)]
pub struct ActivityCardActions {
    pub toggle_expand: Option<AgentTaskId>,
    pub cancel_task: Option<AgentTaskId>,
    pub open_staged_diffs: bool,
}

/// Renders one reusable Agent Activity card (Compact View by default + expandable Activity Timeline).
///
/// Reused identically in the main chat stream, `Agent workspace → Activity`, and background tasks.
pub fn render_activity_card(
    ui: &mut Ui,
    task: &AgentTaskProjection,
    expanded: bool,
    tokens: &ThemeTokens,
    font_scale: f32,
    is_rail: bool,
    actions: &mut ActivityCardActions,
) {
    let dark_mode = ui.visuals().dark_mode;
    let border_color = match task.state {
        ActivityState::RequiresApproval => tokens.status_warn,
        ActivityState::Failed => tokens.status_error,
        _ => tokens.border_subtle,
    };

    // Subtract 4px for the 1px card border stroke + rounding so resizable side panels
    // never enter an auto-expansion feedback loop when rendering cards inside a ScrollArea.
    let card_width = (ui.available_width() - 4.0).max(160.0);
    let inner_width = (card_width - 28.0).max(120.0);
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, border_color))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(0))
        .show(ui, |ui| {
            ui.set_max_width(card_width);
            ui.set_width(card_width);

            // 1. Header row (status + state pill + subtitle + duration + Stop + expand toggle)
            Frame::NONE
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_max_width(inner_width);
                    ui.set_width(inner_width);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        render_state_icon(ui, task.state, tokens, 14.0);

                        let title_col_w = (inner_width - 96.0).max(90.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(title_col_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_max_width(title_col_w);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let status_lbl = ui.add(
                                        egui::Label::new(
                                            RichText::new(&task.status_text)
                                                .font(
                                                    fastframe_fonts::Weight::SemiBold
                                                        .font_id(13.5 * font_scale),
                                                )
                                                .color(tokens.text_primary),
                                        )
                                        .wrap(),
                                    );
                                    status_lbl.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::Label,
                                            true,
                                            format!("Agent status: {}", task.status_text),
                                        )
                                    });

                                    render_state_pill(ui, task.state, tokens);
                                });

                                let subtitle = build_task_subtitle(task);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(subtitle)
                                            .size(12.0 * font_scale)
                                            .color(tokens.text_muted),
                                    )
                                    .wrap(),
                                );
                            },
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;

                            let chevron_icon = if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            };
                            let toggle_label = if expanded {
                                format!("Collapse activity details for {}", task.title)
                            } else {
                                format!("Expand activity details for {}", task.title)
                            };
                            let toggle_btn = ui
                                .add(
                                    Button::new(icon_atom(chevron_icon, 14.0, tokens.text_muted))
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(6))
                                        .min_size(Vec2::splat(24.0)),
                                )
                                .on_hover_text(if expanded {
                                    "Hide activity details"
                                } else {
                                    "Show activity details"
                                });
                            toggle_btn.widget_info(|| {
                                WidgetInfo::selected(
                                    Role::Button,
                                    true,
                                    expanded,
                                    toggle_label.clone(),
                                )
                            });
                            if toggle_btn.clicked() {
                                actions.toggle_expand = Some(task.task_id.clone());
                            }

                            if task.state.is_active() {
                                let stop_btn = ui
                                    .add(
                                        Button::new(
                                            RichText::new("Stop")
                                                .size(12.0 * font_scale)
                                                .color(tokens.text_secondary),
                                        )
                                        .fill(tokens.bg_sidebar)
                                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                                        .corner_radius(CornerRadius::same(6))
                                        .min_size(Vec2::new(42.0, 22.0)),
                                    )
                                    .on_hover_text("Cancel this running task");
                                stop_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Stop agent task {}", task.title),
                                    )
                                });
                                if stop_btn.clicked() {
                                    actions.cancel_task = Some(task.task_id.clone());
                                }
                            }

                            if let Some(ms) = task.duration_ms {
                                ui.label(
                                    RichText::new(format_duration_ms(ms))
                                        .font(mono_font(11.5 * font_scale))
                                        .color(tokens.text_muted),
                                );
                            }
                        });
                    });
                });

            // 2. Real progress strip (never fabricated from elapsed time)
            render_progress_strip(ui, task, tokens);

            // 3. Inline approval callout when execution requires user approval
            if task.state == ActivityState::RequiresApproval
                && let Some(pending) = task.approvals.iter().rev().find(|a| !a.resolved)
            {
                Frame::NONE
                    .fill(ThemeTokens::callout_fill(dark_mode))
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(8))
                    .outer_margin(Margin::symmetric(12, 8))
                    .inner_margin(Margin::symmetric(12, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                RichText::new(&pending.title)
                                    .font(
                                        fastframe_fonts::Weight::SemiBold.font_id(13.0 * font_scale),
                                    )
                                    .color(tokens.text_primary),
                            );
                            if !pending.description.is_empty() {
                                ui.label(
                                    RichText::new(&pending.description)
                                        .size(12.0 * font_scale)
                                        .color(tokens.text_secondary),
                                );
                            }
                        });
                    });
            }

            // 4. Compact step checklist (shown when collapsed, active, and plan steps exist)
            if !expanded
                && !is_rail
                && task.state != ActivityState::Completed
                && !task.steps.is_empty()
            {
                ui.separator();
                Frame::NONE
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for step in &task.steps {
                            render_step_row(ui, step, tokens, font_scale);
                        }
                    });
            }

            // 5. Partial results strip (visible even in compact mode when active so users see
            //    intermediate outputs without waiting for final completion)
            if !expanded && !task.partial_results.is_empty() && task.state.is_active() {
                ui.separator();
                Frame::NONE
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        render_partial_results_strip(ui, task, tokens, font_scale, actions);
                    });
            }

            // 6. Expanded Activity Timeline
            if expanded {
                ui.separator();
                Frame::NONE
                    .fill(tokens.bg_sidebar)
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 10.0;

                        if !task.steps.is_empty() {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                ui.label(
                                    RichText::new("Execution steps")
                                        .font(
                                            fastframe_fonts::Weight::SemiBold
                                                .font_id(12.0 * font_scale),
                                        )
                                        .color(tokens.text_secondary),
                                );
                                for step in &task.steps {
                                    render_step_row(ui, step, tokens, font_scale);
                                }
                            });
                        }

                        if !task.tools.is_empty() {
                            render_tools_section(ui, &task.tools, tokens, font_scale, is_rail);
                        }

                        if !task.partial_results.is_empty() {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                ui.label(
                                    RichText::new("Partial results")
                                        .font(
                                            fastframe_fonts::Weight::SemiBold
                                                .font_id(12.0 * font_scale),
                                        )
                                        .color(tokens.text_secondary),
                                );
                                render_partial_results_strip(ui, task, tokens, font_scale, actions);
                            });
                        }

                        if !task.artifacts.is_empty() {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                ui.label(
                                    RichText::new("Artifacts")
                                        .font(
                                            fastframe_fonts::Weight::SemiBold
                                                .font_id(12.0 * font_scale),
                                        )
                                        .color(tokens.text_secondary),
                                );
                                for artifact in &task.artifacts {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.add(
                                            Tag::custom(
                                                if artifact.is_partial {
                                                    "Partial artifact"
                                                } else {
                                                    "Artifact"
                                                },
                                                tokens.bg_elevated,
                                                tokens.text_secondary,
                                                tokens.border_subtle,
                                            )
                                            .small(),
                                        );
                                        ui.label(
                                            RichText::new(&artifact.title)
                                                .font(mono_font(12.0 * font_scale))
                                                .color(tokens.text_primary),
                                        );
                                        if !artifact.summary.is_empty() {
                                            ui.label(
                                                RichText::new(&artifact.summary)
                                                    .size(12.0 * font_scale)
                                                    .color(tokens.text_muted),
                                            );
                                        }
                                        if matches!(
                                            artifact.artifact_kind,
                                            kestrel_core::activity::ArtifactKind::StagedEdit
                                        ) {
                                            let review_btn = ui.add(
                                                fastframe_ui::Button::new("Review diff").small(),
                                            );
                                            review_btn.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::Button,
                                                    true,
                                                    format!("Review diff for {}", artifact.title),
                                                )
                                            });
                                            if review_btn.clicked() {
                                                actions.open_staged_diffs = true;
                                            }
                                        }
                                    });
                                }
                            });
                        }

                        if let Some(ref err) = task.error_message {
                            Frame::NONE
                                .fill(tokens.bg_elevated)
                                .stroke(Stroke::new(1.0, tokens.status_error))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(err)
                                            .size(12.5 * font_scale)
                                            .color(tokens.status_error),
                                    );
                                });
                        } else if task.interrupted_by_restart {
                            ui.label(
                                RichText::new(
                                    "Recovered from previous session — execution was interrupted when Kestrel closed.",
                                )
                                .size(12.0 * font_scale)
                                .color(tokens.text_muted),
                            );
                        } else if task.steps.is_empty()
                            && task.tools.is_empty()
                            && task.partial_results.is_empty()
                            && task.artifacts.is_empty()
                        {
                            ui.label(
                                RichText::new("No tool calls or sub-steps recorded for this turn.")
                                    .size(12.0 * font_scale)
                                    .color(tokens.text_muted),
                            );
                        }
                    });
            }
        });
}

/// Reusable Tool Activity card visualizing one tool invocation's name, description, state,
/// real progress (if reported), duration, and safe result/error summary.
pub fn render_tool_activity_row(
    ui: &mut Ui,
    tool: &ToolActivityView,
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                render_state_icon(ui, tool.state, tokens, 12.0);
                ui.label(
                    RichText::new(short_tool_label(&tool.tool_name))
                        .font(mono_font(12.0 * font_scale))
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    render_state_pill(ui, tool.state, tokens);
                    if let Some(ms) = tool.duration_ms {
                        ui.label(
                            RichText::new(format_duration_ms(ms))
                                .font(mono_font(11.5 * font_scale))
                                .color(tokens.text_muted),
                        );
                    }
                });
            });

            if !tool.description.is_empty() {
                ui.label(
                    RichText::new(&tool.description)
                        .size(12.5 * font_scale)
                        .color(tokens.text_secondary),
                );
            }

            if let Some(ref progress) = tool.progress
                && let Some(frac) = progress.fraction()
            {
                let progress_label = match progress {
                    ProgressIndicator::Determinate {
                        current,
                        total,
                        unit,
                    } => format!("{current} / {total} {unit}"),
                    ProgressIndicator::StepBased { completed, total } => {
                        format!("{completed} / {total} steps")
                    }
                    ProgressIndicator::Indeterminate => String::new(),
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_height(5.0)
                        .fill(tokens.accent_primary),
                );
                if !progress_label.is_empty() {
                    ui.label(
                        RichText::new(progress_label)
                            .font(mono_font(11.0 * font_scale))
                            .color(tokens.text_muted),
                    );
                }
            }

            if let Some(ref summary) = tool.result_summary
                && !summary.is_empty()
            {
                ui.label(
                    RichText::new(summary)
                        .size(12.0 * font_scale)
                        .color(tokens.text_muted),
                );
            }

            if let Some(ref err) = tool.error
                && !err.is_empty()
            {
                ui.label(
                    RichText::new(err)
                        .size(12.0 * font_scale)
                        .color(tokens.status_error),
                );
            }
        });
}

fn render_tools_section(
    ui: &mut Ui,
    tools: &[ToolActivityView],
    tokens: &ThemeTokens,
    font_scale: f32,
    is_rail: bool,
) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(
            RichText::new("Tool activity")
                .font(fastframe_fonts::Weight::SemiBold.font_id(12.0 * font_scale))
                .color(tokens.text_secondary),
        );

        let mut rendered_groups: HashSet<String> = HashSet::new();
        for tool in tools {
            if let Some(ref gid) = tool.parallel_group_id {
                if !rendered_groups.insert(gid.clone()) {
                    continue;
                }
                let group_tools: Vec<&ToolActivityView> = tools
                    .iter()
                    .filter(|t| t.parallel_group_id.as_deref() == Some(gid.as_str()))
                    .collect();
                if group_tools.len() > 1 {
                    Frame::NONE
                        .fill(tokens.bg_canvas)
                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "Running in parallel ({} concurrent tools)",
                                    group_tools.len()
                                ))
                                .size(11.5 * font_scale)
                                .color(tokens.text_muted),
                            );
                            ui.add_space(4.0);
                            if !is_rail && ui.available_width() >= 440.0 && group_tools.len() <= 3 {
                                ui.columns(group_tools.len(), |cols| {
                                    for (col, gtool) in cols.iter_mut().zip(group_tools.iter()) {
                                        render_tool_activity_row(col, gtool, tokens, font_scale);
                                    }
                                });
                            } else {
                                for gtool in group_tools {
                                    render_tool_activity_row(ui, gtool, tokens, font_scale);
                                }
                            }
                        });
                    continue;
                }
            }
            render_tool_activity_row(ui, tool, tokens, font_scale);
        }
    });
}

fn render_step_row(ui: &mut Ui, step: &ActivityStepView, tokens: &ThemeTokens, font_scale: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let dot_color = state_color(step.state, tokens);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 3.5, dot_color);

        let title_color = match step.state {
            ActivityState::Pending | ActivityState::Cancelled => tokens.text_muted,
            _ => tokens.text_primary,
        };
        ui.label(
            RichText::new(&step.title)
                .size(13.0 * font_scale)
                .color(title_color),
        );

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut right_label = step.state.label().to_owned();
            if step.retry_count > 0 {
                right_label.push_str(&format!(" (retried {}×)", step.retry_count));
            }
            if let Some(ms) = step.duration_ms {
                right_label.push_str(&format!(" · {}", format_duration_ms(ms)));
            }
            ui.label(
                RichText::new(right_label)
                    .size(12.0 * font_scale)
                    .color(tokens.text_muted),
            );
        });
    });
}

fn render_partial_results_strip(
    ui: &mut Ui,
    task: &AgentTaskProjection,
    tokens: &ThemeTokens,
    font_scale: f32,
    actions: &mut ActivityCardActions,
) {
    let max_w = ui.available_width().max(140.0);
    ui.vertical(|ui| {
        ui.set_max_width(max_w);
        ui.spacing_mut().item_spacing.y = 6.0;
        for pr in &task.partial_results {
            Frame::NONE
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_max_width((max_w - 16.0).max(120.0));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.add(
                            Tag::custom(
                                format!("Partial · {}", pr.kind.label()),
                                tokens.bg_sidebar,
                                tokens.text_secondary,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                        ui.label(
                            RichText::new(&pr.title)
                                .font(mono_font(12.0 * font_scale))
                                .color(tokens.text_primary),
                        );
                        if !pr.summary.is_empty() {
                            let brief = compact_preview_summary(&pr.summary, 84);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(brief)
                                        .size(12.0 * font_scale)
                                        .color(tokens.text_muted),
                                )
                                .wrap(),
                            );
                        }
                        if matches!(
                            pr.kind,
                            kestrel_core::activity::PartialResultKind::GeneratedFile
                                | kestrel_core::activity::PartialResultKind::ModifiedFile
                        ) && ui.add(fastframe_ui::Button::new("Diff").small()).clicked()
                        {
                            actions.open_staged_diffs = true;
                        }
                    });
                });
        }
    });
}

fn render_progress_strip(ui: &mut Ui, task: &AgentTaskProjection, tokens: &ThemeTokens) {
    if let Some(frac) = task.progress.fraction() {
        let fill = match task.state {
            ActivityState::Completed => tokens.status_ok,
            ActivityState::RequiresApproval => tokens.status_warn,
            ActivityState::Failed => tokens.status_error,
            _ => tokens.accent_primary,
        };
        ui.add(
            egui::ProgressBar::new(frac)
                .desired_width(ui.available_width())
                .desired_height(3.0)
                .corner_radius(CornerRadius::ZERO)
                .fill(fill),
        );
    } else if task.state == ActivityState::Running {
        // Indeterminate bar ONLY while genuinely Running (zero repaints once settled).
        ui.add(
            egui::ProgressBar::new(0.28)
                .desired_width(ui.available_width())
                .desired_height(3.0)
                .corner_radius(CornerRadius::ZERO)
                .fill(tokens.accent_primary)
                .animate(true),
        );
    }
}

fn render_state_icon(ui: &mut Ui, state: ActivityState, tokens: &ThemeTokens, size: f32) {
    match state {
        ActivityState::Running => {
            ui.add(egui::Spinner::new().size(size).color(tokens.accent_primary));
        }
        ActivityState::Completed => {
            ui.add(Icon::CircleCheck.image(tokens.status_ok, size));
        }
        ActivityState::Failed => {
            ui.add(Icon::CircleX.image(tokens.status_error, size));
        }
        ActivityState::RequiresApproval => {
            ui.add(Icon::CircleAlert.image(tokens.status_warn, size));
        }
        ActivityState::Waiting => {
            ui.add(Icon::TemporaryChat.image(tokens.text_secondary, size));
        }
        ActivityState::Cancelled => {
            ui.add(Icon::StopSquare.image(tokens.text_muted, size));
        }
        ActivityState::Pending => {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
            ui.painter().circle_stroke(
                rect.center(),
                size * 0.34,
                Stroke::new(1.5, tokens.text_muted),
            );
        }
    }
}

fn render_state_pill(ui: &mut Ui, state: ActivityState, tokens: &ThemeTokens) {
    let fg = state_color(state, tokens);
    ui.add(Tag::custom(state.label(), tokens.bg_sidebar, fg, tokens.border_subtle).small());
}

fn state_color(state: ActivityState, tokens: &ThemeTokens) -> Color32 {
    match state {
        ActivityState::Running => tokens.accent_primary,
        ActivityState::Completed => tokens.status_ok,
        ActivityState::Failed => tokens.status_error,
        ActivityState::RequiresApproval => tokens.status_warn,
        ActivityState::Waiting => tokens.text_secondary,
        ActivityState::Pending | ActivityState::Cancelled => tokens.text_muted,
    }
}

fn build_task_subtitle(task: &AgentTaskProjection) -> String {
    let mut parts: Vec<String> = vec![task.agent_kind.label().to_owned()];

    match &task.progress {
        ProgressIndicator::StepBased { completed, total } if *total > 0 => {
            let active_step = completed.saturating_add(1).min(*total);
            if task.state == ActivityState::Completed {
                parts.push(format!("{total} steps"));
            } else {
                parts.push(format!("Step {active_step} of {total}"));
            }
        }
        ProgressIndicator::Determinate {
            current,
            total,
            unit,
        } if *total > 0 => {
            parts.push(format!("{current} / {total} {unit}"));
        }
        _ => {}
    }

    let running_tools = task.running_tool_count();
    if running_tools > 1 {
        parts.push(format!("{running_tools} tools in parallel"));
    } else if !task.tools.is_empty() {
        let count = task.tools.len();
        parts.push(format!(
            "{count} {}",
            if count == 1 { "tool" } else { "tools" }
        ));
    }

    if !task.artifacts.is_empty() {
        let count = task.artifacts.len();
        parts.push(format!(
            "{count} {}",
            if count == 1 { "artifact" } else { "artifacts" }
        ));
    }

    parts.join(" · ")
}

fn short_tool_label(name: &str) -> &str {
    name.rsplit_once("__").map_or(name, |(_, short)| short)
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn compact_preview_summary(text: &str, max_chars: usize) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn mono_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Unified, non-redundant activity card rendered from [`ToolActivityGroupView`] across
/// `chat_view.rs`, `agent_panel.rs`, and `activity_page.rs`.
#[allow(clippy::too_many_arguments)]
pub fn render_tool_activity_group(
    ui: &mut Ui,
    group: &ToolActivityGroupView,
    user_expanded: bool,
    mode: VisibilityMode,
    tokens: &ThemeTokens,
    font_scale: f32,
    is_rail: bool,
    actions: &mut ActivityCardActions,
) {
    let expanded = should_auto_expand_group(group, user_expanded);
    let border_color = match group.state {
        ActivityState::RequiresApproval => tokens.status_warn,
        ActivityState::Failed => tokens.status_error,
        _ => tokens.border_subtle,
    };
    let card_width = (ui.available_width() - 4.0).max(160.0);
    let inner_width = (card_width - 24.0).max(120.0);

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, border_color))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(0))
        .show(ui, |ui| {
            ui.set_max_width(card_width);
            ui.set_width(card_width);

            // Single non-redundant header: state icon + summary_label + duration + Stop + chevron.
            Frame::NONE
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_max_width(inner_width);
                    ui.set_width(inner_width);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        render_state_icon(ui, group.state, tokens, 14.0);

                        let title_w = (inner_width - 108.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(title_w, 0.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                let lbl = ui.add(
                                    egui::Label::new(
                                        RichText::new(&group.summary_label)
                                            .font(
                                                fastframe_fonts::Weight::SemiBold
                                                    .font_id(13.0 * font_scale),
                                            )
                                            .color(tokens.text_primary),
                                    )
                                    .truncate(),
                                );
                                lbl.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Label,
                                        true,
                                        format!("Agent status: {}", group.summary_label),
                                    )
                                });
                            },
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let chevron_icon = if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            };
                            let toggle_btn = ui
                                .add(
                                    Button::new(icon_atom(chevron_icon, 14.0, tokens.text_muted))
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(6))
                                        .min_size(Vec2::splat(22.0)),
                                )
                                .on_hover_text(if expanded {
                                    "Hide details"
                                } else {
                                    "Show details"
                                });
                            let toggle_lbl = if expanded {
                                format!("Collapse activity details for {}", group.summary_label)
                            } else {
                                format!("Expand activity details for {}", group.summary_label)
                            };
                            toggle_btn.widget_info(|| {
                                WidgetInfo::selected(
                                    Role::Button,
                                    true,
                                    expanded,
                                    toggle_lbl.clone(),
                                )
                            });
                            if toggle_btn.clicked()
                                && let Some(ref tid) = group.task_id
                            {
                                actions.toggle_expand = Some(tid.clone());
                            }

                            if group.can_stop
                                && let Some(ref tid) = group.task_id
                            {
                                let stop_btn = ui
                                    .add(
                                        Button::new(
                                            RichText::new("Stop")
                                                .size(11.5 * font_scale)
                                                .color(tokens.text_secondary),
                                        )
                                        .fill(tokens.bg_sidebar)
                                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                                        .corner_radius(CornerRadius::same(6))
                                        .min_size(Vec2::new(40.0, 22.0)),
                                    )
                                    .on_hover_text("Cancel this running task");
                                stop_btn.widget_info(|| {
                                    WidgetInfo::labeled(
                                        Role::Button,
                                        true,
                                        format!("Stop agent task {}", group.summary_label),
                                    )
                                });
                                if stop_btn.clicked() {
                                    actions.cancel_task = Some(tid.clone());
                                }
                            }

                            if let Some(ref dur) = group.duration_label {
                                ui.label(
                                    RichText::new(dur)
                                        .font(mono_font(11.5 * font_scale))
                                        .color(tokens.text_muted),
                                );
                            }
                        });
                    });
                });

            if group.state == ActivityState::RequiresApproval {
                Frame::NONE
                    .inner_margin(Margin::symmetric(12, 2))
                    .show(ui, |ui| {
                        render_state_pill(ui, group.state, tokens);
                    });
            }

            if group.interrupted_by_restart {
                Frame::NONE
                    .inner_margin(Margin::symmetric(12, 4))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Interrupted by previous shutdown")
                                .small()
                                .color(tokens.status_warn),
                        );
                    });
            }

            // Compact active step checklist (only while not yet completed so calm chats stay compact).
            if !expanded
                && !is_rail
                && group.state != ActivityState::Completed
                && !group.steps.is_empty()
            {
                ui.separator();
                Frame::NONE
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_width(inner_width);
                        for step in &group.steps {
                            render_step_row(ui, step, tokens, font_scale);
                        }
                    });
            }

            // Partial results strip (clearly labeled Partial · <kind> while task is active).
            if !expanded && !is_rail && !group.partial_results.is_empty() && group.state.is_active()
            {
                ui.separator();
                Frame::NONE
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_max_width(inner_width);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for pr in &group.partial_results {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.add(
                                    Tag::custom(
                                        format!("Partial · {}", pr.kind.label()),
                                        tokens.bg_sidebar,
                                        tokens.text_secondary,
                                        tokens.border_subtle,
                                    )
                                    .small(),
                                );
                                ui.label(
                                    RichText::new(&pr.title)
                                        .small()
                                        .strong()
                                        .color(tokens.text_primary),
                                );
                                ui.label(
                                    RichText::new(&pr.summary)
                                        .small()
                                        .color(tokens.text_secondary),
                                );
                            });
                        }
                    });
            }

            // Expanded details: steps, tool items (grouped by parallel_group_id), partial results, artifacts.
            if expanded {
                ui.separator();
                Frame::NONE
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(inner_width);
                        ui.set_width(inner_width);
                        ui.spacing_mut().item_spacing.y = 6.0;

                        for step in &group.steps {
                            render_step_row(ui, step, tokens, font_scale);
                        }

                        // Group concurrent tool calls sharing the same parallel_group_id.
                        let mut rendered_parallel: HashSet<&str> = HashSet::new();
                        for item in &group.items {
                            if let Some(ref pg) = item.parallel_group_id {
                                if !rendered_parallel.insert(pg.as_str()) {
                                    continue;
                                }
                                let peers: Vec<&ToolActivityItemView> = group
                                    .items
                                    .iter()
                                    .filter(|cand| {
                                        cand.parallel_group_id.as_deref() == Some(pg.as_str())
                                    })
                                    .collect();
                                if peers.len() > 1 {
                                    let any_running = peers.iter().any(|p| p.state.is_active());
                                    let header = if any_running {
                                        format!(
                                            "Running in parallel ({} concurrent tools)",
                                            peers.len()
                                        )
                                    } else {
                                        format!("Parallel group ({} tools)", peers.len())
                                    };
                                    ui.label(
                                        RichText::new(header)
                                            .small()
                                            .strong()
                                            .color(tokens.text_secondary),
                                    );
                                    for peer in peers {
                                        render_tool_item_detail(ui, peer, mode, tokens, font_scale);
                                    }
                                    continue;
                                }
                            }
                            render_tool_item_detail(ui, item, mode, tokens, font_scale);
                        }

                        if !group.partial_results.is_empty() && !is_rail {
                            for pr in &group.partial_results {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(
                                        Tag::custom(
                                            format!("Partial · {}", pr.kind.label()),
                                            tokens.bg_sidebar,
                                            tokens.text_secondary,
                                            tokens.border_subtle,
                                        )
                                        .small(),
                                    );
                                    ui.label(
                                        RichText::new(&pr.title)
                                            .small()
                                            .strong()
                                            .color(tokens.text_primary),
                                    );
                                    ui.label(
                                        RichText::new(&pr.summary)
                                            .small()
                                            .color(tokens.text_secondary),
                                    );
                                });
                            }
                        }

                        if !group.artifacts.is_empty() {
                            ui.label(
                                RichText::new("Artifacts")
                                    .font(
                                        fastframe_fonts::Weight::SemiBold
                                            .font_id(12.0 * font_scale),
                                    )
                                    .color(tokens.text_secondary),
                            );
                            for art in &group.artifacts {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(&art.title)
                                            .small()
                                            .color(tokens.text_primary),
                                    );
                                    ui.label(
                                        RichText::new(&art.summary)
                                            .small()
                                            .color(tokens.text_muted),
                                    );
                                    if matches!(
                                        art.artifact_kind,
                                        kestrel_core::activity::ArtifactKind::StagedEdit
                                    ) && ui
                                        .add(fastframe_ui::Button::new("Review diff").small())
                                        .clicked()
                                    {
                                        actions.open_staged_diffs = true;
                                    }
                                });
                            }
                        }

                        // Concise footer metadata.
                        let count = group.items.len();
                        if count > 0 {
                            let mut meta = format!(
                                "{count} {}",
                                if count == 1 {
                                    "operation"
                                } else {
                                    "operations"
                                }
                            );
                            if let Some(ref dur) = group.duration_label {
                                meta.push_str(" · ");
                                meta.push_str(dur);
                            }
                            ui.label(RichText::new(meta).small().color(tokens.text_muted));
                        }
                    });
            }
        });
}

fn render_tool_item_detail(
    ui: &mut Ui,
    item: &ToolActivityItemView,
    mode: VisibilityMode,
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            render_state_icon(ui, item.state, tokens, 12.5);
            ui.label(
                RichText::new(&item.title)
                    .size(12.5 * font_scale)
                    .color(tokens.text_primary),
            );
            if let Some(ref dur) = item.duration_label {
                ui.label(
                    RichText::new(dur)
                        .font(mono_font(11.0 * font_scale))
                        .color(tokens.text_muted),
                );
            }
            if let Some(ref pg) = item.parallel_group_id {
                ui.label(
                    RichText::new(format!("parallel:{pg}"))
                        .font(mono_font(10.5 * font_scale))
                        .color(tokens.text_muted),
                );
            }
        });
        if !item.description.trim().is_empty() {
            ui.label(
                RichText::new(&item.description)
                    .small()
                    .color(tokens.text_secondary),
            );
        }
        if let Some(ref out) = item.output_summary {
            let trimmed = compact_preview_summary(out, 400);
            if !trimmed.is_empty() {
                ui.label(RichText::new(trimmed).small().color(tokens.text_muted));
            }
        }
        if let Some(ref err) = item.error {
            ui.label(
                RichText::new(format!("{} — {}", err.headline, err.what_happened))
                    .small()
                    .color(tokens.status_error),
            );
            if mode == VisibilityMode::Advanced
                && let Some(ref tech) = err.technical_details
            {
                ui.label(
                    RichText::new(tech)
                        .font(mono_font(11.0 * font_scale))
                        .color(tokens.text_muted),
                );
            }
        }
        if mode == VisibilityMode::Advanced {
            if let Some(ref raw_name) = item.raw_tool_name {
                let id_part = item.tool_call_id.as_deref().unwrap_or("-");
                ui.label(
                    RichText::new(format!("tool={raw_name} id={id_part}"))
                        .font(mono_font(11.0 * font_scale))
                        .color(tokens.text_muted),
                );
            }
            if let Some(ref raw_args) = item.raw_args_json {
                let snippet = compact_preview_summary(raw_args, 400);
                ui.label(
                    RichText::new(snippet)
                        .font(mono_font(11.0 * font_scale))
                        .color(tokens.text_secondary),
                );
            }
        }
    });
}

/// Non-collapsed read-only status callout displayed inline in chat when an approval is pending.
/// Interactive Allow/Deny controls remain in the blocking modal (`app.rs`).
pub fn render_approval_status_card(
    ui: &mut Ui,
    approval: &ApprovalRequestView,
    mode: VisibilityMode,
    tokens: &ThemeTokens,
    font_scale: f32,
) {
    let dark_mode = ui.visuals().dark_mode;
    Frame::NONE
        .fill(ThemeTokens::callout_fill(dark_mode))
        .stroke(Stroke::new(1.0, tokens.status_warn))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(Icon::CircleAlert.image(tokens.status_warn, 14.0));
                ui.label(
                    RichText::new("Waiting for your approval")
                        .font(fastframe_fonts::Weight::SemiBold.font_id(12.5 * font_scale))
                        .color(tokens.status_warn),
                );
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(&approval.title)
                    .size(13.0 * font_scale)
                    .color(tokens.text_primary),
            );
            if !approval.description.trim().is_empty() {
                ui.label(
                    RichText::new(&approval.description)
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            if mode == VisibilityMode::Advanced
                && let Some(ref call_id) = approval.tool_call_id
            {
                ui.label(
                    RichText::new(format!(
                        "approval_id={} call_id={call_id}",
                        approval.approval_id
                    ))
                    .font(mono_font(11.0 * font_scale))
                    .color(tokens.text_muted),
                );
            }
        });
}

/// Deferred user actions returned by [`render_execution_error_card`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionErrorAction {
    pub retry: bool,
    pub copy_diagnostics: bool,
}

/// Plain-language error card hiding raw error codes/payloads in Simple Mode.
pub fn render_execution_error_card(
    ui: &mut Ui,
    error: &ExecutionErrorView,
    mode: VisibilityMode,
    tokens: &ThemeTokens,
    font_scale: f32,
    can_retry: bool,
) -> ExecutionErrorAction {
    let mut action = ExecutionErrorAction::default();
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.status_error))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(&error.headline)
                    .font(fastframe_fonts::Weight::SemiBold.font_id(13.0 * font_scale))
                    .color(tokens.status_error),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(&error.what_happened)
                    .small()
                    .color(tokens.text_primary),
            );
            if mode == VisibilityMode::Advanced
                && let Some(ref tech) = error.technical_details
            {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(tech)
                        .font(mono_font(11.0 * font_scale))
                        .color(tokens.text_muted),
                );
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let retry_lbl = error.recovery_label.as_deref().unwrap_or("Retry");
                let retry_btn = ui.add_enabled(can_retry, Button::new(retry_lbl).small());
                if retry_btn.clicked() {
                    action.retry = true;
                }
                if mode == VisibilityMode::Advanced
                    && ui
                        .add(fastframe_ui::Button::new("Copy Diagnostics").small())
                        .clicked()
                {
                    action.copy_diagnostics = true;
                }
            });
        });
    action
}

/// Inference telemetry row shown strictly in `VisibilityMode::Advanced`.
pub fn render_inference_metrics_panel(
    ui: &mut Ui,
    metrics: &InferenceMetricsView,
    tokens: &ThemeTokens,
) {
    let mut parts = Vec::new();
    if let Some(ref mid) = metrics.model_id {
        parts.push(mid.as_str().to_owned());
    }
    if let Some(tps) = metrics.tokens_per_second
        && tps > 0.0
    {
        parts.push(format!("{tps:.1} tok/s"));
    }
    if let Some(p) = metrics.prompt_tokens {
        if let Some(c) = metrics.completion_tokens {
            parts.push(format!("{p} prompt / {c} completion"));
        } else {
            parts.push(format!("{p} prompt"));
        }
    } else if let Some(c) = metrics.completion_tokens {
        parts.push(format!("{c} completion"));
    }
    if let Some(dur) = metrics.total_duration_ms {
        parts.push(format_duration_ms(dur));
    }
    if !parts.is_empty() {
        ui.label(
            RichText::new(parts.join(" · "))
                .font(mono_font(11.0))
                .color(tokens.text_muted),
        );
    }
}

/// Developer trace line shown strictly in `VisibilityMode::Advanced`.
pub fn render_developer_trace_panel(ui: &mut Ui, trace: &DeveloperTraceView, tokens: &ThemeTokens) {
    let mut line = format!(
        "task={} seq={} events={}",
        trace.task_id.as_str(),
        trace.last_sequence,
        trace.timeline_event_count
    );
    if let Some(ref code) = trace.raw_error_code {
        line.push_str(&format!(" error={code}"));
    }
    ui.label(
        RichText::new(line)
            .font(mono_font(10.5))
            .color(tokens.text_muted),
    );
}
