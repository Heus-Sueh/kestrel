//! Pure UI view state and race-free core event folding.

use std::collections::{BTreeMap, HashMap};

use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, ConversationSummary, InferenceStats,
    LoadOptions, LoadedModelInfo, Message, MessageId, MessageStatus, ModelCapabilities, ModelId,
    ModelInfo, ModelListFilter, ModelLoadState, ProviderConfig, ProviderId, ProviderKind,
    ProviderStatus, SamplingParams, ThemePreference, TokenUsage,
};
use kestrel_core::events::{AppCommand, ControlEvent, StreamDelta};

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
}

/// Top-level workspace destinations available in the shell sidebar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ActiveView {
    #[default]
    Home,
    Providers,
    Settings(SettingsTab),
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderUiState {
    pub config: ProviderConfig,
    pub draft_base_url: String,
    pub draft_api_prefix: String,
    pub validation_error: Option<String>,
    pub health: ProviderHealthState,
    pub probing: bool,
    pub models: Vec<ModelInfo>,
    pub model_load_states: BTreeMap<ModelId, ModelLoadState>,
    pub unloading_all: bool,
}

impl ProviderUiState {
    /// Initializes UI state from a persisted [`ProviderConfig`].
    #[must_use]
    pub fn from_config(config: ProviderConfig) -> Self {
        let draft_base_url = config.base_url.clone();
        let draft_api_prefix = config.api_prefix.clone();
        Self {
            config,
            draft_base_url,
            draft_api_prefix,
            validation_error: None,
            health: ProviderHealthState::NotProbed,
            probing: false,
            models: Vec::new(),
            model_load_states: BTreeMap::new(),
            unloading_all: false,
        }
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
        if self.probing {
            return "Probing…".to_owned();
        }
        match &self.health {
            ProviderHealthState::NotProbed => "Not probed yet".to_owned(),
            ProviderHealthState::Connected(status) => {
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
            return format!("{name}: Probing…");
        }
        match &self.health {
            ProviderHealthState::NotProbed => format!("{name}: Not probed"),
            ProviderHealthState::Connected(_) => {
                format!("{name}: Connected ({} loaded)", self.loaded_count())
            }
            ProviderHealthState::Error {
                unreachable_hint, ..
            } => {
                if unreachable_hint.is_some() {
                    format!("{name}: Offline")
                } else {
                    format!("{name}: Error")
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

/// UI cache for the currently open conversation thread and composer controls.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveConversationState {
    pub conversation: Option<ConversationRecord>,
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
    pub jump_to_bottom_visible: bool,
    pub last_turn_tokens: Option<u32>,
    pub known_context_length: Option<u32>,
    pub focus_composer_requested: bool,
}

impl Default for ActiveConversationState {
    fn default() -> Self {
        Self {
            conversation: None,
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
            jump_to_bottom_visible: false,
            last_turn_tokens: None,
            known_context_length: None,
            focus_composer_requested: false,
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
    pub unconfigured_base_url: String,
    pub unconfigured_api_prefix: String,
    pub unconfigured_validation_error: Option<String>,
    pub selected_model: Option<(ProviderId, ModelId)>,
    pub prompt_draft: String,
    pub quick_stream: QuickStreamState,
    pub streaming_conversations: HashMap<ConversationId, MessageId>,
    pub sidebar_renaming: Option<(ConversationId, String)>,
    pub inference_system_prompt_draft: String,
    pub inference_temperature_draft: String,
    pub inference_top_p_draft: String,
    pub inference_max_tokens_draft: String,
    pub inference_validation_error: Option<String>,
    pending_stream_deltas: HashMap<(ConversationId, MessageId), (String, String)>,
    last_viewport_size: Option<[f32; 2]>,
    pending_window_size: Option<[f32; 2]>,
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
            unconfigured_base_url: DEFAULT_LEMONADE_BASE_URL.to_owned(),
            unconfigured_api_prefix: DEFAULT_LEMONADE_API_PREFIX.to_owned(),
            unconfigured_validation_error: None,
            selected_model: None,
            prompt_draft: String::new(),
            quick_stream: QuickStreamState::default(),
            streaming_conversations: HashMap::new(),
            sidebar_renaming: None,
            inference_system_prompt_draft: String::new(),
            inference_temperature_draft: String::new(),
            inference_top_p_draft: String::new(),
            inference_max_tokens_draft: String::new(),
            inference_validation_error: None,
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
                self.settings = settings;
                self.conversations = conversations;
                self.apply_initial_providers(providers);
                self.initial_state_loaded = true;
            }
            ControlEvent::SettingsUpdated(settings) => {
                self.sync_inference_drafts_from_settings(&settings);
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

                if !self.is_streaming()
                    && !self.active_conversation_streaming()
                    && let Some((selected_pid, selected_mid)) = &self.selected_model
                    && selected_pid == &provider_id
                    && let Some(provider) = self.providers.get(selected_pid)
                    && !provider.models.iter().any(|m| &m.id == selected_mid)
                {
                    self.selected_model = None;
                }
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
                let entry = self.ensure_provider_entry(&provider_id);
                entry.apply_model_load_state(model_id, state);
                if let Some(msg) = err_msg {
                    self.error_banner = Some(msg);
                }
            }
            ControlEvent::ProviderConfigSaved(config) => {
                let id = config.id.clone();
                if let Some(existing) = self.providers.get_mut(&id) {
                    existing.config = config.clone();
                    existing.draft_base_url = config.base_url;
                    existing.draft_api_prefix = config.api_prefix;
                    existing.validation_error = None;
                } else {
                    self.providers
                        .insert(id.clone(), ProviderUiState::from_config(config));
                }
                if self.active_provider_id.is_none() {
                    self.active_provider_id = Some(id);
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

                let is_persisted_conversation = self
                    .active_chat
                    .conversation
                    .as_ref()
                    .is_some_and(|c| c.id == conversation_id)
                    || self.conversations.iter().any(|c| c.id == conversation_id);

                if self
                    .quick_stream
                    .matches_stream(&conversation_id, &message_id)
                {
                    self.quick_stream.message_id = Some(message_id);
                    self.quick_stream.provider_id = Some(provider_id);
                    self.quick_stream.model_id = Some(model_id);
                    self.quick_stream.status = QuickStreamStatus::Streaming;
                } else if self.active_chat.conversation.is_none() && !is_persisted_conversation {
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
                    active.provider_id.clone_from(&summary.provider_id);
                    active.model_id.clone_from(&summary.model_id);
                    active
                        .active_leaf_message_id
                        .clone_from(&summary.active_leaf_message_id);
                    active.updated_at = summary.updated_at;
                }
                self.conversations = conversations;
            }
            ControlEvent::ConversationLoaded {
                conversation,
                messages,
            } => {
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation.id);
                let prev_conv = self.active_chat.conversation.as_ref();
                let same_conv = prev_conv.is_some_and(|c| c.id == conversation.id);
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
                    self.active_chat.sticky_scroll = true;
                    self.active_chat.jump_to_bottom_visible = false;
                }
                self.active_chat.refresh_last_turn_tokens();
            }
            ControlEvent::ConversationDeleted { conversation_id } => {
                self.streaming_conversations.remove(&conversation_id);
                self.pending_stream_deltas
                    .retain(|(cid, _), _| cid != &conversation_id);
                self.conversations.retain(|c| c.id != conversation_id);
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
            ControlEvent::ModelPullProgress { .. }
            | ControlEvent::ModelPullCompleted { .. }
            | ControlEvent::ModelPullCancelled { .. }
            | ControlEvent::ModelPullFailed { .. }
            | ControlEvent::DownloadsListed { .. }
            | ControlEvent::ModelDeleted { .. }
            | ControlEvent::ModelOptionsLoaded { .. }
            | ControlEvent::ModelOptionsSaved { .. }
            | ControlEvent::SystemInfoUpdated { .. }
            | ControlEvent::SystemStatsUpdated { .. } => {}
            ControlEvent::ErrorBanner(message) => {
                if let Some(provider) = self.active_provider_mut() {
                    provider.probing = false;
                }
                self.error_banner = Some(message);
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

    /// Validates draft endpoint fields, preserves existing `ProviderConfig` metadata,
    /// and emits [`AppCommand::UpdateProviderConfig`].
    #[must_use]
    pub fn save_active_provider_config(&mut self) -> Option<AppCommand> {
        if let Some(provider) = self.active_provider_mut() {
            match validate_and_normalize_provider_fields(
                &provider.draft_base_url,
                &provider.draft_api_prefix,
            ) {
                Ok((base_url, api_prefix)) => {
                    provider.validation_error = None;
                    provider.draft_base_url = base_url.clone();
                    provider.draft_api_prefix = api_prefix.clone();
                    let mut next = provider.config.clone();
                    next.base_url = base_url;
                    next.api_prefix = api_prefix;
                    if next.enabled {
                        provider.probing = true;
                    }
                    Some(AppCommand::UpdateProviderConfig(next))
                }
                Err(reason) => {
                    provider.validation_error = Some(reason);
                    None
                }
            }
        } else {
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

    /// Selects a target model for quick inference without triggering an implicit load.
    pub fn select_model(&mut self, provider_id: ProviderId, model_id: ModelId) {
        self.selected_model = Some((provider_id, model_id));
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

    /// Resolves known capabilities for `(provider_id, model_id)` from cached provider model entries.
    #[must_use]
    pub fn resolved_model_capabilities(
        &self,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> ModelCapabilities {
        self.providers
            .get(provider_id)
            .and_then(|p| p.models.iter().find(|m| &m.id == model_id))
            .map(|m| m.capabilities)
            .unwrap_or_default()
    }

    /// Starts a fresh chat view, clears active thread selection, and requests composer focus.
    pub fn begin_new_chat(&mut self, commands: &mut Vec<AppCommand>) {
        self.active_view = ActiveView::Home;
        self.active_chat = ActiveConversationState {
            system_prompt_draft: self.settings.default_system_prompt.clone(),
            focus_composer_requested: true,
            ..Default::default()
        };
        if let Some((pid, mid)) = &self.selected_model {
            let caps = self.resolved_model_capabilities(pid, mid);
            self.active_chat.known_context_length = caps.context_length;
        }
        let (provider_id, model_id) = match &self.selected_model {
            Some((pid, mid)) => (Some(pid.clone()), Some(mid.clone())),
            None => (None, None),
        };
        commands.push(AppCommand::CreateConversation {
            provider_id,
            model_id,
        });
    }

    /// Opens an existing conversation thread from the sidebar.
    pub fn select_conversation(
        &mut self,
        conversation_id: ConversationId,
        commands: &mut Vec<AppCommand>,
    ) {
        self.active_view = ActiveView::Home;
        commands.push(AppCommand::LoadConversation { conversation_id });
    }

    /// Submits the active chat composer using the selected model (lazy load on send).
    pub fn submit_composer(&mut self, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() {
            return;
        }
        let Some((provider_id, model_id)) = self.selected_model.clone() else {
            return;
        };
        let content = self.active_chat.composer_text.trim().to_owned();
        if content.is_empty() {
            return;
        }
        let conversation_id = self.active_chat.conversation.as_ref().map(|c| c.id.clone());
        self.active_chat.composer_text.clear();
        self.active_chat.sticky_scroll = true;
        self.active_chat.jump_to_bottom_visible = false;
        commands.push(AppCommand::SendMessage {
            conversation_id,
            provider_id,
            model_id,
            content,
        });
    }

    /// Commits an active inline message edit (`EditMessage`).
    pub fn submit_message_edit(&mut self, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() {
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

    /// Dispatches [`AppCommand::RegenerateMessage`] for an assistant message in the active thread.
    pub fn request_regenerate(&mut self, message_id: MessageId, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() {
            return;
        }
        let Some(conversation_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone())
        else {
            return;
        };
        self.active_chat.sticky_scroll = true;
        self.active_chat.jump_to_bottom_visible = false;
        commands.push(AppCommand::RegenerateMessage {
            conversation_id,
            message_id,
        });
    }

    /// Dispatches capability-gated [`AppCommand::ContinueMessage`] for a stopped assistant message.
    pub fn request_continue(&mut self, message_id: MessageId, commands: &mut Vec<AppCommand>) {
        if self.active_conversation_streaming() {
            return;
        }
        let Some(conversation_id) = self.active_chat.conversation.as_ref().map(|c| c.id.clone())
        else {
            return;
        };
        self.active_chat.sticky_scroll = true;
        self.active_chat.jump_to_bottom_visible = false;
        commands.push(AppCommand::ContinueMessage {
            conversation_id,
            message_id,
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
