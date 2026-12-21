//! Unified Workspace views (`Overview`, `Knowledge`, `Prompts`, `Tools`).
//!
//! Strictly passive presentation over existing Kestrel subsystems — zero duplicate
//! backend registries, zero UI-thread I/O. Reuses `skills_view::render_templates_tab`
//! and `tools_view::render_settings_tools` directly.

use egui::{Color32, RichText, Ui};
use fastframe_fonts::Weight;
use fastframe_ui::Button as FfButton;
use kestrel_core::events::AppCommand;

use crate::components::{
    empty_state_card, info_callout, page_header, resource_card_frame, search_field, status_badge,
};
use crate::icons::Icon;
use crate::skills_view::render_templates_tab;
use crate::state::UiViewState;
use crate::theme::ThemeTokens;
use crate::tools_view::render_settings_tools;

/// Renders the unified `Workspace` overview hub with live counts across all reusable resources.
pub fn render_workspace_overview(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let model_count: usize = state.providers.values().map(|p| p.models.len()).sum();
    let loaded_count: usize = state
        .providers
        .values()
        .map(|p| p.models.iter().filter(|m| p.is_model_loaded(&m.id)).count())
        .sum();
    let doc_count: usize = state.project_files.values().map(Vec::len).sum();
    let mcp_tools = state.connected_mcp_tool_count();
    let enabled_skills = state.skills.iter().filter(|s| s.enabled).count();

    page_header(
        ui,
        "Workspace",
        "One cohesive home for your reusable assistants, models, knowledge sources, skills, prompts, and tools.",
        tokens,
        |ui| {
            let new_asst = ui.add(
                FfButton::primary("New Assistant").icon(Icon::Plus.image(tokens.accent_text, 14.0)),
            );
            if new_asst.clicked() {
                state.open_assistants();
                state.begin_new_assistant();
            }
        },
    );

    let tiles: [(Icon, &str, String, &str, u8); 6] = [
        (
            Icon::Assistants,
            "Assistants & Models",
            format!(
                "{} assistants · {model_count} models ({loaded_count} loaded)",
                state.assistants.len()
            ),
            "Reusable persona presets wrapping any base model without changing model weights.",
            0,
        ),
        (
            Icon::BookOpen,
            "Knowledge",
            format!(
                "{} projects · {doc_count} indexed files",
                state.projects.len()
            ),
            "Project sources, documents, and retrieval provenance backed by FTS5 + Vector RRF.",
            1,
        ),
        (
            Icon::FileText,
            "Skills",
            format!("{enabled_skills} enabled · {} total", state.skills.len()),
            "Modular SKILL.md playbooks loaded progressively and invoked in chat.",
            2,
        ),
        (
            Icon::Terminal,
            "Prompts",
            format!("{} templates", state.prompt_templates.len()),
            "Reusable slash-command templates with dynamic {{variable}} inputs.",
            3,
        ),
        (
            Icon::Wrench,
            "Tools",
            format!(
                "{} MCP servers · {mcp_tools} MCP tools",
                state.mcp_servers.len()
            ),
            "Built-in Coding/Work/Web/Task tools and local stdio MCP integrations.",
            4,
        ),
        (
            Icon::Models,
            "Base Models",
            format!("{loaded_count} loaded · {model_count} catalog entries"),
            "Download, load, unload, and configure inference runtimes.",
            5,
        ),
    ];

    egui::Grid::new("kestrel_workspace_overview_grid")
        .num_columns(2)
        .spacing([14.0, 14.0])
        .show(ui, |ui| {
            for (idx, (icon, title, meta, desc, action)) in tiles.iter().enumerate() {
                let card_w = (ui.available_width() / if idx % 2 == 0 { 2.0 } else { 1.0 } - 8.0)
                    .clamp(220.0, 480.0);
                let inner = resource_card_frame(tokens).show(ui, |ui| {
                    ui.set_width(card_w - 32.0);
                    ui.horizontal(|ui| {
                        ui.add(icon.image(tokens.accent_primary, 17.0));
                        ui.label(
                            RichText::new(*title)
                                .font(Weight::SemiBold.font_id(15.0 * font_scale))
                                .color(tokens.text_primary),
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new(*desc).small().color(tokens.text_secondary));
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        status_badge(ui, meta, tokens.text_secondary, tokens);
                        let open = ui.add(FfButton::ghost("Open").small());
                        if open.clicked() {
                            match action {
                                0 => state.open_assistants(),
                                1 => state.open_knowledge(),
                                2 => {
                                    let mut cmds = Vec::new();
                                    state.skills_view_tab = crate::state::SkillsViewTab::Skills;
                                    state.open_skills(&mut cmds);
                                    for cmd in cmds {
                                        on_command(cmd);
                                    }
                                }
                                3 => state.open_prompts(),
                                4 => state.open_tools(),
                                _ => {
                                    let mut cmds = Vec::new();
                                    state.open_models(&mut cmds);
                                    for cmd in cmds {
                                        on_command(cmd);
                                    }
                                }
                            }
                        }
                    });
                });
                let _ = inner;
                if idx % 2 == 1 {
                    ui.end_row();
                }
            }
        });
}

/// Renders the unified `Workspace → Knowledge` library over existing project files & resources.
pub fn render_knowledge_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    _on_command: &mut dyn FnMut(AppCommand),
) {
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);
    let total_files: usize = state.project_files.values().map(Vec::len).sum();

    page_header(
        ui,
        "Knowledge",
        "Documents and project sources indexed with Kestrel's Hybrid FTS5 + Vector retrieval pipeline.",
        tokens,
        |ui| {
            let manage_proj = ui.add(FfButton::new("Manage Projects"));
            if manage_proj.clicked() {
                state.open_projects();
            }
        },
    );

    search_field(
        ui,
        &mut state.knowledge_search_query,
        "Search projects, indexed documents, or paths…",
        "Search knowledge sources",
        tokens,
    );
    ui.add_space(12.0);

    let q = state.knowledge_search_query.trim().to_ascii_lowercase();
    if state.projects.is_empty() && total_files == 0 {
        if empty_state_card(
            ui,
            Icon::BookOpen,
            "No knowledge sources yet",
            "Create a Project and attach reference documents to index them locally for retrieval and citations.",
            Some("Create Project"),
            tokens,
            font_scale,
        ) {
            state.open_projects();
            state.begin_new_project();
        }
        return;
    }

    let projects = state.projects.clone();
    let mut matched_any = false;
    for project in &projects {
        let files = state
            .project_files
            .get(&project.id)
            .cloned()
            .unwrap_or_default();
        let matches_proj = q.is_empty()
            || project.name.to_ascii_lowercase().contains(&q)
            || project.goal.to_ascii_lowercase().contains(&q)
            || files
                .iter()
                .any(|f| f.filename.to_ascii_lowercase().contains(&q));
        if !matches_proj {
            continue;
        }
        matched_any = true;
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.add(Icon::Folder.image(tokens.accent_primary, 16.0));
                ui.label(
                    RichText::new(&project.name)
                        .font(Weight::SemiBold.font_id(15.0 * font_scale))
                        .color(tokens.text_primary),
                );
                let count_badge = format!("{} files", files.len());
                status_badge(
                    ui,
                    &count_badge,
                    if files.is_empty() {
                        tokens.text_muted
                    } else {
                        tokens.status_ok
                    },
                    tokens,
                );
                status_badge(ui, "FTS5 + Vector RRF", tokens.text_secondary, tokens);
            });
            if !project.goal.trim().is_empty() {
                ui.add_space(3.0);
                ui.label(
                    RichText::new(&project.goal)
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            if !files.is_empty() {
                ui.add_space(6.0);
                for f in files.iter().take(6) {
                    ui.horizontal(|ui| {
                        ui.add(Icon::FileText.image(tokens.text_muted, 13.0));
                        ui.label(
                            RichText::new(&f.filename)
                                .small()
                                .monospace()
                                .color(tokens.text_secondary),
                        );
                    });
                }
                if files.len() > 6 {
                    ui.label(
                        RichText::new(format!("+{} more indexed files", files.len() - 6))
                            .small()
                            .color(tokens.text_muted),
                    );
                }
            }
        });
        ui.add_space(10.0);
    }

    if !matched_any {
        empty_state_card(
            ui,
            Icon::Search,
            "No matching knowledge sources",
            "Try clearing the filter or searching a different project or filename.",
            None,
            tokens,
            font_scale,
        );
    }
}

/// Renders the dedicated `Workspace → Prompts` library reusing M9 `render_templates_tab`.
pub fn render_prompts_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    page_header(
        ui,
        "Prompts",
        "Reusable prompt templates with {{variable}} forms invoked directly from Chat.",
        tokens,
        |_ui| {},
    );
    render_templates_tab(ui, state, tokens, on_command);
}

/// Renders the unified `Workspace → Tools` view covering built-in capabilities and MCP servers.
pub fn render_tools_view(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    page_header(
        ui,
        "Tools",
        "Unified view of built-in capabilities and local stdio MCP servers governed by Permission Manager and Tool Execution Gate.",
        tokens,
        |_ui| {},
    );

    info_callout(
        ui,
        Icon::Info,
        "Single execution authority",
        "All tools — built-in and MCP — are checked deterministically against your active Approval Mode, WorkspacePolicy, and Goal Contract before running.",
        tokens.accent_primary,
        tokens,
    );
    ui.add_space(10.0);

    let builtin_families: [(&str, &str, &str, Color32); 4] = [
        (
            "Coding Tools (coding__*)",
            "Read/list/search files, propose staged diffs, AST/LSP outline, Git inspection, and bounded commands.",
            "Modify / Execute",
            tokens.status_warn,
        ),
        (
            "Work Agent Tools (work__*)",
            "PDF/DOCX/XLSX/CSV/PPTX parsing, isolated read-only SQLite analytics, charts, diagrams, and artifacts.",
            "Read / Create",
            tokens.status_ok,
        ),
        (
            "Web Tools (web__*)",
            "Web search (Exa keyless default / SearXNG / Tavily) and guarded page fetch with untrusted-data framing.",
            "External (Untrusted)",
            tokens.text_secondary,
        ),
        (
            "Execution State Tools (task__*)",
            "5 atomic DAG mutations (`add`, `complete`, `fail_or_block`, `modify`, `remove`) with evidence verification.",
            "Internal State",
            tokens.text_secondary,
        ),
    ];

    search_field(
        ui,
        &mut state.tool_search_query,
        "Filter built-in tool families…",
        "Filter built-in tools",
        tokens,
    );
    ui.add_space(10.0);

    let q = state.tool_search_query.trim().to_ascii_lowercase();
    for (name, desc, perm, color) in builtin_families {
        if !q.is_empty()
            && !name.to_ascii_lowercase().contains(&q)
            && !desc.to_ascii_lowercase().contains(&q)
        {
            continue;
        }
        resource_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(name).strong().color(tokens.text_primary));
                status_badge(ui, "Built-in", tokens.text_secondary, tokens);
                status_badge(ui, perm, color, tokens);
            });
            ui.add_space(3.0);
            ui.label(RichText::new(desc).small().color(tokens.text_secondary));
        });
        ui.add_space(8.0);
    }

    ui.add_space(12.0);
    render_settings_tools(ui, state, tokens, on_command);
}
