//! Pure domain models, open identifiers, capabilities, and validation rules.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::StorageError;

/// Generates a fresh monotonically sortable ULID string.
#[must_use]
pub fn new_ulid() -> String {
    ulid::Ulid::new().to_string()
}

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an identifier string without restricting future server-defined values.
            #[must_use]
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// Borrows the underlying identifier string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Consumes the wrapper and returns the inner `String`.
            #[must_use]
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

string_id!(
    /// Unique identifier for a staged reviewable file edit proposed by the Coding Agent.
    StagedEditId
);
string_id!(
    /// Unique identifier for a discovered or user-created Agent Skill.
    SkillId
);
string_id!(
    /// Unique identifier for a reusable parameterized Prompt Template.
    PromptTemplateId
);
string_id!(
    /// Unique identifier for a persisted image attachment.
    AttachmentId
);
string_id!(
    /// Unique identifier for a reusable assistant profile.
    AssistantId
);
string_id!(
    /// Unique identifier for a conversation thread.
    ConversationId
);
string_id!(
    /// Unique identifier for a message node inside a conversation tree.
    MessageId
);
string_id!(
    /// Unique identifier for a configured AI provider.
    ProviderId
);
string_id!(
    /// Provider-scoped model identifier.
    ModelId
);
string_id!(
    /// Open identifier for a server-advertised model recipe (e.g. `llamacpp`, `oga-hybrid`).
    RecipeId
);
string_id!(
    /// Open identifier for a server-advertised inference backend (e.g. `vulkan`, `rocm`, `npu-future-v2`).
    BackendId
);

impl StagedEditId {
    /// Creates a new ULID-backed staged edit identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

impl PromptTemplateId {
    /// Creates a new ULID-backed prompt template identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

impl AttachmentId {
    /// Creates a new ULID-backed attachment identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

impl AssistantId {
    /// Creates a new ULID-backed assistant identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

impl ConversationId {
    /// Creates a new ULID-backed conversation identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

impl MessageId {
    /// Creates a new ULID-backed message identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

impl ProviderId {
    /// Creates a new ULID-backed provider identifier.
    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }
}

/// Tri-state capability support avoiding optimistic assumptions across heterogeneous backends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySupport {
    Supported,
    Unsupported,
    #[default]
    Unknown,
}

/// Provider-level capability flags exposed by an `AiProvider`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub supports_lifecycle: bool,
    pub supports_catalog: bool,
    pub supports_per_model_options: bool,
    pub supports_hardware_telemetry: bool,
}

/// Per-model capability resolution (`Provider -> Model -> Capabilities`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCapabilities {
    pub supports_assistant_prefill: CapabilitySupport,
    pub supports_reasoning: CapabilitySupport,
    pub supports_extended_samplers: CapabilitySupport,
    pub supports_vision: CapabilitySupport,
    pub supports_tools: CapabilitySupport,
    pub supports_structured_output: CapabilitySupport,
    pub context_length: Option<u32>,
}

/// Optional user overrides for model capability detection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCapabilityOverrides {
    pub supports_assistant_prefill: Option<CapabilitySupport>,
    pub supports_reasoning: Option<CapabilitySupport>,
    pub supports_extended_samplers: Option<CapabilitySupport>,
    pub supports_vision: Option<CapabilitySupport>,
    pub supports_tools: Option<CapabilitySupport>,
    pub supports_structured_output: Option<CapabilitySupport>,
}

/// Local model residency and eviction policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelLoadPolicy {
    #[default]
    SingleActiveAutoUnload,
    ServerManaged,
    ManualOnly,
}

/// Lifecycle transition state for a model on a lifecycle-capable provider.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelLoadState {
    Loading,
    Loaded,
    Unloading,
    Unloaded,
    Failed(String),
}

/// User interface theme preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

const fn default_font_scale() -> f32 {
    1.0
}

const fn default_window_size() -> [f32; 2] {
    [1200.0, 800.0]
}

const fn default_true() -> bool {
    true
}

/// User preference for approving tools that the agent wants to run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalMode {
    /// Ask before every tool invocation (the safe default).
    #[default]
    AskEveryAction,
    /// Automatically allow safe reads, searches, validations, and new staged artifacts ("Approve for Me").
    AutoApproveSafeReads,
    /// Reduce routine prompts inside authorized project scope while keeping destructive/external/sandbox guards.
    FullAccess,
}

impl ToolApprovalMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AskEveryAction => "Ask for Approval",
            Self::AutoApproveSafeReads => "Approve for Me",
            Self::FullAccess => "Full Access",
        }
    }

    #[must_use]
    pub const fn short_description(self) -> &'static str {
        match self {
            Self::AskEveryAction => {
                "Always ask before editing files, running tools, or accessing external resources."
            }
            Self::AutoApproveSafeReads => {
                "Auto-approve safe reads, project searches, validations, and new staged files."
            }
            Self::FullAccess => {
                "Reduce routine prompts inside the active project; destructive & external ops still confirm."
            }
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AskEveryAction => "ask_every_action",
            Self::AutoApproveSafeReads => "auto_approve_safe_reads",
            Self::FullAccess => "full_access",
        }
    }

    #[must_use]
    pub const fn is_full_access(self) -> bool {
        matches!(self, Self::FullAccess)
    }
}

/// User-selected accent preset (or custom `#RRGGBB` hex) applied live across `ThemeTokens` (`Task 97440`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    SlateBlue,
    Sage,
    SoftIndigo,
    MutedAmber,
    Graphite,
    Custom(String),
}

impl AccentColor {
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::SlateBlue => "Slate Blue",
            Self::Sage => "Sage",
            Self::SoftIndigo => "Soft Indigo",
            Self::MutedAmber => "Muted Amber",
            Self::Graphite => "Graphite",
            Self::Custom(_) => "Custom",
        }
    }
}

/// Comfortable vs. wide reading measure for chat and workspace views (`Task 97440`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingWidth {
    #[default]
    Comfortable,
    Wide,
}

impl ReadingWidth {
    #[must_use]
    pub const fn max_width_px(self) -> f32 {
        match self {
            Self::Comfortable => 700.0,
            Self::Wide => 920.0,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Comfortable => "Comfortable",
            Self::Wide => "Wide",
        }
    }
}

/// Versioned application settings persisted in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    pub schema_version: u32,
    #[serde(default)]
    pub theme: ThemePreference,
    #[serde(default = "default_font_scale")]
    pub font_scale: f32,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default = "default_window_size")]
    pub window_size: [f32; 2],
    #[serde(default)]
    pub model_load_policy: ModelLoadPolicy,
    #[serde(default = "default_true")]
    pub auto_unload_on_switch: bool,
    #[serde(default)]
    pub default_sampling: SamplingParams,
    #[serde(default)]
    pub default_system_prompt: String,
    /// Progressive Disclosure toggle: `false` (default) = clean Simple Mode; `true` = Advanced / Developer Mode.
    #[serde(default)]
    pub advanced_mode: bool,
    /// Approval preference for agent tool calls. Missing legacy settings default to asking each time.
    #[serde(default)]
    pub tool_approval_mode: ToolApprovalMode,
    /// Optional per-project approval mode overrides (`project_id -> ToolApprovalMode`).
    #[serde(default)]
    pub project_approval_modes: BTreeMap<String, ToolApprovalMode>,
    /// When `true`, exposes native `web__search` and `web__fetch_page` tools in chat turns (`M10.6c`).
    #[serde(default)]
    pub web_search_enabled: bool,
    /// Optional slugs of Agent Skills pinned by the user for automatic inclusion (respecting enabled state).
    #[serde(default)]
    pub pinned_skills: Vec<String>,
    /// When `true`, deterministically routes turns using `kestrel_core::routing::route_model` (`M12`).
    #[serde(default)]
    pub auto_model_routing: bool,
    /// Strategy used when `auto_model_routing` is enabled (`local_first`, `local_only`, `fastest_cascade`, `best_quality`).
    #[serde(default)]
    pub auto_routing_strategy: crate::routing::RoutingStrategy,
    /// Capture policy for M13 durable memories (`ask` default, `auto_with_badge`, `off`).
    #[serde(default)]
    pub memory_capture_policy: crate::memory::MemoryCapturePolicy,
    /// Hybrid memory runtime configuration (session candidate cap, lifecycle observation, consolidation).
    #[serde(default)]
    pub memory_settings: crate::memory::MemoryRuntimeSettings,
    /// Accent color preset or custom `#RRGGBB` hex (`Task 97440`).
    #[serde(default)]
    pub accent_color: AccentColor,
    /// Reading column width preference (`Comfortable` 700px / `Wide` 920px, `Task 97440`).
    #[serde(default)]
    pub reading_width: ReadingWidth,
    /// Optional explicit Web Search backend configuration (API keys stored only via [`SecretRef`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_config: Option<crate::web_tools::WebSearchConfig>,
}

impl AppSettings {
    /// Current supported schema version for `settings.toml`.
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    /// Validates schema version and value bounds before applying or saving settings.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.schema_version != Self::CURRENT_SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSchemaVersion {
                found: self.schema_version,
                supported: Self::CURRENT_SCHEMA_VERSION,
            });
        }

        if !self.font_scale.is_finite() || !(0.5..=3.0).contains(&self.font_scale) {
            return Err(StorageError::InvalidConfig(format!(
                "font_scale must be finite and within [0.5, 3.0], got {}",
                self.font_scale
            )));
        }

        let [width, height] = self.window_size;
        if !width.is_finite() || !height.is_finite() || width < 320.0 || height < 240.0 {
            return Err(StorageError::InvalidConfig(format!(
                "window_size dimensions must be finite and >= [320, 240], got [{width}, {height}]"
            )));
        }

        self.default_sampling.validate()?;

        Ok(())
    }

    /// Resolves the effective [`ToolApprovalMode`] for `project_id`, falling back to `tool_approval_mode`.
    #[must_use]
    pub fn effective_approval_mode(&self, project_id: Option<&ProjectId>) -> ToolApprovalMode {
        project_id
            .and_then(|pid| self.project_approval_modes.get(pid.as_str()).copied())
            .unwrap_or(self.tool_approval_mode)
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: Self::CURRENT_SCHEMA_VERSION,
            theme: ThemePreference::System,
            font_scale: default_font_scale(),
            sidebar_collapsed: false,
            window_size: default_window_size(),
            model_load_policy: ModelLoadPolicy::SingleActiveAutoUnload,
            auto_unload_on_switch: true,
            default_sampling: SamplingParams::default(),
            default_system_prompt: String::new(),
            advanced_mode: false,
            tool_approval_mode: ToolApprovalMode::AskEveryAction,
            project_approval_modes: BTreeMap::new(),
            web_search_enabled: false,
            pinned_skills: Vec::new(),
            auto_model_routing: false,
            auto_routing_strategy: crate::routing::RoutingStrategy::LocalFirst,
            memory_capture_policy: crate::memory::MemoryCapturePolicy::Ask,
            memory_settings: crate::memory::MemoryRuntimeSettings::default(),
            accent_color: AccentColor::SlateBlue,
            reading_width: ReadingWidth::Comfortable,
            web_search_config: None,
        }
    }
}

/// Supported provider adapter categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Lemonade,
    OpenAiCompatible,
}

impl ProviderKind {
    /// Stable lowercase identifier used in persistence schemas.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lemonade => "lemonade",
            Self::OpenAiCompatible => "openai_compatible",
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProviderKind {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "lemonade" => Ok(Self::Lemonade),
            "openai_compatible" => Ok(Self::OpenAiCompatible),
            other => Err(StorageError::InvalidConfig(format!(
                "unknown provider kind: '{other}'"
            ))),
        }
    }
}

/// Zero-disk reference to a provider API key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretRef {
    Keyring(String),
    EnvVar(String),
    SessionOnly,
}

impl SecretRef {
    /// Parses a persisted secret reference (`keyring:<id>` or `env:<VAR_NAME>`),
    /// rejecting raw plaintext credentials and malformed references.
    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        if let Some(id) = raw.strip_prefix("keyring:") {
            let trimmed = id.trim();
            if trimmed.is_empty() || trimmed != id {
                return Err(StorageError::InvalidSecretRef(
                    "keyring reference must be 'keyring:<non-empty-id>' without leading/trailing whitespace".into(),
                ));
            }
            return Ok(Self::Keyring(id.to_owned()));
        }

        if let Some(var) = raw.strip_prefix("env:") {
            if var.is_empty() || var.contains('=') || var.chars().any(char::is_whitespace) {
                return Err(StorageError::InvalidSecretRef(
                    "environment secret reference must be 'env:<VAR_NAME>' without spaces or '='"
                        .into(),
                ));
            }
            return Ok(Self::EnvVar(var.to_owned()));
        }

        Err(StorageError::InvalidSecretRef(
            "raw secrets are forbidden; expected 'keyring:<id>' or 'env:<VAR_NAME>'".into(),
        ))
    }

    /// Formats the reference for SQLite storage (`NULL` for `SessionOnly`).
    #[must_use]
    pub fn to_storage_string(&self) -> Option<String> {
        match self {
            Self::Keyring(id) => Some(format!("keyring:{id}")),
            Self::EnvVar(var) => Some(format!("env:{var}")),
            Self::SessionOnly => None,
        }
    }
}

/// Returns `true` if `name` is a credential-bearing HTTP header that MUST NOT be persisted in
/// plaintext inside SQLite `custom_headers`.
#[must_use]
pub fn is_sensitive_custom_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "api-key"
            | "x-auth-token"
            | "x-access-token"
            | "cookie"
            | "set-cookie"
            | "x-secret"
    ) || lower.ends_with("-api-key")
        || lower.ends_with("-auth-token")
        || lower.ends_with("-secret")
}

/// Returns `true` if `base_url` uses plain `http://` targeting a non-loopback host.
#[must_use]
pub fn is_non_loopback_plain_http(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    let Some(rest) = trimmed
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])
    else {
        return false;
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp)
        .trim();
    if host_port.is_empty() {
        return false;
    }

    let host = if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((ipv6_host, _)) = after_open.split_once(']') else {
            return false;
        };
        ipv6_host
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    if host.is_empty() {
        return false;
    }

    if host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case("localhost.") {
        return false;
    }

    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return !ip.is_loopback();
    }

    true
}

/// Non-secret configuration for a registered AI provider.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: ProviderId,
    pub kind: ProviderKind,
    pub display_name: String,
    pub base_url: String,
    pub api_prefix: String,
    pub enabled: bool,
    pub api_key_ref: Option<SecretRef>,
    pub allow_insecure_http: bool,
    pub custom_headers: BTreeMap<String, String>,
    pub custom_models: Vec<String>,
    pub request_timeout_secs: Option<u64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&str, &str> = self
            .custom_headers
            .keys()
            .map(|k| (k.as_str(), "<redacted>"))
            .collect();
        f.debug_struct("ProviderConfig")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("display_name", &self.display_name)
            .field("base_url", &self.base_url)
            .field("api_prefix", &self.api_prefix)
            .field("enabled", &self.enabled)
            .field("api_key_ref", &self.api_key_ref)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("custom_headers", &redacted_headers)
            .field("custom_models", &self.custom_models)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// Inference sampling parameters across defaults, models, assistants, and conversations.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SamplingParams {
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub max_tokens: Option<u32>,
    pub top_k: Option<u32>,
    pub min_p: Option<f32>,
    pub repeat_penalty: Option<f32>,
    pub frequency_penalty: Option<f32>,
    pub presence_penalty: Option<f32>,
    pub stop: Vec<String>,
}

impl SamplingParams {
    /// Validates finite numeric bounds for configured sampling parameters.
    pub fn validate(&self) -> Result<(), StorageError> {
        if let Some(temperature) = self.temperature
            && (!temperature.is_finite() || temperature < 0.0 || temperature > 2.0)
        {
            return Err(StorageError::InvalidConfig(format!(
                "temperature must be finite and within [0.0, 2.0], got {temperature}"
            )));
        }
        if let Some(top_p) = self.top_p
            && (!top_p.is_finite() || top_p <= 0.0 || top_p > 1.0)
        {
            return Err(StorageError::InvalidConfig(format!(
                "top_p must be finite and within (0.0, 1.0], got {top_p}"
            )));
        }
        if let Some(max_tokens) = self.max_tokens
            && max_tokens == 0
        {
            return Err(StorageError::InvalidConfig(
                "max_tokens must be >= 1 when specified".into(),
            ));
        }
        if let Some(top_k) = self.top_k
            && top_k == 0
        {
            return Err(StorageError::InvalidConfig(
                "top_k must be >= 1 when specified".into(),
            ));
        }
        if let Some(min_p) = self.min_p
            && (!min_p.is_finite() || min_p < 0.0 || min_p > 1.0)
        {
            return Err(StorageError::InvalidConfig(format!(
                "min_p must be finite and within [0.0, 1.0], got {min_p}"
            )));
        }
        if let Some(repeat_penalty) = self.repeat_penalty
            && (!repeat_penalty.is_finite() || repeat_penalty <= 0.0)
        {
            return Err(StorageError::InvalidConfig(format!(
                "repeat_penalty must be finite and > 0.0, got {repeat_penalty}"
            )));
        }
        if let Some(frequency_penalty) = self.frequency_penalty
            && (!frequency_penalty.is_finite() || !(-2.0..=2.0).contains(&frequency_penalty))
        {
            return Err(StorageError::InvalidConfig(format!(
                "frequency_penalty must be finite and within [-2.0, 2.0], got {frequency_penalty}"
            )));
        }
        if let Some(presence_penalty) = self.presence_penalty
            && (!presence_penalty.is_finite() || !(-2.0..=2.0).contains(&presence_penalty))
        {
            return Err(StorageError::InvalidConfig(format!(
                "presence_penalty must be finite and within [-2.0, 2.0], got {presence_penalty}"
            )));
        }
        Ok(())
    }
}

/// Model catalog/installed entry reported by a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: ModelId,
    pub provider_id: ProviderId,
    pub display_name: String,
    pub recipe: Option<RecipeId>,
    pub backend: Option<BackendId>,
    pub size_bytes: Option<u64>,
    pub downloaded: bool,
    pub loaded: bool,
    pub labels: Vec<String>,
    pub capabilities: ModelCapabilities,
}

impl ModelInfo {
    /// Returns `true` when this model is suitable for interactive chat / text generation,
    /// omitting embeddings, rerankers, speech-only (STT/TTS), and image-generation models.
    #[must_use]
    pub fn is_text_generation_model(&self) -> bool {
        for label in &self.labels {
            let norm = label.trim().to_ascii_lowercase();
            if matches!(
                norm.as_str(),
                "embedding"
                    | "embeddings"
                    | "embed"
                    | "rerank"
                    | "reranker"
                    | "reranking"
                    | "tts"
                    | "stt"
                    | "asr"
                    | "audio-only"
                    | "image-gen"
                    | "image-generation"
                    | "diffusion"
                    | "sd"
                    | "whisper"
                    | "kokoro"
            ) {
                return false;
            }
        }

        if let Some(ref recipe) = self.recipe {
            let r = recipe.as_str().trim().to_ascii_lowercase();
            if matches!(
                r.as_str(),
                "whispercpp"
                    | "kokoro"
                    | "sd-cpp"
                    | "sd"
                    | "embedding"
                    | "embeddings"
                    | "rerank"
                    | "reranker"
            ) {
                return false;
            }
        }

        for candidate in [self.id.as_str(), self.display_name.as_str()] {
            let lower = candidate.to_ascii_lowercase();
            for sub in [
                "all-minilm",
                "text-embedding",
                "stable-diffusion",
                "bge-m3",
                "bge-base",
                "bge-small",
                "bge-large",
                "snowflake-arctic-embed",
                "gte-large",
                "gte-base",
                "e5-large",
                "e5-base",
                "e5-small",
            ] {
                if lower.contains(sub) {
                    return false;
                }
            }
            if lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|tok| {
                    matches!(
                        tok,
                        "embed"
                            | "embedding"
                            | "embeddings"
                            | "rerank"
                            | "reranker"
                            | "reranking"
                            | "whisper"
                            | "kokoro"
                            | "sdxl"
                            | "tts"
                            | "asr"
                    )
                })
            {
                return false;
            }
        }

        true
    }
}

/// Durable user-authored per-model overrides surviving catalog refreshes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelUserSettings {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub sampling_params: SamplingParams,
    pub capability_overrides: ModelCapabilityOverrides,
    pub context_length_override: Option<u32>,
    pub updated_at: i64,
}

/// Currently loaded model entry reported by a provider health probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedModelInfo {
    pub model_id: ModelId,
    pub recipe: Option<RecipeId>,
    pub backend: Option<BackendId>,
    pub device: Option<String>,
    pub model_type: Option<String>,
}

/// Live health and residency status returned by `AiProvider::health_check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub healthy: bool,
    pub version: Option<String>,
    pub loaded_models: Vec<LoadedModelInfo>,
    pub max_loaded_models: Option<u32>,
}

/// Scope selector for listing provider models.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelListFilter {
    #[default]
    InstalledOnly,
    AllCatalog,
}

/// Lightweight conversation metadata for sidebar hydration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSummary {
    pub id: ConversationId,
    pub title: String,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub provider_id: Option<ProviderId>,
    pub model_id: Option<ModelId>,
    pub active_leaf_message_id: Option<MessageId>,
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Full conversation record persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationRecord {
    pub id: ConversationId,
    pub title: String,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub provider_id: Option<ProviderId>,
    pub model_id: Option<ModelId>,
    pub assistant_id: Option<String>,
    pub active_leaf_message_id: Option<MessageId>,
    pub system_prompt: String,
    pub params: SamplingParams,
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Role of a message node in a conversation tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

impl MessageRole {
    /// Stable lowercase identifier used in SQLite CHECK constraints.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

impl fmt::Display for MessageRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MessageRole {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "system" => Ok(Self::System),
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            "tool" => Ok(Self::Tool),
            other => Err(StorageError::Database(format!(
                "invalid message role: '{other}'"
            ))),
        }
    }
}

/// Persistence lifecycle state of a message node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Pending,
    Streaming,
    Completed,
    Stopped,
    Error,
}

impl MessageStatus {
    /// Stable lowercase identifier used in SQLite CHECK constraints.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Streaming => "streaming",
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for MessageStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MessageStatus {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "streaming" => Ok(Self::Streaming),
            "completed" => Ok(Self::Completed),
            "stopped" => Ok(Self::Stopped),
            "error" => Ok(Self::Error),
            other => Err(StorageError::Database(format!(
                "invalid message status: '{other}'"
            ))),
        }
    }
}

/// Token count and generation speed telemetry for a message or stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub total_tokens: Option<u32>,
    pub tokens_per_second: Option<f64>,
}

/// Persisted message node in a branched conversation tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub conversation_id: ConversationId,
    pub parent_id: Option<MessageId>,
    pub role: MessageRole,
    pub content: String,
    pub reasoning: Option<String>,
    pub status: MessageStatus,
    pub provider_id: Option<ProviderId>,
    pub model_id: Option<ModelId>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub usage: Option<TokenUsage>,
    pub metadata: serde_json::Value,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

/// Atomic terminal state commit payload for a streamed assistant message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageFinalize {
    pub conversation_id: ConversationId,
    pub message_id: MessageId,
    pub content: String,
    pub reasoning: Option<String>,
    pub status: MessageStatus,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub usage: Option<TokenUsage>,
    pub metadata: serde_json::Value,
    pub completed_at: i64,
}

/// Sibling-version metadata for a single message on an active conversation branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBranchInfo {
    /// Deterministic oldest-to-newest list of sibling message IDs sharing the same `parent_id`.
    pub sibling_ids: Vec<MessageId>,
    /// Zero-based index of the active message within `sibling_ids`.
    pub active_index: usize,
}

/// Full-text search hit returned by `ConversationRepository::search_fts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub conversation_id: ConversationId,
    pub message_id: Option<MessageId>,
    pub title: String,
    pub snippet: String,
}

/// Maximum size allowed for a single attached image or PDF (16 MiB).
pub const MAX_IMAGE_ATTACHMENT_BYTES: usize = 16 * 1024 * 1024;

/// Maximum size allowed for a single attached plain-text / code document (2 MiB).
pub const MAX_DOCUMENT_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum Unicode scalar values injected into a prompt per attached text/PDF document.
pub const MAX_EXTRACTED_DOCUMENT_CHARS: usize = 120_000;

/// Maximum number of attachments (images and/or documents) on a single user turn.
pub const MAX_IMAGES_PER_MESSAGE: usize = 8;

/// High-level category of a user-attached file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    /// Raster image sent via OpenAI/Lemonade multimodal `image_url` parts (requires vision model).
    Image,
    /// Text, code, structured data, or PDF document whose text is injected into prompt context.
    Document,
}

/// Extracted text payload for an attached document ready to inject into a prompt turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentPart {
    pub filename: String,
    pub mime_type: String,
    pub text: String,
}

/// Wire-ready image payload attached to an outgoing [`ChatMessage`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImagePart {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for ImagePart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePart")
            .field("mime_type", &self.mime_type)
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

/// Persisted metadata for an image or document blob attached to a message (`attachments` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub id: AttachmentId,
    pub message_id: MessageId,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub rel_path: String,
    pub created_at: i64,
}

/// Source of an attachment staged by the UI before core validates and stores it in `blobs/<sha256>`.
#[derive(Clone, PartialEq, Eq)]
pub enum StagedImageSource {
    FilePath(PathBuf),
    Bytes(Vec<u8>),
}

impl fmt::Debug for StagedImageSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FilePath(p) => f.debug_tuple("FilePath").field(p).finish(),
            Self::Bytes(b) => f
                .debug_tuple("Bytes")
                .field(&format!("<{} bytes>", b.len()))
                .finish(),
        }
    }
}

/// User-staged image or document input submitted with a chat turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedImageInput {
    pub filename: String,
    pub source: StagedImageSource,
}

/// Result of inspecting the OS clipboard for pasted images or copied files (off the UI thread).
#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardAttachment {
    /// No image or file URI list found in clipboard (normal text paste applies).
    Empty,
    /// One or more local file paths copied from a file manager (`text/uri-list`).
    FilePaths(Vec<PathBuf>),
    /// Inline raster image bytes copied from a screenshot tool or image viewer.
    Image { filename: String, bytes: Vec<u8> },
}

impl fmt::Debug for ClipboardAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("ClipboardAttachment::Empty"),
            Self::FilePaths(paths) => f.debug_tuple("FilePaths").field(paths).finish(),
            Self::Image { filename, bytes } => f
                .debug_struct("Image")
                .field("filename", filename)
                .field("bytes_len", &bytes.len())
                .finish(),
        }
    }
}

/// Content-addressed blob metadata returned by [`crate::ports::storage::BlobStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    pub sha256: String,
    pub rel_path: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

/// Returns `true` when `mime_type` represents a raster image sent via `image_url`.
#[must_use]
pub fn is_image_mime(mime_type: &str) -> bool {
    mime_type.starts_with("image/")
}

/// Best-effort filename extension check used by passive UI before off-thread magic-byte inspection.
#[must_use]
pub fn looks_like_image_filename(filename: &str) -> bool {
    let ext = filename
        .rsplit('.')
        .next()
        .filter(|_| filename.contains('.'))
        .map(str::to_ascii_lowercase);
    matches!(
        ext.as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif")
    )
}

/// Detects supported raster image MIME types strictly from magic-byte headers.
#[must_use]
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Validates image attachment byte bounds and magic-byte MIME signature.
pub fn validate_image_bytes(bytes: &[u8]) -> Result<&'static str, StorageError> {
    if bytes.is_empty() {
        return Err(StorageError::InvalidConfig(
            "image attachment is empty".to_owned(),
        ));
    }
    if bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES {
        return Err(StorageError::InvalidConfig(format!(
            "image attachment ({} bytes) exceeds maximum supported size ({MAX_IMAGE_ATTACHMENT_BYTES} bytes)",
            bytes.len()
        )));
    }
    detect_image_mime(bytes).ok_or_else(|| {
        StorageError::InvalidConfig(
            "unsupported image format (supported: PNG, JPEG, WebP, GIF)".to_owned(),
        )
    })
}

/// Infers a clean text/document MIME type from a filename extension for valid UTF-8 documents.
#[must_use]
pub fn infer_text_mime(filename: &str) -> &'static str {
    let ext = filename
        .rsplit('.')
        .next()
        .filter(|_| filename.contains('.'))
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("tsv") => "text/tab-separated-values",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("xml" | "svg") => "application/xml",
        Some("yaml" | "yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("sql") => "application/sql",
        _ => "text/plain",
    }
}

/// Validates and classifies any supported attachment (raster image, PDF, or UTF-8 text/code document).
pub fn classify_attachment_bytes(
    filename: &str,
    bytes: &[u8],
) -> Result<(AttachmentKind, &'static str), StorageError> {
    if bytes.is_empty() {
        return Err(StorageError::InvalidConfig(format!(
            "attachment '{filename}' is empty"
        )));
    }
    if let Some(img_mime) = detect_image_mime(bytes) {
        if bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES {
            return Err(StorageError::InvalidConfig(format!(
                "image '{filename}' ({} bytes) exceeds maximum supported size ({MAX_IMAGE_ATTACHMENT_BYTES} bytes)",
                bytes.len()
            )));
        }
        return Ok((AttachmentKind::Image, img_mime));
    }
    if bytes.starts_with(b"%PDF-") {
        if bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES {
            return Err(StorageError::InvalidConfig(format!(
                "PDF '{filename}' ({} bytes) exceeds maximum supported size ({MAX_IMAGE_ATTACHMENT_BYTES} bytes)",
                bytes.len()
            )));
        }
        return Ok((AttachmentKind::Document, "application/pdf"));
    }
    if bytes.len() > MAX_DOCUMENT_ATTACHMENT_BYTES {
        return Err(StorageError::InvalidConfig(format!(
            "document '{filename}' ({} bytes) exceeds maximum text document size ({MAX_DOCUMENT_ATTACHMENT_BYTES} bytes)",
            bytes.len()
        )));
    }
    if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return Err(StorageError::InvalidConfig(format!(
            "unsupported binary file '{filename}' (supported: PNG, JPEG, WebP, GIF, PDF, and UTF-8 text/code documents)"
        )));
    }
    Ok((AttachmentKind::Document, infer_text_mime(filename)))
}

/// Safely caps extracted document text to [`MAX_EXTRACTED_DOCUMENT_CHARS`] on a UTF-8 char boundary.
#[must_use]
pub fn truncate_document_text(text: &str) -> String {
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(MAX_EXTRACTED_DOCUMENT_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}\n\n[... truncated at {MAX_EXTRACTED_DOCUMENT_CHARS} characters ...]")
    } else {
        truncated
    }
}

/// Maximum number of agentic tool-calling rounds allowed within a single user turn.
pub const MAX_TOOL_ROUNDS: usize = 16;

/// Maximum UTF-8 byte length captured from a single MCP tool execution output (64 KiB).
pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// Stable string identifier for a configured MCP server (`mcp_servers.id`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct McpServerId(String);

impl McpServerId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for McpServerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Persisted configuration for a local stdio MCP server (`mcp_servers` table).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: McpServerId,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&String> = self.env.keys().collect();
        f.debug_struct("McpServerConfig")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env_keys", &env_keys)
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl McpServerConfig {
    /// Validates required fields and rejects empty or control-character-corrupted inputs.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.id.as_str().trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "MCP server id must not be empty".to_owned(),
            ));
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(StorageError::InvalidConfig(
                "MCP server name must be between 1 and 120 characters".to_owned(),
            ));
        }
        let cmd = self.command.trim();
        if cmd.is_empty() || cmd.contains('\0') || cmd.contains('\n') {
            return Err(StorageError::InvalidConfig(
                "MCP server command must be a non-empty executable name or path".to_owned(),
            ));
        }
        for arg in &self.args {
            if arg.contains('\0') {
                return Err(StorageError::InvalidConfig(
                    "MCP server arguments must not contain NUL bytes".to_owned(),
                ));
            }
        }
        for (k, v) in &self.env {
            let key = k.trim();
            if key.is_empty() || key.contains('=') || key.contains('\0') || v.contains('\0') {
                return Err(StorageError::InvalidConfig(format!(
                    "invalid MCP environment variable '{k}'"
                )));
            }
        }
        Ok(())
    }
}

/// Generates a collision-safe OpenAI function name (`mcp__<server_slug>__<tool_slug>`) <= 64 chars.
#[must_use]
pub fn qualify_mcp_tool_name(server_id: &McpServerId, tool_name: &str) -> String {
    fn slug(raw: &str, max_len: usize) -> String {
        let mut out = String::with_capacity(raw.len().min(max_len));
        for ch in raw.chars() {
            if out.len() >= max_len {
                break;
            }
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                out.push(ch);
            } else {
                out.push('_');
            }
        }
        if out.is_empty() {
            out.push_str("tool");
        }
        out
    }
    let srv = slug(server_id.as_str(), 20);
    let tool = slug(tool_name, 36);
    format!("mcp__{srv}__{tool}")
}

/// Discovered tool metadata advertised by a connected MCP server via `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub server_id: McpServerId,
    pub server_name: String,
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Model-requested tool invocation emitted in an OpenAI/Lemonade `tool_calls` turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

/// Output returned after executing (or denying) an MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExecutionResult {
    pub tool_call_id: String,
    pub content: String,
    pub is_error: bool,
}

/// Explicit user decision for a pending MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalDecision {
    Approve,
    Deny { reason: Option<String> },
}

/// Pending tool execution awaiting explicit user approval in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingToolApproval {
    pub approval_id: String,
    pub conversation_id: ConversationId,
    pub tool_call_id: String,
    pub server_id: McpServerId,
    pub server_name: String,
    pub tool_name: String,
    pub qualified_name: String,
    pub arguments_pretty: String,
    /// Canonical operation category label (`read`, `create`, `modify`, `execute`, `delete`, `external`, `permission`).
    #[serde(default)]
    pub operation_category: Option<String>,
    /// Target workspace file, directory, or external resource impacted by this request.
    #[serde(default)]
    pub target_resource: Option<String>,
    /// Human-readable active project/directory label for scope clarity.
    #[serde(default)]
    pub project_label: Option<String>,
    /// Risk classification (`low`, `medium`, `high`, `critical`).
    #[serde(default)]
    pub risk_level: Option<String>,
    /// Whether the operation is reversible via diff rollback / version backup.
    #[serde(default)]
    pub reversible: Option<bool>,
    /// Deterministic SHA-256 hash binding this approval to exact operation parameters.
    #[serde(default)]
    pub binding_hash: Option<String>,
    /// Optional short explanation or diff/preview excerpt for user review.
    #[serde(default)]
    pub preview_excerpt: Option<String>,
}

/// Human-friendly presentation summary of a [`PendingToolApproval`], keeping raw JSON
/// hidden behind an optional disclosure while surfacing key facts clearly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolApprovalSummary {
    pub title: String,
    pub subtitle: String,
    pub facts: Vec<(String, String, bool)>,
    pub preview_code: Option<(String, String)>,
    pub incomplete_raw: bool,
}

impl PendingToolApproval {
    /// Builds a concise, human-readable summary of this approval request.
    #[must_use]
    pub fn summary(&self) -> ToolApprovalSummary {
        let parsed = serde_json::from_str::<serde_json::Value>(&self.arguments_pretty).ok();
        let raw_str = parsed
            .as_ref()
            .and_then(|v| v.as_object())
            .filter(|obj| obj.len() == 1 && obj.contains_key("raw"))
            .and_then(|obj| obj.get("raw").and_then(serde_json::Value::as_str));
        let incomplete_raw = raw_str.is_some();

        let field = |key: &str| -> Option<String> {
            if let Some(raw) = raw_str {
                return extract_loose_raw_json_field(raw, key);
            }
            parsed
                .as_ref()
                .and_then(|v| v.get(key))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };

        let mut facts: Vec<(String, String, bool)> = Vec::new();
        let mut preview_code: Option<(String, String)> = None;

        let (title, subtitle) = match self.tool_name.as_str() {
            "propose_edit" => {
                let path = field("path");
                if let Some(ref p) = path {
                    facts.push(("File".to_owned(), p.clone(), true));
                }
                if let Some(desc) = field("description") {
                    facts.push((
                        "Summary".to_owned(),
                        truncate_single_line_str(&desc, 160),
                        false,
                    ));
                }
                if let Some(content) = parsed
                    .as_ref()
                    .and_then(|v| {
                        v.get("proposed_content")
                            .and_then(serde_json::Value::as_str)
                    })
                    .filter(|s| !s.trim().is_empty())
                {
                    preview_code = Some((
                        path.clone().unwrap_or_else(|| "content".to_owned()),
                        content.to_owned(),
                    ));
                }
                let sub = match path {
                    Some(p) => format!("{} wants to edit {p}", self.server_name),
                    None => format!("{} wants to edit a file", self.server_name),
                };
                ("Allow file edit?".to_owned(), sub)
            }
            "read_file" => {
                let path = field("path");
                if let Some(ref p) = path {
                    facts.push(("File".to_owned(), p.clone(), true));
                }
                let sub = match path {
                    Some(p) => format!("{} wants to read {p}", self.server_name),
                    None => format!("{} wants to read a file", self.server_name),
                };
                ("Allow file read?".to_owned(), sub)
            }
            "list_dir" => {
                let path = field("path").unwrap_or_else(|| ".".to_owned());
                facts.push(("Folder".to_owned(), path.clone(), true));
                (
                    "Allow folder access?".to_owned(),
                    format!("{} wants to list files in {path}", self.server_name),
                )
            }
            "search_code" => {
                let pattern = field("pattern").or_else(|| field("query"));
                if let Some(ref pat) = pattern {
                    facts.push(("Query".to_owned(), truncate_single_line_str(pat, 120), true));
                }
                if let Some(path) = field("path") {
                    facts.push(("Folder".to_owned(), path, true));
                }
                let sub = match pattern {
                    Some(pat) => format!(
                        "{} wants to search for \"{}\"",
                        self.server_name,
                        truncate_single_line_str(&pat, 60)
                    ),
                    None => format!("{} wants to search project files", self.server_name),
                };
                ("Allow code search?".to_owned(), sub)
            }
            "run_command" => {
                let program = field("program").unwrap_or_default();
                let args: Vec<String> = parsed
                    .as_ref()
                    .and_then(|v| v.get("args").and_then(serde_json::Value::as_array))
                    .map(|arr| {
                        arr.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let cmd_line = if args.is_empty() {
                    program.clone()
                } else {
                    format!("{program} {}", args.join(" "))
                };
                if !cmd_line.trim().is_empty() {
                    facts.push(("Command".to_owned(), cmd_line.trim().to_owned(), true));
                }
                if let Some(cwd) = field("cwd") {
                    facts.push(("Folder".to_owned(), cwd, true));
                }
                let sub = if program.is_empty() {
                    format!("{} wants to run a command", self.server_name)
                } else {
                    format!("{} wants to run {program}", self.server_name)
                };
                ("Allow command?".to_owned(), sub)
            }
            "git_commit" => {
                if let Some(msg) = field("message") {
                    facts.push((
                        "Message".to_owned(),
                        truncate_single_line_str(&msg, 140),
                        false,
                    ));
                }
                (
                    "Allow Git commit?".to_owned(),
                    format!("{} wants to create a Git commit", self.server_name),
                )
            }
            "git_status" | "git_diff" | "git_log" => {
                if let Some(path) = field("path") {
                    facts.push(("Path".to_owned(), path, true));
                }
                (
                    "Allow Git check?".to_owned(),
                    format!("{} wants to inspect Git repository state", self.server_name),
                )
            }
            _ => {
                if !incomplete_raw
                    && let Some(obj) = parsed.as_ref().and_then(serde_json::Value::as_object)
                {
                    for (key, val) in obj.iter().take(4) {
                        let rendered = match val {
                            serde_json::Value::String(s) => truncate_single_line_str(s, 120),
                            serde_json::Value::Number(n) => n.to_string(),
                            serde_json::Value::Bool(b) => b.to_string(),
                            _ => continue,
                        };
                        if !rendered.is_empty() {
                            facts.push((key.clone(), rendered, key.contains("path")));
                        }
                    }
                }
                (
                    "Allow action?".to_owned(),
                    format!("{} wants to run {}", self.server_name, self.tool_name),
                )
            }
        };

        ToolApprovalSummary {
            title,
            subtitle,
            facts,
            preview_code,
            incomplete_raw,
        }
    }
}

fn extract_loose_raw_json_field(raw: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = raw.find(&needle)?;
    let rest = raw[start + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            match ch {
                'n' | 't' => out.push(' '),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            break;
        } else {
            out.push(ch);
        }
        if out.len() >= 140 {
            break;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn truncate_single_line_str(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// Live connection and tool-discovery state for a configured MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum McpServerStatus {
    Disconnected,
    Connecting,
    Connected { tools: Vec<ToolDefinition> },
    Error(String),
}

/// Single turn in an outgoing `ChatRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImagePart>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    /// Constructs a text-only [`ChatMessage`] with no attached images or tool calls.
    #[must_use]
    pub fn text(role: MessageRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

/// Runtime structured output / grammar-constrained decoding format requested on a [`ChatRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    /// Standard unconstrained text generation.
    Text,
    /// OpenAI-compatible JSON object mode (`{"type": "json_object"}`).
    JsonObject,
    /// OpenAI / Lemonade / llama.cpp JSON Schema grammar-constrained output.
    JsonSchema {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        schema: serde_json::Value,
        #[serde(default = "default_strict_true")]
        strict: bool,
    },
    /// Raw GBNF grammar passed to llama.cpp / Lemonade compatible endpoints.
    Grammar { gbnf: String },
}

const fn default_strict_true() -> bool {
    true
}

/// Provider-agnostic streaming chat completion request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: ModelId,
    pub messages: Vec<ChatMessage>,
    pub params: SamplingParams,
    pub assistant_prefill: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<crate::tool_reliability::ToolChoiceMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
}

/// Terminal reason reported at the end of a chat stream.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    Other(String),
}

/// Typed streaming event emitted by `AiProvider::chat_stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ChatStreamEvent {
    ReasoningDelta(String),
    ContentDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    Usage(TokenUsage),
    Finished {
        finish_reason: FinishReason,
    },
}

/// Options supplied when loading a model via `ModelLifecycle::load_model`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadOptions {
    pub ctx_size: Option<u32>,
    pub backend: Option<BackendId>,
    pub device: Option<String>,
    pub extra_args: Option<String>,
    pub merge_args: bool,
    pub save_options: bool,
}

/// Persistent server-side model load options sent via `ModelOptions::save_model_options`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLoadOptions {
    pub ctx_size: Option<u32>,
    pub backend: Option<BackendId>,
    pub device: Option<String>,
    pub extra_args: Option<String>,
    #[serde(default)]
    pub merge_args: Option<bool>,
}

/// Server-reported effective/saved/default options returned by `ModelOptions::get_model_options`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelServerOptions {
    pub model_id: ModelId,
    #[serde(default)]
    pub recipe: Option<RecipeId>,
    #[serde(default)]
    pub ctx_size: Option<i32>,
    #[serde(default)]
    pub resolved_ctx_size: Option<u32>,
    #[serde(default)]
    pub backend: Option<BackendId>,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub extra_args: Option<String>,
    #[serde(default)]
    pub merge_args: Option<bool>,
    #[serde(default)]
    pub saved: serde_json::Value,
    #[serde(default)]
    pub defaults: serde_json::Value,
}

/// Request payload for pulling/downloading a model via `ModelCatalog::pull_model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub model_id: ModelId,
    pub checkpoint: Option<String>,
    pub recipe: Option<RecipeId>,
    /// Optional multimodal projector filename (e.g. `mmproj-model-f16.gguf`) for vision GGUF repos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mmproj: Option<String>,
    /// Optional Lemonade capability/deployment labels (e.g. `["vision"]`, `["reasoning"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Optional registry or local source override (e.g. `"huggingface"`, `"modelscope"`, `"local_path"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl PullRequest {
    /// Constructs a built-in catalog pull request for `model_id` without custom registration fields.
    #[must_use]
    pub fn catalog(model_id: ModelId) -> Self {
        Self {
            model_id,
            checkpoint: None,
            recipe: None,
            mmproj: None,
            labels: Vec::new(),
            source: None,
        }
    }
}

/// One installable variant discovered by `ModelCatalog::inspect_pull_variants` (`GET /v1/pull/variants`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullVariantInfo {
    /// Variant name such as `"BF16"`, `"Q4_K_M"`, `"UD-Q4_K_XL"`, or exact filename stem.
    pub name: String,
    /// Primary GGUF / model file loaded for this variant.
    pub primary_file: String,
    /// Optional companion draft model filename paired with this variant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_file: Option<String>,
    /// All files belonging to this variant (multiple entries when sharded).
    #[serde(default)]
    pub files: Vec<String>,
    /// Whether this variant is split across multiple shards.
    #[serde(default)]
    pub sharded: bool,
    /// Total download size in bytes reported by the registry.
    #[serde(default)]
    pub size_bytes: u64,
}

/// Repository inspection payload returned by `ModelCatalog::inspect_pull_variants` (`GET /v1/pull/variants`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullVariantsInfo {
    /// Normalized repository identifier (`owner/repo`).
    pub checkpoint: String,
    /// Registry source (`huggingface`, `modelscope`, etc.).
    #[serde(default)]
    pub source: String,
    /// Suggested Lemonade recipe (`llamacpp`, `ryzenai-llm`, `collection.omni`, etc.).
    #[serde(default)]
    pub recipe: String,
    /// Repository kind (`gguf`, `onnx-ryzenai`, `collection`, or open string).
    #[serde(default)]
    pub repo_kind: String,
    /// Suggested model name without the `owner/` prefix.
    #[serde(default)]
    pub suggested_name: String,
    /// Inferred Lemonade model labels (e.g. `vision`, `embeddings`, `reranking`, `chat`).
    #[serde(default)]
    pub suggested_labels: Vec<String>,
    /// Companion `mmproj` filenames discovered in the repository.
    #[serde(default)]
    pub mmproj_files: Vec<String>,
    /// Draft-model filenames discovered in the repository.
    #[serde(default)]
    pub draft_files: Vec<String>,
    /// Ranked installable variants available in the repository.
    #[serde(default)]
    pub variants: Vec<PullVariantInfo>,
}

/// Normalizes a Hugging Face URL, direct `.gguf` file URL, or `owner/repo[:variant]` string into
/// the canonical `owner/repo` identifier expected by `GET /v1/pull/variants`.
pub fn parse_huggingface_repo_id(raw_repo_or_url: &str) -> Result<String, String> {
    let mut s = raw_repo_or_url.trim();
    if s.is_empty() {
        return Err(
            "Enter a Hugging Face URL or owner/repo (e.g. nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF)."
                .into(),
        );
    }
    if let Some((before_q, _)) = s.split_once('?') {
        s = before_q;
    }
    if let Some((before_h, _)) = s.split_once('#') {
        s = before_h;
    }
    for prefix in [
        "https://huggingface.co/",
        "http://huggingface.co/",
        "https://hf.co/",
        "http://hf.co/",
        "huggingface.co/",
        "hf.co/",
    ] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest;
            break;
        }
    }
    s = s.trim_matches('/');
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return Err(
            "Expected a Hugging Face repository like 'nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF' or its full URL."
                .into(),
        );
    }
    let owner = parts[0].trim();
    let repo_name = match parts[1].split_once(':') {
        Some((r, _)) => r.trim(),
        None => parts[1].trim(),
    };
    if owner.is_empty() || repo_name.is_empty() {
        return Err("Repository owner and name must both be non-empty.".into());
    }
    Ok(format!("{owner}/{repo_name}"))
}

/// Builds a Lemonade-compatible custom [`PullRequest`] from an inspected [`PullVariantsInfo`]
/// and the chosen [`PullVariantInfo`], preserving discovered `recipe`, `mmproj`, `labels`, and
/// `source` instead of blindly assuming `:Q4_K_M`.
#[must_use]
pub fn build_pull_request_from_variant(
    info: &PullVariantsInfo,
    variant: Option<&PullVariantInfo>,
    custom_name: &str,
    mmproj_override: Option<&str>,
    recipe_override: &str,
) -> PullRequest {
    let repo = info.checkpoint.trim();
    let checkpoint = match variant {
        Some(v) if !v.name.trim().is_empty() => format!("{repo}:{}", v.name.trim()),
        _ => repo.to_owned(),
    };
    let recipe_str = if !recipe_override.trim().is_empty() {
        recipe_override.trim().to_owned()
    } else if !info.recipe.trim().is_empty() {
        info.recipe.trim().to_owned()
    } else {
        "llamacpp".to_owned()
    };
    let raw_model_name = if !custom_name.trim().is_empty() {
        custom_name.trim().to_owned()
    } else {
        let base_raw = if !info.suggested_name.trim().is_empty() {
            info.suggested_name.trim()
        } else {
            repo.rsplit_once('/').map_or(repo, |(_, r)| r)
        };
        let base = strip_gguf_suffix(base_raw);
        match variant {
            Some(v) if !v.name.trim().is_empty() => format!("{base}-{}", v.name.trim()),
            _ => base.to_owned(),
        }
    };
    let sanitized_name = sanitize_user_model_name(&raw_model_name);
    let model_name = if sanitized_name.starts_with("user.") {
        sanitized_name
    } else {
        format!("user.{sanitized_name}")
    };
    let mmproj = mmproj_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| info.mmproj_files.first().cloned());
    let source = (!info.source.trim().is_empty()).then(|| info.source.trim().to_owned());

    PullRequest {
        model_id: ModelId::new(model_name),
        checkpoint: Some(checkpoint),
        recipe: Some(RecipeId::new(recipe_str)),
        mmproj,
        labels: info.suggested_labels.clone(),
        source,
    }
}

/// Parses a Hugging Face URL or `owner/repo[:variant]` reference into a Lemonade-compatible
/// custom [`PullRequest`] using the required `user.*` namespace and `llamacpp` recipe.
pub fn parse_huggingface_gguf_pull_request(
    raw_repo_or_url: &str,
    variant_override: &str,
    custom_name: &str,
) -> Result<PullRequest, String> {
    parse_huggingface_pull_request(raw_repo_or_url, variant_override, custom_name, "llamacpp")
}

/// Parses a Hugging Face URL or `owner/repo[:variant]` reference into a Lemonade-compatible
/// custom [`PullRequest`] using the required `user.*` namespace.
///
/// Accepts formats such as:
/// - `https://huggingface.co/LiquidAI/LFM3-Omni-2B` (non-GGUF / `transformers` auto-detected)
/// - `https://huggingface.co/LiquidAI/LFM3-Omni-2B-GGUF` (`llamacpp` + default `Q4_K_M`)
/// - `https://huggingface.co/LiquidAI/LFM3-Omni-2B-GGUF/blob/main/LFM3-Omni-2B.Q4_K_M.gguf`
/// - `https://huggingface.co/janhq/Jan-v3.5-4B-gguf`
/// - `janhq/Jan-v3.5-4B-gguf:Q4_K_M`
///
/// When `recipe_override` is blank, GGUF references (`.gguf` file, `gguf` repo name, or explicit
/// quantization tag such as `:Q4_K_M`) resolve to `"llamacpp"`; other repositories resolve to
/// `"transformers"` without appending a bogus `:Q4_K_M` suffix.
pub fn parse_huggingface_pull_request(
    raw_repo_or_url: &str,
    variant_override: &str,
    custom_name: &str,
    recipe_override: &str,
) -> Result<PullRequest, String> {
    let mut s = raw_repo_or_url.trim();
    if s.is_empty() {
        return Err(
            "Enter a Hugging Face URL or owner/repo (e.g. LiquidAI/LFM3-Omni-2B or janhq/Jan-v3.5-4B-gguf)."
                .into(),
        );
    }
    if let Some((before_q, _)) = s.split_once('?') {
        s = before_q;
    }
    if let Some((before_h, _)) = s.split_once('#') {
        s = before_h;
    }
    for prefix in [
        "https://huggingface.co/",
        "http://huggingface.co/",
        "https://hf.co/",
        "http://hf.co/",
        "huggingface.co/",
        "hf.co/",
    ] {
        if let Some(rest) = s
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
        {
            s = rest;
            break;
        }
    }
    s = s.trim_matches('/');

    // Support direct file URLs (`owner/repo/blob/main/Model-Q4_K_M.gguf` or `/resolve/main/...`)
    // as well as plain `owner/repo` and `owner/repo:variant`.
    let mut inline_variant: Option<String> = None;
    let mut is_gguf_file_url = false;
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return Err(
            "Expected a Hugging Face repository like 'LiquidAI/LFM3-Omni-2B' or its full URL."
                .into(),
        );
    }
    let owner = parts[0].trim();
    let (repo_name, colon_variant) = match parts[1].split_once(':') {
        Some((r, v)) => (r.trim(), Some(v.trim())),
        None => (parts[1].trim(), None),
    };
    if owner.is_empty() || repo_name.is_empty() {
        return Err("Repository owner and name must both be non-empty.".into());
    }
    if let Some(v) = colon_variant.filter(|v| !v.is_empty()) {
        inline_variant = Some(v.to_owned());
    } else if parts.len() >= 5
        && matches!(parts[2], "blob" | "resolve")
        && let Some(filename) = parts.last()
        && filename.to_ascii_lowercase().ends_with(".gguf")
    {
        is_gguf_file_url = true;
        inline_variant = Some(extract_gguf_variant_or_stem(filename));
    }

    let explicit_variant = {
        let ov = variant_override.trim();
        if !ov.is_empty() {
            Some(ov.to_owned())
        } else {
            inline_variant
        }
    };

    let explicit_recipe = recipe_override.trim();
    let repo_looks_gguf = is_gguf_file_url
        || repo_name.to_ascii_lowercase().contains("gguf")
        || explicit_variant
            .as_deref()
            .is_some_and(looks_like_gguf_quant_tag);

    let recipe = if !explicit_recipe.is_empty() {
        explicit_recipe.to_owned()
    } else if repo_looks_gguf {
        "llamacpp".to_owned()
    } else {
        "transformers".to_owned()
    };

    let variant = if let Some(v) = explicit_variant {
        Some(v)
    } else if recipe.eq_ignore_ascii_case("llamacpp") {
        Some("Q4_K_M".to_owned())
    } else {
        None
    };

    let checkpoint = match variant {
        Some(ref v) => format!("{owner}/{repo_name}:{v}"),
        None => format!("{owner}/{repo_name}"),
    };
    let raw_model_name = if !custom_name.trim().is_empty() {
        custom_name.trim().to_owned()
    } else {
        let base = strip_gguf_suffix(repo_name);
        match variant {
            Some(ref v) => format!("{base}-{v}"),
            None => base.to_owned(),
        }
    };
    let sanitized_name = sanitize_user_model_name(&raw_model_name);
    let model_name = if sanitized_name.starts_with("user.") {
        sanitized_name
    } else {
        format!("user.{sanitized_name}")
    };

    Ok(PullRequest {
        model_id: ModelId::new(model_name),
        checkpoint: Some(checkpoint),
        recipe: Some(RecipeId::new(recipe)),
        mmproj: None,
        labels: Vec::new(),
        source: None,
    })
}

fn looks_like_gguf_quant_tag(tag: &str) -> bool {
    let up = tag.trim().to_ascii_uppercase();
    up.starts_with('Q')
        || up.starts_with("IQ")
        || up.starts_with("UD-Q")
        || up.starts_with("UD-IQ")
        || up.starts_with("BF16")
        || up.starts_with("F16")
        || up.starts_with("F32")
        || up.starts_with("FP16")
        || up.starts_with("FP8")
        || up.starts_with("MXFP4")
        || up.starts_with("NVFP4")
        || up.ends_with(".GGUF")
}

fn strip_gguf_suffix(name: &str) -> &str {
    for suffix in ["-gguf", "-GGUF", "_gguf", "_GGUF", ".gguf", ".GGUF"] {
        if let Some(stripped) = name.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped;
        }
    }
    name
}

fn extract_gguf_variant_or_stem(filename: &str) -> String {
    let stem = strip_gguf_suffix(filename);
    if let Some((_, tail)) = stem.rsplit_once(['-', '.'])
        && looks_like_gguf_quant_tag(tail)
    {
        return tail.to_owned();
    }
    filename.to_owned()
}

fn sanitize_user_model_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else if ch.is_whitespace() || ch == '/' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() {
        "custom-model".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Incremental download progress frame emitted by `ModelCatalog::pull_model`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullProgressEvent {
    pub status: String,
    #[serde(default)]
    pub download_id: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub percent: Option<f32>,
    pub done: bool,
}

/// Control action sent to a provider's active download manager (`/downloads/control`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadAction {
    Pause,
    Resume,
    Cancel,
}

impl DownloadAction {
    /// Wire string expected by Lemonade `/downloads/control`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Cancel => "cancel",
        }
    }
}

/// Active or paused download entry reported by `ModelCatalog::list_downloads`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadInfo {
    pub id: String,
    #[serde(default)]
    pub model_id: Option<ModelId>,
    pub status: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub downloaded_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub percent: Option<f32>,
    #[serde(default)]
    pub paused: bool,
}

/// Structured GPU device summary parsed from `/system-info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDeviceInfo {
    pub name: String,
    pub vendor: String,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub vram_bytes: Option<u64>,
    #[serde(default)]
    pub virtual_mem_bytes: Option<u64>,
    #[serde(default)]
    pub integrated: Option<bool>,
    #[serde(default)]
    pub available: bool,
}

/// Model storage disk capacity reported by `/system-info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageInfo {
    pub path: String,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// Open descriptor for a backend advertised under a recipe in `/system-info`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackendDescriptor {
    pub backend: BackendId,
    pub state: String,
    pub tier: Option<String>,
    pub devices: Vec<String>,
    pub extra: serde_json::Value,
}

/// Recipe entry and its supported open backends returned by `HardwareTelemetry::system_info`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecipeBackends {
    pub recipe: RecipeId,
    pub backends: Vec<BackendDescriptor>,
}

/// Host hardware and recipe/backend inventory reported by `HardwareTelemetry::system_info`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub os: Option<String>,
    pub cpu: Option<String>,
    pub total_ram_bytes: Option<u64>,
    #[serde(default)]
    pub gpus: Vec<GpuDeviceInfo>,
    #[serde(default)]
    pub model_storage: Option<StorageInfo>,
    pub recipes: Vec<RecipeBackends>,
    pub raw: serde_json::Value,
}

/// Live GPU/VRAM/CPU utilization snapshot reported by `HardwareTelemetry::system_stats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemStats {
    pub cpu_percent: Option<f32>,
    pub gpu_percent: Option<f32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub ram_used_bytes: Option<u64>,
    pub raw: serde_json::Value,
}

/// Throughput and timing summary from the most recent inference turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InferenceStats {
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub tokens_per_second: Option<f64>,
    pub time_to_first_token_ms: Option<f64>,
}

/// Named reusable assistant profile persisted in SQLite (`assistants` table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantProfile {
    pub id: AssistantId,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub default_provider_id: Option<ProviderId>,
    #[serde(default)]
    pub default_model_id: Option<ModelId>,
    #[serde(default)]
    pub params: SamplingParams,
    pub created_at: i64,
    pub updated_at: i64,
}

impl AssistantProfile {
    /// Validates assistant profile fields prior to persistence or backup import.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.id.as_str().trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "assistant id must not be empty".to_owned(),
            ));
        }
        let trimmed_name = self.name.trim();
        if trimmed_name.is_empty() {
            return Err(StorageError::InvalidConfig(
                "assistant name must not be empty".to_owned(),
            ));
        }
        if trimmed_name.chars().count() > 120 {
            return Err(StorageError::InvalidConfig(
                "assistant name must be 120 characters or fewer".to_owned(),
            ));
        }
        if self.default_model_id.is_some() && self.default_provider_id.is_none() {
            return Err(StorageError::InvalidConfig(
                "assistant default_model_id requires default_provider_id".to_owned(),
            ));
        }
        self.params.validate()?;
        Ok(())
    }
}

/// Curated starter assistant profiles seeded once on first launch when no assistants exist.
///
/// All presets leave `default_provider_id`/`default_model_id` unset so they inherit whatever
/// local Lemonade or remote model the user currently has selected, and remain fully editable
/// or deletable by the user.
#[must_use]
pub fn default_assistant_profiles(now: i64) -> Vec<AssistantProfile> {
    vec![
        AssistantProfile {
            id: AssistantId::new("preset-code-reviewer"),
            name: "Code Reviewer".to_owned(),
            description: "Reviews code for bugs, security issues, performance, and clarity."
                .to_owned(),
            system_prompt: "You are a senior software engineer conducting a focused code review. Prioritize correctness, edge cases, security/safety, and performance before style. Report findings clearly with concrete, minimal fixes and respond in the user's language.".to_owned(),
            default_provider_id: None,
            default_model_id: None,
            params: SamplingParams {
                temperature: Some(0.2),
                top_p: Some(0.9),
                ..SamplingParams::default()
            },
            created_at: now,
            updated_at: now,
        },
        AssistantProfile {
            id: AssistantId::new("preset-debugger"),
            name: "Debugger & Architect".to_owned(),
            description: "Diagnoses root causes step-by-step and weighs architectural trade-offs."
                .to_owned(),
            system_prompt: "You are a systems architect and systematic debugger. Separate verified facts from hypotheses, identify root causes before suggesting workarounds, explain trade-offs concisely, and respond in the user's language.".to_owned(),
            default_provider_id: None,
            default_model_id: None,
            params: SamplingParams {
                temperature: Some(0.25),
                top_p: Some(0.9),
                ..SamplingParams::default()
            },
            created_at: now,
            updated_at: now,
        },
        AssistantProfile {
            id: AssistantId::new("preset-technical-writer"),
            name: "Technical Writer".to_owned(),
            description: "Turns notes and code into clear docs, READMEs, and structured summaries."
                .to_owned(),
            system_prompt: "You are a precise technical writer. Produce clear, scannable documentation, summaries, and specs using clean headings, tables, and concrete examples without filler. Match the user's language.".to_owned(),
            default_provider_id: None,
            default_model_id: None,
            params: SamplingParams {
                temperature: Some(0.4),
                top_p: Some(0.9),
                ..SamplingParams::default()
            },
            created_at: now,
            updated_at: now,
        },
        AssistantProfile {
            id: AssistantId::new("preset-translator"),
            name: "Translator & Editor".to_owned(),
            description: "Natural translation and copy-editing while preserving intent and terms."
                .to_owned(),
            system_prompt: "You are a skilled translator and editor. Translate or refine text so it reads naturally while preserving exact meaning, technical terminology, code snippets, and formatting. Avoid unnecessary commentary unless requested.".to_owned(),
            default_provider_id: None,
            default_model_id: None,
            params: SamplingParams {
                temperature: Some(0.3),
                top_p: Some(0.9),
                ..SamplingParams::default()
            },
            created_at: now,
            updated_at: now,
        },
        AssistantProfile {
            id: AssistantId::new("preset-brainstorm"),
            name: "Brainstorm Partner".to_owned(),
            description: "Explores distinct product ideas, creative angles, and alternatives."
                .to_owned(),
            system_prompt: "You are a sharp brainstorming partner. Offer distinct, concrete options with brief pros and cons instead of generic lists, challenge weak assumptions constructively, and respond in the user's language.".to_owned(),
            default_provider_id: None,
            default_model_id: None,
            params: SamplingParams {
                temperature: Some(0.8),
                top_p: Some(0.95),
                ..SamplingParams::default()
            },
            created_at: now,
            updated_at: now,
        },
    ]
}

/// Supported conversation export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Human-readable active-branch Markdown transcript.
    Markdown,
    /// Lossless versioned Kestrel JSON bundle (full branched message tree, zero secrets).
    Json,
}

impl ExportFormat {
    /// Canonical lowercase file extension without a leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Json => "json",
        }
    }
}

/// Current JSON backup/export bundle schema version supported by this build.
pub const CURRENT_BACKUP_SCHEMA_VERSION: u32 = 1;

/// Lossless serialized conversation with its full message tree (all branches).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedConversation {
    pub conversation: ConversationRecord,
    pub messages: Vec<Message>,
}

/// Versioned, zero-secret Kestrel backup/export JSON payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KestrelBackupV1 {
    pub schema_version: u32,
    pub exported_at: i64,
    #[serde(default)]
    pub assistants: Vec<AssistantProfile>,
    #[serde(default)]
    pub conversations: Vec<ExportedConversation>,
}

/// Summary of entities restored by an atomic backup import operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSummary {
    pub assistants_imported: usize,
    pub conversations_imported: usize,
    pub messages_imported: usize,
    pub remapped_ids: usize,
}

/// Stable identifier for a persisted workspace project (`projects` table).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(String);

impl ProjectId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(ulid::Ulid::new().to_string())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier for a shared project file (`project_files` table).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectFileId(String);

impl ProjectFileId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(ulid::Ulid::new().to_string())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectFileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier for a persisted background task (`background_jobs` table).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BackgroundJobId(String);

impl BackgroundJobId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(ulid::Ulid::new().to_string())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BackgroundJobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Independent workspace project with goal, custom instructions, shared files, and scoped sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub name: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub root_dir: Option<String>,
    #[serde(default)]
    pub default_provider_id: Option<ProviderId>,
    #[serde(default)]
    pub default_model_id: Option<ModelId>,
    #[serde(default)]
    pub archived: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ProjectRecord {
    /// Validates project fields prior to persistence.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.id.as_str().trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "project id must not be empty".to_owned(),
            ));
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 120 {
            return Err(StorageError::InvalidConfig(
                "project name must be between 1 and 120 characters".to_owned(),
            ));
        }
        if let Some(ref root) = self.root_dir
            && root.contains('\0')
        {
            return Err(StorageError::InvalidConfig(
                "project root_dir must not contain NUL bytes".to_owned(),
            ));
        }
        if self.default_model_id.is_some() && self.default_provider_id.is_none() {
            return Err(StorageError::InvalidConfig(
                "project default_model_id requires default_provider_id".to_owned(),
            ));
        }
        Ok(())
    }

    /// Formats the project's goal and custom instructions into an effective system prompt section.
    #[must_use]
    pub fn effective_system_prompt(&self) -> String {
        let mut parts = Vec::new();
        let goal = self.goal.trim();
        if !goal.is_empty() {
            parts.push(format!("Project Goal ({}): {goal}", self.name.trim()));
        }
        let instructions = self.instructions.trim();
        if !instructions.is_empty() {
            parts.push(instructions.to_owned());
        }
        parts.join("\n\n")
    }
}

/// Content-addressed file shared across all sessions of a [`ProjectRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFileRecord {
    pub id: ProjectFileId,
    pub project_id: ProjectId,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub rel_path: String,
    pub created_at: i64,
}

/// Ranked FTS5 document chunk returned for lexical RAG within a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectChunkHit {
    pub file_id: ProjectFileId,
    pub filename: String,
    pub chunk_index: u32,
    pub sha256: String,
    pub content: String,
}

/// Execution lifecycle state for a persisted [`BackgroundJobRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundJobStatus {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed,
}

impl BackgroundJobStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

impl FromStr for BackgroundJobStatus {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            other => Err(StorageError::Database(format!(
                "unknown background job status '{other}'"
            ))),
        }
    }
}

/// Persisted background task record with progress and structured checkpoint payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackgroundJobRecord {
    pub id: BackgroundJobId,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub conversation_id: Option<ConversationId>,
    pub kind: String,
    pub title: String,
    pub status: BackgroundJobStatus,
    pub progress: f32,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub checkpoint_json: serde_json::Value,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub completed_at: Option<i64>,
}

/// Scope isolating global user skills from project-local skills.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "project_id", rename_all = "snake_case")]
pub enum SkillScope {
    Global,
    Project(ProjectId),
}

impl SkillScope {
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Global => "Global".to_owned(),
            Self::Project(_) => "Project".to_owned(),
        }
    }
}

/// Subdirectory category for auxiliary files packaged alongside `SKILL.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillReferenceCategory {
    References,
    Scripts,
    Assets,
}

impl SkillReferenceCategory {
    #[must_use]
    pub const fn dir_name(self) -> &'static str {
        match self {
            Self::References => "references",
            Self::Scripts => "scripts",
            Self::Assets => "assets",
        }
    }
}

/// Auxiliary file discovered inside a skill's `references/`, `scripts/`, or `assets/` folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillReferenceFile {
    /// Relative path inside the skill directory (forward-slash normalized, e.g. `references/style.md`).
    pub rel_path: String,
    pub category: SkillReferenceCategory,
    pub size_bytes: u64,
}

/// Discovered or user-created Agent Skill (`SKILL.md` + optional auxiliary files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRecord {
    /// Stable scope-qualified key (e.g. `global:rust-reviewer` or `project:<id>:rust-reviewer`).
    pub id: SkillId,
    /// Invocation handle used in `@slug` and filesystem folder name.
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub scope: SkillScope,
    /// Absolute path to the skill directory on disk (empty for purely in-memory test records).
    #[serde(default)]
    pub source_dir: String,
    /// Markdown instruction body from `SKILL.md` (frontmatter stripped).
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub references: Vec<SkillReferenceFile>,
    #[serde(default = "default_strict_true")]
    pub enabled: bool,
    pub updated_at: i64,
}

impl SkillRecord {
    /// Builds the deterministic scope-qualified [`SkillId`].
    #[must_use]
    pub fn scoped_id(scope: &SkillScope, slug: &str) -> SkillId {
        match scope {
            SkillScope::Global => SkillId::new(format!("global:{slug}")),
            SkillScope::Project(pid) => SkillId::new(format!("project:{pid}:{slug}")),
        }
    }
}

/// Request payload to create or update a skill's `SKILL.md` on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillWriteRequest {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub scope: SkillScope,
    pub tags: Vec<String>,
    pub body: String,
}

/// Reusable parameterized Prompt Template (`{{variable}}` / `{{variable|default}}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTemplateRecord {
    pub id: PromptTemplateId,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    pub body: String,
    /// Extracted template variable names in declaration order.
    #[serde(default)]
    pub variables: Vec<String>,
    /// Optional skill slug automatically invoked (`@slug`) when this template is applied.
    #[serde(default)]
    pub skill_slug: Option<String>,
    /// Optional assistant profile associated with this template.
    #[serde(default)]
    pub assistant_id: Option<AssistantId>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl PromptTemplateRecord {
    /// Validates required fields for a reusable prompt template.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.name.trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "prompt template name must not be empty".to_owned(),
            ));
        }
        if self.body.trim().is_empty() {
            return Err(StorageError::InvalidConfig(
                "prompt template body must not be empty".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Risk classification for tools registered in the unified `ToolRegistry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSafetyClass {
    /// Pure inspection (list files, read file, search, AST/LSP symbols, git status/diff/log).
    ReadOnly,
    /// Generates a reviewable diff in memory without mutating disk (`StagedEdit`).
    ProposeEdit,
    /// Writes or deletes files inside `project.root_dir` (requires explicit user approval).
    MutateWorkspace,
    /// Runs a bounded command/test process inside `project.root_dir` (requires explicit approval).
    ExecuteCommand,
    /// Creates a Git commit or mutates Git history (requires explicit approval).
    GitCommit,
    /// Accesses external network endpoints such as web search or page fetch (requires explicit approval).
    ExternalNetwork,
}

impl ToolSafetyClass {
    #[must_use]
    pub const fn requires_explicit_approval(self) -> bool {
        !matches!(self, Self::ReadOnly | Self::ProposeEdit)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ProposeEdit => "propose_edit",
            Self::MutateWorkspace => "mutate_workspace",
            Self::ExecuteCommand => "execute_command",
            Self::GitCommit => "git_commit",
            Self::ExternalNetwork => "external_network",
        }
    }
}

/// Review lifecycle state for a Coding Agent / Work Agent [`StagedEdit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagedEditStatus {
    Pending,
    Accepted,
    Applied,
    Rejected,
    Conflict,
    RolledBack,
}

impl StagedEditStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Applied => "applied",
            Self::Rejected => "rejected",
            Self::Conflict => "conflict",
            Self::RolledBack => "rolled_back",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Accepted => "Accepted",
            Self::Applied => "Applied",
            Self::Rejected => "Rejected",
            Self::Conflict => "Conflict",
            Self::RolledBack => "Rolled back",
        }
    }
}

/// Proposed file modification staged for user diff review (**Accept / Reject / Apply / Rollback**)
/// prior to touching disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedEdit {
    pub id: StagedEditId,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub conversation_id: Option<ConversationId>,
    /// Workspace-relative POSIX path inside `project.root_dir`.
    pub rel_path: String,
    #[serde(default)]
    pub description: String,
    /// SHA-256 of the file when staged (`None` if creating a brand-new file), checked on Apply.
    #[serde(default)]
    pub original_sha256: Option<String>,
    pub original_content: String,
    pub proposed_content: String,
    /// Unified diff rendered for native UI review.
    pub unified_diff: String,
    pub status: StagedEditStatus,
    pub created_at: i64,
    /// Optional artifact version ID recorded as a backup before applying to disk.
    #[serde(default)]
    pub backup_version_id: Option<String>,
    /// Optional format-aware structural diff summary (e.g. DOCX/XLSX/PPTX changes) instead of raw binary diff.
    #[serde(default)]
    pub structural_diff_summary: Option<String>,
}

/// Workspace context passed to native tool providers during tool listing and execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolExecutionContext {
    pub project_id: Option<ProjectId>,
    pub project_root: Option<std::path::PathBuf>,
    pub conversation_id: Option<ConversationId>,
}

/// Managed local inference engine lifecycle state surfaced transparently to the UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeLifecycleState {
    #[default]
    Starting,
    /// Kestrel spawned and supervises this local runtime child process.
    RunningManaged,
    /// Kestrel detected and adopted an already-running healthy local runtime without duplication.
    AdoptedExternal,
    Restarting,
    /// No local runtime binary was found in `<data_dir>/runtime/` or `PATH`.
    NotInstalled,
    Error,
}

impl RuntimeLifecycleState {
    #[must_use]
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::RunningManaged | Self::AdoptedExternal)
    }

    #[must_use]
    pub const fn friendly_label(self) -> &'static str {
        match self {
            Self::Starting => "Starting local AI engine…",
            Self::RunningManaged => "Local AI engine ready",
            Self::AdoptedExternal => "Local AI engine connected",
            Self::Restarting => "Restarting local AI engine…",
            Self::NotInstalled => "Local AI engine not found",
            Self::Error => "Local AI engine needs attention",
        }
    }
}

/// Snapshot of Kestrel's internally managed local inference runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedRuntimeStatus {
    pub state: RuntimeLifecycleState,
    pub endpoint_url: String,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub can_restart: bool,
}

/// Lightweight host hardware profile detected automatically at startup for backend selection
/// and starter-model sizing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostHardwareProfile {
    pub total_ram_gib: f32,
    #[serde(default)]
    pub gpu_name: Option<String>,
    #[serde(default)]
    pub vram_gib: Option<f32>,
    pub recommended_backend: String,
}

impl Default for HostHardwareProfile {
    fn default() -> Self {
        Self {
            total_ram_gib: 8.0,
            gpu_name: None,
            vram_gib: None,
            recommended_backend: "cpu".to_owned(),
        }
    }
}

/// Human-friendly starter model tier presented during First-Run Onboarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StarterModelTier {
    Fast,
    Balanced,
    Quality,
}

impl StarterModelTier {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Balanced => "Balanced",
            Self::Quality => "Quality",
        }
    }
}

/// Hardware-aware 1-click starter model recommendation for non-technical onboarding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StarterModelRecommendation {
    pub tier: StarterModelTier,
    pub model_id: ModelId,
    pub display_name: String,
    pub size_label: String,
    pub min_ram_gib: f32,
    pub summary: String,
    pub fits_hardware: bool,
    pub recommended: bool,
}
