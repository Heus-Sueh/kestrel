//! Native `Settings → Tools` view for managing local stdio MCP servers.

use egui::accesskit::Role;
use egui::{CornerRadius, Frame, Margin, RichText, Stroke, TextEdit, Ui, WidgetInfo};
use fastframe_ui::{Button as FfButton, Tag};
use kestrel_core::domain::{McpServerConfig, McpServerStatus};
use kestrel_core::events::AppCommand;

use crate::icons::Icon;
use crate::state::UiViewState;
use crate::theme::ThemeTokens;

/// Renders the `Settings → Tools` tab for configuring and connecting local stdio MCP servers.
pub fn render_settings_tools(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let server_count = state.mcp_servers.len();
    let tool_count = state.connected_mcp_tool_count();

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("MCP Tools (Stdio Servers)")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(6.0);
                let summary = format!("{server_count} servers · {tool_count} tools");
                let summary_color = if tool_count > 0 {
                    tokens.status_ok
                } else {
                    tokens.text_secondary
                };
                ui.add(
                    Tag::custom(
                        summary,
                        tokens.bg_sidebar,
                        summary_color,
                        tokens.border_subtle,
                    )
                    .small(),
                );

                ui.add_space(8.0);
                let add_btn = ui.add(
                    FfButton::primary("Add MCP Server")
                        .icon(Icon::Plus.image(tokens.accent_text, 14.0)),
                );
                add_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add MCP Server"));
                if add_btn.clicked() {
                    state.begin_new_mcp_server();
                }
            });

            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Connect local stdio Model Context Protocol (MCP) servers. Tools are only advertised to models with Tools (Function Calling) enabled, and every tool call requires explicit approval before execution.",
                )
                .small()
                .color(tokens.text_secondary),
            );
        });

    if state.mcp_draft.is_some() {
        ui.add_space(12.0);
        render_mcp_draft_editor(ui, state, tokens, on_command);
    }

    ui.add_space(12.0);

    if state.mcp_servers.is_empty() {
        Frame::NONE
            .fill(tokens.bg_elevated)
            .stroke(Stroke::new(1.0, tokens.border_subtle))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("No MCP servers configured yet.")
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Click \"Add MCP Server\" to register a local stdio command (for example, npx, uvx, python3, or a native MCP binary).",
                    )
                    .small()
                    .color(tokens.text_secondary),
                );
            });
        return;
    }

    let servers_snapshot: Vec<McpServerConfig> = state.mcp_servers.clone();
    for server in servers_snapshot {
        let status = state
            .mcp_statuses
            .get(&server.id)
            .cloned()
            .unwrap_or(McpServerStatus::Disconnected);
        render_mcp_server_card(ui, state, &server, &status, tokens, on_command);
        ui.add_space(10.0);
    }
}

fn render_mcp_draft_editor(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut submit = false;
    let mut cancel = false;

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.accent_primary))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            let Some(draft) = state.mcp_draft.as_mut() else {
                return;
            };
            let title = if draft.editing_id.is_some() {
                "Edit MCP Server"
            } else {
                "New MCP Server"
            };
            ui.label(RichText::new(title).strong().color(tokens.text_primary));
            ui.add_space(8.0);

            ui.label(
                RichText::new("Display Name")
                    .small()
                    .color(tokens.text_secondary),
            );
            let name_edit = ui.add(
                TextEdit::singleline(&mut draft.name)
                    .id_salt("kestrel_mcp_draft_name")
                    .desired_width(320.0)
                    .hint_text("Filesystem, Git, Fetch..."),
            );
            name_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "MCP Server Display Name")
            });

            ui.add_space(6.0);
            ui.label(
                RichText::new("Command (executable name or absolute path)")
                    .small()
                    .color(tokens.text_secondary),
            );
            let cmd_edit = ui.add(
                TextEdit::singleline(&mut draft.command)
                    .id_salt("kestrel_mcp_draft_command")
                    .desired_width(420.0)
                    .hint_text("npx, uvx, python3, or /usr/local/bin/mcp-server"),
            );
            cmd_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "MCP Server Command"));

            ui.add_space(6.0);
            ui.label(
                RichText::new("Arguments (one argument per line)")
                    .small()
                    .color(tokens.text_secondary),
            );
            let args_edit = ui.add(
                TextEdit::multiline(&mut draft.args_text)
                    .id_salt("kestrel_mcp_draft_args")
                    .desired_rows(3)
                    .desired_width(420.0)
                    .code_editor()
                    .hint_text("-y\n@modelcontextprotocol/server-filesystem\n/path/to/dir"),
            );
            args_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "MCP Server Arguments"));

            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Environment (optional KEY=VALUE per line; use KEY=env:HOST_VAR to keep secrets off disk)",
                )
                .small()
                .color(tokens.text_secondary),
            );
            let env_edit = ui.add(
                TextEdit::multiline(&mut draft.env_text)
                    .id_salt("kestrel_mcp_draft_env")
                    .desired_rows(2)
                    .desired_width(420.0)
                    .code_editor()
                    .hint_text("GITHUB_TOKEN=env:GITHUB_TOKEN"),
            );
            env_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "MCP Server Environment Variables")
            });

            ui.add_space(6.0);
            let enabled_cb = ui.checkbox(&mut draft.enabled, "Enabled");
            enabled_cb
                .widget_info(|| WidgetInfo::labeled(Role::CheckBox, true, "Enable MCP Server"));

            if let Some(ref err) = draft.validation_error {
                ui.add_space(6.0);
                ui.label(RichText::new(err).small().color(tokens.status_error));
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let save_btn = ui.add(FfButton::primary("Save MCP Server"));
                save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save MCP Server"));
                if save_btn.clicked() {
                    submit = true;
                }

                let cancel_btn = ui.add(FfButton::new("Cancel"));
                cancel_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Cancel MCP Server Editor")
                });
                if cancel_btn.clicked() {
                    cancel = true;
                }
            });
        });

    if submit {
        let mut cmds = Vec::new();
        state.submit_mcp_draft(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    } else if cancel {
        state.cancel_mcp_draft();
    }
}

fn render_mcp_server_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    server: &McpServerConfig,
    status: &McpServerStatus,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let (status_label, status_color) = match status {
        McpServerStatus::Disconnected => ("Disconnected".to_owned(), tokens.text_secondary),
        McpServerStatus::Connecting => ("Connecting…".to_owned(), tokens.status_warn),
        McpServerStatus::Connected { tools } => (
            format!("Connected · {} tools", tools.len()),
            tokens.status_ok,
        ),
        McpServerStatus::Error(_) => ("Error".to_owned(), tokens.status_error),
    };

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&server.name)
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add(
                    Tag::custom(
                        status_label,
                        tokens.bg_sidebar,
                        status_color,
                        tokens.border_subtle,
                    )
                    .small(),
                );
                if !server.enabled {
                    ui.add(
                        Tag::custom(
                            "Disabled",
                            tokens.bg_sidebar,
                            tokens.text_secondary,
                            tokens.border_subtle,
                        )
                        .small(),
                    );
                }
            });

            ui.add_space(4.0);
            let cmd_preview = if server.args.is_empty() {
                server.command.clone()
            } else {
                format!("{} {}", server.command, server.args.join(" "))
            };
            ui.label(
                RichText::new(cmd_preview)
                    .monospace()
                    .small()
                    .color(tokens.text_secondary),
            );

            if let McpServerStatus::Error(err) = status {
                ui.add_space(6.0);
                ui.label(RichText::new(err).small().color(tokens.status_error));
            }

            if let McpServerStatus::Connected { tools } = status
                && !tools.is_empty()
            {
                ui.add_space(8.0);
                Frame::NONE
                    .fill(tokens.bg_sidebar)
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Discovered Tools")
                                .small()
                                .strong()
                                .color(tokens.text_secondary),
                        );
                        ui.add_space(4.0);
                        for tool in tools {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(&tool.name)
                                        .monospace()
                                        .small()
                                        .strong()
                                        .color(tokens.text_primary),
                                );
                                if !tool.description.is_empty() {
                                    ui.label(
                                        RichText::new(format!("— {}", tool.description))
                                            .small()
                                            .color(tokens.text_secondary),
                                    );
                                }
                            });
                        }
                    });
            }

            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                let connect_text = if matches!(status, McpServerStatus::Connected { .. }) {
                    "Refresh"
                } else {
                    "Connect"
                };
                let can_connect = server.enabled && !matches!(status, McpServerStatus::Connecting);
                let connect_btn = ui.add(
                    FfButton::primary(connect_text)
                        .small()
                        .disabled(!can_connect),
                );
                connect_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        can_connect,
                        format!("{connect_text} MCP server {}", server.name),
                    )
                });
                if connect_btn.clicked() {
                    on_command(AppCommand::ConnectMcpServer {
                        server_id: server.id.clone(),
                    });
                }

                if matches!(
                    status,
                    McpServerStatus::Connected { .. } | McpServerStatus::Connecting
                ) {
                    let disc_btn = ui.add(FfButton::new("Disconnect").small());
                    disc_btn.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            true,
                            format!("Disconnect MCP server {}", server.name),
                        )
                    });
                    if disc_btn.clicked() {
                        on_command(AppCommand::DisconnectMcpServer {
                            server_id: server.id.clone(),
                        });
                    }
                }

                let toggle_label = if server.enabled { "Disable" } else { "Enable" };
                let toggle_btn = ui.add(FfButton::new(toggle_label).small());
                toggle_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("{toggle_label} MCP server {}", server.name),
                    )
                });
                if toggle_btn.clicked() {
                    let mut updated = server.clone();
                    updated.enabled = !updated.enabled;
                    updated.updated_at = kestrel_core::chat_service::unix_timestamp_secs();
                    on_command(AppCommand::UpsertMcpServer(updated));
                }

                let edit_btn = ui.add(FfButton::new("Edit").small());
                edit_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Edit MCP server {}", server.name),
                    )
                });
                if edit_btn.clicked() {
                    state.begin_edit_mcp_server(server);
                }

                let del_btn = ui.add(FfButton::destructive("Delete").small());
                del_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!("Delete MCP server {}", server.name),
                    )
                });
                if del_btn.clicked() {
                    state.request_delete_mcp_server(server.id.clone(), server.name.clone());
                }
            });
        });
}
