//! M10.5 Core tests:
//! - Hardware-aware starter model recommendations (`Fast`, `Balanced`, `Quality`)
//! - Human-friendly error translator for Simple Mode
//! - `AppCore` + `ManagedRuntimeController` startup, restart, and guaranteed shutdown cleanup

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kestrel_core::domain::{
    AppSettings, HostHardwareProfile, ManagedRuntimeStatus, ModelCapabilities, ModelId, ModelInfo,
    ProviderConfig, ProviderId, RuntimeLifecycleState, StarterModelTier,
};
use kestrel_core::error::StorageError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::onboarding::{friendly_runtime_error, recommend_starter_models};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::ManagedRuntimeController;
use kestrel_core::ports::storage::{
    ConversationRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies};
use tokio_util::sync::CancellationToken;

#[test]
fn starter_model_recommendations_size_to_host_hardware_and_match_catalog() {
    // 4 GB machine -> only Fast fits and is recommended.
    let low_ram = HostHardwareProfile {
        total_ram_gib: 4.0,
        gpu_name: None,
        vram_gib: None,
        recommended_backend: "cpu".into(),
    };
    let recs_low = recommend_starter_models(&low_ram, &[]);
    assert_eq!(recs_low.len(), 3);
    assert_eq!(recs_low[0].tier, StarterModelTier::Fast);
    assert!(recs_low[0].fits_hardware);
    assert!(recs_low[0].recommended);
    assert!(!recs_low[1].fits_hardware);
    assert!(!recs_low[2].fits_hardware);

    // 16 GB machine with live catalog -> matches real catalog model IDs & all 3 fit.
    let high_ram = HostHardwareProfile {
        total_ram_gib: 16.0,
        gpu_name: Some("Vulkan GPU".into()),
        vram_gib: Some(8.0),
        recommended_backend: "vulkan".into(),
    };
    let catalog = vec![ModelInfo {
        id: ModelId::new("Gemma-4-E4B-it-GGUF"),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: "Gemma 4 E4B Local".into(),
        recipe: None,
        backend: None,
        size_bytes: None,
        downloaded: false,
        loaded: false,
        labels: Vec::new(),
        capabilities: ModelCapabilities::default(),
    }];
    let recs_high = recommend_starter_models(&high_ram, &catalog);
    assert!(recs_high.iter().all(|r| r.fits_hardware));
    assert_eq!(recs_high[1].model_id.as_str(), "Gemma-4-E4B-it-GGUF");
    assert_eq!(recs_high[1].display_name, "Gemma 4 E4B Local");
    assert!(recs_high[1].recommended);
}

#[test]
fn friendly_runtime_error_translates_technical_jargon() {
    assert!(
        friendly_runtime_error("tcp connect error: Connection refused (ECONNREFUSED)")
            .contains("Restart Engine")
    );
    assert!(
        friendly_runtime_error("CUDA out of memory while allocating KV cache").contains("smaller")
    );
    assert!(friendly_runtime_error("HTTP 401 Unauthorized invalid api key").contains("Settings"));
    assert!(friendly_runtime_error("request timed out after 30s").contains("too long"));
}

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct FakeSettings(Mutex<AppSettings>);
impl SettingsStore for FakeSettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }
    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        *self.0.lock().unwrap() = settings.clone();
        Box::pin(async { Ok(()) })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let def = AppSettings::default();
        *self.0.lock().unwrap() = def.clone();
        Box::pin(async move { Ok(def) })
    }
}

struct FakeConvRepo;
impl ConversationRepository for FakeConvRepo {
    fn create_conversation(
        &self,
        _conv: kestrel_core::domain::ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_conversation<'a>(
        &'a self,
        _id: &'a kestrel_core::domain::ConversationId,
    ) -> BoxFuture<'a, Result<Option<kestrel_core::domain::ConversationRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn update_conversation(
        &self,
        _conv: kestrel_core::domain::ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_conversations(
        &self,
    ) -> BoxFuture<'_, Result<Vec<kestrel_core::domain::ConversationSummary>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        _id: &'a kestrel_core::domain::ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn append_message(
        &self,
        _msg: kestrel_core::domain::Message,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn checkpoint_message<'a>(
        &'a self,
        _id: &'a kestrel_core::domain::MessageId,
        _content: &'a str,
        _reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn finalize_message(
        &self,
        _fin: kestrel_core::domain::MessageFinalize,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _cid: &'a kestrel_core::domain::ConversationId,
        _mid: &'a kestrel_core::domain::MessageId,
    ) -> BoxFuture<'a, Result<kestrel_core::domain::Message, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("noop".into())) })
    }
    fn list_active_branch<'a>(
        &'a self,
        _id: &'a kestrel_core::domain::ConversationId,
    ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        _cid: &'a kestrel_core::domain::ConversationId,
        _mid: &'a kestrel_core::domain::MessageId,
    ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _cid: &'a kestrel_core::domain::ConversationId,
        _mid: &'a kestrel_core::domain::MessageId,
    ) -> BoxFuture<'a, Result<Option<kestrel_core::domain::MessageId>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _q: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct FakeProvRepo;
impl ProviderRepository for FakeProvRepo {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn upsert_provider(&self, _cfg: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        _id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct FakeSecrets;
impl SecretStore for FakeSecrets {
    fn resolve<'a>(
        &'a self,
        _pid: &'a ProviderId,
        _sr: &'a kestrel_core::domain::SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _k: &'a str,
        _s: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(&'a self, _k: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _pid: &'a ProviderId,
        _s: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _pid: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct FakeManagedRuntime {
    starts: AtomicUsize,
    restarts: AtomicUsize,
    shut_down: AtomicBool,
}

impl ManagedRuntimeController for FakeManagedRuntime {
    fn detect_hardware(&self) -> BoxFuture<'_, HostHardwareProfile> {
        Box::pin(async {
            HostHardwareProfile {
                total_ram_gib: 32.0,
                gpu_name: Some("Test GPU".into()),
                vram_gib: Some(12.0),
                recommended_backend: "vulkan".into(),
            }
        })
    }
    fn status(&self) -> ManagedRuntimeStatus {
        ManagedRuntimeStatus {
            state: RuntimeLifecycleState::Starting,
            endpoint_url: "http://127.0.0.1:13305".into(),
            backend: "vulkan".into(),
            binary_path: None,
            message: "Starting".into(),
            can_restart: true,
        }
    }
    fn ensure_started(&self, _cancel: CancellationToken) -> BoxFuture<'_, ManagedRuntimeStatus> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            ManagedRuntimeStatus {
                state: RuntimeLifecycleState::RunningManaged,
                endpoint_url: "http://127.0.0.1:13305".into(),
                backend: "vulkan".into(),
                binary_path: Some("/opt/lemond".into()),
                message: "Ready".into(),
                can_restart: true,
            }
        })
    }
    fn restart(&self, _cancel: CancellationToken) -> BoxFuture<'_, ManagedRuntimeStatus> {
        self.restarts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            ManagedRuntimeStatus {
                state: RuntimeLifecycleState::RunningManaged,
                endpoint_url: "http://127.0.0.1:13305".into(),
                backend: "vulkan".into(),
                binary_path: Some("/opt/lemond".into()),
                message: "Restarted".into(),
                can_restart: true,
            }
        })
    }
    fn shutdown(&self) -> BoxFuture<'_, ()> {
        self.shut_down.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }
}

#[tokio::test]
async fn app_core_manages_runtime_startup_restart_and_guaranteed_shutdown() {
    let rt = Arc::new(FakeManagedRuntime {
        starts: AtomicUsize::new(0),
        restarts: AtomicUsize::new(0),
        shut_down: AtomicBool::new(false),
    });
    let deps = CoreDependencies::new(
        Arc::new(FakeSettings(Mutex::new(AppSettings::default()))),
        Arc::new(FakeConvRepo),
        Arc::new(FakeProvRepo),
        Arc::new(FakeSecrets),
    )
    .with_managed_runtime(rt.clone());

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle
        .send_command(AppCommand::EnsureManagedRuntime)
        .unwrap();

    let mut saw_hw = false;
    let mut saw_ready = false;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !(saw_hw && saw_ready) {
            match handle.recv_control().await {
                Some(ControlEvent::HostHardwareDetected(hw)) => {
                    assert_eq!(hw.total_ram_gib, 32.0);
                    saw_hw = true;
                }
                Some(ControlEvent::ManagedRuntimeStatusUpdated(st))
                    if st.state == RuntimeLifecycleState::RunningManaged =>
                {
                    saw_ready = true;
                }
                None => panic!("closed early"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for managed runtime events");
    assert_eq!(rt.starts.load(Ordering::SeqCst), 1);

    handle
        .send_command(AppCommand::RestartManagedRuntime)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(ControlEvent::ManagedRuntimeStatusUpdated(st)) = handle.recv_control().await
                && st.message == "Restarted"
            {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for restart");
    assert_eq!(rt.restarts.load(Ordering::SeqCst), 1);

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = join.await;
    assert!(
        rt.shut_down.load(Ordering::SeqCst),
        "managed runtime shutdown must run cleanly on AppCore exit"
    );
}

#[tokio::test]
async fn ensure_model_loaded_with_hook_notifies_only_when_loading_unloaded_model() {
    use kestrel_core::domain::{
        ChatRequest, LoadOptions, LoadedModelInfo, ModelListFilter, ModelLoadPolicy,
        ProviderCapabilities, ProviderKind, ProviderStatus,
    };
    use kestrel_core::error::ProviderError;
    use kestrel_core::model_service::{ModelEnsureOutcome, ModelService};
    use kestrel_core::ports::provider::{AiProvider, ChatEventStream, ModelLifecycle};

    struct FakeLocalProvider {
        id: ProviderId,
        loaded: AtomicBool,
    }

    impl AiProvider for FakeLocalProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::Lemonade
        }
        fn display_name(&self) -> &str {
            "Lemonade Local"
        }
        fn provider_capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        fn health_check(
            &self,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
            let is_loaded = self.loaded.load(Ordering::SeqCst);
            Box::pin(async move {
                Ok(ProviderStatus {
                    healthy: true,
                    version: Some("1.0".into()),
                    loaded_models: if is_loaded {
                        vec![LoadedModelInfo {
                            model_id: ModelId::new("gemma-4"),
                            model_type: None,
                            device: None,
                            recipe: None,
                            backend: None,
                        }]
                    } else {
                        Vec::new()
                    },
                    max_loaded_models: None,
                })
            })
        }
        fn list_models(
            &self,
            _filter: ModelListFilter,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn chat_stream(
            &self,
            _req: ChatRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
            Box::pin(async {
                Err(ProviderError::Unsupported {
                    capability: "chat_stream",
                })
            })
        }
        fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
            Some(self)
        }
    }

    impl ModelLifecycle for FakeLocalProvider {
        fn load_model<'a>(
            &'a self,
            _model_id: &'a ModelId,
            _options: LoadOptions,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ProviderError>> {
            self.loaded.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
        fn unload_model<'a>(
            &'a self,
            _model_id: Option<&'a ModelId>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ProviderError>> {
            self.loaded.store(false, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    let svc = ModelService::new();
    let provider: Arc<dyn AiProvider> = Arc::new(FakeLocalProvider {
        id: ProviderId::new("lemonade-local"),
        loaded: AtomicBool::new(false),
    });
    let mid = ModelId::new("gemma-4");

    // 1. First message on unloaded model triggers on_load_start hook and loads it.
    let started = Arc::new(AtomicUsize::new(0));
    let started_clone = Arc::clone(&started);
    let first = svc
        .ensure_model_loaded_with_hook(
            &provider,
            &mid,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            CancellationToken::new(),
            move || {
                started_clone.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .expect("first send must auto-load unloaded model");
    assert!(matches!(first, ModelEnsureOutcome::Loaded { .. }));
    assert_eq!(started.load(Ordering::SeqCst), 1);

    // 2. Subsequent message when already loaded skips on_load_start cleanly.
    let started_second = Arc::new(AtomicUsize::new(0));
    let started_second_clone = Arc::clone(&started_second);
    let second = svc
        .ensure_model_loaded_with_hook(
            &provider,
            &mid,
            LoadOptions::default(),
            ModelLoadPolicy::SingleActiveAutoUnload,
            true,
            &[],
            CancellationToken::new(),
            move || {
                started_second_clone.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
        .expect("already-loaded model should succeed");
    assert_eq!(second, ModelEnsureOutcome::AlreadyReady);
    assert_eq!(started_second.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn normal_chat_gets_isolated_workspace_tools_and_loads_with_safe_ctx_size() {
    use futures_util::stream;
    use kestrel_core::domain::{
        CapabilitySupport, ChatRequest, ChatStreamEvent, ConversationId, ConversationRecord,
        FinishReason, LoadOptions, LoadedModelInfo, McpServerId, Message, ModelListFilter,
        ProviderCapabilities, ProviderKind, ProviderStatus, ToolDefinition, ToolExecutionContext,
        ToolExecutionResult, ToolSafetyClass,
    };
    use kestrel_core::error::ProviderError;
    use kestrel_core::ports::provider::{
        AiProvider, ChatEventStream, ModelLifecycle, ProviderFactory,
    };
    use kestrel_core::tools::{NativeToolCallResult, NativeToolProvider};

    struct CapturingProvider {
        id: ProviderId,
        loaded: AtomicBool,
        captured_load_opts: Arc<Mutex<Vec<LoadOptions>>>,
        captured_requests: Arc<Mutex<Vec<ChatRequest>>>,
    }

    impl AiProvider for CapturingProvider {
        fn id(&self) -> &ProviderId {
            &self.id
        }
        fn kind(&self) -> ProviderKind {
            ProviderKind::Lemonade
        }
        fn display_name(&self) -> &str {
            "Lemonade Local"
        }
        fn provider_capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        fn health_check(
            &self,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
            let is_loaded = self.loaded.load(Ordering::SeqCst);
            Box::pin(async move {
                Ok(ProviderStatus {
                    healthy: true,
                    version: Some("1.0".into()),
                    loaded_models: if is_loaded {
                        vec![LoadedModelInfo {
                            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
                            model_type: None,
                            device: None,
                            recipe: None,
                            backend: None,
                        }]
                    } else {
                        Vec::new()
                    },
                    max_loaded_models: None,
                })
            })
        }
        fn list_models(
            &self,
            _filter: ModelListFilter,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
            let pid = self.id.clone();
            Box::pin(async move {
                Ok(vec![ModelInfo {
                    id: ModelId::new("Gemma-4-E4B-it-GGUF"),
                    provider_id: pid,
                    display_name: "Gemma 4 E4B".into(),
                    recipe: None,
                    backend: None,
                    size_bytes: None,
                    downloaded: true,
                    loaded: false,
                    labels: vec!["tools".into()],
                    capabilities: ModelCapabilities {
                        supports_tools: CapabilitySupport::Supported,
                        context_length: Some(131_072),
                        ..ModelCapabilities::default()
                    },
                }])
            })
        }
        fn chat_stream(
            &self,
            req: ChatRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
            self.captured_requests.lock().unwrap().push(req);
            let s: ChatEventStream = Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta("Ready!".into())),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]));
            Box::pin(async move { Ok(s) })
        }
        fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
            Some(self)
        }
    }

    impl ModelLifecycle for CapturingProvider {
        fn load_model<'a>(
            &'a self,
            _model_id: &'a ModelId,
            options: LoadOptions,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ProviderError>> {
            self.captured_load_opts.lock().unwrap().push(options);
            self.loaded.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
        fn unload_model<'a>(
            &'a self,
            _model_id: Option<&'a ModelId>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ProviderError>> {
            self.loaded.store(false, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    struct DummyCodingTools;
    impl NativeToolProvider for DummyCodingTools {
        fn namespace(&self) -> &str {
            "coding"
        }
        fn safety_class(&self, _name: &str) -> ToolSafetyClass {
            ToolSafetyClass::ProposeEdit
        }
        fn list_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
            if ctx.project_root.is_none() {
                return Vec::new();
            }
            vec![ToolDefinition {
                server_id: McpServerId::new("native-coding"),
                server_name: "Coding Agent".into(),
                name: "propose_edit".into(),
                qualified_name: "coding__propose_edit".into(),
                description: "Create or edit a file".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }]
        }
        fn call_tool<'a>(
            &'a self,
            _ctx: &'a ToolExecutionContext,
            call_id: String,
            _name: &'a str,
            _args: serde_json::Value,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
            Box::pin(async move {
                Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id: call_id,
                        content: "ok".into(),
                        is_error: false,
                    },
                    staged_edit: None,
                })
            })
        }
    }

    struct MemConvRepo(Mutex<(Option<ConversationRecord>, Vec<Message>)>);
    impl ConversationRepository for MemConvRepo {
        fn create_conversation(
            &self,
            conv: ConversationRecord,
        ) -> BoxFuture<'_, Result<(), StorageError>> {
            self.0.lock().unwrap().0 = Some(conv);
            Box::pin(async { Ok(()) })
        }
        fn get_conversation<'a>(
            &'a self,
            id: &'a ConversationId,
        ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
            let found = self.0.lock().unwrap().0.clone().filter(|c| &c.id == id);
            Box::pin(async move { Ok(found) })
        }
        fn update_conversation(
            &self,
            conv: ConversationRecord,
        ) -> BoxFuture<'_, Result<(), StorageError>> {
            self.0.lock().unwrap().0 = Some(conv);
            Box::pin(async { Ok(()) })
        }
        fn list_conversations(
            &self,
        ) -> BoxFuture<'_, Result<Vec<kestrel_core::domain::ConversationSummary>, StorageError>>
        {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn delete_conversation<'a>(
            &'a self,
            _id: &'a ConversationId,
        ) -> BoxFuture<'a, Result<(), StorageError>> {
            Box::pin(async { Ok(()) })
        }
        fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
            self.0.lock().unwrap().1.push(msg);
            Box::pin(async { Ok(()) })
        }
        fn checkpoint_message<'a>(
            &'a self,
            _id: &'a kestrel_core::domain::MessageId,
            _content: &'a str,
            _reasoning: Option<&'a str>,
        ) -> BoxFuture<'a, Result<(), StorageError>> {
            Box::pin(async { Ok(()) })
        }
        fn finalize_message(
            &self,
            _fin: kestrel_core::domain::MessageFinalize,
        ) -> BoxFuture<'_, Result<(), StorageError>> {
            Box::pin(async { Ok(()) })
        }
        fn reopen_stopped_message<'a>(
            &'a self,
            _cid: &'a ConversationId,
            _mid: &'a kestrel_core::domain::MessageId,
        ) -> BoxFuture<'a, Result<Message, StorageError>> {
            Box::pin(async { Err(StorageError::NotFound("noop".into())) })
        }
        fn list_active_branch<'a>(
            &'a self,
            _id: &'a ConversationId,
        ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
            let msgs = self.0.lock().unwrap().1.clone();
            Box::pin(async move { Ok(msgs) })
        }
        fn list_branch_to_message<'a>(
            &'a self,
            _cid: &'a ConversationId,
            _mid: &'a kestrel_core::domain::MessageId,
        ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
            let msgs = self.0.lock().unwrap().1.clone();
            Box::pin(async move { Ok(msgs) })
        }
        fn delete_message_subtree<'a>(
            &'a self,
            _cid: &'a ConversationId,
            _mid: &'a kestrel_core::domain::MessageId,
        ) -> BoxFuture<'a, Result<Option<kestrel_core::domain::MessageId>, StorageError>> {
            Box::pin(async { Ok(None) })
        }
        fn search_fts<'a>(
            &'a self,
            _q: &'a str,
            _limit: usize,
        ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::SearchHit>, StorageError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct SingleProvRepo(ProviderConfig);
    impl ProviderRepository for SingleProvRepo {
        fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
            let cfg = self.0.clone();
            Box::pin(async move { Ok(vec![cfg]) })
        }
        fn upsert_provider(&self, _cfg: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
            Box::pin(async { Ok(()) })
        }
        fn delete_provider<'a>(
            &'a self,
            _id: &'a ProviderId,
        ) -> BoxFuture<'a, Result<(), StorageError>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct FixedFactory(Arc<dyn AiProvider>);
    impl ProviderFactory for FixedFactory {
        fn build(
            &self,
            _config: &ProviderConfig,
            _api_key: Option<String>,
        ) -> Result<Arc<dyn AiProvider>, ProviderError> {
            Ok(Arc::clone(&self.0))
        }
    }

    let tmp_ws = std::env::temp_dir().join(format!("kestrel-m10-5-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_ws);
    std::fs::create_dir_all(&tmp_ws).unwrap();

    let captured_load_opts = Arc::new(Mutex::new(Vec::new()));
    let captured_requests = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn AiProvider> = Arc::new(CapturingProvider {
        id: ProviderId::new("lemonade-local"),
        loaded: AtomicBool::new(false),
        captured_load_opts: Arc::clone(&captured_load_opts),
        captured_requests: Arc::clone(&captured_requests),
    });

    let prov_cfg = ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Local".into(),
        base_url: "http://127.0.0.1:13305".into(),
        api_prefix: "/v1".into(),
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: Default::default(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        enabled: true,
        created_at: 1,
        updated_at: 1,
    };

    let rt = Arc::new(FakeManagedRuntime {
        starts: AtomicUsize::new(0),
        restarts: AtomicUsize::new(0),
        shut_down: AtomicBool::new(false),
    });

    let deps = CoreDependencies::new(
        Arc::new(FakeSettings(Mutex::new(AppSettings::default()))),
        Arc::new(MemConvRepo(Mutex::new((None, Vec::new())))),
        Arc::new(SingleProvRepo(prov_cfg)),
        Arc::new(FakeSecrets),
    )
    .with_provider_factory(Arc::new(FixedFactory(provider)))
    .with_native_tool_provider(Arc::new(DummyCodingTools))
    .with_default_workspaces_dir(tmp_ws.clone())
    .with_managed_runtime(rt);

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    // 1. EnsureManagedRuntime refreshes installed models AND hydrates model_cache!
    handle
        .send_command(AppCommand::EnsureManagedRuntime)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(ControlEvent::ModelsListed { models, .. }) = handle.recv_control().await
                && !models.is_empty()
            {
                break;
            }
        }
    })
    .await
    .expect("EnsureManagedRuntime must emit ModelsListed for installed local models");

    // 2. Send a normal chat message (project_id == None) on the unloaded model.
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            content: "Build a hello.py script".into(),
        })
        .unwrap();

    let mut saw_loading = false;
    let mut assembled_context_length = None;
    let mut assembled_output_reserve = None;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match handle.recv_control().await {
                Some(ControlEvent::ModelLoadStateChanged {
                    state: kestrel_core::domain::ModelLoadState::Loading,
                    ..
                }) => saw_loading = true,
                Some(ControlEvent::GenerationCompleted { .. }) => break,
                Some(ControlEvent::GenerationFailed { error, .. }) => {
                    panic!("unexpected failure: {error}");
                }
                Some(ControlEvent::ContextAssembled { report, .. }) => {
                    assembled_context_length = Some(report.max_context_tokens);
                    assembled_output_reserve = Some(report.category_tokens.output_reserve);
                }
                None => panic!("closed"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for first message completion");

    assert!(
        saw_loading,
        "first message on unloaded model must emit ModelLoadState::Loading"
    );

    {
        let load_opts = captured_load_opts.lock().unwrap();
        assert_eq!(load_opts.len(), 1);
        assert!(
            load_opts[0].ctx_size.is_some_and(|c| c >= 8_192),
            "auto-load must request >= 8192 ctx_size instead of Lemonade's tiny 2048 default, got {:?}",
            load_opts[0]
        );
        assert_eq!(
            assembled_context_length,
            load_opts[0].ctx_size.map(|size| size as usize),
            "prompt budget must use the effective loaded context size, not the provider's larger model maximum"
        );

        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].params.max_tokens.is_some(),
            "requests must explicitly cap output tokens to the reserved context budget"
        );
        assert_eq!(
            reqs[0].params.max_tokens,
            assembled_output_reserve.map(|reserve| u32::try_from(reserve).unwrap()),
            "provider max_tokens must match the reserved output budget"
        );
        assert!(
            reqs[0]
                .tools
                .iter()
                .any(|t| t.qualified_name == "coding__propose_edit"),
            "normal chat must expose coding__propose_edit in an isolated workspace: {:?}",
            reqs[0].tools
        );
        assert!(
            reqs[0]
                .messages
                .iter()
                .any(|m| m.content.contains("Workspace Agent Instructions")),
            "normal chat with coding tools must include Workspace Agent Instructions"
        );
    }

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = join.await;
    let _ = std::fs::remove_dir_all(&tmp_ws);
}
