//! Minimal event-driven `egui`/`eframe` shell and design system for Kestrel.

pub mod app;
pub mod chat_view;
pub mod markdown;
pub mod repaint;
pub mod sidebar;
pub mod state;
pub mod theme;

pub use app::{FrameTimeStats, KestrelApp, UiLaunchInfo};
pub use markdown::{
    MarkdownBlockCache, MarkdownCacheMetrics, MarkdownRenderResponse, MarkdownRenderStyle,
};
pub use repaint::EguiRepaintSignal;
pub use state::{
    ActiveConversationState, ActiveView, MessageUiEntry, PendingConfirmation, ProviderHealthState,
    ProviderUiState, QuickStreamState, QuickStreamStatus, SettingsTab, UiViewState,
};
pub use theme::{ThemeTokens, apply_theme, dark_visuals, light_visuals};
