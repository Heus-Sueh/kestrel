//! On-demand agent activity and read-only workspace file panel.

use egui::{
    Align, CornerRadius, FontFamily, FontId, Frame, Id, Layout, Margin, RichText, Role, ScrollArea,
    Stroke, Ui, WidgetInfo,
};
use fastframe_ui::{
    Breadcrumb, BreadcrumbItem, Empty, ResizablePanel, ResizablePanelGroup, Tab, TabBar, Tag,
    TextView, Tree, TreeItem, TreeState, tab_bar_styles,
};
use fastframe_ui_editor::{CodeEditor, Language};
use kestrel_core::activity::AgentKind;
use kestrel_core::domain::{BackgroundJobId, ProjectId, StagedEdit, StagedEditStatus};
use kestrel_core::events::{AppCommand, ToolActivityPhase};
use kestrel_core::goal_integrity::GoalState;

use crate::activity_view::{ActivityCardActions, render_tool_activity_group};
use crate::diff_editor::{render_workspace_diff_editor, status_badge_colors};
use crate::icons::Icon;
use crate::resource_view::render_resource_preview_pane;
use crate::state::{AgentPanelTab, UiViewState};
use crate::theme::{KestrelCodeEditorStyle, ThemeTokens};

const WORKSPACE_READ_LIMIT_BYTES: usize = 256 * 1024;
const MAX_TREE_DEPTH: usize = 8;

pub fn render_agent_panel(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let panel_width = ui.available_width().max(180.0);

    ui.vertical(|ui| {
        ui.set_max_width(panel_width);

        // Dedicated Study Notebook mode when Learn is open (zero cramped 7-tab overflow).
        if state.agent_panel_tab == AgentPanelTab::Learn {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Study Notebook")
                        .font(fastframe_fonts::Weight::SemiBold.font_id(16.0 * font_scale))
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = ui.add(
                        fastframe_ui::Button::icon_only(
                            Icon::Close.image(tokens.text_secondary, 14.0),
                        )
                        .small()
                        .accessibility_label("Close study notebook")
                        .tooltip("Close study notebook"),
                    );
                    if close.clicked() {
                        state.agent_panel_open = false;
                    }
                    let back = ui.add(
                        fastframe_ui::Button::ghost("Workspace")
                            .small()
                            .tooltip("Back to Agent workspace (Activity / Files / Context)"),
                    );
                    if back.clicked() {
                        state.agent_panel_tab = AgentPanelTab::Activity;
                    }
                });
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new("Study notebooks moved to the dedicated Learn view for full guided lessons, flashcards, and quizzes.")
                    .small()
                    .color(tokens.text_secondary),
            );
            ui.add_space(8.0);
            let open_learn = ui.add(
                fastframe_ui::Button::primary("Open Learn")
                    .small()
                    .accessibility_label("Open Learn workspace"),
            );
            if open_learn.clicked() {
                state.open_learn();
                on_command(AppCommand::LoadLearnNotebooks);
            }
            return;
        }

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Agent workspace")
                    .font(fastframe_fonts::Weight::SemiBold.font_id(16.0 * font_scale))
                    .color(tokens.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close = ui.add(
                    fastframe_ui::Button::icon_only(Icon::Close.image(tokens.text_secondary, 14.0))
                        .small()
                        .accessibility_label("Close agent actions and files")
                        .tooltip("Close agent workspace"),
                );
                if close.clicked() {
                    state.agent_panel_open = false;
                }
            });
        });

        ui.add_space(8.0);

        // Keep top bar strictly to 3 breathable tabs so nothing clips at 280–360px widths.
        let mut selected_tab = match state.agent_panel_tab {
            AgentPanelTab::Activity => 0usize,
            AgentPanelTab::Files => 1usize,
            AgentPanelTab::Artifacts
            | AgentPanelTab::Sources
            | AgentPanelTab::Knowledge
            | AgentPanelTab::History => 2usize,
            AgentPanelTab::Learn => 0usize,
        };
        let tab_resp = TabBar::new("kestrel_agent_panel_tabs", &mut selected_tab)
            .style(&tab_bar_styles::Segmented)
            .small()
            .fill()
            .tab(Tab::new("Activity"))
            .tab(Tab::new("Files"))
            .tab(Tab::new("Context"))
            .show(ui);
        if tab_resp.changed {
            state.agent_panel_tab = match selected_tab {
                0 => AgentPanelTab::Activity,
                1 => AgentPanelTab::Files,
                _ => {
                    if matches!(
                        state.agent_panel_tab,
                        AgentPanelTab::Artifacts
                            | AgentPanelTab::Sources
                            | AgentPanelTab::Knowledge
                            | AgentPanelTab::History
                    ) {
                        state.agent_panel_tab
                    } else {
                        AgentPanelTab::Artifacts
                    }
                }
            };
        }

        ui.add_space(10.0);

        match state.agent_panel_tab {
            AgentPanelTab::Activity => render_activity(ui, state, tokens, on_command),
            AgentPanelTab::Files => render_files(ui, state, tokens, on_command),
            AgentPanelTab::Artifacts
            | AgentPanelTab::Sources
            | AgentPanelTab::Knowledge
            | AgentPanelTab::History => {
                // Clean secondary pill strip inside Context tab (no clipping in the top bar).
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (tab, label) in [
                        (AgentPanelTab::Artifacts, "Artifacts"),
                        (AgentPanelTab::Sources, "Sources"),
                        (AgentPanelTab::Knowledge, "Knowledge"),
                        (AgentPanelTab::History, "History"),
                    ] {
                        let active = state.agent_panel_tab == tab;
                        let btn = ui.selectable_label(active, label);
                        if btn.clicked() {
                            state.agent_panel_tab = tab;
                        }
                    }
                });
                ui.add_space(8.0);
                match state.agent_panel_tab {
                    AgentPanelTab::Sources => render_contextual_sources(ui, state, tokens),
                    AgentPanelTab::Knowledge => render_contextual_knowledge(ui, state, tokens),
                    AgentPanelTab::History => render_contextual_history(ui, state, tokens),
                    _ => render_contextual_artifacts(ui, state, tokens, on_command),
                }
            }
            AgentPanelTab::Learn => {}
        }
    });
}

fn render_activity(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let conversation_id = state
        .active_chat
        .conversation
        .as_ref()
        .filter(|_| !state.active_chat.ephemeral)
        .map(|conversation| conversation.id.clone());

    if let Some(ref cid) = conversation_id {
        let active_goal = state.active_goal_contract();

        if let Some(goal) = active_goal {
            let goal_inner_w = (ui.available_width() - 24.0).max(160.0);
            Frame::NONE
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_max_width(goal_inner_w);
                    ui.set_width(goal_inner_w);
                    let state_color = match goal.state {
                        GoalState::Active => tokens.accent_primary,
                        GoalState::Planning | GoalState::AwaitingPlanApproval => tokens.status_warn,
                        GoalState::SubGoal => tokens.text_secondary,
                        GoalState::Completed => tokens.status_ok,
                        GoalState::Paused => tokens.text_muted,
                        GoalState::Blocked { .. } => tokens.status_error,
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(
                            RichText::new("Goal")
                                .small()
                                .strong()
                                .color(tokens.text_secondary),
                        );
                        ui.add(
                            Tag::custom(
                                goal.state.label(),
                                tokens.bg_elevated,
                                state_color,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new(&goal.objective).color(tokens.text_primary));

                    if let Some(sub) = goal.subgoal_stack.last() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Sub-goal: {} · Return when: {}",
                                sub.title, sub.return_condition
                            ))
                            .small()
                            .color(tokens.text_secondary),
                        );
                        ui.add_space(4.0);
                        let ret_btn = ui.add(fastframe_ui::Button::new("Return to goal").small());
                        ret_btn.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, "Return to primary goal")
                        });
                        if ret_btn.clicked() {
                            on_command(AppCommand::ReturnGoalSubGoal {
                                conversation_id: cid.clone(),
                                evidence: "Returned by user".to_owned(),
                            });
                        }
                    }

                    if let Some(plan) = goal.pending_plan.as_ref()
                        && !plan.approved
                    {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(&plan.summary)
                                .small()
                                .strong()
                                .color(tokens.text_primary),
                        );
                        for step in &plan.steps {
                            ui.label(
                                RichText::new(format!("• {}", step.title))
                                    .small()
                                    .color(tokens.text_secondary),
                            );
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let approve =
                                ui.add(fastframe_ui::Button::primary("Approve plan").small());
                            approve.widget_info(|| {
                                WidgetInfo::labeled(Role::Button, true, "Approve plan")
                            });
                            if approve.clicked() {
                                on_command(AppCommand::ApproveGoalPlan {
                                    conversation_id: cid.clone(),
                                });
                            }
                            let reject = ui.add(fastframe_ui::Button::new("Reject").small());
                            reject.widget_info(|| {
                                WidgetInfo::labeled(Role::Button, true, "Reject plan")
                            });
                            if reject.clicked() {
                                on_command(AppCommand::RejectGoalPlan {
                                    conversation_id: cid.clone(),
                                    reason: Some("Rejected by user".to_owned()),
                                });
                            }
                        });
                    }

                    if let Some(drift) = state.active_goal_drift()
                        && !drift.findings.is_empty()
                    {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Drift alert ({} findings): {}",
                                drift.findings.len(),
                                drift.findings[0].detail
                            ))
                            .small()
                            .color(tokens.status_warn),
                        );
                    }

                    if let Some(omissions) = state.active_goal_omissions()
                        && !omissions.complete
                        && !omissions.missing_criteria.is_empty()
                    {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Remaining criteria: {}",
                                omissions.missing_criteria.join(" · ")
                            ))
                            .small()
                            .color(tokens.text_muted),
                        );
                    }
                });
        }
        ui.add_space(8.0);
    }

    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let unified_tasks: Vec<_> = state
        .agent_task_order
        .iter()
        .rev()
        .filter_map(|tid| state.agent_tasks.get(tid))
        .filter(|task| {
            task.session_id == conversation_id || task.agent_kind == AgentKind::BackgroundJob
        })
        .cloned()
        .collect();

    let legacy_activity: Vec<_> = state
        .tool_activity_order
        .iter()
        .filter(|(id, _)| Some(id) == conversation_id.as_ref())
        .filter_map(|key| state.tool_activity.get(key).cloned())
        .collect();

    if unified_tasks.is_empty() && legacy_activity.is_empty() {
        ui.add(
            Empty::new()
                .icon(Icon::FileText.image(tokens.text_muted, 20.0))
                .title("No agent activity yet")
                .description("Agent actions will appear here as the conversation works.")
                .min_height(140.0),
        );
        if state.settings.advanced_mode {
            render_advanced_permission_audit(ui, state, tokens, on_command);
        }
        return;
    }

    let mut actions = ActivityCardActions::default();
    let list_max_w = (ui.available_width() - 12.0).max(160.0);
    ScrollArea::vertical()
        .id_salt("kestrel_agent_activity_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_max_width(list_max_w);
            if !unified_tasks.is_empty() {
                let vis_mode = kestrel_core::presentation::VisibilityMode::from_advanced_mode(
                    state.settings.advanced_mode,
                );
                let empty_args = std::collections::HashMap::new();
                for task in &unified_tasks {
                    let expanded = state.expanded_activity_tasks.contains(&task.task_id);
                    let group =
                        kestrel_core::presentation::project_task_group(task, &empty_args, vis_mode);
                    ui.push_id(task.task_id.as_str(), |ui| {
                        render_tool_activity_group(
                            ui,
                            &group,
                            expanded,
                            vis_mode,
                            tokens,
                            font_scale,
                            true,
                            &mut actions,
                        );
                    });
                    ui.add_space(8.0);
                }
            } else {
                for item in legacy_activity {
                    let (status, color) = match item.phase {
                        ToolActivityPhase::Requested => ("Queued", tokens.text_secondary),
                        ToolActivityPhase::AwaitingApproval => {
                            ("Needs approval", tokens.status_warn)
                        }
                        ToolActivityPhase::Running => ("Working", tokens.accent_primary),
                        ToolActivityPhase::Completed => ("Done", tokens.status_ok),
                        ToolActivityPhase::Denied => ("Denied", tokens.text_muted),
                        ToolActivityPhase::Failed => ("Failed", tokens.status_error),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new(&item.action_summary).color(tokens.text_primary));
                        ui.add(
                            Tag::custom(status, tokens.bg_elevated, color, tokens.border_subtle)
                                .small(),
                        );
                    });
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);
                }
            }
        });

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
                job_id: BackgroundJobId::new(tid.as_str()),
            });
        }
    }
    if actions.open_staged_diffs {
        state.open_workspace_diff(None);
    }

    if state.settings.advanced_mode {
        ui.add_space(10.0);
        render_advanced_permission_audit(ui, state, tokens, on_command);
    }
}

fn render_advanced_permission_audit(
    ui: &mut Ui,
    state: &UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.separator();
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Permission audit")
                .small()
                .strong()
                .color(tokens.text_primary),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let refresh = ui.add(
                egui::Button::new(
                    RichText::new("Refresh")
                        .small()
                        .color(tokens.text_secondary),
                )
                .frame(false),
            );
            refresh.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Refresh permission audit log")
            });
            if refresh.clicked() {
                on_command(AppCommand::LoadPermissionAudit {
                    project_id: state.active_approval_project_id(),
                    limit: 50,
                });
            }
        });
    });
    if state.permission_audit_events.is_empty() {
        ui.label(
            RichText::new("No recorded permission decisions yet.")
                .small()
                .color(tokens.text_muted),
        );
        return;
    }
    for evt in state.permission_audit_events.iter().take(12) {
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(evt.category.label())
                            .small()
                            .strong()
                            .color(tokens.text_primary),
                    );
                    ui.label(
                        RichText::new(&evt.tool_name)
                            .monospace()
                            .small()
                            .color(tokens.text_secondary),
                    );
                    let outcome_color = match evt.outcome.as_str() {
                        "allow" | "applied" | "hunk_applied" => tokens.status_ok,
                        "deny" | "rejected" | "hunk_rejected" => tokens.status_error,
                        _ => tokens.status_warn,
                    };
                    ui.add(
                        Tag::custom(
                            &evt.outcome,
                            tokens.bg_sidebar,
                            outcome_color,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                });
                ui.label(
                    RichText::new(format!(
                        "{} · {}{}",
                        evt.source.label(),
                        evt.approval_mode.label(),
                        evt.target_resource
                            .as_deref()
                            .map(|t| format!(" · {t}"))
                            .unwrap_or_default()
                    ))
                    .small()
                    .color(tokens.text_muted),
                );
            });
        ui.add_space(4.0);
    }
}

fn active_workspace_project(state: &UiViewState) -> Option<ProjectId> {
    state.effective_project_id().cloned()
}

fn render_files(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let has_resource_preview =
        !state.open_resource_previews.is_empty() && state.active_preview_resource_id.is_some();
    let project_opt = active_workspace_project(state);
    let visible_staged: Vec<StagedEdit> = state
        .staged_edits
        .iter()
        .filter(|e| project_opt.is_none() || e.project_id.is_none() || e.project_id == project_opt)
        .cloned()
        .collect();
    let selected_diff = state
        .staged_diff_selected_edit
        .as_ref()
        .and_then(|id| visible_staged.iter().find(|e| &e.id == id))
        .cloned();

    let Some(project_id) = project_opt else {
        if !visible_staged.is_empty() {
            render_staged_only_workspace(
                ui,
                state,
                tokens,
                &visible_staged,
                selected_diff,
                on_command,
            );
            return;
        }
        if has_resource_preview {
            render_resource_preview_pane(ui, state, tokens, on_command);
            return;
        }
        ui.add(
            Empty::new()
                .icon(Icon::Folder.image(tokens.text_muted, 20.0))
                .title("No project linked to this chat")
                .description(
                    "Files from other projects are isolated from standalone chats. Open a project from Projects to access its workspace.",
                )
                .min_height(160.0),
        );
        return;
    };
    let project = state
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .cloned();
    if project.as_ref().and_then(|p| p.root_dir.as_ref()).is_none() {
        if !visible_staged.is_empty() {
            render_staged_only_workspace(
                ui,
                state,
                tokens,
                &visible_staged,
                selected_diff,
                on_command,
            );
            return;
        }
        if has_resource_preview {
            render_resource_preview_pane(ui, state, tokens, on_command);
            return;
        }
        ui.add(
            Empty::new()
                .icon(Icon::Folder.image(tokens.text_muted, 20.0))
                .title("No working folder")
                .description("This project has no working folder yet.")
                .min_height(180.0),
        );
        return;
    }

    let root_label = project
        .as_ref()
        .map_or_else(|| "Workspace".to_owned(), |p| p.name.clone());
    let current_path = state.workspace_browser_path.clone();
    let segments: Vec<&str> = if current_path == "." {
        Vec::new()
    } else {
        current_path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect()
    };

    let mut trail = Breadcrumb::new()
        .id_salt("kestrel_workspace_breadcrumb")
        .item(BreadcrumbItem::new(root_label).clickable(!segments.is_empty()));
    for (idx, seg) in segments.iter().enumerate() {
        trail = trail.item(BreadcrumbItem::new(*seg).clickable(idx + 1 < segments.len()));
    }
    let trail_resp = trail.show(ui);
    if let Some(level) = trail_resp.clicked {
        let target = if level == 0 {
            ".".to_owned()
        } else {
            segments[..level].join("/")
        };
        state.workspace_browser_path = target.clone();
        request_directory(state, &project_id, target, on_command);
    }

    ui.add_space(6.0);

    request_directory(state, &project_id, current_path.clone(), on_command);
    let selected_file = state
        .workspace_selected_file
        .clone()
        .filter(|(selected_project, _)| selected_project == &project_id)
        .map(|(_, path)| path);

    if selected_diff.is_some() || selected_file.is_some() || has_resource_preview {
        let avail_w = ui.available_width().max(260.0);
        let avail_h = ui.available_height().max(220.0);

        ui.allocate_ui_with_layout(
            egui::vec2(avail_w, avail_h),
            Layout::top_down(Align::Min),
            |ui| {
                if avail_w >= 300.0 {
                    let default_tree_w = (avail_w * 0.34).clamp(130.0, 240.0);
                    let max_tree_w = (avail_w - 160.0).max(120.0);
                    ResizablePanelGroup::horizontal("kestrel_agent_files_split")
                        .panel(
                            ResizablePanel::new()
                                .size(default_tree_w)
                                .size_range(120.0..=max_tree_w),
                        )
                        .panel(ResizablePanel::new().size_range(150.0..=f32::INFINITY))
                        .show(ui, |ui, index| {
                            if index == 0 {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        right: 10,
                                        ..egui::Margin::ZERO
                                    })
                                    .show(ui, |ui| {
                                        ScrollArea::vertical()
                                            .id_salt("kestrel_agent_files_left_scroll")
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                if !visible_staged.is_empty() {
                                                    render_pending_changes_section(
                                                        ui,
                                                        state,
                                                        tokens,
                                                        Some(&project_id),
                                                        &visible_staged,
                                                        on_command,
                                                    );
                                                    ui.add_space(8.0);
                                                    ui.separator();
                                                    ui.add_space(6.0);
                                                }
                                                render_file_tree(
                                                    ui,
                                                    state,
                                                    tokens,
                                                    &project_id,
                                                    &current_path,
                                                    on_command,
                                                );
                                            });
                                    });
                            } else {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        left: 12,
                                        ..egui::Margin::ZERO
                                    })
                                    .show(ui, |ui| {
                                        if let Some(ref edit) = selected_diff {
                                            render_workspace_diff_editor(
                                                ui, state, tokens, edit, on_command,
                                            );
                                        } else if has_resource_preview {
                                            render_resource_preview_pane(
                                                ui, state, tokens, on_command,
                                            );
                                        } else if let Some(ref path) = selected_file {
                                            render_selected_file_preview(
                                                ui,
                                                state,
                                                tokens,
                                                &project_id,
                                                path,
                                                on_command,
                                            );
                                        }
                                    });
                            }
                        });
                } else {
                    let default_list_h = (avail_h * 0.34).clamp(110.0, 240.0);
                    let max_list_h = (avail_h - 160.0).max(110.0);
                    ResizablePanelGroup::vertical("kestrel_agent_files_split_compact")
                        .panel(
                            ResizablePanel::new()
                                .size(default_list_h)
                                .size_range(90.0..=max_list_h),
                        )
                        .panel(ResizablePanel::new().size_range(140.0..=f32::INFINITY))
                        .show(ui, |ui, index| {
                            if index == 0 {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        bottom: 8,
                                        ..egui::Margin::ZERO
                                    })
                                    .show(ui, |ui| {
                                        ScrollArea::vertical()
                                            .id_salt("kestrel_agent_files_top_scroll")
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                if !visible_staged.is_empty() {
                                                    render_pending_changes_section(
                                                        ui,
                                                        state,
                                                        tokens,
                                                        Some(&project_id),
                                                        &visible_staged,
                                                        on_command,
                                                    );
                                                    ui.add_space(6.0);
                                                    ui.separator();
                                                    ui.add_space(4.0);
                                                }
                                                render_file_tree(
                                                    ui,
                                                    state,
                                                    tokens,
                                                    &project_id,
                                                    &current_path,
                                                    on_command,
                                                );
                                            });
                                    });
                            } else {
                                egui::Frame::NONE
                                    .inner_margin(egui::Margin {
                                        top: 10,
                                        ..egui::Margin::ZERO
                                    })
                                    .show(ui, |ui| {
                                        if let Some(ref edit) = selected_diff {
                                            render_workspace_diff_editor(
                                                ui, state, tokens, edit, on_command,
                                            );
                                        } else if has_resource_preview {
                                            render_resource_preview_pane(
                                                ui, state, tokens, on_command,
                                            );
                                        } else if let Some(ref path) = selected_file {
                                            render_selected_file_preview(
                                                ui,
                                                state,
                                                tokens,
                                                &project_id,
                                                path,
                                                on_command,
                                            );
                                        }
                                    });
                            }
                        });
                }
            },
        );
    } else {
        if !visible_staged.is_empty() {
            render_pending_changes_section(
                ui,
                state,
                tokens,
                Some(&project_id),
                &visible_staged,
                on_command,
            );
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);
        }
        render_file_tree(ui, state, tokens, &project_id, &current_path, on_command);
    }
}

fn render_staged_only_workspace(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    staged: &[StagedEdit],
    selected_diff: Option<StagedEdit>,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let active_edit = selected_diff.or_else(|| staged.first().cloned());
    let avail_w = ui.available_width().max(260.0);
    let avail_h = ui.available_height().max(220.0);
    ui.allocate_ui_with_layout(
        egui::vec2(avail_w, avail_h),
        Layout::top_down(Align::Min),
        |ui| {
            if avail_w >= 520.0 {
                let default_w = (avail_w * 0.36).clamp(180.0, 260.0);
                let max_w = (avail_w - 240.0).max(180.0);
                ResizablePanelGroup::horizontal("kestrel_agent_staged_only_split")
                    .panel(
                        ResizablePanel::new()
                            .size(default_w)
                            .size_range(160.0..=max_w),
                    )
                    .panel(ResizablePanel::new().size_range(220.0..=f32::INFINITY))
                    .show(ui, |ui, index| {
                        if index == 0 {
                            egui::Frame::NONE
                                .inner_margin(egui::Margin {
                                    right: 10,
                                    ..egui::Margin::ZERO
                                })
                                .show(ui, |ui| {
                                    ScrollArea::vertical()
                                        .id_salt("kestrel_agent_staged_left_scroll")
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            render_pending_changes_section(
                                                ui, state, tokens, None, staged, on_command,
                                            );
                                        });
                                });
                        } else if let Some(ref edit) = active_edit {
                            egui::Frame::NONE
                                .inner_margin(egui::Margin {
                                    left: 12,
                                    ..egui::Margin::ZERO
                                })
                                .show(ui, |ui| {
                                    render_workspace_diff_editor(
                                        ui, state, tokens, edit, on_command,
                                    );
                                });
                        }
                    });
            } else {
                let default_list_h = (avail_h * 0.34).clamp(110.0, 240.0);
                let max_list_h = (avail_h - 160.0).max(110.0);
                ResizablePanelGroup::vertical("kestrel_agent_staged_only_split_compact")
                    .panel(
                        ResizablePanel::new()
                            .size(default_list_h)
                            .size_range(90.0..=max_list_h),
                    )
                    .panel(ResizablePanel::new().size_range(140.0..=f32::INFINITY))
                    .show(ui, |ui, index| {
                        if index == 0 {
                            egui::Frame::NONE
                                .inner_margin(egui::Margin {
                                    bottom: 8,
                                    ..egui::Margin::ZERO
                                })
                                .show(ui, |ui| {
                                    ScrollArea::vertical()
                                        .id_salt("kestrel_agent_staged_top_scroll")
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            render_pending_changes_section(
                                                ui, state, tokens, None, staged, on_command,
                                            );
                                        });
                                });
                        } else if let Some(ref edit) = active_edit {
                            egui::Frame::NONE
                                .inner_margin(egui::Margin {
                                    top: 10,
                                    ..egui::Margin::ZERO
                                })
                                .show(ui, |ui| {
                                    render_workspace_diff_editor(
                                        ui, state, tokens, edit, on_command,
                                    );
                                });
                        }
                    });
            }
        },
    );
}

fn render_pending_changes_section(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    project_id: Option<&ProjectId>,
    staged: &[StagedEdit],
    on_command: &mut dyn FnMut(AppCommand),
) {
    let dark_mode = ui.visuals().dark_mode;
    let pending_count = staged
        .iter()
        .filter(|e| {
            matches!(
                e.status,
                StagedEditStatus::Pending | StagedEditStatus::Accepted
            )
        })
        .count();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let title = if pending_count > 0 {
            format!("Pending changes ({pending_count})")
        } else {
            format!("Changes ({})", staged.len())
        };
        ui.label(
            RichText::new(title)
                .small()
                .strong()
                .color(tokens.text_primary),
        );
    });

    if pending_count > 0 {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let accept_all = ui.add(fastframe_ui::Button::primary("Accept All").small());
            accept_all.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Accept and apply all pending changes")
            });
            if accept_all.clicked() {
                on_command(AppCommand::AcceptAllStagedEdits {
                    project_id: project_id.cloned(),
                });
            }
            let reject_all = ui.add(fastframe_ui::Button::new("Reject All").small());
            reject_all.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Reject all pending changes")
            });
            if reject_all.clicked() {
                on_command(AppCommand::RejectAllStagedEdits {
                    project_id: project_id.cloned(),
                });
            }
        });
    }

    ui.add_space(6.0);
    for edit in staged {
        let selected = state.staged_diff_selected_edit.as_ref() == Some(&edit.id);
        let file_name = edit.rel_path.rsplit('/').next().unwrap_or(&edit.rel_path);
        let (badge_bg, badge_fg) = status_badge_colors(edit.status, tokens, dark_mode);
        let fill = if selected {
            ThemeTokens::surface_selected(dark_mode)
        } else {
            tokens.bg_elevated
        };
        let stroke = if selected {
            tokens.accent_primary
        } else {
            tokens.border_subtle
        };
        Frame::NONE
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                let inner_w = ui.available_width();
                ui.set_width(inner_w);
                if inner_w >= 210.0 {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                Tag::custom(
                                    edit.status.label(),
                                    badge_bg,
                                    badge_fg,
                                    tokens.border_subtle,
                                )
                                .small(),
                            );
                            ui.add_space(8.0);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let row_btn = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(file_name)
                                                .monospace()
                                                .small()
                                                .color(tokens.text_primary),
                                        )
                                        .truncate()
                                        .frame(false),
                                    )
                                    .on_hover_text(&edit.rel_path);
                                row_btn.widget_info(|| {
                                    WidgetInfo::selected(
                                        Role::Button,
                                        true,
                                        selected,
                                        format!("Review diff for {}", edit.rel_path),
                                    )
                                });
                                if row_btn.clicked() {
                                    state.staged_diff_selected_edit = Some(edit.id.clone());
                                    state.active_preview_resource_id = None;
                                }
                            });
                        });
                    });
                } else {
                    let row_btn = ui
                        .add(
                            egui::Button::new(
                                RichText::new(file_name)
                                    .monospace()
                                    .small()
                                    .color(tokens.text_primary),
                            )
                            .truncate()
                            .frame(false),
                        )
                        .on_hover_text(&edit.rel_path);
                    row_btn.widget_info(|| {
                        WidgetInfo::selected(
                            Role::Button,
                            true,
                            selected,
                            format!("Review diff for {}", edit.rel_path),
                        )
                    });
                    if row_btn.clicked() {
                        state.staged_diff_selected_edit = Some(edit.id.clone());
                        state.active_preview_resource_id = None;
                    }
                    ui.add_space(3.0);
                    ui.add(
                        Tag::custom(
                            edit.status.label(),
                            badge_bg,
                            badge_fg,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                }
            });
        ui.add_space(5.0);
    }
}

fn build_tree_items(
    state: &UiViewState,
    project_id: &ProjectId,
    dir_path: &str,
    depth: usize,
) -> Vec<TreeItem> {
    if depth > MAX_TREE_DEPTH {
        return Vec::new();
    }
    let key = (project_id.clone(), dir_path.to_owned());
    let Some(Ok(entries)) = state.workspace_entries.get(&key) else {
        return Vec::new();
    };
    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        let is_dir = entry.ends_with('/');
        let normalized = entry.trim_end_matches('/');
        let full_path = if dir_path == "." || normalized.contains('/') {
            normalized.to_owned()
        } else {
            format!("{dir_path}/{normalized}")
        };
        let label = normalized
            .rsplit('/')
            .find(|component| !component.is_empty())
            .unwrap_or(normalized);
        if is_dir {
            let child_key = (project_id.clone(), full_path.clone());
            let mut item = TreeItem::new(format!("{full_path}/"), label).lazy();
            if let Some(Ok(child_entries)) = state.workspace_entries.get(&child_key) {
                if child_entries.is_empty() {
                    item = item.child(
                        TreeItem::new(format!("{full_path}/__empty"), "(empty)").disabled(true),
                    );
                } else {
                    item =
                        item.children(build_tree_items(state, project_id, &full_path, depth + 1));
                }
            }
            items.push(item);
        } else {
            items.push(TreeItem::new(full_path, label));
        }
    }
    items
}

fn render_file_tree(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    project_id: &ProjectId,
    current_path: &str,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let key = (project_id.clone(), current_path.to_owned());
    match state.workspace_entries.get(&key) {
        None => {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Loading folder…")
                        .small()
                        .color(tokens.text_secondary),
                );
            });
            return;
        }
        Some(Err(error)) => {
            ui.label(RichText::new(error).color(tokens.status_error));
            return;
        }
        Some(Ok(entries)) if entries.is_empty() => {
            ui.add(
                Empty::new()
                    .icon(Icon::Folder.image(tokens.text_muted, 18.0))
                    .title("Empty folder")
                    .description("Files created in this folder will show up here.")
                    .min_height(100.0),
            );
            return;
        }
        Some(Ok(_)) => {}
    }

    let items = build_tree_items(state, project_id, current_path, 0);
    let tree_mem_id = Id::unique(("kestrel_workspace_tree_state", project_id.as_str()));
    let mut tree_state = ui
        .data(|d| d.get_temp::<TreeState>(tree_mem_id))
        .unwrap_or_default();
    if let Some((selected_proj, selected_path)) = &state.workspace_selected_file
        && selected_proj == project_id
        && tree_state.selected.as_deref() != Some(selected_path.as_str())
    {
        tree_state.selected = Some(selected_path.clone());
    }

    let max_h = ui.available_height().max(80.0);
    let resp = Tree::new(&mut tree_state, &items)
        .id_salt(("kestrel_workspace_tree", project_id.as_str(), current_path))
        .indent_guides(true)
        .chevrons(true)
        .icons(true)
        .max_height(max_h)
        .accessibility_label("Workspace files")
        .show(ui);

    ui.data_mut(|d| d.insert_temp(tree_mem_id, tree_state));

    if let Some(folder_id) = resp.load_children.or(resp.expanded) {
        let folder_path = folder_id.trim_end_matches('/').to_owned();
        if !folder_path.is_empty() {
            request_directory(state, project_id, folder_path, on_command);
        }
    }

    if let Some(chosen_id) = resp.activated.or(resp.clicked)
        && !chosen_id.ends_with('/')
    {
        state.staged_diff_selected_edit = None;
        state.active_preview_resource_id = None;
        state.workspace_selected_file = Some((project_id.clone(), chosen_id.clone()));
        request_file(state, project_id, chosen_id, on_command);
    }
}

fn render_selected_file_preview(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    project_id: &ProjectId,
    path: &str,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let is_markdown = is_markdown_path(path);
    let mode_id = Id::unique(("kestrel_workspace_md_source", path));
    let mut show_source = ui.data(|d| d.get_temp::<bool>(mode_id).unwrap_or(false));

    ui.horizontal(|ui| {
        ui.label(RichText::new(file_name).strong().color(tokens.text_primary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add(
                Tag::custom(
                    "Read only",
                    tokens.bg_elevated,
                    tokens.text_secondary,
                    tokens.border_subtle,
                )
                .small(),
            );
            if let Some(Ok(content)) = state
                .workspace_file_previews
                .get(&(project_id.clone(), path.to_owned()))
            {
                let copy_btn = ui.add(fastframe_ui::Button::ghost("Copy").xsmall());
                copy_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Copy {file_name}"))
                });
                if copy_btn.clicked() {
                    ui.ctx().copy_text(content.clone());
                }
            }
            if is_markdown {
                let toggle_label = if show_source { "Preview" } else { "Source" };
                let toggle_btn = ui.add(fastframe_ui::Button::ghost(toggle_label).xsmall());
                toggle_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Switch {file_name} to {toggle_label}"),
                    )
                });
                if toggle_btn.clicked() {
                    show_source = !show_source;
                    ui.data_mut(|d| d.insert_temp(mode_id, show_source));
                }
            }
        });
    });

    ui.add_space(6.0);

    let file_key = (project_id.clone(), path.to_owned());
    match state.workspace_file_previews.get(&file_key).cloned() {
        None => {
            request_file(state, project_id, path.to_owned(), on_command);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Loading preview…")
                        .small()
                        .color(tokens.text_secondary),
                );
            });
        }
        Some(Err(error)) => {
            ui.label(RichText::new(error).color(tokens.status_error));
        }
        Some(Ok(content)) => {
            if content.len() >= WORKSPACE_READ_LIMIT_BYTES {
                ui.label(
                    RichText::new("Preview limited to the first 256 KiB.")
                        .small()
                        .color(tokens.text_secondary),
                );
                ui.add_space(4.0);
            }
            render_file_content(ui, state, path, &content, is_markdown && !show_source);
        }
    }
}

fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn render_file_content(
    ui: &mut Ui,
    state: &UiViewState,
    path: &str,
    content: &str,
    render_markdown: bool,
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    if render_markdown {
        ScrollArea::vertical()
            .id_salt(("kestrel_workspace_preview_md", path))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                TextView::markdown(content)
                    .text_size(14.0 * font_scale)
                    .show(ui);
            });
        return;
    }

    let ext = path.rsplit('.').next().unwrap_or_default();
    let language = Language::from_extension(ext);
    let mut text = content.to_owned();
    let available_h = ui.available_height().max(120.0);
    let line_count = content.lines().count().clamp(1, 40);
    CodeEditor::new(&mut text)
        .language(language)
        .style(&KestrelCodeEditorStyle)
        .readonly(true)
        .line_numbers(true)
        .find(true)
        .rows(line_count)
        .max_height(available_h)
        .font(FontId::new(13.0 * font_scale, FontFamily::Monospace))
        .id_salt(("kestrel_workspace_preview_code", path))
        .show(ui);
}

fn request_directory(
    state: &mut UiViewState,
    project_id: &ProjectId,
    relative_path: String,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let key = (project_id.clone(), relative_path.clone());
    if state.workspace_entries.contains_key(&key)
        || !state.workspace_directories_loading.insert(key)
    {
        return;
    }
    on_command(AppCommand::BrowseWorkspace {
        project_id: project_id.clone(),
        relative_path,
    });
}

fn request_file(
    state: &mut UiViewState,
    project_id: &ProjectId,
    relative_path: String,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let key = (project_id.clone(), relative_path.clone());
    if state.workspace_file_previews.contains_key(&key)
        || !state.workspace_files_loading.insert(key)
    {
        return;
    }
    on_command(AppCommand::ReadWorkspaceFile {
        project_id: project_id.clone(),
        relative_path,
    });
}

fn render_contextual_artifacts(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let active_conv_id = state
        .active_chat
        .conversation
        .as_ref()
        .map(|c| c.id.clone());
    let active_project_id = state.active_project_id.clone();

    let project_versions: Vec<_> = active_project_id
        .as_ref()
        .and_then(|pid| state.artifact_versions_by_project.get(pid))
        .cloned()
        .unwrap_or_default();

    let session_generated: Vec<_> = state
        .session_resources
        .values()
        .filter(|r| {
            matches!(
                r.origin,
                kestrel_core::resources::ResourceOrigin::AgentGenerated
                    | kestrel_core::resources::ResourceOrigin::ToolProduced
            ) && active_conv_id.as_ref().is_none_or(|cid| {
                r.session_id.as_ref() == Some(cid)
                    || (active_project_id.is_some() && r.project_id == active_project_id)
            })
        })
        .cloned()
        .collect();

    let applied_work_edits: Vec<_> = state
        .staged_edits
        .iter()
        .filter(|e| {
            e.status == kestrel_core::domain::StagedEditStatus::Applied
                && active_conv_id
                    .as_ref()
                    .is_some_and(|cid| e.conversation_id.as_ref() == Some(cid))
        })
        .cloned()
        .collect();

    let mut seen_keys = std::collections::HashSet::<String>::new();

    ScrollArea::vertical()
        .id_salt("kestrel_ctx_artifacts_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if project_versions.is_empty()
                && session_generated.is_empty()
                && applied_work_edits.is_empty()
            {
                crate::components::empty_state_card(
                    ui,
                    Icon::FileText,
                    "No artifacts yet",
                    "Generated documents, spreadsheets, diagrams, and web previews for this chat or project appear here.",
                    None,
                    tokens,
                    font_scale,
                );
                return;
            }

            for res in &session_generated {
                let key = res
                    .rel_path
                    .clone()
                    .unwrap_or_else(|| res.name.clone())
                    .to_ascii_lowercase();
                if !seen_keys.insert(key) {
                    continue;
                }
                crate::components::resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&res.name)
                                .strong()
                                .color(tokens.text_primary),
                        );
                        crate::components::status_badge(
                            ui,
                            res.lifecycle.label(),
                            tokens.accent_primary,
                            tokens,
                        );
                    });
                    if let Some(ref rel) = res.rel_path {
                        ui.label(
                            RichText::new(rel)
                                .small()
                                .monospace()
                                .color(tokens.text_muted),
                        );
                    }
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if ui
                            .add(fastframe_ui::Button::new("Preview").small())
                            .clicked()
                        {
                            on_command(AppCommand::OpenResourcePreview {
                                resource_id: res.id.clone(),
                                source_message_id: None,
                            });
                        }
                        if ui
                            .add(
                                fastframe_ui::Button::ghost("Open")
                                    .small()
                                    .tooltip("Open with system default app"),
                            )
                            .clicked()
                        {
                            on_command(AppCommand::OpenResourceExternal {
                                resource_id: res.id.clone(),
                            });
                        }
                    });
                });
                ui.add_space(6.0);
            }

            for edit in applied_work_edits.iter().rev() {
                let key = edit.rel_path.to_ascii_lowercase();
                if !seen_keys.insert(key) {
                    continue;
                }
                let filename = std::path::Path::new(&edit.rel_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&edit.rel_path);
                crate::components::resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(filename)
                                .strong()
                                .color(tokens.text_primary),
                        );
                        crate::components::status_badge(
                            ui,
                            "Created",
                            tokens.status_ok,
                            tokens,
                        );
                    });
                    if !edit.description.trim().is_empty() {
                        ui.label(
                            RichText::new(&edit.description)
                                .small()
                                .color(tokens.text_secondary),
                        );
                    }
                    ui.label(
                        RichText::new(&edit.rel_path)
                            .small()
                            .monospace()
                            .color(tokens.text_muted),
                    );
                    ui.add_space(4.0);
                    if ui
                        .add(
                            fastframe_ui::Button::primary("Open")
                                .small()
                                .tooltip("Open with system default app"),
                        )
                        .clicked()
                    {
                        on_command(AppCommand::OpenWorkspaceFileExternal {
                            project_id: edit.project_id.clone(),
                            conversation_id: edit.conversation_id.clone(),
                            rel_path: edit.rel_path.clone(),
                        });
                    }
                });
                ui.add_space(6.0);
            }

            for ver in &project_versions {
                let key = ver.original_filename.to_ascii_lowercase();
                if !seen_keys.insert(key) {
                    continue;
                }
                crate::components::resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&ver.original_filename)
                                .strong()
                                .color(tokens.text_primary),
                        );
                        crate::components::status_badge(
                            ui,
                            &format!("v{}", ver.version_number),
                            tokens.accent_primary,
                            tokens,
                        );
                    });
                    if !ver.change_description.trim().is_empty() {
                        ui.label(
                            RichText::new(&ver.change_description)
                                .small()
                                .color(tokens.text_secondary),
                        );
                    }
                    ui.label(
                        RichText::new(&ver.stored_path)
                            .small()
                            .monospace()
                            .color(tokens.text_muted),
                    );
                    ui.add_space(4.0);
                    if ui
                        .add(
                            fastframe_ui::Button::ghost("Open")
                                .small()
                                .tooltip("Open with system default app"),
                        )
                        .clicked()
                    {
                        on_command(AppCommand::OpenWorkspaceFileExternal {
                            project_id: Some(ver.project_id.clone()),
                            conversation_id: active_conv_id.clone(),
                            rel_path: ver.stored_path.clone(),
                        });
                    }
                });
                ui.add_space(6.0);
            }
        });
}

fn render_contextual_sources(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let sources: Vec<_> = state
        .session_resources
        .values()
        .filter(|r| {
            state.active_chat.conversation.as_ref().is_none_or(|c| {
                r.session_id.as_ref() == Some(&c.id)
                    || (state.active_project_id.is_some()
                        && r.project_id == state.active_project_id)
            })
        })
        .cloned()
        .collect();

    ScrollArea::vertical()
        .id_salt("kestrel_ctx_sources_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if sources.is_empty() {
                crate::components::empty_state_card(
                    ui,
                    Icon::BookOpen,
                    "No cited sources",
                    "Files and web pages referenced in this conversation will appear here with provenance.",
                    None,
                    tokens,
                    font_scale,
                );
                return;
            }
            for res in &sources {
                crate::components::resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(&res.name)
                            .strong()
                            .color(tokens.text_primary),
                    );
                    if let Some(ref rel) = res.rel_path {
                        ui.label(
                            RichText::new(rel)
                                .small()
                                .monospace()
                                .color(tokens.text_muted),
                        );
                    }
                });
                ui.add_space(6.0);
            }
        });
}

fn render_contextual_knowledge(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let files: Vec<_> = state
        .active_project_id
        .as_ref()
        .and_then(|pid| state.project_files.get(pid))
        .cloned()
        .unwrap_or_default();

    ScrollArea::vertical()
        .id_salt("kestrel_ctx_knowledge_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if files.is_empty() {
                if crate::components::empty_state_card(
                    ui,
                    Icon::BookOpen,
                    "No bound knowledge files",
                    "Attach documents inside a Project to ground responses with Hybrid FTS5 + Vector retrieval.",
                    Some("Open Knowledge"),
                    tokens,
                    font_scale,
                ) {
                    state.open_knowledge();
                }
                return;
            }
            for f in &files {
                crate::components::resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(Icon::FileText.image(tokens.text_secondary, 13.0));
                        ui.label(
                            RichText::new(&f.filename)
                                .small()
                                .monospace()
                                .color(tokens.text_primary),
                        );
                    });
                });
                ui.add_space(6.0);
            }
        });
}

fn render_contextual_history(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let mut versions: Vec<_> = state
        .active_project_id
        .as_ref()
        .and_then(|pid| state.artifact_versions_by_project.get(pid))
        .cloned()
        .unwrap_or_default();
    versions.sort_by_key(|a| std::cmp::Reverse(a.version_number));

    ScrollArea::vertical()
        .id_salt("kestrel_ctx_history_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if versions.is_empty() {
                crate::components::empty_state_card(
                    ui,
                    Icon::TemporaryChat,
                    "No revision history yet",
                    "Every generated artifact revision and update will be tracked here.",
                    None,
                    tokens,
                    font_scale,
                );
                return;
            }
            for ver in &versions {
                crate::components::resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        crate::components::status_badge(
                            ui,
                            &format!("v{}", ver.version_number),
                            tokens.text_secondary,
                            tokens,
                        );
                        ui.label(
                            RichText::new(&ver.original_filename)
                                .strong()
                                .color(tokens.text_primary),
                        );
                    });
                    if !ver.change_description.trim().is_empty() {
                        ui.label(
                            RichText::new(&ver.change_description)
                                .small()
                                .color(tokens.text_muted),
                        );
                    }
                });
                ui.add_space(6.0);
            }
        });
}
