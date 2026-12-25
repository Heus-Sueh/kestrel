//! Pure UI view state and race-free core event folding.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use kestrel_core::activity::{AgentTaskId, AgentTaskProjection, project_agent_tasks};
use kestrel_core::chat_service::resolve_model_capabilities;
use kestrel_core::context::ContextAssemblyReport;
use kestrel_core::domain::{
    AppSettings, AssistantId, AssistantProfile, BackendId, BackgroundJobId, BackgroundJobRecord,
    CapabilitySupport, ChatMessage, ConversationId, ConversationRecord, ConversationSummary,
    DownloadInfo, ExportFormat, HostHardwareProfile, ImageAttachment, ImagePart, InferenceStats,
    LoadOptions, LoadedModelInfo, MAX_IMAGES_PER_MESSAGE, ManagedRuntimeStatus, McpServerConfig,
    McpServerId, McpServerStatus, Message, MessageBranchInfo, MessageId, MessageRole,
    MessageStatus, ModelCapabilities, ModelCapabilityOverrides, ModelId, ModelInfo,
    ModelListFilter, ModelLoadOptions, ModelLoadState, ModelServerOptions, ModelUserSettings,
    PendingToolApproval, ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord,
    PromptTemplateId, PromptTemplateRecord, ProviderConfig, ProviderId, ProviderKind,
    ProviderStatus, PullProgressEvent, SamplingParams, SearchHit, SecretRef, SkillId, SkillRecord,
    SkillScope, SkillWriteRequest, StagedEdit, StagedEditId, StagedEditStatus, StagedImageInput,
    StagedImageSource, StarterModelRecommendation, SystemInfo, SystemStats, ThemePreference,
    TokenUsage, ToolApprovalDecision, ToolApprovalMode, is_image_mime, is_non_loopback_plain_http,
    is_sensitive_custom_header, looks_like_image_filename, validate_image_bytes,
};
use kestrel_core::events::{
    AppCommand, ControlEvent, ProviderSecretUpdate, StreamDelta, ToolActivityPhase,
};
use kestrel_core::goal_integrity::{DriftReport, GoalContract, OmissionReport};
use kestrel_core::harness::HarnessId;
use kestrel_core::onboarding::{friendly_runtime_error, recommend_starter_models};
use kestrel_core::permissions::PermissionAuditEvent;
use kestrel_core::plan_mode::{ExecutionPlan, PlanId};
use kestrel_core::resources::{
    ArtifactCategory, ArtifactVersionId, ArtifactVersionRecord, Resource, ResourceId,
    ResourcePreviewPayload,
};
use kestrel_core::skills::{
    extract_template_variables, normalize_skill_slug, render_prompt_template,
};

use crate::theme::clamp_font_scale;

/// Default local Lemonade provider identifier seeded by `kestrel-desktop`.
pub const DEFAULT_LEMONADE_PROVIDER_ID: &str = "lemonade-local";

/// Default local Lemonade Server base URL.
pub const DEFAULT_LEMONADE_BASE_URL: &str = "http://127.0.0.1:13305";

/// Default OpenAI-compatible API prefix for Lemonade Server.
pub const DEFAULT_LEMONADE_API_PREFIX: &str = "/v1";

/// Working tabs exposed inside the Settings view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    Inference,
    Tools,
    Hardware,
    Shortcuts,
}

/// Top-level workspace destinations available in the shell sidebar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ActiveView {
    #[default]
    Home,
    Projects,
    Learn,
    Activity,
    Workspace,
    Assistants,
    Knowledge,
    Memory,
    Skills,
    Prompts,
    Tools,
    Models,
    Providers,
    Settings(SettingsTab),
}

/// Active sub-tab inside the M13 Memory Inspector view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MemoryViewTab {
    #[default]
    Memories,
    Decisions,
}

/// Active scope filter tab inside the M13 Memory Inspector view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MemoryScopeTab {
    Global,
    Project,
    #[default]
    All,
}

/// Active sub-tab inside the unified `Assistants & Models` Workspace view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AssistantsViewTab {
    #[default]
    Assistants,
    Models,
}

/// On-demand contextual panel destination beside the active chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AgentPanelTab {
    #[default]
    Activity,
    Files,
    Artifacts,
    Sources,
    Knowledge,
    History,
    Learn,
}

/// Active inner tab inside the streamlined `Learn` workspace (`Guia`, `Flashcards`, `Quiz`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum LearnSidebarTab {
    #[default]
    Guide,
    Flashcards,
    Quiz,
}

/// Top-level screen rendered under `ActiveView::Learn` (`Task 97210`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum LearnViewMode {
    #[default]
    Home,
    Workspace {
        plan_id: kestrel_core::plan_mode::PlanId,
    },
}

/// Creation flow requested from `Learn Home` quick-action cards or `+ Novo Caderno`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LearnCreateMode {
    SourceNotebook,
    ProjectPath,
    FromWorkspace,
}

/// In-progress create/edit draft for an Agent Skill (`SKILL.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillDraft {
    pub is_edit: bool,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub scope_is_project: bool,
    pub original_scope: Option<SkillScope>,
    pub tags_csv: String,
    pub body: String,
    pub validation_error: Option<String>,
}

/// In-progress create/edit draft for a reusable Prompt Template.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptTemplateDraft {
    pub id: Option<PromptTemplateId>,
    pub name: String,
    pub description: String,
    pub category: String,
    pub body: String,
    pub skill_slug: String,
    pub validation_error: Option<String>,
}

/// Modal state for filling `{{variable}}` placeholders before inserting a template into Chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateApplyModalState {
    pub template_id: PromptTemplateId,
    pub values: BTreeMap<String, String>,
    pub error: Option<String>,
}

/// View mode for the integrated Agent Workspace Diff Editor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DiffViewMode {
    #[default]
    SideBySide,
    Inline,
    Original,
    Proposed,
}

impl DiffViewMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Side-by-side",
            Self::Inline => "Inline",
            Self::Original => "Original",
            Self::Proposed => "Proposed",
        }
    }
}

/// Filter tabs for the M4 Models catalog view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ModelsFilterTab {
    #[default]
    All,
    Installed,
    Loaded,
}

/// Live UI progress state for an active model download.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPullUiState {
    pub status: String,
    pub download_id: Option<String>,
    pub file: Option<String>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub percent: Option<f32>,
    pub paused: bool,
}

impl From<PullProgressEvent> for ModelPullUiState {
    fn from(event: PullProgressEvent) -> Self {
        let paused = event.status.eq_ignore_ascii_case("paused");
        Self {
            status: event.status,
            download_id: event.download_id,
            file: event.file,
            downloaded_bytes: event.downloaded_bytes,
            total_bytes: event.total_bytes,
            percent: event.percent,
            paused,
        }
    }
}

/// Zero-disk API key mode selector for provider configuration forms.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ProviderSecretMode {
    #[default]
    None,
    Keyring,
    EnvVar,
    SessionOnly,
}

/// Optional quick-fill endpoint presets for adding an OpenAI-compatible provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderPreset {
    Custom,
    OpenAi,
    OpenRouter,
    Groq,
    OllamaLocal,
}

/// Workbench tab inside a selected Project (`M11 §28`: Chat, Artifacts, History, Sources).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ProjectWorkbenchTab {
    #[default]
    Artifacts,
    History,
    Sources,
    Chat,
}

/// Cached structural/textual diff between two artifact versions rendered inside the Project Workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDiffViewState {
    pub project_id: ProjectId,
    pub base_version_id: ArtifactVersionId,
    pub target_version_id: ArtifactVersionId,
    pub summary: String,
    pub diff_text: String,
}

/// Passive UI draft state for the per-model Options Drawer.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelOptionsDrawerState {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub loading: bool,
    pub saving: bool,
    pub server_options: Option<ModelServerOptions>,
    pub backend_draft: String,
    pub ctx_size_draft: String,
    pub device_draft: String,
    pub extra_args_draft: String,
    pub merge_args_draft: bool,
    pub loaded_sampling_params: SamplingParams,
    pub temperature_draft: String,
    pub top_p_draft: String,
    pub max_tokens_draft: String,
    pub top_k_draft: String,
    pub min_p_draft: String,
    pub repeat_penalty_draft: String,
    pub capability_overrides: ModelCapabilityOverrides,
    pub validation_error: Option<String>,
    pub saved_notice: Option<String>,
}

impl ModelOptionsDrawerState {
    /// Creates a new loading options drawer bound to `(provider_id, model_id)`.
    #[must_use]
    pub fn loading(provider_id: ProviderId, model_id: ModelId) -> Self {
        Self {
            provider_id,
            model_id,
            loading: true,
            saving: false,
            server_options: None,
            backend_draft: String::new(),
            ctx_size_draft: String::new(),
            device_draft: String::new(),
            extra_args_draft: String::new(),
            merge_args_draft: true,
            loaded_sampling_params: SamplingParams::default(),
            temperature_draft: String::new(),
            top_p_draft: String::new(),
            max_tokens_draft: String::new(),
            top_k_draft: String::new(),
            min_p_draft: String::new(),
            repeat_penalty_draft: String::new(),
            capability_overrides: ModelCapabilityOverrides::default(),
            validation_error: None,
            saved_notice: None,
        }
    }

    fn apply_loaded(
        &mut self,
        server_options: Option<ModelServerOptions>,
        user_settings: Option<ModelUserSettings>,
    ) {
        self.loading = false;
        self.saving = false;
        self.validation_error = None;
        self.saved_notice = None;
        if let Some(ref opts) = server_options {
            if let Some(saved_map) = opts.saved.as_object() {
                self.backend_draft = saved_map
                    .get("llamacpp_backend")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                self.ctx_size_draft = saved_map
                    .get("ctx_size")
                    .and_then(|v| v.as_i64())
                    .filter(|v| *v > 0)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                self.device_draft = saved_map
                    .get("llamacpp_device")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                self.extra_args_draft = saved_map
                    .get("llamacpp_args")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                self.merge_args_draft = saved_map
                    .get("merge_args")
                    .and_then(|v| v.as_bool())
                    .or(opts.merge_args)
                    .unwrap_or(true);
            } else {
                self.backend_draft = opts
                    .backend
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                self.ctx_size_draft = opts
                    .ctx_size
                    .filter(|v| *v > 0)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                self.device_draft = opts.device.clone().unwrap_or_default();
                self.extra_args_draft = opts.extra_args.clone().unwrap_or_default();
                self.merge_args_draft = opts.merge_args.unwrap_or(true);
            }
        }
        self.server_options = server_options;

        if let Some(user) = user_settings {
            self.loaded_sampling_params = user.sampling_params.clone();
            self.temperature_draft = format_opt_f32(user.sampling_params.temperature);
            self.top_p_draft = format_opt_f32(user.sampling_params.top_p);
            self.max_tokens_draft = format_opt_u32(user.sampling_params.max_tokens);
            self.top_k_draft = format_opt_u32(user.sampling_params.top_k);
            self.min_p_draft = format_opt_f32(user.sampling_params.min_p);
            self.repeat_penalty_draft = format_opt_f32(user.sampling_params.repeat_penalty);
            if self.ctx_size_draft.is_empty()
                && let Some(ctx_override) = user.context_length_override
            {
                self.ctx_size_draft = ctx_override.to_string();
            }
            self.capability_overrides = user.capability_overrides;
        } else {
            self.loaded_sampling_params = SamplingParams::default();
        }
    }
}

/// Passive hardware discovery and live telemetry snapshot cached for `Settings → Hardware`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HardwareUiState {
    pub provider_id: Option<ProviderId>,
    pub system_info: Option<SystemInfo>,
    pub system_info_error: Option<String>,
    pub system_stats: Option<SystemStats>,
    pub system_stats_error: Option<String>,
    pub downloads: Vec<DownloadInfo>,
    pub advisor_target_ctx: Option<u32>,
}

/// Live connection status tracked for a configured provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProviderHealthState {
    #[default]
    NotProbed,
    Connected(ProviderStatus),
    Error {
        message: String,
        unreachable_hint: Option<String>,
    },
}

/// Cached UI state for a single configured AI provider and its installed models.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderUiState {
    pub config: ProviderConfig,
    pub draft_display_name: String,
    pub draft_enabled: bool,
    pub draft_base_url: String,
    pub draft_api_prefix: String,
    pub draft_allow_insecure_http: bool,
    pub draft_timeout_secs: String,
    pub draft_secret_mode: ProviderSecretMode,
    pub draft_secret_input: String,
    pub draft_env_var: String,
    pub draft_custom_headers: Vec<(String, String)>,
    pub draft_custom_models: String,
    pub has_session_secret: bool,
    pub validation_error: Option<String>,
    pub health: ProviderHealthState,
    pub probing: bool,
    pub models: Vec<ModelInfo>,
    pub model_load_states: BTreeMap<ModelId, ModelLoadState>,
    pub unloading_all: bool,
}

impl std::fmt::Debug for ProviderUiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted_headers: Vec<(&str, &str)> = self
            .draft_custom_headers
            .iter()
            .map(|(k, _)| (k.as_str(), "<redacted>"))
            .collect();
        let secret_marker = if self.draft_secret_input.is_empty() {
            "<empty>"
        } else {
            "<redacted>"
        };
        f.debug_struct("ProviderUiState")
            .field("config", &self.config)
            .field("draft_display_name", &self.draft_display_name)
            .field("draft_enabled", &self.draft_enabled)
            .field("draft_base_url", &self.draft_base_url)
            .field("draft_api_prefix", &self.draft_api_prefix)
            .field("draft_allow_insecure_http", &self.draft_allow_insecure_http)
            .field("draft_timeout_secs", &self.draft_timeout_secs)
            .field("draft_secret_mode", &self.draft_secret_mode)
            .field("draft_secret_input", &secret_marker)
            .field("draft_env_var", &self.draft_env_var)
            .field("draft_custom_headers", &redacted_headers)
            .field("draft_custom_models", &self.draft_custom_models)
            .field("has_session_secret", &self.has_session_secret)
            .field("validation_error", &self.validation_error)
            .field("health", &self.health)
            .field("probing", &self.probing)
            .field("models_count", &self.models.len())
            .field("unloading_all", &self.unloading_all)
            .finish()
    }
}

impl ProviderUiState {
    /// Initializes UI state from a persisted [`ProviderConfig`].
    #[must_use]
    pub fn from_config(config: ProviderConfig) -> Self {
        let mut state = Self {
            draft_display_name: String::new(),
            draft_enabled: config.enabled,
            draft_base_url: String::new(),
            draft_api_prefix: String::new(),
            draft_allow_insecure_http: config.allow_insecure_http,
            draft_timeout_secs: String::new(),
            draft_secret_mode: ProviderSecretMode::None,
            draft_secret_input: String::new(),
            draft_env_var: String::new(),
            draft_custom_headers: Vec::new(),
            draft_custom_models: String::new(),
            has_session_secret: matches!(config.api_key_ref, Some(SecretRef::SessionOnly)),
            config,
            validation_error: None,
            health: ProviderHealthState::NotProbed,
            probing: false,
            models: Vec::new(),
            model_load_states: BTreeMap::new(),
            unloading_all: false,
        };
        state.sync_drafts_from_config();
        state
    }

    /// Creates a fresh unsaved OpenAI-compatible provider draft prefilled from `preset`.
    #[must_use]
    pub fn new_openai_draft(preset: ProviderPreset) -> Self {
        let id = ProviderId::new_ulid();
        let mut state = Self::from_config(ProviderConfig {
            id,
            kind: ProviderKind::OpenAiCompatible,
            display_name: "OpenAI Compatible".to_owned(),
            base_url: "https://".to_owned(),
            api_prefix: "/v1".to_owned(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 0,
            updated_at: 0,
        });
        state.apply_preset(preset);
        state
    }

    /// Applies an endpoint preset to this unsaved draft without performing any I/O.
    pub fn apply_preset(&mut self, preset: ProviderPreset) {
        self.validation_error = None;
        self.draft_allow_insecure_http = false;
        self.draft_secret_input.clear();
        match preset {
            ProviderPreset::Custom => {
                self.draft_display_name = "Custom OpenAI-Compatible".to_owned();
                self.draft_base_url = "https://".to_owned();
                self.draft_api_prefix = "/v1".to_owned();
                self.draft_secret_mode = ProviderSecretMode::None;
                self.draft_env_var.clear();
            }
            ProviderPreset::OpenAi => {
                self.draft_display_name = "OpenAI".to_owned();
                self.draft_base_url = "https://api.openai.com".to_owned();
                self.draft_api_prefix = "/v1".to_owned();
                self.draft_secret_mode = ProviderSecretMode::EnvVar;
                self.draft_env_var = "OPENAI_API_KEY".to_owned();
            }
            ProviderPreset::OpenRouter => {
                self.draft_display_name = "OpenRouter".to_owned();
                self.draft_base_url = "https://openrouter.ai/api".to_owned();
                self.draft_api_prefix = "/v1".to_owned();
                self.draft_secret_mode = ProviderSecretMode::EnvVar;
                self.draft_env_var = "OPENROUTER_API_KEY".to_owned();
            }
            ProviderPreset::Groq => {
                self.draft_display_name = "Groq".to_owned();
                self.draft_base_url = "https://api.groq.com/openai".to_owned();
                self.draft_api_prefix = "/v1".to_owned();
                self.draft_secret_mode = ProviderSecretMode::EnvVar;
                self.draft_env_var = "GROQ_API_KEY".to_owned();
            }
            ProviderPreset::OllamaLocal => {
                self.draft_display_name = "Ollama (Local)".to_owned();
                self.draft_base_url = "http://127.0.0.1:11434".to_owned();
                self.draft_api_prefix = "/v1".to_owned();
                self.draft_secret_mode = ProviderSecretMode::None;
                self.draft_env_var.clear();
            }
        }
    }

    /// Synchronizes editable form drafts from `self.config` (never echoing raw secrets).
    pub fn sync_drafts_from_config(&mut self) {
        self.draft_display_name = self.config.display_name.clone();
        self.draft_enabled = self.config.enabled;
        self.draft_base_url = self.config.base_url.clone();
        self.draft_api_prefix = self.config.api_prefix.clone();
        self.draft_allow_insecure_http = self.config.allow_insecure_http;
        self.draft_timeout_secs = self
            .config
            .request_timeout_secs
            .map(|s| s.to_string())
            .unwrap_or_default();
        self.draft_custom_headers = self
            .config
            .custom_headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.draft_custom_models = self.config.custom_models.join(", ");
        match &self.config.api_key_ref {
            None => {
                self.draft_secret_mode = ProviderSecretMode::None;
                self.draft_env_var.clear();
                self.has_session_secret = false;
            }
            Some(SecretRef::Keyring(_)) => {
                self.draft_secret_mode = ProviderSecretMode::Keyring;
                self.draft_env_var.clear();
                self.has_session_secret = false;
            }
            Some(SecretRef::EnvVar(var)) => {
                self.draft_secret_mode = ProviderSecretMode::EnvVar;
                self.draft_env_var = var.clone();
                self.has_session_secret = false;
            }
            Some(SecretRef::SessionOnly) => {
                self.draft_secret_mode = ProviderSecretMode::SessionOnly;
                self.draft_env_var.clear();
                self.has_session_secret = true;
            }
        }
        self.draft_secret_input.clear();
    }

    /// Returns `true` when this saved provider is explicitly configured to allow non-loopback plain HTTP.
    #[must_use]
    pub fn is_insecure_http_active(&self) -> bool {
        self.config.allow_insecure_http && is_non_loopback_plain_http(&self.config.base_url)
    }

    fn placeholder(provider_id: ProviderId) -> Self {
        let display_name = if provider_id.as_str() == DEFAULT_LEMONADE_PROVIDER_ID {
            "Lemonade (Local)".to_owned()
        } else {
            provider_id.to_string()
        };
        Self::from_config(default_lemonade_provider_config(
            provider_id,
            display_name,
            DEFAULT_LEMONADE_BASE_URL.to_owned(),
            DEFAULT_LEMONADE_API_PREFIX.to_owned(),
        ))
    }

    /// Returns the optional offline guidance hint reported by `AppCore` when unreachable.
    #[must_use]
    pub fn unreachable_hint(&self) -> Option<&str> {
        match &self.health {
            ProviderHealthState::Error {
                unreachable_hint, ..
            } => unreachable_hint.as_deref(),
            ProviderHealthState::NotProbed | ProviderHealthState::Connected(_) => None,
        }
    }

    /// Returns `true` when the provider failed health probing due to an unreachable endpoint.
    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.unreachable_hint().is_some()
    }

    /// Returns the count of currently loaded models reported for this provider.
    #[must_use]
    pub fn loaded_count(&self) -> usize {
        if let ProviderHealthState::Connected(status) = &self.health {
            return status.loaded_models.len();
        }
        self.models
            .iter()
            .filter(|model| self.is_model_loaded(&model.id))
            .count()
    }

    /// Formats the provider connection status badge text for the Providers view.
    #[must_use]
    pub fn status_badge_text(&self) -> String {
        if !self.config.enabled {
            return "Disabled".to_owned();
        }
        if self.probing {
            return "Probing…".to_owned();
        }
        match &self.health {
            ProviderHealthState::NotProbed => "Not probed yet".to_owned(),
            ProviderHealthState::Connected(status) => {
                if self.config.kind == ProviderKind::OpenAiCompatible {
                    match status
                        .version
                        .as_deref()
                        .map(str::trim)
                        .filter(|ver| !ver.is_empty())
                    {
                        Some(note) => format!("Connected · {note}"),
                        None => "Connected".to_owned(),
                    }
                } else {
                    let loaded = self.loaded_count();
                    match status
                        .version
                        .as_deref()
                        .map(str::trim)
                        .filter(|ver| !ver.is_empty())
                    {
                        Some(ver) => {
                            let clean_ver = ver.trim_start_matches('v');
                            format!("Connected v{clean_ver} · {loaded} loaded")
                        }
                        None => format!("Connected · {loaded} loaded"),
                    }
                }
            }
            ProviderHealthState::Error {
                unreachable_hint, ..
            } => {
                if unreachable_hint.is_some() {
                    "Offline".to_owned()
                } else {
                    "Error".to_owned()
                }
            }
        }
    }

    /// Formats a compact connection status indicator for the sidebar footer.
    #[must_use]
    pub fn sidebar_status_text(&self) -> String {
        let name = match self.config.kind {
            ProviderKind::Lemonade => "Lemonade",
            ProviderKind::OpenAiCompatible => self.config.display_name.as_str(),
        };
        if self.probing {
            return format!("{name} connecting…");
        }
        match &self.health {
            ProviderHealthState::NotProbed => format!("{name}: Not probed"),
            ProviderHealthState::Connected(_) => {
                let loaded = self.loaded_count();
                if loaded == 0 {
                    format!("{name} ready")
                } else {
                    format!("{name} ({loaded} loaded)")
                }
            }
            ProviderHealthState::Error {
                unreachable_hint, ..
            } => {
                if unreachable_hint.is_some() {
                    format!("{name} offline")
                } else {
                    format!("{name} error")
                }
            }
        }
    }

    /// Returns the last lifecycle state reported for `model_id`, if any.
    #[must_use]
    pub fn model_load_state(&self, model_id: &ModelId) -> Option<&ModelLoadState> {
        self.model_load_states.get(model_id)
    }

    /// Returns `true` when `model_id` is currently loaded on this provider.
    #[must_use]
    pub fn is_model_loaded(&self, model_id: &ModelId) -> bool {
        match self.model_load_states.get(model_id) {
            Some(ModelLoadState::Loaded) => true,
            Some(ModelLoadState::Unloaded) => false,
            _ => self.models.iter().any(|m| &m.id == model_id && m.loaded),
        }
    }

    /// Returns `true` when `model_id` is actively transitioning via Load or Unload.
    #[must_use]
    pub fn is_model_busy(&self, model_id: &ModelId) -> bool {
        self.unloading_all
            || matches!(
                self.model_load_states.get(model_id),
                Some(ModelLoadState::Loading | ModelLoadState::Unloading)
            )
    }

    fn sync_loaded_models_from_health(&mut self, status: &ProviderStatus) {
        for model in &mut self.models {
            let loaded = status
                .loaded_models
                .iter()
                .any(|entry| entry.model_id == model.id);
            model.loaded = loaded;
            let keep_transient = matches!(
                self.model_load_states.get(&model.id),
                Some(ModelLoadState::Loading | ModelLoadState::Unloading)
            );
            if !keep_transient {
                self.model_load_states.insert(
                    model.id.clone(),
                    if loaded {
                        ModelLoadState::Loaded
                    } else {
                        ModelLoadState::Unloaded
                    },
                );
            }
        }
    }

    fn apply_models_listed(&mut self, models: Vec<ModelInfo>) {
        self.models = models;
        for model in &mut self.models {
            match self.model_load_states.get(&model.id) {
                Some(ModelLoadState::Loading | ModelLoadState::Unloading) => {}
                _ => {
                    self.model_load_states.insert(
                        model.id.clone(),
                        if model.loaded {
                            ModelLoadState::Loaded
                        } else {
                            ModelLoadState::Unloaded
                        },
                    );
                }
            }
        }

        if let ProviderHealthState::Connected(status) = &mut self.health {
            for model in &self.models {
                let already_present = status
                    .loaded_models
                    .iter()
                    .any(|entry| entry.model_id == model.id);
                if model.loaded && !already_present {
                    status.loaded_models.push(LoadedModelInfo {
                        model_id: model.id.clone(),
                        recipe: model.recipe.clone(),
                        backend: model.backend.clone(),
                        device: None,
                        model_type: None,
                    });
                } else if !model.loaded && already_present {
                    status
                        .loaded_models
                        .retain(|entry| entry.model_id != model.id);
                }
            }
        }
    }

    fn apply_model_load_state(&mut self, model_id: Option<ModelId>, state: ModelLoadState) {
        match model_id {
            Some(id) => {
                match &state {
                    ModelLoadState::Loaded => {
                        for model in &mut self.models {
                            if model.id == id {
                                model.loaded = true;
                            }
                        }
                        if let ProviderHealthState::Connected(status) = &mut self.health
                            && !status.loaded_models.iter().any(|m| m.model_id == id)
                        {
                            let listed = self.models.iter().find(|m| m.id == id);
                            status.loaded_models.push(LoadedModelInfo {
                                model_id: id.clone(),
                                recipe: listed.and_then(|m| m.recipe.clone()),
                                backend: listed.and_then(|m| m.backend.clone()),
                                device: None,
                                model_type: None,
                            });
                        }
                    }
                    ModelLoadState::Unloaded => {
                        for model in &mut self.models {
                            if model.id == id {
                                model.loaded = false;
                            }
                        }
                        if let ProviderHealthState::Connected(status) = &mut self.health {
                            status.loaded_models.retain(|m| m.model_id != id);
                        }
                    }
                    ModelLoadState::Loading
                    | ModelLoadState::Unloading
                    | ModelLoadState::Failed(_) => {}
                }
                self.model_load_states.insert(id, state);
            }
            None => match &state {
                ModelLoadState::Unloading => {
                    self.unloading_all = true;
                }
                ModelLoadState::Unloaded => {
                    self.unloading_all = false;
                    for model in &mut self.models {
                        model.loaded = false;
                        self.model_load_states
                            .insert(model.id.clone(), ModelLoadState::Unloaded);
                    }
                    if let ProviderHealthState::Connected(status) = &mut self.health {
                        status.loaded_models.clear();
                    }
                }
                ModelLoadState::Failed(_) => {
                    self.unloading_all = false;
                    for entry in self.model_load_states.values_mut() {
                        if matches!(entry, ModelLoadState::Unloading) {
                            *entry = ModelLoadState::Loaded;
                        }
                    }
                }
                ModelLoadState::Loading | ModelLoadState::Loaded => {
                    self.unloading_all = false;
                }
            },
        }
    }
}

/// Lifecycle state of the Home M2 quick-inference turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum QuickStreamStatus {
    #[default]
    Idle,
    Streaming,
    Completed,
    Stopped,
    Failed(String),
}

/// Active or most-recent quick local inference response rendered on Home.
#[derive(Debug, Clone, PartialEq)]
pub struct QuickStreamState {
    pub conversation_id: Option<ConversationId>,
    pub message_id: Option<MessageId>,
    pub provider_id: Option<ProviderId>,
    pub model_id: Option<ModelId>,
    pub submitted_prompt: String,
    pub content: String,
    pub reasoning: String,
    pub reasoning_expanded: bool,
    pub status: QuickStreamStatus,
    pub stats: Option<InferenceStats>,
}

impl Default for QuickStreamState {
    fn default() -> Self {
        Self {
            conversation_id: None,
            message_id: None,
            provider_id: None,
            model_id: None,
            submitted_prompt: String::new(),
            content: String::new(),
            reasoning: String::new(),
            reasoning_expanded: true,
            status: QuickStreamStatus::Idle,
            stats: None,
        }
    }
}

impl QuickStreamState {
    fn matches_stream(&self, conversation_id: &ConversationId, message_id: &MessageId) -> bool {
        self.conversation_id.as_ref() == Some(conversation_id)
            && self
                .message_id
                .as_ref()
                .is_none_or(|active_msg| active_msg == message_id)
    }
}

/// Pending destructive confirmation dialog tracked by the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingConfirmation {
    ResetSettings,
    DeleteConversation {
        id: ConversationId,
        title: String,
    },
    DeleteMessage {
        conversation_id: ConversationId,
        message_id: MessageId,
    },
    DeleteModel {
        provider_id: ProviderId,
        model_id: ModelId,
    },
    DeleteProvider {
        provider_id: ProviderId,
        display_name: String,
    },
    DeleteAssistant {
        assistant_id: AssistantId,
        name: String,
    },
    DeleteMcpServer {
        server_id: McpServerId,
        name: String,
    },
    DeleteProject {
        project_id: ProjectId,
        name: String,
    },
    DeleteMemory {
        id: kestrel_core::memory::MemoryId,
        title: String,
    },
    DeleteDecision {
        id: kestrel_core::memory::DecisionId,
        title: String,
    },
    DeleteSkill {
        scope: SkillScope,
        slug: String,
    },
    DeletePromptTemplate {
        template_id: PromptTemplateId,
        name: String,
    },
}

/// Editable draft state for creating or updating a workspace [`ProjectRecord`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectDraft {
    pub editing_id: Option<ProjectId>,
    pub created_at: i64,
    pub archived: bool,
    pub name: String,
    pub goal: String,
    pub instructions: String,
    pub root_dir: String,
    pub default_provider_id: Option<ProviderId>,
    pub default_model_id: Option<ModelId>,
    pub show_more_options: bool,
    pub validation_error: Option<String>,
}

impl ProjectDraft {
    #[must_use]
    pub fn from_record(project: &ProjectRecord) -> Self {
        let has_extra = !project.goal.trim().is_empty()
            || !project.instructions.trim().is_empty()
            || project.default_model_id.is_some();
        Self {
            editing_id: Some(project.id.clone()),
            created_at: project.created_at,
            archived: project.archived,
            name: project.name.clone(),
            goal: project.goal.clone(),
            instructions: project.instructions.clone(),
            root_dir: project.root_dir.clone().unwrap_or_default(),
            default_provider_id: project.default_provider_id.clone(),
            default_model_id: project.default_model_id.clone(),
            show_more_options: has_extra,
            validation_error: None,
        }
    }

    pub fn into_record(&self, now: i64) -> Result<ProjectRecord, String> {
        let id = self.editing_id.clone().unwrap_or_else(ProjectId::new_ulid);
        let created_at = if self.created_at > 0 {
            self.created_at
        } else {
            now
        };
        let root_dir = if self.root_dir.trim().is_empty() {
            None
        } else {
            Some(self.root_dir.trim().to_owned())
        };
        let record = ProjectRecord {
            id,
            name: self.name.trim().to_owned(),
            goal: self.goal.trim().to_owned(),
            instructions: self.instructions.clone(),
            root_dir,
            default_provider_id: self.default_provider_id.clone(),
            default_model_id: self.default_model_id.clone(),
            archived: self.archived,
            created_at,
            updated_at: now,
        };
        record.validate().map_err(|e| e.to_string())?;
        Ok(record)
    }
}

/// Editable draft state for creating or updating a local stdio [`McpServerConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerDraft {
    pub editing_id: Option<McpServerId>,
    pub created_at: i64,
    pub name: String,
    pub command: String,
    pub args_text: String,
    pub env_text: String,
    pub enabled: bool,
    pub validation_error: Option<String>,
}

impl Default for McpServerDraft {
    fn default() -> Self {
        Self {
            editing_id: None,
            created_at: 0,
            name: String::new(),
            command: String::new(),
            args_text: String::new(),
            env_text: String::new(),
            enabled: true,
            validation_error: None,
        }
    }
}

impl McpServerDraft {
    #[must_use]
    pub fn from_config(cfg: &McpServerConfig) -> Self {
        let env_text = cfg
            .env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            editing_id: Some(cfg.id.clone()),
            created_at: cfg.created_at,
            name: cfg.name.clone(),
            command: cfg.command.clone(),
            args_text: cfg.args.join("\n"),
            env_text,
            enabled: cfg.enabled,
            validation_error: None,
        }
    }

    pub fn into_config(&self, now: i64) -> Result<McpServerConfig, String> {
        let args: Vec<String> = self
            .args_text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let mut env = BTreeMap::new();
        for line in self.env_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                return Err(format!(
                    "Environment entry '{trimmed}' must use KEY=VALUE or KEY=env:VAR_NAME format."
                ));
            };
            let key = k.trim();
            if key.is_empty() {
                return Err("Environment variable name must not be empty.".to_owned());
            }
            env.insert(key.to_owned(), v.trim().to_owned());
        }
        let id = self
            .editing_id
            .clone()
            .unwrap_or_else(McpServerId::new_ulid);
        let created_at = if self.created_at > 0 {
            self.created_at
        } else {
            now
        };
        let cfg = McpServerConfig {
            id,
            name: self.name.trim().to_owned(),
            command: self.command.trim().to_owned(),
            args,
            env,
            enabled: self.enabled,
            created_at,
            updated_at: now,
        };
        cfg.validate().map_err(|e| e.to_string())?;
        Ok(cfg)
    }
}

/// Editable draft state for creating or updating a reusable [`AssistantProfile`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssistantDraft {
    pub editing_id: Option<AssistantId>,
    pub created_at: i64,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    pub default_provider_id: Option<ProviderId>,
    pub default_model_id: Option<ModelId>,
    pub temperature: String,
    pub top_p: String,
    pub max_tokens: String,
    pub validation_error: Option<String>,
}

impl AssistantDraft {
    #[must_use]
    pub fn from_profile(profile: &AssistantProfile) -> Self {
        Self {
            editing_id: Some(profile.id.clone()),
            created_at: profile.created_at,
            name: profile.name.clone(),
            description: profile.description.clone(),
            system_prompt: profile.system_prompt.clone(),
            default_provider_id: profile.default_provider_id.clone(),
            default_model_id: profile.default_model_id.clone(),
            temperature: profile
                .params
                .temperature
                .map(|v| format!("{v}"))
                .unwrap_or_default(),
            top_p: profile
                .params
                .top_p
                .map(|v| format!("{v}"))
                .unwrap_or_default(),
            max_tokens: profile
                .params
                .max_tokens
                .map(|v| v.to_string())
                .unwrap_or_default(),
            validation_error: None,
        }
    }
}

/// UI-cached wrapper for a persisted or actively streaming message node.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageUiEntry {
    pub message: Message,
    pub content_revision: u64,
    pub reasoning_expanded: bool,
}

impl MessageUiEntry {
    /// Wraps a persisted [`Message`] with initial revision `1`.
    #[must_use]
    pub fn from_message(message: Message) -> Self {
        Self {
            message,
            content_revision: 1,
            reasoning_expanded: false,
        }
    }
}

/// UI state for the `Ctrl+K` Quick Search & Command modal backed by SQLite FTS5.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickSearchState {
    pub open: bool,
    pub query: String,
    pub last_dispatched_query: String,
    pub pending_debounce_until_ms: Option<u64>,
    pub next_request_id: u64,
    pub latest_request_id: u64,
    pub hits: Vec<SearchHit>,
    pub selected_index: usize,
    pub focus_input_requested: bool,
    pub loading: bool,
}

/// Staged attachment (image or document) awaiting submission in the chat composer (zero disk I/O).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedImageUi {
    pub filename: String,
    pub source: StagedImageSource,
    pub size_bytes: Option<u64>,
    pub mime_type: Option<String>,
    pub is_image: bool,
}

/// UI cache for the currently open conversation thread and composer controls.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveConversationState {
    pub conversation: Option<ConversationRecord>,
    pub pending_assistant_id: Option<AssistantId>,
    pub pending_plan_mode: bool,
    pub ephemeral: bool,
    pub branch_siblings: BTreeMap<MessageId, MessageBranchInfo>,
    pub attachments: BTreeMap<MessageId, Vec<ImageAttachment>>,
    pub ephemeral_attachments: BTreeMap<MessageId, Vec<(String, ImagePart)>>,
    pub staged_images: Vec<StagedImageUi>,
    pub attach_popover_open: bool,
    pub attach_path_draft: String,
    pub messages: Vec<MessageUiEntry>,
    pub composer_text: String,
    pub editing_message: Option<(MessageId, String)>,
    pub renaming_title: Option<String>,
    pub system_prompt_draft: String,
    pub params_draft: SamplingParams,
    pub temperature_draft: String,
    pub top_p_draft: String,
    pub max_tokens_draft: String,
    pub params_validation_error: Option<String>,
    pub params_drawer_open: bool,
    pub model_picker_open: bool,
    pub sticky_scroll: bool,
    pub pending_scroll_to_bottom: bool,
    pub jump_to_bottom_visible: bool,
    pub last_turn_tokens: Option<u32>,
    pub known_context_length: Option<u32>,
    /// Per-turn Context Engine observability snapshots for the active conversation.
    pub context_history: Vec<ContextAssemblyReport>,
    pub focus_composer_requested: bool,
    pub focus_rename_requested: bool,
    pub focus_edit_requested: bool,
}

impl Default for ActiveConversationState {
    fn default() -> Self {
        Self {
            conversation: None,
            pending_assistant_id: None,
            pending_plan_mode: false,
            ephemeral: false,
            branch_siblings: BTreeMap::new(),
            attachments: BTreeMap::new(),
            ephemeral_attachments: BTreeMap::new(),
            staged_images: Vec::new(),
            attach_popover_open: false,
            attach_path_draft: String::new(),
            messages: Vec::new(),
            composer_text: String::new(),
            editing_message: None,
            renaming_title: None,
            system_prompt_draft: String::new(),
            params_draft: SamplingParams::default(),
            temperature_draft: String::new(),
            top_p_draft: String::new(),
            max_tokens_draft: String::new(),
            params_validation_error: None,
            params_drawer_open: false,
            model_picker_open: false,
            sticky_scroll: true,
            pending_scroll_to_bottom: false,
            jump_to_bottom_visible: false,
            last_turn_tokens: None,
            known_context_length: None,
            context_history: Vec::new(),
            focus_composer_requested: false,
            focus_rename_requested: false,
            focus_edit_requested: false,
        }
    }
}

impl ActiveConversationState {
    fn sync_drafts_from_conversation(&mut self, conv: &ConversationRecord) {
        self.system_prompt_draft = conv.system_prompt.clone();
        self.params_draft = conv.params.clone();
        self.temperature_draft = format_opt_f32(conv.params.temperature);
        self.top_p_draft = format_opt_f32(conv.params.top_p);
        self.max_tokens_draft = format_opt_u32(conv.params.max_tokens);
        self.params_validation_error = None;
    }

    fn refresh_last_turn_tokens(&mut self) {
        self.last_turn_tokens = self
            .messages
            .iter()
            .rev()
            .find_map(|entry| entry.message.usage)
            .and_then(|usage| {
                usage.total_tokens.or_else(|| {
                    match (usage.prompt_tokens, usage.completion_tokens) {
                        (Some(p), Some(c)) => p.checked_add(c),
                        (Some(p), None) => Some(p),
                        (None, Some(c)) => Some(c),
                        (None, None) => None,
                    }
                })
            });
    }
}

/// Cached passive UI view state hydrated exclusively from `kestrel-core` events.
#[derive(Debug, Clone, PartialEq)]
pub struct UiViewState {
    pub settings: AppSettings,
    pub conversations: Vec<ConversationSummary>,
    pub active_view: ActiveView,
    pub active_chat: ActiveConversationState,
    pub error_banner: Option<String>,
    pub confirm_reset_open: bool,
    pub pending_confirmation: Option<PendingConfirmation>,
    pub initial_state_loaded: bool,
    pub shutdown_complete: bool,
    pub last_settings_tab: SettingsTab,
    pub providers: BTreeMap<ProviderId, ProviderUiState>,
    pub active_provider_id: Option<ProviderId>,
    pub new_provider_draft: Option<ProviderUiState>,
    pub models_selected_provider_id: Option<ProviderId>,
    pub unconfigured_base_url: String,
    pub unconfigured_api_prefix: String,
    pub unconfigured_validation_error: Option<String>,
    pub selected_model: Option<(ProviderId, ModelId)>,
    pub prompt_draft: String,
    pub quick_stream: QuickStreamState,
    pub streaming_conversations: HashMap<ConversationId, MessageId>,
    pub sidebar_renaming: Option<(ConversationId, String)>,
    pub focus_sidebar_rename_requested: bool,
    pub inference_system_prompt_draft: String,
    pub inference_temperature_draft: String,
    pub inference_top_p_draft: String,
    pub inference_max_tokens_draft: String,
    pub inference_validation_error: Option<String>,
    pub models_filter: ModelsFilterTab,
    pub models_search_query: String,
    pub hf_install_open: bool,
    pub hf_repo_input: String,
    pub hf_quant_input: String,
    pub hf_recipe_input: String,
    pub hf_custom_name_input: String,
    pub hf_mmproj_input: String,
    pub hf_inspecting: bool,
    pub hf_inspected_repo: Option<String>,
    pub hf_variants_info: Option<kestrel_core::domain::PullVariantsInfo>,
    pub hf_selected_variant_idx: usize,
    pub hf_install_error: Option<String>,
    pub active_pulls: BTreeMap<(ProviderId, ModelId), ModelPullUiState>,
    pub reload_required_models: HashSet<(ProviderId, ModelId)>,
    pub model_capability_overrides:
        HashMap<(ProviderId, ModelId), (ModelCapabilityOverrides, Option<u32>)>,
    pub model_options_drawer: Option<ModelOptionsDrawerState>,
    pub hardware: HardwareUiState,
    pub quick_search: QuickSearchState,
    pub last_submitted_prompt: Option<String>,
    pub assistants: Vec<AssistantProfile>,
    pub assistant_draft: Option<AssistantDraft>,
    pub projects: Vec<ProjectRecord>,
    pub active_project_id: Option<ProjectId>,
    pub show_archived_projects: bool,
    pub show_archived_conversations: bool,
    pub project_files: BTreeMap<ProjectId, Vec<ProjectFileRecord>>,
    pub workspace_entries: BTreeMap<(ProjectId, String), Result<Vec<String>, String>>,
    pub workspace_file_previews: BTreeMap<(ProjectId, String), Result<String, String>>,
    pub workspace_directories_loading: HashSet<(ProjectId, String)>,
    pub workspace_files_loading: HashSet<(ProjectId, String)>,
    pub agent_panel_open: bool,
    pub agent_panel_tab: AgentPanelTab,
    pub workspace_browser_path: String,
    pub workspace_selected_file: Option<(ProjectId, String)>,
    pub project_draft: Option<ProjectDraft>,
    pub project_file_path_draft: BTreeMap<ProjectId, String>,
    pub open_session_tabs: Vec<ConversationId>,
    pub background_jobs: Vec<BackgroundJobRecord>,
    pub jobs_drawer_open: bool,
    pub context_inspector_open: bool,
    pub context_inspector_turn_index: Option<usize>,
    pub skills: Vec<SkillRecord>,
    pub prompt_templates: Vec<PromptTemplateRecord>,
    pub skill_draft: Option<SkillDraft>,
    pub skill_install_path_draft: String,
    pub skill_install_to_project: bool,
    pub skill_reference_preview: Option<(SkillId, String, String)>,
    pub template_draft: Option<PromptTemplateDraft>,
    pub template_apply_modal: Option<TemplateApplyModalState>,
    pub staged_edits: Vec<StagedEdit>,
    pub staged_diff_selected_edit: Option<StagedEditId>,
    pub staged_diffs_modal_open: bool,
    pub diff_view_mode: DiffViewMode,
    pub permission_audit_events: Vec<PermissionAuditEvent>,
    /// When `Some(project_id)`, displays the explicit Full Access confirmation modal for that scope.
    pub pending_full_access_confirm: Option<Option<ProjectId>>,
    /// Collapsible `WORKSPACE` sidebar group (defaults to collapsed in Simple Mode, expanded in Advanced Mode).
    pub sidebar_workspace_expanded: bool,
    /// Active tab inside the unified `Assistants & Models` Workspace view.
    pub assistants_view_tab: AssistantsViewTab,
    pub assistant_search_query: String,
    pub knowledge_search_query: String,
    pub prompt_search_query: String,
    pub tool_search_query: String,
    pub selected_tool_name: Option<String>,
    /// Expanded accordion section keys inside the 9-section Assistant Editor.
    pub assistant_editor_expanded: HashSet<String>,
    /// Active inner tab inside the M12 `Learn` interactive sidebar.
    pub learn_sidebar_tab: LearnSidebarTab,
    /// Active screen inside `ActiveView::Learn` (`Home` vs `Workspace`).
    pub learn_view_mode: LearnViewMode,
    /// Hydrated Study Notebooks displayed on `Learn Home`.
    pub learn_notebooks: Vec<kestrel_core::learn::LearnNotebookSnapshot>,
    /// Total pending SM-2 flashcards across all Study Notebooks.
    pub learn_total_due_flashcards: usize,
    pub learn_notebooks_loaded: bool,
    pub learn_search_query: String,
    pub learn_create_mode: Option<LearnCreateMode>,
    pub learn_create_topic: String,
    pub learn_create_sources: Vec<PathBuf>,
    pub learn_output_language: kestrel_core::learn::LearnLanguage,
    pub learn_confirm_delete: Option<kestrel_core::plan_mode::PlanId>,
    pub learn_sources_drawer_open: bool,
    pub learn_selected_lesson_id: Option<String>,
    pub learn_map_zoom: f32,
    pub learn_map_pan: [f32; 2],
    pub learn_quiz_idx: usize,
    pub learn_quiz_score: usize,
    pub learn_quiz_selected: Option<usize>,
    pub learn_quiz_feedback: Option<(bool, String)>,
    pub learn_hint_level: Option<kestrel_core::learn::HintLevel>,
    pub learn_hint_message: Option<String>,
    pub learn_exercise_answer_draft: String,
    pub learn_tutor_draft: String,
    pub learn_audio_playing: bool,
    pub learn_audio_progress: f32,
    pub learn_audio_speed: f32,
    pub learn_audio_show_transcript: bool,
    /// Feedback banner inside `Learn Workspace` (e.g. after clicking `Gerar Material`).
    pub learn_status_notice: Option<String>,
    /// Set when the user creates a notebook with attached sources so the Study Pack auto-generates on open.
    pub learn_auto_generate_on_open: bool,
    pub learn_pending_auto_generate: bool,
    // M14 Deep Research session state (Option A inline in Chat / Project Workbench).
    pub research_sessions: Vec<kestrel_core::research::ResearchSessionRecord>,
    pub research_report_preview_id: Option<kestrel_core::research::ResearchSessionId>,
    pub research_status_notice: Option<String>,
    pub dismissed_research_ids: HashSet<kestrel_core::research::ResearchSessionId>,
    // M13 Persistent & Episodic Memory inspector state.
    pub memory_view_tab: MemoryViewTab,
    pub memory_scope_tab: MemoryScopeTab,
    pub memory_search_query: String,
    pub memory_loaded_once: bool,
    pub memories: Vec<kestrel_core::memory::MemoryRecord>,
    pub decisions: Vec<kestrel_core::memory::DecisionRecord>,
    pub pending_memory_candidates: Vec<kestrel_core::memory::MemoryCandidate>,
    pub last_auto_saved_memory: Option<kestrel_core::memory::MemoryRecord>,
    pub last_memory_audit: Option<kestrel_core::memory_audit_markdown::MemoryAuditReport>,
    pub memory_status_notice: Option<String>,
    pub memory_draft_title: String,
    pub memory_draft_content: String,
    pub memory_draft_global: bool,
    pub memory_draft_pinned: bool,
    pub memory_draft_category: kestrel_core::memory::MemoryCategory,
    pub memory_editing_id: Option<kestrel_core::memory::MemoryId>,
    pub memory_edit_title: String,
    pub memory_edit_content: String,
    pub memory_edit_category: kestrel_core::memory::MemoryCategory,
    pub decision_draft_title: String,
    pub decision_draft_summary: String,
    pub decision_draft_rationale: String,
    pub decision_superseding_id: Option<kestrel_core::memory::DecisionId>,
    pub supersede_draft_title: String,
    pub supersede_draft_summary: String,
    pub supersede_draft_rationale: String,
    /// Draft `#RRGGBB` input for custom accent color in `Settings → Appearance` (`Task 97440`).
    pub accent_hex_draft: String,
    /// Draft fields for `Settings → General → Web search` (API keys never stored on disk).
    pub web_search_backend: kestrel_core::web_tools::WebSearchBackendKind,
    pub web_search_endpoint_draft: String,
    pub web_search_allow_http: bool,
    pub web_search_secret_mode: ProviderSecretMode,
    pub web_search_secret_value: String,
    pub web_search_status_notice: Option<String>,
    pub learn_generating_material: bool,
    pub learn_guide_expanded: bool,
    /// Active in-session Study Pack generated from the locked `SourceScope`.
    pub learn_study_pack: Option<kestrel_core::learn::StudyPack>,
    pub learn_active_flashcard_idx: usize,
    pub learn_flashcard_flipped: bool,
    pub learn_widget_slider_value: f32,
    pub learn_audio_overview: Option<kestrel_core::learn::AudioOverviewResult>,
    pub learn_topic_draft: String,
    pub goal_contracts: BTreeMap<ConversationId, GoalContract>,
    pub goal_drift: BTreeMap<ConversationId, DriftReport>,
    pub goal_omissions: BTreeMap<ConversationId, OmissionReport>,
    pub agent_tasks: BTreeMap<AgentTaskId, AgentTaskProjection>,
    pub agent_task_order: Vec<AgentTaskId>,
    pub expanded_activity_tasks: HashSet<AgentTaskId>,
    pub session_resources: BTreeMap<ResourceId, Resource>,
    pub open_resource_previews: Vec<ResourcePreviewPayload>,
    pub active_preview_resource_id: Option<ResourceId>,
    pub preview_section_index: usize,
    pub preview_sheet_index: usize,
    pub project_workbench_tab: ProjectWorkbenchTab,
    pub workbench_project_id: Option<ProjectId>,
    pub artifact_versions_by_project: BTreeMap<ProjectId, Vec<ArtifactVersionRecord>>,
    pub artifact_category_filter: Option<ArtifactCategory>,
    pub artifact_session_only: bool,
    pub artifact_diff_view: Option<ArtifactDiffViewState>,
    pub artifact_export_format_draft: String,
    pub artifact_export_notice: Option<String>,
    pub execution_plans: BTreeMap<ConversationId, ExecutionPlan>,
    pub expanded_plan_steps: HashSet<String>,
    pub expanded_plan_dag_inspectors: HashSet<PlanId>,
    pub editing_plan_step: Option<(PlanId, String, String, String)>,
    pub plan_requirement_draft: String,
    pub plan_clarification_drafts: HashMap<String, String>,
    /// Active execution harness resolved per conversation (`Task 96410`).
    pub active_harnesses: BTreeMap<ConversationId, HarnessId>,
    /// Whether the active harness was explicitly chosen by the user toggle vs auto-routed.
    pub harness_explicit: BTreeMap<ConversationId, bool>,
    pub managed_runtime: Option<ManagedRuntimeStatus>,
    pub host_hardware: HostHardwareProfile,
    pub mcp_servers: Vec<McpServerConfig>,
    pub mcp_statuses: BTreeMap<McpServerId, McpServerStatus>,
    pub mcp_draft: Option<McpServerDraft>,
    pub pending_tool_approvals: Vec<PendingToolApproval>,
    pub tool_activity: BTreeMap<(ConversationId, String), ToolActivityView>,
    pub tool_activity_order: Vec<(ConversationId, String)>,
    pub expanded_tool_messages: HashSet<MessageId>,
    pub pending_export_copy: Option<(ExportFormat, String)>,
    pub export_status_notice: Option<String>,
    pub backup_export_path_draft: String,
    pub backup_import_path_draft: String,
    pub backup_import_json_draft: String,
    ephemeral_stream_ids: HashSet<ConversationId>,
    hardware_telemetry_active: bool,
    pending_stream_deltas: HashMap<(ConversationId, MessageId), (String, String)>,
    last_viewport_size: Option<[f32; 2]>,
    pending_window_size: Option<[f32; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityView {
    pub server_name: String,
    pub tool_name: String,
    pub action_summary: String,
    pub phase: ToolActivityPhase,
}

impl Default for UiViewState {
    fn default() -> Self {
        Self {
            settings: AppSettings::default(),
            conversations: Vec::new(),
            active_view: ActiveView::default(),
            active_chat: ActiveConversationState::default(),
            error_banner: None,
            confirm_reset_open: false,
            pending_confirmation: None,
            initial_state_loaded: false,
            shutdown_complete: false,
            last_settings_tab: SettingsTab::default(),
            providers: BTreeMap::new(),
            active_provider_id: None,
            new_provider_draft: None,
            models_selected_provider_id: None,
            unconfigured_base_url: DEFAULT_LEMONADE_BASE_URL.to_owned(),
            unconfigured_api_prefix: DEFAULT_LEMONADE_API_PREFIX.to_owned(),
            unconfigured_validation_error: None,
            selected_model: None,
            prompt_draft: String::new(),
            quick_stream: QuickStreamState::default(),
            streaming_conversations: HashMap::new(),
            sidebar_renaming: None,
            focus_sidebar_rename_requested: false,
            inference_system_prompt_draft: String::new(),
            inference_temperature_draft: String::new(),
            inference_top_p_draft: String::new(),
            inference_max_tokens_draft: String::new(),
            inference_validation_error: None,
            models_filter: ModelsFilterTab::default(),
            models_search_query: String::new(),
            hf_install_open: false,
            hf_repo_input: String::new(),
            hf_quant_input: String::new(),
            hf_recipe_input: String::new(),
            hf_custom_name_input: String::new(),
            hf_mmproj_input: String::new(),
            hf_inspecting: false,
            hf_inspected_repo: None,
            hf_variants_info: None,
            hf_selected_variant_idx: 0,
            hf_install_error: None,
            active_pulls: BTreeMap::new(),
            reload_required_models: HashSet::new(),
            model_capability_overrides: HashMap::new(),
            model_options_drawer: None,
            hardware: HardwareUiState::default(),
            quick_search: QuickSearchState::default(),
            last_submitted_prompt: None,
            assistants: Vec::new(),
            assistant_draft: None,
            projects: Vec::new(),
            active_project_id: None,
            show_archived_projects: false,
            show_archived_conversations: false,
            project_files: BTreeMap::new(),
            workspace_entries: BTreeMap::new(),
            workspace_file_previews: BTreeMap::new(),
            workspace_directories_loading: HashSet::new(),
            workspace_files_loading: HashSet::new(),
            agent_panel_open: false,
            agent_panel_tab: AgentPanelTab::Activity,
            sidebar_workspace_expanded: false,
            assistants_view_tab: AssistantsViewTab::default(),
            assistant_search_query: String::new(),
            knowledge_search_query: String::new(),
            prompt_search_query: String::new(),
            tool_search_query: String::new(),
            selected_tool_name: None,
            assistant_editor_expanded: ["identity", "model"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            learn_sidebar_tab: LearnSidebarTab::default(),
            learn_view_mode: LearnViewMode::default(),
            learn_notebooks: Vec::new(),
            learn_total_due_flashcards: 0,
            learn_notebooks_loaded: false,
            learn_search_query: String::new(),
            learn_create_mode: None,
            learn_create_topic: String::new(),
            learn_create_sources: Vec::new(),
            learn_output_language: kestrel_core::learn::LearnLanguage::default(),
            learn_confirm_delete: None,
            learn_sources_drawer_open: false,
            learn_selected_lesson_id: None,
            learn_map_zoom: 1.0,
            learn_map_pan: [0.0, 0.0],
            learn_quiz_idx: 0,
            learn_quiz_score: 0,
            learn_quiz_selected: None,
            learn_quiz_feedback: None,
            learn_hint_level: None,
            learn_hint_message: None,
            learn_exercise_answer_draft: String::new(),
            learn_tutor_draft: String::new(),
            learn_audio_playing: false,
            learn_audio_progress: 0.0,
            learn_audio_speed: 1.0,
            learn_audio_show_transcript: false,
            learn_status_notice: None,
            learn_auto_generate_on_open: false,
            learn_pending_auto_generate: false,
            research_sessions: Vec::new(),
            research_report_preview_id: None,
            research_status_notice: None,
            dismissed_research_ids: HashSet::new(),
            memory_view_tab: MemoryViewTab::Memories,
            memory_scope_tab: MemoryScopeTab::All,
            memory_search_query: String::new(),
            memory_loaded_once: false,
            memories: Vec::new(),
            decisions: Vec::new(),
            pending_memory_candidates: Vec::new(),
            last_auto_saved_memory: None,
            last_memory_audit: None,
            memory_status_notice: None,
            memory_draft_title: String::new(),
            memory_draft_content: String::new(),
            memory_draft_global: true,
            memory_draft_pinned: false,
            memory_draft_category: kestrel_core::memory::MemoryCategory::Preference,
            memory_editing_id: None,
            memory_edit_title: String::new(),
            memory_edit_content: String::new(),
            memory_edit_category: kestrel_core::memory::MemoryCategory::Preference,
            decision_draft_title: String::new(),
            decision_draft_summary: String::new(),
            decision_draft_rationale: String::new(),
            decision_superseding_id: None,
            supersede_draft_title: String::new(),
            supersede_draft_summary: String::new(),
            supersede_draft_rationale: String::new(),
            accent_hex_draft: String::new(),
            web_search_backend: kestrel_core::web_tools::WebSearchBackendKind::Exa,
            web_search_endpoint_draft: "https://mcp.exa.ai/mcp".to_owned(),
            web_search_allow_http: false,
            web_search_secret_mode: ProviderSecretMode::None,
            web_search_secret_value: String::new(),
            web_search_status_notice: None,
            learn_generating_material: false,
            learn_guide_expanded: false,
            learn_study_pack: None,
            learn_active_flashcard_idx: 0,
            learn_flashcard_flipped: false,
            learn_widget_slider_value: 0.5,
            learn_audio_overview: None,
            learn_topic_draft: String::new(),
            workspace_browser_path: ".".into(),
            workspace_selected_file: None,
            project_draft: None,
            project_file_path_draft: BTreeMap::new(),
            open_session_tabs: Vec::new(),
            background_jobs: Vec::new(),
            jobs_drawer_open: false,
            context_inspector_open: false,
            context_inspector_turn_index: None,
            skills: Vec::new(),
            prompt_templates: Vec::new(),
            skill_draft: None,
            skill_install_path_draft: String::new(),
            skill_install_to_project: false,
            skill_reference_preview: None,
            template_draft: None,
            template_apply_modal: None,
            staged_edits: Vec::new(),
            staged_diff_selected_edit: None,
            staged_diffs_modal_open: false,
            diff_view_mode: DiffViewMode::SideBySide,
            permission_audit_events: Vec::new(),
            pending_full_access_confirm: None,
            goal_contracts: BTreeMap::new(),
            goal_drift: BTreeMap::new(),
            goal_omissions: BTreeMap::new(),
            agent_tasks: BTreeMap::new(),
            agent_task_order: Vec::new(),
            expanded_activity_tasks: HashSet::new(),
            session_resources: BTreeMap::new(),
            open_resource_previews: Vec::new(),
            active_preview_resource_id: None,
            preview_section_index: 0,
            preview_sheet_index: 0,
            project_workbench_tab: ProjectWorkbenchTab::Artifacts,
            workbench_project_id: None,
            artifact_versions_by_project: BTreeMap::new(),
            artifact_category_filter: None,
            artifact_session_only: false,
            artifact_diff_view: None,
            artifact_export_format_draft: "pdf".to_owned(),
            artifact_export_notice: None,
            execution_plans: BTreeMap::new(),
            expanded_plan_steps: HashSet::new(),
            expanded_plan_dag_inspectors: HashSet::new(),
            editing_plan_step: None,
            plan_requirement_draft: String::new(),
            plan_clarification_drafts: HashMap::new(),
            active_harnesses: BTreeMap::new(),
            harness_explicit: BTreeMap::new(),
            managed_runtime: None,
            host_hardware: HostHardwareProfile::default(),
            mcp_servers: Vec::new(),
            mcp_statuses: BTreeMap::new(),
            mcp_draft: None,
            pending_tool_approvals: Vec::new(),
            tool_activity: BTreeMap::new(),
            tool_activity_order: Vec::new(),
            expanded_tool_messages: HashSet::new(),
            pending_export_copy: None,
            export_status_notice: None,
            backup_export_path_draft: String::new(),
            backup_import_path_draft: String::new(),
            backup_import_json_draft: String::new(),
            ephemeral_stream_ids: HashSet::new(),
            hardware_telemetry_active: false,
            pending_stream_deltas: HashMap::new(),
            last_viewport_size: None,
            pending_window_size: None,
        }
    }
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

    /// Applies an ordered coalesced stream delta into the active conversation and quick-stream caches.
    pub fn apply_stream_delta(&mut self, delta: &StreamDelta) {
        if delta.is_empty() {
            return;
        }

        let mut applied = false;

        if self
            .active_chat
            .conversation
            .as_ref()
            .is_some_and(|c| c.id == delta.conversation_id)
            && let Some(entry) = self
                .active_chat
                .messages
                .iter_mut()
                .find(|m| m.message.id == delta.message_id)
        {
            if !delta.content_append.is_empty() {
                entry.message.content.push_str(&delta.content_append);
                entry.content_revision = entry.content_revision.saturating_add(1);
            }
            if !delta.reasoning_append.is_empty() {
                entry
                    .message
                    .reasoning
                    .get_or_insert_with(String::new)
                    .push_str(&delta.reasoning_append);
                entry.content_revision = entry.content_revision.saturating_add(1);
            }
            applied = true;
        }

        if self
            .quick_stream
            .matches_stream(&delta.conversation_id, &delta.message_id)
        {
            if self.quick_stream.message_id.is_none() {
                self.quick_stream.message_id = Some(delta.message_id.clone());
            }
            self.quick_stream.content.push_str(&delta.content_append);
            self.quick_stream
                .reasoning
                .push_str(&delta.reasoning_append);
            applied = true;
        }

        if applied {
            return;
        }

        // Do not accumulate background deltas for streams that have already started;
        // switching back to that conversation loads the authoritative live buffer from AppCore.
        if self
            .streaming_conversations
            .contains_key(&delta.conversation_id)
        {
            return;
        }

        // Buffer deltas for a stream whose MessagePersisted/GenerationStarted arrives later in the same frame.
        let entry = self
            .pending_stream_deltas
            .entry((delta.conversation_id.clone(), delta.message_id.clone()))
            .or_default();
        entry.0.push_str(&delta.content_append);
        entry.1.push_str(&delta.reasoning_append);
    }

    /// Number of buffered pre-registration stream delta entries (diagnostic/test helper).
    #[must_use]
    pub fn pending_stream_deltas_len(&self) -> usize {
        self.pending_stream_deltas.len()
    }

    /// Folds a mandatory [`ControlEvent`] emitted by `AppCore` into UI state.
    pub fn apply_control_event(&mut self, event: ControlEvent) {
        match event {
            ControlEvent::InitialStateLoaded {
                settings,
                conversations,
                providers,
            } => {
                self.sync_inference_drafts_from_settings(&settings);
                self.sidebar_workspace_expanded = settings.advanced_mode;
                self.settings = settings;
                self.conversations = conversations;
                self.apply_initial_providers(providers);
                self.initial_state_loaded = true;
            }
            ControlEvent::SettingsUpdated(settings) => {
                self.sync_inference_drafts_from_settings(&settings);
                self.sync_web_search_draft_from_settings(&settings);
                self.sidebar_workspace_expanded = settings.advanced_mode;
                self.settings = settings;
            }
            ControlEvent::ProviderHealthUpdated {
                provider_id,
                status,
                unreachable_hint,
            } => {
                let entry = self.ensure_provider_entry(&provider_id);
                entry.probing = false;
                match status {
                    Ok(provider_status) => {
                        entry.sync_loaded_models_from_health(&provider_status);
                        entry.health = ProviderHealthState::Connected(provider_status);
                        if is_engine_connection_banner(self.error_banner.as_deref()) {
                            self.error_banner = None;
                        }
                    }
                    Err(message) => {
                        entry.health = ProviderHealthState::Error {
                            message,
                            unreachable_hint,
                        };
                    }
                }
            }
            ControlEvent::ModelsListed {
                provider_id,
                models,
            } => {
                let entry = self.ensure_provider_entry(&provider_id);
                entry.apply_models_listed(models);

                // Keep active chat's context gauge in sync when model options/capabilities update.
                let active_model_pair = self.selected_model.clone().or_else(|| {
                    self.active_chat
                        .conversation
                        .as_ref()
                        .and_then(|c| Some((c.provider_id.clone()?, c.model_id.clone()?)))
                });
                if let Some((active_pid, active_mid)) = active_model_pair
                    && active_pid == provider_id
                    && let Some(provider) = self.providers.get(&active_pid)
                    && let Some(model) = provider.models.iter().find(|m| m.id == active_mid)
                {
                    self.active_chat.known_context_length = model.capabilities.context_length;
                }

                if !self.is_streaming()
                    && !self.active_conversation_streaming()
                    && let Some((selected_pid, selected_mid)) = &self.selected_model
                    && selected_pid == &provider_id
                    && let Some(provider) = self.providers.get(selected_pid)
                    && !provider.models.iter().any(|m| &m.id == selected_mid)
                {
                    self.selected_model = None;
                }

                self.auto_select_single_installed_model_if_unselected();
            }
            ControlEvent::ModelLoadStateChanged {
                provider_id,
                model_id,
                state,
            } => {
                let is_unload_all_err =
                    model_id.is_none() && matches!(state, ModelLoadState::Failed(_));
                let err_msg = match &state {
                    ModelLoadState::Failed(msg) if is_unload_all_err => Some(msg.clone()),
                    _ => None,
                };
                if matches!(state, ModelLoadState::Loaded | ModelLoadState::Unloaded) {
                    match &model_id {
                        Some(mid) => {
                            self.reload_required_models
                                .remove(&(provider_id.clone(), mid.clone()));
                        }
                        None => {
                            self.reload_required_models
                                .retain(|(pid, _)| pid != &provider_id);
                        }
                    }
                }
                let entry = self.ensure_provider_entry(&provider_id);
                entry.apply_model_load_state(model_id, state);
                if let Some(msg) = err_msg {
                    self.error_banner = Some(msg);
                }
            }
            ControlEvent::ProviderConfigSaved(config) => {
                let id = config.id.clone();
                let disabled = !config.enabled;
                if self
                    .new_provider_draft
                    .as_ref()
                    .is_some_and(|draft| draft.config.id == id)
                {
                    self.new_provider_draft = None;
                    self.active_provider_id = Some(id.clone());
                }
                if let Some(existing) = self.providers.get_mut(&id) {
                    existing.config = config;
                    existing.sync_drafts_from_config();
                    existing.validation_error = None;
                    if disabled {
                        existing.probing = false;
                    }
                } else {
                    self.providers
                        .insert(id.clone(), ProviderUiState::from_config(config));
                }
                if disabled {
                    if self
                        .selected_model
                        .as_ref()
                        .is_some_and(|(pid, _)| pid == &id)
                    {
                        self.selected_model = None;
                    }
                    if self
                        .model_options_drawer
                        .as_ref()
                        .is_some_and(|d| d.provider_id == id)
                    {
                        self.model_options_drawer = None;
                    }
                    if self.models_selected_provider_id.as_ref() == Some(&id) {
                        self.models_selected_provider_id = None;
                    }
                }
                if self.active_provider_id.is_none() {
                    self.active_provider_id = Some(id);
                }
            }
            ControlEvent::ProviderDeleted { provider_id } => {
                self.providers.remove(&provider_id);
                self.active_pulls.retain(|(pid, _), _| pid != &provider_id);
                self.reload_required_models
                    .retain(|(pid, _)| pid != &provider_id);
                if self
                    .model_options_drawer
                    .as_ref()
                    .is_some_and(|d| d.provider_id == provider_id)
                {
                    self.model_options_drawer = None;
                }
                if self
                    .selected_model
                    .as_ref()
                    .is_some_and(|(pid, _)| pid == &provider_id)
                {
                    self.selected_model = None;
                }
                if self.active_provider_id.as_ref() == Some(&provider_id) {
                    self.active_provider_id = self
                        .providers
                        .values()
                        .find(|p| p.config.kind == ProviderKind::Lemonade)
                        .or_else(|| self.providers.values().next())
                        .map(|p| p.config.id.clone());
                }
                if self.models_selected_provider_id.as_ref() == Some(&provider_id) {
                    self.models_selected_provider_id = None;
                }
            }
            ControlEvent::GenerationStarted {
                conversation_id,
                message_id,
                provider_id,
                model_id,
            } => {
                self.streaming_conversations
                    .insert(conversation_id.clone(), message_id.clone());

                let buffered = self
                    .pending_stream_deltas
                    .remove(&(conversation_id.clone(), message_id.clone()));

                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    && let Some(entry) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message_id)
                {
                    entry.message.status = MessageStatus::Streaming;
                    if let Some((ref c, ref r)) = buffered {
                        if !c.is_empty() {
                            entry.message.content.push_str(c);
                            entry.content_revision = entry.content_revision.saturating_add(1);
                        }
                        if !r.is_empty() {
                            entry
                                .message
                                .reasoning
                                .get_or_insert_with(String::new)
                                .push_str(r);
                        }
                    }
                }

                let is_persisted_or_ephemeral = self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    || self.conversations.iter().any(|c| c.id == conversation_id)
                    || self.ephemeral_stream_ids.contains(&conversation_id);

                if self
                    .quick_stream
                    .matches_stream(&conversation_id, &message_id)
                {
                    self.quick_stream.message_id = Some(message_id);
                    self.quick_stream.provider_id = Some(provider_id);
                    self.quick_stream.model_id = Some(model_id);
                    self.quick_stream.status = QuickStreamStatus::Streaming;
                } else if self.active_chat.conversation.is_none() && !is_persisted_or_ephemeral {
                    self.quick_stream = QuickStreamState {
                        conversation_id: Some(conversation_id),
                        message_id: Some(message_id),
                        provider_id: Some(provider_id),
                        model_id: Some(model_id),
                        submitted_prompt: String::new(),
                        content: String::new(),
                        reasoning: String::new(),
                        reasoning_expanded: self.quick_stream.reasoning_expanded,
                        status: QuickStreamStatus::Streaming,
                        stats: None,
                    };
                }

                if let Some((content_chunk, reasoning_chunk)) = buffered
                    && self.quick_stream.status == QuickStreamStatus::Streaming
                {
                    self.quick_stream.content.push_str(&content_chunk);
                    self.quick_stream.reasoning.push_str(&reasoning_chunk);
                }
            }
            ControlEvent::GenerationCompleted {
                conversation_id,
                message_id,
            } => {
                self.streaming_conversations.remove(&conversation_id);
                self.ephemeral_stream_ids.remove(&conversation_id);
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation_id);
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    && let Some(entry) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message_id)
                {
                    entry.message.status = MessageStatus::Completed;
                }
                if self
                    .quick_stream
                    .matches_stream(&conversation_id, &message_id)
                {
                    self.quick_stream.message_id = Some(message_id);
                    self.quick_stream.status = QuickStreamStatus::Completed;
                }
            }
            ControlEvent::GenerationStopped {
                conversation_id,
                message_id,
            } => {
                self.streaming_conversations.remove(&conversation_id);
                self.ephemeral_stream_ids.remove(&conversation_id);
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation_id);
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    && let Some(entry) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message_id)
                {
                    entry.message.status = MessageStatus::Stopped;
                }
                if self
                    .quick_stream
                    .matches_stream(&conversation_id, &message_id)
                {
                    self.quick_stream.message_id = Some(message_id);
                    self.quick_stream.status = QuickStreamStatus::Stopped;
                }
            }
            ControlEvent::GenerationFailed {
                conversation_id,
                message_id,
                error,
            } => {
                self.streaming_conversations.remove(&conversation_id);
                self.ephemeral_stream_ids.remove(&conversation_id);
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation_id);
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    && let Some(entry) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message_id)
                {
                    entry.message.status = MessageStatus::Error;
                    if entry.message.error_message.is_none() {
                        entry.message.error_message = Some(error.clone());
                    }
                }
                if self
                    .quick_stream
                    .matches_stream(&conversation_id, &message_id)
                {
                    self.quick_stream.message_id = Some(message_id);
                    self.quick_stream.status = QuickStreamStatus::Failed(error.clone());
                }
                self.error_banner = Some(error);
            }
            ControlEvent::ContextAssembled {
                conversation_id,
                report,
            } => {
                let matches_active = self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    || self.active_chat.conversation.is_none();
                if matches_active {
                    const MAX_CONTEXT_HISTORY: usize = 32;
                    if self.active_chat.context_history.len() >= MAX_CONTEXT_HISTORY {
                        self.active_chat.context_history.remove(0);
                    }
                    self.active_chat.context_history.push(report);
                    self.context_inspector_turn_index =
                        Some(self.active_chat.context_history.len().saturating_sub(1));
                }
            }
            ControlEvent::GenerationStatsUpdated {
                conversation_id,
                message_id,
                stats,
            } => {
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    && let Some(entry) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message_id)
                {
                    let total = match (stats.prompt_tokens, stats.completion_tokens) {
                        (Some(p), Some(c)) => p.checked_add(c),
                        (Some(p), None) => Some(p),
                        (None, Some(c)) => Some(c),
                        (None, None) => None,
                    };
                    entry.message.usage = Some(TokenUsage {
                        prompt_tokens: stats.prompt_tokens,
                        completion_tokens: stats.completion_tokens,
                        total_tokens: total,
                        tokens_per_second: stats.tokens_per_second,
                    });
                    self.active_chat.refresh_last_turn_tokens();
                }
                if self
                    .quick_stream
                    .matches_stream(&conversation_id, &message_id)
                {
                    self.quick_stream.stats = Some(stats);
                }
            }
            ControlEvent::ConversationsUpdated(conversations) => {
                if let Some(active) = self.active_chat.conversation.as_mut()
                    && let Some(summary) = conversations.iter().find(|s| s.id == active.id)
                {
                    active.title.clone_from(&summary.title);
                    active.project_id.clone_from(&summary.project_id);
                    active.provider_id.clone_from(&summary.provider_id);
                    active.model_id.clone_from(&summary.model_id);
                    active
                        .active_leaf_message_id
                        .clone_from(&summary.active_leaf_message_id);
                    active.archived = summary.archived;
                    active.updated_at = summary.updated_at;
                }
                let valid_ids: HashSet<&ConversationId> =
                    conversations.iter().map(|c| &c.id).collect();
                self.open_session_tabs.retain(|id| valid_ids.contains(id));
                self.conversations = conversations;
            }
            ControlEvent::ConversationLoaded {
                conversation,
                messages,
            } => {
                let is_learn_conv = self
                    .learn_notebooks
                    .iter()
                    .any(|n| n.summary.conversation_id.as_ref() == Some(&conversation.id));
                if !is_learn_conv && !self.open_session_tabs.contains(&conversation.id) {
                    self.open_session_tabs.push(conversation.id.clone());
                    if self.open_session_tabs.len() > 12 {
                        self.open_session_tabs.remove(0);
                    }
                }
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation.id);
                let prev_project_id = self.effective_project_id().cloned();
                let next_project_id = conversation.project_id.clone();
                if prev_project_id != next_project_id {
                    self.reset_workspace_browser_for_project(next_project_id.as_ref());
                }
                let prev_conv = self.active_chat.conversation.as_ref();
                let same_conv = prev_conv.is_some_and(|c| c.id == conversation.id);
                if !same_conv {
                    self.open_resource_previews.clear();
                    self.active_preview_resource_id = None;
                }
                let params_unchanged = same_conv
                    && prev_conv.is_some_and(|prev| {
                        prev.system_prompt == conversation.system_prompt
                            && prev.params == conversation.params
                    });
                let prev_expanded: HashMap<MessageId, bool> = if same_conv {
                    self.active_chat
                        .messages
                        .iter()
                        .map(|m| (m.message.id.clone(), m.reasoning_expanded))
                        .collect()
                } else {
                    HashMap::new()
                };
                let prev_live_streaming: HashMap<MessageId, (String, Option<String>, u64)> =
                    if same_conv {
                        let active_stream_msg_id =
                            self.streaming_conversations.get(&conversation.id);
                        self.active_chat
                            .messages
                            .iter()
                            .filter(|m| {
                                m.message.status == MessageStatus::Streaming
                                    || active_stream_msg_id == Some(&m.message.id)
                            })
                            .map(|m| {
                                (
                                    m.message.id.clone(),
                                    (
                                        m.message.content.clone(),
                                        m.message.reasoning.clone(),
                                        m.content_revision,
                                    ),
                                )
                            })
                            .collect()
                    } else {
                        HashMap::new()
                    };

                if let (Some(pid), Some(mid)) = (&conversation.provider_id, &conversation.model_id)
                {
                    self.selected_model = Some((pid.clone(), mid.clone()));
                    let caps = self.resolved_model_capabilities(pid, mid);
                    self.active_chat.known_context_length = caps.context_length;
                } else {
                    self.active_chat.known_context_length = None;
                }

                if !(same_conv && self.active_chat.params_drawer_open && params_unchanged) {
                    self.active_chat
                        .sync_drafts_from_conversation(&conversation);
                }
                self.active_chat.ephemeral = false;
                self.active_chat.pending_assistant_id = None;
                self.active_chat.branch_siblings.clear();
                self.active_chat.attachments.clear();
                self.active_chat.ephemeral_attachments.clear();
                self.active_chat.conversation = Some(conversation);
                self.active_chat.messages = messages
                    .into_iter()
                    .map(|mut msg| {
                        let expanded = prev_expanded.get(&msg.id).copied().unwrap_or(false);
                        let mut preserved_rev = None;
                        if let Some((live_content, live_reasoning, live_rev)) =
                            prev_live_streaming.get(&msg.id)
                            && msg.status == MessageStatus::Streaming
                        {
                            if live_content.len() > msg.content.len() {
                                msg.content.clone_from(live_content);
                                preserved_rev = Some(*live_rev);
                            }
                            if let Some(lr) = live_reasoning
                                && msg.reasoning.as_ref().is_none_or(|r| lr.len() > r.len())
                            {
                                msg.reasoning = Some(lr.clone());
                            }
                        }
                        let mut entry = MessageUiEntry::from_message(msg);
                        entry.reasoning_expanded = expanded;
                        if let Some(rev) = preserved_rev {
                            entry.content_revision = rev;
                        }
                        entry
                    })
                    .collect();
                if !same_conv {
                    self.active_chat.editing_message = None;
                    self.active_chat.renaming_title = None;
                    self.active_chat.staged_images.clear();
                    self.active_chat.attach_popover_open = false;
                    self.active_chat.attach_path_draft.clear();
                    self.active_chat.sticky_scroll = true;
                    self.active_chat.pending_scroll_to_bottom = true;
                    self.active_chat.jump_to_bottom_visible = false;
                    self.active_chat.context_history.clear();
                    self.context_inspector_open = false;
                    self.context_inspector_turn_index = None;
                } else if let Some((edit_id, _)) = &self.active_chat.editing_message
                    && !self
                        .active_chat
                        .messages
                        .iter()
                        .any(|m| &m.message.id == edit_id)
                {
                    self.active_chat.editing_message = None;
                }
                self.active_chat.refresh_last_turn_tokens();
            }
            ControlEvent::ConversationBranchInfo {
                conversation_id,
                branch_siblings,
            } => {
                if !self.active_chat.ephemeral
                    && self
                        .active_chat
                        .conversation
                        .as_ref()
                        .is_some_and(|c| c.id == conversation_id)
                {
                    self.active_chat.branch_siblings = branch_siblings;
                }
            }
            ControlEvent::ConversationAttachments {
                conversation_id,
                attachments,
            } => {
                if !self.active_chat.ephemeral
                    && self
                        .active_chat
                        .conversation
                        .as_ref()
                        .is_some_and(|c| c.id == conversation_id)
                {
                    self.active_chat.attachments = attachments;
                }
            }
            ControlEvent::AttachmentsPicked { paths } => {
                self.stage_attachment_files(paths);
            }
            ControlEvent::ProjectFolderPicked { path } => {
                if let Some(draft) = self.project_draft.as_mut() {
                    if draft.name.trim().is_empty()
                        && let Some(folder_name) = path.file_name().and_then(|n| n.to_str())
                        && !folder_name.trim().is_empty()
                    {
                        draft.name = folder_name.trim().to_owned();
                    }
                    draft.root_dir = path.display().to_string();
                    draft.validation_error = None;
                }
            }
            ControlEvent::ClipboardImagePasted { filename, bytes } => {
                self.stage_image_bytes(filename, bytes);
            }
            ControlEvent::SearchResults {
                request_id,
                query: _,
                hits,
            } => {
                if request_id >= self.quick_search.latest_request_id {
                    self.quick_search.latest_request_id = request_id;
                    self.quick_search.hits = hits;
                    self.quick_search.loading = false;
                    self.quick_search.selected_index = 0;
                }
            }
            ControlEvent::ConversationDeleted { conversation_id } => {
                self.streaming_conversations.remove(&conversation_id);
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation_id);
                self.conversations.retain(|c| c.id != conversation_id);
                self.open_session_tabs.retain(|id| id != &conversation_id);
                self.quick_search
                    .hits
                    .retain(|h| h.conversation_id != conversation_id);
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                {
                    self.active_chat = ActiveConversationState::default();
                }
                if self
                    .sidebar_renaming
                    .as_ref()
                    .is_some_and(|(id, _)| id == &conversation_id)
                {
                    self.sidebar_renaming = None;
                }
            }
            ControlEvent::MessagePersisted {
                conversation_id,
                message,
            } => {
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                {
                    if let Some(existing) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message.id)
                    {
                        existing.message = message;
                        existing.content_revision = existing.content_revision.saturating_add(1);
                    } else {
                        let mut entry = MessageUiEntry::from_message(message);
                        if let Some((c, r)) = self
                            .pending_stream_deltas
                            .remove(&(conversation_id, entry.message.id.clone()))
                        {
                            if !c.is_empty() {
                                entry.message.content.push_str(&c);
                                entry.content_revision = entry.content_revision.saturating_add(1);
                            }
                            if !r.is_empty() {
                                entry
                                    .message
                                    .reasoning
                                    .get_or_insert_with(String::new)
                                    .push_str(&r);
                            }
                        }
                        self.active_chat.messages.push(entry);
                    }
                    self.active_chat.refresh_last_turn_tokens();
                }
            }
            ControlEvent::MessageUpdated {
                conversation_id,
                message,
            } => {
                if self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                {
                    if let Some(existing) = self
                        .active_chat
                        .messages
                        .iter_mut()
                        .find(|m| m.message.id == message.id)
                    {
                        existing.message = message;
                        existing.content_revision = existing.content_revision.saturating_add(1);
                    } else {
                        self.active_chat
                            .messages
                            .push(MessageUiEntry::from_message(message));
                    }
                    self.active_chat.refresh_last_turn_tokens();
                }
            }
            ControlEvent::ModelPullProgress {
                provider_id,
                model_id,
                event,
            } => {
                self.active_pulls
                    .insert((provider_id, model_id), ModelPullUiState::from(event));
            }
            ControlEvent::ModelPullCompleted {
                provider_id,
                model_id,
            }
            | ControlEvent::ModelPullCancelled {
                provider_id,
                model_id,
            } => {
                self.active_pulls.remove(&(provider_id, model_id));
            }
            ControlEvent::ModelPullFailed {
                provider_id,
                model_id,
                error,
            } => {
                self.active_pulls.remove(&(provider_id, model_id));
                self.error_banner = Some(error);
            }
            ControlEvent::PullVariantsLoaded {
                repo_or_url, info, ..
            } => {
                self.hf_inspecting = false;
                self.hf_install_error = None;
                self.hf_inspected_repo = Some(repo_or_url);
                self.hf_selected_variant_idx = 0;
                if let Some(first) = info.variants.first() {
                    self.hf_quant_input = first.name.clone();
                }
                if !info.recipe.trim().is_empty() {
                    self.hf_recipe_input = info.recipe.clone();
                }
                self.hf_mmproj_input = info.mmproj_files.first().cloned().unwrap_or_default();
                self.hf_variants_info = Some(info);
            }
            ControlEvent::PullVariantsFailed {
                repo_or_url, error, ..
            } => {
                self.hf_inspecting = false;
                self.hf_inspected_repo = Some(repo_or_url);
                self.hf_variants_info = None;
                self.hf_install_error = Some(error);
            }
            ControlEvent::DownloadsListed {
                provider_id,
                downloads,
            } => {
                for dl in &downloads {
                    if let Some(ref mid) = dl.model_id
                        && let Some(entry) = self
                            .active_pulls
                            .get_mut(&(provider_id.clone(), mid.clone()))
                    {
                        entry.paused = dl.paused;
                        entry.status = dl.status.clone();
                        if entry.download_id.is_none() {
                            entry.download_id = Some(dl.id.clone());
                        }
                    } else if let Some((_, entry)) =
                        self.active_pulls.iter_mut().find(|((pid, _), e)| {
                            pid == &provider_id && e.download_id.as_deref() == Some(dl.id.as_str())
                        })
                    {
                        entry.paused = dl.paused;
                        entry.status = dl.status.clone();
                    }
                }
                self.hardware.downloads = downloads;
            }
            ControlEvent::ModelDeleted {
                provider_id,
                model_id,
            } => {
                let key = (provider_id.clone(), model_id.clone());
                self.active_pulls.remove(&key);
                self.reload_required_models.remove(&key);
                if self
                    .model_options_drawer
                    .as_ref()
                    .is_some_and(|d| d.provider_id == provider_id && d.model_id == model_id)
                {
                    self.model_options_drawer = None;
                }
                if self
                    .selected_model
                    .as_ref()
                    .is_some_and(|(p, m)| p == &provider_id && m == &model_id)
                {
                    self.selected_model = None;
                }
            }
            ControlEvent::ModelOptionsLoaded {
                provider_id,
                model_id,
                server_options,
                user_settings,
            } => {
                if let Some(ref user) = user_settings {
                    self.model_capability_overrides.insert(
                        (provider_id.clone(), model_id.clone()),
                        (user.capability_overrides, user.context_length_override),
                    );
                }
                if let Some(drawer) = self.model_options_drawer.as_mut()
                    && drawer.provider_id == provider_id
                    && drawer.model_id == model_id
                {
                    drawer.apply_loaded(server_options, user_settings);
                }
            }
            ControlEvent::ModelOptionsLoadFailed {
                provider_id,
                model_id,
                error,
            } => {
                if let Some(drawer) = self.model_options_drawer.as_mut()
                    && drawer.provider_id == provider_id
                    && drawer.model_id == model_id
                {
                    drawer.loading = false;
                    drawer.saving = false;
                    drawer.validation_error = Some(error.clone());
                }
                self.error_banner = Some(error);
            }
            ControlEvent::ModelOptionsSaved {
                provider_id,
                model_id,
                reload_required,
                user_settings,
            } => {
                let key = (provider_id.clone(), model_id.clone());
                self.model_capability_overrides.insert(
                    key.clone(),
                    (
                        user_settings.capability_overrides,
                        user_settings.context_length_override,
                    ),
                );
                if reload_required {
                    self.reload_required_models.insert(key);
                } else {
                    self.reload_required_models.remove(&key);
                }
                if let Some(drawer) = self.model_options_drawer.as_mut()
                    && drawer.provider_id == provider_id
                    && drawer.model_id == model_id
                {
                    drawer.saving = false;
                    drawer.validation_error = None;
                    drawer.saved_notice = Some(if reload_required {
                        "Saved. Reload model to apply runtime options.".to_owned()
                    } else {
                        "Options saved.".to_owned()
                    });
                }
            }
            ControlEvent::ModelOptionsSaveFailed {
                provider_id,
                model_id,
                error,
            } => {
                if let Some(drawer) = self.model_options_drawer.as_mut()
                    && drawer.provider_id == provider_id
                    && drawer.model_id == model_id
                {
                    drawer.saving = false;
                    drawer.saved_notice = None;
                    drawer.validation_error = Some(error.clone());
                }
                self.error_banner = Some(error);
            }
            ControlEvent::SystemInfoUpdated { provider_id, info } => {
                self.hardware.provider_id = Some(provider_id);
                match info {
                    Ok(sys) => {
                        self.hardware.system_info = Some(sys);
                        self.hardware.system_info_error = None;
                    }
                    Err(err) => {
                        self.hardware.system_info_error = Some(err);
                    }
                }
            }
            ControlEvent::SystemStatsUpdated { provider_id, stats } => {
                self.hardware.provider_id = Some(provider_id);
                match stats {
                    Ok(s) => {
                        self.hardware.system_stats = Some(s);
                        self.hardware.system_stats_error = None;
                    }
                    Err(err) => {
                        self.hardware.system_stats_error = Some(err);
                    }
                }
            }
            ControlEvent::AssistantsUpdated(list) => {
                self.assistants = list;
                self.assistant_draft = None;
            }
            ControlEvent::ConversationExported {
                format,
                content,
                saved_path,
                ..
            } => {
                let format_name = match format {
                    ExportFormat::Markdown => "Markdown",
                    ExportFormat::Json => "JSON",
                };
                if let Some(path) = saved_path {
                    self.export_status_notice =
                        Some(format!("Saved {format_name} export to {}", path.display()));
                } else {
                    self.pending_export_copy = Some((format, content));
                    self.export_status_notice =
                        Some(format!("Copied {format_name} export to clipboard."));
                }
            }
            ControlEvent::BackupExported {
                path,
                assistants_count,
                conversations_count,
                messages_count,
            } => {
                self.export_status_notice = Some(format!(
                    "Saved backup to {} ({assistants_count} assistants, {conversations_count} chats, {messages_count} messages).",
                    path.display()
                ));
            }
            ControlEvent::BackupImported { summary } => {
                self.backup_import_json_draft.clear();
                let remap_note = if summary.remapped_ids > 0 {
                    format!(" ({} colliding IDs remapped)", summary.remapped_ids)
                } else {
                    String::new()
                };
                self.export_status_notice = Some(format!(
                    "Imported {} assistants, {} chats, {} messages{remap_note}.",
                    summary.assistants_imported,
                    summary.conversations_imported,
                    summary.messages_imported
                ));
            }
            ControlEvent::McpServersUpdated(servers) => {
                let valid_ids: HashSet<&McpServerId> = servers.iter().map(|s| &s.id).collect();
                self.mcp_statuses.retain(|id, _| valid_ids.contains(id));
                self.mcp_servers = servers;
            }
            ControlEvent::McpServerStatusUpdated { server_id, status } => {
                self.mcp_statuses.insert(server_id, status);
            }
            ControlEvent::ToolApprovalRequested(req) => {
                if !self
                    .pending_tool_approvals
                    .iter()
                    .any(|existing| existing.approval_id == req.approval_id)
                {
                    self.pending_tool_approvals.push(req);
                }
            }
            ControlEvent::ToolApprovalResolved { approval_id, .. } => {
                self.pending_tool_approvals
                    .retain(|req| req.approval_id != approval_id);
            }
            ControlEvent::ToolActivityUpdated {
                conversation_id,
                tool_call_id,
                server_name,
                tool_name,
                action_summary,
                phase,
            } => {
                let key = (conversation_id, tool_call_id);
                if !self.tool_activity.contains_key(&key) {
                    self.tool_activity_order.push(key.clone());
                    if self.tool_activity_order.len() > 256 {
                        let oldest = self.tool_activity_order.remove(0);
                        self.tool_activity.remove(&oldest);
                    }
                }
                self.tool_activity.insert(
                    key,
                    ToolActivityView {
                        server_name,
                        tool_name,
                        action_summary,
                        phase,
                    },
                );
            }
            ControlEvent::ProjectsUpdated(projects) => {
                let valid_ids: HashSet<&ProjectId> = projects.iter().map(|p| &p.id).collect();
                self.project_files.retain(|id, _| valid_ids.contains(id));
                if let Some(ref active_pid) = self.active_project_id
                    && !valid_ids.contains(active_pid)
                {
                    self.active_project_id = None;
                }
                self.projects = projects;
            }
            ControlEvent::ProjectFilesUpdated { project_id, files } => {
                self.project_files.insert(project_id, files);
            }
            ControlEvent::WorkspaceEntriesLoaded {
                project_id,
                relative_path,
                entries,
            } => {
                let key = (project_id, relative_path);
                self.workspace_directories_loading.remove(&key);
                self.workspace_entries.insert(key, entries);
            }
            ControlEvent::WorkspaceFileLoaded {
                project_id,
                relative_path,
                content,
            } => {
                let key = (project_id, relative_path);
                self.workspace_files_loading.remove(&key);
                self.workspace_file_previews.insert(key, content);
            }
            ControlEvent::BackgroundJobsUpdated(jobs) => {
                self.background_jobs = jobs;
            }
            ControlEvent::SkillsUpdated(skills) => {
                self.skills = skills;
            }
            ControlEvent::SkillReferenceLoaded {
                skill_id,
                rel_path,
                content,
            } => {
                self.skill_reference_preview = Some((skill_id, rel_path, content));
            }
            ControlEvent::PromptTemplatesUpdated(templates) => {
                self.prompt_templates = templates;
            }
            ControlEvent::StagedEditsUpdated(edits) => {
                if !edits
                    .iter()
                    .any(|edit| self.staged_diff_selected_edit.as_ref() == Some(&edit.id))
                {
                    self.staged_diff_selected_edit = edits
                        .iter()
                        .find(|edit| {
                            matches!(
                                edit.status,
                                StagedEditStatus::Pending | StagedEditStatus::Accepted
                            )
                        })
                        .or_else(|| edits.first())
                        .map(|edit| edit.id.clone());
                }
                self.staged_edits = edits;
            }
            ControlEvent::PermissionAuditLoaded { events, .. } => {
                self.permission_audit_events = events;
            }
            ControlEvent::PermissionAuditRecorded(event) => {
                self.permission_audit_events.insert(0, event);
                if self.permission_audit_events.len() > 200 {
                    self.permission_audit_events.truncate(200);
                }
            }
            ControlEvent::HarnessSelected {
                conversation_id,
                harness,
                explicit,
            } => {
                self.active_harnesses
                    .insert(conversation_id.clone(), harness);
                self.harness_explicit.insert(conversation_id, explicit);
            }
            ControlEvent::ManagedRuntimeStatusUpdated(status) => {
                if status.state.is_ready()
                    && is_engine_connection_banner(self.error_banner.as_deref())
                {
                    self.error_banner = None;
                }
                self.managed_runtime = Some(status);
            }
            ControlEvent::HostHardwareDetected(hw) => {
                self.host_hardware = hw;
            }
            ControlEvent::GoalContractUpdated {
                conversation_id,
                contract,
                drift,
                omissions,
            } => {
                match contract {
                    Some(c) => {
                        self.goal_contracts.insert(conversation_id.clone(), c);
                    }
                    None => {
                        self.goal_contracts.remove(&conversation_id);
                    }
                }
                match drift {
                    Some(d) => {
                        self.goal_drift.insert(conversation_id.clone(), d);
                    }
                    None => {
                        self.goal_drift.remove(&conversation_id);
                    }
                }
                match omissions {
                    Some(o) => {
                        self.goal_omissions.insert(conversation_id, o);
                    }
                    None => {
                        self.goal_omissions.remove(&conversation_id);
                    }
                }
            }
            ControlEvent::AgentEvent(event) => {
                let task_id = event.task_id.clone();
                if let Some(existing) = self.agent_tasks.get_mut(&task_id) {
                    existing.apply(&event);
                } else {
                    self.agent_tasks.insert(
                        task_id.clone(),
                        AgentTaskProjection::from_first_event(&event),
                    );
                    self.agent_task_order.push(task_id);
                    const MAX_UI_ACTIVITY_TASKS: usize = 200;
                    if self.agent_task_order.len() > MAX_UI_ACTIVITY_TASKS {
                        let excess = self.agent_task_order.len() - MAX_UI_ACTIVITY_TASKS;
                        for old_id in self.agent_task_order.drain(0..excess) {
                            self.agent_tasks.remove(&old_id);
                            self.expanded_activity_tasks.remove(&old_id);
                        }
                    }
                }
            }
            ControlEvent::AgentActivityLoaded {
                conversation_id,
                events,
            } => {
                // Fold persisted session events with restart-recovery normalization so no
                // recovered task ever appears actively running unless truly live.
                let is_live_stream = self.streaming_conversations.contains_key(&conversation_id);
                let projections = project_agent_tasks(&events, !is_live_stream);
                for proj in projections {
                    let tid = proj.task_id.clone();
                    if !self.agent_tasks.contains_key(&tid) {
                        self.agent_task_order.push(tid.clone());
                    }
                    // Preserve any fresher live state if the task is already active in memory.
                    let should_replace = self
                        .agent_tasks
                        .get(&tid)
                        .is_none_or(|cur| cur.last_sequence <= proj.last_sequence);
                    if should_replace {
                        self.agent_tasks.insert(tid, proj);
                    }
                }
            }
            ControlEvent::SessionResourcesLoaded { resources, .. } => {
                for res in resources {
                    self.session_resources.insert(res.id.clone(), res);
                }
            }
            ControlEvent::ResourceUpdated(res) => {
                self.session_resources.insert(res.id.clone(), res);
            }
            ControlEvent::ResourcePreviewLoaded(payload) => {
                let res_id = payload.resource.id.clone();
                self.session_resources
                    .insert(res_id.clone(), payload.resource.clone());
                if let Some(slot) = self
                    .open_resource_previews
                    .iter_mut()
                    .find(|p| p.resource.id == res_id)
                {
                    *slot = payload;
                } else {
                    self.open_resource_previews.push(payload);
                    const MAX_OPEN_RESOURCE_PREVIEWS: usize = 12;
                    if self.open_resource_previews.len() > MAX_OPEN_RESOURCE_PREVIEWS {
                        self.open_resource_previews.remove(0);
                    }
                }
                self.active_preview_resource_id = Some(res_id);
                self.preview_section_index = 0;
                self.preview_sheet_index = 0;
                self.agent_panel_open = true;
                self.agent_panel_tab = AgentPanelTab::Files;
            }
            ControlEvent::ExecutionPlanUpdated {
                conversation_id,
                plan,
            } => match plan {
                Some(p) => {
                    self.execution_plans.insert(conversation_id, p);
                }
                None => {
                    self.execution_plans.remove(&conversation_id);
                }
            },
            ControlEvent::ProjectArtifactVersionsLoaded {
                project_id,
                versions,
            } => {
                self.artifact_versions_by_project
                    .insert(project_id, versions);
            }
            ControlEvent::ArtifactVersionUpdated(record) => {
                let list = self
                    .artifact_versions_by_project
                    .entry(record.project_id.clone())
                    .or_default();
                if let Some(slot) = list.iter_mut().find(|v| v.version_id == record.version_id) {
                    *slot = record;
                } else {
                    list.insert(0, record);
                }
            }
            ControlEvent::ArtifactDiffComputed {
                project_id,
                base_version_id,
                target_version_id,
                summary,
                diff_text,
            } => {
                self.artifact_diff_view = Some(ArtifactDiffViewState {
                    project_id,
                    base_version_id,
                    target_version_id,
                    summary,
                    diff_text,
                });
            }
            ControlEvent::ArtifactExported {
                version_id,
                exported_path,
                format,
            } => {
                self.artifact_export_notice = Some(format!(
                    "Exported version {} to {} ({})",
                    version_id, exported_path, format
                ));
            }
            ControlEvent::LearnNotebooksLoaded {
                notebooks,
                total_due_flashcards,
            } => {
                self.learn_notebooks = notebooks;
                self.learn_total_due_flashcards = total_due_flashcards;
                self.learn_notebooks_loaded = true;
            }
            ControlEvent::LearnNotebookOpened { notebook } => {
                let notebook = *notebook;
                let plan_id = notebook.summary.plan_id.clone();
                self.learn_topic_draft = notebook.summary.title.clone();
                self.learn_study_pack = Some(notebook.pack.clone());
                self.learn_audio_overview = notebook.audio_overview.clone();
                self.learn_active_flashcard_idx = 0;
                self.learn_flashcard_flipped = false;
                self.learn_quiz_idx = 0;
                self.learn_quiz_score = 0;
                self.learn_quiz_selected = None;
                self.learn_quiz_feedback = None;
                self.learn_selected_lesson_id = None;
                self.learn_hint_level = None;
                self.learn_hint_message = None;
                self.learn_status_notice = None;
                if self.learn_auto_generate_on_open && !notebook.scope.sources.is_empty() {
                    self.learn_pending_auto_generate = true;
                }
                self.learn_auto_generate_on_open = false;
                if let Some(existing) = self
                    .learn_notebooks
                    .iter_mut()
                    .find(|n| n.summary.plan_id == plan_id)
                {
                    *existing = notebook;
                } else {
                    self.learn_notebooks.insert(0, notebook);
                }
                self.learn_view_mode = LearnViewMode::Workspace { plan_id };
                self.active_view = ActiveView::Learn;
            }
            ControlEvent::LearnNotebookSaved { .. } => {
                if self.learn_status_notice.is_none() {
                    self.learn_status_notice =
                        Some("Material de estudo salvo no SQLite.".to_owned());
                }
            }
            ControlEvent::LearnCreateSourcesPicked { paths } => {
                for p in paths {
                    if !self.learn_create_sources.contains(&p) {
                        self.learn_create_sources.push(p);
                    }
                }
            }
            ControlEvent::LearnNotebookDeleted { plan_id } => {
                self.learn_notebooks
                    .retain(|n| n.summary.plan_id != plan_id);
                self.learn_total_due_flashcards = self
                    .learn_notebooks
                    .iter()
                    .map(|n| n.summary.due_flashcards)
                    .sum();
                if matches!(
                    &self.learn_view_mode,
                    LearnViewMode::Workspace { plan_id: open_id } if open_id == &plan_id
                ) {
                    self.learn_view_mode = LearnViewMode::Home;
                    self.learn_study_pack = None;
                    self.learn_audio_overview = None;
                    self.learn_selected_lesson_id = None;
                }
                if self.learn_confirm_delete.as_ref() == Some(&plan_id) {
                    self.learn_confirm_delete = None;
                }
            }
            ControlEvent::LearnStudyPackGenerated {
                plan_id,
                notebook,
                used_model,
                extracted_sources,
                warning,
            } => {
                let nb = *notebook;
                let step_count = nb.pack.plan.steps.len();
                let card_count = nb.pack.flashcards.len();
                self.learn_generating_material = false;
                self.learn_guide_expanded = true;
                self.learn_active_flashcard_idx = 0;
                self.learn_flashcard_flipped = false;
                self.learn_sidebar_tab = LearnSidebarTab::Guide;
                self.learn_study_pack = Some(nb.pack.clone());
                if let Some(existing) = self
                    .learn_notebooks
                    .iter_mut()
                    .find(|n| n.summary.plan_id == plan_id)
                {
                    *existing = nb;
                } else {
                    self.learn_notebooks.insert(0, nb);
                }
                self.learn_total_due_flashcards = self
                    .learn_notebooks
                    .iter()
                    .map(|n| n.summary.due_flashcards)
                    .sum();
                let mut msg = if used_model {
                    format!(
                        "Study pack generated with model ({extracted_sources} source(s)): {step_count} lessons and {card_count} flashcards saved."
                    )
                } else if extracted_sources > 0 {
                    format!(
                        "Study pack extracted from {extracted_sources} source(s): {step_count} lessons and {card_count} flashcards saved."
                    )
                } else {
                    format!(
                        "Starter study pack created: {step_count} lessons and {card_count} flashcards (attach a PDF/text under Sources to ground content)."
                    )
                };
                if let Some(w) = warning {
                    msg.push_str(&format!(" · {w}"));
                }
                self.learn_status_notice = Some(msg);
            }
            ControlEvent::LearnAudioOverviewReady { plan_id, result } => {
                if let Some(nb) = self
                    .learn_notebooks
                    .iter_mut()
                    .find(|n| n.summary.plan_id == plan_id)
                {
                    nb.audio_overview = Some(result.clone());
                }
                self.learn_audio_overview = Some(result);
            }
            ControlEvent::MemoriesLoaded { memories, .. } => {
                self.memories = memories;
            }
            ControlEvent::DecisionsLoaded { decisions, .. } => {
                self.decisions = decisions;
            }
            ControlEvent::MemoryCandidateSuggested { candidate } => {
                self.pending_memory_candidates.push(candidate);
            }
            ControlEvent::MemoryAutoSaved { record } => {
                self.last_auto_saved_memory = Some(record);
            }
            ControlEvent::MemoryCandidateResolved { candidate_id } => {
                self.pending_memory_candidates
                    .retain(|c| c.id != candidate_id);
            }
            ControlEvent::MemoryConsolidationCompleted { report } => {
                self.memory_status_notice = Some(format!(
                    "Consolidated: {} obs, {} created, {} updated, {} expired purged, {} duplicates merged, {} conflicts flagged.",
                    report.observations_processed,
                    report.memories_created,
                    report.memories_updated,
                    report.purged_expired,
                    report.deduplicated,
                    report.conflicts_flagged
                ));
            }
            ControlEvent::MemoryAuditCompleted { report } => {
                self.memory_status_notice = Some(format!(
                    "Audit ({} memories): {} duplicates, {} contradictions, {} obsolete, {} low-evidence, {} generic, {} stale.",
                    report.audited_count,
                    report.duplicate_count,
                    report.contradiction_count,
                    report.obsolete_count,
                    report.low_evidence_count,
                    report.too_generic_count,
                    report.stale_count
                ));
                self.last_memory_audit = Some(report);
            }
            ControlEvent::MemoryMarkdownExported { report } => {
                self.memory_status_notice = Some(format!(
                    "Exported {} memories and {} decisions to {} file(s) under {}.",
                    report.memory_count,
                    report.decision_count,
                    report.files_written.len(),
                    report.base_dir.display()
                ));
            }
            ControlEvent::MemoryMarkdownImported { report } => {
                self.memory_status_notice = Some(format!(
                    "Imported Markdown: {} created, {} updated, {} unchanged, {} conflicts, {} validation errors.",
                    report.created,
                    report.updated,
                    report.unchanged,
                    report.conflicts.len(),
                    report.validation_errors.len()
                ));
            }
            ControlEvent::MemoryIndexesRebuilt { indexed_records } => {
                self.memory_status_notice = Some(format!(
                    "Rebuilt FTS5 memory indexes ({indexed_records} canonical records indexed)."
                ));
            }
            ControlEvent::MemoryOperationFailed { message } => {
                self.memory_status_notice = Some(format!("Memory error: {message}"));
            }
            ControlEvent::ResearchSessionsLoaded(sessions) => {
                // Hide finished/failed/cancelled orphan sessions from prior app runs on New Chat
                // while still keeping active runs visible and project/chat-linked reports accessible.
                for s in &sessions {
                    if s.status.is_terminal()
                        && s.conversation_id.is_none()
                        && s.project_id.is_none()
                    {
                        self.dismissed_research_ids.insert(s.id.clone());
                    }
                }
                self.research_sessions = sessions;
            }
            ControlEvent::ResearchSessionUpdated(record) => {
                if let Some(pos) = self
                    .research_sessions
                    .iter()
                    .position(|s| s.id == record.id)
                {
                    self.research_sessions[pos] = record;
                } else {
                    self.research_sessions.insert(0, record);
                }
            }
            ControlEvent::ResearchReportExported {
                format,
                destination_path,
                ..
            } => {
                self.research_status_notice = Some(format!(
                    "Exported {} report to {destination_path}",
                    format.as_str().to_uppercase()
                ));
            }
            ControlEvent::ErrorBanner(message) => {
                if let Some(provider) = self.active_provider_mut() {
                    provider.probing = false;
                }
                self.quick_search.loading = false;
                self.error_banner = Some(if self.settings.advanced_mode {
                    message
                } else {
                    friendly_runtime_error(&message)
                });
            }
            ControlEvent::ShutdownComplete => {
                self.shutdown_complete = true;
            }
        }
    }

    fn apply_initial_providers(&mut self, configs: Vec<ProviderConfig>) {
        let mut previous = std::mem::take(&mut self.providers);
        for cfg in configs {
            let id = cfg.id.clone();
            let entry = if let Some(mut old) = previous.remove(&id) {
                old.config = cfg.clone();
                old.draft_base_url = cfg.base_url;
                old.draft_api_prefix = cfg.api_prefix;
                old.validation_error = None;
                old
            } else {
                ProviderUiState::from_config(cfg)
            };
            self.providers.insert(id, entry);
        }
        self.select_default_active_provider();
    }

    fn ensure_provider_entry(&mut self, provider_id: &ProviderId) -> &mut ProviderUiState {
        if !self.providers.contains_key(provider_id) {
            self.providers.insert(
                provider_id.clone(),
                ProviderUiState::placeholder(provider_id.clone()),
            );
        }
        if self.active_provider_id.is_none() {
            self.active_provider_id = Some(provider_id.clone());
        }
        self.providers
            .get_mut(provider_id)
            .unwrap_or_else(|| unreachable!("provider inserted immediately above"))
    }

    fn select_default_active_provider(&mut self) {
        if let Some(active) = &self.active_provider_id
            && self.providers.contains_key(active)
        {
            return;
        }
        let lemonade = self
            .providers
            .values()
            .find(|p| p.config.kind == ProviderKind::Lemonade)
            .map(|p| p.config.id.clone());
        self.active_provider_id = lemonade.or_else(|| self.providers.keys().next().cloned());
    }

    /// Switches the primary pane to Home.
    pub fn open_home(&mut self) {
        self.active_view = ActiveView::Home;
    }

    /// Switches the primary pane to Providers.
    pub fn open_providers(&mut self) {
        self.active_view = ActiveView::Providers;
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

    /// Returns the currently selected primary provider UI state, if any.
    #[must_use]
    pub fn active_provider(&self) -> Option<&ProviderUiState> {
        self.active_provider_id
            .as_ref()
            .and_then(|id| self.providers.get(id))
            .or_else(|| {
                self.providers
                    .values()
                    .find(|p| p.config.kind == ProviderKind::Lemonade)
            })
            .or_else(|| self.providers.values().next())
    }

    /// Mutably borrows the currently selected primary provider UI state, if any.
    pub fn active_provider_mut(&mut self) -> Option<&mut ProviderUiState> {
        let id = self
            .active_provider_id
            .clone()
            .filter(|id| self.providers.contains_key(id))
            .or_else(|| {
                self.providers
                    .values()
                    .find(|p| p.config.kind == ProviderKind::Lemonade)
                    .map(|p| p.config.id.clone())
            })
            .or_else(|| self.providers.keys().next().cloned())?;
        self.active_provider_id = Some(id.clone());
        self.providers.get_mut(&id)
    }

    /// Returns the active [`ProviderId`] or falls back to `"lemonade-local"`.
    #[must_use]
    pub fn active_provider_id_or_default(&self) -> ProviderId {
        self.active_provider()
            .map(|p| p.config.id.clone())
            .unwrap_or_else(|| ProviderId::new(DEFAULT_LEMONADE_PROVIDER_ID))
    }

    /// Marks the active provider as probing and builds [`AppCommand::ProbeProvider`].
    #[must_use]
    pub fn probe_active_provider(&mut self) -> AppCommand {
        let provider_id = self.active_provider_id_or_default();
        if let Some(provider) = self.providers.get_mut(&provider_id) {
            provider.probing = true;
        }
        AppCommand::ProbeProvider { provider_id }
    }

    /// Probes health and refreshes installed models for the active provider.
    #[must_use]
    pub fn refresh_active_provider(&mut self) -> [AppCommand; 2] {
        let provider_id = self.active_provider_id_or_default();
        if let Some(provider) = self.providers.get_mut(&provider_id) {
            provider.probing = true;
        }
        [
            AppCommand::ProbeProvider {
                provider_id: provider_id.clone(),
            },
            AppCommand::RefreshModels {
                provider_id,
                filter: ModelListFilter::InstalledOnly,
            },
        ]
    }

    /// Opens a fresh unsaved OpenAI-compatible provider form prefilled from `preset`.
    pub fn begin_add_provider(&mut self, preset: ProviderPreset) {
        self.new_provider_draft = Some(ProviderUiState::new_openai_draft(preset));
    }

    /// Applies an endpoint preset to the currently open unsaved provider draft.
    pub fn apply_new_provider_preset(&mut self, preset: ProviderPreset) {
        if let Some(draft) = self.new_provider_draft.as_mut() {
            draft.apply_preset(preset);
        }
    }

    /// Closes the unsaved new-provider draft form and clears any transient secret buffer.
    pub fn cancel_add_provider(&mut self) {
        if let Some(mut draft) = self.new_provider_draft.take() {
            draft.draft_secret_input.clear();
        }
    }

    /// Returns the provider ID currently selected in the Models view.
    #[must_use]
    pub fn models_active_provider_id(&self) -> ProviderId {
        if let Some(ref pid) = self.models_selected_provider_id
            && self.providers.get(pid).is_some_and(|p| p.config.enabled)
        {
            return pid.clone();
        }
        self.providers
            .values()
            .find(|p| p.config.enabled && p.config.kind == ProviderKind::Lemonade)
            .or_else(|| self.providers.values().find(|p| p.config.enabled))
            .or_else(|| self.active_provider())
            .map(|p| p.config.id.clone())
            .unwrap_or_else(|| ProviderId::new(DEFAULT_LEMONADE_PROVIDER_ID))
    }

    /// Returns the count of enabled non-Lemonade remote providers for the sidebar status suffix.
    #[must_use]
    pub fn remote_enabled_provider_count(&self) -> usize {
        self.providers
            .values()
            .filter(|p| p.config.enabled && p.config.kind == ProviderKind::OpenAiCompatible)
            .count()
    }

    /// Opens the confirmation modal before deleting a custom provider.
    pub fn request_delete_provider(&mut self, provider_id: ProviderId, display_name: String) {
        self.confirm_reset_open = false;
        self.pending_confirmation = Some(PendingConfirmation::DeleteProvider {
            provider_id,
            display_name,
        });
    }

    /// Validates draft endpoint/security/secret fields and emits [`AppCommand::SaveProvider`]
    /// (or [`AppCommand::UpdateProviderConfig`] when editing an existing provider with unchanged secret).
    #[must_use]
    pub fn save_active_provider_config(&mut self) -> Option<AppCommand> {
        if let Some(draft) = self.new_provider_draft.as_mut() {
            return build_provider_save_command(draft, true);
        }

        if let Some(provider) = self.active_provider_mut() {
            return build_provider_save_command(provider, false);
        }

        match validate_and_normalize_provider_fields(
            &self.unconfigured_base_url,
            &self.unconfigured_api_prefix,
        ) {
            Ok((base_url, api_prefix)) => {
                self.unconfigured_validation_error = None;
                self.unconfigured_base_url = base_url.clone();
                self.unconfigured_api_prefix = api_prefix.clone();
                Some(AppCommand::UpdateProviderConfig(
                    default_lemonade_provider_config(
                        ProviderId::new(DEFAULT_LEMONADE_PROVIDER_ID),
                        "Lemonade (Local)".to_owned(),
                        base_url,
                        api_prefix,
                    ),
                ))
            }
            Err(reason) => {
                self.unconfigured_validation_error = Some(reason);
                None
            }
        }
    }

    /// Builds an explicit [`AppCommand::LoadModel`] for `model_id` on `provider_id`.
    #[must_use]
    pub fn load_model(&self, provider_id: ProviderId, model_id: ModelId) -> AppCommand {
        AppCommand::LoadModel {
            provider_id,
            model_id,
            options: LoadOptions::default(),
        }
    }

    /// Builds an explicit [`AppCommand::UnloadModel`] for `model_id` on `provider_id`.
    #[must_use]
    pub fn unload_model(&self, provider_id: ProviderId, model_id: ModelId) -> AppCommand {
        AppCommand::UnloadModel {
            provider_id,
            model_id: Some(model_id),
        }
    }

    /// Returns installed/loaded models across enabled providers for the model picker.
    #[must_use]
    pub fn installed_models(&self) -> Vec<(&ProviderUiState, &ModelInfo)> {
        let mut out = Vec::new();
        for provider in self.providers.values() {
            if !provider.config.enabled {
                continue;
            }
            for model in &provider.models {
                if model.downloaded || provider.is_model_loaded(&model.id) {
                    out.push((provider, model));
                }
            }
        }
        out
    }

    /// Installed/loaded models suitable for interactive chat / text generation
    /// (omits embeddings, rerankers, STT/TTS, and image-generation models).
    #[must_use]
    pub fn installed_chat_models(&self) -> Vec<(&ProviderUiState, &ModelInfo)> {
        self.installed_models()
            .into_iter()
            .filter(|(_, model)| model.is_text_generation_model())
            .collect()
    }

    /// Allocation-free check for whether any enabled provider has at least one installed/loaded model.
    #[must_use]
    pub fn has_any_installed_model(&self) -> bool {
        self.providers.values().any(|provider| {
            provider.config.enabled
                && provider
                    .models
                    .iter()
                    .any(|model| model.downloaded || provider.is_model_loaded(&model.id))
        })
    }

    /// Selects a target model for quick inference without triggering an implicit load.
    pub fn select_model(&mut self, provider_id: ProviderId, model_id: ModelId) {
        self.selected_model = Some((provider_id, model_id));
    }

    /// When no model is currently selected and exactly one installed/downloaded model exists
    /// across enabled providers, automatically picks it as the default (lazy — loaded on first send).
    pub fn auto_select_single_installed_model_if_unselected(&mut self) {
        if self.selected_model.is_some() {
            return;
        }
        let installed: Vec<(ProviderId, ModelId, Option<u32>)> = self
            .installed_chat_models()
            .into_iter()
            .map(|(provider, model)| {
                (
                    provider.config.id.clone(),
                    model.id.clone(),
                    model.capabilities.context_length,
                )
            })
            .collect();
        if let [(pid, mid, ctx_len)] = installed.as_slice() {
            self.selected_model = Some((pid.clone(), mid.clone()));
            if self.active_chat.known_context_length.is_none() {
                self.active_chat.known_context_length = *ctx_len;
            }
        }
    }

    /// Returns a human-readable display name if the active conversation's or currently selected
    /// model is actively loading into memory on its provider.
    #[must_use]
    pub fn active_loading_model_label(&self) -> Option<String> {
        let pair = self
            .active_chat
            .conversation
            .as_ref()
            .and_then(|c| Some((c.provider_id.as_ref()?, c.model_id.as_ref()?)))
            .or_else(|| self.selected_model.as_ref().map(|(pid, mid)| (pid, mid)))?;
        let (pid, mid) = pair;
        let provider = self.providers.get(pid)?;
        if !matches!(
            provider.model_load_states.get(mid),
            Some(ModelLoadState::Loading)
        ) {
            return None;
        }
        let label = provider
            .models
            .iter()
            .find(|m| &m.id == mid)
            .map(|m| {
                if m.display_name.trim().is_empty() {
                    m.id.to_string()
                } else {
                    m.display_name.clone()
                }
            })
            .unwrap_or_else(|| mid.to_string());
        Some(label)
    }

    /// Returns `true` while a quick-inference generation stream is active.
    #[must_use]
    pub fn is_streaming(&self) -> bool {
        matches!(self.quick_stream.status, QuickStreamStatus::Streaming)
    }

    /// Returns `true` when the Home quick-inference prompt is ready to submit.
    #[must_use]
    pub fn can_send_quick_prompt(&self) -> bool {
        !self.is_streaming()
            && self.selected_model.is_some()
            && !self.prompt_draft.trim().is_empty()
    }

    /// Captures the drafted prompt, initializes streaming output state, and emits
    /// [`AppCommand::SendQuickPrompt`].
    #[must_use]
    pub fn send_quick_prompt(&mut self) -> Option<AppCommand> {
        if self.is_streaming() {
            return None;
        }
        let (provider_id, model_id) = self.selected_model.clone()?;
        let prompt = self.prompt_draft.trim().to_owned();
        if prompt.is_empty() {
            return None;
        }

        let conversation_id = ConversationId::new_ulid();
        self.quick_stream = QuickStreamState {
            conversation_id: Some(conversation_id.clone()),
            message_id: None,
            provider_id: Some(provider_id.clone()),
            model_id: Some(model_id.clone()),
            submitted_prompt: prompt.clone(),
            content: String::new(),
            reasoning: String::new(),
            reasoning_expanded: self.quick_stream.reasoning_expanded,
            status: QuickStreamStatus::Streaming,
            stats: None,
        };
        self.prompt_draft.clear();

        Some(AppCommand::SendQuickPrompt {
            conversation_id,
            provider_id,
            model_id,
            prompt,
        })
    }

    /// Emits [`AppCommand::CancelGeneration`] for the active quick-inference stream.
    #[must_use]
    pub fn cancel_quick_generation(&self) -> Option<AppCommand> {
        if !self.is_streaming() {
            return None;
        }
        let conversation_id = self.quick_stream.conversation_id.clone()?;
        Some(AppCommand::CancelGeneration { conversation_id })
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

    /// Updates the accent color preset or validated custom hex (`Task 97440`).
    #[must_use]
    pub fn set_accent_color(
        &mut self,
        accent: kestrel_core::domain::AccentColor,
    ) -> Option<AppCommand> {
        if self.settings.accent_color == accent {
            return None;
        }
        self.settings.accent_color = accent;
        Some(AppCommand::UpdateSettings(self.settings.clone()))
    }

    /// Updates the reading column width preference (`Comfortable` / `Wide`, `Task 97440`).
    #[must_use]
    pub fn set_reading_width(
        &mut self,
        width: kestrel_core::domain::ReadingWidth,
    ) -> Option<AppCommand> {
        if self.settings.reading_width == width {
            return None;
        }
        self.settings.reading_width = width;
        Some(AppCommand::UpdateSettings(self.settings.clone()))
    }

    /// Increases UI font scale by 10% (`Ctrl++` / `Ctrl+=`).
    #[must_use]
    pub fn zoom_in(&mut self) -> Option<AppCommand> {
        let next = ((self.settings.font_scale + 0.10) * 100.0).round() / 100.0;
        self.set_font_scale(next)
    }

    /// Decreases UI font scale by 10% (`Ctrl+-`).
    #[must_use]
    pub fn zoom_out(&mut self) -> Option<AppCommand> {
        let next = ((self.settings.font_scale - 0.10) * 100.0).round() / 100.0;
        self.set_font_scale(next)
    }

    /// Resets UI font scale to `1.00x` (`Ctrl+0`).
    #[must_use]
    pub fn zoom_reset(&mut self) -> Option<AppCommand> {
        self.set_font_scale(1.0)
    }

    /// Opens the `Ctrl+K` Quick Search modal and requests focus on its search box.
    pub fn open_quick_search(&mut self) {
        self.quick_search.open = true;
        self.quick_search.focus_input_requested = true;
        self.quick_search.selected_index = 0;
    }

    /// Closes the `Ctrl+K` Quick Search modal and clears pending debounce timers.
    pub fn close_quick_search(&mut self) {
        self.quick_search.open = false;
        self.quick_search.pending_debounce_until_ms = None;
        self.quick_search.focus_input_requested = false;
        self.quick_search.loading = false;
    }

    /// Dispatches an asynchronous FTS5 search command for the current Quick Search query.
    pub fn dispatch_quick_search(&mut self, commands: &mut Vec<AppCommand>) {
        self.quick_search.pending_debounce_until_ms = None;
        let query = self.quick_search.query.clone();
        self.quick_search.last_dispatched_query = query.clone();
        self.quick_search.next_request_id = self.quick_search.next_request_id.saturating_add(1);
        let request_id = self.quick_search.next_request_id;
        self.quick_search.latest_request_id = request_id;
        if query.trim().is_empty() {
            self.quick_search.hits.clear();
            self.quick_search.loading = false;
            self.quick_search.selected_index = 0;
            return;
        }
        self.quick_search.loading = true;
        commands.push(AppCommand::SearchConversations {
            request_id,
            query,
            limit: 12,
        });
    }

    /// Recalls the most recent user prompt into an empty composer (`ArrowUp`).
    pub fn recall_previous_prompt(&mut self) -> bool {
        if !self.active_chat.composer_text.is_empty() {
            return false;
        }
        let recalled = self
            .active_chat
            .messages
            .iter()
            .rev()
            .find(|m| m.message.role == MessageRole::User && !m.message.content.trim().is_empty())
            .map(|m| m.message.content.clone())
            .or_else(|| self.last_submitted_prompt.clone());
        if let Some(prompt) = recalled {
            self.active_chat.composer_text = prompt;
            true
        } else {
            false
        }
    }

    /// Opens the keyboard-accessible confirmation modal for resetting `settings.toml`.
    pub fn request_reset_settings(&mut self) {
        self.confirm_reset_open = true;
        self.pending_confirmation = Some(PendingConfirmation::ResetSettings);
    }

    /// Dismisses the reset-settings confirmation modal without mutating preferences.
    pub fn cancel_reset_settings(&mut self) {
        self.confirm_reset_open = false;
        if matches!(
            self.pending_confirmation,
            Some(PendingConfirmation::ResetSettings)
        ) {
            self.pending_confirmation = None;
        }
    }

    /// Confirms resetting `settings.toml` and emits [`AppCommand::ResetSettings`].
    #[must_use]
    pub fn confirm_reset_settings(&mut self) -> AppCommand {
        self.confirm_reset_open = false;
        self.pending_confirmation = None;
        self.pending_window_size = None;
        AppCommand::ResetSettings
    }

    /// Returns `true` when `conversation_id` currently has an active generation stream.
    #[must_use]
    pub fn is_conversation_streaming(&self, conversation_id: &ConversationId) -> bool {
        self.streaming_conversations.contains_key(conversation_id)
    }

    /// Returns `true` when the currently active conversation thread is streaming.
    #[must_use]
    pub fn active_conversation_streaming(&self) -> bool {
        self.active_chat
            .conversation
            .as_ref()
            .is_some_and(|c| self.is_conversation_streaming(&c.id))
    }

    /// Resolves effective capabilities for `(provider_id, model_id)` merging cached provider
    /// metadata with any local [`ModelUserSettings`] capability overrides loaded or saved in UI.
    #[must_use]
    pub fn resolved_model_capabilities(
        &self,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> ModelCapabilities {
        let base = self
            .providers
            .get(provider_id)
            .and_then(|p| p.models.iter().find(|m| &m.id == model_id))
            .map(|m| m.capabilities)
            .unwrap_or_default();
        if let Some((overrides, ctx_override)) = self
            .model_capability_overrides
            .get(&(provider_id.clone(), model_id.clone()))
        {
            resolve_model_capabilities(base, Some(overrides), *ctx_override)
        } else {
            base
        }
    }

    /// Returns `true` when the currently selected model resolves `supports_vision == Supported`.
    #[must_use]
    pub fn active_model_supports_vision(&self) -> bool {
        self.selected_model.as_ref().is_some_and(|(pid, mid)| {
            self.resolved_model_capabilities(pid, mid).supports_vision
                == CapabilitySupport::Supported
        })
    }

    /// Stages a local file path (image or document) for submission (read off-thread by `kestrel-core`).
    pub fn stage_image_file(&mut self, path: PathBuf) -> bool {
        if self.active_chat.ephemeral {
            self.error_banner = Some(
                "Temporary Chat does not read files from disk; switch to a regular chat to attach local files."
                    .to_owned(),
            );
            return false;
        }
        if path.as_os_str().is_empty() {
            self.error_banner = Some("Attachment file path must not be empty.".to_owned());
            return false;
        }
        if self.active_chat.staged_images.iter().any(
            |existing| matches!(&existing.source, StagedImageSource::FilePath(p) if p == &path),
        ) {
            return true;
        }
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("attachment")
            .to_owned();
        let is_image = looks_like_image_filename(&filename);
        if is_image && !self.active_model_supports_vision() {
            self.error_banner = Some(format!(
                "Cannot attach image '{filename}': current model does not report vision support. Choose a vision model or set Vision -> Supported in Models -> Options."
            ));
            return false;
        }
        if self.active_chat.staged_images.len() >= MAX_IMAGES_PER_MESSAGE {
            self.error_banner = Some(format!(
                "At most {MAX_IMAGES_PER_MESSAGE} files can be attached to a single message."
            ));
            return false;
        }
        self.active_chat.staged_images.push(StagedImageUi {
            filename,
            source: StagedImageSource::FilePath(path),
            size_bytes: None,
            mime_type: None,
            is_image,
        });
        true
    }

    /// Stages multiple local file paths (from drag-and-drop or the native multi-file dialog).
    pub fn stage_attachment_files(&mut self, paths: Vec<PathBuf>) -> usize {
        let mut staged = 0usize;
        for path in paths {
            if self.stage_image_file(path) {
                staged += 1;
            }
        }
        staged
    }

    /// Stages inline image bytes (e.g. from clipboard/memory), validating magic bytes & size.
    pub fn stage_image_bytes(&mut self, filename: String, bytes: Vec<u8>) -> bool {
        if !self.active_model_supports_vision() {
            self.error_banner = Some(
                "Current model does not report vision support. Choose a vision model or set Vision -> Supported in Models -> Options."
                    .to_owned(),
            );
            return false;
        }
        if self.active_chat.staged_images.len() >= MAX_IMAGES_PER_MESSAGE {
            self.error_banner = Some(format!(
                "At most {MAX_IMAGES_PER_MESSAGE} files can be attached to a single message."
            ));
            return false;
        }
        let mime = match validate_image_bytes(&bytes) {
            Ok(mime) => mime,
            Err(err) => {
                self.error_banner = Some(err.to_string());
                return false;
            }
        };
        let display_name = if filename.trim().is_empty() {
            "image".to_owned()
        } else {
            filename.trim().to_owned()
        };
        let size_bytes = bytes.len() as u64;
        self.active_chat.staged_images.push(StagedImageUi {
            filename: display_name,
            source: StagedImageSource::Bytes(bytes),
            size_bytes: Some(size_bytes),
            mime_type: Some(mime.to_owned()),
            is_image: is_image_mime(mime),
        });
        true
    }

    /// Removes a staged composer attachment by index.
    pub fn remove_staged_image(&mut self, index: usize) {
        if index < self.active_chat.staged_images.len() {
            self.active_chat.staged_images.remove(index);
        }
    }

    /// Returns `(filename, mime_type, size_bytes)` badges for a message in the active thread.
    #[must_use]
    pub fn attachment_badges_for_message(
        &self,
        message_id: &MessageId,
    ) -> Vec<(String, String, u64)> {
        if let Some(atts) = self.active_chat.attachments.get(message_id) {
            return atts
                .iter()
                .map(|a| (a.filename.clone(), a.mime_type.clone(), a.size_bytes))
                .collect();
        }
        if let Some(eph) = self.active_chat.ephemeral_attachments.get(message_id) {
            return eph
                .iter()
                .map(|(name, part)| {
                    (
                        name.clone(),
                        part.mime_type.clone(),
                        part.bytes.len() as u64,
                    )
                })
                .collect();
        }
        Vec::new()
    }

    /// Returns to the clean Home screen for a fresh chat without creating an empty SQLite row
    /// until the user sends the first message.
    pub fn begin_new_chat(&mut self, commands: &mut Vec<AppCommand>) {
        if self.active_chat.ephemeral
            && let Some(cmd) = self.cancel_active_generation()
        {
            commands.push(cmd);
        }
        self.active_view = ActiveView::Home;
        self.sidebar_renaming = None;
        self.open_resource_previews.clear();
        self.active_preview_resource_id = None;
        self.workspace_selected_file = None;
        if self.active_chat.pending_plan_mode {
            commands.push(AppCommand::SetPendingPlanMode { enabled: false });
        }
        self.active_chat = ActiveConversationState {
            system_prompt_draft: self.settings.default_system_prompt.clone(),
            focus_composer_requested: true,
            ..Default::default()
        };
        if let Some((pid, mid)) = &self.selected_model {
            let caps = self.resolved_model_capabilities(pid, mid);
            self.active_chat.known_context_length = caps.context_length;
        }
    }

    /// Starts an ephemeral (memory-only) chat session that never writes to SQLite or `search_fts`.
    /// Preserves any unsubmitted `composer_text` when toggling from an empty Home screen.
    pub fn begin_temporary_chat(&mut self, commands: &mut Vec<AppCommand>) {
        if self.active_chat.ephemeral
            && let Some(cmd) = self.cancel_active_generation()
        {
            commands.push(cmd);
        }
        let preserved_draft = if self.active_chat.messages.is_empty() {
            std::mem::take(&mut self.active_chat.composer_text)
        } else {
            String::new()
        };
        self.active_view = ActiveView::Home;
        self.sidebar_renaming = None;
        let (provider_id, model_id) = match &self.selected_model {
            Some((pid, mid)) => (Some(pid.clone()), Some(mid.clone())),
            None => (None, None),
        };
        let temp_record = ConversationRecord {
            id: ConversationId::new_ulid(),
            title: "Temporary Chat".to_owned(),
            project_id: None,
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 0,
            updated_at: 0,
        };
        let mut next = ActiveConversationState {
            conversation: Some(temp_record),
            ephemeral: true,
            composer_text: preserved_draft,
            system_prompt_draft: String::new(),
            focus_composer_requested: true,
            ..Default::default()
        };
        if let (Some(pid), Some(mid)) = (&provider_id, &model_id) {
            next.known_context_length = self.resolved_model_capabilities(pid, mid).context_length;
        }
        self.active_chat = next;
    }

    /// Discards the active temporary chat (cancelling any in-flight stream) and returns to Home.
    /// Preserves unsubmitted `composer_text` if the temporary chat had no messages yet.
    pub fn discard_temporary_chat(&mut self, commands: &mut Vec<AppCommand>) {
        if !self.active_chat.ephemeral {
            return;
        }
        if let Some(cmd) = self.cancel_active_generation() {
            commands.push(cmd);
        }
        let preserved_draft = if self.active_chat.messages.is_empty() {
            std::mem::take(&mut self.active_chat.composer_text)
        } else {
            String::new()
        };
        if self.active_chat.pending_plan_mode {
            commands.push(AppCommand::SetPendingPlanMode { enabled: false });
        }
        self.active_chat = ActiveConversationState {
            composer_text: preserved_draft,
            system_prompt_draft: self.settings.default_system_prompt.clone(),
            focus_composer_requested: true,
            ..Default::default()
        };
        if let Some((pid, mid)) = &self.selected_model {
            self.active_chat.known_context_length =
                self.resolved_model_capabilities(pid, mid).context_length;
        }
    }

    /// Rolls back optimistic UI streaming state when `AppCommand::SendEphemeralMessage` fails to enqueue.
    pub fn rollback_ephemeral_dispatch(
        &mut self,
        conversation_id: &ConversationId,
        assistant_message_id: &MessageId,
        error: String,
    ) {
        self.streaming_conversations.remove(conversation_id);
        self.ephemeral_stream_ids.remove(conversation_id);
        if self
            .active_chat
            .conversation
            .as_ref()
            .is_some_and(|c| &c.id == conversation_id)
            && let Some(entry) = self
                .active_chat
                .messages
                .iter_mut()
                .find(|m| &m.message.id == assistant_message_id)
        {
            entry.message.status = MessageStatus::Error;
            entry.message.error_message = Some(error);
            entry.content_revision = entry.content_revision.saturating_add(1);
        }
    }

    /// Opens an existing conversation thread from the sidebar.
    pub fn select_conversation(
        &mut self,
        conversation_id: ConversationId,
        commands: &mut Vec<AppCommand>,
    ) {
        if self.active_chat.ephemeral
            && let Some(cmd) = self.cancel_active_generation()
        {
            commands.push(cmd);
        }
        self.active_view = ActiveView::Home;
        self.sidebar_renaming = None;
        let prev_effective_project = self.effective_project_id().cloned();
        let bound_project = self
            .conversations
            .iter()
            .find(|c| c.id == conversation_id)
            .and_then(|c| c.project_id.clone());
        commands.push(AppCommand::LoadConversation { conversation_id });
        if let Some(pid) = bound_project
            && prev_effective_project.as_ref() != Some(&pid)
        {
            commands.push(AppCommand::LoadProjectFiles {
                project_id: pid.clone(),
            });
            commands.push(AppCommand::ReloadSkills {
                project_id: Some(pid),
            });
        }
    }

    /// Submits the active chat composer using the selected model (lazy load on send).
    pub fn submit_composer(&mut self, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() {
            return;
        }
        let raw_content = self.active_chat.composer_text.trim().to_owned();
        if let Some(parsed) = kestrel_core::slash_commands::parse_slash_command(&raw_content) {
            self.active_chat.composer_text.clear();
            let active_cid = self.active_chat.conversation.as_ref().map(|c| c.id.clone());
            match parsed.command {
                kestrel_core::slash_commands::SlashCommand::Status => {
                    self.agent_panel_open = true;
                    self.agent_panel_tab = AgentPanelTab::Activity;
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Compact => {
                    self.context_inspector_open = true;
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Diff => {
                    self.agent_panel_open = true;
                    self.agent_panel_tab = AgentPanelTab::Files;
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Study => {
                    self.open_learn();
                    commands.push(AppCommand::LoadLearnNotebooks);
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Trace => {
                    self.active_view = ActiveView::Activity;
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Remember => {
                    if self.active_chat.ephemeral {
                        self.error_banner =
                            Some("Memory cannot be saved from a Temporary Chat.".to_owned());
                        return;
                    }
                    let text = parsed.args.trim().to_owned();
                    if text.is_empty() {
                        self.open_memory();
                        return;
                    }
                    let pid = self.active_project().map(|p| p.id.clone());
                    let source_ref = match &active_cid {
                        Some(cid) => format!("conv:{cid}:slash:remember"),
                        None => "user:slash:remember".to_owned(),
                    };
                    commands.push(AppCommand::SaveMessageToMemory {
                        project_id: pid,
                        conversation_id: active_cid,
                        title: String::new(),
                        content: text,
                        source_ref,
                    });
                    self.memory_status_notice = Some("Saved note to memory.".to_owned());
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Plan => {
                    self.active_chat.pending_plan_mode = true;
                    if parsed.args.is_empty() {
                        return;
                    }
                    self.active_chat.composer_text = parsed.args;
                }
                kestrel_core::slash_commands::SlashCommand::Research => {
                    if parsed.args.is_empty() {
                        if let Some(cid) = active_cid {
                            self.active_harnesses
                                .insert(cid.clone(), kestrel_core::harness::HarnessId::Research);
                            self.harness_explicit.insert(cid.clone(), true);
                            commands.push(AppCommand::SetHarnessMode {
                                conversation_id: cid,
                                harness: Some(kestrel_core::harness::HarnessId::Research),
                            });
                        }
                        return;
                    }
                    let Some((provider_id, model_id)) = self.selected_model.clone() else {
                        self.error_banner =
                            Some("Select a model before starting Deep Research.".to_owned());
                        return;
                    };
                    commands.push(AppCommand::StartDeepResearch {
                        conversation_id: active_cid,
                        project_id: self.active_project_id.clone(),
                        provider_id,
                        model_id,
                        topic: parsed.args,
                        budget: kestrel_core::research::ResearchBudget::default(),
                    });
                    return;
                }
                kestrel_core::slash_commands::SlashCommand::Code
                | kestrel_core::slash_commands::SlashCommand::Doc
                | kestrel_core::slash_commands::SlashCommand::Sql => {
                    if let Some(harness) = parsed.command.spec().target_harness
                        && let Some(cid) = active_cid
                    {
                        self.active_harnesses.insert(cid.clone(), harness);
                        self.harness_explicit.insert(cid.clone(), true);
                        commands.push(AppCommand::SetHarnessMode {
                            conversation_id: cid,
                            harness: Some(harness),
                        });
                    }
                    if parsed.args.is_empty() {
                        return;
                    }
                    self.active_chat.composer_text = parsed.args;
                }
            }
        }
        let Some((provider_id, model_id)) = self.selected_model.clone() else {
            return;
        };
        let content = self.active_chat.composer_text.trim().to_owned();
        let has_staged_attachments = !self.active_chat.staged_images.is_empty();
        let has_staged_raster_images = self.active_chat.staged_images.iter().any(|i| i.is_image);
        if content.is_empty() && !has_staged_attachments {
            return;
        }
        if has_staged_raster_images && !self.active_model_supports_vision() {
            self.error_banner = Some(
                "Current model does not report vision support. Remove attached images, pick a vision model, or set Vision -> Supported in Models -> Options."
                    .to_owned(),
            );
            return;
        }

        if self.active_chat.ephemeral {
            let mut prepared_images: Vec<(String, ImagePart)> =
                Vec::with_capacity(self.active_chat.staged_images.len());
            for item in &self.active_chat.staged_images {
                match &item.source {
                    StagedImageSource::Bytes(bytes) => match validate_image_bytes(bytes) {
                        Ok(mime) => prepared_images.push((
                            item.filename.clone(),
                            ImagePart {
                                mime_type: mime.to_owned(),
                                bytes: bytes.clone(),
                            },
                        )),
                        Err(err) => {
                            self.error_banner = Some(err.to_string());
                            return;
                        }
                    },
                    StagedImageSource::FilePath(_) => {
                        self.error_banner = Some(
                            "Temporary Chat only supports in-memory image drops (zero disk I/O)."
                                .to_owned(),
                        );
                        return;
                    }
                }
            }
            self.active_chat.composer_text.clear();
            self.active_chat.staged_images.clear();
            self.active_chat.attach_popover_open = false;
            self.active_chat.attach_path_draft.clear();
            self.active_chat.sticky_scroll = true;
            self.active_chat.pending_scroll_to_bottom = true;
            self.active_chat.jump_to_bottom_visible = false;

            let conv_id = self
                .active_chat
                .conversation
                .as_ref()
                .map(|c| c.id.clone())
                .unwrap_or_else(ConversationId::new_ulid);
            let parent_id = self
                .active_chat
                .messages
                .last()
                .map(|m| m.message.id.clone());
            let user_msg = Message {
                id: MessageId::new_ulid(),
                conversation_id: conv_id.clone(),
                parent_id,
                role: MessageRole::User,
                content,
                reasoning: None,
                status: MessageStatus::Completed,
                provider_id: None,
                model_id: None,
                error_code: None,
                error_message: None,
                usage: None,
                metadata: Default::default(),
                created_at: 0,
                completed_at: Some(0),
            };
            if !prepared_images.is_empty() {
                self.active_chat
                    .ephemeral_attachments
                    .insert(user_msg.id.clone(), prepared_images);
            }
            let assistant_id = MessageId::new_ulid();
            let assistant_msg = Message {
                id: assistant_id.clone(),
                conversation_id: conv_id.clone(),
                parent_id: Some(user_msg.id.clone()),
                role: MessageRole::Assistant,
                content: String::new(),
                reasoning: None,
                status: MessageStatus::Streaming,
                provider_id: Some(provider_id.clone()),
                model_id: Some(model_id.clone()),
                error_code: None,
                error_message: None,
                usage: None,
                metadata: Default::default(),
                created_at: 0,
                completed_at: None,
            };
            self.active_chat
                .messages
                .push(MessageUiEntry::from_message(user_msg));
            let history: Vec<ChatMessage> = self
                .active_chat
                .messages
                .iter()
                .filter_map(|m| {
                    let images: Vec<ImagePart> = self
                        .active_chat
                        .ephemeral_attachments
                        .get(&m.message.id)
                        .map(|list| list.iter().map(|(_, p)| p.clone()).collect())
                        .unwrap_or_default();
                    if m.message.content.is_empty() && images.is_empty() {
                        None
                    } else {
                        Some(ChatMessage {
                            role: m.message.role,
                            content: m.message.content.clone(),
                            images,
                            tool_calls: Vec::new(),
                            tool_call_id: None,
                        })
                    }
                })
                .collect();
            self.active_chat
                .messages
                .push(MessageUiEntry::from_message(assistant_msg));
            let (system_prompt, params) = self
                .active_chat
                .conversation
                .as_ref()
                .map(|c| (c.system_prompt.clone(), c.params.clone()))
                .unwrap_or_default();
            self.ephemeral_stream_ids.insert(conv_id.clone());
            self.streaming_conversations
                .insert(conv_id.clone(), assistant_id.clone());
            commands.push(AppCommand::SendEphemeralMessage {
                conversation_id: conv_id,
                assistant_message_id: assistant_id,
                provider_id,
                model_id,
                history,
                system_prompt,
                params,
            });
            return;
        }

        if !content.is_empty() {
            self.last_submitted_prompt = Some(content.clone());
        }
        self.active_chat.composer_text.clear();
        let staged = std::mem::take(&mut self.active_chat.staged_images);
        self.active_chat.attach_popover_open = false;
        self.active_chat.attach_path_draft.clear();
        self.active_chat.sticky_scroll = true;
        self.active_chat.pending_scroll_to_bottom = true;
        self.active_chat.jump_to_bottom_visible = false;

        let conversation_id = self.active_chat.conversation.as_ref().map(|c| c.id.clone());
        let assistant_id = if conversation_id.is_none() {
            self.active_chat.pending_assistant_id.take()
        } else {
            None
        };
        let project_id = if conversation_id.is_none() {
            self.active_project_id.clone()
        } else {
            None
        };
        if staged.is_empty() && assistant_id.is_none() && project_id.is_none() {
            commands.push(AppCommand::SendMessage {
                conversation_id,
                provider_id,
                model_id,
                content,
            });
        } else {
            let images = staged
                .into_iter()
                .map(|item| StagedImageInput {
                    filename: item.filename,
                    source: item.source,
                })
                .collect();
            commands.push(AppCommand::SendMessageWithImages {
                conversation_id,
                provider_id,
                model_id,
                assistant_id,
                project_id,
                content,
                images,
            });
        }
    }

    /// Commits an active inline message edit (`EditMessage`).
    pub fn submit_message_edit(&mut self, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() || self.active_chat.ephemeral {
            return;
        }
        let Some(conversation_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone())
        else {
            return;
        };
        let Some((message_id, draft)) = self.active_chat.editing_message.clone() else {
            return;
        };
        let trimmed = draft.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.active_chat.editing_message = None;
        commands.push(AppCommand::EditMessage {
            conversation_id,
            message_id,
            new_content: trimmed,
        });
    }

    /// Dispatches [`AppCommand::RegenerateMessage`] (or an in-memory ephemeral re-run).
    pub fn request_regenerate(&mut self, message_id: MessageId, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() {
            return;
        }
        let Some(conversation_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone())
        else {
            return;
        };
        self.active_chat.sticky_scroll = true;
        self.active_chat.pending_scroll_to_bottom = true;
        self.active_chat.jump_to_bottom_visible = false;

        if self.active_chat.ephemeral {
            let Some((provider_id, model_id)) = self.selected_model.clone() else {
                return;
            };
            let Some(pos) = self.active_chat.messages.iter().position(|m| {
                m.message.id == message_id && m.message.role == MessageRole::Assistant
            }) else {
                return;
            };
            self.active_chat.messages.truncate(pos);
            let history: Vec<ChatMessage> = self
                .active_chat
                .messages
                .iter()
                .filter_map(|m| {
                    let images: Vec<ImagePart> = self
                        .active_chat
                        .ephemeral_attachments
                        .get(&m.message.id)
                        .map(|list| list.iter().map(|(_, p)| p.clone()).collect())
                        .unwrap_or_default();
                    if m.message.content.is_empty() && images.is_empty() {
                        None
                    } else {
                        Some(ChatMessage {
                            role: m.message.role,
                            content: m.message.content.clone(),
                            images,
                            tool_calls: Vec::new(),
                            tool_call_id: None,
                        })
                    }
                })
                .collect();
            if history.is_empty() {
                return;
            }
            let parent_id = self
                .active_chat
                .messages
                .last()
                .map(|m| m.message.id.clone());
            let assistant_id = MessageId::new_ulid();
            let assistant_msg = Message {
                id: assistant_id.clone(),
                conversation_id: conversation_id.clone(),
                parent_id,
                role: MessageRole::Assistant,
                content: String::new(),
                reasoning: None,
                status: MessageStatus::Streaming,
                provider_id: Some(provider_id.clone()),
                model_id: Some(model_id.clone()),
                error_code: None,
                error_message: None,
                usage: None,
                metadata: Default::default(),
                created_at: 0,
                completed_at: None,
            };
            self.active_chat
                .messages
                .push(MessageUiEntry::from_message(assistant_msg));
            let (system_prompt, params) = self
                .active_chat
                .conversation
                .as_ref()
                .map(|c| (c.system_prompt.clone(), c.params.clone()))
                .unwrap_or_default();
            self.ephemeral_stream_ids.insert(conversation_id.clone());
            self.streaming_conversations
                .insert(conversation_id.clone(), assistant_id.clone());
            commands.push(AppCommand::SendEphemeralMessage {
                conversation_id,
                assistant_message_id: assistant_id,
                provider_id,
                model_id,
                history,
                system_prompt,
                params,
            });
            return;
        }

        commands.push(AppCommand::RegenerateMessage {
            conversation_id,
            message_id,
        });
    }

    /// Dispatches capability-gated [`AppCommand::ContinueMessage`] for a stopped assistant message.
    pub fn request_continue(&mut self, message_id: MessageId, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() || self.active_chat.ephemeral {
            return;
        }
        let Some(conversation_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone())
        else {
            return;
        };
        self.active_chat.sticky_scroll = true;
        self.active_chat.pending_scroll_to_bottom = true;
        self.active_chat.jump_to_bottom_visible = false;
        commands.push(AppCommand::ContinueMessage {
            conversation_id,
            message_id,
        });
    }

    /// Switches the active conversation branch to `target_message_id` (`< 1 / N >`).
    pub fn request_switch_branch(
        &mut self,
        target_message_id: MessageId,
        commands: &mut Vec<AppCommand>,
    ) {
        if self.active_conversation_streaming() || self.active_chat.ephemeral {
            return;
        }
        let Some(conversation_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone())
        else {
            return;
        };
        commands.push(AppCommand::SwitchMessageBranch {
            conversation_id,
            target_message_id,
        });
    }

    /// Cancels generation on the active conversation (or falls back to quick-stream cancel).
    #[must_use]
    pub fn cancel_active_generation(&self) -> Option<AppCommand> {
        if let Some(conv) = &self.active_chat.conversation
            && self.is_conversation_streaming(&conv.id)
        {
            return Some(AppCommand::CancelGeneration {
                conversation_id: conv.id.clone(),
            });
        }
        self.cancel_quick_generation()
    }

    /// Opens the confirmation modal for deleting a conversation.
    pub fn request_delete_conversation(&mut self, id: ConversationId, title: String) {
        self.confirm_reset_open = false;
        self.pending_confirmation = Some(PendingConfirmation::DeleteConversation { id, title });
    }

    /// Opens the confirmation modal for deleting a message subtree.
    pub fn request_delete_message(
        &mut self,
        conversation_id: ConversationId,
        message_id: MessageId,
    ) {
        self.confirm_reset_open = false;
        self.pending_confirmation = Some(PendingConfirmation::DeleteMessage {
            conversation_id,
            message_id,
        });
    }

    /// Cancels any open confirmation modal without side effects.
    pub fn cancel_pending_confirmation(&mut self) {
        self.confirm_reset_open = false;
        self.pending_confirmation = None;
    }

    /// Confirms the currently open modal and pushes the corresponding [`AppCommand`].
    pub fn confirm_pending_action(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(pending) = self.pending_confirmation.take() else {
            if self.confirm_reset_open {
                commands.push(self.confirm_reset_settings());
            }
            return;
        };
        self.confirm_reset_open = false;
        match pending {
            PendingConfirmation::ResetSettings => {
                self.pending_window_size = None;
                commands.push(AppCommand::ResetSettings);
            }
            PendingConfirmation::DeleteConversation { id, .. } => {
                commands.push(AppCommand::DeleteConversation {
                    conversation_id: id,
                });
            }
            PendingConfirmation::DeleteMessage {
                conversation_id,
                message_id,
            } => {
                commands.push(AppCommand::DeleteMessage {
                    conversation_id,
                    message_id,
                });
            }
            PendingConfirmation::DeleteModel {
                provider_id,
                model_id,
            } => {
                commands.push(AppCommand::DeleteModel {
                    provider_id,
                    model_id,
                    confirm: true,
                });
            }
            PendingConfirmation::DeleteProvider { provider_id, .. } => {
                commands.push(AppCommand::DeleteProvider { provider_id });
            }
            PendingConfirmation::DeleteAssistant { assistant_id, .. } => {
                commands.push(AppCommand::DeleteAssistant { assistant_id });
            }
            PendingConfirmation::DeleteMcpServer { server_id, .. } => {
                commands.push(AppCommand::DeleteMcpServer { server_id });
            }
            PendingConfirmation::DeleteProject { project_id, .. } => {
                commands.push(AppCommand::DeleteProject { project_id });
            }
            PendingConfirmation::DeleteMemory { id, .. } => {
                commands.push(AppCommand::DeleteMemory { id });
            }
            PendingConfirmation::DeleteDecision { id, .. } => {
                if self.decision_superseding_id.as_ref() == Some(&id) {
                    self.decision_superseding_id = None;
                }
                commands.push(AppCommand::DeleteDecision { id });
            }
            PendingConfirmation::DeleteSkill { scope, slug } => {
                commands.push(AppCommand::DeleteSkill { scope, slug });
            }
            PendingConfirmation::DeletePromptTemplate { template_id, .. } => {
                commands.push(AppCommand::DeletePromptTemplate { template_id });
            }
        }
    }

    /// Switches to the Projects workspace management view.
    pub fn open_projects(&mut self) {
        self.active_view = ActiveView::Projects;
    }

    /// Activates a project filter (or `None` for All Chats) and loads its shared files & skills.
    pub fn select_project(
        &mut self,
        project_id: Option<ProjectId>,
        commands: &mut Vec<AppCommand>,
    ) {
        if self.active_project_id != project_id {
            self.reset_workspace_browser_for_project(project_id.as_ref());
        }
        self.active_project_id = project_id.clone();
        if let Some(pid) = project_id.clone() {
            commands.push(AppCommand::LoadProjectFiles {
                project_id: pid.clone(),
            });
            commands.push(AppCommand::ListProjectArtifactVersions { project_id: pid });
        }
        commands.push(AppCommand::ReloadSkills { project_id });
    }

    /// Opens a project workspace in the chat view: activates the project scope and either keeps
    /// an already-open conversation in that project, loads its most recent chat, or opens a
    /// clean Home composer bound to that project.
    pub fn open_project(&mut self, project_id: ProjectId, commands: &mut Vec<AppCommand>) {
        self.select_project(Some(project_id.clone()), commands);
        let already_in_project = self
            .active_chat
            .conversation
            .as_ref()
            .is_some_and(|c| c.project_id.as_ref() == Some(&project_id));
        if already_in_project {
            self.active_view = ActiveView::Home;
            return;
        }
        if let Some(latest_id) = self
            .conversations
            .iter()
            .find(|c| !c.archived && c.project_id.as_ref() == Some(&project_id))
            .map(|c| c.id.clone())
        {
            self.select_conversation(latest_id, commands);
        } else {
            self.begin_new_chat(commands);
        }
    }

    fn reset_workspace_browser_for_project(&mut self, next_project: Option<&ProjectId>) {
        self.workspace_browser_path = ".".to_owned();
        if let Some((ref selected_project, _)) = self.workspace_selected_file
            && Some(selected_project) != next_project
        {
            self.workspace_selected_file = None;
        }
    }

    /// Returns the project governing the current chat view:
    /// - When a conversation is loaded, returns **strictly** that conversation's bound `project_id`
    ///   (never leaking another project's workspace into an unrelated chat).
    /// - When drafting a brand-new conversation on Home, returns `active_project_id` if opened from a project.
    #[must_use]
    pub fn effective_project_id(&self) -> Option<&ProjectId> {
        if let Some(conv) = self.active_chat.conversation.as_ref() {
            conv.project_id.as_ref()
        } else {
            self.active_project_id.as_ref()
        }
    }

    /// Returns the [`ProjectRecord`] for [`Self::effective_project_id`], if loaded.
    #[must_use]
    pub fn effective_project(&self) -> Option<&ProjectRecord> {
        let pid = self.effective_project_id()?;
        self.projects.iter().find(|p| &p.id == pid)
    }

    /// Returns the anchored [`GoalContract`] for the active conversation, if any.
    #[must_use]
    pub fn active_goal_contract(&self) -> Option<&GoalContract> {
        let cid = self.active_chat.conversation.as_ref().map(|c| &c.id)?;
        self.goal_contracts.get(cid)
    }

    /// Returns the latest deterministic [`DriftReport`] for the active conversation, if any.
    #[must_use]
    pub fn active_goal_drift(&self) -> Option<&DriftReport> {
        let cid = self.active_chat.conversation.as_ref().map(|c| &c.id)?;
        self.goal_drift.get(cid)
    }

    /// Returns the latest deterministic [`OmissionReport`] for the active conversation, if any.
    #[must_use]
    pub fn active_goal_omissions(&self) -> Option<&OmissionReport> {
        let cid = self.active_chat.conversation.as_ref().map(|c| &c.id)?;
        self.goal_omissions.get(cid)
    }

    /// Switches to the Skills & Prompt Templates view and reloads skills for the active scope.
    pub fn open_skills(&mut self, commands: &mut Vec<AppCommand>) {
        self.active_view = ActiveView::Skills;
        commands.push(AppCommand::ReloadSkills {
            project_id: self.effective_project_id().cloned(),
        });
    }

    /// Returns true if the effective active project has a non-empty local `root_dir`.
    #[must_use]
    pub fn active_project_has_root_dir(&self) -> bool {
        self.effective_project()
            .and_then(|p| p.root_dir.as_deref())
            .is_some_and(|r| !r.trim().is_empty())
    }

    /// Starts creating a new Agent Skill (`SKILL.md`).
    pub fn begin_new_skill(&mut self) {
        self.skill_draft = Some(SkillDraft::default());
    }

    /// Opens an existing discovered Agent Skill for in-app editing.
    pub fn begin_edit_skill(&mut self, skill: &SkillRecord) {
        self.skill_draft = Some(SkillDraft {
            is_edit: true,
            slug: skill.slug.clone(),
            name: skill.name.clone(),
            description: skill.description.clone(),
            scope_is_project: matches!(skill.scope, SkillScope::Project(_)),
            original_scope: Some(skill.scope.clone()),
            tags_csv: skill.tags.join(", "),
            body: skill.body.clone(),
            validation_error: None,
        });
    }

    /// Validates the active [`SkillDraft`] and emits [`AppCommand::SaveSkill`].
    pub fn submit_skill_draft(&mut self, commands: &mut Vec<AppCommand>) {
        let active_pid = self.active_project_id.clone();
        let Some(draft) = self.skill_draft.as_mut() else {
            return;
        };
        let slug = match normalize_skill_slug(&draft.slug) {
            Ok(s) => s,
            Err(err) => {
                draft.validation_error = Some(err.to_string());
                return;
            }
        };
        if draft.name.trim().is_empty() {
            draft.validation_error = Some("Skill name must not be empty.".to_owned());
            return;
        }
        if draft.body.trim().is_empty() {
            draft.validation_error = Some("Skill instructions body must not be empty.".to_owned());
            return;
        }
        let scope = if let Some(orig) = draft.original_scope.clone() {
            orig
        } else if draft.scope_is_project {
            match active_pid {
                Some(pid) => SkillScope::Project(pid),
                None => {
                    draft.validation_error = Some(
                        "Select an active project first for project-scoped skills.".to_owned(),
                    );
                    return;
                }
            }
        } else {
            SkillScope::Global
        };
        let tags: Vec<String> = draft
            .tags_csv
            .split(',')
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        commands.push(AppCommand::SaveSkill(SkillWriteRequest {
            slug,
            name: draft.name.trim().to_owned(),
            description: draft.description.trim().to_owned(),
            scope,
            tags,
            body: draft.body.clone(),
        }));
        self.skill_draft = None;
    }

    /// Emits [`AppCommand::InstallSkillFromDir`] for the entered external package path.
    pub fn submit_install_skill(&mut self, commands: &mut Vec<AppCommand>) {
        let path_str = self.skill_install_path_draft.trim().to_owned();
        if path_str.is_empty() {
            return;
        }
        let scope = if self.skill_install_to_project {
            match self.active_project_id.clone() {
                Some(pid) => SkillScope::Project(pid),
                None => SkillScope::Global,
            }
        } else {
            SkillScope::Global
        };
        commands.push(AppCommand::InstallSkillFromDir {
            source_dir: PathBuf::from(path_str),
            scope,
        });
        self.skill_install_path_draft.clear();
    }

    /// Starts creating a new reusable Prompt Template.
    pub fn begin_new_template(&mut self) {
        self.template_draft = Some(PromptTemplateDraft::default());
    }

    /// Opens an existing Prompt Template for editing.
    pub fn begin_edit_template(&mut self, tpl: &PromptTemplateRecord) {
        self.template_draft = Some(PromptTemplateDraft {
            id: Some(tpl.id.clone()),
            name: tpl.name.clone(),
            description: tpl.description.clone(),
            category: tpl.category.clone(),
            body: tpl.body.clone(),
            skill_slug: tpl.skill_slug.clone().unwrap_or_default(),
            validation_error: None,
        });
    }

    /// Validates the active [`PromptTemplateDraft`] and emits [`AppCommand::UpsertPromptTemplate`].
    pub fn submit_template_draft(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(draft) = self.template_draft.as_mut() else {
            return;
        };
        if draft.name.trim().is_empty() {
            draft.validation_error = Some("Template name must not be empty.".to_owned());
            return;
        }
        if draft.body.trim().is_empty() {
            draft.validation_error = Some("Template body must not be empty.".to_owned());
            return;
        }
        let now = kestrel_core::chat_service::unix_timestamp_secs();
        let vars: Vec<String> = extract_template_variables(&draft.body)
            .into_iter()
            .map(|v| v.name)
            .collect();
        let skill_slug = {
            let trimmed = draft.skill_slug.trim().trim_start_matches('@');
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_ascii_lowercase())
            }
        };
        let record = PromptTemplateRecord {
            id: draft.id.clone().unwrap_or_else(PromptTemplateId::new_ulid),
            name: draft.name.trim().to_owned(),
            description: draft.description.trim().to_owned(),
            category: draft.category.trim().to_owned(),
            body: draft.body.clone(),
            variables: vars,
            skill_slug,
            assistant_id: None,
            created_at: now,
            updated_at: now,
        };
        commands.push(AppCommand::UpsertPromptTemplate(record));
        self.template_draft = None;
    }

    /// Opens the variable-fill modal for `template_id` (or inserts immediately if it has no variables).
    pub fn open_apply_template(&mut self, template_id: PromptTemplateId) {
        let Some(tpl) = self
            .prompt_templates
            .iter()
            .find(|t| t.id == template_id)
            .cloned()
        else {
            return;
        };
        let specs = extract_template_variables(&tpl.body);
        if specs.is_empty() {
            let mut text = tpl.body;
            if let Some(ref slug) = tpl.skill_slug {
                text = format!("@{slug} {text}");
            }
            self.active_chat.composer_text = text;
            self.active_chat.focus_composer_requested = true;
            self.active_view = ActiveView::Home;
            return;
        }
        let mut values = BTreeMap::new();
        for spec in specs {
            values.insert(spec.name, spec.default_value.unwrap_or_default());
        }
        self.template_apply_modal = Some(TemplateApplyModalState {
            template_id,
            values,
            error: None,
        });
    }

    /// Renders the active `template_apply_modal` into `active_chat.composer_text` and switches to Home.
    pub fn confirm_apply_template_modal(&mut self) {
        let Some(modal) = self.template_apply_modal.clone() else {
            return;
        };
        let Some(tpl) = self
            .prompt_templates
            .iter()
            .find(|t| t.id == modal.template_id)
            .cloned()
        else {
            self.template_apply_modal = None;
            return;
        };
        let vals_map: HashMap<String, String> = modal.values.into_iter().collect();
        match render_prompt_template(&tpl.body, &vals_map) {
            Ok(mut rendered) => {
                if let Some(ref slug) = tpl.skill_slug {
                    rendered = format!("@{slug} {rendered}");
                }
                self.active_chat.composer_text = rendered;
                self.active_chat.focus_composer_requested = true;
                self.template_apply_modal = None;
                self.active_view = ActiveView::Home;
            }
            Err(err) => {
                if let Some(m) = self.template_apply_modal.as_mut() {
                    m.error = Some(err.to_string());
                }
            }
        }
    }

    /// Prepends or appends an explicit `@slug` mention in the chat composer.
    pub fn insert_skill_mention(&mut self, slug: &str) {
        let token = format!("@{slug}");
        if self.active_chat.composer_text.contains(&token) {
            self.active_chat.focus_composer_requested = true;
            return;
        }
        if self.active_chat.composer_text.trim().is_empty() {
            self.active_chat.composer_text = format!("{token} ");
        } else {
            self.active_chat.composer_text = format!("{token} {}", self.active_chat.composer_text);
        }
        self.active_chat.focus_composer_requested = true;
    }

    /// Number of staged Coding Agent diffs still awaiting user review.
    #[must_use]
    pub fn pending_staged_edit_count(&self) -> usize {
        self.staged_edits
            .iter()
            .filter(|e| {
                matches!(
                    e.status,
                    StagedEditStatus::Pending | StagedEditStatus::Accepted
                )
            })
            .count()
    }

    /// Dispatches explicit user acceptance + disk application for a staged diff.
    pub fn apply_staged_edit(&self, edit_id: StagedEditId, commands: &mut Vec<AppCommand>) {
        commands.push(AppCommand::ApplyStagedEdit { edit_id });
    }

    /// Dispatches explicit user rejection for a staged diff (disk untouched).
    pub fn reject_staged_edit(&self, edit_id: StagedEditId, commands: &mut Vec<AppCommand>) {
        commands.push(AppCommand::RejectStagedEdit { edit_id });
    }

    /// Toggles Progressive Disclosure between Simple Mode (`false`) and Advanced / Developer Mode (`true`).
    pub fn set_advanced_mode(&mut self, enabled: bool) -> AppCommand {
        self.settings.advanced_mode = enabled;
        AppCommand::UpdateSettings(self.settings.clone())
    }

    pub fn set_auto_model_routing(
        &mut self,
        enabled: bool,
        strategy: kestrel_core::routing::RoutingStrategy,
    ) -> AppCommand {
        self.settings.auto_model_routing = enabled;
        self.settings.auto_routing_strategy = strategy;
        AppCommand::UpdateSettings(self.settings.clone())
    }

    /// Opens the Agent Workspace `Files` tab focused directly on a staged diff without mutating disk.
    pub fn open_workspace_diff(&mut self, edit_id: Option<StagedEditId>) {
        let resolved_id = edit_id.or_else(|| {
            self.staged_edits
                .iter()
                .find(|e| {
                    matches!(
                        e.status,
                        StagedEditStatus::Pending | StagedEditStatus::Accepted
                    )
                })
                .or_else(|| self.staged_edits.first())
                .map(|e| e.id.clone())
        });
        self.staged_diff_selected_edit = resolved_id;
        self.active_preview_resource_id = None;
        self.staged_diffs_modal_open = false;
        self.agent_panel_open = true;
        self.agent_panel_tab = AgentPanelTab::Files;
    }

    /// Returns the effective [`ToolApprovalMode`] for the currently active project or app default.
    #[must_use]
    pub fn effective_approval_mode(&self) -> ToolApprovalMode {
        self.settings
            .effective_approval_mode(self.effective_project_id())
    }

    /// Active project ID (if the current chat is bound to a project) for scoped approval mode overrides.
    #[must_use]
    pub fn active_approval_project_id(&self) -> Option<ProjectId> {
        self.effective_project_id().cloned()
    }

    /// Returns the active execution harness for the current conversation (`Task 96410`).
    #[must_use]
    pub fn active_harness(&self) -> HarnessId {
        self.active_chat
            .conversation
            .as_ref()
            .and_then(|c| self.active_harnesses.get(&c.id).copied())
            .unwrap_or(HarnessId::Chat)
    }

    /// Returns `true` when the active harness was explicitly toggled by the user.
    #[must_use]
    pub fn is_active_harness_explicit(&self) -> bool {
        self.active_chat
            .conversation
            .as_ref()
            .and_then(|c| self.harness_explicit.get(&c.id).copied())
            .unwrap_or(false)
    }

    /// Sets the tool approval preference and persists it through the settings command.
    pub fn set_tool_approval_mode(&mut self, mode: ToolApprovalMode) -> AppCommand {
        self.settings.tool_approval_mode = mode;
        AppCommand::UpdateSettings(self.settings.clone())
    }

    /// Computes 3 hardware-sized starter model recommendations (`Fast`, `Balanced`, `Quality`).
    #[must_use]
    pub fn starter_model_recommendations(&self) -> Vec<StarterModelRecommendation> {
        let catalog: Vec<ModelInfo> = self
            .providers
            .values()
            .flat_map(|p| p.models.iter().cloned())
            .collect();
        recommend_starter_models(&self.host_hardware, &catalog)
    }

    /// Dispatches 1-click starter model installation (`Download → Refresh → Load`) on the local engine.
    pub fn install_starter_model(&mut self, model_id: ModelId, commands: &mut Vec<AppCommand>) {
        let provider_id = self
            .providers
            .values()
            .find(|p| p.config.kind == ProviderKind::Lemonade && p.config.enabled)
            .map(|p| p.config.id.clone())
            .unwrap_or_else(|| ProviderId::new(DEFAULT_LEMONADE_PROVIDER_ID));
        self.selected_model = Some((provider_id.clone(), model_id.clone()));
        commands.push(AppCommand::InstallStarterModel {
            provider_id,
            model_id,
        });
    }

    /// Dispatches 1-click restart for the internally managed local inference engine.
    pub fn restart_managed_runtime(&self, commands: &mut Vec<AppCommand>) {
        commands.push(AppCommand::RestartManagedRuntime);
    }

    /// Starts creating a new workspace project draft.
    pub fn begin_new_project(&mut self) {
        self.project_draft = Some(ProjectDraft::default());
    }

    /// Opens an existing workspace project for editing.
    pub fn begin_edit_project(&mut self, project: &ProjectRecord) {
        self.project_draft = Some(ProjectDraft::from_record(project));
    }

    /// Closes the project editor without saving.
    pub fn cancel_project_draft(&mut self) {
        self.project_draft = None;
    }

    /// Validates the active project draft and emits [`AppCommand::UpsertProject`].
    pub fn submit_project_draft(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(draft) = self.project_draft.as_mut() else {
            return;
        };
        let now = kestrel_core::chat_service::unix_timestamp_secs();
        match draft.into_record(now) {
            Ok(project) => {
                self.project_draft = None;
                commands.push(AppCommand::UpsertProject(project));
            }
            Err(err) => {
                draft.validation_error = Some(err);
            }
        }
    }

    /// Opens the destructive confirmation modal for removing a workspace project.
    pub fn request_delete_project(&mut self, project_id: ProjectId, name: String) {
        self.pending_confirmation = Some(PendingConfirmation::DeleteProject { project_id, name });
    }

    /// Closes an open session tab; if it was active, switches to a neighboring open tab or home.
    pub fn close_session_tab(
        &mut self,
        conversation_id: &ConversationId,
        commands: &mut Vec<AppCommand>,
    ) {
        let Some(pos) = self
            .open_session_tabs
            .iter()
            .position(|id| id == conversation_id)
        else {
            return;
        };
        self.open_session_tabs.remove(pos);
        let was_active = self
            .active_chat
            .conversation
            .as_ref()
            .is_some_and(|c| &c.id == conversation_id);
        if was_active {
            if let Some(next_id) = self
                .open_session_tabs
                .get(pos.min(self.open_session_tabs.len().saturating_sub(1)))
                .cloned()
            {
                self.select_conversation(next_id, commands);
            } else {
                self.active_chat = ActiveConversationState::default();
            }
        }
    }

    /// Returns the number of active (`queued` / `running`) background jobs.
    #[must_use]
    pub fn active_background_job_count(&self) -> usize {
        self.background_jobs
            .iter()
            .filter(|j| j.status.is_active())
            .count()
    }

    /// Returns sidebar conversations filtered by the active project and archive visibility toggle.
    #[must_use]
    pub fn visible_conversations_for_sidebar(&self) -> Vec<&ConversationSummary> {
        self.conversations
            .iter()
            .filter(|c| self.show_archived_conversations || !c.archived)
            .filter(|c| {
                !self
                    .learn_notebooks
                    .iter()
                    .any(|n| n.summary.conversation_id.as_ref() == Some(&c.id))
            })
            .filter(|c| match &self.active_project_id {
                Some(pid) => c.project_id.as_ref() == Some(pid),
                None => true,
            })
            .collect()
    }

    /// Dispatches a fork of `conversation_id` from `message_id` into an independent new session.
    pub fn fork_from_message(
        &mut self,
        conversation_id: ConversationId,
        message_id: MessageId,
        commands: &mut Vec<AppCommand>,
    ) {
        self.active_view = ActiveView::Home;
        commands.push(AppCommand::ForkConversationFromMessage {
            conversation_id,
            message_id,
        });
    }

    /// Returns the currently selected active [`ProjectRecord`], if any.
    #[must_use]
    pub fn active_project(&self) -> Option<&ProjectRecord> {
        let pid = self.active_project_id.as_ref()?;
        self.projects.iter().find(|p| &p.id == pid)
    }

    /// Starts a new persisted session inside `project_id`.
    pub fn new_session_in_project(
        &mut self,
        project_id: Option<ProjectId>,
        commands: &mut Vec<AppCommand>,
    ) {
        self.active_view = ActiveView::Home;
        let (provider_id, model_id) = match &self.selected_model {
            Some((p, m)) => (Some(p.clone()), Some(m.clone())),
            None => (None, None),
        };
        commands.push(AppCommand::CreateConversationInProject {
            project_id,
            provider_id,
            model_id,
        });
    }

    /// Adds a local file path as a shared indexed file inside `project_id`.
    pub fn submit_project_file_path(
        &mut self,
        project_id: &ProjectId,
        commands: &mut Vec<AppCommand>,
    ) {
        let Some(raw) = self.project_file_path_draft.get(project_id).cloned() else {
            return;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let path = PathBuf::from(trimmed);
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| trimmed.to_owned());
        self.project_file_path_draft.remove(project_id);
        commands.push(AppCommand::AddProjectFile {
            project_id: project_id.clone(),
            file: StagedImageInput {
                filename,
                source: StagedImageSource::FilePath(path),
            },
        });
    }

    /// Returns the number of persisted conversations assigned to `project_id`.
    #[must_use]
    pub fn conversation_count_for_project(&self, project_id: &ProjectId) -> usize {
        self.conversations
            .iter()
            .filter(|c| c.project_id.as_ref() == Some(project_id))
            .count()
    }

    /// Cancels an active background job by ID.
    pub fn cancel_background_job(
        &mut self,
        job_id: BackgroundJobId,
        commands: &mut Vec<AppCommand>,
    ) {
        commands.push(AppCommand::CancelBackgroundJob { job_id });
    }

    /// Deletes a shared file from a project.
    pub fn delete_project_file(
        &mut self,
        project_id: ProjectId,
        file_id: ProjectFileId,
        commands: &mut Vec<AppCommand>,
    ) {
        commands.push(AppCommand::DeleteProjectFile {
            project_id,
            file_id,
        });
    }

    /// Starts creating a new MCP server configuration draft.
    pub fn begin_new_mcp_server(&mut self) {
        self.mcp_draft = Some(McpServerDraft::default());
    }

    /// Opens an existing MCP server configuration for editing.
    pub fn begin_edit_mcp_server(&mut self, server: &McpServerConfig) {
        self.mcp_draft = Some(McpServerDraft::from_config(server));
    }

    /// Closes the active MCP server editor without saving.
    pub fn cancel_mcp_draft(&mut self) {
        self.mcp_draft = None;
    }

    /// Validates the active MCP server draft and emits [`AppCommand::UpsertMcpServer`].
    pub fn submit_mcp_draft(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(draft) = self.mcp_draft.as_mut() else {
            return;
        };
        let now = kestrel_core::chat_service::unix_timestamp_secs();
        match draft.into_config(now) {
            Ok(server) => {
                self.mcp_draft = None;
                commands.push(AppCommand::UpsertMcpServer(server));
            }
            Err(err) => {
                draft.validation_error = Some(err);
            }
        }
    }

    /// Opens the destructive confirmation modal for removing an MCP server configuration.
    pub fn request_delete_mcp_server(&mut self, server_id: McpServerId, name: String) {
        self.pending_confirmation = Some(PendingConfirmation::DeleteMcpServer { server_id, name });
    }

    /// Responds to the frontmost pending tool approval request and removes it optimistically.
    pub fn respond_to_active_tool_approval(
        &mut self,
        decision: ToolApprovalDecision,
        commands: &mut Vec<AppCommand>,
    ) {
        if self.pending_tool_approvals.is_empty() {
            return;
        }
        let req = self.pending_tool_approvals.remove(0);
        commands.push(AppCommand::RespondToolApproval {
            approval_id: req.approval_id,
            decision,
        });
    }

    /// Toggles expansion of a persisted `MessageRole::Tool` result card in the chat timeline.
    pub fn toggle_tool_message_expanded(&mut self, message_id: &MessageId) {
        if !self.expanded_tool_messages.remove(message_id) {
            self.expanded_tool_messages.insert(message_id.clone());
        }
    }

    /// Returns the total number of tools currently discovered across connected MCP servers.
    #[must_use]
    pub fn connected_mcp_tool_count(&self) -> usize {
        self.mcp_statuses
            .values()
            .map(|status| match status {
                McpServerStatus::Connected { tools } => tools.len(),
                _ => 0,
            })
            .sum()
    }

    /// Returns `true` when the currently selected model resolves `supports_tools == Supported`.
    #[must_use]
    pub fn active_model_supports_tools(&self) -> bool {
        self.selected_model.as_ref().is_some_and(|(pid, mid)| {
            self.resolved_model_capabilities(pid, mid).supports_tools
                == CapabilitySupport::Supported
        })
    }

    /// Switches to the Assistants & Models Workspace view.
    pub fn open_assistants(&mut self) {
        self.sidebar_workspace_expanded = true;
        self.assistants_view_tab = AssistantsViewTab::Assistants;
        self.active_view = ActiveView::Assistants;
    }

    /// Switches to the global Activity view (agent tasks, background jobs, pending approvals).
    pub fn open_activity(&mut self) {
        self.active_view = ActiveView::Activity;
    }

    /// Switches to the top-level `Learn` sidebar route (`Learn Home`).
    pub fn open_learn(&mut self) {
        self.learn_view_mode = LearnViewMode::Home;
        self.active_view = ActiveView::Learn;
    }

    /// Opens a specific Study Notebook inside `Learn Workspace`.
    pub fn open_learn_workspace(&mut self, plan_id: kestrel_core::plan_mode::PlanId) {
        if let Some(nb) = self
            .learn_notebooks
            .iter()
            .find(|n| n.summary.plan_id == plan_id)
        {
            self.learn_topic_draft = nb.summary.title.clone();
            self.learn_study_pack = Some(nb.pack.clone());
            self.learn_audio_overview = nb.audio_overview.clone();
            self.learn_active_flashcard_idx = 0;
            self.learn_flashcard_flipped = false;
            self.learn_hint_level = None;
            self.learn_hint_message = None;
        }
        self.learn_view_mode = LearnViewMode::Workspace { plan_id };
        self.active_view = ActiveView::Learn;
    }

    /// Switches to the unified Workspace Overview hub.
    pub fn open_workspace(&mut self) {
        self.sidebar_workspace_expanded = true;
        self.active_view = ActiveView::Workspace;
    }

    /// Switches to the Workspace Knowledge library view.
    pub fn open_knowledge(&mut self) {
        self.sidebar_workspace_expanded = true;
        self.active_view = ActiveView::Knowledge;
    }

    /// Switches to the M13 Memory Inspector view.
    pub fn open_memory(&mut self) {
        self.sidebar_workspace_expanded = true;
        self.memory_loaded_once = false;
        self.active_view = ActiveView::Memory;
    }

    /// Switches to the Workspace Prompts library view.
    pub fn open_prompts(&mut self) {
        self.sidebar_workspace_expanded = true;
        self.active_view = ActiveView::Prompts;
    }

    /// Switches to the Workspace Tools library view.
    pub fn open_tools(&mut self) {
        self.sidebar_workspace_expanded = true;
        self.active_view = ActiveView::Tools;
    }

    /// Synchronizes Web Search draft controls from persisted `AppSettings` (never populating secrets).
    pub fn sync_web_search_draft_from_settings(&mut self, settings: &AppSettings) {
        if let Some(ref cfg) = settings.web_search_config {
            self.web_search_backend = cfg.backend.clone();
            self.web_search_endpoint_draft = cfg.endpoint_url.clone();
            self.web_search_allow_http = cfg.allow_insecure_http;
            self.web_search_secret_mode = match &cfg.api_key_ref {
                Some(SecretRef::EnvVar(_)) => ProviderSecretMode::EnvVar,
                Some(SecretRef::Keyring(_)) => ProviderSecretMode::Keyring,
                Some(SecretRef::SessionOnly) => ProviderSecretMode::SessionOnly,
                None => ProviderSecretMode::None,
            };
            self.web_search_secret_value = match &cfg.api_key_ref {
                Some(SecretRef::EnvVar(var)) => var.clone(),
                _ => String::new(),
            };
        } else {
            self.web_search_backend = kestrel_core::web_tools::WebSearchBackendKind::Exa;
            self.web_search_endpoint_draft = "https://mcp.exa.ai/mcp".to_owned();
            self.web_search_allow_http = false;
            self.web_search_secret_mode = ProviderSecretMode::None;
            self.web_search_secret_value.clear();
        }
    }

    /// Starts creating a new assistant profile draft.
    pub fn begin_new_assistant(&mut self) {
        self.assistant_draft = Some(AssistantDraft::default());
    }

    /// Opens an existing assistant profile for editing.
    pub fn begin_edit_assistant(&mut self, profile: &AssistantProfile) {
        self.assistant_draft = Some(AssistantDraft::from_profile(profile));
    }

    /// Closes the active assistant profile editor without saving.
    pub fn cancel_assistant_draft(&mut self) {
        self.assistant_draft = None;
    }

    /// Validates the active assistant draft and emits [`AppCommand::UpsertAssistant`].
    pub fn save_assistant_draft(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(draft) = self.assistant_draft.as_mut() else {
            return;
        };
        let name = draft.name.trim().to_owned();
        if name.is_empty() {
            draft.validation_error = Some("Assistant name is required.".to_owned());
            return;
        }
        let temperature = match parse_optional_f32(&draft.temperature, "Temperature") {
            Ok(v) => v,
            Err(e) => {
                draft.validation_error = Some(e);
                return;
            }
        };
        let top_p = match parse_optional_f32(&draft.top_p, "Top-P") {
            Ok(v) => v,
            Err(e) => {
                draft.validation_error = Some(e);
                return;
            }
        };
        let max_tokens = match parse_optional_u32(&draft.max_tokens, "Max tokens") {
            Ok(v) => v,
            Err(e) => {
                draft.validation_error = Some(e);
                return;
            }
        };
        let params = SamplingParams {
            temperature,
            top_p,
            max_tokens,
            ..SamplingParams::default()
        };
        let profile = AssistantProfile {
            id: draft
                .editing_id
                .clone()
                .unwrap_or_else(AssistantId::new_ulid),
            name,
            description: draft.description.trim().to_owned(),
            system_prompt: draft.system_prompt.clone(),
            default_provider_id: draft.default_provider_id.clone(),
            default_model_id: draft.default_model_id.clone(),
            params,
            created_at: draft.created_at,
            updated_at: 0,
        };
        if let Err(err) = profile.validate() {
            draft.validation_error = Some(err.to_string());
            return;
        }
        draft.validation_error = None;
        commands.push(AppCommand::UpsertAssistant(profile));
    }

    /// Opens the destructive confirmation modal for deleting an assistant profile.
    pub fn request_delete_assistant(&mut self, assistant_id: AssistantId, name: String) {
        self.confirm_reset_open = false;
        self.pending_confirmation =
            Some(PendingConfirmation::DeleteAssistant { assistant_id, name });
    }

    /// Arms `assistant` on the Home screen for the next new conversation (prefilling its default
    /// model lazily without writing an empty conversation to SQLite until the first message).
    pub fn start_chat_with_assistant(
        &mut self,
        assistant: &AssistantProfile,
        commands: &mut Vec<AppCommand>,
    ) {
        if self.active_chat.ephemeral
            && let Some(cmd) = self.cancel_active_generation()
        {
            commands.push(cmd);
        }
        let preserved_draft =
            if self.active_chat.conversation.is_none() && self.active_chat.messages.is_empty() {
                std::mem::take(&mut self.active_chat.composer_text)
            } else {
                String::new()
            };
        let preserved_staged =
            if self.active_chat.conversation.is_none() && self.active_chat.messages.is_empty() {
                std::mem::take(&mut self.active_chat.staged_images)
            } else {
                Vec::new()
            };
        self.active_view = ActiveView::Home;
        self.sidebar_renaming = None;
        self.open_resource_previews.clear();
        self.active_preview_resource_id = None;
        self.workspace_selected_file = None;
        if self.active_chat.pending_plan_mode {
            commands.push(AppCommand::SetPendingPlanMode { enabled: false });
        }
        self.active_chat = ActiveConversationState {
            pending_assistant_id: Some(assistant.id.clone()),
            composer_text: preserved_draft,
            staged_images: preserved_staged,
            system_prompt_draft: self.settings.default_system_prompt.clone(),
            focus_composer_requested: true,
            ..Default::default()
        };
        if let (Some(pid), Some(mid)) = (
            assistant.default_provider_id.as_ref(),
            assistant.default_model_id.as_ref(),
        ) {
            self.selected_model = Some((pid.clone(), mid.clone()));
            self.active_chat.known_context_length =
                self.resolved_model_capabilities(pid, mid).context_length;
        } else if let Some((pid, mid)) = &self.selected_model {
            self.active_chat.known_context_length =
                self.resolved_model_capabilities(pid, mid).context_length;
        }
    }

    /// Requests exporting `conversation_id` to `format` (clipboard when `target_path` is `None`).
    pub fn request_export_conversation(
        &mut self,
        conversation_id: ConversationId,
        format: ExportFormat,
        target_path: Option<PathBuf>,
        commands: &mut Vec<AppCommand>,
    ) {
        self.export_status_notice = None;
        commands.push(AppCommand::ExportConversation {
            conversation_id,
            format,
            target_path,
        });
    }

    /// Requests a full zero-secret JSON backup export to `target_path`.
    pub fn request_export_all_backup(
        &mut self,
        target_path: PathBuf,
        commands: &mut Vec<AppCommand>,
    ) {
        self.export_status_notice = None;
        commands.push(AppCommand::ExportAllBackup { target_path });
    }

    /// Requests importing a backup JSON file from `path`.
    pub fn request_import_backup_path(&mut self, commands: &mut Vec<AppCommand>) {
        let trimmed = self.backup_import_path_draft.trim();
        if trimmed.is_empty() {
            self.error_banner = Some("Enter a backup JSON file path to import.".to_owned());
            return;
        }
        self.export_status_notice = None;
        commands.push(AppCommand::ImportBackupFromPath {
            path: PathBuf::from(trimmed),
        });
    }

    /// Requests importing a pasted JSON backup payload.
    pub fn request_import_backup_json(&mut self, commands: &mut Vec<AppCommand>) {
        let trimmed = self.backup_import_json_draft.trim();
        if trimmed.is_empty() {
            self.error_banner = Some("Paste a Kestrel backup JSON payload to import.".to_owned());
            return;
        }
        self.export_status_notice = None;
        commands.push(AppCommand::ImportBackupJson {
            json: trimmed.to_owned(),
        });
    }

    /// Dismisses the export/import success notice banner.
    pub fn dismiss_export_notice(&mut self) {
        self.export_status_notice = None;
    }

    /// Switches to the Models catalog view and requests a full catalog + system-info refresh.
    pub fn open_models(&mut self, commands: &mut Vec<AppCommand>) {
        self.active_view = ActiveView::Models;
        let provider_id = self.models_active_provider_id();
        let is_lemonade = self
            .providers
            .get(&provider_id)
            .is_none_or(|p| p.config.kind == ProviderKind::Lemonade);
        commands.push(AppCommand::RefreshModels {
            provider_id: provider_id.clone(),
            filter: if is_lemonade {
                ModelListFilter::AllCatalog
            } else {
                ModelListFilter::InstalledOnly
            },
        });
        if is_lemonade && self.hardware.system_info.is_none() {
            commands.push(AppCommand::FetchSystemInfo { provider_id });
        }
    }

    /// Opens the per-model Options Drawer and requests server + SQLite options hydration.
    pub fn open_model_options(
        &mut self,
        provider_id: ProviderId,
        model_id: ModelId,
        commands: &mut Vec<AppCommand>,
    ) {
        let is_lemonade = self
            .providers
            .get(&provider_id)
            .is_none_or(|p| p.config.kind == ProviderKind::Lemonade);
        self.model_options_drawer = Some(ModelOptionsDrawerState::loading(
            provider_id.clone(),
            model_id.clone(),
        ));
        commands.push(AppCommand::LoadModelOptions {
            provider_id: provider_id.clone(),
            model_id,
        });
        if is_lemonade && self.hardware.system_info.is_none() {
            commands.push(AppCommand::FetchSystemInfo { provider_id });
        }
    }

    /// Validates the active model options drawer and emits [`AppCommand::SaveModelOptions`].
    pub fn save_model_options_draft(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(drawer_pid) = self
            .model_options_drawer
            .as_ref()
            .map(|d| d.provider_id.clone())
        else {
            return;
        };
        let is_lemonade = self
            .providers
            .get(&drawer_pid)
            .is_none_or(|p| p.config.kind == ProviderKind::Lemonade);
        let base_ext_supported = self
            .providers
            .get(&drawer_pid)
            .and_then(|p| {
                let mid = &self.model_options_drawer.as_ref()?.model_id;
                p.models.iter().find(|m| &m.id == mid)
            })
            .is_some_and(|m| {
                m.capabilities.supports_extended_samplers == CapabilitySupport::Supported
            });

        let Some(drawer) = self.model_options_drawer.as_mut() else {
            return;
        };

        let ctx_size = match parse_optional_u32(&drawer.ctx_size_draft, "Context size") {
            Ok(val) => val,
            Err(msg) => {
                drawer.validation_error = Some(msg);
                return;
            }
        };
        let temperature = match parse_optional_f32(&drawer.temperature_draft, "Temperature") {
            Ok(val) => val,
            Err(msg) => {
                drawer.validation_error = Some(msg);
                return;
            }
        };
        let top_p = match parse_optional_f32(&drawer.top_p_draft, "Top-P") {
            Ok(val) => val,
            Err(msg) => {
                drawer.validation_error = Some(msg);
                return;
            }
        };
        let max_tokens = match parse_optional_u32(&drawer.max_tokens_draft, "Max tokens") {
            Ok(val) => val,
            Err(msg) => {
                drawer.validation_error = Some(msg);
                return;
            }
        };

        let extended_enabled = match drawer.capability_overrides.supports_extended_samplers {
            Some(CapabilitySupport::Supported) => true,
            Some(CapabilitySupport::Unsupported) => false,
            Some(CapabilitySupport::Unknown) | None => base_ext_supported,
        };

        // Preserve previously loaded SamplingParams fields not directly edited in this drawer.
        let mut sampling_params = drawer.loaded_sampling_params.clone();
        sampling_params.temperature = temperature;
        sampling_params.top_p = top_p;
        sampling_params.max_tokens = max_tokens;
        if extended_enabled {
            sampling_params.top_k = match parse_optional_u32(&drawer.top_k_draft, "Top-K") {
                Ok(val) => val,
                Err(msg) => {
                    drawer.validation_error = Some(msg);
                    return;
                }
            };
            sampling_params.min_p = match parse_optional_f32(&drawer.min_p_draft, "Min-P") {
                Ok(val) => val,
                Err(msg) => {
                    drawer.validation_error = Some(msg);
                    return;
                }
            };
            sampling_params.repeat_penalty =
                match parse_optional_f32(&drawer.repeat_penalty_draft, "Repeat penalty") {
                    Ok(val) => val,
                    Err(msg) => {
                        drawer.validation_error = Some(msg);
                        return;
                    }
                };
        }

        if let Err(err) = sampling_params.validate() {
            drawer.validation_error = Some(err.to_string());
            return;
        }

        let server_options = if is_lemonade {
            let backend = {
                let trimmed = drawer.backend_draft.trim();
                (!trimmed.is_empty()).then(|| BackendId::new(trimmed.to_owned()))
            };
            let device = {
                let trimmed = drawer.device_draft.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            };
            let extra_args = {
                let trimmed = drawer.extra_args_draft.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            };
            Some(ModelLoadOptions {
                ctx_size,
                backend,
                device,
                extra_args,
                merge_args: Some(drawer.merge_args_draft),
            })
        } else {
            None
        };

        drawer.loaded_sampling_params = sampling_params.clone();
        let user_settings = ModelUserSettings {
            provider_id: drawer.provider_id.clone(),
            model_id: drawer.model_id.clone(),
            context_length_override: ctx_size,
            sampling_params,
            capability_overrides: drawer.capability_overrides,
            updated_at: 0,
        };

        drawer.validation_error = None;
        drawer.saved_notice = None;
        drawer.saving = true;

        commands.push(AppCommand::SaveModelOptions {
            provider_id: drawer.provider_id.clone(),
            model_id: drawer.model_id.clone(),
            server_options,
            user_settings,
        });
    }

    /// Opens the confirmation modal before deleting a downloaded model.
    pub fn request_delete_model(&mut self, provider_id: ProviderId, model_id: ModelId) {
        self.confirm_reset_open = false;
        self.pending_confirmation = Some(PendingConfirmation::DeleteModel {
            provider_id,
            model_id,
        });
    }

    /// Synchronizes visible-only hardware telemetry polling with the current active view/tab.
    ///
    /// Emits `SetHardwareTelemetryVisible { visible: true }` once when entering `Settings(Hardware)`
    /// and `SetHardwareTelemetryVisible { visible: false }` immediately when leaving it.
    pub fn sync_hardware_telemetry_visibility(&mut self, commands: &mut Vec<AppCommand>) {
        let should_poll = matches!(
            self.active_view,
            ActiveView::Settings(SettingsTab::Hardware)
        );
        if should_poll != self.hardware_telemetry_active {
            self.hardware_telemetry_active = should_poll;
            let provider_id = should_poll.then(|| self.active_provider_id_or_default());
            commands.push(AppCommand::SetHardwareTelemetryVisible {
                provider_id,
                visible: should_poll,
            });
        }
    }

    /// Validates and persists the active conversation's system prompt, model binding, and sampling overrides.
    pub fn save_conversation_config(&mut self, commands: &mut Vec<AppCommand>) {
        let Some(conv_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone()) else {
            return;
        };
        let mut next_params = self.active_chat.params_draft.clone();
        match parse_sampling_fields(
            &self.active_chat.temperature_draft,
            &self.active_chat.top_p_draft,
            &self.active_chat.max_tokens_draft,
        ) {
            Ok(parsed) => {
                next_params.temperature = parsed.temperature;
                next_params.top_p = parsed.top_p;
                next_params.max_tokens = parsed.max_tokens;
                if let Err(err) = next_params.validate() {
                    self.active_chat.params_validation_error = Some(err.to_string());
                    return;
                }
                self.active_chat.params_validation_error = None;
                self.active_chat.params_draft = next_params.clone();
                if self.active_chat.ephemeral {
                    if let Some(conv) = self.active_chat.conversation.as_mut() {
                        conv.system_prompt = self.active_chat.system_prompt_draft.clone();
                        conv.params = next_params;
                    }
                    return;
                }
                let (provider_id, model_id) = match &self.selected_model {
                    Some((p, m)) => (Some(p.clone()), Some(m.clone())),
                    None => (
                        self.active_chat
                            .conversation
                            .as_ref()
                            .and_then(|c| c.provider_id.clone()),
                        self.active_chat
                            .conversation
                            .as_ref()
                            .and_then(|c| c.model_id.clone()),
                    ),
                };
                commands.push(AppCommand::UpdateConversationConfig {
                    conversation_id: conv_id,
                    provider_id,
                    model_id,
                    system_prompt: self.active_chat.system_prompt_draft.clone(),
                    params: next_params,
                });
            }
            Err(reason) => {
                self.active_chat.params_validation_error = Some(reason);
            }
        }
    }

    /// Validates and persists App Inference Defaults (`default_system_prompt` and `default_sampling`).
    pub fn save_inference_defaults(&mut self, commands: &mut Vec<AppCommand>) {
        match parse_sampling_fields(
            &self.inference_temperature_draft,
            &self.inference_top_p_draft,
            &self.inference_max_tokens_draft,
        ) {
            Ok(parsed) => {
                let mut next = self.settings.clone();
                next.default_system_prompt = self.inference_system_prompt_draft.clone();
                next.default_sampling.temperature = parsed.temperature;
                next.default_sampling.top_p = parsed.top_p;
                next.default_sampling.max_tokens = parsed.max_tokens;
                if let Err(err) = next.validate() {
                    self.inference_validation_error = Some(err.to_string());
                    return;
                }
                self.inference_validation_error = None;
                self.settings = next.clone();
                commands.push(AppCommand::UpdateSettings(next));
            }
            Err(reason) => {
                self.inference_validation_error = Some(reason);
            }
        }
    }

    fn sync_inference_drafts_from_settings(&mut self, settings: &AppSettings) {
        self.inference_system_prompt_draft = settings.default_system_prompt.clone();
        self.inference_temperature_draft = format_opt_f32(settings.default_sampling.temperature);
        self.inference_top_p_draft = format_opt_f32(settings.default_sampling.top_p);
        self.inference_max_tokens_draft = format_opt_u32(settings.default_sampling.max_tokens);
        self.inference_validation_error = None;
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

fn build_provider_save_command(provider: &mut ProviderUiState, is_new: bool) -> Option<AppCommand> {
    let display_name = provider.draft_display_name.trim().to_owned();
    if display_name.is_empty() {
        provider.validation_error = Some("Provider name must not be empty.".to_owned());
        return None;
    }

    let (base_url, api_prefix) = match validate_and_normalize_provider_fields(
        &provider.draft_base_url,
        &provider.draft_api_prefix,
    ) {
        Ok(pair) => pair,
        Err(reason) => {
            provider.validation_error = Some(reason);
            return None;
        }
    };

    let request_timeout_secs =
        match parse_optional_u64(&provider.draft_timeout_secs, "Request timeout") {
            Ok(v) => v,
            Err(reason) => {
                provider.validation_error = Some(reason);
                return None;
            }
        };

    let mut custom_headers = BTreeMap::new();
    for (raw_key, raw_val) in &provider.draft_custom_headers {
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key.is_empty() && val.is_empty() {
            continue;
        }
        if key.is_empty() {
            provider.validation_error = Some("Custom header name must not be empty.".to_owned());
            return None;
        }
        if is_sensitive_custom_header(key) {
            provider.validation_error = Some(format!(
                "Custom header '{key}' carries credentials and cannot be saved in plaintext. Use the zero-disk API Key field above instead."
            ));
            return None;
        }
        custom_headers.insert(key.to_owned(), val.to_owned());
    }

    let mut custom_models = Vec::new();
    for part in provider.draft_custom_models.split([',', '\n']) {
        let trimmed = part.trim();
        if !trimmed.is_empty()
            && !custom_models
                .iter()
                .any(|existing: &String| existing == trimmed)
        {
            custom_models.push(trimmed.to_owned());
        }
    }

    let secret_update = match provider.draft_secret_mode {
        ProviderSecretMode::None => {
            if provider.config.api_key_ref.is_some() || provider.has_session_secret {
                ProviderSecretUpdate::Clear
            } else {
                ProviderSecretUpdate::Unchanged
            }
        }
        ProviderSecretMode::Keyring => {
            let trimmed_secret = provider.draft_secret_input.trim();
            if trimmed_secret.is_empty() {
                if matches!(provider.config.api_key_ref, Some(SecretRef::Keyring(_))) {
                    ProviderSecretUpdate::Unchanged
                } else {
                    provider.validation_error =
                        Some("Enter an API key to store in the OS keyring.".to_owned());
                    return None;
                }
            } else {
                let key = match &provider.config.api_key_ref {
                    Some(SecretRef::Keyring(existing)) => existing.clone(),
                    _ => format!("provider-{}", provider.config.id),
                };
                ProviderSecretUpdate::StoreKeyring {
                    key,
                    secret: trimmed_secret.to_owned(),
                }
            }
        }
        ProviderSecretMode::EnvVar => {
            let var = provider.draft_env_var.trim();
            if var.is_empty() || var.contains('=') || var.chars().any(char::is_whitespace) {
                provider.validation_error = Some(
                    "Environment variable name must be non-empty without spaces or '='.".to_owned(),
                );
                return None;
            }
            if provider.config.api_key_ref.as_ref() == Some(&SecretRef::EnvVar(var.to_owned())) {
                ProviderSecretUpdate::Unchanged
            } else {
                ProviderSecretUpdate::SetEnvVar(var.to_owned())
            }
        }
        ProviderSecretMode::SessionOnly => {
            let trimmed_secret = provider.draft_secret_input.trim();
            if trimmed_secret.is_empty() {
                if provider.has_session_secret {
                    ProviderSecretUpdate::Unchanged
                } else {
                    provider.validation_error =
                        Some("Enter an API key for Session Only (Memory) mode.".to_owned());
                    return None;
                }
            } else {
                ProviderSecretUpdate::SetSessionOnly(trimmed_secret.to_owned())
            }
        }
    };

    let will_have_credentials = !matches!(provider.draft_secret_mode, ProviderSecretMode::None);
    if is_non_loopback_plain_http(&base_url)
        && will_have_credentials
        && !provider.draft_allow_insecure_http
    {
        provider.validation_error = Some(
            "Sending credentials over unencrypted HTTP to a non-loopback host is blocked. Switch to https:// or explicitly confirm unencrypted HTTP below."
                .to_owned(),
        );
        return None;
    }

    provider.validation_error = None;
    provider.draft_display_name = display_name.clone();
    provider.draft_base_url = base_url.clone();
    provider.draft_api_prefix = api_prefix.clone();
    // Always clear raw secret input immediately on dispatch so credentials do not linger in UI memory.
    provider.draft_secret_input.clear();

    let mut next = provider.config.clone();
    next.display_name = display_name;
    next.base_url = base_url;
    next.api_prefix = api_prefix;
    next.enabled = provider.draft_enabled;
    next.allow_insecure_http = provider.draft_allow_insecure_http;
    next.request_timeout_secs = request_timeout_secs;
    next.custom_headers = custom_headers;
    next.custom_models = custom_models;

    if next.enabled {
        provider.probing = true;
    }

    if is_new || secret_update != ProviderSecretUpdate::Unchanged {
        Some(AppCommand::SaveProvider {
            config: next,
            secret_update,
        })
    } else {
        Some(AppCommand::UpdateProviderConfig(next))
    }
}

fn parse_optional_u64(raw: &str, label: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val = trimmed
        .parse::<u64>()
        .map_err(|_| format!("{label} must be a positive integer."))?;
    if val == 0 {
        return Err(format!("{label} must be greater than zero."));
    }
    Ok(Some(val))
}

fn default_lemonade_provider_config(
    id: ProviderId,
    display_name: String,
    base_url: String,
    api_prefix: String,
) -> ProviderConfig {
    ProviderConfig {
        id,
        kind: ProviderKind::Lemonade,
        display_name,
        base_url,
        api_prefix,
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 0,
        updated_at: 0,
    }
}

fn validate_and_normalize_provider_fields(
    base_url: &str,
    api_prefix: &str,
) -> Result<(String, String), String> {
    let trimmed_url = base_url.trim();
    if trimmed_url.is_empty() {
        return Err("Base URL must not be empty.".to_owned());
    }
    if trimmed_url.chars().any(char::is_whitespace) || trimmed_url.contains(['?', '#']) {
        return Err("Base URL must not contain whitespace, '?', or '#'.".to_owned());
    }

    let (normalized_scheme, after_scheme) = if let Some(rest) = trimmed_url
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed_url[7..])
    {
        ("http://", rest)
    } else if let Some(rest) = trimmed_url
        .get(..8)
        .filter(|prefix| prefix.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed_url[8..])
    {
        ("https://", rest)
    } else {
        return Err("Base URL must start with http:// or https://.".to_owned());
    };

    let authority = after_scheme.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.starts_with(':') {
        return Err("Base URL must include a host name or IP address.".to_owned());
    }
    if authority.contains('@') {
        return Err("Embedded URL credentials in Base URL are not allowed.".to_owned());
    }

    let normalized_url = format!("{normalized_scheme}{}", after_scheme.trim_end_matches('/'));

    let trimmed_prefix = api_prefix.trim();
    if trimmed_prefix.chars().any(char::is_whitespace) || trimmed_prefix.contains(['?', '#']) {
        return Err("API Prefix must not contain whitespace, '?', or '#'.".to_owned());
    }
    let stripped_prefix = trimmed_prefix.trim_matches('/');
    let normalized_prefix = if stripped_prefix.is_empty() {
        String::new()
    } else {
        format!("/{stripped_prefix}")
    };

    Ok((normalized_url, normalized_prefix))
}

fn format_opt_f32(value: Option<f32>) -> String {
    match value {
        Some(v) => format!("{v:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned(),
        None => String::new(),
    }
}

fn format_opt_u32(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

fn parse_optional_u32(raw: &str, label: &str) -> Result<Option<u32>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val = trimmed
        .parse::<u32>()
        .map_err(|_| format!("{label} must be a positive integer."))?;
    if val == 0 {
        return Err(format!("{label} must be greater than zero."));
    }
    Ok(Some(val))
}

fn parse_optional_f32(raw: &str, label: &str) -> Result<Option<f32>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val = trimmed
        .parse::<f32>()
        .map_err(|_| format!("{label} must be a valid number."))?;
    if !val.is_finite() {
        return Err(format!("{label} must be a finite number."));
    }
    Ok(Some(val))
}

struct ParsedSamplingFields {
    temperature: Option<f32>,
    top_p: Option<f32>,
    max_tokens: Option<u32>,
}

fn parse_sampling_fields(
    temperature_raw: &str,
    top_p_raw: &str,
    max_tokens_raw: &str,
) -> Result<ParsedSamplingFields, String> {
    let temperature = if temperature_raw.trim().is_empty() {
        None
    } else {
        Some(
            temperature_raw
                .trim()
                .parse::<f32>()
                .map_err(|_| "Temperature must be a valid number (0.0 – 2.0).".to_owned())?,
        )
    };
    let top_p = if top_p_raw.trim().is_empty() {
        None
    } else {
        Some(
            top_p_raw
                .trim()
                .parse::<f32>()
                .map_err(|_| "Top-P must be a valid number (0.0 – 1.0].".to_owned())?,
        )
    };
    let max_tokens = if max_tokens_raw.trim().is_empty() {
        None
    } else {
        Some(
            max_tokens_raw
                .trim()
                .parse::<u32>()
                .map_err(|_| "Max Tokens must be a positive integer.".to_owned())?,
        )
    };
    Ok(ParsedSamplingFields {
        temperature,
        top_p,
        max_tokens,
    })
}

/// Returns `true` when an error banner represents a transient local-engine / connection error
/// that should clear automatically once the provider connects or managed runtime becomes ready.
fn is_engine_connection_banner(banner: Option<&str>) -> bool {
    let Some(text) = banner else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    lower.contains("local ai engine")
        || lower.contains("connection refused")
        || lower.contains("econnrefused")
        || lower.contains("unreachable")
        || lower.contains("restart engine")
}
