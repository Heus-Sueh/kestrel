use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kestrel_core::domain::{
    AppSettings, ChatRequest, ChatStreamEvent, ConversationId, ConversationRecord,
    ConversationSummary, FinishReason, InferenceStats, LoadOptions, LoadedModelInfo, Message,
    MessageId, ModelCapabilities, ModelId, ModelInfo, ModelListFilter, ModelLoadPolicy,
    ModelLoadState, ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus,
    SearchHit, SecretRef, SystemInfo, SystemStats, TokenUsage,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::model_service::{ModelEnsureOutcome, ModelService, ModelSwitchError};
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, HardwareTelemetry, ModelLifecycle, ProviderFactory,
};
use kestrel_core::ports::storage::{
    ConversationRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::ports::{BoxFuture, BoxStream};
use kestrel_core::runtime::{AppCore, CoreDependencies};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct CountingRepaint {
    count: AtomicUsize,
}

impl RepaintSignal for CountingRepaint {
    fn request_repaint(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LifecycleCall {
    HealthCheck,
    Load {
        model_id: ModelId,
        options: LoadOptions,
    },
    Unload {
        model_id: Option<ModelId>,
    },
}

#[derive(Default)]
struct FakeProviderState {
    loaded_models: Vec<ModelId>,
    max_loaded_models: Option<u32>,
    health_error: Option<ProviderError>,
    load_results: HashMap<ModelId, VecDeque<Result<(), ProviderError>>>,
    unload_error: Option<ProviderError>,
    load_delay: Option<Duration>,
    models: Vec<ModelInfo>,
    calls: Vec<LifecycleCall>,
    inference_stats: Option<InferenceStats>,
    stats_error: Option<ProviderError>,
    stream_behavior: StreamBehavior,
}

#[derive(Clone, Default)]
enum StreamBehavior {
    #[default]
    Empty,
    Scripted(Vec<Result<ChatStreamEvent, ProviderError>>),
    CancellableHold {
        initial_chunks: Vec<ChatStreamEvent>,
        started_signal: Arc<Notify>,
        release_trailing: Arc<Notify>,
        trailing_chunk: String,
    },
}

struct FakeProvider {
    id: ProviderId,
    supports_lifecycle: bool,
    supports_telemetry: bool,
    state: Arc<Mutex<FakeProviderState>>,
}

impl FakeProvider {
    fn local(id: &str, state: FakeProviderState) -> Arc<Self> {
        Arc::new(Self {
            id: ProviderId::new(id),
            supports_lifecycle: true,
            supports_telemetry: true,
            state: Arc::new(Mutex::new(state)),
        })
    }

    fn remote(id: &str, state: FakeProviderState) -> Arc<Self> {
        Arc::new(Self {
            id: ProviderId::new(id),
            supports_lifecycle: false,
            supports_telemetry: false,
            state: Arc::new(Mutex::new(state)),
        })
    }

    fn calls(&self) -> Vec<LifecycleCall> {
        self.state.lock().unwrap().calls.clone()
    }

    fn loaded_models(&self) -> Vec<ModelId> {
        self.state.lock().unwrap().loaded_models.clone()
    }
}

impl AiProvider for FakeProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        if self.supports_lifecycle {
            ProviderKind::Lemonade
        } else {
            ProviderKind::OpenAiCompatible
        }
    }

    fn display_name(&self) -> &str {
        self.id.as_str()
    }

    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_lifecycle: self.supports_lifecycle,
            supports_catalog: false,
            supports_per_model_options: false,
            supports_hardware_telemetry: self.supports_telemetry,
        }
    }

    fn health_check(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let mut guard = state.lock().unwrap();
            guard.calls.push(LifecycleCall::HealthCheck);
            if let Some(err) = guard.health_error.clone() {
                return Err(err);
            }
            Ok(ProviderStatus {
                healthy: true,
                version: Some("2026.42.1".to_owned()),
                loaded_models: guard
                    .loaded_models
                    .iter()
                    .map(|model_id| LoadedModelInfo {
                        model_id: model_id.clone(),
                        recipe: None,
                        backend: None,
                        device: None,
                        model_type: Some("llm".to_owned()),
                    })
                    .collect(),
                max_loaded_models: guard.max_loaded_models,
            })
        })
    }

    fn list_models(
        &self,
        _filter: ModelListFilter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            Ok(state.lock().unwrap().models.clone())
        })
    }

    fn chat_stream(
        &self,
        _request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let behavior = state.lock().unwrap().stream_behavior.clone();
            match behavior {
                StreamBehavior::Empty => {
                    let stream: BoxStream<'static, Result<ChatStreamEvent, ProviderError>> =
                        Box::pin(futures_util::stream::empty());
                    Ok(stream)
                }
                StreamBehavior::Scripted(events) => {
                    let stream: BoxStream<'static, Result<ChatStreamEvent, ProviderError>> =
                        Box::pin(futures_util::stream::iter(events));
                    Ok(stream)
                }
                StreamBehavior::CancellableHold {
                    initial_chunks,
                    started_signal,
                    release_trailing,
                    trailing_chunk,
                } => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    tokio::spawn(async move {
                        for chunk in initial_chunks {
                            if tx.send(Ok(chunk)).is_err() {
                                return;
                            }
                        }
                        started_signal.notify_waiters();
                        tokio::select! {
                            () = cancel.cancelled() => {
                                let _ = tx.send(Err(ProviderError::Cancelled));
                            }
                            () = release_trailing.notified() => {
                                let _ = tx.send(Ok(ChatStreamEvent::ContentDelta(trailing_chunk)));
                                let _ = tx.send(Ok(ChatStreamEvent::Finished {
                                    finish_reason: FinishReason::Stop,
                                }));
                            }
                        }
                    });
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|item| (item, rx))
                    });
                    Ok(Box::pin(stream) as ChatEventStream)
                }
            }
        })
    }

    fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
        self.supports_lifecycle.then_some(self)
    }

    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> {
        self.supports_telemetry.then_some(self)
    }
}

impl ModelLifecycle for FakeProvider {
    fn load_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        options: LoadOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        let state = Arc::clone(&self.state);
        let model_id = model_id.clone();
        Box::pin(async move {
            let delay = state.lock().unwrap().load_delay;
            if let Some(delay) = delay {
                tokio::select! {
                    () = cancel.cancelled() => return Err(ProviderError::Cancelled),
                    () = tokio::time::sleep(delay) => {}
                }
            } else if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }

            let mut guard = state.lock().unwrap();
            guard.calls.push(LifecycleCall::Load {
                model_id: model_id.clone(),
                options,
            });
            let next_res = guard
                .load_results
                .get_mut(&model_id)
                .and_then(VecDeque::pop_front)
                .unwrap_or(Ok(()));
            if next_res.is_ok() && !guard.loaded_models.contains(&model_id) {
                guard.loaded_models.push(model_id);
            }
            next_res
        })
    }

    fn unload_model<'a>(
        &'a self,
        model_id: Option<&'a ModelId>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        let state = Arc::clone(&self.state);
        let model_id = model_id.cloned();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let mut guard = state.lock().unwrap();
            guard.calls.push(LifecycleCall::Unload {
                model_id: model_id.clone(),
            });
            if let Some(err) = guard.unload_error.clone() {
                return Err(err);
            }
            match model_id {
                Some(id) => guard.loaded_models.retain(|loaded| loaded != &id),
                None => guard.loaded_models.clear(),
            }
            Ok(())
        })
    }
}

impl HardwareTelemetry for FakeProvider {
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
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<InferenceStats>, ProviderError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let guard = state.lock().unwrap();
            if let Some(err) = guard.stats_error.clone() {
                return Err(err);
            }
            Ok(guard.inference_stats.clone())
        })
    }
}

struct FakeSettingsStore(Mutex<AppSettings>);

impl FakeSettingsStore {
    fn new(settings: AppSettings) -> Self {
        Self(Mutex::new(settings))
    }
}

impl SettingsStore for FakeSettingsStore {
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

struct FakeConversationRepo;

impl ConversationRepository for FakeConversationRepo {
    fn create_conversation(
        &self,
        _conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn get_conversation<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn update_conversation(
        &self,
        _conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_conversation<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn append_message(&self, _msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn checkpoint_message<'a>(
        &'a self,
        _message_id: &'a MessageId,
        _content: &'a str,
        _reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn finalize_message(
        &self,
        _update: kestrel_core::domain::MessageFinalize,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn reopen_stopped_message<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("fake".into())) })
    }

    fn list_active_branch<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_branch_to_message<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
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
struct FakeProviderRepo {
    configs: Mutex<Vec<ProviderConfig>>,
}

impl FakeProviderRepo {
    fn with_configs(configs: Vec<ProviderConfig>) -> Self {
        Self {
            configs: Mutex::new(configs),
        }
    }

    fn configs(&self) -> Vec<ProviderConfig> {
        self.configs.lock().unwrap().clone()
    }
}

impl ProviderRepository for FakeProviderRepo {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.configs.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }

    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut guard = self.configs.lock().unwrap();
        if let Some(existing) = guard.iter_mut().find(|p| p.id == provider.id) {
            *existing = provider;
        } else {
            guard.push(provider);
        }
        Box::pin(async { Ok(()) })
    }

    fn delete_provider<'a>(
        &'a self,
        provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.configs
            .lock()
            .unwrap()
            .retain(|p| &p.id != provider_id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct FakeSecretStore {
    secrets: Mutex<HashMap<String, String>>,
    resolve_calls: AtomicUsize,
}

impl FakeSecretStore {
    fn with_secret(key: &str, value: &str) -> Self {
        let mut map = HashMap::new();
        map.insert(key.to_owned(), value.to_owned());
        Self {
            secrets: Mutex::new(map),
            resolve_calls: AtomicUsize::new(0),
        }
    }
}

impl SecretStore for FakeSecretStore {
    fn resolve<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        self.resolve_calls.fetch_add(1, Ordering::SeqCst);
        let value = match secret_ref {
            SecretRef::Keyring(k) => self.secrets.lock().unwrap().get(k).cloned(),
            SecretRef::EnvVar(v) => self.secrets.lock().unwrap().get(v).cloned(),
            SecretRef::SessionOnly => None,
        };
        Box::pin(async move { Ok(value) })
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

type ProviderBuildFn = Box<
    dyn Fn(&ProviderConfig, Option<String>) -> Result<Arc<dyn AiProvider>, ProviderError>
        + Send
        + Sync,
>;

struct FakeProviderFactory {
    build_fn: ProviderBuildFn,
}

impl FakeProviderFactory {
    fn new<F>(f: F) -> Self
    where
        F: Fn(&ProviderConfig, Option<String>) -> Result<Arc<dyn AiProvider>, ProviderError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            build_fn: Box::new(f),
        }
    }
}

impl ProviderFactory for FakeProviderFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        (self.build_fn)(config, secret)
    }
}

fn sample_provider_config(id: &str, base_url: &str) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new(id),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Local".to_owned(),
        base_url: base_url.to_owned(),
        api_prefix: "/v1".to_owned(),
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

fn make_core_deps(
    settings: AppSettings,
    providers: Vec<ProviderConfig>,
    secrets: Arc<FakeSecretStore>,
    factory: Arc<dyn ProviderFactory>,
) -> (CoreDependencies, Arc<FakeProviderRepo>) {
    let provider_repo = Arc::new(FakeProviderRepo::with_configs(providers));
    let deps = CoreDependencies::new(
        Arc::new(FakeSettingsStore::new(settings)),
        Arc::new(FakeConversationRepo),
        provider_repo.clone(),
        secrets,
    )
    .with_provider_factory(factory);
    (deps, provider_repo)
}

#[tokio::test]
async fn single_active_auto_unload_blocks_conflicting_stream_and_unloads_when_idle() {
    let model_a = ModelId::new("model-a");
    let model_b = ModelId::new("model-b");
    let provider = FakeProvider::local(
        "lemonade-local",
        FakeProviderState {
            loaded_models: vec![model_a.clone()],
            max_loaded_models: Some(1),
            ..Default::default()
        },
    );
    let ai_provider: Arc<dyn AiProvider> = provider.clone();
    let service = ModelService::new();
    let cancel = CancellationToken::new();

    // 1. With active stream on Model A, requesting Model B fails with ActiveStreamConflict (no unload called).
    let err = service
        .ensure_model_loaded(
            &ai_provider,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            std::slice::from_ref(&model_a),
            cancel.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ModelSwitchError::ActiveStreamConflict {
            active_models: vec![model_a.clone()],
            requested: model_b.clone(),
        }
    );
    assert_eq!(provider.calls(), vec![LifecycleCall::HealthCheck]);
    assert_eq!(provider.loaded_models(), vec![model_a.clone()]);

    // 2. When idle, requesting Model B calls unload(Model A) then load(Model B).
    let outcome = service
        .ensure_model_loaded(
            &ai_provider,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ModelEnsureOutcome::Loaded {
            unloaded_models: vec![model_a.clone()],
        }
    );
    assert_eq!(provider.loaded_models(), vec![model_b.clone()]);
    assert_eq!(
        provider.calls(),
        vec![
            LifecycleCall::HealthCheck,
            LifecycleCall::HealthCheck,
            LifecycleCall::Unload {
                model_id: Some(model_a),
            },
            LifecycleCall::Load {
                model_id: model_b.clone(),
                options: LoadOptions::default(),
            },
        ]
    );

    // 3. Re-ensuring Model B while already loaded returns AlreadyReady without load/unload.
    let second = service
        .ensure_model_loaded(
            &ai_provider,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            cancel,
        )
        .await
        .unwrap();
    assert_eq!(second, ModelEnsureOutcome::AlreadyReady);
    assert_eq!(provider.calls().len(), 5);
}

#[tokio::test]
async fn failed_model_switch_attempts_to_restore_previous_model() {
    let model_a = ModelId::new("model-a");
    let model_b = ModelId::new("model-b");

    let mut load_results = HashMap::new();
    load_results.insert(
        model_b.clone(),
        VecDeque::from([
            Err(ProviderError::OutOfMemory {
                details: "insufficient VRAM".to_owned(),
            }),
            Err(ProviderError::OutOfMemory {
                details: "still OOM".to_owned(),
            }),
        ]),
    );
    load_results.insert(
        model_a.clone(),
        VecDeque::from([
            Ok(()),
            Err(ProviderError::Unreachable {
                endpoint: "http://127.0.0.1:13305".to_owned(),
                message: "server crashed".to_owned(),
            }),
        ]),
    );

    let provider = FakeProvider::local(
        "lemonade-local",
        FakeProviderState {
            loaded_models: vec![model_a.clone()],
            max_loaded_models: Some(1),
            load_results,
            ..Default::default()
        },
    );
    let ai_provider: Arc<dyn AiProvider> = provider.clone();
    let service = ModelService::new();

    // Case 1: load(B) fails with OOM; ModelService restores Model A and reports previous_restored = true.
    let err = service
        .ensure_model_loaded(
            &ai_provider,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ModelSwitchError::LoadFailed {
            target: model_b.clone(),
            cause: ProviderError::OutOfMemory {
                details: "insufficient VRAM".to_owned(),
            },
            previous_model: Some(model_a.clone()),
            previous_restored: true,
        }
    );
    assert_eq!(provider.loaded_models(), vec![model_a.clone()]);

    // Case 2: load(B) fails AND restoring Model A also fails -> previous_restored = false.
    let err2 = service
        .ensure_model_loaded(
            &ai_provider,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err2,
        ModelSwitchError::LoadFailed {
            target: model_b,
            cause: ProviderError::OutOfMemory {
                details: "still OOM".to_owned(),
            },
            previous_model: Some(model_a),
            previous_restored: false,
        }
    );
    assert!(provider.loaded_models().is_empty());
}

#[tokio::test]
async fn server_managed_manual_only_remote_and_per_provider_mutex_behave_accurately() {
    let model_a = ModelId::new("model-a");
    let model_b = ModelId::new("model-b");
    let service = ModelService::new();

    // Remote provider with as_model_lifecycle() == None returns AlreadyReady without health_check.
    let remote = FakeProvider::remote("openai-remote", FakeProviderState::default());
    let remote_arc: Arc<dyn AiProvider> = remote.clone();
    let remote_res = service
        .ensure_model_loaded(
            &remote_arc,
            &model_a,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(remote_res, ModelEnsureOutcome::AlreadyReady);
    assert!(remote.calls().is_empty());

    // ManualOnly refuses implicit load when unloaded, allows when loaded, and explicit load_model works.
    let manual = FakeProvider::local(
        "lemonade-manual",
        FakeProviderState {
            loaded_models: vec![model_a.clone()],
            max_loaded_models: Some(2),
            ..Default::default()
        },
    );
    let manual_arc: Arc<dyn AiProvider> = manual.clone();
    let already = service
        .ensure_model_loaded(
            &manual_arc,
            &model_a,
            LoadOptions::default(),
            ModelLoadPolicy::ManualOnly,
            true,
            &[],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(already, ModelEnsureOutcome::AlreadyReady);

    let manual_err = service
        .ensure_model_loaded(
            &manual_arc,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::ManualOnly,
            true,
            &[],
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        manual_err,
        ModelSwitchError::ManualLoadRequired {
            model_id: model_b.clone()
        }
    );

    let explicit_load = service
        .load_model(
            &manual_arc,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::ManualOnly,
            false,
            &[],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        explicit_load,
        ModelEnsureOutcome::Loaded {
            unloaded_models: Vec::new(),
        }
    );

    // ServerManaged skips client auto-unload when capacity allows, and respects active conflict when max == 1.
    let server_managed = FakeProvider::local(
        "lemonade-server-managed",
        FakeProviderState {
            loaded_models: vec![model_a.clone()],
            max_loaded_models: Some(2),
            ..Default::default()
        },
    );
    let sm_arc: Arc<dyn AiProvider> = server_managed.clone();
    let sm_res = service
        .ensure_model_loaded(
            &sm_arc,
            &model_b,
            LoadOptions::default(),
            ModelLoadPolicy::ServerManaged,
            true,
            std::slice::from_ref(&model_a),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        sm_res,
        ModelEnsureOutcome::Loaded {
            unloaded_models: Vec::new(),
        }
    );
    assert!(
        !server_managed
            .calls()
            .iter()
            .any(|c| matches!(c, LifecycleCall::Unload { .. }))
    );

    // Explicit unload refuses active streaming model.
    let unload_err = service
        .unload_model(
            &sm_arc,
            Some(&model_a),
            std::slice::from_ref(&model_a),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        unload_err,
        ModelSwitchError::UnloadConflict { .. }
    ));

    // Per-provider lock on provider-slow does NOT block unrelated provider-fast.
    let slow = FakeProvider::local(
        "provider-slow",
        FakeProviderState {
            load_delay: Some(Duration::from_millis(250)),
            ..Default::default()
        },
    );
    let fast = FakeProvider::local("provider-fast", FakeProviderState::default());
    let slow_arc: Arc<dyn AiProvider> = slow;
    let fast_arc: Arc<dyn AiProvider> = fast;

    let svc_slow = service.clone();
    let slow_task = tokio::spawn(async move {
        svc_slow
            .ensure_model_loaded(
                &slow_arc,
                &ModelId::new("slow-model"),
                LoadOptions::default(),
                ModelLoadPolicy::SingleActiveAutoUnload,
                true,
                &[],
                CancellationToken::new(),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let fast_res = tokio::time::timeout(
        Duration::from_millis(80),
        service.ensure_model_loaded(
            &fast_arc,
            &ModelId::new("fast-model"),
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            CancellationToken::new(),
        ),
    )
    .await
    .expect("unrelated provider must not be blocked by slow provider's mutex")
    .unwrap();
    assert_eq!(
        fast_res,
        ModelEnsureOutcome::Loaded {
            unloaded_models: Vec::new()
        }
    );
    slow_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn streaming_quick_prompt_flushes_deltas_before_completion_and_handles_cancel() {
    let provider_id = ProviderId::new("lemonade-local");
    let model_id = ModelId::new("qwen3-4b");

    // 1. Complete stream: GenerationStarted -> coalesced deltas -> GenerationCompleted -> GenerationStatsUpdated.
    let complete_provider = FakeProvider::local(
        provider_id.as_str(),
        FakeProviderState {
            loaded_models: vec![model_id.clone()],
            inference_stats: Some(InferenceStats {
                prompt_tokens: Some(12),
                completion_tokens: Some(8),
                tokens_per_second: Some(42.5),
                time_to_first_token_ms: Some(110.0),
            }),
            stream_behavior: StreamBehavior::Scripted(vec![
                Ok(ChatStreamEvent::ReasoningDelta("thinking...".to_owned())),
                Ok(ChatStreamEvent::ContentDelta("Hello ".to_owned())),
                Ok(ChatStreamEvent::ContentDelta("world!".to_owned())),
                Ok(ChatStreamEvent::Usage(TokenUsage {
                    prompt_tokens: Some(12),
                    completion_tokens: Some(8),
                    total_tokens: Some(20),
                    tokens_per_second: Some(40.0),
                })),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]),
            ..Default::default()
        },
    );

    let p_clone = complete_provider.clone();
    let factory = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(p_clone.clone() as Arc<dyn AiProvider>)
    }));
    let (deps, _) = make_core_deps(
        AppSettings::default(),
        vec![sample_provider_config(
            provider_id.as_str(),
            "http://127.0.0.1:13305",
        )],
        Arc::new(FakeSecretStore::default()),
        factory,
    );
    let repaint = Arc::new(CountingRepaint::default());
    let (mut handle, join_handle) = AppCore::spawn(deps, repaint);

    let conv_done = ConversationId::new("conv-done");
    handle
        .send_command(AppCommand::SendQuickPrompt {
            conversation_id: conv_done.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            prompt: "hi".to_owned(),
        })
        .unwrap();

    let mut started_msg_id = None;
    let mut completed = false;
    let mut stats_received = None;
    let mut observed_content = String::new();
    let mut observed_reasoning = String::new();
    let mut terminal_events = Vec::new();

    tokio::time::timeout(Duration::from_secs(2), async {
        while !(completed && stats_received.is_some()) {
            let (deltas, controls) = handle.poll_frame_updates();
            for delta in deltas {
                observed_content.push_str(&delta.content_append);
                observed_reasoning.push_str(&delta.reasoning_append);
            }
            for evt in controls {
                match evt {
                    ControlEvent::GenerationStarted {
                        conversation_id,
                        message_id,
                        provider_id: pid,
                        model_id: mid,
                    } => {
                        assert_eq!(conversation_id, conv_done);
                        assert_eq!(pid, provider_id);
                        assert_eq!(mid, model_id);
                        started_msg_id = Some(message_id);
                    }
                    ControlEvent::GenerationCompleted {
                        conversation_id,
                        message_id,
                    } => {
                        assert_eq!(conversation_id, conv_done);
                        assert_eq!(Some(&message_id), started_msg_id.as_ref());
                        // All deltas MUST already be visible before or at GenerationCompleted!
                        assert_eq!(observed_content, "Hello world!");
                        assert_eq!(observed_reasoning, "thinking...");
                        completed = true;
                        terminal_events.push("completed");
                    }
                    ControlEvent::GenerationStopped { .. } => {
                        terminal_events.push("stopped");
                    }
                    ControlEvent::GenerationFailed { .. } => {
                        terminal_events.push("failed");
                    }
                    ControlEvent::GenerationStatsUpdated {
                        conversation_id,
                        message_id,
                        stats,
                    } => {
                        assert!(completed, "stats must arrive after GenerationCompleted");
                        assert_eq!(conversation_id, conv_done);
                        assert_eq!(Some(&message_id), started_msg_id.as_ref());
                        stats_received = Some(stats);
                    }
                    other => panic!("unexpected control event: {other:?}"),
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    assert_eq!(terminal_events, vec!["completed"]);
    assert_eq!(
        stats_received.unwrap(),
        InferenceStats {
            prompt_tokens: Some(12),
            completion_tokens: Some(8),
            tokens_per_second: Some(42.5),
            time_to_first_token_ms: Some(110.0),
        }
    );

    // 2. Mid-stream CancelGeneration: aborts promptly, partial deltas flush strictly before GenerationStopped,
    //    and GenerationCompleted is NEVER emitted.
    let started_signal = Arc::new(Notify::new());
    let release_trailing = Arc::new(Notify::new());
    let cancel_provider = FakeProvider::local(
        provider_id.as_str(),
        FakeProviderState {
            loaded_models: vec![model_id.clone()],
            stream_behavior: StreamBehavior::CancellableHold {
                initial_chunks: vec![
                    ChatStreamEvent::ReasoningDelta("part-r".to_owned()),
                    ChatStreamEvent::ContentDelta("partial ".to_owned()),
                ],
                started_signal: Arc::clone(&started_signal),
                release_trailing: Arc::clone(&release_trailing),
                trailing_chunk: "MUST_NOT_APPEAR".to_owned(),
            },
            ..Default::default()
        },
    );
    let cp_clone = cancel_provider.clone();
    let factory2 = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(cp_clone.clone() as Arc<dyn AiProvider>)
    }));
    let (deps2, _) = make_core_deps(
        AppSettings::default(),
        vec![sample_provider_config(
            provider_id.as_str(),
            "http://127.0.0.1:13305",
        )],
        Arc::new(FakeSecretStore::default()),
        factory2,
    );
    let (mut handle2, join_handle2) = AppCore::spawn(deps2, Arc::new(CountingRepaint::default()));

    let conv_cancel = ConversationId::new("conv-cancel");
    let started_wait = started_signal.notified();
    handle2
        .send_command(AppCommand::SendQuickPrompt {
            conversation_id: conv_cancel.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            prompt: "cancel me".to_owned(),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), started_wait)
        .await
        .unwrap();
    // Allow chunk delivery to coalescer before cancelling.
    tokio::time::sleep(Duration::from_millis(15)).await;

    handle2
        .send_command(AppCommand::CancelGeneration {
            conversation_id: conv_cancel.clone(),
        })
        .unwrap();

    // Even if trailing chunk notifies shortly after, it must never reach UI or emit GenerationCompleted.
    release_trailing.notify_waiters();

    let mut cancel_content = String::new();
    let mut cancel_reasoning = String::new();
    let mut cancel_terminals = Vec::new();
    let mut cancel_started_id = None;

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let (deltas, controls) = handle2.poll_frame_updates();
            for delta in deltas {
                cancel_content.push_str(&delta.content_append);
                cancel_reasoning.push_str(&delta.reasoning_append);
            }
            for evt in controls {
                match evt {
                    ControlEvent::GenerationStarted { message_id, .. } => {
                        cancel_started_id = Some(message_id);
                    }
                    ControlEvent::GenerationStopped {
                        conversation_id,
                        message_id,
                    } => {
                        assert_eq!(conversation_id, conv_cancel);
                        assert_eq!(Some(&message_id), cancel_started_id.as_ref());
                        assert_eq!(cancel_content, "partial ");
                        assert_eq!(cancel_reasoning, "part-r");
                        cancel_terminals.push("stopped");
                    }
                    ControlEvent::GenerationCompleted { .. } => {
                        cancel_terminals.push("completed");
                    }
                    ControlEvent::GenerationFailed { .. } => {
                        cancel_terminals.push("failed");
                    }
                    _ => {}
                }
            }
            if !cancel_terminals.is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    // Give a brief window to ensure no duplicate terminal event arrives afterwards.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let (extra_deltas, extra_controls) = handle2.poll_frame_updates();
    assert!(extra_deltas.is_empty());
    assert!(extra_controls.is_empty());
    assert_eq!(cancel_terminals, vec!["stopped"]);

    handle.send_command(AppCommand::Shutdown).unwrap();
    handle2.send_command(AppCommand::Shutdown).unwrap();
    join_handle.await.unwrap();
    join_handle2.await.unwrap();
}

#[tokio::test]
async fn offline_provider_probe_and_update_config_keep_core_responsive() {
    let provider_id = ProviderId::new("lemonade-local");
    let reachable_flag = Arc::new(AtomicBool::new(false));
    let secret_seen = Arc::new(Mutex::new(None::<String>));

    let flag_clone = Arc::clone(&reachable_flag);
    let secret_seen_clone = Arc::clone(&secret_seen);
    let factory = Arc::new(FakeProviderFactory::new(move |cfg, secret| {
        *secret_seen_clone.lock().unwrap() = secret;
        let is_reachable = flag_clone.load(Ordering::SeqCst);
        let state = if is_reachable {
            FakeProviderState {
                models: vec![ModelInfo {
                    id: ModelId::new("qwen3-4b"),
                    provider_id: cfg.id.clone(),
                    display_name: "Qwen3 4B".to_owned(),
                    recipe: None,
                    backend: None,
                    size_bytes: Some(2_000_000_000),
                    downloaded: true,
                    loaded: false,
                    labels: vec!["reasoning".to_owned()],
                    capabilities: ModelCapabilities::default(),
                }],
                ..Default::default()
            }
        } else {
            FakeProviderState {
                health_error: Some(ProviderError::Unreachable {
                    endpoint: cfg.base_url.clone(),
                    message: "connection refused".to_owned(),
                }),
                ..Default::default()
            }
        };
        Ok(FakeProvider::local(cfg.id.as_str(), state) as Arc<dyn AiProvider>)
    }));

    let initial_cfg = sample_provider_config(provider_id.as_str(), "http://127.0.0.1:13305");
    let secrets = Arc::new(FakeSecretStore::with_secret(
        "lemonade-key",
        "super-secret-token",
    ));
    let (deps, repo) = make_core_deps(
        AppSettings::default(),
        vec![initial_cfg.clone()],
        secrets.clone(),
        factory,
    );

    let (mut handle, join_handle) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));

    // 1. Offline probe emits ProviderHealthUpdated(Err(...)) with unreachable_hint cleanly without crashing.
    handle
        .send_command(AppCommand::ProbeProvider {
            provider_id: provider_id.clone(),
        })
        .unwrap();
    let probe_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    match probe_evt {
        ControlEvent::ProviderHealthUpdated {
            provider_id: pid,
            status: Err(msg),
            unreachable_hint,
        } => {
            assert_eq!(pid, provider_id);
            assert!(msg.contains("connection refused"));
            assert!(
                unreachable_hint
                    .as_deref()
                    .is_some_and(|hint| hint.contains("lemond")),
                "expected lemond startup hint, got {unreachable_hint:?}"
            );
        }
        other => panic!("expected ProviderHealthUpdated(Err), got {other:?}"),
    }

    // 1b. Non-unreachable error (Unauthorized) keeps unreachable_hint as None.
    let auth_provider = FakeProvider::local(
        "auth-err",
        FakeProviderState {
            health_error: Some(ProviderError::Unauthorized { status: 401 }),
            ..Default::default()
        },
    );
    let auth_clone = auth_provider.clone();
    let auth_factory = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(auth_clone.clone() as Arc<dyn AiProvider>)
    }));
    let (auth_deps, _) = make_core_deps(
        AppSettings::default(),
        vec![sample_provider_config(
            "auth-err",
            "https://api.example.com",
        )],
        Arc::new(FakeSecretStore::default()),
        auth_factory,
    );
    let (mut auth_handle, auth_join) =
        AppCore::spawn(auth_deps, Arc::new(CountingRepaint::default()));
    auth_handle
        .send_command(AppCommand::ProbeProvider {
            provider_id: ProviderId::new("auth-err"),
        })
        .unwrap();
    let auth_probe = tokio::time::timeout(Duration::from_secs(1), auth_handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        auth_probe,
        ControlEvent::ProviderHealthUpdated {
            status: Err(_),
            unreachable_hint: None,
            ..
        }
    ));
    auth_handle.send_command(AppCommand::Shutdown).unwrap();
    auth_join.await.unwrap();

    // 2. Flip server reachable, UpdateProviderConfig with secret ref, verify persistence + secret resolve + save event + non-blocking probe.
    reachable_flag.store(true, Ordering::SeqCst);
    let mut updated_cfg = initial_cfg;
    updated_cfg.base_url = "http://127.0.0.1:13306".to_owned();
    updated_cfg.api_key_ref = Some(SecretRef::Keyring("lemonade-key".to_owned()));
    handle
        .send_command(AppCommand::UpdateProviderConfig(updated_cfg.clone()))
        .unwrap();

    let saved_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved_evt,
        ControlEvent::ProviderConfigSaved(updated_cfg.clone())
    );

    let probe_after_save = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        probe_after_save,
        ControlEvent::ProviderHealthUpdated {
            provider_id: ref pid,
            status: Ok(ref status),
            unreachable_hint: None,
        } if pid == &provider_id && status.healthy
    ));
    assert_eq!(
        secret_seen.lock().unwrap().as_deref(),
        Some("super-secret-token")
    );
    assert_eq!(repo.configs(), vec![updated_cfg]);

    // 3. RefreshModels on rebuilt provider returns models.
    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: provider_id.clone(),
            filter: ModelListFilter::InstalledOnly,
        })
        .unwrap();
    let models_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        models_evt,
        ControlEvent::ModelsListed {
            provider_id: ref pid,
            ref models,
        } if pid == &provider_id && models.len() == 1 && models[0].id.as_str() == "qwen3-4b"
    ));

    handle.send_command(AppCommand::Shutdown).unwrap();
    let shutdown_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shutdown_evt, ControlEvent::ShutdownComplete);
    join_handle.await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_and_drains_active_stream_before_shutdown_complete() {
    let provider_id = ProviderId::new("lemonade-local");
    let model_id = ModelId::new("model-a");
    let started_signal = Arc::new(Notify::new());
    let release_trailing = Arc::new(Notify::new());

    let provider = FakeProvider::local(
        provider_id.as_str(),
        FakeProviderState {
            loaded_models: vec![model_id.clone()],
            stream_behavior: StreamBehavior::CancellableHold {
                initial_chunks: vec![ChatStreamEvent::ContentDelta("hello ".to_owned())],
                started_signal: Arc::clone(&started_signal),
                release_trailing: Arc::clone(&release_trailing),
                trailing_chunk: "after-shutdown".to_owned(),
            },
            ..Default::default()
        },
    );
    let p_clone = provider.clone();
    let factory = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(p_clone.clone() as Arc<dyn AiProvider>)
    }));
    let (deps, _) = make_core_deps(
        AppSettings::default(),
        vec![sample_provider_config(
            provider_id.as_str(),
            "http://127.0.0.1:13305",
        )],
        Arc::new(FakeSecretStore::default()),
        factory,
    );

    let (mut handle, join_handle) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    let conv_id = ConversationId::new("conv-active");
    let wait_started = started_signal.notified();
    handle
        .send_command(AppCommand::SendQuickPrompt {
            conversation_id: conv_id.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            prompt: "stream".to_owned(),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), wait_started)
        .await
        .unwrap();

    // Conflicting LoadModel for model-b must fail cleanly while conv_id is actively streaming on model-a.
    handle
        .send_command(AppCommand::LoadModel {
            provider_id: provider_id.clone(),
            model_id: ModelId::new("model-b"),
            options: LoadOptions::default(),
        })
        .unwrap();

    // Now issue Shutdown while stream is active; must emit GenerationStopped BEFORE ShutdownComplete.
    handle.send_command(AppCommand::Shutdown).unwrap();

    let mut events = Vec::new();
    tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(evt) = handle.recv_control().await {
            let is_shutdown = matches!(evt, ControlEvent::ShutdownComplete);
            events.push(evt);
            if is_shutdown {
                break;
            }
        }
    })
    .await
    .unwrap();

    let stopped_idx = events
        .iter()
        .position(|e| matches!(e, ControlEvent::GenerationStopped { .. }))
        .expect("active stream must emit GenerationStopped on Shutdown");
    let shutdown_idx = events
        .iter()
        .position(|e| matches!(e, ControlEvent::ShutdownComplete))
        .expect("ShutdownComplete must be emitted");
    assert!(
        stopped_idx < shutdown_idx,
        "GenerationStopped must arrive strictly before ShutdownComplete"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ControlEvent::GenerationCompleted { .. }))
    );

    join_handle.await.unwrap();
}

#[tokio::test]
async fn streaming_quick_prompt_falls_back_to_sse_usage_when_hardware_telemetry_unavailable() {
    let provider_id = ProviderId::new("openai-remote");
    let model_id = ModelId::new("gpt-4o-mini");

    let remote_provider = FakeProvider::remote(
        provider_id.as_str(),
        FakeProviderState {
            stream_behavior: StreamBehavior::Scripted(vec![
                Ok(ChatStreamEvent::ContentDelta("Remote ok".to_owned())),
                Ok(ChatStreamEvent::Usage(TokenUsage {
                    prompt_tokens: Some(9),
                    completion_tokens: Some(4),
                    total_tokens: Some(13),
                    tokens_per_second: Some(33.3),
                })),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]),
            ..Default::default()
        },
    );
    let p_clone = remote_provider.clone();
    let factory = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(p_clone.clone() as Arc<dyn AiProvider>)
    }));

    let mut cfg = sample_provider_config(provider_id.as_str(), "https://api.example.com");
    cfg.kind = ProviderKind::OpenAiCompatible;
    let (deps, _) = make_core_deps(
        AppSettings::default(),
        vec![cfg],
        Arc::new(FakeSecretStore::default()),
        factory,
    );

    let (mut handle, join_handle) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    let conv_id = ConversationId::new("conv-remote");
    handle
        .send_command(AppCommand::SendQuickPrompt {
            conversation_id: conv_id.clone(),
            provider_id,
            model_id,
            prompt: "hello".to_owned(),
        })
        .unwrap();

    let mut saw_completed = false;
    let mut stats = None;
    let mut text = String::new();
    tokio::time::timeout(Duration::from_secs(1), async {
        while stats.is_none() {
            let (deltas, controls) = handle.poll_frame_updates();
            for d in deltas {
                text.push_str(&d.content_append);
            }
            for evt in controls {
                match evt {
                    ControlEvent::GenerationCompleted { .. } => {
                        assert_eq!(text, "Remote ok");
                        saw_completed = true;
                    }
                    ControlEvent::GenerationStatsUpdated { stats: s, .. } => {
                        assert!(saw_completed);
                        stats = Some(s);
                    }
                    _ => {}
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    assert_eq!(
        stats.unwrap(),
        InferenceStats {
            prompt_tokens: Some(9),
            completion_tokens: Some(4),
            tokens_per_second: Some(33.3),
            time_to_first_token_ms: None,
        }
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join_handle.await.unwrap();
}

#[tokio::test]
async fn app_core_manual_only_explicit_load_unload_and_disable_provider_lifecycle() {
    let provider_id = ProviderId::new("lemonade-local");
    let model_id = ModelId::new("qwen3-4b");

    let provider = FakeProvider::local(provider_id.as_str(), FakeProviderState::default());
    let p_clone = provider.clone();
    let factory = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(p_clone.clone() as Arc<dyn AiProvider>)
    }));
    let initial_cfg = sample_provider_config(provider_id.as_str(), "http://127.0.0.1:13305");
    let settings = AppSettings {
        model_load_policy: ModelLoadPolicy::ManualOnly,
        ..Default::default()
    };
    let (deps, repo) = make_core_deps(
        settings,
        vec![initial_cfg.clone()],
        Arc::new(FakeSecretStore::default()),
        factory,
    );
    let (mut handle, join_handle) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));

    // 1. Implicit SendQuickPrompt fails under ManualOnly when model is unloaded.
    handle
        .send_command(AppCommand::SendQuickPrompt {
            conversation_id: ConversationId::new("conv-manual"),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            prompt: "hi".to_owned(),
        })
        .unwrap();

    let mut failed_msg = None;
    tokio::time::timeout(Duration::from_secs(1), async {
        while failed_msg.is_none() {
            if let Some(ControlEvent::GenerationFailed { error, .. }) = handle.recv_control().await
            {
                failed_msg = Some(error);
            }
        }
    })
    .await
    .unwrap();
    assert!(failed_msg.unwrap().contains("Manual-Only"));

    // 2. Explicit LoadModel succeeds under ManualOnly, then UnloadModel succeeds.
    handle
        .send_command(AppCommand::LoadModel {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            options: LoadOptions::default(),
        })
        .unwrap();
    let mut loaded_done = false;
    tokio::time::timeout(Duration::from_secs(1), async {
        while !loaded_done {
            if let Some(ControlEvent::ModelLoadStateChanged {
                state: ModelLoadState::Loaded,
                ..
            }) = handle.recv_control().await
            {
                loaded_done = true;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(provider.loaded_models(), vec![model_id.clone()]);

    handle
        .send_command(AppCommand::UnloadModel {
            provider_id: provider_id.clone(),
            model_id: Some(model_id),
        })
        .unwrap();
    let mut unloaded_done = false;
    tokio::time::timeout(Duration::from_secs(1), async {
        while !unloaded_done {
            if let Some(ControlEvent::ModelLoadStateChanged {
                state: ModelLoadState::Unloaded,
                ..
            }) = handle.recv_control().await
            {
                unloaded_done = true;
            }
        }
    })
    .await
    .unwrap();
    assert!(provider.loaded_models().is_empty());

    // 3. Invalid empty base_url emits ErrorBanner without overwriting repo config.
    let mut invalid_cfg = initial_cfg.clone();
    invalid_cfg.base_url = "   ".to_owned();
    handle
        .send_command(AppCommand::UpdateProviderConfig(invalid_cfg))
        .unwrap();
    let invalid_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(invalid_evt, ControlEvent::ErrorBanner(_)));
    assert_eq!(repo.configs(), vec![initial_cfg.clone()]);

    // 4. Disabling provider removes it from active registry so ProbeProvider reports Err.
    let mut disabled_cfg = initial_cfg;
    disabled_cfg.enabled = false;
    handle
        .send_command(AppCommand::UpdateProviderConfig(disabled_cfg.clone()))
        .unwrap();
    let saved_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_evt, ControlEvent::ProviderConfigSaved(disabled_cfg));

    handle
        .send_command(AppCommand::ProbeProvider {
            provider_id: provider_id.clone(),
        })
        .unwrap();
    let probe_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        probe_evt,
        ControlEvent::ProviderHealthUpdated {
            provider_id: ref pid,
            status: Err(_),
            unreachable_hint: None,
        } if pid == &provider_id
    ));

    handle.send_command(AppCommand::Shutdown).unwrap();
    join_handle.await.unwrap();
}

#[tokio::test]
async fn consecutive_quick_prompts_and_unload_immediately_after_terminal_event_never_race() {
    let provider_id = ProviderId::new("lemonade-local");
    let model_id = ModelId::new("qwen3-4b");

    let provider = FakeProvider::local(
        provider_id.as_str(),
        FakeProviderState {
            loaded_models: vec![model_id.clone()],
            stream_behavior: StreamBehavior::Scripted(vec![
                Ok(ChatStreamEvent::ContentDelta("ok".to_owned())),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]),
            ..Default::default()
        },
    );
    let p_clone = provider.clone();
    let factory = Arc::new(FakeProviderFactory::new(move |_cfg, _secret| {
        Ok(p_clone.clone() as Arc<dyn AiProvider>)
    }));
    let (deps, _) = make_core_deps(
        AppSettings::default(),
        vec![sample_provider_config(
            provider_id.as_str(),
            "http://127.0.0.1:13305",
        )],
        Arc::new(FakeSecretStore::default()),
        factory,
    );
    let (mut handle, join_handle) = AppCore::spawn(deps, Arc::new(CountingRepaint::default()));
    let conv_id = ConversationId::new("quick-chat-reused");

    // Repeatedly dispatch the next SendQuickPrompt on the same ConversationId immediately upon
    // observing GenerationCompleted — ActiveStreamGuard must already be released before emission.
    for turn in 0..20 {
        handle
            .send_command(AppCommand::SendQuickPrompt {
                conversation_id: conv_id.clone(),
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                prompt: format!("turn-{turn}"),
            })
            .unwrap();

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match handle.recv_control().await.unwrap() {
                    ControlEvent::GenerationStarted { .. } => {}
                    ControlEvent::GenerationCompleted { .. } => break,
                    ControlEvent::ErrorBanner(err) => {
                        panic!("unexpected ErrorBanner on turn {turn}: {err}");
                    }
                    other => panic!("unexpected event on turn {turn}: {other:?}"),
                }
            }
        })
        .await
        .unwrap();
    }

    // Immediately unload the model right after GenerationCompleted — must not hit UnloadConflict.
    handle
        .send_command(AppCommand::UnloadModel {
            provider_id: provider_id.clone(),
            model_id: Some(model_id.clone()),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            match handle.recv_control().await.unwrap() {
                ControlEvent::ModelLoadStateChanged {
                    state: ModelLoadState::Unloading,
                    ..
                } => {}
                ControlEvent::ModelLoadStateChanged {
                    state: ModelLoadState::Unloaded,
                    ..
                } => break,
                ControlEvent::ModelLoadStateChanged {
                    state: ModelLoadState::Failed(err),
                    ..
                } => panic!("unexpected unload conflict after GenerationCompleted: {err}"),
                other => panic!("unexpected event during unload: {other:?}"),
            }
        }
    })
    .await
    .unwrap();

    // Also verify immediate UnloadModel right after GenerationStopped (mid-stream cancel).
    let started_signal = Arc::new(Notify::new());
    let release_trailing = Arc::new(Notify::new());
    {
        let mut guard = provider.state.lock().unwrap();
        guard.loaded_models = vec![model_id.clone()];
        guard.stream_behavior = StreamBehavior::CancellableHold {
            initial_chunks: vec![ChatStreamEvent::ContentDelta("part".to_owned())],
            started_signal: Arc::clone(&started_signal),
            release_trailing: Arc::clone(&release_trailing),
            trailing_chunk: "ignored".to_owned(),
        };
    }

    let wait_started = started_signal.notified();
    handle
        .send_command(AppCommand::SendQuickPrompt {
            conversation_id: conv_id.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            prompt: "cancel-then-unload".to_owned(),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), wait_started)
        .await
        .unwrap();
    handle
        .send_command(AppCommand::CancelGeneration {
            conversation_id: conv_id,
        })
        .unwrap();

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            match handle.recv_control().await.unwrap() {
                ControlEvent::GenerationStarted { .. } => {}
                ControlEvent::GenerationStopped { .. } => break,
                other => panic!("unexpected event waiting for GenerationStopped: {other:?}"),
            }
        }
    })
    .await
    .unwrap();

    handle
        .send_command(AppCommand::UnloadModel {
            provider_id,
            model_id: Some(model_id),
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            match handle.recv_control().await.unwrap() {
                ControlEvent::ModelLoadStateChanged {
                    state: ModelLoadState::Unloading,
                    ..
                } => {}
                ControlEvent::ModelLoadStateChanged {
                    state: ModelLoadState::Unloaded,
                    ..
                } => break,
                ControlEvent::ModelLoadStateChanged {
                    state: ModelLoadState::Failed(err),
                    ..
                } => panic!("unexpected unload conflict after GenerationStopped: {err}"),
                other => panic!("unexpected event during unload after stop: {other:?}"),
            }
        }
    })
    .await
    .unwrap();

    handle.send_command(AppCommand::Shutdown).unwrap();
    join_handle.await.unwrap();
}
