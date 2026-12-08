use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::domain::{
    AppSettings, CapabilitySupport, ChatRequest, ChatStreamEvent, ConversationId,
    ConversationRecord, ConversationSummary, FinishReason, Message, MessageFinalize, MessageId,
    ModelCapabilities, ModelCapabilityOverrides, ModelId, ModelInfo, ModelListFilter,
    ModelUserSettings, ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind,
    ProviderStatus, SamplingParams, SearchHit, SecretRef,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, ProviderSecretUpdate, RepaintSignal};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, ProviderFactory};
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

#[derive(Default)]
struct MemSettingsStore(Mutex<AppSettings>);
impl SettingsStore for MemSettingsStore {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async { Ok(self.0.lock().unwrap().clone()) })
    }
    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            *self.0.lock().unwrap() = settings.clone();
            Ok(())
        })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async {
            let def = AppSettings::default();
            *self.0.lock().unwrap() = def.clone();
            Ok(def)
        })
    }
}

#[derive(Default)]
struct MemProviderRepo(Mutex<Vec<ProviderConfig>>);
impl MemProviderRepo {
    fn with_providers(providers: Vec<ProviderConfig>) -> Self {
        Self(Mutex::new(providers))
    }
    fn snapshot(&self) -> Vec<ProviderConfig> {
        self.0.lock().unwrap().clone()
    }
}
impl ProviderRepository for MemProviderRepo {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        Box::pin(async { Ok(self.0.lock().unwrap().clone()) })
    }
    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            let mut guard = self.0.lock().unwrap();
            if let Some(pos) = guard.iter().position(|p| p.id == provider.id) {
                guard[pos] = provider;
            } else {
                guard.push(provider);
            }
            Ok(())
        })
    }
    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.0.lock().unwrap().retain(|p| &p.id != provider_id);
            Ok(())
        })
    }
}

#[derive(Default)]
struct MemModelSettingsRepo(Mutex<HashMap<(ProviderId, ModelId), ModelUserSettings>>);
impl ModelSettingsRepository for MemModelSettingsRepo {
    fn get_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        Box::pin(async move {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(provider_id.clone(), model_id.clone()))
                .cloned())
        })
    }
    fn upsert_model_settings(
        &self,
        settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(
                (settings.provider_id.clone(), settings.model_id.clone()),
                settings,
            );
            Ok(())
        })
    }
    fn delete_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .remove(&(provider_id.clone(), model_id.clone()));
            Ok(())
        })
    }
}

#[derive(Default)]
struct MemConvRepo {
    convs: Mutex<HashMap<ConversationId, ConversationRecord>>,
    msgs: Mutex<HashMap<ConversationId, Vec<Message>>>,
}
impl ConversationRepository for MemConvRepo {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.convs.lock().unwrap().insert(conv.id.clone(), conv);
            Ok(())
        })
    }
    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        Box::pin(async move { Ok(self.convs.lock().unwrap().get(conversation_id).cloned()) })
    }
    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.convs.lock().unwrap().insert(conv.id.clone(), conv);
            Ok(())
        })
    }
    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.convs.lock().unwrap().remove(conversation_id);
            self.msgs.lock().unwrap().remove(conversation_id);
            Ok(())
        })
    }
    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        Box::pin(async {
            Ok(self
                .convs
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
                .collect())
        })
    }
    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            let cid = msg.conversation_id.clone();
            let mid = msg.id.clone();
            self.msgs
                .lock()
                .unwrap()
                .entry(cid.clone())
                .or_default()
                .push(msg);
            if let Some(conv) = self.convs.lock().unwrap().get_mut(&cid) {
                conv.active_leaf_message_id = Some(mid);
            }
            Ok(())
        })
    }
    fn checkpoint_message<'a>(
        &'a self,
        message_id: &'a MessageId,
        content: &'a str,
        reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            for list in self.msgs.lock().unwrap().values_mut() {
                if let Some(m) = list.iter_mut().find(|m| &m.id == message_id) {
                    m.content = content.to_owned();
                    m.reasoning = reasoning.map(str::to_owned);
                }
            }
            Ok(())
        })
    }
    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            if let Some(list) = self.msgs.lock().unwrap().get_mut(&update.conversation_id)
                && let Some(m) = list.iter_mut().find(|m| m.id == update.message_id)
            {
                m.content = update.content;
                m.reasoning = update.reasoning;
                m.status = update.status;
                m.error_code = update.error_code;
                m.error_message = update.error_message;
                m.usage = update.usage;
                m.completed_at = Some(update.completed_at);
            }
            Ok(())
        })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async move {
            let mut guard = self.msgs.lock().unwrap();
            let list = guard
                .get_mut(conversation_id)
                .ok_or_else(|| StorageError::Database("missing conv".into()))?;
            let m = list
                .iter_mut()
                .find(|m| &m.id == message_id)
                .ok_or_else(|| StorageError::Database("missing msg".into()))?;
            m.status = kestrel_core::domain::MessageStatus::Streaming;
            Ok(m.clone())
        })
    }
    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async move {
            Ok(self
                .msgs
                .lock()
                .unwrap()
                .get(conversation_id)
                .cloned()
                .unwrap_or_default())
        })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        self.list_active_branch(conversation_id)
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _query: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[derive(Default)]
struct FakeSecretStore {
    keyring: Mutex<HashMap<String, String>>,
    env: Mutex<HashMap<String, String>>,
    session: Mutex<HashMap<ProviderId, String>>,
    keyring_unavailable: Mutex<bool>,
}

impl FakeSecretStore {
    fn set_keyring_unavailable(&self, unavailable: bool) {
        *self.keyring_unavailable.lock().unwrap() = unavailable;
    }
    fn set_env(&self, key: &str, val: &str) {
        self.env
            .lock()
            .unwrap()
            .insert(key.to_owned(), val.to_owned());
    }
    fn keyring_get(&self, key: &str) -> Option<String> {
        self.keyring.lock().unwrap().get(key).cloned()
    }
    fn session_get(&self, id: &ProviderId) -> Option<String> {
        self.session.lock().unwrap().get(id).cloned()
    }
}

impl SecretStore for FakeSecretStore {
    fn resolve<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async move {
            match secret_ref {
                SecretRef::Keyring(key) => {
                    if *self.keyring_unavailable.lock().unwrap() {
                        return Err(StorageError::KeyringUnavailable(
                            "no Secret Service daemon running".into(),
                        ));
                    }
                    Ok(self.keyring.lock().unwrap().get(key).cloned())
                }
                SecretRef::EnvVar(var) => Ok(self
                    .env
                    .lock()
                    .unwrap()
                    .get(var)
                    .filter(|v| !v.is_empty())
                    .cloned()),
                SecretRef::SessionOnly => {
                    Ok(self.session.lock().unwrap().get(provider_id).cloned())
                }
            }
        })
    }
    fn store_keyring<'a>(
        &'a self,
        key: &'a str,
        secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            if *self.keyring_unavailable.lock().unwrap() {
                return Err(StorageError::KeyringUnavailable(
                    "no Secret Service daemon running".into(),
                ));
            }
            self.keyring
                .lock()
                .unwrap()
                .insert(key.to_owned(), secret.to_owned());
            Ok(())
        })
    }
    fn delete_keyring<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.keyring.lock().unwrap().remove(key);
            Ok(())
        })
    }
    fn set_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.session
                .lock()
                .unwrap()
                .insert(provider_id.clone(), secret);
            Ok(())
        })
    }
    fn clear_session_secret<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            self.session.lock().unwrap().remove(provider_id);
            Ok(())
        })
    }
}

struct FakeRemoteProvider {
    config: ProviderConfig,
    recorded_requests: Arc<Mutex<Vec<ChatRequest>>>,
    gate: Option<Arc<Notify>>,
}

impl AiProvider for FakeRemoteProvider {
    fn id(&self) -> &ProviderId {
        &self.config.id
    }
    fn kind(&self) -> ProviderKind {
        self.config.kind
    }
    fn display_name(&self) -> &str {
        &self.config.display_name
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: None,
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models(
        &self,
        _filter: ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        Box::pin(async {
            Ok(vec![ModelInfo {
                id: ModelId::new("gpt-4o-mini"),
                provider_id: self.config.id.clone(),
                display_name: "gpt-4o-mini".into(),
                recipe: None,
                backend: None,
                size_bytes: None,
                downloaded: true,
                loaded: false,
                labels: Vec::new(),
                capabilities: ModelCapabilities {
                    supports_assistant_prefill: CapabilitySupport::Unsupported,
                    supports_reasoning: CapabilitySupport::Unknown,
                    supports_extended_samplers: CapabilitySupport::Unsupported,
                    supports_vision: CapabilitySupport::Unknown,
                    supports_tools: CapabilitySupport::Unknown,
                    supports_structured_output: CapabilitySupport::Unknown,
                    context_length: None,
                },
            }])
        })
    }
    fn chat_stream(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let recorded = Arc::clone(&self.recorded_requests);
        let gate = self.gate.clone();
        Box::pin(async move {
            recorded.lock().unwrap().push(request);
            let s = stream::unfold((0u8, gate, cancel), |(step, gate, cancel)| async move {
                match step {
                    0 => Some((
                        Ok(ChatStreamEvent::ContentDelta("chunk ".into())),
                        (1, gate, cancel),
                    )),
                    1 => {
                        if let Some(ref notify) = gate {
                            tokio::select! {
                                _ = notify.notified() => {}
                                _ = cancel.cancelled() => {
                                    return Some((Err(ProviderError::Cancelled), (3, gate, cancel)));
                                }
                            }
                        }
                        Some((
                            Ok(ChatStreamEvent::Finished {
                                finish_reason: FinishReason::Stop,
                            }),
                            (2, gate, cancel),
                        ))
                    }
                    _ => None,
                }
            });
            Ok(Box::pin(s) as ChatEventStream)
        })
    }
}

#[derive(Default)]
struct FakeFactory {
    built_secrets: Mutex<Vec<(ProviderId, Option<String>)>>,
    recorded_requests: Arc<Mutex<Vec<ChatRequest>>>,
    stream_gate: Mutex<Option<Arc<Notify>>>,
}

impl ProviderFactory for FakeFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        if kestrel_core::domain::is_non_loopback_plain_http(&config.base_url)
            && (config.api_key_ref.is_some() || secret.is_some())
            && !config.allow_insecure_http
        {
            return Err(ProviderError::InsecureEndpointBlocked {
                endpoint: config.base_url.clone(),
            });
        }
        self.built_secrets
            .lock()
            .unwrap()
            .push((config.id.clone(), secret));
        Ok(Arc::new(FakeRemoteProvider {
            config: config.clone(),
            recorded_requests: Arc::clone(&self.recorded_requests),
            gate: self.stream_gate.lock().unwrap().clone(),
        }))
    }
}

fn remote_config(id: &str, url: &str) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new(id),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "OpenAI".into(),
        base_url: url.to_owned(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: Some(30),
        created_at: 1,
        updated_at: 1,
    }
}

async fn recv_until(
    handle: &mut CoreHandle,
    mut pred: impl FnMut(&ControlEvent) -> bool,
) -> Vec<ControlEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "timed out waiting for event; got: {events:?}"
        );
        if let Ok(Some(ev)) = tokio::time::timeout(rem, handle.recv_control()).await {
            let matched = pred(&ev);
            events.push(ev);
            if matched {
                return events;
            }
        }
    }
}

#[tokio::test]
async fn save_provider_supports_keyring_env_session_clear_and_unchanged_atomically() {
    let repo = Arc::new(MemProviderRepo::default());
    let secrets = Arc::new(FakeSecretStore::default());
    secrets.set_env("MY_OPENAI_KEY", "sk-from-env");
    let factory = Arc::new(FakeFactory::default());

    let deps = CoreDependencies::new(
        Arc::new(MemSettingsStore::default()),
        Arc::new(MemConvRepo::default()),
        repo.clone(),
        secrets.clone(),
    )
    .with_provider_factory(factory.clone());
    let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. StoreKeyring persists keyring:<id>, stores secret, probes, and refreshes models.
    let cfg = remote_config("openai-1", "https://api.openai.com");
    handle
        .send_command(AppCommand::SaveProvider {
            config: cfg.clone(),
            secret_update: ProviderSecretUpdate::StoreKeyring {
                key: "openai-1".into(),
                secret: "sk-kr-1".into(),
            },
        })
        .unwrap();
    let evs = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { provider_id, .. } if provider_id.as_str() == "openai-1")
    })
    .await;
    assert!(evs.iter().any(|e| matches!(
        e,
        ControlEvent::ProviderConfigSaved(saved)
            if saved.api_key_ref == Some(SecretRef::Keyring("openai-1".into()))
    )));
    assert_eq!(secrets.keyring_get("openai-1").as_deref(), Some("sk-kr-1"));
    assert_eq!(
        factory
            .built_secrets
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .as_deref(),
        Some("sk-kr-1")
    );

    // 2. SetSessionOnly clears previous keyring entry and moves secret to session memory.
    handle
        .send_command(AppCommand::SaveProvider {
            config: cfg.clone(),
            secret_update: ProviderSecretUpdate::SetSessionOnly("sk-sess-2".into()),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ProviderConfigSaved(saved) if saved.api_key_ref == Some(SecretRef::SessionOnly))
    })
    .await;
    assert_eq!(secrets.keyring_get("openai-1"), None);
    assert_eq!(
        secrets.session_get(&ProviderId::new("openai-1")).as_deref(),
        Some("sk-sess-2")
    );

    // 3. SetEnvVar clears session secret and builds with env value.
    handle
        .send_command(AppCommand::SaveProvider {
            config: cfg.clone(),
            secret_update: ProviderSecretUpdate::SetEnvVar("MY_OPENAI_KEY".into()),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ProviderConfigSaved(saved) if saved.api_key_ref == Some(SecretRef::EnvVar("MY_OPENAI_KEY".into())))
    })
    .await;
    assert_eq!(secrets.session_get(&ProviderId::new("openai-1")), None);
    assert_eq!(
        factory
            .built_secrets
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .as_deref(),
        Some("sk-from-env")
    );

    // 4. KeyringUnavailable aborts save cleanly without mutating repo.
    secrets.set_keyring_unavailable(true);
    let mut broken_cfg = remote_config("openai-kr-fail", "https://api.openai.com");
    broken_cfg.display_name = "Keyring Fail".into();
    handle
        .send_command(AppCommand::SaveProvider {
            config: broken_cfg,
            secret_update: ProviderSecretUpdate::StoreKeyring {
                key: "openai-kr-fail".into(),
                secret: "sk-never".into(),
            },
        })
        .unwrap();
    let err_evs = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    let banner = err_evs
        .iter()
        .find_map(|e| match e {
            ControlEvent::ErrorBanner(msg) => Some(msg.as_str()),
            _ => None,
        })
        .unwrap();
    assert!(
        banner.contains("env:") || banner.to_ascii_lowercase().contains("session"),
        "expected actionable env/session guidance in keyring error: {banner}"
    );
    assert!(
        !repo
            .snapshot()
            .iter()
            .any(|p| p.id.as_str() == "openai-kr-fail"),
        "failed keyring save must not persist provider"
    );

    // 5. Clear removes api_key_ref.
    secrets.set_keyring_unavailable(false);
    handle
        .send_command(AppCommand::SaveProvider {
            config: cfg,
            secret_update: ProviderSecretUpdate::Clear,
        })
        .unwrap();
    recv_until(
        &mut handle,
        |e| matches!(e, ControlEvent::ProviderConfigSaved(saved) if saved.api_key_ref.is_none()),
    )
    .await;

    handle.send_command(AppCommand::Shutdown).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn save_provider_rejects_sensitive_custom_headers_and_aborts_cleanly() {
    let repo = Arc::new(MemProviderRepo::default());
    let secrets = Arc::new(FakeSecretStore::default());
    let factory = Arc::new(FakeFactory::default());

    let deps = CoreDependencies::new(
        Arc::new(MemSettingsStore::default()),
        Arc::new(MemConvRepo::default()),
        repo.clone(),
        secrets.clone(),
    )
    .with_provider_factory(factory.clone());
    let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    let mut cfg = remote_config("openai-hdr", "https://api.openai.com");
    cfg.custom_headers
        .insert("X-Api-Key".into(), "sk-smuggled".into());

    handle
        .send_command(AppCommand::SaveProvider {
            config: cfg,
            secret_update: ProviderSecretUpdate::StoreKeyring {
                key: "openai-hdr".into(),
                secret: "sk-real".into(),
            },
        })
        .unwrap();
    let err_evs = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    let msg = err_evs
        .iter()
        .find_map(|e| match e {
            ControlEvent::ErrorBanner(m) => Some(m.as_str()),
            _ => None,
        })
        .unwrap();
    assert!(
        msg.contains("X-Api-Key") && msg.contains("API Key"),
        "expected sensitive header guidance naming X-Api-Key and API Key, got: {msg}"
    );
    assert!(repo.snapshot().is_empty());
    assert!(secrets.keyring_get("openai-hdr").is_none());
    assert!(factory.built_secrets.lock().unwrap().is_empty());

    handle.send_command(AppCommand::Shutdown).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn startup_hydration_and_save_handle_missing_keyring_and_unset_env_safely() {
    let mut kr_cfg = remote_config("openai-missing-kr", "https://api.openai.com");
    kr_cfg.api_key_ref = Some(SecretRef::Keyring("deleted-entry".into()));
    let mut env_cfg = remote_config("openai-unset-env", "https://api.openai.com");
    env_cfg.api_key_ref = Some(SecretRef::EnvVar("MISSING_VAR".into()));

    let repo = Arc::new(MemProviderRepo::with_providers(vec![kr_cfg, env_cfg]));
    let secrets = Arc::new(FakeSecretStore::default());
    let factory = Arc::new(FakeFactory::default());

    let deps = CoreDependencies::new(
        Arc::new(MemSettingsStore::default()),
        Arc::new(MemConvRepo::default()),
        repo.clone(),
        secrets.clone(),
    )
    .with_provider_factory(factory.clone());
    let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    // Startup hydration must NOT build unauthenticated providers for missing keyring or unset env.
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    let mut health_errs = HashMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while health_errs.len() < 2 && tokio::time::Instant::now() < deadline {
        if let Ok(Some(ControlEvent::ProviderHealthUpdated {
            provider_id,
            status: Err(msg),
            ..
        })) = tokio::time::timeout(Duration::from_millis(500), handle.recv_control()).await
        {
            health_errs.insert(provider_id.into_inner(), msg);
        }
    }
    assert!(health_errs.contains_key("openai-missing-kr"));
    assert!(health_errs.contains_key("openai-unset-env"));
    assert!(
        factory.built_secrets.lock().unwrap().is_empty(),
        "providers with missing secrets must never be built unauthenticated"
    );

    // SaveProvider with non-loopback plain HTTP + unset env MUST reject (InsecureEndpointBlocked) without persisting.
    let insecure_cfg = remote_config("openai-insecure", "http://remote.example.com");
    handle
        .send_command(AppCommand::SaveProvider {
            config: insecure_cfg,
            secret_update: ProviderSecretUpdate::SetEnvVar("MISSING_VAR".into()),
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(
        !repo
            .snapshot()
            .iter()
            .any(|p| p.id.as_str() == "openai-insecure")
    );

    // SaveProvider with valid HTTPS + unset env saves config, leaves provider unregistered, emits health error.
    let valid_unset = remote_config("openai-valid-unset", "https://api.openai.com");
    handle
        .send_command(AppCommand::SaveProvider {
            config: valid_unset,
            secret_update: ProviderSecretUpdate::SetEnvVar("MISSING_VAR".into()),
        })
        .unwrap();
    let evs = recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ProviderHealthUpdated { provider_id, status: Err(_), .. }
                if provider_id.as_str() == "openai-valid-unset"
        )
    })
    .await;
    assert!(evs.iter().any(|e| matches!(
        e,
        ControlEvent::ProviderConfigSaved(saved) if saved.id.as_str() == "openai-valid-unset"
    )));
    assert!(
        repo.snapshot()
            .iter()
            .any(|p| p.id.as_str() == "openai-valid-unset")
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn delete_and_disable_provider_enforce_builtin_and_active_stream_guards() {
    let mut lemonade = remote_config("lemonade-local", "http://127.0.0.1:13305");
    lemonade.kind = ProviderKind::Lemonade;
    let mut openai = remote_config("openai-stream", "https://api.openai.com");
    openai.api_key_ref = Some(SecretRef::Keyring("openai-stream".into()));

    let repo = Arc::new(MemProviderRepo::with_providers(vec![
        lemonade,
        openai.clone(),
    ]));
    let secrets = Arc::new(FakeSecretStore::default());
    secrets
        .store_keyring("openai-stream", "sk-stream")
        .await
        .unwrap();
    let gate = Arc::new(Notify::new());
    let factory = Arc::new(FakeFactory::default());
    *factory.stream_gate.lock().unwrap() = Some(Arc::clone(&gate));

    let deps = CoreDependencies::new(
        Arc::new(MemSettingsStore::default()),
        Arc::new(MemConvRepo::default()),
        repo.clone(),
        secrets.clone(),
    )
    .with_provider_factory(factory.clone());
    let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. Built-in lemonade-local cannot be deleted.
    handle
        .send_command(AppCommand::DeleteProvider {
            provider_id: ProviderId::new("lemonade-local"),
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(
        repo.snapshot()
            .iter()
            .any(|p| p.id.as_str() == "lemonade-local")
    );

    // 2. Start streaming on openai-stream -> both Disable and Delete must be rejected while active.
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("openai-stream"),
            model_id: ModelId::new("gpt-4o-mini"),
            content: "Hold stream open".into(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStarted { .. })
    })
    .await;

    let mut disabled = openai.clone();
    disabled.enabled = false;
    handle
        .send_command(AppCommand::SaveProvider {
            config: disabled,
            secret_update: ProviderSecretUpdate::Unchanged,
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;

    handle
        .send_command(AppCommand::DeleteProvider {
            provider_id: ProviderId::new("openai-stream"),
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(
        repo.snapshot()
            .iter()
            .any(|p| p.id.as_str() == "openai-stream")
    );

    // 3. Release stream -> DeleteProvider succeeds and cleans keyring + repo.
    gate.notify_waiters();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    handle
        .send_command(AppCommand::DeleteProvider {
            provider_id: ProviderId::new("openai-stream"),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ProviderDeleted { provider_id } if provider_id.as_str() == "openai-stream")
    })
    .await;
    assert!(
        !repo
            .snapshot()
            .iter()
            .any(|p| p.id.as_str() == "openai-stream")
    );
    assert_eq!(secrets.keyring_get("openai-stream"), None);

    handle.send_command(AppCommand::Shutdown).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn remote_model_user_settings_overrides_apply_to_chat_sampling_and_continue() {
    let openai = remote_config("openai-ov", "https://api.openai.com");
    let repo = Arc::new(MemProviderRepo::with_providers(vec![openai]));
    let model_settings = Arc::new(MemModelSettingsRepo::default());
    let factory = Arc::new(FakeFactory::default());

    let deps = CoreDependencies::new(
        Arc::new(MemSettingsStore::default()),
        Arc::new(MemConvRepo::default()),
        repo,
        Arc::new(FakeSecretStore::default()),
    )
    .with_model_settings(model_settings)
    .with_provider_factory(factory.clone());
    let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SaveModelOptions {
            provider_id: ProviderId::new("openai-ov"),
            model_id: ModelId::new("gpt-4o-mini"),
            server_options: None,
            user_settings: ModelUserSettings {
                provider_id: ProviderId::new("openai-ov"),
                model_id: ModelId::new("gpt-4o-mini"),
                sampling_params: SamplingParams {
                    top_k: Some(42),
                    min_p: Some(0.05),
                    repeat_penalty: Some(1.15),
                    ..Default::default()
                },
                capability_overrides: ModelCapabilityOverrides {
                    supports_assistant_prefill: Some(CapabilitySupport::Supported),
                    supports_extended_samplers: Some(CapabilitySupport::Supported),
                    ..Default::default()
                },
                context_length_override: Some(64_000),
                updated_at: 10,
            },
        })
        .unwrap();

    let evs = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { provider_id, .. } if provider_id.as_str() == "openai-ov")
    })
    .await;
    assert!(evs.iter().any(|e| matches!(
        e,
        ControlEvent::ModelOptionsSaved {
            reload_required: false,
            ..
        }
    )));
    let listed = evs
        .iter()
        .find_map(|e| match e {
            ControlEvent::ModelsListed { models, .. } => Some(models),
            _ => None,
        })
        .unwrap();
    assert_eq!(listed[0].capabilities.context_length, Some(64_000));
    assert_eq!(
        listed[0].capabilities.supports_extended_samplers,
        CapabilitySupport::Supported
    );
    assert_eq!(
        listed[0].capabilities.supports_assistant_prefill,
        CapabilitySupport::Supported
    );

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("openai-ov"),
            model_id: ModelId::new("gpt-4o-mini"),
            content: "Test extended samplers".into(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    {
        let reqs = factory.recorded_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].params.top_k, Some(42));
        assert_eq!(reqs[0].params.min_p, Some(0.05));
        assert_eq!(reqs[0].params.repeat_penalty, Some(1.15));
    }

    handle.send_command(AppCommand::Shutdown).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn session_only_missing_secret_is_not_registered_unauthenticated() {
    let mut sess_cfg = remote_config("openai-sess-missing", "https://api.openai.com");
    sess_cfg.api_key_ref = Some(SecretRef::SessionOnly);
    let repo = Arc::new(MemProviderRepo::with_providers(vec![sess_cfg.clone()]));
    let secrets = Arc::new(FakeSecretStore::default());
    let factory = Arc::new(FakeFactory::default());

    let deps = CoreDependencies::new(
        Arc::new(MemSettingsStore::default()),
        Arc::new(MemConvRepo::default()),
        repo,
        secrets,
    )
    .with_provider_factory(factory.clone());
    let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    // Startup hydration with SessionOnly and empty in-memory store must emit health error and NOT build unauthenticated.
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    let evs = recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ProviderHealthUpdated { provider_id, status: Err(_), .. }
                if provider_id.as_str() == "openai-sess-missing"
        )
    })
    .await;
    assert!(evs.iter().any(|e| matches!(
        e,
        ControlEvent::ProviderHealthUpdated { provider_id, status: Err(msg), .. }
            if provider_id.as_str() == "openai-sess-missing"
                && msg.to_ascii_lowercase().contains("session")
    )));
    assert!(
        factory.built_secrets.lock().unwrap().is_empty(),
        "SessionOnly provider without loaded session secret must never be built unauthenticated"
    );

    // Re-saving with Unchanged while session secret is missing must reject with ErrorBanner.
    handle
        .send_command(AppCommand::SaveProvider {
            config: sess_cfg,
            secret_update: ProviderSecretUpdate::Unchanged,
        })
        .unwrap();
    let err_evs = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(err_evs.iter().any(|e| matches!(
        e,
        ControlEvent::ErrorBanner(msg) if msg.to_ascii_lowercase().contains("session")
    )));

    handle.send_command(AppCommand::Shutdown).unwrap();
    task.await.unwrap();
}
