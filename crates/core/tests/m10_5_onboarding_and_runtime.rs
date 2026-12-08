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
