use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kestrel_core::domain::{
    AppSettings, BackendDescriptor, BackendId, CapabilitySupport, ChatRequest, ChatStreamEvent,
    ConversationId, ConversationRecord, ConversationSummary, DownloadAction, DownloadInfo,
    GpuDeviceInfo, InferenceStats, LoadOptions, LoadedModelInfo, Message, MessageFinalize,
    MessageId, ModelCapabilities, ModelCapabilityOverrides, ModelId, ModelInfo, ModelListFilter,
    ModelLoadOptions, ModelLoadState, ModelServerOptions, ModelUserSettings, ProviderCapabilities,
    ProviderConfig, ProviderId, ProviderKind, ProviderStatus, PullProgressEvent, PullRequest,
    RecipeBackends, RecipeId, SamplingParams, SearchHit, SecretRef, StorageInfo, SystemInfo,
    SystemStats,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, HardwareTelemetry, ModelCatalog, ModelLifecycle, ModelOptions,
    ProviderFactory, PullProgressStream,
};
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct MemSettings(Mutex<AppSettings>);
impl SettingsStore for MemSettings {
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
struct MemConversations(Mutex<HashMap<ConversationId, (ConversationRecord, Vec<Message>)>>);
impl ConversationRepository for MemConversations {
    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        let list = self
            .0
            .lock()
            .unwrap()
            .values()
            .map(|(c, _)| ConversationSummary {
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
        Box::pin(async move { Ok(list) })
    }
    fn get_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let found = self
            .0
            .lock()
            .unwrap()
            .get(conversation_id)
            .map(|(c, _)| c.clone());
        Box::pin(async move { Ok(found) })
    }
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0
            .lock()
            .unwrap()
            .insert(conv.id.clone(), (conv, Vec::new()));
        Box::pin(async { Ok(()) })
    }
    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        if let Some((existing, _)) = self.0.lock().unwrap().get_mut(&conv.id) {
            *existing = conv;
        }
        Box::pin(async { Ok(()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().remove(conversation_id);
        Box::pin(async { Ok(()) })
    }
    fn list_active_branch<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let msgs = self
            .0
            .lock()
            .unwrap()
            .get(conversation_id)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        Box::pin(async move { Ok(msgs) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        self.list_active_branch(conversation_id)
    }
    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        if let Some((conv, msgs)) = self.0.lock().unwrap().get_mut(&msg.conversation_id) {
            conv.active_leaf_message_id = Some(msg.id.clone());
            msgs.push(msg);
        }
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
        _update: MessageFinalize,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("unused".into())) })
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

struct MemProviders(Mutex<Vec<ProviderConfig>>);
impl ProviderRepository for MemProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_provider(&self, config: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        if let Some(p) = g.iter_mut().find(|p| p.id == config.id) {
            *p = config;
        } else {
            g.push(config);
        }
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|p| &p.id != id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemModelSettings(Mutex<HashMap<(ProviderId, ModelId), ModelUserSettings>>);
impl ModelSettingsRepository for MemModelSettings {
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
    fn delete_model_settings<'a>(
        &'a self,
        provider_id: &'a ProviderId,
        model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0
            .lock()
            .unwrap()
            .remove(&(provider_id.clone(), model_id.clone()));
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

struct FakeM4Provider {
    id: ProviderId,
    models: Mutex<Vec<ModelInfo>>,
    loaded: Mutex<Vec<ModelId>>,
    pull_channels: Mutex<VecDeque<mpsc::Receiver<Result<PullProgressEvent, ProviderError>>>>,
    chat_channels: Mutex<VecDeque<mpsc::Receiver<Result<ChatStreamEvent, ProviderError>>>>,
    deleted_models: Mutex<Vec<ModelId>>,
    unloaded_models: Mutex<Vec<Option<ModelId>>>,
    lifecycle_ops: Mutex<Vec<String>>,
    fail_next_unload: Mutex<Option<String>>,
    fail_next_save_options: Mutex<Option<String>>,
    controlled_downloads: Mutex<Vec<(String, DownloadAction)>>,
    saved_server_options: Mutex<Vec<(ModelId, ModelLoadOptions)>>,
    system_info_calls: AtomicUsize,
    system_stats_calls: AtomicUsize,
}

impl FakeM4Provider {
    fn new(models: Vec<ModelInfo>, loaded: Vec<ModelId>) -> Self {
        Self {
            id: ProviderId::new("lemonade-local"),
            models: Mutex::new(models),
            loaded: Mutex::new(loaded),
            pull_channels: Mutex::new(VecDeque::new()),
            chat_channels: Mutex::new(VecDeque::new()),
            deleted_models: Mutex::new(Vec::new()),
            unloaded_models: Mutex::new(Vec::new()),
            lifecycle_ops: Mutex::new(Vec::new()),
            fail_next_unload: Mutex::new(None),
            fail_next_save_options: Mutex::new(None),
            controlled_downloads: Mutex::new(Vec::new()),
            saved_server_options: Mutex::new(Vec::new()),
            system_info_calls: AtomicUsize::new(0),
            system_stats_calls: AtomicUsize::new(0),
        }
    }

    fn push_pull_channel(&self, rx: mpsc::Receiver<Result<PullProgressEvent, ProviderError>>) {
        self.pull_channels.lock().unwrap().push_back(rx);
    }

    fn push_chat_channel(&self, rx: mpsc::Receiver<Result<ChatStreamEvent, ProviderError>>) {
        self.chat_channels.lock().unwrap().push_back(rx);
    }
}

impl AiProvider for FakeM4Provider {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }
    fn display_name(&self) -> &str {
        "Lemonade (Fake)"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_lifecycle: true,
            supports_catalog: true,
            supports_per_model_options: true,
            supports_hardware_telemetry: true,
        }
    }
    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        let loaded_models = self
            .loaded
            .lock()
            .unwrap()
            .iter()
            .map(|id| LoadedModelInfo {
                model_id: id.clone(),
                recipe: Some(RecipeId::new("llamacpp")),
                backend: Some(BackendId::new("vulkan")),
                device: Some("gpu".into()),
                model_type: Some("llm".into()),
            })
            .collect();
        Box::pin(async move {
            Ok(ProviderStatus {
                healthy: true,
                version: Some("2026.42.1".into()),
                loaded_models,
                max_loaded_models: Some(1),
            })
        })
    }
    fn list_models(
        &self,
        filter: ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        let loaded = self.loaded.lock().unwrap().clone();
        let mut models = self.models.lock().unwrap().clone();
        for m in &mut models {
            m.loaded = loaded.contains(&m.id);
        }
        if matches!(filter, ModelListFilter::InstalledOnly) {
            models.retain(|m| m.downloaded);
        }
        Box::pin(async move { Ok(models) })
    }
    fn chat_stream(
        &self,
        _request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let rx = self.chat_channels.lock().unwrap().pop_front();
        Box::pin(async move {
            let Some(rx) = rx else {
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: "no chat channel scripted".into(),
                });
            };
            let stream =
                futures_util::stream::unfold((rx, cancel), |(mut rx, cancel)| async move {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => None,
                        item = rx.recv() => item.map(|v| (v, (rx, cancel))),
                    }
                });
            Ok(Box::pin(stream) as ChatEventStream)
        })
    }
    fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
        Some(self)
    }
    fn as_model_catalog(&self) -> Option<&dyn ModelCatalog> {
        Some(self)
    }
    fn as_model_options(&self) -> Option<&dyn ModelOptions> {
        Some(self)
    }
    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> {
        Some(self)
    }
}

impl ModelLifecycle for FakeM4Provider {
    fn load_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        _options: LoadOptions,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        self.lifecycle_ops
            .lock()
            .unwrap()
            .push(format!("load:{model_id}"));
        let mut g = self.loaded.lock().unwrap();
        if !g.contains(model_id) {
            g.push(model_id.clone());
        }
        Box::pin(async { Ok(()) })
    }
    fn unload_model<'a>(
        &'a self,
        model_id: Option<&'a ModelId>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        self.lifecycle_ops
            .lock()
            .unwrap()
            .push(format!("unload:{}", model_id.map_or("*", ModelId::as_str)));
        if let Some(msg) = self.fail_next_unload.lock().unwrap().take() {
            return Box::pin(async move {
                Err(ProviderError::ProtocolError {
                    status: Some(500),
                    message: msg,
                })
            });
        }
        self.unloaded_models.lock().unwrap().push(model_id.cloned());
        let mut g = self.loaded.lock().unwrap();
        match model_id {
            Some(id) => g.retain(|m| m != id),
            None => g.clear(),
        }
        Box::pin(async { Ok(()) })
    }
}

impl ModelCatalog for FakeM4Provider {
    fn pull_model(
        &self,
        _request: PullRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PullProgressStream, ProviderError>> {
        let rx = self.pull_channels.lock().unwrap().pop_front();
        Box::pin(async move {
            let Some(rx) = rx else {
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: "no pull channel scripted".into(),
                });
            };
            let stream = futures_util::stream::unfold(
                (rx, cancel),
                |(mut rx, cancel)| async move {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => Some((Err(ProviderError::Cancelled), (rx, cancel))),
                        item = rx.recv() => item.map(|v| (v, (rx, cancel))),
                    }
                },
            );
            Ok(Box::pin(stream) as PullProgressStream)
        })
    }
    fn delete_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        confirm: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        if !confirm {
            return Box::pin(async {
                Err(ProviderError::ProtocolError {
                    status: None,
                    message: "confirmation required".into(),
                })
            });
        }
        self.deleted_models.lock().unwrap().push(model_id.clone());
        if let Some(m) = self
            .models
            .lock()
            .unwrap()
            .iter_mut()
            .find(|m| &m.id == model_id)
        {
            m.downloaded = false;
            m.loaded = false;
        }
        Box::pin(async { Ok(()) })
    }
    fn list_downloads(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn control_download<'a>(
        &'a self,
        download_id: &'a str,
        action: DownloadAction,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        self.controlled_downloads
            .lock()
            .unwrap()
            .push((download_id.to_owned(), action));
        Box::pin(async { Ok(()) })
    }
}

impl ModelOptions for FakeM4Provider {
    fn get_model_options<'a>(
        &'a self,
        model_id: &'a ModelId,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ModelServerOptions, ProviderError>> {
        let id = model_id.clone();
        Box::pin(async move {
            Ok(ModelServerOptions {
                model_id: id,
                recipe: Some(RecipeId::new("llamacpp")),
                ctx_size: Some(-1),
                resolved_ctx_size: Some(4096),
                backend: Some(BackendId::new("vulkan")),
                device: Some(String::new()),
                extra_args: Some("--parallel 1".into()),
                merge_args: Some(true),
                saved: serde_json::json!({}),
                defaults: serde_json::json!({"llamacpp_backend": "vulkan"}),
            })
        })
    }
    fn save_model_options<'a>(
        &'a self,
        model_id: &'a ModelId,
        options: ModelLoadOptions,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        if let Some(msg) = self.fail_next_save_options.lock().unwrap().take() {
            return Box::pin(async move {
                Err(ProviderError::ProtocolError {
                    status: Some(422),
                    message: msg,
                })
            });
        }
        self.saved_server_options
            .lock()
            .unwrap()
            .push((model_id.clone(), options));
        Box::pin(async { Ok(()) })
    }
}

impl HardwareTelemetry for FakeM4Provider {
    fn system_info(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemInfo, ProviderError>> {
        self.system_info_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(SystemInfo {
                os: Some("Linux".into()),
                cpu: Some("i7-8700K".into()),
                total_ram_bytes: Some(16_000_000_000),
                gpus: vec![GpuDeviceInfo {
                    name: "AMD Radeon RX 7600".into(),
                    vendor: "amd_gpu".into(),
                    family: Some("gfx1102".into()),
                    vram_bytes: Some(8_589_934_592),
                    virtual_mem_bytes: None,
                    integrated: Some(false),
                    available: true,
                }],
                model_storage: Some(StorageInfo {
                    path: "/cache/hub".into(),
                    free_bytes: 200_000_000_000,
                    used_bytes: 100_000_000_000,
                    total_bytes: 300_000_000_000,
                }),
                recipes: vec![RecipeBackends {
                    recipe: RecipeId::new("llamacpp"),
                    backends: vec![BackendDescriptor {
                        backend: BackendId::new("rocm-preview"),
                        state: "installable".into(),
                        tier: None,
                        devices: vec!["amd_gpu".into()],
                        extra: serde_json::json!({}),
                    }],
                }],
                raw: serde_json::json!({}),
            })
        })
    }
    fn system_stats(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemStats, ProviderError>> {
        self.system_stats_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(SystemStats {
                cpu_percent: Some(12.5),
                gpu_percent: Some(34.0),
                vram_used_bytes: Some(4_000_000_000),
                vram_total_bytes: None,
                ram_used_bytes: Some(6_000_000_000),
                raw: serde_json::json!({}),
            })
        })
    }
    fn last_inference_stats(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<InferenceStats>, ProviderError>> {
        Box::pin(async { Ok(None) })
    }
}

struct SingleFactory(Arc<FakeM4Provider>);
impl ProviderFactory for SingleFactory {
    fn build(
        &self,
        _config: &ProviderConfig,
        _secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(self.0.clone())
    }
}

fn lemonade_cfg() -> ProviderConfig {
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

fn sample_model(id: &str, downloaded: bool, loaded: bool) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: id.to_owned(),
        recipe: Some(RecipeId::new("llamacpp")),
        backend: Some(BackendId::new("vulkan")),
        size_bytes: Some(4_000_000_000),
        downloaded,
        loaded,
        labels: vec!["chat".into()],
        capabilities: ModelCapabilities::default(),
    }
}

async fn recv_until(
    handle: &mut CoreHandle,
    mut pred: impl FnMut(&ControlEvent) -> bool,
) -> Vec<ControlEvent> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) =
            tokio::time::timeout(Duration::from_millis(50), handle.recv_control()).await
        {
            let done = pred(&ev);
            seen.push(ev);
            if done {
                return seen;
            }
        }
    }
    panic!("timed out waiting for control event; observed: {seen:?}");
}

#[tokio::test]
async fn pull_model_streams_progress_handles_cancel_and_blocks_duplicates() {
    let provider = Arc::new(FakeM4Provider::new(
        vec![sample_model("Qwen3-4B", false, false)],
        Vec::new(),
    ));
    let (tx1, rx1) = mpsc::channel(8);
    let (tx2, rx2) = mpsc::channel(8);
    let (tx3, rx3) = mpsc::channel(8);
    provider.push_pull_channel(rx1);
    provider.push_pull_channel(rx2);
    provider.push_pull_channel(rx3);

    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        Arc::new(MemConversations::default()),
        Arc::new(MemProviders(Mutex::new(vec![lemonade_cfg()]))),
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. Start pull -> stream progress -> block duplicate -> cancel cleanly.
    handle
        .send_command(AppCommand::PullModel {
            provider_id: ProviderId::new("lemonade-local"),
            request: PullRequest {
                model_id: ModelId::new("Qwen3-4B"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    tx1.send(Ok(PullProgressEvent {
        status: "downloading".into(),
        download_id: Some("dl-99".into()),
        file: Some("qwen3.gguf".into()),
        downloaded_bytes: Some(500),
        total_bytes: Some(1000),
        percent: Some(50.0),
        done: false,
    }))
    .await
    .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullProgress { event, .. } if event.percent == Some(50.0))
    })
    .await;

    // Duplicate pull must be rejected cleanly with ErrorBanner.
    handle
        .send_command(AppCommand::PullModel {
            provider_id: ProviderId::new("lemonade-local"),
            request: PullRequest {
                model_id: ModelId::new("Qwen3-4B"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;

    // CancelPull cancels token, sends best-effort control_download(Cancel), emits ModelPullCancelled.
    handle
        .send_command(AppCommand::CancelPull {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Qwen3-4B"),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullCancelled { model_id, .. } if model_id.as_str() == "Qwen3-4B")
    })
    .await;
    drop(tx1);
    let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while tokio::time::Instant::now() < wait_deadline {
        if provider
            .controlled_downloads
            .lock()
            .unwrap()
            .contains(&("dl-99".to_owned(), DownloadAction::Cancel))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        provider
            .controlled_downloads
            .lock()
            .unwrap()
            .contains(&("dl-99".to_owned(), DownloadAction::Cancel)),
        "cancelling a pull with known download_id must issue best-effort server download cancel"
    );

    // 2. Subsequent pull succeeds and emits ModelPullCompleted + refreshes ModelsListed.
    handle
        .send_command(AppCommand::PullModel {
            provider_id: ProviderId::new("lemonade-local"),
            request: PullRequest {
                model_id: ModelId::new("Qwen3-4B"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    tx2.send(Ok(PullProgressEvent {
        status: "complete".into(),
        download_id: None,
        file: None,
        downloaded_bytes: Some(1000),
        total_bytes: Some(1000),
        percent: Some(100.0),
        done: true,
    }))
    .await
    .unwrap();
    drop(tx2);
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullCompleted { model_id, .. } if model_id.as_str() == "Qwen3-4B")
    })
    .await;

    // 3. Failing pull emits ModelPullFailed and releases active pull guard.
    handle
        .send_command(AppCommand::PullModel {
            provider_id: ProviderId::new("lemonade-local"),
            request: PullRequest {
                model_id: ModelId::new("Qwen3-4B"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    tx3.send(Err(ProviderError::ModelNotFound {
        model: "Qwen3-4B".into(),
    }))
    .await
    .unwrap();
    drop(tx3);
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullFailed { model_id, .. } if model_id.as_str() == "Qwen3-4B")
    })
    .await;

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn delete_model_rejects_unconfirmed_and_active_stream_conflict() {
    let provider = Arc::new(FakeM4Provider::new(
        vec![sample_model("Gemma-4", true, true)],
        vec![ModelId::new("Gemma-4")],
    ));
    let model_settings = Arc::new(MemModelSettings::default());
    model_settings
        .upsert_model_settings(ModelUserSettings {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4"),
            context_length_override: Some(8192),
            sampling_params: SamplingParams::default(),
            capability_overrides: ModelCapabilityOverrides::default(),
            updated_at: 10,
        })
        .await
        .unwrap();

    let (chat_tx, chat_rx) = mpsc::channel(4);
    provider.push_chat_channel(chat_rx);

    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        Arc::new(MemConversations::default()),
        Arc::new(MemProviders(Mutex::new(vec![lemonade_cfg()]))),
        Arc::new(NoopSecrets),
    )
    .with_model_settings(model_settings.clone())
    .with_provider_factory(Arc::new(SingleFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. Unconfirmed delete rejected cleanly.
    handle
        .send_command(AppCommand::DeleteModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4"),
            confirm: false,
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(provider.deleted_models.lock().unwrap().is_empty());

    // 2. Delete while model is actively streaming is rejected without unloading/deleting.
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4"),
            content: "Hello".into(),
        })
        .unwrap();
    let started = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStarted { .. })
    })
    .await;
    let conv_id = started
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationStarted {
                conversation_id, ..
            } => Some(conversation_id.clone()),
            _ => None,
        })
        .unwrap();

    handle
        .send_command(AppCommand::DeleteModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4"),
            confirm: true,
        })
        .unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(provider.deleted_models.lock().unwrap().is_empty());

    // Stop stream so model becomes idle.
    handle
        .send_command(AppCommand::CancelGeneration {
            conversation_id: conv_id,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationStopped { .. })
    })
    .await;
    drop(chat_tx);

    // 3. Confirmed delete on idle loaded model unloads, deletes, cleans SQLite settings, emits ModelDeleted.
    handle
        .send_command(AppCommand::DeleteModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4"),
            confirm: true,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelDeleted { model_id, .. } if model_id.as_str() == "Gemma-4")
    })
    .await;
    assert_eq!(
        provider.deleted_models.lock().unwrap().as_slice(),
        &[ModelId::new("Gemma-4")]
    );
    assert!(
        model_settings
            .get_model_settings(&ProviderId::new("lemonade-local"), &ModelId::new("Gemma-4"))
            .await
            .unwrap()
            .is_none(),
        "deleting model must clean up SQLite model_user_settings"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn save_model_options_persists_server_and_sqlite_and_flags_reload_when_loaded() {
    let provider = Arc::new(FakeM4Provider::new(
        vec![
            sample_model("Loaded-Model", true, true),
            sample_model("Unloaded-Model", true, false),
        ],
        vec![ModelId::new("Loaded-Model")],
    ));
    let model_settings = Arc::new(MemModelSettings::default());
    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        Arc::new(MemConversations::default()),
        Arc::new(MemProviders(Mutex::new(vec![lemonade_cfg()]))),
        Arc::new(NoopSecrets),
    )
    .with_model_settings(model_settings.clone())
    .with_provider_factory(Arc::new(SingleFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. LoadModelOptions returns server options.
    handle
        .send_command(AppCommand::LoadModelOptions {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Loaded-Model"),
        })
        .unwrap();
    let loaded_evts = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelOptionsLoaded { .. })
    })
    .await;
    assert!(loaded_evts.iter().any(|e| matches!(
        e,
        ControlEvent::ModelOptionsLoaded {
            server_options: Some(opts),
            ..
        } if opts.resolved_ctx_size == Some(4096)
    )));

    // 2. Invalid sampling params rejected before calling server or SQLite.
    handle
        .send_command(AppCommand::SaveModelOptions {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Unloaded-Model"),
            server_options: None,
            user_settings: ModelUserSettings {
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("Unloaded-Model"),
                context_length_override: None,
                sampling_params: SamplingParams {
                    top_p: Some(1.5),
                    ..Default::default()
                },
                capability_overrides: ModelCapabilityOverrides::default(),
                updated_at: 1,
            },
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelOptionsSaveFailed { .. })
    })
    .await;
    assert!(provider.saved_server_options.lock().unwrap().is_empty());

    // 3. Saving on unloaded model -> reload_required == false.
    handle
        .send_command(AppCommand::SaveModelOptions {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Unloaded-Model"),
            server_options: Some(ModelLoadOptions {
                ctx_size: Some(8192),
                backend: Some(BackendId::new("rocm-preview")),
                device: None,
                extra_args: Some("--flash-attn".into()),
                merge_args: Some(true),
            }),
            user_settings: ModelUserSettings {
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("Unloaded-Model"),
                context_length_override: Some(8192),
                sampling_params: SamplingParams {
                    temperature: Some(0.4),
                    ..Default::default()
                },
                capability_overrides: ModelCapabilityOverrides {
                    supports_assistant_prefill: Some(CapabilitySupport::Supported),
                    ..Default::default()
                },
                updated_at: 100,
            },
        })
        .unwrap();
    let unloaded_saved = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelOptionsSaved { model_id, .. } if model_id.as_str() == "Unloaded-Model")
    })
    .await;
    assert!(unloaded_saved.iter().any(|e| matches!(
        e,
        ControlEvent::ModelOptionsSaved {
            reload_required: false,
            ..
        }
    )));

    // 4. Saving on already-loaded model -> reload_required == true (without auto-reloading).
    handle
        .send_command(AppCommand::SaveModelOptions {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Loaded-Model"),
            server_options: Some(ModelLoadOptions {
                ctx_size: Some(16_384),
                backend: Some(BackendId::new("vulkan")),
                device: None,
                extra_args: None,
                merge_args: Some(true),
            }),
            user_settings: ModelUserSettings {
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("Loaded-Model"),
                context_length_override: Some(16_384),
                sampling_params: SamplingParams::default(),
                capability_overrides: ModelCapabilityOverrides::default(),
                updated_at: 101,
            },
        })
        .unwrap();
    let loaded_saved = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelOptionsSaved { model_id, .. } if model_id.as_str() == "Loaded-Model")
    })
    .await;
    assert!(loaded_saved.iter().any(|e| matches!(
        e,
        ControlEvent::ModelOptionsSaved {
            reload_required: true,
            ..
        }
    )));
    assert!(
        provider.unloaded_models.lock().unwrap().is_empty(),
        "saving options on a loaded model must NEVER auto-unload/reload mid-chat"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn hardware_telemetry_poller_runs_only_while_visible_and_stops_immediately() {
    let provider = Arc::new(FakeM4Provider::new(Vec::new(), Vec::new()));
    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        Arc::new(MemConversations::default()),
        Arc::new(MemProviders(Mutex::new(vec![lemonade_cfg()]))),
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleFactory(provider.clone())))
    .with_telemetry_poll_interval(Duration::from_millis(30));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // Zero polling before Hardware tab is visible.
    tokio::time::sleep(Duration::from_millis(70)).await;
    assert_eq!(provider.system_stats_calls.load(Ordering::SeqCst), 0);

    // Entering Hardware tab triggers SystemInfoUpdated + periodic SystemStatsUpdated.
    handle
        .send_command(AppCommand::SetHardwareTelemetryVisible {
            provider_id: Some(ProviderId::new("lemonade-local")),
            visible: true,
        })
        .unwrap();
    let mut stats_seen = 0usize;
    let mut info_seen = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while (stats_seen < 2 || !info_seen) && tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) =
            tokio::time::timeout(Duration::from_millis(50), handle.recv_control()).await
        {
            match ev {
                ControlEvent::SystemInfoUpdated { info: Ok(_), .. } => info_seen = true,
                ControlEvent::SystemStatsUpdated { stats: Ok(_), .. } => stats_seen += 1,
                _ => {}
            }
        }
    }
    assert!(
        info_seen,
        "expected SystemInfoUpdated on entering Hardware tab"
    );
    assert!(
        stats_seen >= 2,
        "expected >= 2 SystemStatsUpdated polls while visible"
    );

    // Leaving Hardware tab stops polling immediately.
    handle
        .send_command(AppCommand::SetHardwareTelemetryVisible {
            provider_id: None,
            visible: false,
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let count_after_hide = provider.system_stats_calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let count_later = provider.system_stats_calls.load(Ordering::SeqCst);
    assert_eq!(
        count_later, count_after_hide,
        "zero background system_stats polls may happen after hiding Hardware tab"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}

#[tokio::test]
async fn reload_model_serializes_unload_before_load_truncated_pull_fails_and_save_error_unwedges() {
    let model = sample_model("Gemma-4-E4B-it-GGUF", true, true);
    let provider = Arc::new(FakeM4Provider::new(
        vec![model],
        vec![ModelId::new("Gemma-4-E4B-it-GGUF")],
    ));
    let (tx_trunc, rx_trunc) = mpsc::channel(4);
    provider.push_pull_channel(rx_trunc);

    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        Arc::new(MemConversations::default()),
        Arc::new(MemProviders(Mutex::new(vec![lemonade_cfg()]))),
        Arc::new(NoopSecrets),
    )
    .with_provider_factory(Arc::new(SingleFactory(provider.clone())));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. ReloadModel aborts on unload failure without calling load_model.
    *provider.fail_next_unload.lock().unwrap() = Some("busy GPU".into());
    handle
        .send_command(AppCommand::ReloadModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            options: LoadOptions::default(),
        })
        .unwrap();
    let fail_reload = recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ModelLoadStateChanged {
                state: ModelLoadState::Failed(_),
                ..
            }
        )
    })
    .await;
    assert!(!fail_reload.is_empty());
    assert_eq!(
        *provider.lifecycle_ops.lock().unwrap(),
        vec!["unload:Gemma-4-E4B-it-GGUF".to_owned()]
    );

    // 2. ReloadModel strictly serializes unload before load under the provider lock.
    provider.lifecycle_ops.lock().unwrap().clear();
    handle
        .send_command(AppCommand::ReloadModel {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            options: LoadOptions::default(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ModelLoadStateChanged {
                state: ModelLoadState::Loaded,
                ..
            }
        )
    })
    .await;
    assert_eq!(
        *provider.lifecycle_ops.lock().unwrap(),
        vec![
            "unload:Gemma-4-E4B-it-GGUF".to_owned(),
            "load:Gemma-4-E4B-it-GGUF".to_owned()
        ]
    );

    // 3. Truncated pull stream (EOF without done: true) must emit ModelPullFailed (never ModelPullCompleted).
    handle
        .send_command(AppCommand::PullModel {
            provider_id: ProviderId::new("lemonade-local"),
            request: PullRequest {
                model_id: ModelId::new("Truncated-Model"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    tx_trunc
        .send(Ok(PullProgressEvent {
            status: "downloading".into(),
            download_id: None,
            file: None,
            downloaded_bytes: Some(200),
            total_bytes: Some(1000),
            percent: Some(20.0),
            done: false,
        }))
        .await
        .unwrap();
    drop(tx_trunc);
    let trunc_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullFailed { .. })
    })
    .await;
    assert!(
        !trunc_events
            .iter()
            .any(|e| matches!(e, ControlEvent::ModelPullCompleted { .. }))
    );

    // 4. Failed SaveModelOptions must emit typed ModelOptionsSaveFailed (never leaving UI wedged).
    *provider.fail_next_save_options.lock().unwrap() = Some("invalid llamacpp_args".into());
    handle
        .send_command(AppCommand::SaveModelOptions {
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            server_options: Some(ModelLoadOptions::default()),
            user_settings: ModelUserSettings {
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
                context_length_override: None,
                sampling_params: SamplingParams::default(),
                capability_overrides: Default::default(),
                updated_at: 0,
            },
        })
        .unwrap();
    let save_err_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelOptionsSaveFailed { .. })
    })
    .await;
    assert!(save_err_events.iter().any(|e| matches!(
        e,
        ControlEvent::ModelOptionsSaveFailed { error, .. } if error.contains("invalid llamacpp_args")
    )));

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}
