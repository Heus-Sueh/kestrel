//! Keyboard-first Quick Search (`Ctrl+K`) modal backed by SQLite FTS5 and quick navigation actions.

use std::time::Duration;

use egui::{
    Align, Atom, Button, Color32, Context, CornerRadius, Id, Key, Layout, Modifiers, RichText,
    Role, ScrollArea, Stroke, Ui, Vec2, WidgetInfo,
};
use fastframe_ui::{Button as FfButton, Dialog, DialogEntrance, Empty, Input, Kbd};
use kestrel_core::domain::ConversationId;
use kestrel_core::events::AppCommand;

use crate::icons::{Icon, icon_atom};
use crate::state::UiViewState;
use crate::theme::ThemeTokens;

const SEARCH_DEBOUNCE_MS: u64 = 120;

#[derive(Debug, Clone)]
enum QuickSearchEntry {
    Action {
        icon: Icon,
        label: &'static str,
        subtitle: &'static str,
        kind: QuickActionKind,
    },
    Conversation {
        id: ConversationId,
        title: String,
        snippet: String,
    },
    Project {
        id: kestrel_core::domain::ProjectId,
        name: String,
        description: String,
    },
    Assistant {
        name: String,
        model: String,
    },
    Skill {
        slug: String,
        description: String,
    },
    Prompt {
        name: String,
        category: String,
    },
    Artifact {
        title: String,
        path: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuickActionKind {
    NewChat,
    TemporaryChat,
    OpenWorkspace,
    OpenActivity,
    OpenAssistants,
    OpenKnowledge,
    OpenSkills,
    OpenPrompts,
    OpenTools,
    OpenModels,
    OpenProviders,
    OpenSettings,
}

const ALL_QUICK_ACTIONS: [(Icon, &str, &str, QuickActionKind); 12] = [
    (
        Icon::NewChat,
        "New Chat",
        "Start a fresh persisted conversation",
        QuickActionKind::NewChat,
    ),
    (
        Icon::TemporaryChat,
        "New Temporary Chat",
        "Memory-only chat, never saved to SQLite or search",
        QuickActionKind::TemporaryChat,
    ),
    (
        Icon::LayoutGrid,
        "Open Workspace",
        "Overview of Assistants, Knowledge, Skills, Prompts, and Tools",
        QuickActionKind::OpenWorkspace,
    ),
    (
        Icon::Activity,
        "Open Activity",
        "Live agent runs, background jobs, and pending approvals",
        QuickActionKind::OpenActivity,
    ),
    (
        Icon::Assistants,
        "Open Assistants",
        "Create and launch reusable assistant presets",
        QuickActionKind::OpenAssistants,
    ),
    (
        Icon::BookOpen,
        "Open Knowledge",
        "Browse project sources and retrieval status",
        QuickActionKind::OpenKnowledge,
    ),
    (
        Icon::FileText,
        "Open Skills",
        "Manage SKILL.md playbooks",
        QuickActionKind::OpenSkills,
    ),
    (
        Icon::Terminal,
        "Open Prompts",
        "Reusable slash-command prompt templates",
        QuickActionKind::OpenPrompts,
    ),
    (
        Icon::Wrench,
        "Open Tools",
        "Inspect built-in tools, MCP servers, and permissions",
        QuickActionKind::OpenTools,
    ),
    (
        Icon::Models,
        "Open Models",
        "Browse, download, and configure models",
        QuickActionKind::OpenModels,
    ),
    (
        Icon::Providers,
        "Open Providers",
        "Configure Lemonade and OpenAI-compatible endpoints",
        QuickActionKind::OpenProviders,
    ),
    (
        Icon::Settings,
        "Open Settings",
        "Appearance, inference defaults, hardware, and shortcuts",
        QuickActionKind::OpenSettings,
    ),
];

/// Renders the `Ctrl+K` Quick Search modal when `state.quick_search.open` is true.
pub fn render_quick_search_modal(
    ctx: &Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    if !state.quick_search.open {
        return;
    }

    let now_ms = (ctx.input(|i| i.time) * 1000.0).max(0.0) as u64;

    // Fire pending debounced search cleanly without causing continuous repaints once dispatched.
    if let Some(due_ms) = state.quick_search.pending_debounce_until_ms {
        if now_ms >= due_ms {
            let mut cmds = Vec::new();
            state.dispatch_quick_search(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        } else {
            let remaining = (due_ms - now_ms).min(SEARCH_DEBOUNCE_MS);
            ctx.request_repaint_after(Duration::from_millis(remaining.max(1)));
        }
    }

    let entries = build_entries(state);
    if entries.is_empty() {
        state.quick_search.selected_index = 0;
    } else if state.quick_search.selected_index >= entries.len() {
        state.quick_search.selected_index = entries.len() - 1;
    }

    // Gate Up/Down/Enter interception on the search input holding focus so Tab-focused
    // buttons (e.g. "Close" or a specific result row) respond naturally to Enter.
    let search_input_id = Id::unique("kestrel_quick_search_input");
    let edit_id_slot = search_input_id.with("edit_focus_id");
    let focused_target_id = ctx
        .data(|d| d.get_temp::<Id>(edit_id_slot))
        .unwrap_or(search_input_id);
    let search_input_focused = ctx.memory(|m| m.has_focus(focused_target_id));
    let mut execute_selected = false;
    if !entries.is_empty() && search_input_focused {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
            state.quick_search.selected_index =
                (state.quick_search.selected_index + 1) % entries.len();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
            state.quick_search.selected_index = if state.quick_search.selected_index == 0 {
                entries.len() - 1
            } else {
                state.quick_search.selected_index - 1
            };
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
            execute_selected = true;
        }
    }

    let dark_mode = ctx.theme() == egui::Theme::Dark;
    let selected_fill = ThemeTokens::surface_selected(dark_mode);
    let modal_width = (ctx.content_rect().width() - 32.0).clamp(260.0, 560.0);
    let mut clicked_entry: Option<QuickSearchEntry> = None;
    let mut dialog_open = state.quick_search.open;

    let dialog_resp = Dialog::new("kestrel_quick_search_modal")
        .width(modal_width)
        .centered()
        .close_button(false)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .show(ctx, &mut dialog_open, |ui| {
            let input_resp = Input::search(&mut state.quick_search.query)
                .id(search_input_id)
                .width(ui.available_width())
                .placeholder(
                    "Search chats, projects, assistants, skills, prompts, tools, or commands…",
                )
                .accessibility_label("Quick search query")
                .clear_on_escape(false)
                .show(ui);
            ctx.data_mut(|d| d.insert_temp(edit_id_slot, input_resp.response.id));
            if state.quick_search.focus_input_requested {
                Input::focus(ctx, search_input_id);
                state.quick_search.focus_input_requested = false;
            }
            if input_resp.response.changed() {
                state.quick_search.selected_index = 0;
                if state.quick_search.query.trim().is_empty() {
                    let mut cmds = Vec::new();
                    state.dispatch_quick_search(&mut cmds);
                    for cmd in cmds {
                        on_command(cmd);
                    }
                } else {
                    state.quick_search.pending_debounce_until_ms =
                        Some(now_ms + SEARCH_DEBOUNCE_MS);
                    ctx.request_repaint_after(Duration::from_millis(SEARCH_DEBOUNCE_MS));
                }
            }

            ui.add_space(8.0);

            let max_list_h = (ctx.content_rect().height() * 0.55).clamp(120.0, 340.0);
            ScrollArea::vertical()
                .id_salt("kestrel_quick_search_results")
                .max_height(max_list_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if state.quick_search.loading && state.quick_search.hits.is_empty() {
                        ui.label(
                            RichText::new("Searching conversations…")
                                .small()
                                .color(tokens.text_muted),
                        );
                        ui.add_space(4.0);
                    }

                    if entries.is_empty() {
                        ui.add(
                            Empty::new()
                                .icon(Icon::Search.image(tokens.text_muted, 18.0))
                                .title("No results")
                                .description("No matching conversations or actions.")
                                .min_height(110.0),
                        );
                        return;
                    }

                    let mut shown_conv_header = false;
                    let mut shown_action_header = false;
                    let mut shown_workspace_header = false;

                    for (idx, entry) in entries.iter().enumerate() {
                        match entry {
                            QuickSearchEntry::Action { .. } if !shown_action_header => {
                                shown_action_header = true;
                                ui.label(
                                    RichText::new("Quick Actions")
                                        .small()
                                        .color(tokens.text_muted),
                                );
                                ui.add_space(4.0);
                            }
                            QuickSearchEntry::Conversation { .. } if !shown_conv_header => {
                                shown_conv_header = true;
                                if shown_action_header || shown_workspace_header {
                                    ui.add_space(8.0);
                                }
                                let section = if state.quick_search.query.trim().is_empty() {
                                    "Recent Chats"
                                } else {
                                    "Matching Chats (FTS5)"
                                };
                                ui.label(RichText::new(section).small().color(tokens.text_muted));
                                ui.add_space(4.0);
                            }
                            QuickSearchEntry::Project { .. }
                            | QuickSearchEntry::Assistant { .. }
                            | QuickSearchEntry::Skill { .. }
                            | QuickSearchEntry::Prompt { .. }
                            | QuickSearchEntry::Artifact { .. }
                                if !shown_workspace_header =>
                            {
                                shown_workspace_header = true;
                                if shown_action_header || shown_conv_header {
                                    ui.add_space(8.0);
                                }
                                ui.label(
                                    RichText::new("Projects & Workspace")
                                        .small()
                                        .color(tokens.text_muted),
                                );
                                ui.add_space(4.0);
                            }
                            _ => {}
                        }

                        let is_selected = idx == state.quick_search.selected_index;
                        if render_search_row(ui, entry, is_selected, selected_fill, tokens) {
                            clicked_entry = Some(entry.clone());
                        }
                        ui.add_space(2.0);
                    }
                });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(Kbd::new("↑↓").outline());
                ui.label(RichText::new("Navigate").small().color(tokens.text_muted));
                ui.add(Kbd::new("Enter").outline());
                ui.label(RichText::new("Open").small().color(tokens.text_muted));
                ui.add(Kbd::new("Esc").outline());
                ui.label(RichText::new("Close").small().color(tokens.text_muted));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close_btn = ui.add(FfButton::ghost("Close").small());
                    close_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Close quick search")
                    });
                    if close_btn.clicked() {
                        state.close_quick_search();
                    }
                });
            });
        });

    if dialog_resp.closed || !dialog_open {
        state.close_quick_search();
        return;
    }

    let chosen = clicked_entry.or_else(|| {
        if execute_selected {
            entries.get(state.quick_search.selected_index).cloned()
        } else {
            None
        }
    });

    if let Some(entry) = chosen {
        execute_entry(entry, state, on_command);
    }
}

fn build_entries(state: &UiViewState) -> Vec<QuickSearchEntry> {
    let q = state.quick_search.query.trim().to_ascii_lowercase();
    let mut entries = Vec::new();

    if q.is_empty() {
        for (icon, label, subtitle, kind) in ALL_QUICK_ACTIONS {
            entries.push(QuickSearchEntry::Action {
                icon,
                label,
                subtitle,
                kind,
            });
        }
        for summary in state.conversations.iter().take(6) {
            entries.push(QuickSearchEntry::Conversation {
                id: summary.id.clone(),
                title: summary.title.clone(),
                snippet: String::new(),
            });
        }
        return entries;
    }

    // Deduplicate FTS5 hits by conversation_id so each matching thread appears once with its best snippet.
    let mut seen = std::collections::HashSet::new();
    for hit in &state.quick_search.hits {
        if seen.insert(hit.conversation_id.clone()) {
            entries.push(QuickSearchEntry::Conversation {
                id: hit.conversation_id.clone(),
                title: hit.title.clone(),
                snippet: hit.snippet.clone(),
            });
        }
    }

    for (icon, label, subtitle, kind) in ALL_QUICK_ACTIONS {
        if label.to_ascii_lowercase().contains(&q) || subtitle.to_ascii_lowercase().contains(&q) {
            entries.push(QuickSearchEntry::Action {
                icon,
                label,
                subtitle,
                kind,
            });
        }
    }

    for project in &state.projects {
        if project.name.to_ascii_lowercase().contains(&q)
            || project.goal.to_ascii_lowercase().contains(&q)
        {
            entries.push(QuickSearchEntry::Project {
                id: project.id.clone(),
                name: project.name.clone(),
                description: project.goal.clone(),
            });
        }
    }

    for assistant in &state.assistants {
        if assistant.name.to_ascii_lowercase().contains(&q)
            || assistant.system_prompt.to_ascii_lowercase().contains(&q)
        {
            entries.push(QuickSearchEntry::Assistant {
                name: assistant.name.clone(),
                model: assistant
                    .default_model_id
                    .as_ref()
                    .map(|m| m.as_str().to_owned())
                    .unwrap_or_else(|| "Active model".to_owned()),
            });
        }
    }

    for skill in &state.skills {
        if skill.slug.to_ascii_lowercase().contains(&q)
            || skill.name.to_ascii_lowercase().contains(&q)
            || skill.description.to_ascii_lowercase().contains(&q)
        {
            entries.push(QuickSearchEntry::Skill {
                slug: skill.slug.clone(),
                description: skill.description.clone(),
            });
        }
    }

    for tpl in &state.prompt_templates {
        if tpl.name.to_ascii_lowercase().contains(&q)
            || tpl.description.to_ascii_lowercase().contains(&q)
            || tpl.category.to_ascii_lowercase().contains(&q)
        {
            entries.push(QuickSearchEntry::Prompt {
                name: tpl.name.clone(),
                category: tpl.category.clone(),
            });
        }
    }

    for res in state.session_resources.values() {
        if res.name.to_ascii_lowercase().contains(&q)
            || res
                .rel_path
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase().contains(&q))
        {
            entries.push(QuickSearchEntry::Artifact {
                title: res.name.clone(),
                path: res.rel_path.clone().unwrap_or_default(),
            });
        }
    }

    entries
}

fn render_search_row(
    ui: &mut Ui,
    entry: &QuickSearchEntry,
    selected: bool,
    selected_fill: Color32,
    tokens: &ThemeTokens,
) -> bool {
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

    let (icon, title, subtitle, a11y_label) = match entry {
        QuickSearchEntry::Action {
            icon,
            label,
            subtitle,
            ..
        } => (
            *icon,
            (*label).to_owned(),
            (*subtitle).to_owned(),
            format!("Quick action: {label}"),
        ),
        QuickSearchEntry::Conversation { title, snippet, .. } => (
            Icon::NewChat,
            title.clone(),
            snippet.clone(),
            format!("Open conversation: {title}"),
        ),
        QuickSearchEntry::Project {
            name, description, ..
        } => (
            Icon::Projects,
            name.clone(),
            description.clone(),
            format!("Open project: {name}"),
        ),
        QuickSearchEntry::Assistant { name, model } => (
            Icon::Assistants,
            name.clone(),
            format!("Assistant preset · {model}"),
            format!("Open assistant: {name}"),
        ),
        QuickSearchEntry::Skill { slug, description } => (
            Icon::FileText,
            format!("${slug}"),
            description.clone(),
            format!("Open skill: {slug}"),
        ),
        QuickSearchEntry::Prompt { name, category } => (
            Icon::Terminal,
            format!("/{name}"),
            category.clone(),
            format!("Open prompt: {name}"),
        ),
        QuickSearchEntry::Artifact { title, path } => (
            Icon::BookOpen,
            title.clone(),
            path.clone(),
            format!("Open resource: {title}"),
        ),
    };

    let display = if subtitle.is_empty() {
        title
    } else {
        format!("{title}  ·  {subtitle}")
    };
    let text = if selected {
        RichText::new(display).strong().color(fg)
    } else {
        RichText::new(display).color(fg)
    };
    let resp = ui.add_sized(
        [ui.available_width(), 32.0],
        Button::new((icon_atom(icon, 14.0, fg), text, Atom::grow()))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(0.0, 32.0))
            .truncate(),
    );
    if resp.has_focus() {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(8),
            Stroke::new(2.0, tokens.focus_ring),
            egui::StrokeKind::Outside,
        );
    }
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, a11y_label.clone()));
    resp.clicked()
}

fn execute_entry(
    entry: QuickSearchEntry,
    state: &mut UiViewState,
    on_command: &mut dyn FnMut(AppCommand),
) {
    state.close_quick_search();
    let mut cmds = Vec::new();
    match entry {
        QuickSearchEntry::Action { kind, .. } => match kind {
            QuickActionKind::NewChat => state.begin_new_chat(&mut cmds),
            QuickActionKind::TemporaryChat => state.begin_temporary_chat(&mut cmds),
            QuickActionKind::OpenWorkspace => state.open_workspace(),
            QuickActionKind::OpenActivity => state.open_activity(),
            QuickActionKind::OpenAssistants => state.open_assistants(),
            QuickActionKind::OpenKnowledge => state.open_knowledge(),
            QuickActionKind::OpenSkills => {
                state.skills_view_tab = crate::state::SkillsViewTab::Skills;
                state.open_skills(&mut cmds);
            }
            QuickActionKind::OpenPrompts => state.open_prompts(),
            QuickActionKind::OpenTools => state.open_tools(),
            QuickActionKind::OpenModels => state.open_models(&mut cmds),
            QuickActionKind::OpenProviders => state.open_providers(),
            QuickActionKind::OpenSettings => state.open_last_settings(),
        },
        QuickSearchEntry::Conversation { id, .. } => {
            state.select_conversation(id, &mut cmds);
        }
        QuickSearchEntry::Project { id, .. } => {
            state.select_project(Some(id), &mut cmds);
            state.open_projects();
        }
        QuickSearchEntry::Assistant { .. } => state.open_assistants(),
        QuickSearchEntry::Skill { .. } => {
            state.skills_view_tab = crate::state::SkillsViewTab::Skills;
            state.open_skills(&mut cmds);
        }
        QuickSearchEntry::Prompt { .. } => state.open_prompts(),
        QuickSearchEntry::Artifact { .. } => {
            state.agent_panel_open = true;
            state.agent_panel_tab = crate::state::AgentPanelTab::Artifacts;
            state.active_view = crate::state::ActiveView::Home;
        }
    }
    for cmd in cmds {
        on_command(cmd);
    }
}
