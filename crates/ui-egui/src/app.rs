//! Minimal event-driven `eframe` application shell with AccessKit semantic labels.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::{
    Button, CentralPanel, Color32, CornerRadius, Frame, Id, Key, KeyboardShortcut, Margin, Modal,
    Modifiers, Panel, Popup, RichText, Role, Slider, Stroke, TextEdit, Ui, WidgetInfo,
};
use kestrel_core::domain::{ModelId, ModelLoadState, ProviderId, ThemePreference};
use kestrel_core::events::AppCommand;
use kestrel_core::runtime::CoreHandle;

use crate::chat_view::render_chat_view;
use crate::hardware_view::render_hardware_settings;
use crate::markdown::MarkdownBlockCache;
use crate::models_view::render_models_view;
use crate::sidebar::render_sidebar;
use crate::state::{
    ActiveView, PendingConfirmation, ProviderHealthState, ProviderUiState, SettingsTab, UiViewState,
};
use crate::theme::{
    MAX_FONT_SCALE, MIN_FONT_SCALE, ThemeTokens, apply_theme, clamp_font_scale, theme_label,
};

const READABLE_MAX_WIDTH: f32 = 760.0;
const MODELS_MAX_WIDTH: f32 = 920.0;

const SHORTCUT_NEW_CHAT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
const SHORTCUT_TOGGLE_SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
const SHORTCUT_OPEN_SETTINGS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);

const FRAME_TIME_RING_CAPACITY: usize = 512;

/// Summary percentiles computed from Kestrel's built-in per-frame ring buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameTimeStats {
    pub samples: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
}

impl FrameTimeStats {
    /// Computes median, p95, and p99 latencies in milliseconds from raw frame durations.
    #[must_use]
    pub fn from_samples(samples: &[f64]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut sorted: Vec<f64> = samples
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if sorted.is_empty() {
            return Self::default();
        }
        sorted.sort_by(f64::total_cmp);
        let pct = |p: f64| -> f64 {
            let max_idx = sorted.len() - 1;
            let idx = ((p / 100.0) * max_idx as f64).ceil() as usize;
            sorted[idx.min(max_idx)]
        };
        Self {
            samples: sorted.len(),
            p50_ms: pct(50.0),
            p95_ms: pct(95.0),
            p99_ms: pct(99.0),
        }
    }
}

struct FrameTimeRing {
    buf: [f64; FRAME_TIME_RING_CAPACITY],
    len: usize,
    cursor: usize,
}

impl Default for FrameTimeRing {
    fn default() -> Self {
        Self {
            buf: [0.0; FRAME_TIME_RING_CAPACITY],
            len: 0,
            cursor: 0,
        }
    }
}

impl FrameTimeRing {
    fn record(&mut self, ms: f64) {
        self.buf[self.cursor] = ms;
        self.cursor = (self.cursor + 1) % FRAME_TIME_RING_CAPACITY;
        if self.len < FRAME_TIME_RING_CAPACITY {
            self.len += 1;
        }
    }

    fn stats(&self) -> FrameTimeStats {
        FrameTimeStats::from_samples(&self.buf[..self.len])
    }
}

/// Callback invoked by "Open Data Folder" returning an actionable user error on OS launch failure.
pub type OpenFolderCallback = Box<dyn Fn(&Path) -> Result<(), String> + Send>;

/// Host-provided filesystem paths, startup timing origin, runtime probes, and OS folder opener.
pub struct UiLaunchInfo {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub measure_startup_origin: Option<Instant>,
    pub measure_frames: bool,
    pub lemonade_binary_detected: bool,
    pub on_open_folder: OpenFolderCallback,
}

impl fmt::Debug for UiLaunchInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiLaunchInfo")
            .field("data_dir", &self.data_dir)
            .field("config_path", &self.config_path)
            .field("measure_startup_origin", &self.measure_startup_origin)
            .field("measure_frames", &self.measure_frames)
            .field("lemonade_binary_detected", &self.lemonade_binary_detected)
            .finish_non_exhaustive()
    }
}

/// Top-level `eframe::App` shell wiring `CoreHandle` updates to passive `UiViewState` views.
pub struct KestrelApp {
    core: CoreHandle,
    info: UiLaunchInfo,
    state: UiViewState,
    md_cache: MarkdownBlockCache,
    ime_composing: bool,
    frame_ring: FrameTimeRing,
    logic_start: Option<Instant>,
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
        let mut state = UiViewState::default();
        apply_theme(&cc.egui_ctx, &state.settings);
        if let Err(err) = core.send_command(AppCommand::LoadInitialState) {
            tracing::warn!(error = %err, "failed to enqueue initial LoadInitialState command");
            state.error_banner = Some(format!(
                "Failed to load initial application state: {err}. Try restarting Kestrel."
            ));
        }
        Self {
            core,
            info,
            state,
            md_cache: MarkdownBlockCache::new(),
            ime_composing: false,
            frame_ring: FrameTimeRing::default(),
            logic_start: None,
            startup_logged: false,
        }
    }

    /// Returns percentile frame-time statistics collected across recent rendered frames.
    #[must_use]
    pub fn frame_time_stats(&self) -> FrameTimeStats {
        self.frame_ring.stats()
    }

    fn dispatch_command(&mut self, cmd: AppCommand) {
        let rollback = match &cmd {
            AppCommand::SendMessage { content, .. } => {
                Some(RollbackAction::Composer(content.clone()))
            }
            AppCommand::SendQuickPrompt { prompt, .. } => {
                Some(RollbackAction::Composer(prompt.clone()))
            }
            AppCommand::ProbeProvider { provider_id } => {
                Some(RollbackAction::Probing(provider_id.clone()))
            }
            AppCommand::SaveModelOptions {
                provider_id,
                model_id,
                ..
            } => Some(RollbackAction::DrawerSaving(
                provider_id.clone(),
                model_id.clone(),
            )),
            AppCommand::PullModel {
                provider_id,
                request,
            } => Some(RollbackAction::ActivePull(
                provider_id.clone(),
                request.model_id.clone(),
            )),
            _ => None,
        };

        if let Err(err) = self.core.send_command(cmd) {
            tracing::warn!(error = %err, "failed to enqueue AppCommand from UI");
            match rollback {
                Some(RollbackAction::Composer(text))
                    if self.state.active_chat.composer_text.is_empty() =>
                {
                    self.state.active_chat.composer_text = text;
                }
                Some(RollbackAction::Probing(pid)) => {
                    if let Some(p) = self.state.providers.get_mut(&pid) {
                        p.probing = false;
                    }
                }
                Some(RollbackAction::DrawerSaving(pid, mid)) => {
                    if let Some(drawer) = self.state.model_options_drawer.as_mut()
                        && drawer.provider_id == pid
                        && drawer.model_id == mid
                    {
                        drawer.saving = false;
                    }
                }
                Some(RollbackAction::ActivePull(pid, mid)) => {
                    self.state.active_pulls.remove(&(pid, mid));
                }
                _ => {}
            }
            self.state.error_banner = Some(format!(
                "Could not dispatch action ({err}). Please retry in a moment."
            ));
        }
    }
}

enum RollbackAction {
    Composer(String),
    Probing(ProviderId),
    DrawerSaving(ProviderId, ModelId),
    ActivePull(ProviderId, ModelId),
}

impl eframe::App for KestrelApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.logic_start = Some(Instant::now());
        let (deltas, controls) = self.core.poll_frame_updates();
        self.state.fold_frame_updates(deltas, controls);
        apply_theme(ctx, &self.state.settings);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ui_start = self.logic_start.take().unwrap_or_else(Instant::now);
        let mut pending_commands = Vec::new();
        render_shell_with_cache(
            ui,
            &mut self.state,
            &self.info,
            &mut self.md_cache,
            &mut self.ime_composing,
            &mut |cmd| pending_commands.push(cmd),
        );
        for cmd in pending_commands {
            self.dispatch_command(cmd);
        }

        let frame_ms = ui_start.elapsed().as_secs_f64() * 1000.0;
        self.frame_ring.record(frame_ms);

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
        if self.info.measure_frames {
            let stats = self.frame_time_stats();
            tracing::info!(
                samples = stats.samples,
                p50_ms = format_args!("{:.2}", stats.p50_ms),
                p95_ms = format_args!("{:.2}", stats.p95_ms),
                p99_ms = format_args!("{:.2}", stats.p99_ms),
                "ui frame time summary"
            );
        }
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
    let mut cache = MarkdownBlockCache::new();
    let mut ime_composing = false;
    render_shell_with_cache(ui, state, info, &mut cache, &mut ime_composing, on_command);
}

/// Renders the full shell reusing a persistent [`MarkdownBlockCache`] and IME composition flag.
pub fn render_shell_with_cache(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    md_cache: &mut MarkdownBlockCache,
    ime_composing: &mut bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let ctx = ui.ctx().clone();
    apply_theme(&ctx, &state.settings);
    if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
        state.observe_viewport_size([rect.width(), rect.height()]);
    }
    let mut ime_active_this_frame = *ime_composing;
    ctx.input(|i| {
        for ev in &i.events {
            match ev {
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                    let composing = !text.is_empty();
                    *ime_composing = composing;
                    if composing {
                        ime_active_this_frame = true;
                    }
                }
                egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                    *ime_composing = false;
                    // Suppress Enter-to-send in the same frame as Commit so IME candidate confirmation never submits.
                    ime_active_this_frame = true;
                }
                egui::Event::WindowFocused(false) => {
                    *ime_composing = false;
                }
                _ => {}
            }
        }
    });

    let tokens = ThemeTokens::for_theme(ctx.theme());

    handle_global_shortcuts(&ctx, state, on_command);
    {
        let mut vis_cmds = Vec::new();
        state.sync_hardware_telemetry_visibility(&mut vis_cmds);
        for cmd in vis_cmds {
            on_command(cmd);
        }
    }

    if state.error_banner.is_some() {
        render_error_banner(ui, state, &tokens);
    }

    if !state.settings.sidebar_collapsed {
        render_sidebar(ui, state, &tokens, on_command);
    }

    render_central_workspace(
        ui,
        state,
        info,
        &tokens,
        md_cache,
        ime_composing,
        ime_active_this_frame,
        on_command,
    );

    {
        let mut vis_cmds = Vec::new();
        state.sync_hardware_telemetry_visibility(&mut vis_cmds);
        for cmd in vis_cmds {
            on_command(cmd);
        }
    }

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

    if !Popup::is_any_open(ctx) {
        if state.sidebar_renaming.is_some()
            || state.active_chat.renaming_title.is_some()
            || state.active_chat.editing_message.is_some()
        {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                state.sidebar_renaming = None;
                state.active_chat.renaming_title = None;
                state.active_chat.editing_message = None;
            }
        } else if state.active_chat.params_drawer_open || state.model_options_drawer.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                state.active_chat.params_drawer_open = false;
                state.model_options_drawer = None;
            }
        } else if (state.active_conversation_streaming() || state.is_streaming())
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
            && let Some(cmd) = state.cancel_active_generation()
        {
            on_command(cmd);
        }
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
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Error:").strong().color(tokens.status_error));
                let dismiss = ui.button("Dismiss");
                dismiss.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Dismiss error banner")
                });
                if dismiss.clicked() {
                    state.dismiss_error_banner();
                }
                ui.label(RichText::new(message).color(tokens.text_primary));
            });
        });
}

#[expect(clippy::too_many_arguments)]
fn render_central_workspace(
    ui: &mut Ui,
    state: &mut UiViewState,
    info: &UiLaunchInfo,
    tokens: &ThemeTokens,
    md_cache: &mut MarkdownBlockCache,
    ime_composing: &mut bool,
    ime_active_this_frame: bool,
    on_command: &mut dyn FnMut(AppCommand),
) {
    match state.active_view {
        ActiveView::Home => {
            let chat_frame = Frame::NONE
                .fill(tokens.bg_canvas)
                .inner_margin(Margin::ZERO);
            CentralPanel::default().frame(chat_frame).show(ui, |ui| {
                render_chat_view(
                    ui,
                    state,
                    tokens,
                    md_cache,
                    ime_composing,
                    ime_active_this_frame,
                    on_command,
                );
            });
        }
        ActiveView::Models | ActiveView::Providers | ActiveView::Settings(_) => {
            let pad = if ui.available_width() < 520.0 { 12 } else { 24 };
            let central_frame = Frame::NONE
                .fill(tokens.bg_canvas)
                .inner_margin(Margin::same(pad));
            let max_width = if matches!(state.active_view, ActiveView::Models) {
                MODELS_MAX_WIDTH
            } else {
                READABLE_MAX_WIDTH
            };
            let scroll_provider_key = matches!(state.active_view, ActiveView::Providers)
                .then(|| state.active_provider_id_or_default());

            CentralPanel::default().frame(central_frame).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt((
                        "kestrel_workspace_scroll",
                        state.active_view,
                        scroll_provider_key,
                    ))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let available_w = ui.available_width();
                        let col_w = available_w.min(max_width);
                        let side_pad = ((available_w - col_w) * 0.5).max(0.0);

                        ui.horizontal(|ui| {
                            if side_pad > 0.0 {
                                ui.add_space(side_pad);
                            }
                            ui.vertical(|ui| {
                                ui.set_width(col_w);
                                if state.settings.sidebar_collapsed {
                                    ui.horizontal(|ui| {
                                        let expand_resp = ui
                                            .button("Sidebar")
                                            .on_hover_text("Expand sidebar (Ctrl+B)");
                                        expand_resp.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                true,
                                                "Expand sidebar",
                                            )
                                        });
                                        if expand_resp.clicked() {
                                            on_command(state.toggle_sidebar());
                                        }
                                    });
                                    ui.add_space(12.0);
                                }

                                match state.active_view {
                                    ActiveView::Models => {
                                        render_models_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Providers => {
                                        render_providers_pane(ui, state, info, tokens, on_command);
                                    }
                                    ActiveView::Settings(tab) => {
                                        render_settings_pane(
                                            ui, state, info, tokens, tab, on_command,
                                        );
                                    }
                                    ActiveView::Home => {}
                                }
                            });
                        });
                    });
            });
        }
    }
}

fn standard_card_frame(tokens: &ThemeTokens) -> Frame {
    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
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
        ui.push_id(provider_id.as_str(), |ui| {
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
                    .id_salt("provider_base_url")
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
                    .id_salt("provider_api_prefix")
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
    });

    if let Some(hint) = unreachable_hint {
        ui.add_space(12.0);
        render_offline_guidance_card(ui, state, info, tokens, &hint, on_command);
    }

    ui.add_space(12.0);
    standard_card_frame(tokens).show(ui, |ui| {
        ui.set_width(ui.available_width());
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
                    let busy_btn = ui
                        .add_enabled(false, Button::new(text))
                        .on_disabled_hover_text("Model lifecycle operation in progress");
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

        if info.lemonade_binary_detected {
            ui.label(
                RichText::new(
                    "Start local Lemonade Server with `lemond` (or `lemonade-server serve`), verify with `lemonade status`, and stop later with `lemonade stop`.",
                )
                .color(tokens.text_secondary),
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Install Lemonade Server from").color(tokens.text_secondary),
                );
                ui.hyperlink_to(
                    "https://lemonade-server.ai/docs/",
                    "https://lemonade-server.ai/docs/",
                );
                ui.label(
                    RichText::new(
                        "and run `lemond` (or verify with `lemonade status`), or set a reachable Base URL above.",
                    )
                    .color(tokens.text_secondary),
                );
            });
        }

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

        let hardware_selected = active_tab == SettingsTab::Hardware;
        let hardware_tab = ui.add(Button::selectable(hardware_selected, "Hardware"));
        hardware_tab.widget_info(|| {
            WidgetInfo::selected(Role::Tab, true, hardware_selected, "Hardware settings tab")
        });
        if hardware_tab.clicked() {
            state.open_settings(SettingsTab::Hardware);
        }
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(12.0);

    match active_tab {
        SettingsTab::General => render_settings_general(ui, state, info, tokens),
        SettingsTab::Appearance => render_settings_appearance(ui, state, tokens, on_command),
        SettingsTab::Inference => render_settings_inference(ui, state, tokens, on_command),
        SettingsTab::Hardware => render_hardware_settings(ui, state, tokens, on_command),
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
                .id_salt("settings_inference_sys_prompt")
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
                    .id_salt("settings_inference_temp")
                    .desired_width(68.0)
                    .hint_text("0.7"),
            );
            t_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Default temperature"));

            ui.add_space(8.0);
            ui.label(RichText::new("Top-P").color(tokens.text_secondary));
            let p_edit = ui.add(
                TextEdit::singleline(&mut state.inference_top_p_draft)
                    .id_salt("settings_inference_top_p")
                    .desired_width(68.0)
                    .hint_text("0.9"),
            );
            p_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Default top_p"));

            ui.add_space(8.0);
            ui.label(RichText::new("Max Tokens").color(tokens.text_secondary));
            let m_edit = ui.add(
                TextEdit::singleline(&mut state.inference_max_tokens_draft)
                    .id_salt("settings_inference_max_tokens")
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
        ui.set_width(ui.available_width());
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
        if open_folder.clicked()
            && let Err(err) = (info.on_open_folder)(&info.data_dir)
        {
            state.error_banner = Some(err);
        }
    });

    ui.add_space(16.0);

    card_frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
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
        ui.set_width(ui.available_width());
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
            let reset_scale = ui
                .add_enabled(!is_default_scale, Button::new("Reset (1.00×)"))
                .on_disabled_hover_text("Already at 1.00× default scale");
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
        PendingConfirmation::DeleteModel { model_id, .. } => (
            format!("Delete model \"{model_id}\"?"),
            "This permanently deletes the local model files from disk via Lemonade Server and removes saved per-model settings. You can re-download it later.".to_owned(),
            "Cancel Delete Model",
            "Delete Model",
            "Confirm Delete Model",
        ),
    };

    let modal_id = Id::unique("kestrel_confirm_modal");
    let needs_initial_focus = !ctx.data(|d| d.get_temp::<bool>(focus_key).unwrap_or(false));
    let modal_resp = Modal::new(modal_id)
        .area(Modal::default_area(modal_id).fade_in(false))
        .backdrop_color(Color32::from_black_alpha(140))
        .frame(modal_frame)
        .show(ctx, |ui| {
            let viewport_rect = ctx.input(|i| i.viewport_rect());
            let max_w = (viewport_rect.width() - 48.0).clamp(200.0, 420.0);
            let max_h = (viewport_rect.height() - 48.0).clamp(120.0, 420.0);
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("kestrel_confirm_modal_scroll")
                .max_height(max_h)
                .show(ui, |ui| {
                    ui.heading(RichText::new(heading).color(tokens.text_primary));
                    ui.add_space(8.0);
                    ui.label(RichText::new(body).color(tokens.text_secondary));
                    ui.add_space(16.0);

                    ui.horizontal_wrapped(|ui| {
                        let cancel_btn = ui.button("Cancel");
                        cancel_btn
                            .widget_info(|| WidgetInfo::labeled(Role::Button, true, cancel_label));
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
                        if confirm_btn.has_focus() {
                            ui.painter().rect_stroke(
                                confirm_btn.rect,
                                CornerRadius::same(8),
                                Stroke::new(2.0, tokens.focus_ring),
                                egui::StrokeKind::Outside,
                            );
                        }
                        confirm_btn
                            .widget_info(|| WidgetInfo::labeled(Role::Button, true, confirm_label));
                        if confirm_btn.clicked() {
                            let mut cmds = Vec::new();
                            state.confirm_pending_action(&mut cmds);
                            for cmd in cmds {
                                on_command(cmd);
                            }
                        }
                    });
                });
        });

    if modal_resp.backdrop_response.clicked() {
        state.cancel_pending_confirmation();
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
