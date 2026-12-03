//! Minimal event-driven `eframe` application shell with AccessKit semantic labels.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::{
    Align, Button, CentralPanel, Color32, ComboBox, CornerRadius, Frame, Id, Key, KeyboardShortcut,
    Label, Layout, Margin, Modal, Modifiers, Panel, Popup, RichText, Role, Slider, Stroke,
    TextEdit, Ui, WidgetInfo,
};
use kestrel_core::domain::{InferenceStats, ModelId, ModelLoadState, ProviderId, ThemePreference};
use kestrel_core::events::AppCommand;
use kestrel_core::runtime::CoreHandle;

use crate::sidebar::render_sidebar;
use crate::state::{
    ActiveView, PendingConfirmation, ProviderHealthState, ProviderUiState, QuickStreamStatus,
    SettingsTab, UiViewState,
};
use crate::theme::{
    MAX_FONT_SCALE, MIN_FONT_SCALE, ThemeTokens, apply_theme, clamp_font_scale, theme_label,
};

const READABLE_MAX_WIDTH: f32 = 760.0;

const SHORTCUT_NEW_CHAT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
const SHORTCUT_TOGGLE_SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
const SHORTCUT_OPEN_SETTINGS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);

/// Host-provided filesystem paths, startup timing origin, runtime probes, and OS folder opener.
pub struct UiLaunchInfo {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub measure_startup_origin: Option<Instant>,
    pub lemonade_binary_detected: bool,
    pub on_open_folder: Box<dyn Fn(&Path) + Send>,
}

impl fmt::Debug for UiLaunchInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiLaunchInfo")
            .field("data_dir", &self.data_dir)
            .field("config_path", &self.config_path)
            .field("measure_startup_origin", &self.measure_startup_origin)
            .field("lemonade_binary_detected", &self.lemonade_binary_detected)
            .finish_non_exhaustive()
    }
}

/// Top-level `eframe::App` shell wiring `CoreHandle` updates to passive `UiViewState` views.
pub struct KestrelApp {
    core: CoreHandle,
    info: UiLaunchInfo,
    state: UiViewState,
    startup_logged: bool,
}

impl fmt::Debug for KestrelApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KestrelApp")
            .field("info", &self.info)
            .field("state", &self.state)
            .field("startup_logged", &self.startup_logged)
            .finish_non_exhaustive()
    }
}

impl KestrelApp {
    /// Creates the `eframe` application shell, installs initial theme tokens, and loads state.
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>, core: CoreHandle, info: UiLaunchInfo) -> Self {
        let state = UiViewState::default();
        apply_theme(&cc.egui_ctx, &state.settings);
        if let Err(err) = core.send_command(AppCommand::LoadInitialState) {
            tracing::warn!(error = %err, "failed to enqueue initial LoadInitialState command");
        }
        Self {
            core,
            info,
            state,
            startup_logged: false,
        }
    }

    fn dispatch_command(&self, cmd: AppCommand) {
        if let Err(err) = self.core.send_command(cmd) {
            tracing::warn!(error = %err, "failed to enqueue AppCommand from UI");
        }
    }
}

impl eframe::App for KestrelApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let (deltas, controls) = self.core.poll_frame_updates();
        self.state.fold_frame_updates(deltas, controls);
        apply_theme(ctx, &self.state.settings);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let mut pending_commands = Vec::new();
        render_shell(ui, &mut self.state, &self.info, &mut |cmd| {
            pending_commands.push(cmd);
        });
        for cmd in pending_commands {
            self.dispatch_command(cmd);
        }

        if !self.startup_logged {
            self.startup_logged = true;
            if let Some(origin) = self.info.measure_startup_origin {
                let elapsed_ms = origin.elapsed().as_secs_f64() * 1000.0;
                tracing::info!(
                    elapsed_ms = format_args!("{elapsed_ms:.2}"),
                    "first frame painted"
                );
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(cmd) = self.state.take_pending_window_size_command() {
            self.dispatch_command(cmd);
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.window_fill.to_normalized_gamma_f32()
    }
}

/// Renders the full shell into `ui` and forwards emitted commands without performing I/O.
pub fn render_shell(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let ctx = ui.ctx().clone();
    apply_theme(&ctx, &state.settings);
    if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
        state.observe_viewport_size([rect.width(), rect.height()]);
    }
    let tokens = ThemeTokens::for_theme(ctx.theme());

    handle_global_shortcuts(&ctx, state, on_command);

    if state.error_banner.is_some() {
        render_error_banner(ui, state, &tokens);
    }

    if !state.settings.sidebar_collapsed {
        render_sidebar(ui, state, &tokens, on_command);
    }

    render_central_workspace(ui, state, info, &tokens, on_command);

    let modal_focus_key = Id::unique("kestrel_confirm_modal_focused");
    let active_modal = state.pending_confirmation.clone().or_else(|| {
        state
            .confirm_reset_open
            .then_some(PendingConfirmation::ResetSettings)
    });
    if let Some(modal) = active_modal {
        render_confirmation_modal(&ctx, state, &tokens, modal_focus_key, &modal, on_command);
    } else if ctx.data(|d| d.get_temp::<bool>(modal_focus_key).unwrap_or(false)) {
        ctx.data_mut(|d| d.remove::<bool>(modal_focus_key));
    }
}

fn handle_global_shortcuts(
    ctx: &egui::Context,
    state: &mut UiViewState,
    on_command: &mut dyn FnMut(AppCommand),
) {
    if state.confirm_reset_open || state.pending_confirmation.is_some() {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.cancel_pending_confirmation();
        }
        return;
    }

    if (state.active_conversation_streaming() || state.is_streaming())
        && !Popup::is_any_open(ctx)
        && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        && let Some(cmd) = state.cancel_active_generation()
    {
        on_command(cmd);
    }

    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_NEW_CHAT)) {
        let mut cmds = Vec::new();
        state.begin_new_chat(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_TOGGLE_SIDEBAR)) {
        on_command(state.toggle_sidebar());
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_OPEN_SETTINGS)) {
        state.open_last_settings();
    }
}

fn render_error_banner(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let Some(message) = state.error_banner.clone() else {
        return;
    };

    let frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.status_error))
        .inner_margin(Margin::symmetric(16, 8));

    Panel::top("kestrel_error_banner")
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Error:").strong().color(tokens.status_error));
                ui.label(RichText::new(message).color(tokens.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let dismiss = ui.button("Dismiss");
                    dismiss.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Dismiss error banner")
                    });
                    if dismiss.clicked() {
                        state.dismiss_error_banner();
                    }
                });
            });
        });
}

fn render_central_workspace(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let central_frame = Frame::NONE
        .fill(tokens.bg_canvas)
        .inner_margin(Margin::same(24));

    CentralPanel::default().frame(central_frame).show(ui, |ui| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if state.settings.sidebar_collapsed {
                    ui.horizontal(|ui| {
                        let expand_resp = ui
                            .button("Sidebar")
                            .on_hover_text("Expand sidebar (Ctrl+B)");
                        expand_resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, "Expand sidebar")
                        });
                        if expand_resp.clicked() {
                            on_command(state.toggle_sidebar());
                        }
                    });
                    ui.add_space(12.0);
                }

                ui.set_max_width(ui.available_width().min(READABLE_MAX_WIDTH));

                match state.active_view {
                    ActiveView::Home => render_home_pane(ui, state, tokens, on_command),
                    ActiveView::Providers => {
                        render_providers_pane(ui, state, info, tokens, on_command);
                    }
                    ActiveView::Settings(tab) => {
                        render_settings_pane(ui, state, info, tokens, tab, on_command);
                    }
                }
            });
    });
}

fn standard_card_frame(tokens: &ThemeTokens) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
}

fn render_home_pane(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.heading(RichText::new("Kestrel").color(tokens.text_primary));
    ui.add_space(4.0);
    ui.label(RichText::new("Quick Local Inference").color(tokens.text_secondary));
    ui.add_space(14.0);

    let installed = collect_picker_entries(state);
    let show_provider_prefix = state.providers.len() > 1;
    let selected_text = format_selected_model_label(
        state.selected_model.as_ref(),
        &installed,
        show_provider_prefix,
    );

    standard_card_frame(tokens).show(ui, |ui| {
        ui.label(RichText::new("Model").strong().color(tokens.text_primary));
        ui.add_space(4.0);

        let combo_resp = ComboBox::from_id_salt("kestrel_quick_model_picker")
            .width(ui.available_width().min(420.0))
            .selected_text(selected_text)
            .show_ui(ui, |ui| {
                if installed.is_empty() {
                    ui.label(
                        RichText::new("No installed models. Open Providers to refresh.")
                            .color(tokens.text_muted),
                    );
                    return;
                }

                for item in &installed {
                    let item_label = format_picker_entry_label(item, show_provider_prefix);
                    let is_selected = state
                        .selected_model
                        .as_ref()
                        .is_some_and(|(p, m)| p == &item.provider_id && m == &item.model_id);
                    let choice = ui.selectable_label(is_selected, &item_label);
                    if choice.clicked() {
                        state.select_model(item.provider_id.clone(), item.model_id.clone());
                    }
                }
            });
        combo_resp
            .response
            .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Model selector"));

        if installed.is_empty() {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("No installed models available yet.")
                        .small()
                        .color(tokens.text_secondary),
                );
                let providers_btn = ui.button("Open Providers");
                providers_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Open Providers from Home")
                });
                if providers_btn.clicked() {
                    state.open_providers();
                }
            });
        }

        ui.add_space(12.0);
        ui.label(RichText::new("Prompt").strong().color(tokens.text_primary));
        ui.add_space(4.0);

        let prompt_id = Id::unique("kestrel_quick_prompt_input");
        let enter_pressed = ui.ctx().memory(|m| m.has_focus(prompt_id))
            && ui.ctx().input_mut(|i| {
                let plain_enter = i.events.iter().any(|ev| {
                    matches!(
                        ev,
                        egui::Event::Key {
                            key: Key::Enter,
                            pressed: true,
                            modifiers,
                            ..
                        } if !modifiers.any()
                    )
                });
                if plain_enter {
                    i.consume_key(Modifiers::NONE, Key::Enter)
                } else {
                    false
                }
            });
        if enter_pressed && let Some(cmd) = state.send_quick_prompt() {
            on_command(cmd);
        }

        let prompt_resp = ui.add(
            TextEdit::multiline(&mut state.prompt_draft)
                .id(prompt_id)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Ask a local model… (Enter sends, Shift+Enter inserts newline)"),
        );
        prompt_resp
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Quick inference prompt"));

        ui.add_space(10.0);

        let can_send = state.can_send_quick_prompt();
        let streaming = state.is_streaming();
        ui.horizontal_wrapped(|ui| {
            let send_btn = if can_send {
                Button::new(RichText::new("Send").color(tokens.accent_text))
                    .fill(tokens.accent_primary)
            } else {
                Button::new("Send")
            };
            let send_resp = ui.add_enabled(can_send, send_btn);
            send_resp.widget_info(|| WidgetInfo::labeled(Role::Button, can_send, "Send prompt"));
            if send_resp.clicked()
                && let Some(cmd) = state.send_quick_prompt()
            {
                on_command(cmd);
            }

            if streaming {
                let stop_resp = ui.button("Stop");
                stop_resp
                    .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Stop generation"));
                if stop_resp.clicked()
                    && let Some(cmd) = state.cancel_quick_generation()
                {
                    on_command(cmd);
                }
            }

            render_quick_stream_status(ui, state, tokens);
        });

        render_quick_stream_output(ui, state, tokens);
    });

    ui.add_space(12.0);
    ui.horizontal_wrapped(|ui| {
        if !installed.is_empty() {
            let open_providers = ui.button("Providers");
            open_providers.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Open Providers from Home")
            });
            if open_providers.clicked() {
                state.open_providers();
            }
        }

        let open_settings = ui.button("Open Settings");
        open_settings
            .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open Settings from Home"));
        if open_settings.clicked() {
            state.open_last_settings();
        }
    });
}

fn render_quick_stream_status(ui: &mut Ui, state: &UiViewState, tokens: &ThemeTokens) {
    match &state.quick_stream.status {
        QuickStreamStatus::Idle => {
            if state.selected_model.is_none() {
                ui.label(
                    RichText::new("Select a model to send")
                        .small()
                        .color(tokens.text_muted),
                );
            }
        }
        QuickStreamStatus::Streaming => {
            ui.label(
                RichText::new("Streaming…")
                    .strong()
                    .color(tokens.status_warn),
            );
        }
        QuickStreamStatus::Completed => {
            ui.label(RichText::new("Completed").color(tokens.status_ok));
        }
        QuickStreamStatus::Stopped => {
            ui.label(RichText::new("Stopped").color(tokens.status_warn));
        }
        QuickStreamStatus::Failed(err) => {
            ui.label(RichText::new(format!("Failed: {err}")).color(tokens.status_error));
        }
    }
}

fn render_quick_stream_output(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let has_output = !matches!(state.quick_stream.status, QuickStreamStatus::Idle)
        || !state.quick_stream.content.is_empty()
        || !state.quick_stream.reasoning.is_empty();
    if !has_output {
        return;
    }

    ui.add_space(10.0);
    ui.separator();
    ui.add_space(8.0);

    if !state.quick_stream.submitted_prompt.is_empty() {
        ui.label(
            RichText::new(format!("Prompt: {}", state.quick_stream.submitted_prompt))
                .small()
                .color(tokens.text_secondary),
        );
        ui.add_space(6.0);
    }

    if !state.quick_stream.reasoning.is_empty() {
        let arrow = if state.quick_stream.reasoning_expanded {
            "▼"
        } else {
            "▶"
        };
        let toggle_resp = ui.button(format!("{arrow} Reasoning"));
        toggle_resp.widget_info(|| {
            WidgetInfo::selected(
                Role::Button,
                true,
                state.quick_stream.reasoning_expanded,
                "Toggle reasoning",
            )
        });
        if toggle_resp.clicked() {
            state.quick_stream.reasoning_expanded = !state.quick_stream.reasoning_expanded;
        }

        if state.quick_stream.reasoning_expanded {
            ui.add_space(4.0);
            Frame::NONE
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.add(
                        Label::new(
                            RichText::new(&state.quick_stream.reasoning)
                                .color(tokens.text_secondary),
                        )
                        .selectable(true),
                    );
                });
        }
        ui.add_space(8.0);
    }

    if !state.quick_stream.content.is_empty() {
        ui.add(
            Label::new(RichText::new(&state.quick_stream.content).color(tokens.text_primary))
                .selectable(true),
        );
    } else if state.is_streaming() {
        ui.label(RichText::new("Waiting for response…").color(tokens.text_muted));
    }

    if let Some(stats) = &state.quick_stream.stats
        && let Some(stats_line) = format_inference_stats(stats)
    {
        ui.add_space(8.0);
        ui.label(RichText::new(stats_line).small().color(tokens.text_muted));
    }
}

fn render_providers_pane(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.heading(RichText::new("Providers").color(tokens.text_primary));
    ui.add_space(4.0);
    ui.label(
        RichText::new("Configure local Lemonade Server endpoint, check connectivity, and manage loaded models.")
            .color(tokens.text_secondary),
    );
    ui.add_space(14.0);

    if state.providers.len() > 1 {
        let provider_tabs: Vec<(ProviderId, String)> = state
            .providers
            .values()
            .map(|p| (p.config.id.clone(), p.config.display_name.clone()))
            .collect();
        let current_id = state.active_provider_id_or_default();
        ui.horizontal_wrapped(|ui| {
            for (pid, name) in provider_tabs {
                let selected = pid == current_id;
                let resp = ui.add(Button::selectable(selected, &name));
                resp.widget_info(|| {
                    WidgetInfo::selected(
                        Role::Tab,
                        true,
                        selected,
                        format!("Select provider {name}"),
                    )
                });
                if resp.clicked() {
                    state.active_provider_id = Some(pid);
                }
            }
        });
        ui.add_space(10.0);
    }

    let (
        provider_id,
        provider_title,
        badge_text,
        badge_color,
        unreachable_hint,
        non_unreachable_error,
        model_rows,
    ) = if let Some(provider) = state.active_provider() {
        let non_unreachable_err = match &provider.health {
            ProviderHealthState::Error {
                message,
                unreachable_hint: None,
            } => Some(message.clone()),
            _ => None,
        };
        let rows = collect_provider_model_rows(provider);
        (
            provider.config.id.clone(),
            provider.config.display_name.clone(),
            provider.status_badge_text(),
            provider_status_color(provider, tokens),
            provider.unreachable_hint().map(str::to_owned),
            non_unreachable_err,
            rows,
        )
    } else {
        (
            state.active_provider_id_or_default(),
            "Lemonade (Local)".to_owned(),
            "Not probed yet".to_owned(),
            tokens.text_secondary,
            None,
            None,
            Vec::new(),
        )
    };

    standard_card_frame(tokens).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(provider_title)
                    .strong()
                    .color(tokens.text_primary),
            );
            let (dot_rect, _) =
                ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(dot_rect.center(), 4.5, badge_color);
            ui.label(RichText::new(badge_text).strong().color(badge_color));
        });

        ui.add_space(10.0);
        ui.label(
            RichText::new("Base URL")
                .small()
                .color(tokens.text_secondary),
        );
        let (base_url_ref, api_prefix_ref, validation_error) =
            if let Some(provider) = state.active_provider_mut() {
                (
                    &mut provider.draft_base_url,
                    &mut provider.draft_api_prefix,
                    &mut provider.validation_error,
                )
            } else {
                (
                    &mut state.unconfigured_base_url,
                    &mut state.unconfigured_api_prefix,
                    &mut state.unconfigured_validation_error,
                )
            };

        let base_url_resp = ui.add(
            TextEdit::singleline(base_url_ref)
                .desired_width(f32::INFINITY)
                .hint_text("http://127.0.0.1:13305"),
        );
        base_url_resp
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Provider Base URL"));
        if base_url_resp.changed() {
            *validation_error = None;
        }

        ui.add_space(8.0);
        ui.label(
            RichText::new("API Prefix")
                .small()
                .color(tokens.text_secondary),
        );
        let prefix_resp = ui.add(
            TextEdit::singleline(api_prefix_ref)
                .desired_width(f32::INFINITY)
                .hint_text("/v1"),
        );
        prefix_resp
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Provider API Prefix"));
        if prefix_resp.changed() {
            *validation_error = None;
        }

        if let Some(err) = validation_error.as_deref() {
            ui.add_space(6.0);
            ui.label(RichText::new(err).color(tokens.status_error));
        }
        if let Some(err) = non_unreachable_error.as_deref() {
            ui.add_space(6.0);
            ui.label(RichText::new(err).color(tokens.status_error));
        }

        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            let save_btn = ui.add(
                Button::new(RichText::new("Save & Test").color(tokens.accent_text))
                    .fill(tokens.accent_primary),
            );
            save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save & Test"));
            if save_btn.clicked()
                && let Some(cmd) = state.save_active_provider_config()
            {
                on_command(cmd);
            }

            let refresh_btn = ui.button("Refresh");
            refresh_btn.widget_info(|| {
                WidgetInfo::labeled(Role::Button, true, "Refresh provider and models")
            });
            if refresh_btn.clicked() {
                for cmd in state.refresh_active_provider() {
                    on_command(cmd);
                }
            }
        });
    });

    if let Some(hint) = unreachable_hint {
        ui.add_space(12.0);
        render_offline_guidance_card(ui, state, info, tokens, &hint, on_command);
    }

    ui.add_space(12.0);
    standard_card_frame(tokens).show(ui, |ui| {
        ui.label(
            RichText::new("Installed Models")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(8.0);

        if model_rows.is_empty() {
            ui.label(
                RichText::new(
                    "No installed models listed yet. Connect Lemonade Server and click Refresh.",
                )
                .color(tokens.text_muted),
            );
            return;
        }

        for (index, row) in model_rows.iter().enumerate() {
            if index > 0 {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
            }

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&row.display_name)
                        .strong()
                        .color(tokens.text_primary),
                );
                if row.display_name != row.model_id.as_str() {
                    ui.label(
                        RichText::new(row.model_id.as_str())
                            .monospace()
                            .small()
                            .color(tokens.text_muted),
                    );
                }
                if row.is_loaded {
                    ui.label(
                        RichText::new("Loaded")
                            .small()
                            .strong()
                            .color(tokens.status_ok),
                    );
                }
            });

            if let Some(meta) = format_model_metadata(row) {
                ui.label(RichText::new(meta).small().color(tokens.text_secondary));
            }

            if let Some(ModelLoadState::Failed(err)) = &row.load_state {
                ui.label(
                    RichText::new(format!("Lifecycle error: {err}"))
                        .small()
                        .color(tokens.status_error),
                );
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if row.is_busy {
                    let is_unloading = matches!(row.load_state, Some(ModelLoadState::Unloading))
                        || row.unloading_all;
                    let text = if is_unloading {
                        "Unloading…"
                    } else {
                        "Loading…"
                    };
                    let access_prefix = if is_unloading { "Unloading" } else { "Loading" };
                    let busy_btn = ui.add_enabled(false, Button::new(text));
                    busy_btn.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            false,
                            format!("{access_prefix} {}", row.model_id),
                        )
                    });
                } else if row.is_loaded {
                    let unload_btn = ui.button("Unload");
                    unload_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, format!("Unload {}", row.model_id))
                    });
                    if unload_btn.clicked() {
                        on_command(state.unload_model(provider_id.clone(), row.model_id.clone()));
                    }
                } else {
                    let load_btn = ui.button("Load");
                    load_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, format!("Load {}", row.model_id))
                    });
                    if load_btn.clicked() {
                        on_command(state.load_model(provider_id.clone(), row.model_id.clone()));
                    }
                }
            });
        }
    });
}

fn render_offline_guidance_card(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    unreachable_hint: &str,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let offline_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.status_warn))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16));

    offline_frame.show(ui, |ui| {
        let heading = if info.lemonade_binary_detected {
            "Lemonade Server is offline (`lemond` detected)"
        } else {
            "Lemonade Server is offline (`lemond` not detected on PATH)"
        };
        ui.label(RichText::new(heading).strong().color(tokens.status_warn));
        ui.add_space(6.0);
        ui.label(RichText::new(unreachable_hint).color(tokens.text_primary));
        ui.add_space(6.0);

        let instructions = if info.lemonade_binary_detected {
            "Start local Lemonade Server with `lemond` (or `lemonade-server serve`), verify with `lemonade status`, and stop later with `lemonade stop`."
        } else {
            "Install Lemonade Server from https://lemonade-server.ai/docs/ and run `lemond` (or verify with `lemonade status`), or set a reachable Base URL above."
        };
        ui.label(RichText::new(instructions).color(tokens.text_secondary));

        ui.add_space(10.0);
        let retry_btn = ui.button("Retry");
        retry_btn
            .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Retry connection"));
        if retry_btn.clicked() {
            on_command(state.probe_active_provider());
        }
    });
}

fn render_settings_pane(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    active_tab: SettingsTab,
    on_command: &mut dyn FnMut(AppCommand),
) {
    ui.heading(RichText::new("Settings").color(tokens.text_primary));
    ui.add_space(10.0);

    ui.horizontal_wrapped(|ui| {
        let general_selected = active_tab == SettingsTab::General;
        let general_tab = ui.add(Button::selectable(general_selected, "General"));
        general_tab.widget_info(|| {
            WidgetInfo::selected(Role::Tab, true, general_selected, "General settings tab")
        });
        if general_tab.clicked() {
            state.open_settings(SettingsTab::General);
        }

        let appearance_selected = active_tab == SettingsTab::Appearance;
        let appearance_tab = ui.add(Button::selectable(appearance_selected, "Appearance"));
        appearance_tab.widget_info(|| {
            WidgetInfo::selected(
                Role::Tab,
                true,
                appearance_selected,
                "Appearance settings tab",
            )
        });
        if appearance_tab.clicked() {
            state.open_settings(SettingsTab::Appearance);
        }

        let inference_selected = active_tab == SettingsTab::Inference;
        let inference_tab = ui.add(Button::selectable(inference_selected, "Inference"));
        inference_tab.widget_info(|| {
            WidgetInfo::selected(
                Role::Tab,
                true,
                inference_selected,
                "Inference settings tab",
            )
        });
        if inference_tab.clicked() {
            state.open_settings(SettingsTab::Inference);
        }
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(12.0);

    match active_tab {
        SettingsTab::General => render_settings_general(ui, state, info, tokens),
        SettingsTab::Appearance => render_settings_appearance(ui, state, tokens, on_command),
        SettingsTab::Inference => render_settings_inference(ui, state, tokens, on_command),
    }
}

fn render_settings_inference(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    standard_card_frame(tokens).show(ui, |ui| {
        ui.label(
            RichText::new("App Inference Defaults")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Applied when a conversation or per-model profile does not specify an override.",
            )
            .small()
            .color(tokens.text_secondary),
        );
        ui.add_space(10.0);

        ui.label(
            RichText::new("Default System Prompt")
                .small()
                .color(tokens.text_secondary),
        );
        let sys_edit = ui.add(
            TextEdit::multiline(&mut state.inference_system_prompt_draft)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Optional default system prompt for new conversations"),
        );
        sys_edit
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Default system prompt"));

        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Temperature").color(tokens.text_secondary));
            let t_edit = ui.add(
                TextEdit::singleline(&mut state.inference_temperature_draft)
                    .desired_width(68.0)
                    .hint_text("0.7"),
            );
            t_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Default temperature"));

            ui.add_space(8.0);
            ui.label(RichText::new("Top-P").color(tokens.text_secondary));
            let p_edit = ui.add(
                TextEdit::singleline(&mut state.inference_top_p_draft)
                    .desired_width(68.0)
                    .hint_text("0.9"),
            );
            p_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Default top_p"));

            ui.add_space(8.0);
            ui.label(RichText::new("Max Tokens").color(tokens.text_secondary));
            let m_edit = ui.add(
                TextEdit::singleline(&mut state.inference_max_tokens_draft)
                    .desired_width(80.0)
                    .hint_text("auto"),
            );
            m_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Default max tokens"));
        });

        if let Some(err) = &state.inference_validation_error {
            ui.add_space(6.0);
            ui.label(RichText::new(err).small().color(tokens.status_error));
        }

        ui.add_space(12.0);
        let save_btn = ui.add(
            Button::new(RichText::new("Save Inference Defaults").color(tokens.accent_text))
                .fill(tokens.accent_primary),
        );
        save_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Save Inference Defaults"));
        if save_btn.clicked() {
            let mut cmds = Vec::new();
            state.save_inference_defaults(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        }
    });
}

fn render_settings_general(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
) {
    let card_frame = standard_card_frame(tokens);

    card_frame.show(ui, |ui| {
        ui.label(
            RichText::new("Storage & Configuration")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(8.0);

        ui.label(
            RichText::new("Data Directory")
                .small()
                .color(tokens.text_secondary),
        );
        ui.label(
            RichText::new(info.data_dir.display().to_string())
                .monospace()
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);

        ui.label(
            RichText::new("Settings File (settings.toml)")
                .small()
                .color(tokens.text_secondary),
        );
        ui.label(
            RichText::new(info.config_path.display().to_string())
                .monospace()
                .color(tokens.text_primary),
        );
        ui.add_space(12.0);

        let open_folder = ui.button("Open Data Folder");
        open_folder.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open Data Folder"));
        if open_folder.clicked() {
            (info.on_open_folder)(&info.data_dir);
        }
    });

    ui.add_space(16.0);

    card_frame.show(ui, |ui| {
        ui.label(
            RichText::new("Reset Preferences")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Restore settings.toml preferences to defaults. Conversations and database records are preserved.",
            )
            .color(tokens.text_secondary),
        );
        ui.add_space(10.0);

        let reset_btn = ui.button("Reset Settings…");
        reset_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Reset Settings"));
        if reset_btn.clicked() {
            state.request_reset_settings();
        }
    });
}

fn render_settings_appearance(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let card_frame = standard_card_frame(tokens);

    card_frame.show(ui, |ui| {
        ui.label(RichText::new("Theme").strong().color(tokens.text_primary));
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for pref in [
                ThemePreference::System,
                ThemePreference::Dark,
                ThemePreference::Light,
            ] {
                let label = theme_label(pref);
                let selected = state.settings.theme == pref;
                let resp = ui.add(Button::selectable(selected, label));
                resp.widget_info(|| {
                    WidgetInfo::selected(
                        Role::RadioButton,
                        true,
                        selected,
                        format!("Theme: {label}"),
                    )
                });
                if resp.clicked()
                    && let Some(cmd) = state.set_theme(pref)
                {
                    on_command(cmd);
                }
            }
        });

        ui.add_space(16.0);
        ui.label(
            RichText::new("Font Scale")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(6.0);

        let mut scale = clamp_font_scale(state.settings.font_scale);
        ui.horizontal_wrapped(|ui| {
            let slider_resp = ui.add(
                Slider::new(&mut scale, MIN_FONT_SCALE..=MAX_FONT_SCALE)
                    .step_by(0.05)
                    .max_decimals(2)
                    .suffix("×"),
            );
            slider_resp.widget_info(|| WidgetInfo::slider(true, f64::from(scale), "Font Scale"));
            if slider_resp.changed()
                && let Some(cmd) = state.set_font_scale(scale)
            {
                on_command(cmd);
            }

            let is_default_scale = (state.settings.font_scale - 1.0).abs() <= 1e-3;
            let reset_scale = ui.add_enabled(!is_default_scale, Button::new("1.00×"));
            reset_scale.widget_info(|| {
                WidgetInfo::labeled(Role::Button, !is_default_scale, "Reset Font Scale")
            });
            if reset_scale.clicked()
                && let Some(cmd) = state.set_font_scale(1.0)
            {
                on_command(cmd);
            }
        });
    });
}

fn render_confirmation_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    focus_key: Id,
    modal: &PendingConfirmation,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let modal_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(20));

    let (heading, body, cancel_label, confirm_text, confirm_label) = match modal {
        PendingConfirmation::ResetSettings => (
            "Reset settings to defaults?".to_owned(),
            "This resets theme, font scale, sidebar state, and model load policy in settings.toml. Your conversations remain untouched.".to_owned(),
            "Cancel Reset Settings",
            "Reset Settings",
            "Confirm Reset Settings",
        ),
        PendingConfirmation::DeleteConversation { title, .. } => (
            format!("Delete conversation \"{title}\"?"),
            "This permanently removes the conversation, all of its messages, and its search index entries.".to_owned(),
            "Cancel Delete Conversation",
            "Delete Conversation",
            "Confirm Delete Conversation",
        ),
        PendingConfirmation::DeleteMessage { .. } => (
            "Delete message and replies?".to_owned(),
            "This permanently deletes the selected message and its downstream replies from the active thread.".to_owned(),
            "Cancel Delete Message",
            "Delete Message",
            "Confirm Delete Message",
        ),
    };

    let modal_id = Id::unique("kestrel_confirm_modal");
    let needs_initial_focus = !ctx.data(|d| d.get_temp::<bool>(focus_key).unwrap_or(false));
    let modal_resp = Modal::new(modal_id)
        .area(Modal::default_area(modal_id).fade_in(false))
        .backdrop_color(Color32::from_black_alpha(140))
        .frame(modal_frame)
        .show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading(RichText::new(heading).color(tokens.text_primary));
            ui.add_space(8.0);
            ui.label(RichText::new(body).color(tokens.text_secondary));
            ui.add_space(16.0);

            ui.horizontal(|ui| {
                let cancel_btn = ui.button("Cancel");
                cancel_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, cancel_label));
                if needs_initial_focus {
                    cancel_btn.request_focus();
                    ctx.data_mut(|d| d.insert_temp(focus_key, true));
                }
                if cancel_btn.clicked() {
                    state.cancel_pending_confirmation();
                }

                let confirm_btn = ui.add(
                    Button::new(RichText::new(confirm_text).color(tokens.accent_text))
                        .fill(tokens.accent_primary),
                );
                confirm_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, confirm_label));
                if confirm_btn.clicked() {
                    let mut cmds = Vec::new();
                    state.confirm_pending_action(&mut cmds);
                    for cmd in cmds {
                        on_command(cmd);
                    }
                }
            });
        });

    if modal_resp.backdrop_response.clicked() {
        state.cancel_pending_confirmation();
    }
}

struct PickerEntry {
    provider_id: ProviderId,
    provider_name: String,
    model_id: ModelId,
    display_name: String,
    loaded: bool,
}

fn collect_picker_entries(state: &UiViewState) -> Vec<PickerEntry> {
    state
        .installed_models()
        .into_iter()
        .map(|(provider, model)| {
            let display_name = if model.display_name.trim().is_empty() {
                model.id.to_string()
            } else {
                model.display_name.clone()
            };
            PickerEntry {
                provider_id: provider.config.id.clone(),
                provider_name: provider.config.display_name.clone(),
                model_id: model.id.clone(),
                display_name,
                loaded: provider.is_model_loaded(&model.id),
            }
        })
        .collect()
}

fn format_picker_entry_label(entry: &PickerEntry, show_provider_prefix: bool) -> String {
    let base = if show_provider_prefix {
        format!("{} · {}", entry.provider_name, entry.display_name)
    } else {
        entry.display_name.clone()
    };
    if entry.loaded {
        format!("{base} [Loaded]")
    } else {
        base
    }
}

fn format_selected_model_label(
    selected: Option<&(ProviderId, ModelId)>,
    installed: &[PickerEntry],
    show_provider_prefix: bool,
) -> String {
    let Some((pid, mid)) = selected else {
        return if installed.is_empty() {
            "No installed models".to_owned()
        } else {
            "Select a model…".to_owned()
        };
    };

    if let Some(entry) = installed
        .iter()
        .find(|entry| &entry.provider_id == pid && &entry.model_id == mid)
    {
        format_picker_entry_label(entry, show_provider_prefix)
    } else {
        mid.to_string()
    }
}

struct ProviderModelRow {
    model_id: ModelId,
    display_name: String,
    recipe: Option<String>,
    backend: Option<String>,
    size_bytes: Option<u64>,
    is_loaded: bool,
    is_busy: bool,
    unloading_all: bool,
    load_state: Option<ModelLoadState>,
}

fn collect_provider_model_rows(provider: &ProviderUiState) -> Vec<ProviderModelRow> {
    provider
        .models
        .iter()
        .filter(|model| model.downloaded || provider.is_model_loaded(&model.id))
        .map(|model| {
            let display_name = if model.display_name.trim().is_empty() {
                model.id.to_string()
            } else {
                model.display_name.clone()
            };
            ProviderModelRow {
                model_id: model.id.clone(),
                display_name,
                recipe: model.recipe.as_ref().map(ToString::to_string),
                backend: model.backend.as_ref().map(ToString::to_string),
                size_bytes: model.size_bytes,
                is_loaded: provider.is_model_loaded(&model.id),
                is_busy: provider.is_model_busy(&model.id),
                unloading_all: provider.unloading_all,
                load_state: provider.model_load_state(&model.id).cloned(),
            }
        })
        .collect()
}

fn format_model_metadata(row: &ProviderModelRow) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(recipe) = &row.recipe {
        parts.push(format!("Recipe: {recipe}"));
    }
    if let Some(backend) = &row.backend {
        parts.push(format!("Backend: {backend}"));
    }
    if let Some(size) = row.size_bytes {
        parts.push(format_bytes(size));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_inference_stats(stats: &InferenceStats) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tps) = stats.tokens_per_second
        && tps.is_finite()
        && tps >= 0.0
    {
        parts.push(format!("{tps:.1} tok/s"));
    }
    match (stats.prompt_tokens, stats.completion_tokens) {
        (Some(prompt), Some(completion)) => {
            parts.push(format!("{prompt} prompt / {completion} completion tokens"));
        }
        (Some(prompt), None) => parts.push(format!("{prompt} prompt tokens")),
        (None, Some(completion)) => parts.push(format!("{completion} completion tokens")),
        (None, None) => {}
    }
    if let Some(ttft) = stats.time_to_first_token_ms
        && ttft.is_finite()
        && ttft >= 0.0
    {
        parts.push(format!("TTFT {ttft:.0} ms"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn provider_status_color(provider: &ProviderUiState, tokens: &ThemeTokens) -> Color32 {
    if provider.probing {
        return tokens.status_warn;
    }
    match &provider.health {
        ProviderHealthState::NotProbed => tokens.text_secondary,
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
