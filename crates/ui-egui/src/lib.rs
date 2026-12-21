//! Minimal event-driven `egui`/`eframe` shell and design system for Kestrel.

pub mod activity_page;
pub mod activity_view;
pub mod agent_panel;
pub mod app;
pub mod assistants_view;
pub mod chat_view;
pub mod components;
pub mod diff_editor;
pub mod hardware_view;
pub mod icons;
pub mod learn_home;
pub mod learn_panel;
pub mod learn_workspace;
pub mod markdown;
pub mod memory_view;
pub mod models_view;
pub mod plan_view;
pub mod projects_view;
pub mod providers_view;
pub mod repaint;
pub mod resource_view;
pub mod search_modal;
pub mod sidebar;
pub mod skills_view;
pub mod state;
pub mod theme;
pub mod tools_view;
pub mod virtual_list;
pub mod workspace_view;

pub use app::{FrameTimeStats, KestrelApp, UiLaunchInfo};
pub use markdown::{
    MarkdownBlockCache, MarkdownCacheMetrics, MarkdownRenderResponse, MarkdownRenderStyle,
};
pub use repaint::EguiRepaintSignal;
pub use state::{
    ActiveConversationState, ActiveView, AgentPanelTab, ArtifactDiffViewState, AssistantDraft,
    AssistantsViewTab, DiffViewMode, HardwareUiState, LearnCreateMode, LearnPracticeKind,
    LearnSidebarTab, LearnViewMode, McpServerDraft, MemoryScopeTab, MemoryViewTab, MessageUiEntry,
    ModelOptionsDrawerState, ModelPullUiState, ModelsFilterTab, PendingConfirmation, ProjectDraft,
    ProjectWorkbenchTab, PromptTemplateDraft, ProviderHealthState, ProviderPreset,
    ProviderSecretMode, ProviderUiState, QuickSearchState, QuickStreamState, QuickStreamStatus,
    SettingsTab, SkillDraft, SkillsViewTab, TemplateApplyModalState, UiViewState,
};
pub use theme::{ThemeTokens, apply_theme, dark_visuals, light_visuals};
pub use virtual_list::VirtualMessageListCache;
