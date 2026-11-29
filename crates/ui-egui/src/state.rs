//! Pure UI view state and race-free core event folding.

use kestrel_core::domain::{AppSettings, ConversationSummary, ThemePreference};
use kestrel_core::events::{AppCommand, ControlEvent, StreamDelta};

use crate::theme::clamp_font_scale;

/// Working tabs exposed inside the M1 Settings view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
}

/// Top-level workspace destinations available in the M1 shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ActiveView {
    #[default]
    Home,
    Settings(SettingsTab),
}

/// Cached passive UI view state hydrated exclusively from `kestrel-core` events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UiViewState {
    pub settings: AppSettings,
    pub conversations: Vec<ConversationSummary>,
    pub active_view: ActiveView,
    pub error_banner: Option<String>,
    pub confirm_reset_open: bool,
    pub initial_state_loaded: bool,
    pub shutdown_complete: bool,
    pub last_settings_tab: SettingsTab,
    last_viewport_size: Option<[f32; 2]>,
    pending_window_size: Option<[f32; 2]>,
}

impl UiViewState {
    /// Folds one frame's polled updates in strict race-free order (`deltas` before `controls`).
    pub fn fold_frame_updates(&mut self, deltas: Vec<StreamDelta>, controls: Vec<ControlEvent>) {
        for delta in &deltas {
            self.apply_stream_delta(delta);
        }
        for event in controls {
            self.apply_control_event(event);
        }
    }

    /// Applies an ordered coalesced stream delta.
    ///
    /// M1 has no active chat transcript view yet; keeping this method on `UiViewState`
    /// establishes the delta-before-control folding boundary for M2.
    pub fn apply_stream_delta(&mut self, _delta: &StreamDelta) {}

    /// Folds a mandatory [`ControlEvent`] emitted by `AppCore` into UI state.
    pub fn apply_control_event(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::InitialStateLoaded {
                settings,
                conversations,
                providers: _,
            } => {
                self.settings = settings;
                self.conversations = conversations;
                self.initial_state_loaded = true;
            }
            ControlEvent::SettingsUpdated(settings) => {
                self.settings = settings;
            }
            ControlEvent::ProviderHealthUpdated { .. }
            | ControlEvent::ModelsListed { .. }
            | ControlEvent::ModelLoadStateChanged { .. }
            | ControlEvent::GenerationStarted { .. }
            | ControlEvent::GenerationCompleted { .. }
            | ControlEvent::GenerationStopped { .. }
            | ControlEvent::GenerationStatsUpdated { .. }
            | ControlEvent::ProviderConfigSaved(_) => {}
            ControlEvent::GenerationFailed { error, .. } => {
                self.error_banner = Some(error);
            }
            ControlEvent::ErrorBanner(message) => {
                self.error_banner = Some(message);
            }
            ControlEvent::ShutdownComplete => {
                self.shutdown_complete = true;
            }
        }
    }

    /// Switches the primary pane to Home.
    pub fn open_home(&mut self) {
        self.active_view = ActiveView::Home;
    }

    /// Switches the primary pane to Settings on the specified tab.
    pub fn open_settings(&mut self, tab: SettingsTab) {
        self.last_settings_tab = tab;
        self.active_view = ActiveView::Settings(tab);
    }

    /// Opens Settings on the most recently visited tab.
    pub fn open_last_settings(&mut self) {
        self.active_view = ActiveView::Settings(self.last_settings_tab);
    }

    /// Toggles sidebar collapsed state and builds an [`AppCommand::UpdateSettings`] payload.
    #[must_use]
    pub fn toggle_sidebar(&mut self) -> AppCommand {
        self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
        AppCommand::UpdateSettings(self.settings.clone())
    }

    /// Updates the theme preference and returns an [`AppCommand::UpdateSettings`] when changed.
    #[must_use]
    pub fn set_theme(&mut self, theme: ThemePreference) -> Option<AppCommand> {
        if self.settings.theme == theme {
            return None;
        }
        self.settings.theme = theme;
        Some(AppCommand::UpdateSettings(self.settings.clone()))
    }

    /// Clamps and updates the font scale, returning [`AppCommand::UpdateSettings`] when changed.
    #[must_use]
    pub fn set_font_scale(&mut self, scale: f32) -> Option<AppCommand> {
        let clamped = clamp_font_scale(scale);
        if (self.settings.font_scale - clamped).abs() <= 1e-4 {
            return None;
        }
        self.settings.font_scale = clamped;
        Some(AppCommand::UpdateSettings(self.settings.clone()))
    }

    /// Opens the keyboard-accessible confirmation modal for resetting `settings.toml`.
    pub fn request_reset_settings(&mut self) {
        self.confirm_reset_open = true;
    }

    /// Dismisses the reset-settings confirmation modal without mutating preferences.
    pub fn cancel_reset_settings(&mut self) {
        self.confirm_reset_open = false;
    }

    /// Confirms resetting `settings.toml` and emits [`AppCommand::ResetSettings`].
    #[must_use]
    pub fn confirm_reset_settings(&mut self) -> AppCommand {
        self.confirm_reset_open = false;
        self.pending_window_size = None;
        AppCommand::ResetSettings
    }

    /// Clears the currently displayed error banner.
    pub fn dismiss_error_banner(&mut self) {
        self.error_banner = None;
    }

    /// Records the observed viewport dimensions so an interactive window resize can be
    /// persisted cleanly on exit without flooding `settings.toml` mid-drag.
    pub fn observe_viewport_size(&mut self, size: [f32; 2]) {
        let [width, height] = size;
        if !width.is_finite() || !height.is_finite() || width < 320.0 || height < 240.0 {
            return;
        }
        match self.last_viewport_size {
            None => {
                self.last_viewport_size = Some(size);
            }
            Some(prev) => {
                let changed_from_prev =
                    (prev[0] - width).abs() >= 1.0 || (prev[1] - height).abs() >= 1.0;
                if changed_from_prev {
                    self.last_viewport_size = Some(size);
                    if self.initial_state_loaded {
                        let differs_from_saved = (self.settings.window_size[0] - width).abs()
                            >= 1.0
                            || (self.settings.window_size[1] - height).abs() >= 1.0;
                        self.pending_window_size = differs_from_saved.then_some(size);
                    }
                }
            }
        }
    }

    /// Consumes a pending resized window dimension and builds [`AppCommand::UpdateSettings`].
    #[must_use]
    pub fn take_pending_window_size_command(&mut self) -> Option<AppCommand> {
        let size = self.pending_window_size.take()?;
        self.settings.window_size = size;
        Some(AppCommand::UpdateSettings(self.settings.clone()))
    }
}
