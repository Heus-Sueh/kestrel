//! Minimal event-driven `eframe` application shell with AccessKit semantic labels.

use std::cell::Cell;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{
    Button, CentralPanel, CornerRadius, FontId, Frame, Id, Key, KeyboardShortcut, Label, Margin,
    Modifiers, Panel, Popup, RichText, Role, ScrollArea, Stroke, TextEdit, Ui, WidgetInfo,
};
use fastframe_ui::{
    Alert, Button as FfButton, ButtonRole, Column, ColumnSort, Dialog, DialogEntrance, Disclosure,
    Kbd, Notification, NotificationId, NotificationPlacement, Notifications, Size,
    Slider as FfSlider, Tab, TabBar, Table, TableState, Tag, alert_styles, tab_bar_styles,
};
use fastframe_ui_diff::{Diff, DiffDocument, DiffLayout};
use fastframe_ui_editor::{CodeEditor, Language};
use kestrel_core::domain::{
    ConversationId, MessageId, ModelId, PendingToolApproval, ProviderId, ThemePreference,
    ToolApprovalDecision,
};
use kestrel_core::events::AppCommand;
use kestrel_core::runtime::CoreHandle;

use crate::activity_page::render_activity_page;
use crate::agent_panel::render_agent_panel;
use crate::assistants_view::render_assistants_view;
use crate::chat_view::render_chat_view;
use crate::hardware_view::render_hardware_settings;
use crate::icons::Icon;
use crate::markdown::MarkdownBlockCache;
use crate::memory_view::render_memory_view;
use crate::models_view::render_models_view;
use crate::projects_view::render_projects_view;
use crate::providers_view::render_providers_view;
use crate::search_modal::render_quick_search_modal;
use crate::sidebar::render_sidebar;
use crate::skills_view::render_skills_view;
use crate::state::{ActiveView, PendingConfirmation, SettingsTab, UiViewState};
use crate::theme::{
    KestrelCodeEditorStyle, MAX_FONT_SCALE, MIN_FONT_SCALE, ThemeTokens, apply_theme,
    clamp_font_scale, theme_label,
};
use crate::tools_view::render_settings_tools;
use crate::workspace_view::{
    render_knowledge_view, render_prompts_view, render_tools_view, render_workspace_overview,
};

const MODELS_MAX_WIDTH: f32 = 920.0;

const SHORTCUT_NEW_TEMP_CHAT: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::N);
const SHORTCUT_NEW_CHAT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
const SHORTCUT_QUICK_SEARCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::K);
const SHORTCUT_TOGGLE_SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
const SHORTCUT_OPEN_SETTINGS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);
const SHORTCUT_ZOOM_IN_PLUS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::Plus);
const SHORTCUT_ZOOM_IN_EQUALS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::Equals);
const SHORTCUT_ZOOM_OUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Minus);
const SHORTCUT_ZOOM_RESET: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Num0);

#[cfg(target_os = "macos")]
const MOD_LABEL: &str = "Cmd";
#[cfg(not(target_os = "macos"))]
const MOD_LABEL: &str = "Ctrl";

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
    scrolling: fastframe_scroll::Scrolling,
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
            scrolling: fastframe_scroll::Scrolling::default(),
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
            AppCommand::SendMessage { content, .. }
            | AppCommand::SendMessageWithImages { content, .. } => {
                Some(RollbackAction::Composer(content.clone()))
            }
            AppCommand::SendEphemeralMessage {
                conversation_id,
                assistant_message_id,
                ..
            } => Some(RollbackAction::EphemeralStream(
                conversation_id.clone(),
                assistant_message_id.clone(),
            )),
            AppCommand::SendQuickPrompt { prompt, .. } => {
                Some(RollbackAction::Composer(prompt.clone()))
            }
            AppCommand::ProbeProvider { provider_id } => {
                Some(RollbackAction::Probing(provider_id.clone()))
            }
            AppCommand::SaveProvider { config, .. } | AppCommand::UpdateProviderConfig(config) => {
                Some(RollbackAction::Probing(config.id.clone()))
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
                Some(RollbackAction::EphemeralStream(cid, mid)) => {
                    self.state.rollback_ephemeral_dispatch(
                        &cid,
                        &mid,
                        format!("Could not dispatch action ({err}). Please retry in a moment."),
                    );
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
    EphemeralStream(ConversationId, MessageId),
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
        self.scrolling.apply(ui.ctx());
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

    let tokens = ThemeTokens::for_settings(&state.settings, ctx.theme() == egui::Theme::Dark);

    // Flush any pending clipboard export produced by core into the OS clipboard.
    if let Some((_, content)) = state.pending_export_copy.take() {
        ctx.copy_text(content);
    }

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

    if state.jobs_drawer_open && !state.background_jobs.is_empty() {
        render_background_jobs_modal(&ctx, state, &tokens, on_command);
    }

    if state.context_inspector_open && !state.active_chat.context_history.is_empty() {
        render_context_inspector_modal(&ctx, state, &tokens);
    }

    if state.template_apply_modal.is_some() {
        render_template_apply_modal(&ctx, state, &tokens);
    }

    if state.staged_diffs_modal_open && !state.staged_edits.is_empty() {
        state.open_workspace_diff(state.staged_diff_selected_edit.clone());
    }

    if let Some(target_project) = state.pending_full_access_confirm.clone() {
        render_full_access_confirm_modal(&ctx, state, &tokens, target_project, on_command);
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.pending_full_access_confirm = None;
        }
        sync_and_render_notifications(&ctx, state);
        return;
    }

    if state.template_apply_modal.is_some()
        || state.context_inspector_open
        || state.jobs_drawer_open
        || state.project_draft.is_some()
    {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.template_apply_modal = None;
            state.context_inspector_open = false;
            state.jobs_drawer_open = false;
            state.cancel_project_draft();
        }
        sync_and_render_notifications(&ctx, state);
        return;
    }

    if state.quick_search.open {
        render_quick_search_modal(&ctx, state, &tokens, on_command);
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

    let tool_focus_key = Id::unique("kestrel_tool_approval_modal_focused");
    if let Some(pending_tool) = state.pending_tool_approvals.first().cloned() {
        render_tool_approval_modal(
            &ctx,
            state,
            &tokens,
            tool_focus_key,
            &pending_tool,
            on_command,
        );
    } else if ctx.data(|d| d.get_temp::<bool>(tool_focus_key).unwrap_or(false)) {
        ctx.data_mut(|d| d.remove::<bool>(tool_focus_key));
    }

    sync_and_render_notifications(&ctx, state);
}

fn handle_global_shortcuts(
    ctx: &egui::Context,
    state: &mut UiViewState,
    on_command: &mut dyn FnMut(AppCommand),
) {
    if !state.pending_tool_approvals.is_empty() {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            let mut cmds = Vec::new();
            state.respond_to_active_tool_approval(
                ToolApprovalDecision::Deny {
                    reason: Some("Denied via Escape".to_owned()),
                },
                &mut cmds,
            );
            for cmd in cmds {
                on_command(cmd);
            }
        }
        return;
    }

    if state.pending_full_access_confirm.is_some() {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.pending_full_access_confirm = None;
        }
        return;
    }

    if state.staged_diffs_modal_open
        || state.template_apply_modal.is_some()
        || state.context_inspector_open
        || state.jobs_drawer_open
        || state.project_draft.is_some()
    {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.staged_diffs_modal_open = false;
            state.template_apply_modal = None;
            state.context_inspector_open = false;
            state.jobs_drawer_open = false;
            state.cancel_project_draft();
        }
        return;
    }

    if state.quick_search.open {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            state.close_quick_search();
        }
        return;
    }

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
        } else if state.active_chat.params_drawer_open
            || state.model_options_drawer.is_some()
            || state.new_provider_draft.is_some()
        {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                state.active_chat.params_drawer_open = false;
                state.model_options_drawer = None;
                state.cancel_add_provider();
            }
        } else if (state.active_conversation_streaming() || state.is_streaming())
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
            && let Some(cmd) = state.cancel_active_generation()
        {
            on_command(cmd);
        }
    }

    // Check Ctrl+Shift+N BEFORE Ctrl+N because egui's matches_logically allows extra Shift.
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_NEW_TEMP_CHAT)) {
        let mut cmds = Vec::new();
        state.begin_temporary_chat(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    } else if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_NEW_CHAT)) {
        let mut cmds = Vec::new();
        if state.active_project_id.is_some() {
            state.select_project(None, &mut cmds);
        }
        state.begin_new_chat(&mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_QUICK_SEARCH)) {
        state.open_quick_search();
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_TOGGLE_SIDEBAR)) {
        on_command(state.toggle_sidebar());
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_OPEN_SETTINGS)) {
        state.open_last_settings();
    }
    if ctx.input_mut(|i| {
        i.consume_shortcut(&SHORTCUT_ZOOM_IN_PLUS) || i.consume_shortcut(&SHORTCUT_ZOOM_IN_EQUALS)
    }) && let Some(cmd) = state.zoom_in()
    {
        on_command(cmd);
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_ZOOM_OUT))
        && let Some(cmd) = state.zoom_out()
    {
        on_command(cmd);
    }
    if ctx.input_mut(|i| i.consume_shortcut(&SHORTCUT_ZOOM_RESET))
        && let Some(cmd) = state.zoom_reset()
    {
        on_command(cmd);
    }
}

fn render_error_banner(ui: &mut Ui, state: &mut UiViewState, tokens: &ThemeTokens) {
    let Some(message) = state.error_banner.clone() else {
        return;
    };

    let frame = Frame::NONE
        .fill(tokens.bg_canvas)
        .inner_margin(Margin::symmetric(12, 8));

    Panel::top("kestrel_error_banner")
        .frame(frame)
        .show(ui, |ui| {
            Alert::error(message)
                .title("Error")
                .style(&alert_styles::Banner)
                .show_with_actions(ui, |ui| {
                    let dismiss = ui.add(FfButton::new("Dismiss").small());
                    dismiss.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Dismiss error banner")
                    });
                    if dismiss.clicked() {
                        state.dismiss_error_banner();
                    }
                });
        });
}

fn sync_and_render_notifications(ctx: &egui::Context, state: &mut UiViewState) {
    let export_toast_id = NotificationId::new("kestrel_export_notice");
    let last_msg_key = Id::unique("kestrel_export_toast_last_message");
    let last_msg = ctx.data(|d| d.get_temp::<Option<String>>(last_msg_key).flatten());

    match &state.export_status_notice {
        Some(message) => {
            if last_msg.as_deref() != Some(message.as_str()) {
                Notifications::push(
                    ctx,
                    Notification::success(message.clone())
                        .title("Export")
                        .placement(NotificationPlacement::BottomRight)
                        .autohide(false)
                        .clickable(true)
                        .id(export_toast_id),
                );
                ctx.data_mut(|d| d.insert_temp(last_msg_key, Some(message.clone())));
            }
        }
        None => {
            if last_msg.is_some() {
                Notifications::dismiss(ctx, export_toast_id);
                ctx.data_mut(|d| d.insert_temp::<Option<String>>(last_msg_key, None));
            }
        }
    }

    let response = Notifications::show(ctx);
    if response.closed(export_toast_id) || response.clicked(export_toast_id) {
        state.dismiss_export_notice();
        ctx.data_mut(|d| d.insert_temp::<Option<String>>(last_msg_key, None));
    }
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
            if state.agent_panel_open && ui.available_width() >= 860.0 {
                let avail_w = ui.available_width();
                let default_w = 360.0_f32.min((avail_w * 0.34).max(300.0));
                let max_w = (avail_w * 0.48).clamp(340.0, 620.0);
                Panel::right("kestrel_agent_workspace_panel")
                    .resizable(true)
                    .default_size(default_w)
                    .min_size(280.0)
                    .max_size(max_w)
                    .frame(
                        Frame::NONE
                            .fill(tokens.bg_sidebar)
                            .inner_margin(Margin::symmetric(14, 12)),
                    )
                    .show(ui, |ui| {
                        ui.set_max_width(ui.available_width());
                        render_agent_panel(ui, state, tokens, on_command);
                    });
            } else if state.agent_panel_open {
                let response = egui::Modal::new(Id::unique("kestrel_agent_workspace_compact"))
                    .show(ui.ctx(), |ui| {
                        ui.set_max_width(
                            (ui.ctx().content_rect().width() - 48.0).clamp(280.0, 560.0),
                        );
                        render_agent_panel(ui, state, tokens, on_command);
                    });
                if response.should_close() {
                    state.agent_panel_open = false;
                }
            }
            let chat_frame = Frame::NONE
                .fill(tokens.bg_canvas)
                .inner_margin(Margin::ZERO);
            CentralPanel::default().frame(chat_frame).show(ui, |ui| {
                let exports_dir = info.data_dir.join("exports");
                render_chat_view(
                    ui,
                    state,
                    &exports_dir,
                    tokens,
                    md_cache,
                    ime_composing,
                    ime_active_this_frame,
                    on_command,
                );
            });
        }
        ActiveView::Learn => {
            let mode = state.learn_view_mode.clone();
            match mode {
                crate::state::LearnViewMode::Workspace { plan_id } => {
                    let ws_frame = Frame::NONE
                        .fill(tokens.bg_canvas)
                        .inner_margin(Margin::ZERO);
                    CentralPanel::default().frame(ws_frame).show(ui, |ui| {
                        crate::learn_workspace::render_learn_workspace(
                            ui, state, tokens, md_cache, &plan_id, on_command,
                        );
                    });
                }
                crate::state::LearnViewMode::Home => {
                    let pad = if ui.available_width() < 520.0 { 12 } else { 24 };
                    let central_frame = Frame::NONE
                        .fill(tokens.bg_canvas)
                        .inner_margin(Margin::same(pad));
                    CentralPanel::default().frame(central_frame).show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("kestrel_learn_home_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let available_w = ui.available_width();
                                let col_w = available_w.min(crate::theme::reading_max_width(
                                    state.settings.reading_width,
                                ));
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
                                        crate::learn_home::render_learn_home(
                                            ui, state, tokens, on_command,
                                        );
                                    });
                                });
                            });
                    });
                }
            }
        }
        ActiveView::Projects
        | ActiveView::Activity
        | ActiveView::Workspace
        | ActiveView::Assistants
        | ActiveView::Knowledge
        | ActiveView::Memory
        | ActiveView::Skills
        | ActiveView::Prompts
        | ActiveView::Tools
        | ActiveView::Models
        | ActiveView::Providers
        | ActiveView::Settings(_) => {
            let pad = if ui.available_width() < 520.0 { 12 } else { 24 };
            let central_frame = Frame::NONE
                .fill(tokens.bg_canvas)
                .inner_margin(Margin::same(pad));
            let max_width = if matches!(state.active_view, ActiveView::Models) {
                MODELS_MAX_WIDTH
            } else {
                crate::theme::reading_max_width(state.settings.reading_width)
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
                                    ActiveView::Projects => {
                                        render_projects_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Activity => {
                                        render_activity_page(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Workspace => {
                                        render_workspace_overview(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Assistants => {
                                        render_assistants_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Knowledge => {
                                        render_knowledge_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Memory => {
                                        render_memory_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Skills => {
                                        render_skills_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Prompts => {
                                        render_prompts_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Tools => {
                                        render_tools_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Models => {
                                        render_models_view(ui, state, tokens, on_command);
                                    }
                                    ActiveView::Providers => {
                                        render_providers_view(ui, state, info, tokens, on_command);
                                    }
                                    ActiveView::Settings(tab) => {
                                        render_settings_pane(
                                            ui, state, info, tokens, tab, on_command,
                                        );
                                    }
                                    ActiveView::Home | ActiveView::Learn => {}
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

    let visible_tabs: Vec<(SettingsTab, &str)> = if state.settings.advanced_mode {
        vec![
            (SettingsTab::General, "General"),
            (SettingsTab::Appearance, "Appearance"),
            (SettingsTab::Inference, "Inference"),
            (SettingsTab::Hardware, "Hardware"),
            (SettingsTab::Shortcuts, "Shortcuts"),
        ]
    } else {
        vec![
            (SettingsTab::General, "General"),
            (SettingsTab::Appearance, "Appearance"),
            (SettingsTab::Hardware, "Hardware"),
            (SettingsTab::Shortcuts, "Shortcuts"),
        ]
    };
    let mut selected_idx = visible_tabs
        .iter()
        .position(|(t, _)| *t == active_tab)
        .unwrap_or(0);
    let tab_resp = TabBar::new("kestrel_settings_tabs", &mut selected_idx)
        .tabs(visible_tabs.iter().map(|(_, label)| *label))
        .style(&tab_bar_styles::Underline)
        .show(ui);
    if tab_resp.changed
        && let Some((next_tab, _)) = visible_tabs.get(selected_idx)
    {
        state.open_settings(*next_tab);
    }

    ui.add_space(12.0);

    match active_tab {
        SettingsTab::General => render_settings_general(ui, state, info, tokens, on_command),
        SettingsTab::Appearance => render_settings_appearance(ui, state, tokens, on_command),
        SettingsTab::Inference => render_settings_inference(ui, state, tokens, on_command),
        SettingsTab::Tools => render_settings_tools(ui, state, tokens, on_command),
        SettingsTab::Hardware => render_hardware_settings(ui, state, tokens, on_command),
        SettingsTab::Shortcuts => render_settings_shortcuts(ui, tokens),
    }
}

fn render_settings_shortcuts(ui: &mut Ui, tokens: &ThemeTokens) {
    let groups: [(&str, &[(&str, String)]); 3] = [
        (
            "Navigation",
            &[
                ("New Chat", format!("{MOD_LABEL}+N")),
                ("New Temporary Chat", format!("{MOD_LABEL}+Shift+N")),
                ("Quick Search", format!("{MOD_LABEL}+K")),
                ("Toggle Sidebar", format!("{MOD_LABEL}+B")),
                ("Open Settings", format!("{MOD_LABEL}+,")),
            ],
        ),
        (
            "Chat & Composer",
            &[
                ("Send Message", "Enter".to_owned()),
                ("Insert Newline", "Shift+Enter".to_owned()),
                ("Recall Previous Prompt (empty composer)", "Up".to_owned()),
                ("Close Overlay / Stop Generation", "Esc".to_owned()),
            ],
        ),
        (
            "View & Zoom",
            &[
                ("Zoom In (+10%)", format!("{MOD_LABEL}++ / {MOD_LABEL}+=")),
                ("Zoom Out (-10%)", format!("{MOD_LABEL}+-")),
                ("Reset Zoom (1.00×)", format!("{MOD_LABEL}+0")),
            ],
        ),
    ];

    for (idx, (group_title, rows)) in groups.iter().enumerate() {
        if idx > 0 {
            ui.add_space(12.0);
        }
        standard_card_frame(tokens).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(*group_title)
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(8.0);
            for (action, keys) in *rows {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(*action).color(tokens.text_secondary));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(Kbd::new(keys).outline());
                    });
                });
                ui.add_space(4.0);
            }
        });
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
            FfButton::primary("Save Inference Defaults")
                .accessibility_label("Save Inference Defaults"),
        );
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
    on_command: &mut dyn FnMut(AppCommand),
) {
    let card_frame = standard_card_frame(tokens);

    card_frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Experience Mode")
                .strong()
                .color(tokens.text_primary),
        );
        ui.label(
            RichText::new(
                "Simple Mode keeps Kestrel uncluttered while context optimization, skills, and local runtime management run automatically. Enable Advanced Mode for Providers, MCP tools, Context Inspector, and sampling controls.",
            )
            .small()
            .color(tokens.text_secondary),
        );
        ui.add_space(6.0);
        let mut adv = state.settings.advanced_mode;
        let adv_cb = ui.checkbox(&mut adv, "Advanced / Developer Mode");
        adv_cb.widget_info(|| {
            WidgetInfo::selected(Role::CheckBox, true, adv, "Toggle Advanced Mode")
        });
        if adv_cb.changed() {
            on_command(state.set_advanced_mode(adv));
        }

        ui.add_space(10.0);
        ui.label(
            RichText::new("Automatic model routing (M12)")
                .strong()
                .color(tokens.text_primary),
        );
        ui.label(
            RichText::new(
                "When enabled, Kestrel selects a downloaded model matching task role and capabilities (vision, coding, tools, chat) without extra LLM calls.",
            )
            .small()
            .color(tokens.text_secondary),
        );
        let mut auto_route = state.settings.auto_model_routing;
        let mut route_strategy = state.settings.auto_routing_strategy;
        let route_cb = ui.checkbox(&mut auto_route, "Enable automatic model routing");
        route_cb.widget_info(|| {
            WidgetInfo::selected(
                Role::CheckBox,
                true,
                auto_route,
                "Toggle automatic model routing",
            )
        });
        let mut routing_changed = route_cb.changed();
        if auto_route {
            ui.horizontal_wrapped(|ui| {
                for (label, val) in [
                    (
                        "Local First",
                        kestrel_core::routing::RoutingStrategy::LocalFirst,
                    ),
                    (
                        "Local Only",
                        kestrel_core::routing::RoutingStrategy::LocalOnly,
                    ),
                    (
                        "Fastest Cascade",
                        kestrel_core::routing::RoutingStrategy::FastestCascade,
                    ),
                    (
                        "Best Quality",
                        kestrel_core::routing::RoutingStrategy::BestQuality,
                    ),
                ] {
                    let rb = ui.radio_value(&mut route_strategy, val, label);
                    rb.widget_info(|| {
                        WidgetInfo::selected(Role::RadioButton, true, route_strategy == val, label)
                    });
                    if rb.changed() {
                        routing_changed = true;
                    }
                }
            });
        }
        if routing_changed {
            on_command(state.set_auto_model_routing(auto_route, route_strategy));
        }

        ui.add_space(14.0);
        ui.label(
            RichText::new("Agent tool approvals")
                .strong()
                .color(tokens.text_primary),
        );
        ui.label(
            RichText::new("Choose which actions the agent can run without asking.")
                .small()
                .color(tokens.text_secondary),
        );
        let mut approval_mode = state.settings.tool_approval_mode;
        let ask = ui.radio_value(
            &mut approval_mode,
            kestrel_core::domain::ToolApprovalMode::AskEveryAction,
            "Ask for Approval (default)",
        );
        ask.widget_info(|| WidgetInfo::selected(
            Role::RadioButton,
            true,
            approval_mode == kestrel_core::domain::ToolApprovalMode::AskEveryAction,
            "Ask for Approval",
        ));
        let safe_reads = ui.radio_value(
            &mut approval_mode,
            kestrel_core::domain::ToolApprovalMode::AutoApproveSafeReads,
            "Approve for Me (auto-approve safe reads, validations & new staged files)",
        );
        safe_reads.widget_info(|| WidgetInfo::selected(
            Role::RadioButton,
            true,
            approval_mode == kestrel_core::domain::ToolApprovalMode::AutoApproveSafeReads,
            "Approve for Me",
        ));
        let full_access = ui.radio_value(
            &mut approval_mode,
            kestrel_core::domain::ToolApprovalMode::FullAccess,
            "Full Access (reduce routine prompts inside authorized projects)",
        );
        full_access.widget_info(|| WidgetInfo::selected(
            Role::RadioButton,
            true,
            approval_mode == kestrel_core::domain::ToolApprovalMode::FullAccess,
            "Full Access",
        ));
        ui.label(
            RichText::new("Deletions, external sharing, permission changes, and sandbox boundaries always remain protected.")
                .small()
                .color(tokens.text_secondary),
        );
        if approval_mode != state.settings.tool_approval_mode {
            if approval_mode.is_full_access() {
                state.pending_full_access_confirm = Some(None);
            } else {
                on_command(AppCommand::SetApprovalMode {
                    project_id: None,
                    mode: approval_mode,
                    confirmed_full_access: false,
                });
            }
        }

        if let Some(ref rt) = state.managed_runtime {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let status_color = if rt.state.is_ready() {
                    tokens.status_ok
                } else {
                    tokens.status_warn
                };
                ui.label(
                    RichText::new(format!(
                        "Local AI Engine: {} ({})",
                        rt.state.friendly_label(),
                        rt.backend
                    ))
                    .small()
                    .color(status_color),
                );
                if rt.can_restart {
                    let restart_btn = ui.add(fastframe_ui::Button::new("Restart Engine").small());
                    restart_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Restart local AI engine")
                    });
                    if restart_btn.clicked() {
                        let mut cmds = Vec::new();
                        state.restart_managed_runtime(&mut cmds);
                        for cmd in cmds {
                            on_command(cmd);
                        }
                    }
                }
            });
        }
    });

    ui.add_space(16.0);

    render_settings_web_search(ui, state, tokens, on_command);

    ui.add_space(16.0);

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

        ui.horizontal_wrapped(|ui| {
            let open_folder =
                ui.add(FfButton::new("Open Data Folder").accessibility_label("Open Data Folder"));
            if open_folder.clicked()
                && let Err(err) = (info.on_open_folder)(&info.data_dir)
            {
                state.error_banner = Some(err);
            }

            let exports_dir = info.data_dir.join("exports");
            let open_exports = ui.add(FfButton::new("Open Exports Folder"));
            open_exports
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open Exports Folder"));
            if open_exports.clicked()
                && let Err(err) = (info.on_open_folder)(&exports_dir)
            {
                state.error_banner = Some(err);
            }
        });
    });

    ui.add_space(16.0);

    // Backup & Restore (zero-secret JSON export/import).
    if state.backup_export_path_draft.is_empty() {
        state.backup_export_path_draft = info
            .data_dir
            .join("exports")
            .join("kestrel-backup.json")
            .display()
            .to_string();
    }

    card_frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Backup & Restore")
                .strong()
                .color(tokens.text_primary),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Export all persisted chats (including branches) and assistant profiles as versioned JSON. API keys and temporary chats are never exported.",
            )
            .small()
            .color(tokens.text_secondary),
        );
        ui.add_space(10.0);

        ui.label(
            RichText::new("Backup Export Path")
                .small()
                .color(tokens.text_secondary),
        );
        ui.horizontal_wrapped(|ui| {
            let export_path_edit = ui.add(
                TextEdit::singleline(&mut state.backup_export_path_draft)
                    .id_salt("kestrel_backup_export_path")
                    .desired_width(ui.available_width().clamp(160.0, 460.0))
                    .hint_text("/path/to/kestrel-backup.json"),
            );
            export_path_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Backup export path"));

            let export_btn = ui.add(FfButton::primary("Export All Backup"));
            export_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Export All Backup"));
            if export_btn.clicked() {
                let target = PathBuf::from(state.backup_export_path_draft.trim());
                if target.as_os_str().is_empty() {
                    state.error_banner = Some("Enter a backup export file path.".to_owned());
                } else {
                    let mut cmds = Vec::new();
                    state.request_export_all_backup(target, &mut cmds);
                    for cmd in cmds {
                        on_command(cmd);
                    }
                }
            }
        });

        ui.add_space(10.0);
        ui.label(
            RichText::new("Import Backup from File")
                .small()
                .color(tokens.text_secondary),
        );
        ui.horizontal_wrapped(|ui| {
            let import_path_edit = ui.add(
                TextEdit::singleline(&mut state.backup_import_path_draft)
                    .id_salt("kestrel_backup_import_path")
                    .desired_width(ui.available_width().clamp(160.0, 460.0))
                    .hint_text("/path/to/kestrel-backup.json"),
            );
            import_path_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Backup import path"));

            let import_file_btn = ui.add(FfButton::new("Import File"));
            import_file_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Import backup file"));
            if import_file_btn.clicked() {
                let mut cmds = Vec::new();
                state.request_import_backup_path(&mut cmds);
                for cmd in cmds {
                    on_command(cmd);
                }
            }
        });

        ui.add_space(10.0);
        ui.label(
            RichText::new("Or Paste Backup JSON")
                .small()
                .color(tokens.text_secondary),
        );
        let import_json_edit = ui.add(
            TextEdit::multiline(&mut state.backup_import_json_draft)
                .id_salt("kestrel_backup_import_json")
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("{\"schema_version\": 1, ...}"),
        );
        import_json_edit
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Backup JSON payload"));
        ui.add_space(6.0);
        let import_json_btn = ui.add(FfButton::new("Import JSON"));
        import_json_btn
            .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Import backup JSON"));
        if import_json_btn.clicked() {
            let mut cmds = Vec::new();
            state.request_import_backup_json(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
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

        let reset_btn = ui.add(FfButton::destructive("Reset Settings…"));
        reset_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Reset Settings"));
        if reset_btn.clicked() {
            state.request_reset_settings();
        }
    });
}

fn render_settings_web_search(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    use crate::state::ProviderSecretMode;
    use kestrel_core::events::ProviderSecretUpdate;
    use kestrel_core::web_tools::{WebSearchBackendKind, WebSearchConfig};

    let card_frame = standard_card_frame(tokens);
    card_frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let summary = match &state.settings.web_search_config {
            Some(cfg) => format!("Web search — {}", cfg.backend.label()),
            None => "Web search — Exa (default)".to_owned(),
        };
        egui::CollapsingHeader::new(RichText::new(summary).strong().color(tokens.text_primary))
            .id_salt("kestrel_settings_web_search_header")
            .default_open(false)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(
                        "Configure the backend used by web search tools and Deep Research. API keys are kept only in your OS keyring, an environment variable, or session memory — never plaintext on disk.",
                    )
                    .small()
                    .color(tokens.text_secondary),
                );
                ui.add_space(8.0);

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Backend").small().color(tokens.text_secondary));
            let prev_backend = state.web_search_backend.clone();
            egui::ComboBox::from_id_salt("kestrel_web_search_backend")
                .selected_text(state.web_search_backend.label())
                .show_ui(ui, |ui| {
                    for kind in [
                        WebSearchBackendKind::Exa,
                        WebSearchBackendKind::Searxng,
                        WebSearchBackendKind::Tavily,
                        WebSearchBackendKind::DuckDuckGo,
                    ] {
                        ui.selectable_value(&mut state.web_search_backend, kind.clone(), kind.label());
                    }
                });
            if state.web_search_backend != prev_backend {
                let default_ep = state.web_search_backend.default_endpoint_url();
                state.web_search_endpoint_draft = default_ep.to_owned();
                state.web_search_allow_http = false;
            }
        });

        ui.add_space(6.0);
        ui.label(
            RichText::new("Endpoint URL")
                .small()
                .color(tokens.text_secondary),
        );
        let url_edit = ui.add(
            egui::TextEdit::singleline(&mut state.web_search_endpoint_draft)
                .desired_width(ui.available_width().clamp(160.0, 460.0))
                .hint_text("https://mcp.exa.ai/mcp or https://your-searxng.example"),
        );
        url_edit.widget_info(|| {
            WidgetInfo::labeled(Role::TextInput, true, "Web search endpoint URL")
        });

        let allow_cb = ui.checkbox(
            &mut state.web_search_allow_http,
            "Allow insecure HTTP (self-hosted/local only)",
        );
        allow_cb.widget_info(|| {
            WidgetInfo::selected(
                Role::CheckBox,
                true,
                state.web_search_allow_http,
                "Allow insecure HTTP for web search",
            )
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("API key").small().color(tokens.text_secondary));
            for (mode, label) in [
                (ProviderSecretMode::None, "None"),
                (ProviderSecretMode::Keyring, "OS Keyring"),
                (ProviderSecretMode::EnvVar, "Env var"),
                (ProviderSecretMode::SessionOnly, "Session only"),
            ] {
                let rb = ui.radio_value(&mut state.web_search_secret_mode, mode, label);
                rb.widget_info(|| {
                    WidgetInfo::selected(
                        Role::RadioButton,
                        true,
                        state.web_search_secret_mode == mode,
                        label,
                    )
                });
            }
        });

        match state.web_search_secret_mode {
            ProviderSecretMode::None => {}
            ProviderSecretMode::Keyring => {
                let hint = if matches!(
                    state
                        .settings
                        .web_search_config
                        .as_ref()
                        .and_then(|c| c.api_key_ref.as_ref()),
                    Some(kestrel_core::domain::SecretRef::Keyring(_))
                ) {
                    "Key saved in keyring (leave blank to keep)"
                } else {
                    "Paste API key (stored in OS keyring)"
                };
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut state.web_search_secret_value)
                        .password(true)
                        .desired_width(ui.available_width().clamp(160.0, 360.0))
                        .hint_text(hint),
                );
                edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Web search API key")
                });
            }
            ProviderSecretMode::EnvVar => {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut state.web_search_secret_value)
                        .desired_width(ui.available_width().clamp(160.0, 280.0))
                        .hint_text("EXA_API_KEY or TAVILY_API_KEY"),
                );
                edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Web search env var name")
                });
            }
            ProviderSecretMode::SessionOnly => {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut state.web_search_secret_value)
                        .password(true)
                        .desired_width(ui.available_width().clamp(160.0, 360.0))
                        .hint_text("Paste API key (kept in memory only)"),
                );
                edit.widget_info(|| {
                    WidgetInfo::labeled(Role::TextInput, true, "Session-only web search API key")
                });
            }
        }

        if let Some(ref notice) = state.web_search_status_notice {
            ui.add_space(4.0);
            ui.label(RichText::new(notice).small().color(tokens.text_secondary));
        }

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let save_btn = ui.add(
                FfButton::primary("Save web search")
                    .small()
                    .accessibility_label("Save web search settings"),
            );
            if save_btn.clicked() {
                let keyring_key = format!(
                    "web_search_{}",
                    state.web_search_backend.label().to_ascii_lowercase()
                );
                let has_existing_keyring = matches!(
                    state
                        .settings
                        .web_search_config
                        .as_ref()
                        .and_then(|c| c.api_key_ref.as_ref()),
                    Some(kestrel_core::domain::SecretRef::Keyring(_))
                );
                let secret = match state.web_search_secret_mode {
                    ProviderSecretMode::None => ProviderSecretUpdate::Clear,
                    ProviderSecretMode::Keyring => {
                        if state.web_search_secret_value.trim().is_empty() && has_existing_keyring {
                            ProviderSecretUpdate::Unchanged
                        } else {
                            let val = std::mem::take(&mut state.web_search_secret_value);
                            ProviderSecretUpdate::StoreKeyring {
                                key: keyring_key,
                                secret: val,
                            }
                        }
                    }
                    ProviderSecretMode::EnvVar => {
                        ProviderSecretUpdate::SetEnvVar(state.web_search_secret_value.trim().to_owned())
                    }
                    ProviderSecretMode::SessionOnly => {
                        let val = std::mem::take(&mut state.web_search_secret_value);
                        ProviderSecretUpdate::SetSessionOnly(val)
                    }
                };
                on_command(AppCommand::SaveWebSearchConfig {
                    config: WebSearchConfig {
                        backend: state.web_search_backend.clone(),
                        endpoint_url: state.web_search_endpoint_draft.trim().to_owned(),
                        api_key_ref: None,
                        allow_insecure_http: state.web_search_allow_http,
                        max_results: 6,
                        timeout_secs: 15,
                    },
                    secret,
                });
                state.web_search_status_notice = Some("Saving web search settings…".to_owned());
            }

            let reset_btn = ui.add(
                FfButton::ghost("Use default")
                    .small()
                    .accessibility_label("Reset web search settings to default"),
            );
            if reset_btn.clicked() {
                state.web_search_secret_value.clear();
                state.web_search_status_notice = Some("Restoring default web search backend…".to_owned());
                on_command(AppCommand::ResetWebSearchConfig);
            }
        });
            });
    });
}

fn render_settings_appearance(
    ui: &mut Ui,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    use kestrel_core::domain::{AccentColor, ReadingWidth};
    let dark_mode = ui.visuals().dark_mode;
    let card_frame = standard_card_frame(tokens);

    let option_pill = |ui: &mut Ui,
                       selected: bool,
                       label: &str,
                       access_label: String,
                       swatch: Option<egui::Color32>| {
        let bg = if selected {
            tokens.accent_tint(dark_mode)
        } else {
            tokens.bg_input
        };
        let border = if selected {
            Stroke::new(1.5, tokens.accent_primary)
        } else {
            Stroke::new(1.0, tokens.border_subtle)
        };
        let text_color = if selected {
            tokens.text_primary
        } else {
            tokens.text_secondary
        };
        let resp = if let Some(dot) = swatch {
            let text_w = ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    label.to_owned(),
                    egui::TextStyle::Button.resolve(ui.style()),
                    text_color,
                )
                .size()
                .x
            });
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(text_w + 42.0, 32.0), egui::Sense::click());
            ui.painter().rect(
                rect,
                CornerRadius::same(8),
                bg,
                border,
                egui::StrokeKind::Inside,
            );
            let dot_center = egui::pos2(rect.left() + 14.0, rect.center().y);
            ui.painter().circle_filled(dot_center, 5.0, dot);
            let text_pos = egui::pos2(rect.left() + 26.0, rect.center().y);
            ui.painter().text(
                text_pos,
                egui::Align2::LEFT_CENTER,
                label,
                egui::TextStyle::Button.resolve(ui.style()),
                text_color,
            );
            resp
        } else {
            ui.add(
                Button::new(RichText::new(label).color(text_color))
                    .fill(bg)
                    .stroke(border)
                    .corner_radius(CornerRadius::same(8))
                    .min_size(egui::vec2(0.0, 32.0)),
            )
        };
        resp.widget_info(|| {
            WidgetInfo::selected(Role::RadioButton, true, selected, access_label.clone())
        });
        resp
    };

    card_frame.show(ui, |ui| {
        ui.set_width(ui.available_width());

        // 1. Theme (System / Dark / Light).
        ui.label(
            RichText::new("Theme")
                .font(fastframe_fonts::Weight::SemiBold.font_id(14.5))
                .color(tokens.text_primary),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("Follow your desktop palette or pin Graphite dark / Paper light.")
                .small()
                .color(tokens.text_secondary),
        );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            for pref in [
                ThemePreference::System,
                ThemePreference::Dark,
                ThemePreference::Light,
            ] {
                let label = theme_label(pref);
                let selected = state.settings.theme == pref;
                let resp = option_pill(ui, selected, label, format!("Theme: {label}"), None);
                if resp.clicked()
                    && let Some(cmd) = state.set_theme(pref)
                {
                    on_command(cmd);
                }
            }
        });

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(16.0);

        // 2. Accent color (5 WCAG-verified swatch pills on row 1; clean custom hex row 2).
        ui.label(
            RichText::new("Accent color")
                .font(fastframe_fonts::Weight::SemiBold.font_id(14.5))
                .color(tokens.text_primary),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("Applied to primary actions, active selections, and focus highlights.")
                .small()
                .color(tokens.text_secondary),
        );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            for preset in [
                AccentColor::SlateBlue,
                AccentColor::Sage,
                AccentColor::SoftIndigo,
                AccentColor::MutedAmber,
                AccentColor::Graphite,
            ] {
                let (swatch, _) = crate::theme::resolve_accent_pair(&preset, dark_mode);
                let selected = state.settings.accent_color == preset;
                let resp = option_pill(
                    ui,
                    selected,
                    preset.label(),
                    format!("Accent: {}", preset.label()),
                    Some(swatch),
                );
                if resp.clicked()
                    && let Some(cmd) = state.set_accent_color(preset)
                {
                    on_command(cmd);
                }
            }
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new("Custom hex")
                    .small()
                    .color(tokens.text_secondary),
            );
            let hex_edit = ui.add(
                TextEdit::singleline(&mut state.accent_hex_draft)
                    .hint_text("#3B6EC9")
                    .desired_width(108.0),
            );
            hex_edit
                .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Custom accent hex"));
            let parsed_hex = crate::theme::parse_hex_color(&state.accent_hex_draft);
            if let Some(preview) = parsed_hex {
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 7.0, preview);
                ui.painter().circle_stroke(
                    dot_rect.center(),
                    7.0,
                    Stroke::new(1.0, tokens.border_subtle),
                );
            }
            let valid_hex = parsed_hex.is_some();
            let apply_hex = ui.add_enabled(valid_hex, FfButton::new("Apply").small());
            if (apply_hex.clicked()
                || (valid_hex
                    && hex_edit.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter))))
                && let Some(cmd) = state.set_accent_color(AccentColor::Custom(
                    state.accent_hex_draft.trim().to_owned(),
                ))
            {
                on_command(cmd);
            }
        });

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(16.0);

        // 3. Font size (Small / Default / Large pills + fine adjustment slider).
        ui.label(
            RichText::new("Font size")
                .font(fastframe_fonts::Weight::SemiBold.font_id(14.5))
                .color(tokens.text_primary),
        );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            for (label, target) in [
                ("Small", 0.90_f32),
                ("Default", 1.00_f32),
                ("Large", 1.15_f32),
            ] {
                let selected = (state.settings.font_scale - target).abs() <= 0.02;
                let resp = option_pill(ui, selected, label, format!("Font size: {label}"), None);
                if resp.clicked()
                    && let Some(cmd) = state.set_font_scale(target)
                {
                    on_command(cmd);
                }
            }
        });
        ui.add_space(10.0);

        let mut scale = clamp_font_scale(state.settings.font_scale);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
            let slider_len = ui.available_width().clamp(120.0, 220.0);
            let slider_resp = ui.add(
                FfSlider::new(&mut scale, MIN_FONT_SCALE..=MAX_FONT_SCALE)
                    .step(0.05)
                    .length(slider_len)
                    .bar_color(tokens.accent_primary)
                    .label("Font Scale"),
            );
            slider_resp.widget_info(|| WidgetInfo::slider(true, f64::from(scale), "Font Scale"));
            if slider_resp.changed()
                && let Some(cmd) = state.set_font_scale(scale)
            {
                on_command(cmd);
            }

            ui.label(RichText::new(format!("{scale:.2}×")).color(tokens.text_secondary));

            let is_default_scale = (state.settings.font_scale - 1.0).abs() <= 1e-3;
            let reset_scale = ui
                .add(FfButton::new("Reset").small().disabled(is_default_scale))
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

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(16.0);

        // 4. Reading width (Comfortable / Wide).
        ui.label(
            RichText::new("Reading width")
                .font(fastframe_fonts::Weight::SemiBold.font_id(14.5))
                .color(tokens.text_primary),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("Adjust line length across chat, studies, and settings.")
                .small()
                .color(tokens.text_secondary),
        );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            for (width, hint) in [
                (ReadingWidth::Comfortable, "Comfortable (700 px)"),
                (ReadingWidth::Wide, "Wide (920 px)"),
            ] {
                let selected = state.settings.reading_width == width;
                let resp = option_pill(
                    ui,
                    selected,
                    hint,
                    format!("Reading width: {}", width.label()),
                    None,
                );
                if resp.clicked()
                    && let Some(cmd) = state.set_reading_width(width)
                {
                    on_command(cmd);
                }
            }
        });
    });
}

fn render_confirmation_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    _tokens: &ThemeTokens,
    focus_key: Id,
    modal: &PendingConfirmation,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let (heading, body, cancel_label, confirm_text, confirm_label) = match modal {
        PendingConfirmation::ResetSettings => (
            "Reset settings?".to_owned(),
            "Restores default appearance and model preferences. Your chats stay untouched."
                .to_owned(),
            "Cancel Reset Settings",
            "Reset",
            "Confirm Reset Settings",
        ),
        PendingConfirmation::DeleteConversation { title, .. } => (
            format!("Delete \"{title}\"?"),
            "Permanently removes this conversation and its messages.".to_owned(),
            "Cancel Delete Conversation",
            "Delete",
            "Confirm Delete Conversation",
        ),
        PendingConfirmation::DeleteMessage { .. } => (
            "Delete message?".to_owned(),
            "Removes this message and any replies after it.".to_owned(),
            "Cancel Delete Message",
            "Delete",
            "Confirm Delete Message",
        ),
        PendingConfirmation::DeleteModel { model_id, .. } => (
            format!("Delete model \"{model_id}\"?"),
            "Removes the local model files from disk. You can download it again anytime."
                .to_owned(),
            "Cancel Delete Model",
            "Delete",
            "Confirm Delete Model",
        ),
        PendingConfirmation::DeleteProvider { display_name, .. } => (
            format!("Remove provider \"{display_name}\"?"),
            "Removes this provider configuration and its saved API key. Your chats stay intact."
                .to_owned(),
            "Cancel Delete Provider",
            "Remove",
            "Confirm Delete Provider",
        ),
        PendingConfirmation::DeleteAssistant { name, .. } => (
            format!("Delete assistant \"{name}\"?"),
            "Removes this assistant profile. Existing chats are kept.".to_owned(),
            "Cancel Delete Assistant",
            "Delete",
            "Confirm Delete Assistant",
        ),
        PendingConfirmation::DeleteMcpServer { name, .. } => (
            format!("Remove MCP server \"{name}\"?"),
            "Disconnects this server and removes its configuration. Your chats stay intact."
                .to_owned(),
            "Cancel Delete MCP Server",
            "Remove",
            "Confirm Delete MCP Server",
        ),
        PendingConfirmation::DeleteProject { name, .. } => (
            format!("Delete project \"{name}\"?"),
            "Removes this project and its indexed references. Chats are kept.".to_owned(),
            "Cancel Delete Project",
            "Delete",
            "Confirm Delete Project",
        ),
        PendingConfirmation::DeleteMemory { title, .. } => (
            format!("Delete memory \"{title}\"?"),
            "Permanently removes this memory from storage and search.".to_owned(),
            "Cancel Delete Memory",
            "Delete",
            "Confirm Delete Memory",
        ),
        PendingConfirmation::DeleteDecision { title, .. } => (
            format!("Delete decision \"{title}\"?"),
            "Permanently removes this decision record from history.".to_owned(),
            "Cancel Delete Decision",
            "Delete",
            "Confirm Delete Decision",
        ),
        PendingConfirmation::DeleteSkill { slug, .. } => (
            format!("Delete skill \"{slug}\"?"),
            "Permanently removes this custom skill from disk.".to_owned(),
            "Cancel Delete Skill",
            "Delete",
            "Confirm Delete Skill",
        ),
        PendingConfirmation::DeletePromptTemplate { name, .. } => (
            format!("Delete prompt template \"{name}\"?"),
            "Permanently removes this reusable prompt template.".to_owned(),
            "Cancel Delete Prompt Template",
            "Delete",
            "Confirm Delete Prompt Template",
        ),
    };

    let needs_initial_focus = !ctx.data(|d| d.get_temp::<bool>(focus_key).unwrap_or(false));
    let decision: Cell<Option<bool>> = Cell::new(None);
    let decision_ref = &decision;
    let mut open = true;

    let dialog_resp = Dialog::new("kestrel_confirm_modal")
        .title(heading)
        .description(body)
        .width(440.0)
        .centered()
        .close_button(false)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .footer(move |ui| {
            // Dialog footer lays out right-to-left: add confirming action first, then Cancel.
            let confirm_btn = ui.add(FfButton::destructive(confirm_text));
            confirm_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, confirm_label));
            if confirm_btn.clicked() {
                decision_ref.set(Some(true));
            }

            let cancel_btn = ui.add(FfButton::new("Cancel").role(ButtonRole::Cancel));
            cancel_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, cancel_label));
            if needs_initial_focus {
                cancel_btn.request_focus();
                ui.ctx().data_mut(|d| d.insert_temp(focus_key, true));
            }
            if cancel_btn.clicked() {
                decision_ref.set(Some(false));
            }
        })
        .show(ctx, &mut open, |_| {});

    match decision.get() {
        Some(true) => {
            let mut cmds = Vec::new();
            state.confirm_pending_action(&mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        }
        Some(false) => {
            state.cancel_pending_confirmation();
        }
        None if dialog_resp.closed || !open => {
            state.cancel_pending_confirmation();
        }
        None => {}
    }
}

fn render_tool_approval_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    focus_key: Id,
    req: &PendingToolApproval,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let needs_initial_focus = !ctx.data(|d| d.get_temp::<bool>(focus_key).unwrap_or(false));
    let decision: Cell<Option<bool>> = Cell::new(None);
    let decision_ref = &decision;
    let mut open = true;
    let queue_note = if state.pending_tool_approvals.len() > 1 {
        format!(" (1 of {})", state.pending_tool_approvals.len())
    } else {
        String::new()
    };
    let summary = req.summary();
    let dialog_width = (ctx.content_rect().width() - 32.0).clamp(320.0, 480.0);
    let font_scale = state.settings.font_scale.clamp(0.85, 1.60);

    let _ = Dialog::new("kestrel_tool_approval_modal")
        .title(format!("{}{queue_note}", summary.title))
        .description(summary.subtitle)
        .width(dialog_width)
        .centered()
        .close_button(false)
        .overlay_closable(false)
        .entrance(DialogEntrance::None)
        .footer(move |ui| {
            // Dialog footer lays out right-to-left: add Approve first, then Deny.
            let approve_btn = ui.add(FfButton::primary("Allow once"));
            approve_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Allow once"));
            if approve_btn.clicked() {
                decision_ref.set(Some(true));
            }

            let deny_btn = ui.add(FfButton::new("Deny").role(ButtonRole::Cancel));
            deny_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Deny"));
            if needs_initial_focus {
                deny_btn.request_focus();
                ui.ctx().data_mut(|d| d.insert_temp(focus_key, true));
            }
            if deny_btn.clicked() {
                decision_ref.set(Some(false));
            }
        })
        .show(ctx, &mut open, |ui| {
            // Contextual operation & risk badges (Unified Permission Manager).
            if req.operation_category.is_some()
                || req.risk_level.is_some()
                || req.reversible.is_some()
                || req.project_label.is_some()
            {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(ref cat) = req.operation_category {
                        ui.add(
                            Tag::custom(
                                cat,
                                tokens.bg_elevated,
                                tokens.text_primary,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                    }
                    if let Some(ref risk) = req.risk_level {
                        let risk_color = match risk.as_str() {
                            "critical" | "high" => tokens.status_error,
                            "medium" => tokens.status_warn,
                            _ => tokens.status_ok,
                        };
                        ui.add(
                            Tag::custom(
                                format!("{risk} risk"),
                                tokens.bg_elevated,
                                risk_color,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                    }
                    if let Some(rev) = req.reversible {
                        let (rev_label, rev_color) = if rev {
                            ("Reversible", tokens.text_secondary)
                        } else {
                            ("Irreversible", tokens.status_warn)
                        };
                        ui.add(
                            Tag::custom(
                                rev_label,
                                tokens.bg_elevated,
                                rev_color,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                    }
                    if let Some(ref proj) = req.project_label {
                        ui.add(
                            Tag::custom(
                                format!("Project: {proj}"),
                                tokens.bg_elevated,
                                tokens.text_secondary,
                                tokens.border_subtle,
                            )
                            .small(),
                        );
                    }
                });
                ui.add_space(6.0);
            }

            if !summary.facts.is_empty() {
                Frame::NONE
                    .fill(tokens.bg_sidebar)
                    .stroke(Stroke::new(1.0, tokens.border_subtle))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for (idx, (label, value, is_code)) in summary.facts.iter().enumerate() {
                            if idx > 0 {
                                ui.add_space(6.0);
                            }
                            ui.label(RichText::new(label).small().color(tokens.text_muted));
                            let mut val_text = RichText::new(value).color(tokens.text_primary);
                            if *is_code {
                                val_text = val_text.monospace().small();
                            }
                            ui.add(Label::new(val_text).wrap().selectable(true));
                        }
                    });
            }

            if let Some(ref excerpt) = req.preview_excerpt {
                ui.add_space(6.0);
                ui.add(
                    Label::new(
                        RichText::new(excerpt)
                            .small()
                            .color(tokens.text_secondary),
                    )
                    .wrap(),
                );
            }

            if state.settings.advanced_mode
                && let Some(ref hash) = req.binding_hash
            {
                let short_hash: String = hash.chars().take(12).collect();
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("Binding SHA-256: {short_hash}…"))
                        .monospace()
                        .small()
                        .color(tokens.text_muted),
                );
            }

            if summary.incomplete_raw {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "The model sent incomplete arguments for this action. Denying lets it retry cleanly.",
                    )
                    .small()
                    .color(tokens.status_warn),
                );
            }

            if let Some((path_hint, code)) = summary.preview_code.as_ref() {
                ui.add_space(8.0);
                let line_count = code.lines().count();
                let preview_mem_id = Id::unique(("kestrel_approval_preview_open", &req.approval_id));
                let mut preview_open = ui
                    .data(|d| d.get_temp::<bool>(preview_mem_id))
                    .unwrap_or(false);
                Disclosure::new(format!("Preview content ({line_count} lines)"))
                    .id_salt(("kestrel_approval_preview_disc", &req.approval_id))
                    .open(&mut preview_open)
                    .gap(6.0)
                    .show_with_header(
                        ui,
                        |ui, is_open| {
                            let icon = if *is_open {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            };
                            let btn = ui.add(
                                Button::new((
                                    icon.image(tokens.text_secondary, 12.0),
                                    RichText::new(format!("Preview content ({line_count} lines)"))
                                        .small()
                                        .color(tokens.text_secondary),
                                ))
                                .frame(false),
                            );
                            if btn.clicked() {
                                *is_open = !*is_open;
                            }
                        },
                        |ui| {
                            let ext = path_hint.rsplit('.').next().unwrap_or_default();
                            let mut buf = code.clone();
                            let rows = line_count.clamp(3, 10);
                            CodeEditor::new(&mut buf)
                                .language(Language::from_extension(ext))
                                .style(&KestrelCodeEditorStyle)
                                .readonly(true)
                                .line_numbers(true)
                                .rows(rows)
                                .max_height(190.0)
                                .font(FontId::monospace(12.0 * font_scale))
                                .id_salt(("kestrel_approval_code_preview", &req.approval_id))
                                .show(ui);
                        },
                    );
                ui.data_mut(|d| d.insert_temp(preview_mem_id, preview_open));
            }

            ui.add_space(6.0);
            let details_mem_id = Id::unique(("kestrel_approval_details_open", &req.approval_id));
            let mut details_open = ui
                .data(|d| d.get_temp::<bool>(details_mem_id))
                .unwrap_or(false);
            Disclosure::new("Details")
                .id_salt(("kestrel_approval_details_disc", &req.approval_id))
                .open(&mut details_open)
                .gap(6.0)
                .show_with_header(
                    ui,
                    |ui, is_open| {
                        let icon = if *is_open {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        };
                        let btn = ui.add(
                            Button::new((
                                icon.image(tokens.text_muted, 12.0),
                                RichText::new("Details").small().color(tokens.text_muted),
                            ))
                            .frame(false),
                        );
                        btn.widget_info(|| {
                            WidgetInfo::selected(Role::Button, true, *is_open, "Details")
                        });
                        if btn.clicked() {
                            *is_open = !*is_open;
                        }
                    },
                    |ui| {
                        Frame::NONE
                            .fill(tokens.bg_sidebar)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("{} · {}", req.server_name, req.tool_name))
                                        .monospace()
                                        .small()
                                        .color(tokens.text_secondary),
                                );
                                ui.add_space(4.0);
                                ScrollArea::vertical()
                                    .id_salt("kestrel_tool_approval_args_scroll")
                                    .max_height(180.0)
                                    .show(ui, |ui| {
                                        ui.add(
                                            Label::new(
                                                RichText::new(&req.arguments_pretty)
                                                    .monospace()
                                                    .small()
                                                    .color(tokens.text_primary),
                                            )
                                            .selectable(true),
                                        );
                                    });
                            });
                    },
                );
            ui.data_mut(|d| d.insert_temp(details_mem_id, details_open));
        });

    match decision.get() {
        Some(true) => {
            let mut cmds = Vec::new();
            state.respond_to_active_tool_approval(ToolApprovalDecision::Approve, &mut cmds);
            for cmd in cmds {
                on_command(cmd);
            }
        }
        Some(false) => {
            let mut cmds = Vec::new();
            state.respond_to_active_tool_approval(
                ToolApprovalDecision::Deny {
                    reason: Some("Denied by user".to_owned()),
                },
                &mut cmds,
            );
            for cmd in cmds {
                on_command(cmd);
            }
        }
        None => {}
    }
}

fn render_background_jobs_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut open = state.jobs_drawer_open;
    let jobs_snapshot = state.background_jobs.clone();
    let mut cancel_job_id = None;

    let resp = Dialog::new("kestrel_background_jobs_modal")
        .title("Background Jobs")
        .description("Active and recent off-UI-thread tasks (project indexing and workspace jobs).")
        .width(500.0)
        .centered()
        .close_button(true)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .show(ctx, &mut open, |ui| {
            ScrollArea::vertical()
                .id_salt("kestrel_background_jobs_scroll")
                .max_height(300.0)
                .show(ui, |ui| {
                    for job in &jobs_snapshot {
                        Frame::NONE
                            .fill(tokens.bg_sidebar)
                            .stroke(Stroke::new(1.0, tokens.border_subtle))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(&job.title)
                                            .small()
                                            .strong()
                                            .color(tokens.text_primary),
                                    );
                                    let status_color = match job.status {
                                        kestrel_core::domain::BackgroundJobStatus::Completed => {
                                            tokens.status_ok
                                        }
                                        kestrel_core::domain::BackgroundJobStatus::Failed => {
                                            tokens.status_error
                                        }
                                        kestrel_core::domain::BackgroundJobStatus::Running
                                        | kestrel_core::domain::BackgroundJobStatus::Queued => {
                                            tokens.status_warn
                                        }
                                        kestrel_core::domain::BackgroundJobStatus::Cancelled => {
                                            tokens.text_muted
                                        }
                                    };
                                    ui.label(
                                        RichText::new(format!(
                                            "[{} · {:.0}%]",
                                            job.status.as_str(),
                                            job.progress * 100.0
                                        ))
                                        .small()
                                        .color(status_color),
                                    );
                                    if job.status.is_active() {
                                        let cancel_btn =
                                            ui.add(fastframe_ui::Button::new("Cancel").small());
                                        cancel_btn.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::Button,
                                                true,
                                                format!("Cancel job {}", job.title),
                                            )
                                        });
                                        if cancel_btn.clicked() {
                                            cancel_job_id = Some(job.id.clone());
                                        }
                                    }
                                });
                                if !job.summary.is_empty() {
                                    ui.label(
                                        RichText::new(&job.summary)
                                            .small()
                                            .color(tokens.text_secondary),
                                    );
                                }
                            });
                        ui.add_space(6.0);
                    }
                });
        });

    if resp.closed || !open {
        state.jobs_drawer_open = false;
    }
    if let Some(job_id) = cancel_job_id {
        let mut cmds = Vec::new();
        state.cancel_background_job(job_id, &mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
}

fn render_context_inspector_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
) {
    let history_len = state.active_chat.context_history.len();
    if history_len == 0 {
        state.context_inspector_open = false;
        return;
    }

    let mut selected_idx = state
        .context_inspector_turn_index
        .unwrap_or(history_len.saturating_sub(1))
        .min(history_len.saturating_sub(1));
    let mut open = state.context_inspector_open;
    let history_snapshot = state.active_chat.context_history.clone();

    let resp = Dialog::new("kestrel_context_inspector_modal")
        .title("Context Inspector")
        .description(
            "Observability trace showing adaptive profile, token categories, retrieved chunks, and pruning/compression decisions.",
        )
        .width(620.0)
        .centered()
        .close_button(true)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .show(ctx, &mut open, |ui| {
            // Turn history selector so users can inspect how context changed across turns.
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Turn history:")
                        .small()
                        .strong()
                        .color(tokens.text_secondary),
                );
                for (idx, item) in history_snapshot.iter().enumerate() {
                    let is_sel = idx == selected_idx;
                    let label = format!("Turn {} ({})", item.turn_index.max(1), item.profile.label());
                    let btn = ui.selectable_label(is_sel, RichText::new(label.clone()).small());
                    btn.widget_info(|| {
                        WidgetInfo::selected(
                            Role::Button,
                            true,
                            is_sel,
                            format!("Inspect context for {label}"),
                        )
                    });
                    if btn.clicked() {
                        selected_idx = idx;
                    }
                }
            });
            ui.add_space(6.0);

            let report = &history_snapshot[selected_idx];

            // Profile & Budget summary card
            Frame::NONE
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("Profile: {}", report.profile.label()))
                                .small()
                                .strong()
                                .color(tokens.accent_primary),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Prompt: {} / {} input budget (window: {} · remaining: {} tokens)",
                                report.estimated_prompt_tokens,
                                report.budget_tokens,
                                report.max_context_tokens,
                                report.remaining_budget_tokens,
                            ))
                            .small()
                            .color(tokens.text_primary),
                        );
                    });
                    if !report.profile_reason.is_empty() {
                        ui.label(
                            RichText::new(&report.profile_reason)
                                .small()
                                .color(tokens.text_secondary),
                        );
                    }
                    ui.add_space(4.0);
                    let cats = &report.category_tokens;
                    ui.horizontal_wrapped(|ui| {
                        for (name, val) in [
                            ("System/Project", cats.system_and_project),
                            ("Tools Schema", cats.tools_schema),
                            ("Project RAG", cats.rag_context),
                            ("Recent History", cats.recent_history),
                            ("Retrieved History", cats.retrieved_history),
                            ("Compressed Summary", cats.compressed_summary),
                            ("Output Reserve", cats.output_reserve),
                        ] {
                            ui.label(
                                RichText::new(format!("{name}: {val} tok"))
                                    .small()
                                    .color(tokens.text_muted),
                            );
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "RAG injected: {} · Deduped: {} · Retrieved history: {} · Compressed: {} · Pruned tool outputs: {}",
                            report.injected_rag_chunks,
                            report.deduplicated_chunks,
                            report.retrieved_historical_messages,
                            report.compressed_messages,
                            report.pruned_tool_messages,
                        ))
                        .small()
                        .color(tokens.text_secondary),
                    );
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(format!(
                            "Tokenizer: {} · Prefix KV-cache: {} ({:016x}) · Output headroom: {} tok · Goal preserved: {}% · Overflow recoveries: {}",
                            report.tokenizer_profile.label(),
                            if report.quality.prefix_cache_stable {
                                "Stable"
                            } else {
                                "Shifted"
                            },
                            report.quality.prefix_fingerprint,
                            report.quality.output_headroom_tokens,
                            report.quality.goal_facts_preserved_pct,
                            report.quality.overflow_recovery_attempts,
                        ))
                        .small()
                        .color(tokens.text_muted),
                    );
                });

            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("Context decisions ({} items)", report.trace.len()))
                    .small()
                    .strong()
                    .color(tokens.text_primary),
            );
            ui.add_space(4.0);

            let table_state_id = Id::unique("kestrel_context_inspector_table_state");
            let mut table_state = ui
                .data(|d| d.get_temp::<TableState>(table_state_id))
                .unwrap_or_default();

            let mut row_order: Vec<usize> = (0..report.trace.len()).collect();
            if let Some(sort) = &table_state.sort
                && sort.sort != ColumnSort::None
            {
                let asc = sort.sort == ColumnSort::Ascending;
                row_order.sort_by(|&a, &b| {
                    let ea = &report.trace[a];
                    let eb = &report.trace[b];
                    let ord = match sort.column.as_str() {
                        "status" => ea.disposition.label().cmp(eb.disposition.label()),
                        "category" => ea.category.cmp(&eb.category),
                        "item" => ea.label.cmp(&eb.label),
                        "tokens" => ea.tokens.cmp(&eb.tokens),
                        _ => a.cmp(&b),
                    };
                    if asc { ord } else { ord.reverse() }
                });
            }

            let columns = [
                Column::new("status", "Status")
                    .width(96.0)
                    .min_width(80.0)
                    .sortable(),
                Column::new("category", "Category")
                    .width(116.0)
                    .min_width(84.0)
                    .sortable(),
                Column::new("item", "Item")
                    .width(150.0)
                    .min_width(96.0)
                    .sortable(),
                Column::new("tokens", "Tokens")
                    .width(74.0)
                    .min_width(60.0)
                    .text_right()
                    .sortable(),
                Column::new("reason", "Reason")
                    .width(200.0)
                    .min_width(110.0)
                    .fill(),
            ];

            Table::new(&mut table_state, &columns)
                .id_salt(("kestrel_context_inspector_table", selected_idx))
                .size(Size::Small)
                .stripe(true)
                .row_selectable(false)
                .max_height(260.0)
                .accessibility_label("Context decisions")
                .show_cells(ui, row_order.len(), |ui, cell| {
                    let entry = &report.trace[row_order[cell.row]];
                    match cell.key {
                        "status" => {
                            let badge_color = match entry.disposition {
                                kestrel_core::context::ContextItemDisposition::Included => {
                                    tokens.status_ok
                                }
                                kestrel_core::context::ContextItemDisposition::Pruned => {
                                    tokens.status_warn
                                }
                                kestrel_core::context::ContextItemDisposition::Compressed => {
                                    tokens.accent_primary
                                }
                                kestrel_core::context::ContextItemDisposition::Deduplicated => {
                                    tokens.text_muted
                                }
                            };
                            ui.add(
                                fastframe_ui::Tag::custom(
                                    entry.disposition.label(),
                                    tokens.bg_sidebar,
                                    badge_color,
                                    tokens.border_subtle,
                                )
                                .small(),
                            );
                        }
                        "category" => {
                            ui.add(
                                Label::new(
                                    RichText::new(&entry.category)
                                        .small()
                                        .color(tokens.text_secondary),
                                )
                                .truncate(),
                            );
                        }
                        "item" => {
                            ui.add(
                                Label::new(
                                    RichText::new(&entry.label)
                                        .small()
                                        .strong()
                                        .color(tokens.text_primary),
                                )
                                .truncate(),
                            );
                        }
                        "tokens" => {
                            ui.label(
                                RichText::new(entry.tokens.to_string())
                                    .monospace()
                                    .small()
                                    .color(tokens.text_primary),
                            );
                        }
                        _ => {
                            ui.add(
                                Label::new(
                                    RichText::new(&entry.reason)
                                        .small()
                                        .color(tokens.text_secondary),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&entry.reason);
                        }
                    }
                });

            ui.data_mut(|d| d.insert_temp(table_state_id, table_state));
        });

    state.context_inspector_turn_index = Some(selected_idx);
    if resp.closed || !open {
        state.context_inspector_open = false;
    }
}

fn render_template_apply_modal(ctx: &egui::Context, state: &mut UiViewState, tokens: &ThemeTokens) {
    let Some(tpl_id) = state
        .template_apply_modal
        .as_ref()
        .map(|m| m.template_id.clone())
    else {
        return;
    };
    let Some(tpl) = state
        .prompt_templates
        .iter()
        .find(|t| t.id == tpl_id)
        .cloned()
    else {
        state.template_apply_modal = None;
        return;
    };

    let mut open = true;
    let mut confirm_clicked = false;

    let resp = Dialog::new("kestrel_template_apply_modal")
        .title(&tpl.name)
        .description("Fill template variables ({{var}}) to insert the rendered prompt into the chat composer.")
        .width(500.0)
        .centered()
        .close_button(true)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .show(ctx, &mut open, |ui| {
            if let Some(modal) = state.template_apply_modal.as_mut() {
                for (var_name, val) in &mut modal.values {
                    ui.label(
                        RichText::new(format!("{{{{{var_name}}}}}"))
                            .small()
                            .strong()
                            .color(tokens.text_secondary),
                    );
                    let input = ui.add(
                        TextEdit::singleline(val)
                            .desired_width(f32::INFINITY)
                            .hint_text(format!("Value for {var_name}")),
                    );
                    input.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::TextInput,
                            true,
                            format!("Template variable {var_name}"),
                        )
                    });
                    ui.add_space(4.0);
                }
                if let Some(ref err) = modal.error {
                    ui.label(RichText::new(err).small().color(tokens.status_error));
                    ui.add_space(4.0);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let insert_btn = ui.button("Insert into Composer");
                    insert_btn.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Insert into Composer")
                    });
                    if insert_btn.clicked() {
                        confirm_clicked = true;
                    }
                });
            }
        });

    if confirm_clicked {
        state.confirm_apply_template_modal();
    } else if resp.closed || !open {
        state.template_apply_modal = None;
    }
}

fn render_full_access_confirm_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    project_id: Option<kestrel_core::domain::ProjectId>,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let scope_desc = project_id
        .as_ref()
        .and_then(|pid| {
            state
                .projects
                .iter()
                .find(|p| &p.id == pid)
                .map(|p| format!("project '{}'", p.name))
        })
        .unwrap_or_else(|| "the application default".to_owned());

    let mut open = true;
    let choice: Cell<Option<bool>> = Cell::new(None);
    let choice_ref = &choice;

    let resp = Dialog::new("kestrel_full_access_confirm_modal")
        .title("Enable Full Access?")
        .description(format!(
            "Reduce routine approval prompts for {scope_desc}."
        ))
        .width(460.0)
        .centered()
        .close_button(true)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .footer(move |ui| {
            let confirm_btn = ui.add(FfButton::primary("Enable Full Access"));
            confirm_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Confirm enable Full Access"));
            if confirm_btn.clicked() {
                choice_ref.set(Some(true));
            }
            let cancel_btn = ui.add(FfButton::new("Cancel").role(ButtonRole::Cancel));
            cancel_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Cancel Full Access"));
            if cancel_btn.clicked() {
                choice_ref.set(Some(false));
            }
        })
        .show(ctx, &mut open, |ui| {
            Frame::NONE
                .fill(tokens.bg_sidebar)
                .stroke(Stroke::new(1.0, tokens.status_warn))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("What Full Access allows:")
                            .strong()
                            .small()
                            .color(tokens.text_primary),
                    );
                    ui.add(
                        Label::new(
                            RichText::new(
                                "• Broader file creation, editing, and controlled command execution inside the authorized project scope.",
                            )
                            .small()
                            .color(tokens.text_secondary),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Protections that ALWAYS remain enforced:")
                            .strong()
                            .small()
                            .color(tokens.status_warn),
                    );
                    ui.add(
                        Label::new(
                            RichText::new(
                                "• Destructive deletions, external sharing/publishing, permission changes, and access outside the project sandbox still require confirmation or are denied.\n• You can return to Ask for Approval at any time from the chat toolbar.",
                            )
                            .small()
                            .color(tokens.text_secondary),
                        )
                        .wrap(),
                    );
                });
        });

    match choice.get() {
        Some(true) => {
            state.pending_full_access_confirm = None;
            on_command(AppCommand::SetApprovalMode {
                project_id,
                mode: kestrel_core::domain::ToolApprovalMode::FullAccess,
                confirmed_full_access: true,
            });
        }
        Some(false) => {
            state.pending_full_access_confirm = None;
        }
        None if resp.closed || !open => {
            state.pending_full_access_confirm = None;
        }
        None => {}
    }
}

#[allow(dead_code)]
fn render_staged_diffs_modal(
    ctx: &egui::Context,
    state: &mut UiViewState,
    tokens: &ThemeTokens,
    on_command: &mut dyn FnMut(AppCommand),
) {
    let mut open = state.staged_diffs_modal_open;
    let edits_snapshot = state.staged_edits.clone();
    let mut apply_id = None;
    let mut reject_id = None;
    let mut select_id = None;
    let dialog_size = ctx.content_rect().size();
    let dialog_width = (dialog_size.x - 32.0).clamp(280.0, 1080.0);
    let content_height = (dialog_size.y - 210.0).clamp(180.0, 640.0);
    let compact = dialog_width < 700.0;
    let selected = state
        .staged_diff_selected_edit
        .as_ref()
        .and_then(|id| edits_snapshot.iter().find(|edit| &edit.id == id))
        .or_else(|| {
            edits_snapshot.iter().find(|edit| {
                matches!(
                    edit.status,
                    kestrel_core::domain::StagedEditStatus::Pending
                        | kestrel_core::domain::StagedEditStatus::Accepted
                )
            })
        })
        .or_else(|| edits_snapshot.first());

    let resp = Dialog::new("kestrel_staged_diffs_modal")
        .title("Staged Code Diffs")
        .description("Review proposed file changes before saving them to disk.")
        .width(dialog_width)
        .centered()
        .close_button(true)
        .overlay_closable(true)
        .entrance(DialogEntrance::None)
        .show(ctx, &mut open, |ui| {
            ui.horizontal_wrapped(|ui| {
                let pending = state.pending_staged_edit_count();
                ui.label(
                    RichText::new(format!("{} files", edits_snapshot.len()))
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.label(
                    RichText::new(format!("{pending} need review"))
                        .small()
                        .color(tokens.status_warn),
                );
            });
            ui.add_space(10.0);

            if edits_snapshot.is_empty() {
                ui.label(RichText::new("No staged file changes.").color(tokens.text_secondary));
            } else if compact {
                ScrollArea::horizontal()
                    .id_salt("kestrel_staged_diff_file_tabs")
                    .max_height(42.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for edit in &edits_snapshot {
                                let selected_file = selected.is_some_and(|item| item.id == edit.id);
                                let item = ui.selectable_label(
                                    selected_file,
                                    RichText::new(&edit.rel_path).monospace().small(),
                                );
                                item.widget_info(|| {
                                    WidgetInfo::selected(
                                        Role::Button,
                                        true,
                                        selected_file,
                                        format!("Select file {}", edit.rel_path),
                                    )
                                });
                                if item.clicked() {
                                    select_id = Some(edit.id.clone());
                                }
                            }
                        });
                    });
                if let Some(edit) = selected {
                    render_staged_diff_detail(
                        ui,
                        edit,
                        tokens,
                        state.settings.font_scale,
                        content_height - 48.0,
                        &mut apply_id,
                        &mut reject_id,
                    );
                }
            } else {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(218.0, content_height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            Frame::NONE
                                .fill(tokens.bg_sidebar)
                                .stroke(Stroke::new(1.0, tokens.border_subtle))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new("Files")
                                            .small()
                                            .strong()
                                            .color(tokens.text_secondary),
                                    );
                                    ScrollArea::vertical()
                                        .id_salt("kestrel_staged_diff_file_list")
                                        .max_height(content_height - 30.0)
                                        .show(ui, |ui| {
                                            for edit in &edits_snapshot {
                                                let selected_file =
                                                    selected.is_some_and(|item| item.id == edit.id);
                                                let row = ui.selectable_label(
                                                    selected_file,
                                                    RichText::new(&edit.rel_path)
                                                        .monospace()
                                                        .small(),
                                                );
                                                row.widget_info(|| {
                                                    WidgetInfo::selected(
                                                        Role::Button,
                                                        true,
                                                        selected_file,
                                                        format!("Select file {}", edit.rel_path),
                                                    )
                                                });
                                                if row.clicked() {
                                                    select_id = Some(edit.id.clone());
                                                }
                                                ui.label(
                                                    RichText::new(edit.status.as_str())
                                                        .small()
                                                        .color(staged_edit_status_color(
                                                            edit, tokens,
                                                        )),
                                                );
                                            }
                                        });
                                });
                        },
                    );
                    ui.add_space(10.0);
                    if let Some(edit) = selected {
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), content_height),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                render_staged_diff_detail(
                                    ui,
                                    edit,
                                    tokens,
                                    state.settings.font_scale,
                                    content_height,
                                    &mut apply_id,
                                    &mut reject_id,
                                );
                            },
                        );
                    }
                });
            }
        });

    if resp.closed || !open {
        state.staged_diffs_modal_open = false;
    }
    if let Some(id) = select_id {
        state.staged_diff_selected_edit = Some(id);
    }
    if let Some(id) = apply_id {
        let mut cmds = Vec::new();
        state.apply_staged_edit(id, &mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
    if let Some(id) = reject_id {
        let mut cmds = Vec::new();
        state.reject_staged_edit(id, &mut cmds);
        for cmd in cmds {
            on_command(cmd);
        }
    }
}

fn staged_edit_status_color(
    edit: &kestrel_core::domain::StagedEdit,
    tokens: &ThemeTokens,
) -> egui::Color32 {
    match edit.status {
        kestrel_core::domain::StagedEditStatus::Applied => tokens.status_ok,
        kestrel_core::domain::StagedEditStatus::Rejected
        | kestrel_core::domain::StagedEditStatus::Conflict => tokens.status_error,
        kestrel_core::domain::StagedEditStatus::Pending
        | kestrel_core::domain::StagedEditStatus::Accepted => tokens.status_warn,
        kestrel_core::domain::StagedEditStatus::RolledBack => tokens.text_muted,
    }
}

fn render_staged_diff_detail(
    ui: &mut Ui,
    edit: &kestrel_core::domain::StagedEdit,
    tokens: &ThemeTokens,
    font_scale: f32,
    max_height: f32,
    apply_id: &mut Option<kestrel_core::domain::StagedEditId>,
    reject_id: &mut Option<kestrel_core::domain::StagedEditId>,
) {
    let scale = font_scale.clamp(0.85, 1.60);
    let allow_side_by_side = ui.available_width() >= 560.0;
    let layout_id = Id::unique("kestrel_staged_diff_layout");
    let mut layout_idx = ui.data(|d| d.get_temp::<usize>(layout_id).unwrap_or(0));
    if !allow_side_by_side {
        layout_idx = 0;
    }

    Frame::NONE
        .fill(tokens.bg_elevated)
        .stroke(Stroke::new(1.0, tokens.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(&edit.rel_path)
                        .monospace()
                        .strong()
                        .color(tokens.text_primary),
                );
                ui.add(
                    fastframe_ui::Tag::custom(
                        edit.status.as_str(),
                        tokens.bg_sidebar,
                        staged_edit_status_color(edit, tokens),
                        tokens.border_subtle,
                    )
                    .small(),
                );
                if matches!(
                    edit.status,
                    kestrel_core::domain::StagedEditStatus::Pending
                        | kestrel_core::domain::StagedEditStatus::Accepted
                ) {
                    let apply = ui.add(FfButton::primary("Accept & Apply").small());
                    apply.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            true,
                            format!("Apply staged edit {}", edit.rel_path),
                        )
                    });
                    if apply.clicked() {
                        *apply_id = Some(edit.id.clone());
                    }
                    let reject = ui.add(FfButton::new("Reject").small());
                    reject.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::Button,
                            true,
                            format!("Reject staged edit {}", edit.rel_path),
                        )
                    });
                    if reject.clicked() {
                        *reject_id = Some(edit.id.clone());
                    }
                }
                if allow_side_by_side {
                    let tabs = TabBar::new("kestrel_staged_diff_mode_tabs", &mut layout_idx)
                        .style(&tab_bar_styles::Segmented)
                        .small()
                        .tab(Tab::new("Unified"))
                        .tab(Tab::new("Side by side"))
                        .show(ui);
                    if tabs.changed {
                        ui.data_mut(|d| d.insert_temp(layout_id, layout_idx));
                    }
                }
            });
            if !edit.description.is_empty() {
                ui.label(
                    RichText::new(&edit.description)
                        .small()
                        .color(tokens.text_secondary),
                );
            }
            ui.add_space(8.0);
            let mut hasher = DefaultHasher::new();
            edit.original_content.hash(&mut hasher);
            edit.proposed_content.hash(&mut hasher);
            let doc_id = Id::unique(("kestrel_staged_diff_doc", edit.id.as_str(), hasher.finish()));
            let cached_doc = ui.data_mut(|d| {
                d.get_temp_mut_or_insert_with(doc_id, || {
                    Arc::new(Mutex::new(DiffDocument::new(
                        &edit.original_content,
                        &edit.proposed_content,
                    )))
                })
                .clone()
            });
            let layout = if layout_idx == 1 && allow_side_by_side {
                DiffLayout::SideBySide
            } else {
                DiffLayout::Unified
            };
            Frame::NONE
                .fill(tokens.bg_canvas)
                .stroke(Stroke::new(1.0, tokens.border_subtle))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(4))
                .show(ui, |ui| {
                    if let Ok(mut doc) = cached_doc.lock() {
                        Diff::new(&mut doc)
                            .layout(layout)
                            .line_numbers(true)
                            .max_height((max_height - 96.0).max(120.0))
                            .font(FontId::monospace(13.0 * scale))
                            .id_salt(("kestrel_staged_diff_view", edit.id.as_str(), layout_idx))
                            .show(ui);
                    }
                });
        });
}
