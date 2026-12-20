//! Plan Mode UX component integrated cleanly inside Kestrel's Chat view.
//!
//! Renders all four primary Plan Mode interaction states (`Planning` / `Clarifying`, `Review`,
//! `Executing` / `Paused` / `Interrupted`, and `Completed` / `Failed` / `Cancelled`) with:
//! - Collapsed step cards by default (expanding details on demand).
//! - Inline step editing, dependency-safe reordering, step removal protection, and requirement addition.
//! - Revision-specific approval (`Approve & Execute`) gated by `PlanValidator::validate`.
//! - Shared Resource Registry integration distinguishing clickable existing resources from dashed planned files.
//! - Zero idle repaints when settled.

use egui::{
    Align, Button, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, ProgressBar,
    RichText, Role, Stroke, TextEdit, Ui, Vec2, WidgetInfo,
};
use fastframe_ui::Tag;
use kestrel_core::events::AppCommand;
use kestrel_core::plan_mode::{
    ExecutionPlan, PlanItemStatus, PlanLifecycleState, PlanOperationClass, PlanValidator,
};
use kestrel_core::resources::ResourceLifecycleState;

use crate::resource_view::render_inline_resource_chip;
use crate::state::UiViewState;
use crate::theme::ThemeTokens;

/// Renders the active conversation's [`ExecutionPlan`] card directly inside the Chat column.
pub fn render_execution_plan_card(
    ui: &mut Ui,
    plan: &ExecutionPlan,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let card_w = ui.available_width().clamp(260.0, 760.0);
    let validation_errors = PlanValidator::validate(plan);

    let (state_fg, state_bg) = plan_state_colors(plan.state, tokens);
    let approval_tag = if plan.approved_revision == Some(plan.revision) {
        (
            format!("Approved · Rev {}", plan.revision),
            tokens.status_ok,
            soft_tint(tokens.status_ok, 26),
        )
    } else {
        (
            format!("Unapproved · Rev {}", plan.revision),
            tokens.status_warn,
            soft_tint(tokens.status_warn, 28),
        )
    };

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_width((card_w - 32.0).max(200.0));
            ui.set_max_width((card_w - 32.0).max(200.0));

            // ── Header ────────────────────────────────────────────────────────────────────────
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                if plan.state == PlanLifecycleState::Planning {
                    ui.spinner();
                }
                ui.label(
                    RichText::new(&plan.title)
                        .font(fastframe_fonts::Weight::SemiBold.font_id(15.0 * font_scale))
                        .color(tokens.text_primary),
                );
                ui.add(
                    Tag::custom(approval_tag.0, approval_tag.2, approval_tag.1, tokens.border_subtle)
                        .small()
                        .rounded_full(),
                );
                ui.add(
                    Tag::custom(plan.state.label(), state_bg, state_fg, tokens.border_subtle)
                        .small()
                        .rounded_full(),
                );
                ui.add(
                    Tag::custom(
                        format!("{} steps", plan.steps.len()),
                        tokens.bg_input,
                        tokens.text_secondary,
                        tokens.border_subtle,
                    )
                    .small()
                    .rounded_full(),
                );
            });

            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(&plan.objective)
                        .size(13.5 * font_scale)
                        .color(tokens.text_secondary),
                )
                .wrap(),
            );

            if !plan.summary.trim().is_empty() && plan.summary.trim() != plan.objective.trim() {
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&plan.summary)
                            .small()
                            .color(tokens.text_muted),
                    )
                    .wrap(),
                );
            }

            if let Some(ref impact) = plan.estimated_impact {
                ui.add_space(3.0);
                ui.label(
                    RichText::new(format!("Estimated impact: {impact}"))
                        .small()
                        .color(tokens.text_muted),
                );
            }

            // ── Planning read-only notice ────────────────────────────────────────────────────
            if plan.state == PlanLifecycleState::Planning {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Planning in read-only mode — protected file edits and commands stay locked until you approve the plan.",
                    )
                    .small()
                    .color(tokens.text_secondary),
                );
            }

            // ── Clarification Questions (Section 3) ──────────────────────────────────────────
            if !plan.clarifications.is_empty() {
                ui.add_space(10.0);
                render_clarifications_section(ui, plan, state, tokens, font_scale, on_command);
            }

            // ── Execution Progress Strip (Progressive Checklist UI — Task 96410 §3E) ────────
            {
                let (completed, total_steps) =
                    kestrel_core::state_store::ExecutionStateEngine::progress_counts(plan);
                let total_denom = total_steps.max(1);
                let frac = completed as f32 / total_denom as f32;
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if plan.state == PlanLifecycleState::Executing {
                        ui.spinner();
                    }
                    let caption = match plan.state {
                        PlanLifecycleState::Executing => {
                            format!("{completed} of {total_steps} steps completed")
                        }
                        PlanLifecycleState::Paused => {
                            format!("Paused · {completed} of {total_steps} steps completed")
                        }
                        PlanLifecycleState::Interrupted => {
                            format!(
                                "Recovered · {completed} of {total_steps} steps completed (non-idempotent protected)"
                            )
                        }
                        _ => format!("{completed} of {total_steps} steps completed"),
                    };
                    ui.label(
                        RichText::new(caption)
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                });
                ui.add_space(4.0);
                ui.add(
                    ProgressBar::new(frac)
                        .desired_width(ui.available_width())
                        .desired_height(5.0),
                );
                // Expandable Advanced / Inspector drawer keeping raw DAG IDs, dependencies,
                // and graph revision versions out of the default clean checklist view.
                let inspector_open = state.expanded_plan_dag_inspectors.contains(&plan.id);
                let insp_label = if inspector_open {
                    "Hide Advanced / Inspector"
                } else {
                    "Advanced / Inspector"
                };
                ui.add_space(4.0);
                let insp_btn = ui.add(
                    Button::new(RichText::new(insp_label).small().color(tokens.text_muted))
                        .frame(false),
                );
                insp_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        "Toggle DAG Advanced Inspector",
                    )
                });
                if insp_btn.clicked() {
                    if inspector_open {
                        state.expanded_plan_dag_inspectors.remove(&plan.id);
                    } else {
                        state.expanded_plan_dag_inspectors.insert(plan.id.clone());
                    }
                }
                if inspector_open {
                    Frame::NONE
                        .fill(tokens.bg_sidebar)
                        .stroke(Stroke::new(1.0, tokens.border_subtle))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "Plan ID: {} · Graph Version: v{} · Approved Rev: {:?}",
                                    plan.id.as_str(),
                                    plan.revision,
                                    plan.approved_revision
                                ))
                                .monospace()
                                .small()
                                .color(tokens.text_secondary),
                            );
                            for step in &plan.steps {
                                let deps = if step.depends_on.is_empty() {
                                    "none".to_owned()
                                } else {
                                    step.depends_on.join(", ")
                                };
                                let ev = if step.evidence.is_empty() {
                                    "none".to_owned()
                                } else {
                                    step.evidence
                                        .iter()
                                        .map(|e| e.short_label())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "  {} [{}] deps=[{deps}] evidence=[{ev}]",
                                        step.id,
                                        step.status.label()
                                    ))
                                    .monospace()
                                    .small()
                                    .color(tokens.text_muted),
                                );
                            }
                        });
                }
            }

            // ── Scope & Constraints ──────────────────────────────────────────────────────────
            if !plan.scope_constraints.is_empty() {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("SCOPE & CONSTRAINTS")
                        .font(FontId::new(10.8 * font_scale, FontFamily::Proportional))
                        .strong()
                        .color(tokens.text_muted),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
                    for constraint in &plan.scope_constraints {
                        ui.add(
                            Tag::custom(
                                constraint,
                                tokens.bg_canvas,
                                tokens.text_secondary,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                    }
                });
            }

            // ── Completion Summary (Section 1.4) ─────────────────────────────────────────────
            if let Some(ref summary) = plan.completion_summary {
                ui.add_space(10.0);
                render_completion_summary(ui, summary, state, tokens, font_scale, on_command);
            }

            // ── Ordered Steps (Collapsed by Default per UX Decision #2) ──────────────────────
            if !plan.steps.is_empty() {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("EXECUTION STEPS")
                        .font(FontId::new(10.8 * font_scale, FontFamily::Proportional))
                        .strong()
                        .color(tokens.text_muted),
                );
                ui.add_space(5.0);

                let allow_edit = matches!(
                    plan.state,
                    PlanLifecycleState::Review
                        | PlanLifecycleState::Clarifying
                        | PlanLifecycleState::Approved
                );

                for (idx, step) in plan.steps.iter().enumerate() {
                    render_step_card(
                        ui,
                        plan,
                        idx,
                        step,
                        allow_edit,
                        state,
                        tokens,
                        font_scale,
                        on_command,
                    );
                    if idx + 1 < plan.steps.len() {
                        ui.add_space(6.0);
                    }
                }
            }

            // ── Expected File Impact Preview (Section 4) ─────────────────────────────────────
            let all_impacts: Vec<_> = plan
                .steps
                .iter()
                .flat_map(|s| s.expected_files.iter())
                .collect();
            if !all_impacts.is_empty() {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("EXPECTED FILE IMPACT (PREDICTIONS UNTIL EXECUTED)")
                        .font(FontId::new(10.8 * font_scale, FontFamily::Proportional))
                        .strong()
                        .color(tokens.text_muted),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
                    for impact in all_impacts {
                        if let Some(ref res_id) = impact.resource_id
                            && let Some(res) = state.session_resources.get(res_id).cloned()
                            && res.lifecycle != ResourceLifecycleState::Planned
                        {
                            render_inline_resource_chip(
                                ui,
                                &res,
                                tokens,
                                font_scale,
                                None,
                                on_command,
                            );
                        } else {
                            let tag_text = if impact.actual_performed {
                                format!("{}: {}", impact.action.label(), impact.path)
                            } else {
                                format!("{}: {} (Planned)", impact.action.label(), impact.path)
                            };
                            ui.add(
                                Tag::custom(
                                    tag_text,
                                    tokens.bg_canvas,
                                    tokens.text_secondary,
                                    tokens.border_subtle,
                                )
                                .small(),
                            );
                        }
                    }
                });
            }

            // ── Add Requirement Input (Review / Clarifying) ──────────────────────────────────
            if matches!(
                plan.state,
                PlanLifecycleState::Review
                    | PlanLifecycleState::Clarifying
                    | PlanLifecycleState::Approved
            ) {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let input_w = (ui.available_width() - 132.0).max(120.0);
                    let resp = ui.add_sized(
                        Vec2::new(input_w, 28.0),
                        TextEdit::singleline(&mut state.plan_requirement_draft)
                            .hint_text("Add a requirement without losing existing steps…"),
                    );
                    resp.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Add plan requirement")
                    });
                    let can_add = !state.plan_requirement_draft.trim().is_empty();
                    let add_btn = ui.add_enabled(
                        can_add,
                        fastframe_ui::Button::new("Add requirement")
                            .small()
                            .accessibility_label("Add requirement to execution plan"),
                    );
                    if add_btn.clicked()
                        || (can_add
                            && resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let requirement = std::mem::take(&mut state.plan_requirement_draft);
                        on_command(AppCommand::AddPlanRequirement {
                            plan_id: plan.id.clone(),
                            requirement,
                        });
                    }
                });
            }

            // ── Validation Errors ────────────────────────────────────────────────────────────
            if !validation_errors.is_empty()
                && matches!(
                    plan.state,
                    PlanLifecycleState::Review | PlanLifecycleState::Clarifying
                )
            {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Validation required before approval: {}",
                        validation_errors[0].message
                    ))
                    .small()
                    .color(tokens.status_warn),
                );
            }

            // ── Footer Action Bar ────────────────────────────────────────────────────────────
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                match plan.state {
                    PlanLifecycleState::Planning => {
                        let cancel = ui.add(
                            fastframe_ui::Button::new("Cancel planning")
                                .small()
                                .accessibility_label("Cancel planning"),
                        );
                        if cancel.clicked() {
                            on_command(AppCommand::RejectExecutionPlan {
                                plan_id: plan.id.clone(),
                                reason: Some("Planning cancelled by user".to_owned()),
                            });
                        }
                    }
                    PlanLifecycleState::Clarifying | PlanLifecycleState::Review | PlanLifecycleState::Approved => {
                        let can_approve = validation_errors.is_empty();
                        let approve = ui.add_enabled(
                            can_approve,
                            fastframe_ui::Button::primary("Approve & Execute")
                                .small()
                                .accessibility_label("Approve and execute plan"),
                        );
                        if approve.clicked() {
                            on_command(AppCommand::ApproveExecutionPlan {
                                plan_id: plan.id.clone(),
                                expected_revision: plan.revision,
                            });
                        }

                        let regen = ui.add(
                            fastframe_ui::Button::new("Regenerate")
                                .small()
                                .accessibility_label("Request plan regeneration"),
                        );
                        if regen.clicked() {
                            state.active_chat.composer_text =
                                format!("Please revise the execution plan (Rev {}): ", plan.revision);
                            state.active_chat.focus_composer_requested = true;
                        }

                        let reject = ui.add(
                            fastframe_ui::Button::ghost("Reject")
                                .small()
                                .accessibility_label("Reject execution plan"),
                        );
                        if reject.clicked() {
                            on_command(AppCommand::RejectExecutionPlan {
                                plan_id: plan.id.clone(),
                                reason: Some("Rejected during review".to_owned()),
                            });
                        }
                    }
                    PlanLifecycleState::Executing => {
                        let pause = ui.add(
                            fastframe_ui::Button::new("Pause")
                                .small()
                                .accessibility_label("Pause plan execution"),
                        );
                        if pause.clicked() {
                            on_command(AppCommand::PauseExecutionPlan {
                                plan_id: plan.id.clone(),
                            });
                        }
                        let cancel = ui.add(
                            fastframe_ui::Button::ghost("Cancel")
                                .small()
                                .accessibility_label("Cancel plan execution"),
                        );
                        if cancel.clicked() {
                            on_command(AppCommand::RejectExecutionPlan {
                                plan_id: plan.id.clone(),
                                reason: Some("Execution cancelled by user".to_owned()),
                            });
                        }
                    }
                    PlanLifecycleState::Paused | PlanLifecycleState::Interrupted => {
                        let resume = ui.add(
                            fastframe_ui::Button::primary("Resume from checkpoint")
                                .small()
                                .accessibility_label("Resume plan from last checkpoint"),
                        );
                        if resume.clicked() {
                            on_command(AppCommand::ResumeExecutionPlan {
                                plan_id: plan.id.clone(),
                            });
                        }
                        let cancel = ui.add(
                            fastframe_ui::Button::ghost("Cancel")
                                .small()
                                .accessibility_label("Cancel paused plan"),
                        );
                        if cancel.clicked() {
                            on_command(AppCommand::RejectExecutionPlan {
                                plan_id: plan.id.clone(),
                                reason: Some("Cancelled while paused".to_owned()),
                            });
                        }
                    }
                    PlanLifecycleState::Completed
                    | PlanLifecycleState::Failed
                    | PlanLifecycleState::Cancelled => {
                        ui.label(
                            RichText::new(format!(
                                "Plan {} · Revision {} preserved for audit",
                                plan.state.label(),
                                plan.revision
                            ))
                            .small()
                            .color(tokens.text_muted),
                        );
                    }
                }
            });
        });
}

fn render_clarifications_section(
    ui: &mut Ui,
    plan: &ExecutionPlan,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    Frame::NONE
        .fill(tokens.bg_canvas)
        .stroke(Stroke::new(1.0, tokens.accent_primary))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Clarification questions")
                    .font(fastframe_fonts::Weight::SemiBold.font_id(13.0 * font_scale))
                    .color(tokens.text_primary),
            );
            ui.add_space(6.0);

            for q in &plan.clarifications {
                ui.label(
                    RichText::new(&q.prompt)
                        .size(13.0 * font_scale)
                        .color(tokens.text_secondary),
                );
                ui.add_space(4.0);

                if !q.options.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 5.0);
                        for opt in &q.options {
                            let selected = q.answer.as_deref() == Some(opt.as_str());
                            let btn = ui.add(
                                fastframe_ui::Button::new(opt)
                                    .small()
                                    .selected(selected)
                                    .accessibility_label(format!("Choose option {opt}")),
                            );
                            if btn.clicked() {
                                on_command(AppCommand::AnswerPlanClarification {
                                    plan_id: plan.id.clone(),
                                    question_id: q.id.clone(),
                                    answer: opt.clone(),
                                });
                            }
                        }
                    });
                }

                if q.allow_free_text {
                    ui.add_space(4.0);
                    let draft = state
                        .plan_clarification_drafts
                        .entry(q.id.clone())
                        .or_insert_with(|| q.answer.clone().unwrap_or_default());
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 90.0).max(120.0);
                        let resp = ui.add_sized(
                            Vec2::new(w, 26.0),
                            TextEdit::singleline(draft).hint_text("Type your answer…"),
                        );
                        resp.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::TextInput,
                                true,
                                format!("Clarification answer for {}", q.prompt),
                            )
                        });
                        let can_save = !draft.trim().is_empty();
                        let save =
                            ui.add_enabled(can_save, fastframe_ui::Button::new("Save").small());
                        if save.clicked() {
                            on_command(AppCommand::AnswerPlanClarification {
                                plan_id: plan.id.clone(),
                                question_id: q.id.clone(),
                                answer: draft.trim().to_owned(),
                            });
                        }
                    });
                }

                if let Some(ref ans) = q.answer {
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!("Saved answer: {ans}"))
                            .small()
                            .color(tokens.status_ok),
                    );
                }
                ui.add_space(6.0);
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn render_step_card(
    ui: &mut Ui,
    plan: &ExecutionPlan,
    idx: usize,
    step: &kestrel_core::plan_mode::PlanStepItem,
    allow_edit: bool,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let expanded = state.expanded_plan_steps.contains(&step.id);
    let is_editing = state
        .editing_plan_step
        .as_ref()
        .is_some_and(|(pid, sid, _, _)| pid == &plan.id && sid == &step.id);

    let border_color = match step.status {
        PlanItemStatus::Running => tokens.accent_primary,
        PlanItemStatus::Completed => soft_tint(tokens.status_ok, 120),
        PlanItemStatus::Failed => tokens.status_error,
        _ => tokens.border_subtle,
    };

    let has_dependents = plan
        .steps
        .iter()
        .any(|other| other.depends_on.iter().any(|d| d == &step.id));
    let can_up = allow_edit && idx > 0 && PlanValidator::can_reorder(plan, &step.id, idx - 1);
    let can_down = allow_edit
        && idx + 1 < plan.steps.len()
        && PlanValidator::can_reorder(plan, &step.id, idx + 1);

    Frame::NONE
        .fill(tokens.bg_canvas)
        .stroke(Stroke::new(1.0, border_color))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}. {}", idx + 1, step.title))
                        .font(fastframe_fonts::Weight::Medium.font_id(13.5 * font_scale))
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let toggle_lbl = if expanded { "Hide" } else { "Details" };
                    let toggle_btn = ui.add(
                        fastframe_ui::Button::ghost(toggle_lbl)
                            .xsmall()
                            .accessibility_label(format!(
                                "{toggle_lbl} for step {}: {}",
                                idx + 1,
                                step.title
                            )),
                    );
                    if toggle_btn.clicked() {
                        if expanded {
                            state.expanded_plan_steps.remove(&step.id);
                        } else {
                            state.expanded_plan_steps.insert(step.id.clone());
                        }
                    }

                    if allow_edit {
                        let remove_btn = ui.add_enabled(
                            !has_dependents,
                            fastframe_ui::Button::ghost("Remove")
                                .xsmall()
                                .accessibility_label(format!("Remove step {}", step.title)),
                        );
                        if remove_btn.clicked() {
                            on_command(AppCommand::RemovePlanStep {
                                plan_id: plan.id.clone(),
                                step_id: step.id.clone(),
                            });
                        }

                        let edit_btn = ui.add(
                            fastframe_ui::Button::ghost("Edit")
                                .xsmall()
                                .accessibility_label(format!("Edit step {}", step.title)),
                        );
                        if edit_btn.clicked() {
                            state.editing_plan_step = Some((
                                plan.id.clone(),
                                step.id.clone(),
                                step.title.clone(),
                                step.short_description.clone(),
                            ));
                            state.expanded_plan_steps.insert(step.id.clone());
                        }

                        let down_btn = ui.add_enabled(
                            can_down,
                            Button::new(RichText::new("↓").small()).min_size(Vec2::new(22.0, 20.0)),
                        );
                        down_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                can_down,
                                format!("Move step {} down", step.title),
                            )
                        });
                        if down_btn.clicked() {
                            on_command(AppCommand::ReorderPlanStep {
                                plan_id: plan.id.clone(),
                                step_id: step.id.clone(),
                                new_index: idx + 1,
                            });
                        }

                        let up_btn = ui.add_enabled(
                            can_up,
                            Button::new(RichText::new("↑").small()).min_size(Vec2::new(22.0, 20.0)),
                        );
                        up_btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                can_up,
                                format!("Move step {} up", step.title),
                            )
                        });
                        if up_btn.clicked() {
                            on_command(AppCommand::ReorderPlanStep {
                                plan_id: plan.id.clone(),
                                step_id: step.id.clone(),
                                new_index: idx - 1,
                            });
                        }
                    }
                });
            });

            if !step.short_description.trim().is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(&step.short_description)
                            .small()
                            .color(tokens.text_secondary),
                    )
                    .wrap(),
                );
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);

                // Operation classification pill
                let (op_fg, op_bg) = op_class_colors(step.operation_class, tokens);
                ui.add(
                    Tag::custom(
                        step.operation_class.label(),
                        op_bg,
                        op_fg,
                        tokens.border_subtle,
                    )
                    .small()
                    .rounded_full(),
                );

                // Status badge during/after execution
                if !matches!(
                    plan.state,
                    PlanLifecycleState::Planning
                        | PlanLifecycleState::Clarifying
                        | PlanLifecycleState::Review
                ) {
                    let (st_fg, st_bg) = step_status_colors(step.status, tokens);
                    ui.add(
                        Tag::custom(step.status.label(), st_bg, st_fg, tokens.border_subtle)
                            .small()
                            .rounded_full(),
                    );
                }

                // Dependency badge
                let dep_text = if step.depends_on.is_empty() {
                    "Independent".to_owned()
                } else {
                    let refs: Vec<String> = step
                        .depends_on
                        .iter()
                        .map(|dep_id| {
                            plan.steps
                                .iter()
                                .position(|s| &s.id == dep_id)
                                .map_or_else(|| dep_id.clone(), |pos| format!("#{}", pos + 1))
                        })
                        .collect();
                    format!("Depends on {}", refs.join(", "))
                };
                ui.add(
                    Tag::custom(
                        dep_text,
                        tokens.bg_elevated,
                        tokens.text_muted,
                        tokens.border_subtle,
                    )
                    .small()
                    .rounded_full(),
                );
            });

            if expanded {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                if is_editing
                    && let Some((_, _, ref mut edit_title, ref mut edit_desc)) =
                        state.editing_plan_step
                {
                    ui.label(
                        RichText::new(
                            "Edit step (material edits bump revision and require re-approval)",
                        )
                        .small()
                        .color(tokens.text_muted),
                    );
                    ui.add_space(4.0);
                    ui.add(TextEdit::singleline(edit_title).desired_width(ui.available_width()));
                    ui.add_space(4.0);
                    ui.add(TextEdit::singleline(edit_desc).desired_width(ui.available_width()));
                    ui.add_space(6.0);
                    let mut commit: Option<(String, String)> = None;
                    let mut cancel = false;
                    ui.horizontal(|ui| {
                        let save = ui.add_enabled(
                            !edit_title.trim().is_empty(),
                            fastframe_ui::Button::primary("Save & Validate").small(),
                        );
                        if save.clicked() {
                            commit = Some((edit_title.clone(), edit_desc.clone()));
                        }
                        if ui
                            .add(fastframe_ui::Button::ghost("Cancel").small())
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                    if let Some((new_title, new_desc)) = commit {
                        on_command(AppCommand::EditPlanStep {
                            plan_id: plan.id.clone(),
                            step_id: step.id.clone(),
                            title: new_title,
                            short_description: new_desc,
                            operation_class: None,
                        });
                        state.editing_plan_step = None;
                    } else if cancel {
                        state.editing_plan_step = None;
                    }
                } else {
                    if !step.detailed_description.trim().is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&step.detailed_description)
                                    .small()
                                    .color(tokens.text_secondary),
                            )
                            .wrap(),
                        );
                    }
                    if !step.expected_actions.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Expected actions:")
                                .small()
                                .strong()
                                .color(tokens.text_primary),
                        );
                        for action in &step.expected_actions {
                            ui.label(
                                RichText::new(format!("• {action}"))
                                    .small()
                                    .color(tokens.text_secondary),
                            );
                        }
                    }
                    if !step.risks.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Risks & assumptions:")
                                .small()
                                .strong()
                                .color(tokens.status_warn),
                        );
                        for risk in &step.risks {
                            ui.label(
                                RichText::new(format!("• {risk}"))
                                    .small()
                                    .color(tokens.text_secondary),
                            );
                        }
                    }
                    if !step.completion_criteria.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Completion criteria:")
                                .small()
                                .strong()
                                .color(tokens.status_ok),
                        );
                        for crit in &step.completion_criteria {
                            ui.label(
                                RichText::new(format!("• {crit}"))
                                    .small()
                                    .color(tokens.text_secondary),
                            );
                        }
                    }
                    if let Some(ref actual) = step.actual_summary {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Actual outcome: {actual}"))
                                .small()
                                .color(tokens.text_primary),
                        );
                    }
                }
            }
        });
}

fn render_completion_summary(
    ui: &mut Ui,
    summary: &kestrel_core::plan_mode::PlanCompletionSummary,
    state: &UiViewState,
    tokens: &ThemeTokens,
    font_scale: f32,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let border = if summary.verification_passed {
        tokens.status_ok
    } else {
        tokens.status_warn
    };
    Frame::NONE
        .fill(tokens.bg_canvas)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Execution Summary")
                        .font(fastframe_fonts::Weight::SemiBold.font_id(13.5 * font_scale))
                        .color(tokens.text_primary),
                );
                let (v_lbl, v_col) = if summary.verification_passed {
                    ("Verification passed", tokens.status_ok)
                } else {
                    ("Verification incomplete", tokens.status_warn)
                };
                ui.add(
                    Tag::custom(v_lbl, soft_tint(v_col, 26), v_col, tokens.border_subtle)
                        .small()
                        .rounded_full(),
                );
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "Steps: {} completed · {} incomplete",
                    summary.completed_steps.len(),
                    summary.incomplete_steps.len()
                ))
                .small()
                .color(tokens.text_secondary),
            );
            if !summary.files_created.is_empty() || !summary.files_modified.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    for path in summary
                        .files_created
                        .iter()
                        .chain(summary.files_modified.iter())
                    {
                        if let Some(res) = state
                            .session_resources
                            .values()
                            .find(|r| r.rel_path.as_deref() == Some(path.as_str()))
                        {
                            render_inline_resource_chip(
                                ui, res, tokens, font_scale, None, on_command,
                            );
                        } else {
                            ui.add(
                                Tag::custom(
                                    path,
                                    tokens.bg_elevated,
                                    tokens.text_primary,
                                    tokens.border_subtle,
                                )
                                .small(),
                            );
                        }
                    }
                });
            }
            for note in &summary.verification_notes {
                ui.label(
                    RichText::new(format!("• {note}"))
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            for dev in &summary.deviations {
                ui.label(
                    RichText::new(format!("Deviation: {dev}"))
                        .small()
                        .color(tokens.status_warn),
                );
            }
            for err in &summary.errors_and_warnings {
                ui.label(
                    RichText::new(format!("Issue: {err}"))
                        .small()
                        .color(tokens.status_error),
                );
            }
            for next in &summary.suggested_next_actions {
                ui.label(
                    RichText::new(format!("Next: {next}"))
                        .small()
                        .color(tokens.text_muted),
                );
            }
        });
}

fn soft_tint(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn plan_state_colors(state: PlanLifecycleState, tokens: &ThemeTokens) -> (Color32, Color32) {
    match state {
        PlanLifecycleState::Planning | PlanLifecycleState::Review => {
            (tokens.text_primary, tokens.bg_input)
        }
        PlanLifecycleState::Clarifying => (tokens.status_warn, soft_tint(tokens.status_warn, 28)),
        PlanLifecycleState::Approved | PlanLifecycleState::Completed => {
            (tokens.status_ok, soft_tint(tokens.status_ok, 26))
        }
        PlanLifecycleState::Executing => {
            (tokens.accent_primary, soft_tint(tokens.accent_primary, 32))
        }
        PlanLifecycleState::Paused | PlanLifecycleState::Interrupted => {
            (tokens.status_warn, soft_tint(tokens.status_warn, 28))
        }
        PlanLifecycleState::Failed | PlanLifecycleState::Cancelled => {
            (tokens.status_error, soft_tint(tokens.status_error, 26))
        }
    }
}

fn op_class_colors(op: PlanOperationClass, tokens: &ThemeTokens) -> (Color32, Color32) {
    match op {
        PlanOperationClass::ReadOnly | PlanOperationClass::Planning => {
            (tokens.text_secondary, tokens.bg_elevated)
        }
        PlanOperationClass::FileCreation => (tokens.status_ok, soft_tint(tokens.status_ok, 24)),
        PlanOperationClass::FileModification => {
            (tokens.status_warn, soft_tint(tokens.status_warn, 26))
        }
        PlanOperationClass::FileDeletion => {
            (tokens.status_error, soft_tint(tokens.status_error, 26))
        }
        PlanOperationClass::CommandExecution | PlanOperationClass::ExternalIntegration => {
            (tokens.accent_primary, soft_tint(tokens.accent_primary, 28))
        }
    }
}

fn step_status_colors(status: PlanItemStatus, tokens: &ThemeTokens) -> (Color32, Color32) {
    match status {
        PlanItemStatus::Pending => (tokens.text_muted, tokens.bg_elevated),
        PlanItemStatus::Running => (tokens.accent_primary, soft_tint(tokens.accent_primary, 30)),
        PlanItemStatus::Completed => (tokens.status_ok, soft_tint(tokens.status_ok, 24)),
        PlanItemStatus::Blocked => (tokens.status_warn, soft_tint(tokens.status_warn, 28)),
        PlanItemStatus::Failed | PlanItemStatus::Cancelled => {
            (tokens.status_error, soft_tint(tokens.status_error, 26))
        }
        PlanItemStatus::Skipped => (tokens.text_secondary, tokens.bg_elevated),
    }
}
