//! Minimal event-driven `eframe` application shell with AccessKit semantic labels.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::{
    Align, Button, CentralPanel, Color32, CornerRadius, Frame, Id, Key, KeyboardShortcut, Layout,
    Margin, Modal, Modifiers, Panel, RichText, Role, Slider, Stroke, Ui, WidgetInfo,
};
use kestrel_core::domain::ThemePreference;
use kestrel_core::events::AppCommand;
use kestrel_core::runtime::CoreHandle;

use crate::state::{ActiveView, SettingsTab, UiViewState};
use crate::theme::{
    MAX_FONT_SCALE, MIN_FONT_SCALE, ThemeTokens, apply_theme, clamp_font_scale, theme_label,
};

const SIDEBAR_WIDTH: f32 = 240.0;
const READABLE_MAX_WIDTH: f32 = 720.0;

const SHORTCUT_TOGGLE_SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
const SHORTCUT_OPEN_SETTINGS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);

/// Host-provided filesystem paths, startup timing origin, and OS folder opener callback.
pub struct UiLaunchInfo {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub measure_startup_origin: Option<Instant>,
    pub on_open_folder: Box<dyn Fn(&Path) + Send>,
}

impl fmt::Debug for UiLaunchInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiLaunchInfo")
            .field("data_dir", &self.data_dir)
            .field("config_path", &self.config_path)
            .field("measure_startup_origin", &self.measure_startup_origin)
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

/// Renders the full M1 shell into `ui` and forwards emitted commands without performing I/O.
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

    let reset_focus_key = Id::unique("kestrel_reset_modal_focused");
    if state.confirm_reset_open {
        render_reset_confirm_modal(&ctx, state, &tokens, reset_focus_key, on_command);
    } else if ctx.data(|d| d.get_temp::<bool>(reset_focus_key).unwrap_or(false)) {
        ctx.data_mut(|d| d.remove::<bool>(reset_focus_key));
    }
}

fn handle_global_shortcuts(
    ctx: &egui::Context,
    state: &mut UiViewState,
    on_command: &mut dyn FnMut(AppCommand),
) {
    if state.confirm_reset_open {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.cancel_reset_settings();
        }
        return;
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

fn render_sidebar(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let sidebar_frame = Frame::NONE
        .fill(tokens.bg_sidebar)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .inner_margin(Margin::same(12));

    Panel::left("kestrel_sidebar")
        .resizable(true)
        .default_size(SIDEBAR_WIDTH)
        .size_range(190.0..=340.0)
        .frame(sidebar_frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Kestrel")
                        .heading()
                        .color(tokens.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let toggle_resp = ui.button("Hide").on_hover_text("Collapse sidebar (Ctrl+B)");
                    toggle_resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Collapse sidebar")
                    });
                    if toggle_resp.clicked() {
                        on_command(state.toggle_sidebar());
                    }
                });
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);

            let home_selected = matches!(state.active_view, ActiveView::Home);
            let home_resp = ui.add_sized(
                [ui.available_width(), 32.0],
                Button::selectable(home_selected, "Home"),
            );
            home_resp
                .widget_info(|| WidgetInfo::selected(Role::Button, true, home_selected, "Home"));
            if home_resp.clicked() {
                state.open_home();
            }

            ui.add_space(4.0);

            let settings_selected = matches!(state.active_view, ActiveView::Settings(_));
            let settings_resp = ui
                .add_sized(
                    [ui.available_width(), 32.0],
                    Button::selectable(settings_selected, "Settings"),
                )
                .on_hover_text("Open Settings (Ctrl+,)");
            settings_resp.widget_info(|| {
                WidgetInfo::selected(Role::Button, true, settings_selected, "Settings")
            });
            if settings_resp.clicked() {
                state.open_last_settings();
            }

            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "Conversations: {} · M1 Shell",
                        state.conversations.len()
                    ))
                    .small()
                    .color(tokens.text_muted),
                );
                ui.separator();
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
                    ActiveView::Home => render_home_pane(ui, state, tokens),
                    ActiveView::Settings(tab) => {
                        render_settings_pane(ui, state, info, tokens, tab, on_command);
                    }
                }
            });
    });
}

fn render_home_pane(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    ui.heading(RichText::new("Kestrel").color(tokens.text_primary));
    ui.add_space(4.0);
    ui.label(
        RichText::new("Native desktop AI client — Milestone 1 Foundations")
            .color(tokens.text_secondary),
    );
    ui.add_space(16.0);

    let card_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16));

    card_frame.show(ui, |ui| {
        let (status_color, status_text) = if state.initial_state_loaded {
            (tokens.status_ok, "Core & Storage Ready")
        } else {
            (tokens.status_warn, "Initializing Core & Storage…")
        };

        ui.horizontal(|ui| {
            let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(dot_rect.center(), 4.5, status_color);
            ui.label(RichText::new(status_text).strong().color(status_color));
        });

        ui.add_space(10.0);
        ui.label(
            RichText::new(format!(
                "Persisted conversations: {}",
                state.conversations.len()
            ))
            .color(tokens.text_primary),
        );
        ui.label(
            RichText::new(format!(
                "Theme: {} · Font scale: {:.2}×",
                theme_label(state.settings.theme),
                state.settings.font_scale
            ))
            .color(tokens.text_secondary),
        );

        ui.add_space(10.0);
        ui.label(
            RichText::new(
                "Lemonade Server integration, model catalog management, and streaming chat arrive in Milestone 2.",
            )
            .color(tokens.text_muted),
        );

        ui.add_space(12.0);
        let open_settings = ui.button("Open Settings");
        open_settings.widget_info(|| {
            WidgetInfo::labeled(Role::Button, true, "Open Settings from Home")
        });
        if open_settings.clicked() {
            state.open_last_settings();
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

    ui.horizontal(|ui| {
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
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(12.0);

    match active_tab {
        SettingsTab::General => render_settings_general(ui, state, info, tokens),
        SettingsTab::Appearance => render_settings_appearance(ui, state, tokens, on_command),
    }
}

fn render_settings_general(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
) {
    let card_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16));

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
    let card_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16));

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

fn render_reset_confirm_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    reset_focus_key: Id,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let modal_frame = Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(20));

    let modal_id = Id::unique("kestrel_confirm_reset_modal");
    let needs_initial_focus = !ctx.data(|d| d.get_temp::<bool>(reset_focus_key).unwrap_or(false));
    let modal_resp = Modal::new(modal_id)
        .area(Modal::default_area(modal_id).fade_in(false))
        .backdrop_color(Color32::from_black_alpha(140))
        .frame(modal_frame)
        .show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading(
                RichText::new("Reset settings to defaults?")
                    .color(tokens.text_primary),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "This resets theme, font scale, sidebar state, and model load policy in settings.toml. Your conversations remain untouched.",
                )
                .color(tokens.text_secondary),
            );
            ui.add_space(16.0);

            ui.horizontal(|ui| {
                let cancel_btn = ui.button("Cancel");
                cancel_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Cancel Reset Settings")
                });
                if needs_initial_focus {
                    cancel_btn.request_focus();
                    ctx.data_mut(|d| d.insert_temp(reset_focus_key, true));
                }
                if cancel_btn.clicked() {
                    state.cancel_reset_settings();
                }

                let confirm_btn = ui.add(
                    Button::new(RichText::new("Reset Settings").color(tokens.accent_text))
                        .fill(tokens.accent_primary),
                );
                confirm_btn.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Confirm Reset Settings")
                });
                if confirm_btn.clicked() {
                    on_command(state.confirm_reset_settings());
                }
            });
        });

    if modal_resp.backdrop_response.clicked() {
        state.cancel_reset_settings();
    }
}
