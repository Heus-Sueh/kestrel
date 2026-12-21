//! Global Activity view (`ActiveView::Activity`) consolidating running/completed agent tasks,
//! background jobs, and pending staged-edit approvals over existing projections.

use egui::{RichText, Ui};
use fastframe_ui::Button as FfButton;
use kestrel_core::domain::BackgroundJobStatus;
use kestrel_core::events::AppCommand;

use crate::activity_view::{ActivityCardActions, render_tool_activity_group};
use crate::components::{empty_state_card, page_header, resource_card_frame, status_badge};
use crate::icons::Icon;
use crate::state::UiViewState;
use crate::theme::ThemeTokens;

/// Renders the global Activity overview page.
pub fn render_activity_page(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let pending_edits = state
        .staged_edits
        .iter()
        .filter(|e| e.status == kestrel_core::domain::StagedEditStatus::Pending)
        .count();
    let task_count = state.agent_tasks.len();
    let job_count = state.background_jobs.len();

    page_header(
        ui,
        "Activity",
        "Live agent runs, background jobs, and pending approvals across your workspace.",
        tokens,
        |ui| {
            if pending_edits > 0 {
                let open_diff = ui.add(FfButton::primary(format!(
                    "Review pending edits ({pending_edits})"
                )));
                if open_diff.clicked() {
                    state.agent_panel_open = true;
                    state.agent_panel_tab = crate::state::AgentPanelTab::Files;
                    state.active_view = crate::state::ActiveView::Home;
                }
            }
        },
    );

    if task_count == 0 && job_count == 0 && pending_edits == 0 {
        empty_state_card(
            ui,
            Icon::Activity,
            "All quiet",
            "Agent runs, background indexing jobs, and pending approvals will appear here automatically.",
            Some("Start a chat"),
            tokens,
            font_scale,
        )
        .then(|| {
            let mut cmds = Vec::new();
            state.begin_new_chat(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        });
        return;
    }

    // 1. Agent Tasks (reusing the exact same Activity Card component as Chat & Agent Panel).
    if !state.agent_tasks.is_empty() {
        ui.label(
            RichText::new("Agent Tasks")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);
        let mut tasks: Vec<_> = state.agent_tasks.values().cloned().collect();
        tasks.sort_by_key(|a| std::cmp::Reverse(a.started_at));
        let mut actions = ActivityCardActions::default();
        let vis_mode = kestrel_core::presentation::VisibilityMode::from_advanced_mode(
            state.settings.advanced_mode,
        );
        let empty_args = std::collections::HashMap::new();
        for task in &tasks {
            let expanded = state.expanded_activity_tasks.contains(&task.task_id);
            let group = kestrel_core::presentation::project_task_group(task, &empty_args, vis_mode);
            render_tool_activity_group(
                ui,
                &group,
                expanded,
                vis_mode,
                tokens,
                font_scale,
                false,
                &mut actions,
            );
            ui.add_space(8.0);
        }
        if let Some(tid) = actions.toggle_expand
            && !state.expanded_activity_tasks.remove(&tid)
        {
            state.expanded_activity_tasks.insert(tid);
        }
        if let Some(tid) = actions.cancel_task
            && let Some(task) = state.agent_tasks.get(&tid)
        {
            if let Some(ref cid) = task.session_id {
                on_command(AppCommand::CancelGeneration {
                    conversation_id: cid.clone(),
                });
            } else {
                on_command(AppCommand::CancelBackgroundJob {
                    job_id: kestrel_core::domain::BackgroundJobId::new(tid.as_str()),
                });
            }
        }
        if actions.open_staged_diffs {
            state.agent_panel_open = true;
            state.agent_panel_tab = crate::state::AgentPanelTab::Files;
            state.active_view = crate::state::ActiveView::Home;
        }
        ui.add_space(10.0);
    }

    // 2. Background Jobs.
    if !state.background_jobs.is_empty() {
        ui.label(
            RichText::new("Background Jobs")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);
        let jobs = state.background_jobs.clone();
        for job in &jobs {
            resource_card_frame(tokens).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&job.title)
                            .strong()
                            .color(tokens.text_primary),
                    );
                    let (label, color) = match job.status {
                        BackgroundJobStatus::Queued => ("Queued", tokens.text_muted),
                        BackgroundJobStatus::Running => ("Running", tokens.status_warn),
                        BackgroundJobStatus::Completed => ("Completed", tokens.status_ok),
                        BackgroundJobStatus::Failed => ("Failed", tokens.status_error),
                        BackgroundJobStatus::Cancelled => ("Cancelled", tokens.text_muted),
                    };
                    status_badge(ui, label, color, tokens);
                });
                if let Some(ref err) = job.error_message {
                    ui.add_space(3.0);
                    ui.label(RichText::new(err).small().color(tokens.status_error));
                }
            });
            ui.add_space(6.0);
        }
    }
}
