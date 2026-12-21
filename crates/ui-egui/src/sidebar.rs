//! Airy left navigation rail with vector icons, keyboard shortcut hints,
//! newest-first conversation list with contextual rename/delete actions, and
//! primary provider connection status pill.

use egui::{
    Align, Atom, Button, Color32, CornerRadius, Frame, Key, Layout, Margin, Panel, RichText, Role,
    Stroke, TextEdit, Ui, Vec2, WidgetInfo,
};
use kestrel_core::events::AppCommand;

use crate::icons::{Icon, icon_atom};
use crate::state::{ActiveView, ProviderHealthState, ProviderUiState, UiViewState};
use crate::theme::ThemeTokens;

const SIDEBAR_WIDTH: f32 = 264.0;

#[cfg(target_os = "macos")]
const MOD_LABEL: &str = "Cmd";
#[cfg(not(target_os = "macos"))]
const MOD_LABEL: &str = "Ctrl";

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
        .inner_margin(Margin::symmetric(12, 12));

    let avail_w = ui.available_width();
    let default_w = SIDEBAR_WIDTH.min((avail_w * 0.55).max(148.0));
    let min_w = if avail_w < 420.0 { 140.0 } else { 206.0 };

    Panel::left("kestrel_sidebar")
        .resizable(true)
        .default_size(default_w)
        .size_range(min_w..=360.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            // On very short compact viewports (e.g. 320x240 @ 1.50x), wrap the full sidebar
            // in an outer vertical scroll area so the bottom provider pill never clips off-screen.
            if ui.available_height() < 340.0 {
                egui::ScrollArea::vertical()
                    .id_salt("kestrel_sidebar_compact_outer")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        render_sidebar_contents(ui, state, tokens, selected_fill, true, on_command);
                    });
            } else {
                render_sidebar_contents(ui, state, tokens, selected_fill, false, on_command);
            }
        });
}

fn render_sidebar_contents(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    selected_fill: Color32,
    compact_outer_scroll: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let btn_h = (ui.text_style_height(&egui::TextStyle::Button) + 11.0).max(30.0);
    let row_h = (ui.text_style_height(&egui::TextStyle::Body) + 10.0).max(28.0);
    let icon_sz = (15.0 * font_scale).clamp(13.0, 20.0);
    let show_shortcuts = ui.available_width() >= 185.0;

    // Top bar: clean Kestrel wordmark + borderless vector sidebar toggle.
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Kestrel")
                .font(fastframe_fonts::Weight::SemiBold.font_id(16.5 * font_scale))
                .color(tokens.text_primary),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let toggle_resp = ui
                .add(
                    Button::new(icon_atom(
                        Icon::SidebarToggle,
                        icon_sz,
                        tokens.text_secondary,
                    ))
                    .frame(false)
                    .min_size(Vec2::splat(26.0)),
                )
                .on_hover_text(format!("Collapse sidebar ({MOD_LABEL}+B)"));
            if toggle_resp.has_focus() {
                draw_focus_ring(ui, toggle_resp.rect, 6, tokens);
            }
            toggle_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Collapse sidebar"));
            if toggle_resp.clicked() {
                on_command(state.toggle_sidebar());
            }
        });
    });

    ui.add_space(10.0);

    let new_chat_shortcut = show_shortcuts.then(|| format!("{MOD_LABEL}+N"));
    let temp_chat_shortcut = show_shortcuts.then(|| format!("{MOD_LABEL}+Shift+N"));
    let search_shortcut = show_shortcuts.then(|| format!("{MOD_LABEL}+K"));
    let settings_shortcut = show_shortcuts.then(|| format!("{MOD_LABEL}+,"));

    // Global primary navigation (Open WebUI–inspired grouped shell, Simple Mode calm by default).
    render_nav_item(
        ui,
        Icon::NewChat,
        icon_sz,
        "New Chat",
        new_chat_shortcut.as_deref(),
        btn_h,
        matches!(state.active_view, ActiveView::Home)
            && !state.active_chat.ephemeral
            && state.active_chat.conversation.is_none(),
        selected_fill,
        tokens,
        Some(&format!("Start a new conversation ({MOD_LABEL}+N)")),
        || {
            let mut cmds = Vec::new();
            if state.active_project_id.is_some() {
                state.select_project(None, &mut cmds);
            }
            state.begin_new_chat(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        },
    );
    ui.add_space(2.0);
    render_nav_item(
        ui,
        Icon::TemporaryChat,
        icon_sz,
        "Temporary Chat",
        temp_chat_shortcut.as_deref(),
        btn_h,
        matches!(state.active_view, ActiveView::Home) && state.active_chat.ephemeral,
        selected_fill,
        tokens,
        Some(&format!(
            "Start a memory-only chat not saved to disk ({MOD_LABEL}+Shift+N)"
        )),
        || {
            let mut cmds = Vec::new();
            state.begin_temporary_chat(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        },
    );
    ui.add_space(2.0);
    render_nav_item(
        ui,
        Icon::Search,
        icon_sz,
        "Search",
        search_shortcut.as_deref(),
        btn_h,
        state.quick_search.open,
        selected_fill,
        tokens,
        Some(&format!(
            "Search chats, projects, workspace resources & commands ({MOD_LABEL}+K)"
        )),
        || state.open_quick_search(),
    );

    ui.add_space(10.0);

    render_nav_item(
        ui,
        Icon::Projects,
        icon_sz,
        "Projects",
        None,
        btn_h,
        matches!(state.active_view, ActiveView::Projects),
        selected_fill,
        tokens,
        Some("Organize conversations into projects with shared files and custom instructions"),
        || state.open_projects(),
    );
    ui.add_space(2.0);
    let learn_due_hint = (state.learn_total_due_flashcards > 0)
        .then(|| state.learn_total_due_flashcards.to_string());
    render_nav_item(
        ui,
        Icon::BookOpen,
        icon_sz,
        "Learn",
        learn_due_hint.as_deref(),
        btn_h,
        matches!(state.active_view, ActiveView::Learn),
        selected_fill,
        tokens,
        Some("Grounded study notebooks, project paths, and spaced-repetition flashcards"),
        || {
            state.open_learn();
            on_command(AppCommand::LoadLearnNotebooks);
        },
    );
    ui.add_space(2.0);
    let active_jobs_count = state
        .background_jobs
        .iter()
        .filter(|j| {
            matches!(
                j.status,
                kestrel_core::domain::BackgroundJobStatus::Queued
                    | kestrel_core::domain::BackgroundJobStatus::Running
            )
        })
        .count();
    let activity_hint = (active_jobs_count > 0).then(|| active_jobs_count.to_string());
    render_nav_item(
        ui,
        Icon::Activity,
        icon_sz,
        "Activity",
        activity_hint.as_deref(),
        btn_h,
        matches!(state.active_view, ActiveView::Activity),
        selected_fill,
        tokens,
        Some("View running agent tasks, background jobs, and pending approvals"),
        || state.open_activity(),
    );

    // Collapsible WORKSPACE section (collapsed by default in Simple Mode, expanded in Advanced Mode).
    ui.add_space(8.0);
    let ws_chevron = if state.sidebar_workspace_expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let ws_header = ui
        .add_sized(
            [ui.available_width(), 22.0],
            Button::new((
                RichText::new("Library").small().color(tokens.text_muted),
                Atom::grow(),
                icon_atom(ws_chevron, 12.0, tokens.text_muted),
            ))
            .frame(false),
        )
        .on_hover_text(
            "Toggle Workspace resources (Assistants, Models, Knowledge, Skills, Prompts, Tools)",
        );
    if ws_header.has_focus() {
        draw_focus_ring(ui, ws_header.rect, 6, tokens);
    }
    ws_header.widget_info(|| {
        WidgetInfo::selected(
            Role::Button,
            true,
            state.sidebar_workspace_expanded,
            "Workspace section",
        )
    });
    if ws_header.clicked() {
        state.sidebar_workspace_expanded = !state.sidebar_workspace_expanded;
    }

    if state.sidebar_workspace_expanded {
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::LayoutGrid,
            icon_sz,
            "Workspace",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Workspace),
            selected_fill,
            tokens,
            Some("Unified overview of reusable Workspace resources"),
            || state.open_workspace(),
        );
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::Assistants,
            icon_sz,
            "Assistants",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Assistants),
            selected_fill,
            tokens,
            Some("Manage reusable assistant presets and base models"),
            || state.open_assistants(),
        );
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::BookOpen,
            icon_sz,
            "Knowledge",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Knowledge),
            selected_fill,
            tokens,
            Some("Browse project sources, indexed documents, and retrieval status"),
            || state.open_knowledge(),
        );
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::Lightbulb,
            icon_sz,
            "Memory",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Memory),
            selected_fill,
            tokens,
            Some("Inspect durable facts, verified fixes, and project decisions"),
            || state.open_memory(),
        );
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::FileText,
            icon_sz,
            "Skills",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Skills),
            selected_fill,
            tokens,
            Some("Manage Agent Skills (SKILL.md) playbooks"),
            || {
                let mut cmds = Vec::new();
                state.skills_view_tab = crate::state::SkillsViewTab::Skills;
                state.open_skills(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            },
        );
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::Terminal,
            icon_sz,
            "Prompts",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Prompts),
            selected_fill,
            tokens,
            Some("Manage reusable slash-command prompt templates"),
            || state.open_prompts(),
        );
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::Wrench,
            icon_sz,
            "Tools",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Tools),
            selected_fill,
            tokens,
            Some("Inspect built-in tools, MCP servers, schemas, and permissions"),
            || state.open_tools(),
        );
    }

    ui.add_space(2.0);
    render_nav_item(
        ui,
        Icon::Models,
        icon_sz,
        "Models",
        None,
        btn_h,
        matches!(state.active_view, ActiveView::Models),
        selected_fill,
        tokens,
        Some("Browse, download, and configure models"),
        || {
            let mut cmds = Vec::new();
            state.open_models(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        },
    );
    if state.settings.advanced_mode {
        ui.add_space(2.0);
        render_nav_item(
            ui,
            Icon::Providers,
            icon_sz,
            "Providers",
            None,
            btn_h,
            matches!(state.active_view, ActiveView::Providers),
            selected_fill,
            tokens,
            Some("Configure local Lemonade and remote OpenAI-compatible providers"),
            || state.open_providers(),
        );
    }
    ui.add_space(2.0);
    render_nav_item(
        ui,
        Icon::Settings,
        icon_sz,
        "Settings",
        settings_shortcut.as_deref(),
        btn_h,
        matches!(state.active_view, ActiveView::Settings(_)),
        selected_fill,
        tokens,
        Some(&format!("Open Settings ({MOD_LABEL}+,)")),
        || state.open_last_settings(),
    );

    ui.add_space(14.0);
    let active_project_header = state
        .active_project()
        .map(|p| (p.id.clone(), p.name.clone()));
    if let Some((_pid, project_name)) = &active_project_header {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.add(Icon::Folder.image(tokens.accent_primary, 13.0));
            ui.add(
                egui::Label::new(
                    RichText::new(project_name)
                        .small()
                        .strong()
                        .color(tokens.text_primary),
                )
                .truncate(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clear_btn = ui
                    .add(
                        Button::new(icon_atom(Icon::Close, 12.0, tokens.text_muted))
                            .frame(false)
                            .min_size(Vec2::splat(20.0)),
                    )
                    .on_hover_text("Leave project filter and show all chats");
                clear_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("Leave project {project_name}"))
                });
                if clear_btn.clicked() {
                    let mut cmds = Vec::new();
                    state.select_project(None, &mut cmds);
                    for cmd in cmds {
                        on_command(cmd);
                    }
                }
            });
        });
    } else {
        ui.label(RichText::new("Chats").small().color(tokens.text_muted));
    }
    ui.add_space(6.0);

    let footer_height = btn_h + 18.0;
    let list_height = if compact_outer_scroll {
        120.0
    } else {
        (ui.available_height() - footer_height).max(24.0)
    };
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
            let visible_convs: Vec<kestrel_core::domain::ConversationSummary> = state
                .visible_conversations_for_sidebar()
                .into_iter()
                .cloned()
                .collect();

            if visible_convs.is_empty() {
                let empty_msg = if active_project_header.is_some() {
                    "No chats in this project yet."
                } else {
                    "No chats yet."
                };
                ui.label(RichText::new(empty_msg).small().color(tokens.text_muted));
                return;
            }

            let active_conv_id = (!state.active_chat.ephemeral)
                .then(|| state.active_chat.conversation.as_ref().map(|c| &c.id))
                .flatten();
            let renaming_id = state.sidebar_renaming.as_ref().map(|(id, _)| id.clone());

            for summary in &visible_convs {
                let is_selected = active_conv_id == Some(&summary.id);
                let is_streaming = state.streaming_conversations.contains_key(&summary.id);
                let is_renaming = renaming_id.as_ref() == Some(&summary.id);

                ui.push_id(summary.id.as_str(), |ui| {
                    if is_renaming {
                        if let Some((_, ref mut draft)) = state.sidebar_renaming {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let edit_w = (ui.available_width() - 88.0).clamp(50.0, 220.0);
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
                                if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                    deferred_commit_rename = true;
                                }
                                let save_btn =
                                    ui.add(fastframe_ui::Button::primary("Save").small());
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
                                let cancel_btn =
                                    ui.add(fastframe_ui::Button::new("Cancel").small());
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

                    // Keep conversation rows serene like the reference; reveal compact
                    // rename/delete vector actions on hover, active selection, or focus.
                    let full_w = ui.available_width();
                    let row_rect = rect_from_cursor(ui, full_w, row_h);
                    let pointer_on_row = ui.rect_contains_pointer(row_rect);
                    let focus_mem_id = ui.scope_id().with("row_actions_focused");
                    let prev_focused =
                        ui.data(|d| d.get_temp::<bool>(focus_mem_id).unwrap_or(false));
                    let show_actions = is_selected || pointer_on_row || prev_focused;

                    let action_icon_sz = (13.0 * font_scale).clamp(12.0, 16.0);
                    let action_btn_w = (22.0 * font_scale).clamp(20.0, 28.0);
                    let actions_reserve = if show_actions {
                        action_btn_w * 2.0 + 8.0
                    } else {
                        0.0
                    };

                    let mut row_or_action_focused = false;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let row_width = (full_w - actions_reserve).max(48.0);
                        let display_title = if is_streaming {
                            format!("… {}", summary.title)
                        } else {
                            summary.title.clone()
                        };
                        let fill = if is_selected {
                            selected_fill
                        } else {
                            Color32::TRANSPARENT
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
                                Button::new((label, Atom::grow()))
                                    .fill(fill)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(8))
                                    .truncate(),
                            )
                            .on_hover_text(&summary.title);
                        if row_btn.has_focus() {
                            row_or_action_focused = true;
                            draw_focus_ring(ui, row_btn.rect, 8, tokens);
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

                        if show_actions {
                            let rename_btn = ui
                                .add_sized(
                                    [action_btn_w, row_h],
                                    Button::new(icon_atom(
                                        Icon::Edit,
                                        action_icon_sz,
                                        tokens.text_muted,
                                    ))
                                    .frame(false),
                                )
                                .on_hover_text("Rename conversation");
                            if rename_btn.has_focus() {
                                row_or_action_focused = true;
                                draw_focus_ring(ui, rename_btn.rect, 5, tokens);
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
                                    Button::new(icon_atom(
                                        Icon::Trash,
                                        action_icon_sz,
                                        if is_streaming {
                                            tokens.border_subtle
                                        } else {
                                            tokens.text_muted
                                        },
                                    ))
                                    .frame(false)
                                    .min_size(Vec2::new(action_btn_w, row_h)),
                                )
                                .on_hover_text("Delete conversation")
                                .on_disabled_hover_text("Stop active stream before deleting");
                            if del_btn.has_focus() {
                                row_or_action_focused = true;
                                draw_focus_ring(ui, del_btn.rect, 5, tokens);
                            }
                            del_btn.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    !is_streaming,
                                    format!("Delete {}", summary.title),
                                )
                            });
                            if del_btn.clicked() {
                                deferred_delete = Some((summary.id.clone(), summary.title.clone()));
                            }
                        }
                    });
                    if row_or_action_focused != prev_focused {
                        ui.data_mut(|d| {
                            d.insert_temp(focus_mem_id, row_or_action_focused);
                        });
                        ui.ctx().request_repaint();
                    }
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
    let footer_hover_text = if remote_count > 0 {
        format!("{footer_status_text} (+{remote_count} remote) — open Providers")
    } else {
        format!("{footer_status_text} — open Providers")
    };
    if remote_count > 0 {
        footer_status_text.push_str(&format!(" · +{remote_count} remote"));
    }

    let active_jobs = state.active_background_job_count();
    let total_jobs = state.background_jobs.len();

    let mut render_footer = |ui: &mut Ui| {
        if total_jobs > 0 {
            let jobs_text = if active_jobs > 0 {
                format!("Background Jobs ({active_jobs} running)")
            } else {
                format!("Background Jobs ({total_jobs})")
            };
            let jobs_btn = ui.add_sized(
                [ui.available_width(), btn_h * 0.85],
                Button::new(RichText::new(&jobs_text).small().color(if active_jobs > 0 {
                    tokens.status_warn
                } else {
                    tokens.text_secondary
                }))
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8)),
            );
            jobs_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Toggle Background Jobs Panel")
            });
            if jobs_btn.clicked() {
                state.jobs_drawer_open = !state.jobs_drawer_open;
            }
            ui.add_space(6.0);
        }

        let dot = Atom::paint(Vec2::splat(8.0), move |ui, args| {
            ui.painter()
                .circle_filled(args.rect.center(), 3.5, footer_status_color);
        });
        let footer_btn = ui
            .add_sized(
                [ui.available_width(), btn_h],
                Button::new((
                    dot,
                    RichText::new(footer_status_text.clone())
                        .small()
                        .color(tokens.text_secondary),
                    Atom::grow(),
                ))
                .fill(tokens.bg_elevated)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .truncate(),
            )
            .on_hover_text(footer_hover_text.as_str());
        if footer_btn.has_focus() {
            draw_focus_ring(ui, footer_btn.rect, 10, tokens);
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
    };

    if compact_outer_scroll {
        ui.add_space(8.0);
        render_footer(ui);
        ui.add_space(4.0);
    } else {
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(2.0);
            render_footer(ui);
            ui.add_space(6.0);
        });
    }
}

fn rect_from_cursor(ui: &Ui, width: f32, height: f32) -> egui::Rect {
    egui::Rect::from_min_size(ui.cursor().min, Vec2::new(width, height))
}

fn draw_focus_ring(ui: &Ui, rect: egui::Rect, radius: u8, tokens: &ThemeTokens) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(2.0, tokens.focus_ring),
        egui::StrokeKind::Outside,
    );
}

#[expect(clippy::too_many_arguments)]
fn render_nav_item(
    ui: &mut Ui,
    icon: Icon,
    icon_size: f32,
    label: &str,
    shortcut: Option<&str>,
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
    let fg = if selected {
        tokens.text_primary
    } else {
        tokens.text_secondary
    };
    let body_size = ui
        .style()
        .text_styles
        .get(&egui::TextStyle::Body)
        .map_or(15.0, |f| f.size);
    let text = if selected {
        RichText::new(label)
            .font(fastframe_fonts::Weight::SemiBold.font_id(body_size))
            .color(fg)
    } else {
        RichText::new(label).color(fg)
    };
    let btn = if let Some(sc) = shortcut {
        Button::new((icon_atom(icon, icon_size, fg), text))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8))
            .gap(8.0)
            .truncate()
            .shortcut_text(RichText::new(sc).small().color(tokens.text_muted))
    } else {
        Button::new((icon_atom(icon, icon_size, fg), text, Atom::grow()))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8))
            .gap(8.0)
            .truncate()
    };

    let mut resp = ui.add_sized([ui.available_width(), height], btn);
    if resp.has_focus() {
        draw_focus_ring(ui, resp.rect, 8, tokens);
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
