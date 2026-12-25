use std::sync::Arc;

use kestrel_core::domain::{
    AppSettings, BackendId, CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent,
    ConversationId, ConversationRecord, ConversationSummary, FinishReason, InferenceStats,
    LoadOptions, LoadedModelInfo, Message, MessageId, MessageRole, MessageStatus,
    ModelCapabilities, ModelId, ModelInfo, ModelListFilter, ModelLoadOptions, ModelLoadPolicy,
    ModelUserSettings, ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind,
    ProviderStatus, PullRequest, RecipeId, SamplingParams, SearchHit, SecretRef, SystemInfo,
    SystemStats, ThemePreference, TokenUsage,
};
use kestrel_core::error::{CoreError, ProviderError, StorageError};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, HardwareTelemetry, ModelCatalog, ModelLifecycle, ModelOptions,
    ProviderRegistry, PullProgressStream,
};
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository, SecretStore, SettingsStore,
};
use tokio_util::sync::CancellationToken;

struct FakeProvider {
    id: ProviderId,
    kind: ProviderKind,
    display_name: String,
}

impl FakeProvider {
    fn new(id: &str, kind: ProviderKind, display_name: &str) -> Self {
        Self {
            id: ProviderId::new(id),
            kind,
            display_name: display_name.to_owned(),
        }
    }
}

impl AiProvider for FakeProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn display_name(&self) -> &str {
        &self.display_name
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
                version: Some("1.0.0".into()),
                loaded_models: vec![LoadedModelInfo {
                    model_id: ModelId::new("llama-3.2-3b"),
                    recipe: Some(RecipeId::new("llamacpp")),
                    backend: Some(BackendId::new("vulkan")),
                    device: Some("AMD Radeon RX 7600".into()),
                    model_type: Some("llm".into()),
                }],
                max_loaded_models: Some(1),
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
        _request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "chat_stream",
            })
        })
    }
}

struct StubStorage;

impl ConversationRepository for StubStorage {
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
        Box::pin(async { Err(StorageError::NotFound("stub".into())) })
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

impl ProviderRepository for StubStorage {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert_provider(
        &self,
        _provider: ProviderConfig,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_provider<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

impl ModelSettingsRepository for StubStorage {
    fn get_model_settings<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _model_id: &'a ModelId,
    ) -> BoxFuture<'a, Result<Option<ModelUserSettings>, StorageError>> {
        Box::pin(async { Ok(None) })
    }

    fn upsert_model_settings(
        &self,
        _settings: ModelUserSettings,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

impl SettingsStore for StubStorage {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async { Ok(AppSettings::default()) })
    }

    fn save<'a>(&'a self, _settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }

    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async { Ok(AppSettings::default()) })
    }
}

impl SecretStore for StubStorage {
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

#[test]
fn open_backend_and_recipe_ids_preserve_unknown_server_values() {
    let backend = BackendId::new("npu-future-v2");
    let recipe = RecipeId::new("custom-engine");
    assert_eq!(backend.as_str(), "npu-future-v2");
    assert_eq!(recipe.as_str(), "custom-engine");

    let conv_a = ConversationId::new_ulid();
    let conv_b = ConversationId::new_ulid();
    let msg_id = MessageId::new_ulid();
    let prov_id = ProviderId::new_ulid();
    assert_ne!(conv_a, conv_b);
    assert_eq!(conv_a.as_str().len(), 26);
    assert_eq!(msg_id.as_str().len(), 26);
    assert_eq!(prov_id.as_str().len(), 26);
}

#[test]
fn model_capabilities_default_conservatively() {
    let caps = ModelCapabilities::default();
    assert_eq!(caps.supports_assistant_prefill, CapabilitySupport::Unknown);
    assert_eq!(caps.supports_extended_samplers, CapabilitySupport::Unknown);
    assert_eq!(caps.supports_reasoning, CapabilitySupport::Unknown);
    assert_eq!(caps.supports_vision, CapabilitySupport::Unknown);
    assert_eq!(caps.supports_tools, CapabilitySupport::Unknown);
    assert_eq!(caps.context_length, None);

    let provider_caps = ProviderCapabilities::default();
    assert!(!provider_caps.supports_lifecycle);
    assert!(!provider_caps.supports_catalog);
    assert!(!provider_caps.supports_per_model_options);
    assert!(!provider_caps.supports_hardware_telemetry);

    assert_eq!(
        ModelLoadPolicy::default(),
        ModelLoadPolicy::SingleActiveAutoUnload
    );
}

#[test]
fn secret_ref_rejects_raw_plaintext_values() {
    assert_eq!(
        SecretRef::parse("keyring:openai-prod").unwrap(),
        SecretRef::Keyring("openai-prod".into())
    );
    assert_eq!(
        SecretRef::parse("env:OPENAI_API_KEY").unwrap(),
        SecretRef::EnvVar("OPENAI_API_KEY".into())
    );
    assert!(matches!(
        SecretRef::parse("sk-raw-secret-12345"),
        Err(StorageError::InvalidSecretRef(_))
    ));
    assert!(matches!(
        SecretRef::parse(""),
        Err(StorageError::InvalidSecretRef(_))
    ));
    assert!(matches!(
        SecretRef::parse("keyring:"),
        Err(StorageError::InvalidSecretRef(_))
    ));
    assert!(matches!(
        SecretRef::parse("env:"),
        Err(StorageError::InvalidSecretRef(_))
    ));
    assert!(matches!(
        SecretRef::parse("env:BAD=NAME"),
        Err(StorageError::InvalidSecretRef(_))
    ));
}

#[test]
fn settings_validate_schema_version() {
    let valid = AppSettings::default();
    assert_eq!(valid.schema_version, AppSettings::CURRENT_SCHEMA_VERSION);
    assert_eq!(AppSettings::CURRENT_SCHEMA_VERSION, 1);
    assert_eq!(valid.theme, ThemePreference::System);
    assert_eq!(
        valid.model_load_policy,
        ModelLoadPolicy::SingleActiveAutoUnload
    );
    assert!(valid.validate().is_ok());

    let future = AppSettings {
        schema_version: AppSettings::CURRENT_SCHEMA_VERSION + 1,
        ..Default::default()
    };
    assert!(matches!(
        future.validate(),
        Err(StorageError::UnsupportedSchemaVersion {
            found: 2,
            supported: 1
        })
    ));

    let bad_scale = AppSettings {
        font_scale: f32::NAN,
        ..Default::default()
    };
    assert!(matches!(
        bad_scale.validate(),
        Err(StorageError::InvalidConfig(_))
    ));
}

#[test]
fn settings_validate_default_sampling_and_backward_compat_toml() {
    let legacy: AppSettings =
        serde_json::from_str(r#"{"schema_version": 1, "theme": "dark"}"#).unwrap();
    assert_eq!(legacy.default_sampling, SamplingParams::default());
    assert!(legacy.default_system_prompt.is_empty());
    assert!(legacy.validate().is_ok());

    let mut bad_temp = AppSettings::default();
    bad_temp.default_sampling.temperature = Some(f32::NAN);
    assert!(matches!(
        bad_temp.validate(),
        Err(StorageError::InvalidConfig(_))
    ));

    let mut bad_top_p = AppSettings::default();
    bad_top_p.default_sampling.top_p = Some(1.5);
    assert!(matches!(
        bad_top_p.validate(),
        Err(StorageError::InvalidConfig(_))
    ));

    let mut bad_max_tokens = AppSettings::default();
    bad_max_tokens.default_sampling.max_tokens = Some(0);
    assert!(matches!(
        bad_max_tokens.validate(),
        Err(StorageError::InvalidConfig(_))
    ));
}

#[test]
fn tool_approval_mode_defaults_to_ask_and_is_backward_compatible() {
    use kestrel_core::domain::ToolApprovalMode;

    assert_eq!(
        AppSettings::default().tool_approval_mode,
        ToolApprovalMode::AskEveryAction
    );
    let legacy: AppSettings = serde_json::from_str("{\"schema_version\":1}").unwrap();
    assert_eq!(legacy.tool_approval_mode, ToolApprovalMode::AskEveryAction);
}

#[test]
fn provider_registry_preserves_insertion_order_and_replaces_in_place() {
    let mut registry = ProviderRegistry::new();
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);

    let first = Arc::new(FakeProvider::new(
        "lemonade-local",
        ProviderKind::Lemonade,
        "Lemonade Local",
    ));
    let second = Arc::new(FakeProvider::new(
        "remote-openai",
        ProviderKind::OpenAiCompatible,
        "Remote OpenAI",
    ));

    assert!(registry.register(first).is_none());
    assert!(registry.register(second).is_none());
    assert_eq!(registry.len(), 2);

    let ordered_ids: Vec<&str> = registry.iter().map(|p| p.id().as_str()).collect();
    assert_eq!(ordered_ids, vec!["lemonade-local", "remote-openai"]);

    let first_updated = Arc::new(FakeProvider::new(
        "lemonade-local",
        ProviderKind::Lemonade,
        "Lemonade Updated",
    ));
    let replaced = registry.register(first_updated);
    assert_eq!(
        replaced.as_ref().map(|p| p.display_name()),
        Some("Lemonade Local")
    );

    let ordered_after_replace: Vec<(&str, &str)> = registry
        .iter()
        .map(|p| (p.id().as_str(), p.display_name()))
        .collect();
    assert_eq!(
        ordered_after_replace,
        vec![
            ("lemonade-local", "Lemonade Updated"),
            ("remote-openai", "Remote OpenAI"),
        ]
    );
    assert_eq!(
        registry
            .get(&ProviderId::new("lemonade-local"))
            .map(|p| p.display_name()),
        Some("Lemonade Updated")
    );

    let removed = registry.remove(&ProviderId::new("lemonade-local"));
    assert_eq!(
        removed.as_ref().map(|p| p.display_name()),
        Some("Lemonade Updated")
    );
    assert_eq!(registry.len(), 1);
    let remaining_ids: Vec<&str> = registry.iter().map(|p| p.id().as_str()).collect();
    assert_eq!(remaining_ids, vec!["remote-openai"]);
    assert!(registry.get(&ProviderId::new("lemonade-local")).is_none());
}

#[tokio::test]
async fn port_traits_are_object_safe_and_invocable_via_arc_dyn() {
    let provider: Arc<dyn AiProvider> = Arc::new(FakeProvider::new(
        "lemonade-local",
        ProviderKind::Lemonade,
        "Lemonade Local",
    ));
    let status = provider
        .health_check(CancellationToken::new())
        .await
        .unwrap();
    assert!(status.healthy);
    assert!(provider.as_model_lifecycle().is_none());
    assert!(provider.as_model_catalog().is_none());
    assert!(provider.as_model_options().is_none());
    assert!(provider.as_hardware_telemetry().is_none());

    let storage = Arc::new(StubStorage);
    let conv_repo: Arc<dyn ConversationRepository> = storage.clone();
    let prov_repo: Arc<dyn ProviderRepository> = storage.clone();
    let model_repo: Arc<dyn ModelSettingsRepository> = storage.clone();
    let settings_store: Arc<dyn SettingsStore> = storage.clone();
    let secret_store: Arc<dyn SecretStore> = storage;

    let conv_id = ConversationId::new_ulid();
    let msg_id = MessageId::new_ulid();
    assert!(conv_repo.list_conversations().await.unwrap().is_empty());
    assert!(
        conv_repo
            .list_active_branch(&conv_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        conv_repo
            .delete_message_subtree(&conv_id, &msg_id)
            .await
            .unwrap(),
        None
    );
    assert!(conv_repo.search_fts("RDNA3", 10).await.unwrap().is_empty());

    assert!(prov_repo.list_providers().await.unwrap().is_empty());
    assert!(
        model_repo
            .get_model_settings(&ProviderId::new("p1"), &ModelId::new("m1"))
            .await
            .unwrap()
            .is_none()
    );

    let loaded = settings_store.load().await.unwrap();
    settings_store.save(&loaded).await.unwrap();
    assert_eq!(
        secret_store
            .resolve(&ProviderId::new("p1"), &SecretRef::SessionOnly)
            .await
            .unwrap(),
        None
    );

    // Ensure optional provider trait objects and message/chat domain types are object-safe and reachable.
    let _lifecycle: Option<Arc<dyn ModelLifecycle>> = None;
    let _catalog: Option<Arc<dyn ModelCatalog>> = None;
    let _options: Option<Arc<dyn ModelOptions>> = None;
    let _telemetry: Option<Arc<dyn HardwareTelemetry>> = None;
    let _pull_stream: Option<PullProgressStream> = None;

    assert_eq!(
        SecretRef::Keyring("k1".into())
            .to_storage_string()
            .as_deref(),
        Some("keyring:k1")
    );
    assert_eq!(
        SecretRef::EnvVar("API_KEY".into())
            .to_storage_string()
            .as_deref(),
        Some("env:API_KEY")
    );
    assert_eq!(SecretRef::SessionOnly.to_storage_string(), None);

    assert_eq!(
        "lemonade".parse::<ProviderKind>().unwrap(),
        ProviderKind::Lemonade
    );
    assert_eq!(
        "openai_compatible".parse::<ProviderKind>().unwrap(),
        ProviderKind::OpenAiCompatible
    );
    assert_eq!(
        "assistant".parse::<MessageRole>().unwrap(),
        MessageRole::Assistant
    );
    assert_eq!(
        "streaming".parse::<MessageStatus>().unwrap(),
        MessageStatus::Streaming
    );

    let partial_settings: AppSettings =
        serde_json::from_str(r#"{"schema_version": 1, "theme": "light"}"#).unwrap();
    assert_eq!(partial_settings.theme, ThemePreference::Light);
    assert_eq!(partial_settings.font_scale, 1.0);
    assert!(serde_json::from_str::<AppSettings>(r#"{"theme": "light"}"#).is_err());

    let _msg = Message {
        id: msg_id,
        conversation_id: conv_id,
        parent_id: None,
        role: MessageRole::User,
        content: "hello".into(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: Some(TokenUsage::default()),
        metadata: serde_json::json!({}),
        created_at: 0,
        completed_at: Some(0),
    };
    let _req = ChatRequest {
        model: ModelId::new("m1"),
        messages: vec![ChatMessage::text(MessageRole::User, "hi")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };
    let _evt = ChatStreamEvent::Finished {
        finish_reason: FinishReason::Stop,
    };
    let _load_opts = LoadOptions::default();
    let _model_load_opts = ModelLoadOptions::default();
    let _pull_req = PullRequest::catalog(ModelId::new("m1"));
    let _sys_info: Option<(SystemInfo, SystemStats, InferenceStats)> = None;
    let _err: CoreError = ProviderError::InsecureEndpointBlocked {
        endpoint: "http://example.com".into(),
    }
    .into();
}

struct MinimalCatalogAndOptions;

impl ModelCatalog for MinimalCatalogAndOptions {
    fn pull_model(
        &self,
        _request: PullRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<kestrel_core::ports::provider::PullProgressStream, ProviderError>>
    {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "pull_model",
            })
        })
    }

    fn delete_model<'a>(
        &'a self,
        _model_id: &'a ModelId,
        _confirm: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async { Ok(()) })
    }
}

impl ModelOptions for MinimalCatalogAndOptions {
    fn save_model_options<'a>(
        &'a self,
        _model_id: &'a ModelId,
        _options: ModelLoadOptions,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn m4_domain_types_and_port_defaults_roundtrip() {
    use kestrel_core::domain::{
        DownloadAction, DownloadInfo, GpuDeviceInfo, ModelServerOptions, PullProgressEvent,
        StorageInfo,
    };

    assert_eq!(DownloadAction::Pause.as_str(), "pause");
    assert_eq!(DownloadAction::Resume.as_str(), "resume");
    assert_eq!(DownloadAction::Cancel.as_str(), "cancel");

    let server_opts = ModelServerOptions {
        model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
        recipe: Some(RecipeId::new("llamacpp")),
        ctx_size: Some(-1),
        resolved_ctx_size: Some(4096),
        backend: Some(BackendId::new("vulkan")),
        device: Some(String::new()),
        extra_args: Some("--parallel 1".into()),
        merge_args: Some(true),
        saved: serde_json::json!({}),
        defaults: serde_json::json!({"llamacpp_backend": "vulkan"}),
    };
    let roundtripped: ModelServerOptions =
        serde_json::from_str(&serde_json::to_string(&server_opts).unwrap()).unwrap();
    assert_eq!(roundtripped, server_opts);

    let dl = DownloadInfo {
        id: "dl-1".into(),
        model_id: Some(ModelId::new("Qwen3-4B-GGUF")),
        status: "downloading".into(),
        file: Some("qwen3.gguf".into()),
        downloaded_bytes: Some(512),
        total_bytes: Some(1024),
        percent: Some(50.0),
        paused: false,
    };
    let dl_rt: DownloadInfo = serde_json::from_str(&serde_json::to_string(&dl).unwrap()).unwrap();
    assert_eq!(dl_rt, dl);

    let progress = PullProgressEvent {
        status: "downloading".into(),
        download_id: Some("dl-1".into()),
        file: Some("model.gguf".into()),
        downloaded_bytes: Some(100),
        total_bytes: Some(200),
        percent: Some(50.0),
        done: false,
    };
    let progress_rt: PullProgressEvent =
        serde_json::from_str(&serde_json::to_string(&progress).unwrap()).unwrap();
    assert_eq!(progress_rt, progress);

    let sys = SystemInfo {
        os: Some("Linux".into()),
        cpu: Some("i7-8700K".into()),
        total_ram_bytes: Some(16_000_000_000),
        gpus: vec![GpuDeviceInfo {
            name: "AMD Radeon RX 7600 (gfx1102)".into(),
            vendor: "amd_gpu".into(),
            family: Some("gfx1102".into()),
            vram_bytes: Some(8_589_934_592),
            virtual_mem_bytes: Some(8_375_186_227),
            integrated: Some(false),
            available: true,
        }],
        model_storage: Some(StorageInfo {
            path: "/home/user/.cache/huggingface/hub".into(),
            free_bytes: 200_000_000_000,
            used_bytes: 300_000_000_000,
            total_bytes: 500_000_000_000,
        }),
        recipes: Vec::new(),
        raw: serde_json::json!({}),
    };
    let sys_rt: SystemInfo = serde_json::from_str(&serde_json::to_string(&sys).unwrap()).unwrap();
    assert_eq!(sys_rt, sys);

    let catalog: Arc<dyn ModelCatalog> = Arc::new(MinimalCatalogAndOptions);
    assert!(matches!(
        catalog.list_downloads(CancellationToken::new()).await,
        Err(ProviderError::Unsupported { .. })
    ));
    assert!(matches!(
        catalog
            .control_download("dl-1", DownloadAction::Pause, CancellationToken::new())
            .await,
        Err(ProviderError::Unsupported { .. })
    ));

    let opts: Arc<dyn ModelOptions> = Arc::new(MinimalCatalogAndOptions);
    assert!(matches!(
        opts.get_model_options(&ModelId::new("m1"), CancellationToken::new())
            .await,
        Err(ProviderError::Unsupported { .. })
    ));
}

#[test]
fn sensitive_custom_header_guard_and_redacted_debug() {
    use std::collections::BTreeMap;

    use kestrel_core::domain::{is_non_loopback_plain_http, is_sensitive_custom_header};
    use kestrel_core::events::{AppCommand, ControlEvent, ProviderSecretUpdate};

    for sensitive in [
        "Authorization",
        "authorization",
        "x-api-key",
        "Api-Key",
        "Proxy-Authorization",
        "Cookie",
        "Set-Cookie",
        "X-Auth-Token",
        "X-Access-Token",
        "X-Custom-Api-Key",
        "X-Provider-Secret",
        "X-Secret",
    ] {
        assert!(
            is_sensitive_custom_header(sensitive),
            "expected '{sensitive}' to be classified as sensitive"
        );
    }

    for allowed in [
        "HTTP-Referer",
        "X-Title",
        "OpenAI-Organization",
        "OpenAI-Project",
        "Accept",
        "User-Agent",
    ] {
        assert!(
            !is_sensitive_custom_header(allowed),
            "expected '{allowed}' to be allowed as non-secret metadata header"
        );
    }

    for non_loopback_http in [
        "http://api.example.com",
        "http://192.168.1.50:8000/v1",
        "HTTP://10.0.0.5:11434",
        " http://remote.lan/api ",
    ] {
        assert!(
            is_non_loopback_plain_http(non_loopback_http),
            "expected '{non_loopback_http}' to be flagged as non-loopback plain HTTP"
        );
    }

    for safe_or_loopback in [
        "https://api.openai.com",
        "http://127.0.0.1:13305",
        "http://127.0.1.1:8080",
        "http://localhost:11434",
        "http://LOCALHOST.:8000",
        "http://[::1]:8080",
        "",
        "not-a-url",
    ] {
        assert!(
            !is_non_loopback_plain_http(safe_or_loopback),
            "expected '{safe_or_loopback}' NOT to be flagged as non-loopback plain HTTP"
        );
    }

    let mut headers = BTreeMap::new();
    headers.insert("X-Title".into(), "super-private-header-val".into());
    let cfg = ProviderConfig {
        id: ProviderId::new("openai-1"),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "OpenAI".into(),
        base_url: "https://api.openai.com".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: Some(SecretRef::Keyring("openai-1".into())),
        allow_insecure_http: false,
        custom_headers: headers,
        custom_models: vec!["gpt-4o-mini".into()],
        request_timeout_secs: Some(60),
        created_at: 1,
        updated_at: 2,
    };
    let cfg_dbg = format!("{cfg:?}");
    assert!(
        cfg_dbg.contains("X-Title"),
        "expected header key in {cfg_dbg}"
    );
    assert!(
        cfg_dbg.contains("<redacted>"),
        "expected <redacted> marker in {cfg_dbg}"
    );
    assert!(
        !cfg_dbg.contains("super-private-header-val"),
        "custom header value leaked in Debug output: {cfg_dbg}"
    );

    let keyring_update = ProviderSecretUpdate::StoreKeyring {
        key: "k1".into(),
        secret: "sk-secret-123".into(),
    };
    let keyring_dbg = format!("{keyring_update:?}");
    assert!(keyring_dbg.contains("k1") && keyring_dbg.contains("<redacted>"));
    assert!(!keyring_dbg.contains("sk-secret-123"));

    let session_update = ProviderSecretUpdate::SetSessionOnly("sk-session-456".into());
    let session_dbg = format!("{session_update:?}");
    assert!(session_dbg.contains("<redacted>"));
    assert!(!session_dbg.contains("sk-session-456"));

    // Verify SaveProvider, DeleteProvider, and ProviderDeleted command/event shapes compile.
    let save_cmd = AppCommand::SaveProvider {
        config: cfg.clone(),
        secret_update: keyring_update,
    };
    assert!(!format!("{save_cmd:?}").contains("sk-secret-123"));
    let _del_cmd = AppCommand::DeleteProvider {
        provider_id: cfg.id.clone(),
    };
    let _del_evt = ControlEvent::ProviderDeleted {
        provider_id: cfg.id,
    };
}

#[test]
fn parse_huggingface_gguf_pull_request_handles_urls_direct_files_and_user_namespace() {
    use kestrel_core::domain::parse_huggingface_gguf_pull_request;

    let req_url = parse_huggingface_gguf_pull_request(
        "https://huggingface.co/janhq/Jan-v3.5-4B-gguf",
        "Q4_K_M",
        "",
    )
    .expect("HF repo URL parses");
    assert_eq!(req_url.model_id.as_str(), "user.Jan-v3.5-4B-Q4_K_M");
    assert_eq!(
        req_url.checkpoint.as_deref(),
        Some("janhq/Jan-v3.5-4B-gguf:Q4_K_M")
    );
    assert_eq!(
        req_url.recipe.as_ref().map(|r| r.as_str()),
        Some("llamacpp")
    );

    let req_blob = parse_huggingface_gguf_pull_request(
        "https://huggingface.co/janhq/Jan-v3.5-4B-gguf/blob/main/Jan-v3.5-4B-Q4_K_XL.gguf",
        "",
        "",
    )
    .expect("HF blob URL extracts quantization");
    assert_eq!(req_blob.model_id.as_str(), "user.Jan-v3.5-4B-Q4_K_XL");
    assert_eq!(
        req_blob.checkpoint.as_deref(),
        Some("janhq/Jan-v3.5-4B-gguf:Q4_K_XL")
    );

    let req_inline = parse_huggingface_gguf_pull_request("janhq/Jan-v3.5-4B-gguf:Q8_0", "", "")
        .expect("owner/repo:quant parses");
    assert_eq!(req_inline.model_id.as_str(), "user.Jan-v3.5-4B-Q8_0");
    assert_eq!(
        req_inline.checkpoint.as_deref(),
        Some("janhq/Jan-v3.5-4B-gguf:Q8_0")
    );

    assert!(parse_huggingface_gguf_pull_request("not-a-repo", "Q4_K_M", "").is_err());
}

#[test]
fn parse_huggingface_pull_request_supports_non_gguf_recipes_and_dot_variants() {
    use kestrel_core::domain::parse_huggingface_pull_request;

    // Non-GGUF Safetensors repo auto-detects `transformers` with NO bogus `:Q4_K_M`.
    let omni =
        parse_huggingface_pull_request("https://huggingface.co/LiquidAI/LFM3-Omni-2B", "", "", "")
            .expect("non-GGUF HF URL parses");
    assert_eq!(omni.model_id.as_str(), "user.LFM3-Omni-2B");
    assert_eq!(omni.checkpoint.as_deref(), Some("LiquidAI/LFM3-Omni-2B"));
    assert_eq!(
        omni.recipe.as_ref().map(|r| r.as_str()),
        Some("transformers")
    );

    // Explicit GGUF repo auto-detects `llamacpp` + `Q4_K_M`.
    let omni_gguf = parse_huggingface_pull_request(
        "https://huggingface.co/LiquidAI/LFM3-Omni-2B-GGUF",
        "",
        "",
        "",
    )
    .expect("GGUF repo auto-detects llamacpp");
    assert_eq!(omni_gguf.model_id.as_str(), "user.LFM3-Omni-2B-Q4_K_M");
    assert_eq!(
        omni_gguf.checkpoint.as_deref(),
        Some("LiquidAI/LFM3-Omni-2B-GGUF:Q4_K_M")
    );
    assert_eq!(
        omni_gguf.recipe.as_ref().map(|r| r.as_str()),
        Some("llamacpp")
    );

    // Direct GGUF file URL using `.Q4_K_M.gguf` dot separator extracts quantization cleanly.
    let dot_blob = parse_huggingface_pull_request(
        "https://huggingface.co/LiquidAI/LFM3-Omni-2B-GGUF/blob/main/LFM3-Omni-2B.Q4_K_M.gguf",
        "",
        "",
        "",
    )
    .expect("dot-separated GGUF URL parses");
    assert_eq!(dot_blob.model_id.as_str(), "user.LFM3-Omni-2B-Q4_K_M");
    assert_eq!(
        dot_blob.checkpoint.as_deref(),
        Some("LiquidAI/LFM3-Omni-2B-GGUF:Q4_K_M")
    );

    // Explicit recipe override (e.g. `flm`) and custom name override.
    let custom = parse_huggingface_pull_request(
        "https://huggingface.co/LiquidAI/LFM3-Omni-2B",
        "",
        "my-omni",
        "flm",
    )
    .expect("explicit recipe override parses");
    assert_eq!(custom.model_id.as_str(), "user.my-omni");
    assert_eq!(custom.checkpoint.as_deref(), Some("LiquidAI/LFM3-Omni-2B"));
    assert_eq!(custom.recipe.as_ref().map(|r| r.as_str()), Some("flm"));
}

#[test]
fn parse_huggingface_repo_id_and_bf16_dory2_variants_build_exact_pull_request() {
    use kestrel_core::domain::{
        PullVariantInfo, PullVariantsInfo, build_pull_request_from_variant,
        parse_huggingface_pull_request, parse_huggingface_repo_id,
    };

    assert_eq!(
        parse_huggingface_repo_id(
            "https://huggingface.co/nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF"
        )
        .unwrap(),
        "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF"
    );
    assert_eq!(
        parse_huggingface_repo_id(
            "https://huggingface.co/nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF/blob/main/NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16.gguf"
        )
        .unwrap(),
        "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF"
    );
    assert_eq!(
        parse_huggingface_repo_id("nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF:BF16").unwrap(),
        "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF"
    );

    // Direct BF16 file URL extracts BF16 cleanly (never forcing Q4_K_M).
    let direct_bf16 = parse_huggingface_pull_request(
        "https://huggingface.co/nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF/blob/main/NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16.gguf",
        "",
        "",
        "",
    )
    .unwrap();
    assert_eq!(
        direct_bf16.model_id.as_str(),
        "user.NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16"
    );
    assert_eq!(
        direct_bf16.checkpoint.as_deref(),
        Some("nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF:BF16")
    );
    assert_eq!(
        direct_bf16.recipe.as_ref().map(|r| r.as_str()),
        Some("llamacpp")
    );

    // Inspected single-BF16 repo builds exact PullRequest with discovered variant, labels, and mmproj.
    let info = PullVariantsInfo {
        checkpoint: "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF".into(),
        source: "huggingface".into(),
        recipe: "llamacpp".into(),
        repo_kind: "gguf".into(),
        suggested_name: "NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF".into(),
        suggested_labels: vec!["chat".into(), "reasoning".into()],
        mmproj_files: vec!["mmproj-f16.gguf".into()],
        draft_files: Vec::new(),
        variants: vec![PullVariantInfo {
            name: "BF16".into(),
            primary_file: "NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16.gguf".into(),
            draft_file: None,
            files: vec!["NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16.gguf".into()],
            sharded: false,
            size_bytes: 8_243_634_912,
        }],
    };
    let req = build_pull_request_from_variant(&info, info.variants.first(), "", None, "");
    assert_eq!(
        req.model_id.as_str(),
        "user.NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16"
    );
    assert_eq!(
        req.checkpoint.as_deref(),
        Some("nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF:BF16")
    );
    assert_eq!(req.recipe.as_ref().map(|r| r.as_str()), Some("llamacpp"));
    assert_eq!(req.mmproj.as_deref(), Some("mmproj-f16.gguf"));
    assert_eq!(req.labels, vec!["chat", "reasoning"]);
    assert_eq!(req.source.as_deref(), Some("huggingface"));
}

#[test]
fn model_info_is_text_generation_model_filters_embeddings_rerankers_and_non_chat_models() {
    use kestrel_core::domain::{ModelCapabilities, ModelId, ModelInfo, ProviderId, RecipeId};

    let make = |id: &str, recipe: Option<&str>, labels: &[&str]| ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade"),
        display_name: id.to_owned(),
        recipe: recipe.map(RecipeId::new),
        backend: None,
        size_bytes: None,
        downloaded: true,
        loaded: false,
        labels: labels.iter().map(|s| (*s).to_owned()).collect(),
        capabilities: ModelCapabilities::default(),
    };

    // Text-generation / omni chat models remain visible.
    assert!(make("LFM3-1.7B-GGUF", Some("llamacpp"), &[]).is_text_generation_model());
    assert!(make("LFM3-Omni-2B-Q4_K_M", Some("llamacpp"), &["vision"]).is_text_generation_model());
    assert!(make("Qwen3.5-9B-GGUF", Some("llamacpp"), &["tools"]).is_text_generation_model());
    assert!(make("Gemma-4-E4B-it-GGUF", Some("llamacpp"), &[]).is_text_generation_model());

    // Embeddings, rerankers, speech, and image-gen models are omitted.
    assert!(!make("bge-reranker-v2-m3-GGUF", Some("llamacpp"), &[]).is_text_generation_model());
    assert!(
        !make("nomic-embed-text-v2-moe-GGUF", Some("llamacpp"), &[]).is_text_generation_model()
    );
    assert!(!make("jina-reranker-v1-tiny-en-GGUF", None, &[]).is_text_generation_model());
    assert!(!make("all-MiniLM-L6-v2", None, &[]).is_text_generation_model());
    assert!(!make("custom-model", Some("llamacpp"), &["embeddings"]).is_text_generation_model());
    assert!(!make("custom-model", Some("llamacpp"), &["reranking"]).is_text_generation_model());
    assert!(!make("custom-model", Some("whispercpp"), &[]).is_text_generation_model());
    assert!(!make("custom-model", Some("kokoro"), &[]).is_text_generation_model());
    assert!(!make("SDXL-Turbo", Some("sd-cpp"), &[]).is_text_generation_model());
}
