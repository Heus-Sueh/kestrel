use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::chat_service::{
    CheckpointPolicy, DEFAULT_CHECKPOINT_BYTES, DEFAULT_CHECKPOINT_INTERVAL,
    DEFAULT_CONVERSATION_TITLE, MAX_AUTO_TITLE_CHARS, auto_title_from_prompt, build_chat_messages,
    resolve_model_capabilities, resolve_sampling_params,
};
use kestrel_core::domain::{
    AppSettings, CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, ConversationId,
    ConversationRecord, ConversationSummary, FinishReason, InferenceStats, Message,
    MessageFinalize, MessageId, MessageRole, MessageStatus, ModelCapabilities,
    ModelCapabilityOverrides, ModelId, ModelInfo, ModelListFilter, ModelUserSettings,
    ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus, SamplingParams,
    SearchHit, SecretRef, SystemInfo, SystemStats,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, HardwareTelemetry, ProviderFactory,
};
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct CountingRepaint(AtomicUsize);

impl RepaintSignal for CountingRepaint {
    fn request_repaint(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct InMemoryChatRepo {
    conversations: Mutex<BTreeMap<ConversationId, ConversationRecord>>,
    messages: Mutex<BTreeMap<MessageId, Message>>,
    checkpoints: Mutex<Vec<(MessageId, String, Option<String>)>>,
}

impl InMemoryChatRepo {
    fn checkpoints_for(&self, id: &MessageId) -> Vec<(String, Option<String>)> {
        self.checkpoints
            .lock()
            .unwrap()
            .iter()
            .filter(|(mid, _, _)| mid == id)
            .map(|(_, c, r)| (c.clone(), r.clone()))
            .collect()
    }

    fn all_messages(&self, conv_id: &ConversationId) -> Vec<Message> {
        self.messages
            .lock()
            .unwrap()
            .values()
            .filter(|m| &m.conversation_id == conv_id)
            .cloned()
            .collect()
    }
}

impl ConversationRepository for InMemoryChatRepo {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.conversations
            .lock()
            .unwrap()
            .insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }

    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let found = self
            .conversations
            .lock()
            .unwrap()
            .get(conversation_id)
            .cloned();
        Box::pin(async move { Ok(found) })
    }

    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut guard = self.conversations.lock().unwrap();
        let Some(existing) = guard.get_mut(&conv.id) else {
            return Box::pin(async { Err(StorageError::NotFound("conversation".into())) });
        };
        let leaf = existing.active_leaf_message_id.clone();
        *existing = ConversationRecord {
            active_leaf_message_id: leaf,
            ..conv
        };
        Box::pin(async { Ok(()) })
    }

    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let removed = self.conversations.lock().unwrap().remove(conversation_id);
        self.messages
            .lock()
            .unwrap()
            .retain(|_, m| &m.conversation_id != conversation_id);
        Box::pin(async move {
            removed
                .map(|_| ())
                .ok_or_else(|| StorageError::NotFound("conversation".into()))
        })
    }

    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        let mut out: Vec<ConversationSummary> = self
            .conversations
            .lock()
            .unwrap()
            .values()
            .map(|c| ConversationSummary {
                id: c.id.clone(),
                title: c.title.clone(),
                project_id: c.project_id.clone(),
                provider_id: c.provider_id.clone(),
                model_id: c.model_id.clone(),
                active_leaf_message_id: c.active_leaf_message_id.clone(),
                archived: c.archived,
                created_at: c.created_at,
                updated_at: c.updated_at,
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Box::pin(async move { Ok(out) })
    }

    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        let conv_id = msg.conversation_id.clone();
        let msg_id = msg.id.clone();
        let created_at = msg.created_at;
        self.messages.lock().unwrap().insert(msg_id.clone(), msg);
        if let Some(conv) = self.conversations.lock().unwrap().get_mut(&conv_id) {
            conv.active_leaf_message_id = Some(msg_id);
            if conv.updated_at < created_at {
                conv.updated_at = created_at;
            }
        }
        Box::pin(async { Ok(()) })
    }

    fn checkpoint_message<'a>(
        &'a self,
        message_id: &'a MessageId,
        content: &'a str,
        reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let mut msgs = self.messages.lock().unwrap();
        let res = match msgs.get_mut(message_id) {
            None => Err(StorageError::NotFound("message".into())),
            Some(msg) if msg.status != MessageStatus::Streaming => {
                Err(StorageError::Database("not streaming".into()))
            }
            Some(msg) => {
                msg.content = content.to_owned();
                msg.reasoning = reasoning.map(str::to_owned);
                self.checkpoints.lock().unwrap().push((
                    message_id.clone(),
                    content.to_owned(),
                    reasoning.map(str::to_owned),
                ));
                Ok(())
            }
        };
        Box::pin(async move { res })
    }

    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut msgs = self.messages.lock().unwrap();
        let res = match msgs.get_mut(&update.message_id) {
            None => Err(StorageError::NotFound("message".into())),
            Some(msg) => {
                msg.content = update.content;
                msg.reasoning = update.reasoning;
                msg.status = update.status;
                msg.error_code = update.error_code;
                msg.error_message = update.error_message;
                msg.usage = update.usage;
                msg.metadata = update.metadata;
                msg.completed_at = Some(update.completed_at);
                if let Some(conv) = self
                    .conversations
                    .lock()
                    .unwrap()
                    .get_mut(&update.conversation_id)
                    && conv.updated_at < update.completed_at
                {
                    conv.updated_at = update.completed_at;
                }
                Ok(())
            }
        };
        Box::pin(async move { res })
    }

    fn reopen_stopped_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        let mut msgs = self.messages.lock().unwrap();
        let res = match msgs.get_mut(message_id) {
            None => Err(StorageError::NotFound("message".into())),
            Some(msg)
                if &msg.conversation_id != conversation_id
                    || msg.role != MessageRole::Assistant
                    || msg.status != MessageStatus::Stopped =>
            {
                Err(StorageError::Database("cannot reopen".into()))
            }
            Some(msg) => {
                msg.status = MessageStatus::Streaming;
                msg.error_code = None;
                msg.error_message = None;
                msg.completed_at = None;
                if let Some(conv) = self.conversations.lock().unwrap().get_mut(conversation_id) {
                    conv.active_leaf_message_id = Some(message_id.clone());
                }
                Ok(msg.clone())
            }
        };
        Box::pin(async move { res })
    }

    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let conv = self
            .conversations
            .lock()
            .unwrap()
            .get(conversation_id)
            .cloned();
        let msgs = self.messages.lock().unwrap();
        let res = match conv {
            None => Err(StorageError::NotFound("conversation".into())),
            Some(c) => {
                let mut branch = Vec::new();
                let mut cursor = c.active_leaf_message_id;
                while let Some(id) = cursor {
                    let Some(m) = msgs.get(&id) else { break };
                    branch.push(m.clone());
                    cursor = m.parent_id.clone();
                }
                branch.reverse();
                Ok(branch)
            }
        };
        Box::pin(async move { res })
    }

    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let msgs = self.messages.lock().unwrap();
        let res = match msgs.get(message_id) {
            Some(m) if &m.conversation_id == conversation_id => {
                let mut branch = Vec::new();
                let mut cursor = Some(message_id.clone());
                while let Some(id) = cursor {
                    let Some(node) = msgs.get(&id) else { break };
                    branch.push(node.clone());
                    cursor = node.parent_id.clone();
                }
                branch.reverse();
                Ok(branch)
            }
            _ => Err(StorageError::NotFound("message".into())),
        };
        Box::pin(async move { res })
    }

    fn delete_message_subtree<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        let mut msgs = self.messages.lock().unwrap();
        let Some(target) = msgs.get(message_id).cloned() else {
            return Box::pin(async { Err(StorageError::NotFound("message".into())) });
        };
        let mut to_delete = vec![message_id.clone()];
        let mut idx = 0;
        while idx < to_delete.len() {
            let parent = to_delete[idx].clone();
            idx += 1;
            for m in msgs.values() {
                if &m.conversation_id == conversation_id && m.parent_id.as_ref() == Some(&parent) {
                    to_delete.push(m.id.clone());
                }
            }
        }
        for id in &to_delete {
            msgs.remove(id);
        }
        let next_leaf = target.parent_id;
        if let Some(conv) = self.conversations.lock().unwrap().get_mut(conversation_id) {
            conv.active_leaf_message_id = next_leaf.clone();
        }
        Box::pin(async move { Ok(next_leaf) })
    }

    fn search_fts<'a>(
        &'a self,
        _query: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct InMemorySettings(Mutex<AppSettings>);

impl InMemorySettings {
    fn new(settings: AppSettings) -> Self {
        Self(Mutex::new(settings))
    }
}

impl SettingsStore for InMemorySettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }

    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        *self.0.lock().unwrap() = settings.clone();
        Box::pin(async { Ok(()) })
    }

    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let d = AppSettings::default();
        *self.0.lock().unwrap() = d.clone();
        Box::pin(async move { Ok(d) })
    }
}

#[derive(Default)]
struct InMemoryProviders(Mutex<Vec<ProviderConfig>>);

impl ProviderRepository for InMemoryProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }

    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        g.retain(|p| p.id != provider.id);
        g.push(provider);
        Box::pin(async { Ok(()) })
    }

    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|p| &p.id != provider_id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct InMemoryModelSettings(Mutex<HashMap<(ProviderId, ModelId), ModelUserSettings>>);

impl ModelSettingsRepository for InMemoryModelSettings {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        let found = self
            .0
            .lock()
            .unwrap()
            .get(&(provider_id.clone(), model_id.clone()))
            .cloned();
        Box::pin(async move { Ok(found) })
    }

    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0.lock().unwrap().insert(
            (settings.provider_id.clone(), settings.model_id.clone()),
            settings,
        );
        Box::pin(async { Ok(()) })
    }
}

struct NoopSecrets;

impl SecretStore for NoopSecrets {
    fn resolve<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn store_keyring<'a>(
        &'a self,
        _key: &'a str,
        _secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_keyring<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn set_session_secret<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn clear_session_secret<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

enum ScriptedTurn {
    Events(Vec<Result<ChatStreamEvent, ProviderError>>),
    Channel(mpsc::Receiver<Result<ChatStreamEvent, ProviderError>>),
}

struct ScriptedProvider {
    id: ProviderId,
    models: Mutex<Vec<ModelInfo>>,
    turns: Mutex<VecDeque<ScriptedTurn>>,
    recorded_requests: Mutex<Vec<ChatRequest>>,
    stream_started: Arc<Notify>,
}

impl ScriptedProvider {
    fn new(id: &str, models: Vec<ModelInfo>) -> Self {
        Self {
            id: ProviderId::new(id),
            models: Mutex::new(models),
            turns: Mutex::new(VecDeque::new()),
            recorded_requests: Mutex::new(Vec::new()),
            stream_started: Arc::new(Notify::new()),
        }
    }

    fn push_events(&self, events: Vec<Result<ChatStreamEvent, ProviderError>>) {
        self.turns
            .lock()
            .unwrap()
            .push_back(ScriptedTurn::Events(events));
    }

    fn push_channel(&self, rx: mpsc::Receiver<Result<ChatStreamEvent, ProviderError>>) {
        self.turns
            .lock()
            .unwrap()
            .push_back(ScriptedTurn::Channel(rx));
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.recorded_requests.lock().unwrap().clone()
    }
}

impl AiProvider for ScriptedProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }

    fn display_name(&self) -> &str {
        "Scripted Lemonade"
    }

    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_hardware_telemetry: true,
            ..Default::default()
        }
    }

    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> {
        Some(self)
    }

    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: Some("2026.42.1".into()),
                loaded_models: Vec::new(),
                max_loaded_models: Some(1),
            })
        })
    }

    fn list_models(
        &self,
        _filter: ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        let models = self.models.lock().unwrap().clone();
        Box::pin(async move { Ok(models) })
    }

    fn chat_stream(
        &self,
        request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        self.recorded_requests.lock().unwrap().push(request);
        let turn = self.turns.lock().unwrap().pop_front();
        self.stream_started.notify_waiters();
        Box::pin(async move {
            match turn {
                Some(ScriptedTurn::Events(events)) => {
                    Ok(Box::pin(stream::iter(events)) as ChatEventStream)
                }
                Some(ScriptedTurn::Channel(rx)) => {
                    let s = stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|item| (item, rx))
                    });
                    Ok(Box::pin(s) as ChatEventStream)
                }
                None => Err(ProviderError::ProtocolError {
                    status: None,
                    message: "no scripted turn".into(),
                }),
            }
        })
    }
}

impl HardwareTelemetry for ScriptedProvider {
    fn system_info(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemInfo, ProviderError>> {
        Box::pin(async { Ok(SystemInfo::default()) })
    }

    fn system_stats(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemStats, ProviderError>> {
        Box::pin(async { Ok(SystemStats::default()) })
    }

    fn last_inference_stats(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<InferenceStats>, ProviderError>> {
        Box::pin(async {
            Ok(Some(InferenceStats {
                prompt_tokens: Some(15),
                completion_tokens: Some(30),
                tokens_per_second: Some(55.0),
                time_to_first_token_ms: Some(120.0),
            }))
        })
    }
}

struct SingleProviderFactory(Arc<dyn AiProvider>);

impl ProviderFactory for SingleProviderFactory {
    fn build(
        &self,
        _config: &ProviderConfig,
        _secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::clone(&self.0))
    }
}

fn lemonade_config() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade".into(),
        base_url: "http://127.0.0.1:13305".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn sample_model(id: &str, caps: ModelCapabilities) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: id.to_owned(),
        recipe: None,
        backend: None,
        size_bytes: None,
        downloaded: true,
        loaded: true,
        labels: vec!["chat".into()],
        capabilities: caps,
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> Vec<ControlEvent>
where
    F: FnMut(&ControlEvent) -> bool,
{
    let mut events = Vec::new();
    for _ in 0..64 {
        let evt = tokio::time::timeout(Duration::from_secs(3), handle.recv_control())
            .await
            .expect("timed out waiting for control event")
            .expect("control channel closed");
        let matched = pred(&evt);
        events.push(evt);
        if matched {
            return events;
        }
    }
    panic!("predicate not satisfied within 64 control events: {events:?}");
}

#[test]
fn sampling_precedence_and_capability_filtering() {
    let app_default = SamplingParams {
        temperature: Some(0.9),
        top_p: Some(0.95),
        max_tokens: Some(2048),
        top_k: Some(64),
        min_p: Some(0.05),
        repeat_penalty: Some(1.15),
        frequency_penalty: Some(0.1),
        presence_penalty: Some(0.2),
        stop: vec!["END_APP".into()],
    };
    let per_model = SamplingParams {
        temperature: Some(0.7),
        max_tokens: Some(1024),
        ..Default::default()
    };
    let assistant = SamplingParams {
        temperature: Some(0.5),
        top_p: Some(0.85),
        ..Default::default()
    };
    let conversation = SamplingParams {
        temperature: Some(0.2),
        stop: vec!["STOP_CONV".into()],
        ..Default::default()
    };

    let supported_caps = ModelCapabilities {
        supports_extended_samplers: CapabilitySupport::Supported,
        ..Default::default()
    };
    let resolved_ext = resolve_sampling_params(
        &conversation,
        Some(&assistant),
        Some(&per_model),
        &app_default,
        supported_caps,
    );
    assert_eq!(resolved_ext.temperature, Some(0.2));
    assert_eq!(resolved_ext.top_p, Some(0.85));
    assert_eq!(resolved_ext.max_tokens, Some(1024));
    assert_eq!(resolved_ext.top_k, Some(64));
    assert_eq!(resolved_ext.min_p, Some(0.05));
    assert_eq!(resolved_ext.repeat_penalty, Some(1.15));
    assert_eq!(resolved_ext.frequency_penalty, Some(0.1));
    assert_eq!(resolved_ext.presence_penalty, Some(0.2));
    assert_eq!(resolved_ext.stop, vec!["STOP_CONV"]);

    // Unknown / Unsupported extended samplers must strip top_k, min_p, repeat_penalty.
    let unknown_caps = ModelCapabilities::default();
    let resolved_filtered = resolve_sampling_params(
        &conversation,
        Some(&assistant),
        Some(&per_model),
        &app_default,
        unknown_caps,
    );
    assert_eq!(resolved_filtered.temperature, Some(0.2));
    assert_eq!(resolved_filtered.top_p, Some(0.85));
    assert_eq!(resolved_filtered.max_tokens, Some(1024));
    assert_eq!(resolved_filtered.top_k, None);
    assert_eq!(resolved_filtered.min_p, None);
    assert_eq!(resolved_filtered.repeat_penalty, None);
    assert_eq!(resolved_filtered.frequency_penalty, Some(0.1));
    assert_eq!(resolved_filtered.presence_penalty, Some(0.2));

    let overridden = resolve_model_capabilities(
        ModelCapabilities::default(),
        Some(&ModelCapabilityOverrides {
            supports_assistant_prefill: Some(CapabilitySupport::Supported),
            supports_extended_samplers: Some(CapabilitySupport::Supported),
            ..Default::default()
        }),
        Some(16384),
    );
    assert_eq!(
        overridden.supports_assistant_prefill,
        CapabilitySupport::Supported
    );
    assert_eq!(
        overridden.supports_extended_samplers,
        CapabilitySupport::Supported
    );
    assert_eq!(overridden.context_length, Some(16384));

    let built = build_chat_messages("System rules", &[]);
    assert_eq!(
        built,
        vec![ChatMessage::text(MessageRole::System, "System rules")]
    );
}

#[tokio::test]
async fn auto_title_and_2kib_checkpoint_handle_multibyte_utf8_cleanly() {
    assert_eq!(
        auto_title_from_prompt("   \n\t  "),
        DEFAULT_CONVERSATION_TITLE
    );
    let long_utf8 = "  Olá\n\tmundo   com 🚀 emojis e acentuação muito longa para testar truncamento seguro em sessenta caracteres  ";
    let title = auto_title_from_prompt(long_utf8);
    assert!(title.chars().count() <= MAX_AUTO_TITLE_CHARS);
    assert!(!title.contains('\n'));
    assert!(!title.contains("  "));
    assert!(title.ends_with('…'));

    assert_eq!(DEFAULT_CHECKPOINT_INTERVAL, Duration::from_secs(2));
    assert_eq!(DEFAULT_CHECKPOINT_BYTES, 2048);

    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));
    // Stream 3 chunks of multi-byte UTF-8 ("é🚀" = 6 bytes * 200 = 1200 bytes each => crosses 2048 bytes on chunk 2).
    let chunk_utf8 = "é🚀".repeat(200);
    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta(chunk_utf8.clone())),
        Ok(ChatStreamEvent::ContentDelta(chunk_utf8.clone())),
        Ok(ChatStreamEvent::ContentDelta(chunk_utf8.clone())),
        Ok(ChatStreamEvent::Finished {
            finish_reason: FinishReason::Stop,
        }),
    ]);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: long_utf8.into(),
        })
        .unwrap();

    let events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let assistant_id = events
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationStarted { message_id, .. } => Some(message_id.clone()),
            _ => None,
        })
        .unwrap();

    let checkpoints = repo.checkpoints_for(&assistant_id);
    assert!(
        !checkpoints.is_empty(),
        "crossing 2 KiB of multi-byte UTF-8 must trigger checkpoint_message"
    );
    assert!(checkpoints[0].0.len() >= 2048);

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn send_message_creates_conversation_auto_titles_checkpoints_2s_and_2kib_and_commits_terminal()
 {
    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));

    let (tx, rx) = mpsc::channel(8);
    provider.push_channel(rx);
    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta("Turn 2 reply".into())),
        Ok(ChatStreamEvent::Finished {
            finish_reason: FinishReason::Stop,
        }),
    ]);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider.clone())))
    .with_checkpoint_policy(CheckpointPolicy {
        interval: Duration::from_millis(40),
        min_bytes: 2048,
    });

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Explain Rust ownership briefly".into(),
        })
        .unwrap();

    let started = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStarted { .. })
    })
    .await;
    let (conv_id, msg_id) = started
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationStarted {
                conversation_id,
                message_id,
                ..
            } => Some((conversation_id.clone(), message_id.clone())),
            _ => None,
        })
        .unwrap();

    // Send a small chunk, wait past checkpoint interval, send another small chunk -> time-based checkpoint fires.
    tx.send(Ok(ChatStreamEvent::ContentDelta("Hello ".into())))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    tx.send(Ok(ChatStreamEvent::ContentDelta("world!".into())))
        .await
        .unwrap();
    tx.send(Ok(ChatStreamEvent::Finished {
        finish_reason: FinishReason::Stop,
    }))
    .await
    .unwrap();
    drop(tx);

    let done_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let deltas = handle.drain_stream_deltas();
    let streamed: String = deltas
        .into_iter()
        .filter(|d| d.message_id == msg_id)
        .map(|d| d.content_append)
        .collect();
    assert_eq!(streamed, "Hello world!");
    assert!(
        done_events
            .iter()
            .any(|e| matches!(e, ControlEvent::MessageUpdated { message, .. } if message.status == MessageStatus::Completed && message.content == "Hello world!"))
    );
    assert!(
        !repo.checkpoints_for(&msg_id).is_empty(),
        "time-interval checkpoint should have fired"
    );

    let conv = repo.get_conversation(&conv_id).await.unwrap().unwrap();
    assert_eq!(conv.title, "Explain Rust ownership briefly");

    // Turn 2 must NOT overwrite the existing conversation title.
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id.clone()),
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Second turn prompt should not rename".into(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let conv_after_t2 = repo.get_conversation(&conv_id).await.unwrap().unwrap();
    assert_eq!(conv_after_t2.title, "Explain Rust ownership briefly");
    let branch = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch.len(), 4);

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn disconnect_mid_stream_preserves_prompt_checkpoint_and_emits_generation_failed() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));
    let big_partial = "x".repeat(2200);
    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta(big_partial.clone())),
        Err(ProviderError::Unreachable {
            endpoint: "http://127.0.0.1:13305/v1/chat/completions".into(),
            message: "connection reset".into(),
        }),
    ]);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider)));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Keep my prompt safe".into(),
        })
        .unwrap();

    let events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let (conv_id, msg_id) = events
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationFailed {
                conversation_id,
                message_id,
                ..
            } => Some((conversation_id.clone(), message_id.clone())),
            _ => None,
        })
        .unwrap();

    let deltas = handle.drain_stream_deltas();
    assert!(
        deltas
            .iter()
            .any(|d| d.message_id == msg_id && d.content_append == big_partial)
    );
    assert!(!repo.checkpoints_for(&msg_id).is_empty());

    let branch = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch.len(), 2);
    assert_eq!(branch[0].content, "Keep my prompt safe");
    assert_eq!(branch[1].status, MessageStatus::Error);
    assert_eq!(branch[1].content, big_partial);
    assert_eq!(branch[1].error_code.as_deref(), Some("unreachable"));

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn edit_user_edit_assistant_regenerate_and_mid_stream_failure_consistency() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));
    // Turn 1 succeeds.
    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta("Original answer".into())),
        Ok(ChatStreamEvent::Finished {
            finish_reason: FinishReason::Stop,
        }),
    ]);
    // User edit triggers re-generation that fails mid-stream.
    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta("Partial edited ".into())),
        Err(ProviderError::Timeout { elapsed_ms: 30_000 }),
    ]);
    // Regenerating original assistant reply also fails mid-stream.
    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta("Partial regen ".into())),
        Err(ProviderError::ContextLimitExceeded {
            details: "too many tokens".into(),
        }),
    ]);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // Turn 1
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Original prompt".into(),
        })
        .unwrap();
    let t1 = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let conv_id = t1
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationCompleted {
                conversation_id, ..
            } => Some(conversation_id.clone()),
            _ => None,
        })
        .unwrap();
    let branch_t1 = repo.list_active_branch(&conv_id).await.unwrap();
    let u1 = branch_t1[0].clone();
    let a1 = branch_t1[1].clone();

    // Edit assistant message -> creates sibling without calling provider.
    let req_count_before = provider.requests().len();
    handle
        .send_command(AppCommand::EditMessage {
            conversation_id: conv_id.clone(),
            message_id: a1.id.clone(),
            new_content: "Hand-edited assistant answer".into(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::MessagePersisted { message, .. } if message.content == "Hand-edited assistant answer")
    })
    .await;
    assert_eq!(provider.requests().len(), req_count_before);
    let branch_after_asst_edit = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch_after_asst_edit.len(), 2);
    assert_eq!(branch_after_asst_edit[1].parent_id, a1.parent_id);
    assert_ne!(branch_after_asst_edit[1].id, a1.id);

    // Edit user message -> creates user sibling under same parent_id (None), fails mid-stream cleanly.
    handle
        .send_command(AppCommand::EditMessage {
            conversation_id: conv_id.clone(),
            message_id: u1.id.clone(),
            new_content: "Edited user prompt".into(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let branch_after_user_edit = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch_after_user_edit.len(), 2);
    assert_eq!(branch_after_user_edit[0].content, "Edited user prompt");
    assert_eq!(branch_after_user_edit[0].parent_id, None);
    assert_eq!(branch_after_user_edit[1].status, MessageStatus::Error);
    assert_eq!(branch_after_user_edit[1].content, "Partial edited ");
    assert_eq!(
        branch_after_user_edit[1].error_code.as_deref(),
        Some("timeout")
    );

    // Original u1 and a1 remain intact in the tree.
    let all = repo.all_messages(&conv_id);
    assert!(
        all.iter()
            .any(|m| m.id == u1.id && m.content == "Original prompt")
    );
    assert!(
        all.iter()
            .any(|m| m.id == a1.id && m.content == "Original answer")
    );

    // Regenerate a1 -> creates sibling under a1.parent_id (u1), fails mid-stream cleanly.
    handle
        .send_command(AppCommand::RegenerateMessage {
            conversation_id: conv_id.clone(),
            message_id: a1.id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let branch_after_regen = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch_after_regen[0].id, u1.id);
    assert_eq!(branch_after_regen[1].parent_id, Some(u1.id.clone()));
    assert_eq!(branch_after_regen[1].status, MessageStatus::Error);
    assert_eq!(branch_after_regen[1].content, "Partial regen ");
    assert_eq!(
        branch_after_regen[1].error_code.as_deref(),
        Some("context_limit")
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn continue_message_is_strictly_capability_gated_and_appends_to_stopped_row() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let model_settings = Arc::new(InMemoryModelSettings::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));

    // Seed a stopped assistant turn directly in storage.
    let conv_id = ConversationId::new("conv-continue");
    repo.create_conversation(ConversationRecord {
        id: conv_id.clone(),
        title: "Continue Test".into(),
        project_id: None,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("gemma-4")),
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 10,
        updated_at: 10,
    })
    .await
    .unwrap();
    let u1 = Message {
        id: MessageId::new("u1"),
        conversation_id: conv_id.clone(),
        parent_id: None,
        role: MessageRole::User,
        content: "Write a poem".into(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 11,
        completed_at: Some(11),
    };
    let a1 = Message {
        id: MessageId::new("a1"),
        conversation_id: conv_id.clone(),
        parent_id: Some(u1.id.clone()),
        role: MessageRole::Assistant,
        content: "Roses are red, ".into(),
        reasoning: None,
        status: MessageStatus::Stopped,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("gemma-4")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 12,
        completed_at: Some(12),
    };
    repo.append_message(u1).await.unwrap();
    repo.append_message(a1.clone()).await.unwrap();

    provider.push_events(vec![
        Ok(ChatStreamEvent::ContentDelta("violets are blue.".into())),
        Ok(ChatStreamEvent::Finished {
            finish_reason: FinishReason::Stop,
        }),
    ]);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_model_settings(model_settings.clone())
    .with_provider_factory(Arc::new(SingleProviderFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;
    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: ProviderId::new("lemonade-local"),
            filter: ModelListFilter::InstalledOnly,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // 1. Default capability is Unknown -> Continue must be rejected cleanly.
    handle
        .send_command(AppCommand::ContinueMessage {
            conversation_id: conv_id.clone(),
            message_id: a1.id.clone(),
        })
        .unwrap();
    let rejected = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(
        rejected
            .iter()
            .any(|e| matches!(e, ControlEvent::ErrorBanner(msg) if msg.contains("prefill") || msg.contains("Continue")))
    );
    assert!(provider.requests().is_empty());

    // 2. Enable supports_assistant_prefill via ModelUserSettings override -> Continue succeeds.
    model_settings
        .upsert_model_settings(ModelUserSettings {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            sampling_params: SamplingParams::default(),
            capability_overrides: ModelCapabilityOverrides {
                supports_assistant_prefill: Some(CapabilitySupport::Supported),
                ..Default::default()
            },
            context_length_override: None,
            updated_at: 20,
        })
        .await
        .unwrap();

    handle
        .send_command(AppCommand::ContinueMessage {
            conversation_id: conv_id.clone(),
            message_id: a1.id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    let reqs = provider.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].assistant_prefill.as_deref(),
        Some("Roses are red, ")
    );

    let branch = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch[1].id, a1.id);
    assert_eq!(branch[1].status, MessageStatus::Completed);
    assert_eq!(branch[1].content, "Roses are red, violets are blue.");

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn mutating_conversation_while_streaming_is_rejected_cleanly() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));
    let (tx, rx) = mpsc::channel(4);
    provider.push_channel(rx);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider)));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Long running turn".into(),
        })
        .unwrap();
    let started = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStarted { .. })
    })
    .await;
    let (conv_id, msg_id) = started
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationStarted {
                conversation_id,
                message_id,
                ..
            } => Some((conversation_id.clone(), message_id.clone())),
            _ => None,
        })
        .unwrap();

    // All concurrent mutations on the streaming conversation must be rejected cleanly.
    for cmd in [
        AppCommand::SendMessage {
            conversation_id: Some(conv_id.clone()),
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Second message".into(),
        },
        AppCommand::EditMessage {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
            new_content: "Edit".into(),
        },
        AppCommand::RegenerateMessage {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
        },
        AppCommand::ContinueMessage {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
        },
        AppCommand::DeleteMessage {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
        },
        AppCommand::DeleteConversation {
            conversation_id: conv_id.clone(),
        },
    ] {
        handle.send_command(cmd).unwrap();
        let evts = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
        assert!(
            evts.iter()
                .any(|e| matches!(e, ControlEvent::ErrorBanner(_)))
        );
    }

    // Cancel must still cleanly stop the original stream and persist Stopped state.
    handle
        .send_command(AppCommand::CancelGeneration {
            conversation_id: conv_id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStopped { .. })
    })
    .await;
    drop(tx);

    assert!(repo.get_conversation(&conv_id).await.unwrap().is_some());
    let branch = repo.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch[1].status, MessageStatus::Stopped);

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn mid_stream_rename_and_reload_preserve_uncheckpointed_tokens() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));
    let (tx, rx) = mpsc::channel(8);
    provider.push_channel(rx);

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    // High checkpoint thresholds so small tokens are NOT yet checkpointed to storage.
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider)))
    .with_checkpoint_policy(CheckpointPolicy {
        interval: Duration::from_secs(60),
        min_bytes: 64 * 1024,
    });

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Stream live tokens".into(),
        })
        .unwrap();
    let started = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStarted { .. })
    })
    .await;
    let (conv_id, msg_id) = started
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationStarted {
                conversation_id,
                message_id,
                ..
            } => Some((conversation_id.clone(), message_id.clone())),
            _ => None,
        })
        .unwrap();

    // Emit small tokens that are below the checkpoint threshold.
    tx.send(Ok(ChatStreamEvent::ReasoningDelta("thinking...".into())))
        .await
        .unwrap();
    tx.send(Ok(ChatStreamEvent::ContentDelta(
        "Live uncheckpointed ".into(),
    )))
    .await
    .unwrap();
    tx.send(Ok(ChatStreamEvent::ContentDelta("tokens!".into())))
        .await
        .unwrap();

    // Wait until deltas have been processed by the streaming loop.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut seen = String::new();
    while seen != "Live uncheckpointed tokens!" && tokio::time::Instant::now() < deadline {
        for d in handle.drain_stream_deltas() {
            if d.message_id == msg_id {
                seen.push_str(&d.content_append);
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(seen, "Live uncheckpointed tokens!");

    // Rename mid-stream -> ConversationLoaded must include live tokens, not empty checkpoint.
    handle
        .send_command(AppCommand::RenameConversation {
            conversation_id: conv_id.clone(),
            title: "Renamed Mid-Stream".into(),
        })
        .unwrap();
    let rename_evts = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationLoaded { conversation, .. } if conversation.title == "Renamed Mid-Stream")
    })
    .await;
    let renamed_assistant = rename_evts
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { messages, .. } => {
                messages.iter().find(|m| m.id == msg_id).cloned()
            }
            _ => None,
        })
        .expect("assistant message in ConversationLoaded");
    assert_eq!(renamed_assistant.content, "Live uncheckpointed tokens!");
    assert_eq!(renamed_assistant.reasoning.as_deref(), Some("thinking..."));

    // LoadConversation mid-stream (e.g. switching away and back) must also include live tokens.
    handle
        .send_command(AppCommand::LoadConversation {
            conversation_id: conv_id.clone(),
        })
        .unwrap();
    let reload_evts = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationLoaded { .. })
    })
    .await;
    let reloaded_assistant = reload_evts
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { messages, .. } => {
                messages.iter().find(|m| m.id == msg_id).cloned()
            }
            _ => None,
        })
        .expect("assistant message in reloaded ConversationLoaded");
    assert_eq!(reloaded_assistant.content, "Live uncheckpointed tokens!");

    tx.send(Ok(ChatStreamEvent::Finished {
        finish_reason: FinishReason::Stop,
    }))
    .await
    .unwrap();
    drop(tx);
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn continue_rejects_non_leaf_stopped_message() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let caps = ModelCapabilities {
        supports_assistant_prefill: CapabilitySupport::Supported,
        ..Default::default()
    };
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", caps)],
    ));

    let conv_id = ConversationId::new("conv-non-leaf-cont");
    repo.create_conversation(ConversationRecord {
        id: conv_id.clone(),
        title: "Non-leaf Continue".into(),
        project_id: None,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("gemma-4")),
        assistant_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        active_leaf_message_id: None,
        archived: false,
        created_at: 100,
        updated_at: 100,
    })
    .await
    .unwrap();

    let u1 = Message {
        id: MessageId::new("u1"),
        conversation_id: conv_id.clone(),
        parent_id: None,
        role: MessageRole::User,
        content: "Turn 1".into(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 101,
        completed_at: Some(101),
    };
    let a1 = Message {
        id: MessageId::new("a1"),
        conversation_id: conv_id.clone(),
        parent_id: Some(u1.id.clone()),
        role: MessageRole::Assistant,
        content: "Stopped interior reply".into(),
        reasoning: None,
        status: MessageStatus::Stopped,
        provider_id: Some(ProviderId::new("lemonade-local")),
        model_id: Some(ModelId::new("gemma-4")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 102,
        completed_at: Some(102),
    };
    let u2 = Message {
        id: MessageId::new("u2"),
        conversation_id: conv_id.clone(),
        parent_id: Some(a1.id.clone()),
        role: MessageRole::User,
        content: "Follow-up".into(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({}),
        created_at: 103,
        completed_at: Some(103),
    };
    repo.append_message(u1).await.unwrap();
    repo.append_message(a1.clone()).await.unwrap();
    repo.append_message(u2.clone()).await.unwrap();

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo.clone(),
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleProviderFactory(provider)));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;
    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: ProviderId::new("lemonade-local"),
            filter: ModelListFilter::InstalledOnly,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    handle
        .send_command(AppCommand::ContinueMessage {
            conversation_id: conv_id.clone(),
            message_id: a1.id.clone(),
        })
        .unwrap();
    let evts = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(
        evts.iter()
            .any(|e| matches!(e, ControlEvent::ErrorBanner(msg) if msg.to_lowercase().contains("latest") || msg.to_lowercase().contains("leaf"))),
        "expected leaf-only rejection banner, got {evts:?}"
    );
    let conv_after = repo.get_conversation(&conv_id).await.unwrap().unwrap();
    assert_eq!(conv_after.active_leaf_message_id, Some(u2.id));

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn refresh_models_hydrates_per_model_capability_and_context_overrides() {
    let repo = Arc::new(InMemoryChatRepo::default());
    let provider = Arc::new(ScriptedProvider::new(
        "lemonade-local",
        vec![sample_model("gemma-4", ModelCapabilities::default())],
    ));
    let model_settings = Arc::new(InMemoryModelSettings::default());
    model_settings
        .upsert_model_settings(ModelUserSettings {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            context_length_override: Some(32_768),
            sampling_params: SamplingParams::default(),
            capability_overrides: ModelCapabilityOverrides {
                supports_assistant_prefill: Some(CapabilitySupport::Supported),
                ..Default::default()
            },
            updated_at: 200,
        })
        .await
        .unwrap();

    let providers_repo = Arc::new(InMemoryProviders(Mutex::new(vec![lemonade_config()])));
    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings::new(AppSettings::default())),
        repo,
        providers_repo,
        Arc::new(NoopSecrets),
    )
    .with_model_settings(model_settings)
    .with_provider_factory(Arc::new(SingleProviderFactory(provider)));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: ProviderId::new("lemonade-local"),
            filter: ModelListFilter::InstalledOnly,
        })
        .unwrap();
    let evts = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;
    let listed = evts
        .iter()
        .find_map(|e| match e {
            ControlEvent::ModelsListed { models, .. } => models.first().cloned(),
            _ => None,
        })
        .expect("hydrated model entry");
    assert_eq!(listed.capabilities.context_length, Some(32_768));
    assert_eq!(
        listed.capabilities.supports_assistant_prefill,
        CapabilitySupport::Supported
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[test]
fn normalize_system_messages_consolidates_all_system_messages_at_index_zero_for_qwen3() {
    use kestrel_core::chat_service::{
        build_chat_messages_with_attachments, normalize_system_messages,
    };
    use kestrel_core::context::{ContextBudgetConfig, assemble_context_adaptive};
    use kestrel_core::domain::{ProjectChunkHit, ProjectFileId, ToolCall};

    // 1. Single system message already at index 0 stays untouched.
    let already_ok = vec![
        ChatMessage::text(MessageRole::System, "Primary rules."),
        ChatMessage::text(MessageRole::User, "Hi"),
        ChatMessage::text(MessageRole::Assistant, "Hello!"),
    ];
    assert_eq!(normalize_system_messages(already_ok.clone()), already_ok);

    // 2. System message appearing after user/assistant moves to index 0 while preserving order.
    let trailing_sys = vec![
        ChatMessage::text(MessageRole::User, "First user"),
        ChatMessage::text(MessageRole::Assistant, "First reply"),
        ChatMessage::text(MessageRole::System, "Mid-turn guidance"),
        ChatMessage::text(MessageRole::User, "Second user"),
    ];
    let norm_trailing = normalize_system_messages(trailing_sys);
    assert_eq!(norm_trailing.len(), 4);
    assert_eq!(norm_trailing[0].role, MessageRole::System);
    assert_eq!(norm_trailing[0].content, "Mid-turn guidance");
    assert_eq!(norm_trailing[1].role, MessageRole::User);
    assert_eq!(norm_trailing[1].content, "First user");
    assert_eq!(norm_trailing[2].role, MessageRole::Assistant);
    assert_eq!(norm_trailing[2].content, "First reply");
    assert_eq!(norm_trailing[3].role, MessageRole::User);
    assert_eq!(norm_trailing[3].content, "Second user");

    // 3. Multiple system messages in different positions consolidate into ONE at index 0 in
    //    exact relative order while preserving tool_calls and tool_call_id relationships!
    let tool_call = ToolCall {
        id: "call_abc123".into(),
        name: "coding__read_file".into(),
        arguments_json: r#"{"path":"src/lib.rs"}"#.into(),
    };
    let multi_with_tools = vec![
        ChatMessage::text(MessageRole::System, "Rule 1: Be concise."),
        ChatMessage::text(MessageRole::User, "Inspect lib.rs"),
        ChatMessage {
            role: MessageRole::Assistant,
            content: String::new(),
            images: Vec::new(),
            tool_calls: vec![tool_call.clone()],
            tool_call_id: None,
        },
        ChatMessage::text(MessageRole::System, "Rule 2: Keep JSON valid."),
        ChatMessage {
            role: MessageRole::Tool,
            content: "pub fn ok() {}".into(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: Some("call_abc123".into()),
        },
        ChatMessage::text(MessageRole::System, "Rule 3: Cite line numbers."),
    ];
    let norm_multi = normalize_system_messages(multi_with_tools);
    assert_eq!(norm_multi.len(), 4);
    assert_eq!(norm_multi[0].role, MessageRole::System);
    assert_eq!(
        norm_multi[0].content,
        "Rule 1: Be concise.\n\nRule 2: Keep JSON valid.\n\nRule 3: Cite line numbers."
    );
    assert!(
        norm_multi[1..]
            .iter()
            .all(|m| m.role != MessageRole::System)
    );
    assert_eq!(norm_multi[1].role, MessageRole::User);
    assert_eq!(norm_multi[2].role, MessageRole::Assistant);
    assert_eq!(norm_multi[2].tool_calls, vec![tool_call]);
    assert_eq!(norm_multi[3].role, MessageRole::Tool);
    assert_eq!(norm_multi[3].tool_call_id.as_deref(), Some("call_abc123"));
    assert_eq!(norm_multi[3].content, "pub fn ok() {}");

    // 4. Prompt builder (`build_chat_messages_with_attachments`) + `assemble_context_adaptive`
    //    with mid-branch system repair guidance AND RAG excerpts ALWAYS emit at most one
    //    `system` message at index 0 (Qwen3-compatible).
    let conv_id = ConversationId::new("conv-qwen3");
    let branch = vec![
        Message {
            id: MessageId::new("m1"),
            conversation_id: conv_id.clone(),
            parent_id: None,
            role: MessageRole::User,
            content: "Read Cargo.toml".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: serde_json::json!({}),
            created_at: 1,
            completed_at: Some(1),
        },
        Message {
            id: MessageId::new("m2"),
            conversation_id: conv_id,
            parent_id: Some(MessageId::new("m1")),
            role: MessageRole::System,
            content: "Retry with valid JSON.".into(),
            reasoning: None,
            status: MessageStatus::Completed,
            provider_id: None,
            model_id: None,
            error_code: None,
            error_message: None,
            usage: None,
            metadata: serde_json::json!({}),
            created_at: 2,
            completed_at: Some(2),
        },
    ];
    let built = build_chat_messages_with_attachments(
        "Base system prompt",
        &branch,
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(built.len(), 2);
    assert_eq!(built[0].role, MessageRole::System);
    assert_eq!(
        built[0].content,
        "Base system prompt\n\nRetry with valid JSON."
    );
    assert_eq!(built[1].role, MessageRole::User);

    let rag = vec![ProjectChunkHit {
        file_id: ProjectFileId::new("f1"),
        filename: "Cargo.toml".into(),
        chunk_index: 0,
        sha256: "sha1".into(),
        content: "[package]\nname = \"kestrel\"".into(),
    }];
    let (assembled, _) = assemble_context_adaptive(
        built,
        &rag,
        &[],
        "Read Cargo.toml",
        &ContextBudgetConfig::for_context_length(Some(8192), Some(512)),
    );
    let system_indices: Vec<usize> = assembled
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == MessageRole::System).then_some(i))
        .collect();
    assert_eq!(
        system_indices,
        vec![0],
        "Qwen3 requires at most one system message strictly at index 0"
    );
    assert!(assembled[0].content.contains("Base system prompt"));
    assert!(assembled[0].content.contains("Retry with valid JSON."));
    assert!(assembled[0].content.contains("Cargo.toml"));
}
