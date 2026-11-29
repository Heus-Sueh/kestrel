//! Headless core runtime loop, UI handle, provider orchestration, and validated settings service.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::{RwLock as AsyncRwLock, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::domain::{
    AppSettings, ChatMessage, ChatRequest, ChatStreamEvent, ConversationId, ConversationSummary,
    InferenceStats, LoadOptions, MessageId, MessageRole, ModelId, ModelListFilter, ModelLoadState,
    ProviderConfig, ProviderId, ProviderKind, SamplingParams, TokenUsage,
};
use crate::error::{CoreError, ProviderError};
use crate::events::{
    AppCommand, COMMAND_CHANNEL_CAPACITY, CONTROL_CHANNEL_CAPACITY, ControlEvent, RepaintSignal,
    StreamDelta, StreamDeltaCoalescer, emit_control_event,
};
use crate::model_service::{ModelEnsureOutcome, ModelService, ModelSwitchError};
use crate::ports::provider::{
    AiProvider, ProviderFactory, ProviderRegistry, UnsupportedProviderFactory,
};
use crate::ports::storage::{
    ConversationRepository, ProviderRepository, SecretStore, SettingsStore,
};

const STATS_FETCH_TIMEOUT: Duration = Duration::from_secs(2);

/// Port dependencies injected into [`AppCore::spawn`] by the composition root.
#[derive(Clone)]
pub struct CoreDependencies {
    pub settings: Arc<dyn SettingsStore>,
    pub conversations: Arc<dyn ConversationRepository>,
    pub providers: Arc<dyn ProviderRepository>,
    pub secrets: Arc<dyn SecretStore>,
    pub provider_factory: Arc<dyn ProviderFactory>,
}

impl CoreDependencies {
    /// Creates [`CoreDependencies`] with [`UnsupportedProviderFactory`] until a concrete factory is wired.
    #[must_use]
    pub fn new(
        settings: Arc<dyn SettingsStore>,
        conversations: Arc<dyn ConversationRepository>,
        providers: Arc<dyn ProviderRepository>,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        Self {
            settings,
            conversations,
            providers,
            secrets,
            provider_factory: Arc::new(UnsupportedProviderFactory),
        }
    }

    /// Replaces the [`ProviderFactory`] used to build concrete [`AiProvider`] adapters.
    #[must_use]
    pub fn with_provider_factory(mut self, provider_factory: Arc<dyn ProviderFactory>) -> Self {
        self.provider_factory = provider_factory;
        self
    }
}

impl fmt::Debug for CoreDependencies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreDependencies").finish_non_exhaustive()
    }
}

/// Headless application service enforcing validation before persisting [`AppSettings`].
#[derive(Clone)]
pub struct SettingsService {
    store: Arc<dyn SettingsStore>,
}

impl SettingsService {
    /// Creates a [`SettingsService`] backed by the provided [`SettingsStore`] port.
    #[must_use]
    pub fn new(store: Arc<dyn SettingsStore>) -> Self {
        Self { store }
    }

    /// Loads settings from storage and validates schema version and field bounds.
    pub async fn load(&self) -> Result<AppSettings, CoreError> {
        let settings = self.store.load().await?;
        settings.validate()?;
        Ok(settings)
    }

    /// Validates `settings` before delegating atomic persistence to [`SettingsStore::save`].
    pub async fn update(&self, settings: AppSettings) -> Result<AppSettings, CoreError> {
        settings.validate()?;
        self.store.save(&settings).await?;
        Ok(settings)
    }

    /// Resets `settings.toml` to validated defaults without deleting SQLite data.
    pub async fn reset(&self) -> Result<AppSettings, CoreError> {
        let defaults = self.store.reset().await?;
        defaults.validate()?;
        Ok(defaults)
    }
}

impl fmt::Debug for SettingsService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsService").finish_non_exhaustive()
    }
}

/// UI-facing handle for sending commands and draining reliable control events and stream deltas.
#[derive(Debug)]
pub struct CoreHandle {
    command_tx: mpsc::Sender<AppCommand>,
    control_rx: mpsc::Receiver<ControlEvent>,
    coalescer: StreamDeltaCoalescer,
    shutdown_token: CancellationToken,
}

impl CoreHandle {
    /// Enqueues an [`AppCommand`] without blocking the caller thread.
    pub fn send_command(&self, cmd: AppCommand) -> Result<(), CoreError> {
        self.command_tx.try_send(cmd).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => CoreError::ChannelFull,
            mpsc::error::TrySendError::Closed(_) => CoreError::ChannelClosed,
        })
    }

    /// Non-blocking poll for the next mandatory [`ControlEvent`].
    ///
    /// **Consumer ordering contract:** Always drain all pending control events
    /// *before* calling [`Self::drain_stream_deltas`] (or prefer
    /// [`Self::poll_frame_updates`]), then apply deltas before control events.
    /// Because background producers call `StreamDeltaCoalescer::flush_stream`
    /// before sending terminal `ControlEvent`s, polling controls first establishes
    /// a happens-before barrier guaranteeing every delta for an observed terminal
    /// event is already included in the subsequent delta drain.
    pub fn try_recv_control(&mut self) -> Option<ControlEvent> {
        self.control_rx.try_recv().ok()
    }

    /// Async receive for the next mandatory [`ControlEvent`].
    pub async fn recv_control(&mut self) -> Option<ControlEvent> {
        self.control_rx.recv().await
    }

    /// Drains all buffered coalesced [`StreamDelta`] items in deterministic stream order.
    ///
    /// Callers polling manually must drain [`Self::try_recv_control`] *before*
    /// calling this method (or use [`Self::poll_frame_updates`]) so no terminal
    /// control event is observed ahead of its pre-flush deltas.
    #[must_use]
    pub fn drain_stream_deltas(&self) -> Vec<StreamDelta> {
        self.coalescer.drain_ready()
    }

    /// Polls all currently queued frame updates in race-free order.
    ///
    /// Drains all pending [`ControlEvent`]s first and then drains coalesced
    /// [`StreamDelta`]s, returning `(deltas, controls)` so the UI applies all
    /// deltas before folding terminal control events without risking a race
    /// between `push_* + flush_stream` and `emit_control_event`.
    #[must_use]
    pub fn poll_frame_updates(&mut self) -> (Vec<StreamDelta>, Vec<ControlEvent>) {
        let mut controls = Vec::new();
        while let Some(evt) = self.try_recv_control() {
            controls.push(evt);
        }
        let deltas = self.drain_stream_deltas();
        (deltas, controls)
    }

    /// Borrows the shared [`StreamDeltaCoalescer`] for background streaming tasks.
    #[must_use]
    pub fn coalescer(&self) -> &StreamDeltaCoalescer {
        &self.coalescer
    }

    /// Returns a cloned bounded command sender for lifecycle/shutdown coordination.
    #[must_use]
    pub fn command_sender(&self) -> mpsc::Sender<AppCommand> {
        self.command_tx.clone()
    }

    /// Returns a cloned [`CancellationToken`] cancelled when the core shuts down.
    #[must_use]
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown_token.clone()
    }
}

/// Background runtime coordinating commands, validated services, and clean shutdown.
#[derive(Debug, Clone, Copy)]
pub struct AppCore;

impl AppCore {
    /// Spawns the `AppCore` background command loop on the active Tokio runtime.
    #[must_use]
    pub fn spawn(
        deps: CoreDependencies,
        repaint: Arc<dyn RepaintSignal>,
    ) -> (CoreHandle, JoinHandle<()>) {
        let coalescer = StreamDeltaCoalescer::new(Arc::clone(&repaint));
        Self::spawn_with_coalescer(deps, repaint, coalescer)
    }

    /// Spawns `AppCore` using a caller-provided [`StreamDeltaCoalescer`].
    #[must_use]
    pub fn spawn_with_coalescer(
        deps: CoreDependencies,
        repaint: Arc<dyn RepaintSignal>,
        coalescer: StreamDeltaCoalescer,
    ) -> (CoreHandle, JoinHandle<()>) {
        let (command_tx, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (control_tx, control_rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);
        let shutdown_token = CancellationToken::new();

        let task_shutdown = shutdown_token.clone();
        let task_coalescer = coalescer.clone();
        let join_handle = tokio::spawn(run_event_loop(
            deps,
            repaint,
            task_coalescer,
            command_rx,
            control_tx,
            task_shutdown,
        ));

        let handle = CoreHandle {
            command_tx,
            control_rx,
            coalescer,
            shutdown_token,
        };

        (handle, join_handle)
    }
}

#[derive(Clone)]
struct ActiveStreamEntry {
    provider_id: ProviderId,
    model_id: ModelId,
    cancel: CancellationToken,
}

struct ActiveStreamGuard {
    conversation_id: ConversationId,
    active_streams: Arc<StdMutex<HashMap<ConversationId, ActiveStreamEntry>>>,
    released: bool,
}

impl ActiveStreamGuard {
    fn release(&mut self) {
        if !self.released {
            self.released = true;
            let mut guard = self
                .active_streams
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.remove(&self.conversation_id);
        }
    }
}

impl Drop for ActiveStreamGuard {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone)]
struct RuntimeCtx {
    deps: CoreDependencies,
    settings_service: SettingsService,
    model_service: ModelService,
    registry: Arc<AsyncRwLock<ProviderRegistry>>,
    active_streams: Arc<StdMutex<HashMap<ConversationId, ActiveStreamEntry>>>,
    coalescer: StreamDeltaCoalescer,
    control_tx: mpsc::Sender<ControlEvent>,
    repaint: Arc<dyn RepaintSignal>,
    shutdown_token: CancellationToken,
}

async fn run_event_loop(
    deps: CoreDependencies,
    repaint: Arc<dyn RepaintSignal>,
    coalescer: StreamDeltaCoalescer,
    mut command_rx: mpsc::Receiver<AppCommand>,
    control_tx: mpsc::Sender<ControlEvent>,
    shutdown_token: CancellationToken,
) {
    let ctx = RuntimeCtx {
        settings_service: SettingsService::new(Arc::clone(&deps.settings)),
        model_service: ModelService::new(),
        registry: Arc::new(AsyncRwLock::new(ProviderRegistry::new())),
        active_streams: Arc::new(StdMutex::new(HashMap::new())),
        deps,
        coalescer,
        control_tx,
        repaint,
        shutdown_token,
    };

    let mut registry_hydrated = false;
    let mut tasks = JoinSet::new();

    loop {
        tokio::select! {
            biased;
            () = ctx.shutdown_token.cancelled() => {
                tracing::debug!("AppCore shutting down via cancellation token");
                drain_active_streams_and_tasks(&ctx.active_streams, &mut tasks).await;
                let _ = emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                break;
            }
            Some(join_res) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(err) = join_res {
                    tracing::warn!(error = %err, "background core task panicked or aborted");
                }
            }
            maybe_cmd = command_rx.recv() => {
                match maybe_cmd {
                    Some(AppCommand::Shutdown) => {
                        tracing::debug!("AppCore received Shutdown command");
                        ctx.shutdown_token.cancel();
                        drain_active_streams_and_tasks(&ctx.active_streams, &mut tasks).await;
                        let _ = emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                        break;
                    }
                    Some(cmd) => {
                        dispatch_command(cmd, &ctx, &mut registry_hydrated, &mut tasks).await;
                    }
                    None => {
                        tracing::debug!("AppCommand senders dropped; shutting down AppCore");
                        ctx.shutdown_token.cancel();
                        drain_active_streams_and_tasks(&ctx.active_streams, &mut tasks).await;
                        let _ = emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn drain_active_streams_and_tasks(
    active_streams: &StdMutex<HashMap<ConversationId, ActiveStreamEntry>>,
    tasks: &mut JoinSet<()>,
) {
    let tokens: Vec<CancellationToken> = {
        let guard = active_streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.values().map(|entry| entry.cancel.clone()).collect()
    };
    for token in tokens {
        token.cancel();
    }

    while let Some(res) = tasks.join_next().await {
        if let Err(err) = res {
            tracing::warn!(error = %err, "background core task failed while draining shutdown");
        }
    }
}

async fn dispatch_command(
    cmd: AppCommand,
    ctx: &RuntimeCtx,
    registry_hydrated: &mut bool,
    tasks: &mut JoinSet<()>,
) {
    match cmd {
        AppCommand::LoadInitialState => {
            let event = match load_initial_state(ctx, registry_hydrated).await {
                Ok((settings, conversations, providers)) => ControlEvent::InitialStateLoaded {
                    settings,
                    conversations,
                    providers,
                },
                Err(err) => {
                    tracing::error!(error = %err, "failed to load initial state");
                    ControlEvent::ErrorBanner(err.to_string())
                }
            };
            emit_ignoring_closed(ctx, event).await;
        }
        AppCommand::UpdateSettings(next) => {
            let event = match ctx.settings_service.update(next).await {
                Ok(saved) => ControlEvent::SettingsUpdated(saved),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to update settings");
                    ControlEvent::ErrorBanner(err.to_string())
                }
            };
            emit_ignoring_closed(ctx, event).await;
        }
        AppCommand::ResetSettings => {
            let event = match ctx.settings_service.reset().await {
                Ok(defaults) => ControlEvent::SettingsUpdated(defaults),
                Err(err) => {
                    tracing::error!(error = %err, "failed to reset settings");
                    ControlEvent::ErrorBanner(err.to_string())
                }
            };
            emit_ignoring_closed(ctx, event).await;
        }
        AppCommand::ProbeProvider { provider_id } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_probe_provider(task_ctx, provider_id, provider).await;
            });
        }
        AppCommand::RefreshModels {
            provider_id,
            filter,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_refresh_models(task_ctx, provider_id, provider, filter).await;
            });
        }
        AppCommand::LoadModel {
            provider_id,
            model_id,
            options,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_load_model(task_ctx, provider_id, provider, model_id, options).await;
            });
        }
        AppCommand::UnloadModel {
            provider_id,
            model_id,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_unload_model(task_ctx, provider_id, provider, model_id).await;
            });
        }
        AppCommand::SendQuickPrompt {
            conversation_id,
            provider_id,
            model_id,
            prompt,
        } => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            let stream_cancel = ctx.shutdown_token.child_token();
            let already_active = {
                let mut guard = ctx
                    .active_streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if guard.contains_key(&conversation_id) {
                    true
                } else {
                    guard.insert(
                        conversation_id.clone(),
                        ActiveStreamEntry {
                            provider_id: provider_id.clone(),
                            model_id: model_id.clone(),
                            cancel: stream_cancel.clone(),
                        },
                    );
                    false
                }
            };

            if already_active {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ErrorBanner(format!(
                        "generation already in progress for conversation '{conversation_id}'"
                    )),
                )
                .await;
                return;
            }

            let provider = ctx.registry.read().await.get(&provider_id).cloned();
            let task_ctx = ctx.clone();
            tasks.spawn(async move {
                run_quick_prompt(
                    task_ctx,
                    conversation_id,
                    provider_id,
                    provider,
                    model_id,
                    prompt,
                    stream_cancel,
                )
                .await;
            });
        }
        AppCommand::CancelGeneration { conversation_id } => {
            let cancel = {
                let guard = ctx
                    .active_streams
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard
                    .get(&conversation_id)
                    .map(|entry| entry.cancel.clone())
            };
            if let Some(token) = cancel {
                token.cancel();
            }
        }
        AppCommand::UpdateProviderConfig(config) => {
            ensure_registry_hydrated(ctx, registry_hydrated).await;
            handle_update_provider_config(ctx, config, tasks).await;
        }
        AppCommand::Shutdown => {}
    }
}

async fn emit_ignoring_closed(ctx: &RuntimeCtx, event: ControlEvent) {
    if emit_control_event(&ctx.control_tx, ctx.repaint.as_ref(), event)
        .await
        .is_err()
    {
        tracing::debug!("ControlEvent receiver closed before delivery");
    }
}

async fn load_initial_state(
    ctx: &RuntimeCtx,
    registry_hydrated: &mut bool,
) -> Result<(AppSettings, Vec<ConversationSummary>, Vec<ProviderConfig>), CoreError> {
    let settings = ctx.settings_service.load().await?;
    let conversations = ctx.deps.conversations.list_conversations().await?;
    let providers = ctx.deps.providers.list_providers().await?;

    if !*registry_hydrated {
        hydrate_registry_from_configs(ctx, &providers).await;
        *registry_hydrated = true;
    }

    Ok((settings, conversations, providers))
}

async fn ensure_registry_hydrated(ctx: &RuntimeCtx, registry_hydrated: &mut bool) {
    if *registry_hydrated {
        return;
    }

    match ctx.deps.providers.list_providers().await {
        Ok(providers) => {
            hydrate_registry_from_configs(ctx, &providers).await;
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to list providers during registry hydration");
        }
    }
    *registry_hydrated = true;
}

async fn hydrate_registry_from_configs(ctx: &RuntimeCtx, configs: &[ProviderConfig]) {
    let mut built = Vec::new();
    for cfg in configs {
        if !cfg.enabled {
            continue;
        }
        let secret = match resolve_provider_secret(ctx, cfg).await {
            Ok(secret) => secret,
            Err(err) => {
                tracing::warn!(
                    provider_id = %cfg.id,
                    error = %err,
                    "failed to resolve secret for provider during startup hydration"
                );
                None
            }
        };
        match ctx.deps.provider_factory.build(cfg, secret) {
            Ok(provider) => built.push(provider),
            Err(ProviderError::Unsupported { capability }) => {
                tracing::debug!(
                    provider_id = %cfg.id,
                    capability,
                    "skipping provider build for unsupported factory capability"
                );
            }
            Err(err) => {
                tracing::warn!(
                    provider_id = %cfg.id,
                    error = %err,
                    "failed to build provider during startup hydration"
                );
            }
        }
    }

    let mut registry = ctx.registry.write().await;
    for provider in built {
        registry.register(provider);
    }
}

async fn resolve_provider_secret(
    ctx: &RuntimeCtx,
    config: &ProviderConfig,
) -> Result<Option<String>, CoreError> {
    let Some(secret_ref) = &config.api_key_ref else {
        return Ok(None);
    };
    Ok(ctx.deps.secrets.resolve(&config.id, secret_ref).await?)
}

async fn handle_update_provider_config(
    ctx: &RuntimeCtx,
    config: ProviderConfig,
    tasks: &mut JoinSet<()>,
) {
    if config.id.as_str().trim().is_empty() || config.base_url.trim().is_empty() {
        emit_ignoring_closed(
            ctx,
            ControlEvent::ErrorBanner("provider id and base_url must not be empty".to_owned()),
        )
        .await;
        return;
    }

    let secret = match resolve_provider_secret(ctx, &config).await {
        Ok(secret) => secret,
        Err(err) => {
            emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
            return;
        }
    };

    let built_provider = if config.enabled {
        match ctx.deps.provider_factory.build(&config, secret) {
            Ok(provider) => Some(provider),
            Err(ProviderError::Unsupported { .. }) => None,
            Err(err) => {
                emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
                return;
            }
        }
    } else {
        None
    };

    if let Err(err) = ctx.deps.providers.upsert_provider(config.clone()).await {
        emit_ignoring_closed(ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        return;
    }

    {
        let mut registry = ctx.registry.write().await;
        if let Some(provider) = built_provider.as_ref() {
            registry.register(Arc::clone(provider));
        } else if !config.enabled {
            registry.remove(&config.id);
        }
    }

    emit_ignoring_closed(ctx, ControlEvent::ProviderConfigSaved(config.clone())).await;

    if let Some(provider) = built_provider {
        let task_ctx = ctx.clone();
        let provider_id = config.id;
        tasks.spawn(async move {
            run_probe_provider(task_ctx, provider_id, Some(provider)).await;
        });
    }
}

async fn run_probe_provider(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
) {
    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ProviderHealthUpdated {
                provider_id,
                status: Err("provider is not configured or is disabled".to_owned()),
                unreachable_hint: None,
            },
        )
        .await;
        return;
    };

    let cancel = ctx.shutdown_token.child_token();
    let res = provider.health_check(cancel).await;
    if matches!(res, Err(ProviderError::Cancelled)) && ctx.shutdown_token.is_cancelled() {
        return;
    }

    let unreachable_hint = match &res {
        Err(ProviderError::Unreachable { endpoint, .. }) => {
            Some(unreachable_guidance(provider.kind(), endpoint))
        }
        _ => None,
    };

    emit_ignoring_closed(
        &ctx,
        ControlEvent::ProviderHealthUpdated {
            provider_id,
            status: res.map_err(|err| err.to_string()),
            unreachable_hint,
        },
    )
    .await;
}

fn unreachable_guidance(kind: ProviderKind, endpoint: &str) -> String {
    match kind {
        ProviderKind::Lemonade => format!(
            "Unable to reach Lemonade Server at {endpoint}. Start local `lemond` / `lemonade-server serve` or verify the Base URL and API prefix."
        ),
        ProviderKind::OpenAiCompatible => format!(
            "Unable to reach endpoint at {endpoint}. Verify the server is running and the Base URL is correct."
        ),
    }
}

async fn run_refresh_models(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    filter: ModelListFilter,
) {
    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ErrorBanner(format!(
                "provider '{provider_id}' is not configured or is disabled"
            )),
        )
        .await;
        return;
    };

    let cancel = ctx.shutdown_token.child_token();
    match provider.list_models(filter, cancel).await {
        Ok(models) => {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelsListed {
                    provider_id,
                    models,
                },
            )
            .await;
        }
        Err(ProviderError::Cancelled) if ctx.shutdown_token.is_cancelled() => {}
        Err(err) => {
            emit_ignoring_closed(&ctx, ControlEvent::ErrorBanner(err.to_string())).await;
        }
    }
}

async fn run_load_model(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: ModelId,
    options: LoadOptions,
) {
    emit_ignoring_closed(
        &ctx,
        ControlEvent::ModelLoadStateChanged {
            provider_id: provider_id.clone(),
            model_id: Some(model_id.clone()),
            state: ModelLoadState::Loading,
        },
    )
    .await;

    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelLoadStateChanged {
                provider_id,
                model_id: Some(model_id),
                state: ModelLoadState::Failed(
                    "provider is not configured or is disabled".to_owned(),
                ),
            },
        )
        .await;
        return;
    };

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let active_other_models = active_models_for_provider(&ctx.active_streams, &provider_id, None);
    let cancel = ctx.shutdown_token.child_token();

    let result = ctx
        .model_service
        .load_model(
            &provider,
            &model_id,
            options,
            settings.model_load_policy,
            settings.auto_unload_on_switch,
            &active_other_models,
            cancel,
        )
        .await;

    if ctx.shutdown_token.is_cancelled()
        && matches!(
            result,
            Err(ModelSwitchError::Provider(ProviderError::Cancelled))
        )
    {
        return;
    }

    emit_model_switch_events(&ctx, &provider_id, &model_id, result).await;
}

async fn run_unload_model(
    ctx: RuntimeCtx,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: Option<ModelId>,
) {
    emit_ignoring_closed(
        &ctx,
        ControlEvent::ModelLoadStateChanged {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            state: ModelLoadState::Unloading,
        },
    )
    .await;

    let Some(provider) = provider else {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::ModelLoadStateChanged {
                provider_id,
                model_id,
                state: ModelLoadState::Failed(
                    "provider is not configured or is disabled".to_owned(),
                ),
            },
        )
        .await;
        return;
    };

    let active_models = active_models_for_provider(&ctx.active_streams, &provider_id, None);
    let cancel = ctx.shutdown_token.child_token();

    match ctx
        .model_service
        .unload_model(&provider, model_id.as_ref(), &active_models, cancel)
        .await
    {
        Ok(()) => {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id,
                    model_id,
                    state: ModelLoadState::Unloaded,
                },
            )
            .await;
        }
        Err(ModelSwitchError::Provider(ProviderError::Cancelled))
            if ctx.shutdown_token.is_cancelled() => {}
        Err(err) => {
            emit_ignoring_closed(
                &ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id,
                    model_id,
                    state: ModelLoadState::Failed(err.to_string()),
                },
            )
            .await;
        }
    }
}

enum StreamTermination {
    Completed,
    Stopped,
    Failed(String),
}

async fn run_quick_prompt(
    ctx: RuntimeCtx,
    conversation_id: ConversationId,
    provider_id: ProviderId,
    provider: Option<Arc<dyn AiProvider>>,
    model_id: ModelId,
    prompt: String,
    cancel: CancellationToken,
) {
    let mut guard = ActiveStreamGuard {
        conversation_id: conversation_id.clone(),
        active_streams: Arc::clone(&ctx.active_streams),
        released: false,
    };

    let message_id = MessageId::new_ulid();
    if emit_control_event(
        &ctx.control_tx,
        ctx.repaint.as_ref(),
        ControlEvent::GenerationStarted {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let mut sse_usage: Option<TokenUsage> = None;

    let termination = match provider.as_ref() {
        None => StreamTermination::Failed(format!(
            "provider '{provider_id}' is not configured or is disabled"
        )),
        Some(provider) => {
            run_quick_prompt_inner(
                &ctx,
                &conversation_id,
                &message_id,
                &provider_id,
                provider,
                &model_id,
                prompt,
                &cancel,
                &mut sse_usage,
            )
            .await
        }
    };

    // Strict ordering barrier: flush buffered deltas before emitting the single terminal event.
    ctx.coalescer.flush_stream(&conversation_id, &message_id);

    let is_completed = matches!(termination, StreamTermination::Completed);
    let terminal_event = match termination {
        StreamTermination::Completed => ControlEvent::GenerationCompleted {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
        },
        StreamTermination::Stopped => ControlEvent::GenerationStopped {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
        },
        StreamTermination::Failed(error) => ControlEvent::GenerationFailed {
            conversation_id: conversation_id.clone(),
            message_id: message_id.clone(),
            error,
        },
    };

    let emitted_ok = match ctx.control_tx.reserve().await {
        Ok(permit) => {
            // Release active-stream tracking strictly before publishing the terminal event so callers
            // waking on that event can immediately issue SendQuickPrompt or UnloadModel without racing.
            guard.release();
            permit.send(terminal_event);
            ctx.repaint.request_repaint();
            true
        }
        Err(_) => {
            guard.release();
            false
        }
    };

    if emitted_ok
        && is_completed
        && let Some(provider) = provider.as_ref()
        && let Some(stats) =
            collect_completion_stats(provider, sse_usage, &ctx.shutdown_token).await
    {
        emit_ignoring_closed(
            &ctx,
            ControlEvent::GenerationStatsUpdated {
                conversation_id,
                message_id,
                stats,
            },
        )
        .await;
    }
}

#[expect(clippy::too_many_arguments)]
async fn run_quick_prompt_inner(
    ctx: &RuntimeCtx,
    conversation_id: &ConversationId,
    message_id: &MessageId,
    provider_id: &ProviderId,
    provider: &Arc<dyn AiProvider>,
    model_id: &ModelId,
    prompt: String,
    cancel: &CancellationToken,
    sse_usage: &mut Option<TokenUsage>,
) -> StreamTermination {
    if cancel.is_cancelled() {
        return StreamTermination::Stopped;
    }

    let settings = ctx.settings_service.load().await.unwrap_or_default();
    let active_other_models =
        active_models_for_provider(&ctx.active_streams, provider_id, Some(conversation_id));

    let ensure_res = ctx
        .model_service
        .ensure_model_loaded(
            provider,
            model_id,
            LoadOptions::default(),
            settings.model_load_policy,
            settings.auto_unload_on_switch,
            &active_other_models,
            cancel.clone(),
        )
        .await;

    match ensure_res {
        Ok(ModelEnsureOutcome::AlreadyReady) => {}
        Ok(ModelEnsureOutcome::Loaded { unloaded_models }) => {
            emit_model_switch_events(
                ctx,
                provider_id,
                model_id,
                Ok(ModelEnsureOutcome::Loaded { unloaded_models }),
            )
            .await;
        }
        Err(err) => {
            if cancel.is_cancelled()
                || matches!(err, ModelSwitchError::Provider(ProviderError::Cancelled))
            {
                return StreamTermination::Stopped;
            }
            let message = err.to_string();
            emit_model_switch_events(ctx, provider_id, model_id, Err(err)).await;
            return StreamTermination::Failed(message);
        }
    }

    if cancel.is_cancelled() {
        return StreamTermination::Stopped;
    }

    let request = ChatRequest {
        model: model_id.clone(),
        messages: vec![ChatMessage {
            role: MessageRole::User,
            content: prompt,
        }],
        params: SamplingParams::default(),
        assistant_prefill: None,
    };

    let mut stream = match provider.chat_stream(request, cancel.clone()).await {
        Ok(stream) => stream,
        Err(ProviderError::Cancelled) => return StreamTermination::Stopped,
        Err(_) if cancel.is_cancelled() => return StreamTermination::Stopped,
        Err(err) => return StreamTermination::Failed(err.to_string()),
    };

    loop {
        let next_item = tokio::select! {
            biased;
            () = cancel.cancelled() => return StreamTermination::Stopped,
            item = stream.next() => item,
        };

        if cancel.is_cancelled() {
            return StreamTermination::Stopped;
        }

        match next_item {
            Some(Ok(ChatStreamEvent::ContentDelta(chunk))) => {
                ctx.coalescer
                    .push_content(conversation_id, message_id, &chunk);
            }
            Some(Ok(ChatStreamEvent::ReasoningDelta(chunk))) => {
                ctx.coalescer
                    .push_reasoning(conversation_id, message_id, &chunk);
            }
            Some(Ok(ChatStreamEvent::Usage(usage))) => {
                *sse_usage = Some(usage);
            }
            Some(Ok(ChatStreamEvent::Finished { .. })) | None => {
                return StreamTermination::Completed;
            }
            Some(Err(ProviderError::Cancelled)) => return StreamTermination::Stopped,
            Some(Err(err)) => return StreamTermination::Failed(err.to_string()),
        }
    }
}

async fn emit_model_switch_events(
    ctx: &RuntimeCtx,
    provider_id: &ProviderId,
    target_model: &ModelId,
    result: Result<ModelEnsureOutcome, ModelSwitchError>,
) {
    match result {
        Ok(ModelEnsureOutcome::AlreadyReady) => {
            emit_ignoring_closed(
                ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(target_model.clone()),
                    state: ModelLoadState::Loaded,
                },
            )
            .await;
        }
        Ok(ModelEnsureOutcome::Loaded { unloaded_models }) => {
            for unloaded in unloaded_models {
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ModelLoadStateChanged {
                        provider_id: provider_id.clone(),
                        model_id: Some(unloaded),
                        state: ModelLoadState::Unloaded,
                    },
                )
                .await;
            }
            emit_ignoring_closed(
                ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(target_model.clone()),
                    state: ModelLoadState::Loaded,
                },
            )
            .await;
        }
        Err(err) => {
            if let ModelSwitchError::LoadFailed {
                previous_model: Some(prev),
                previous_restored,
                ..
            } = &err
            {
                let prev_state = if *previous_restored {
                    ModelLoadState::Loaded
                } else {
                    ModelLoadState::Unloaded
                };
                emit_ignoring_closed(
                    ctx,
                    ControlEvent::ModelLoadStateChanged {
                        provider_id: provider_id.clone(),
                        model_id: Some(prev.clone()),
                        state: prev_state,
                    },
                )
                .await;
            }
            emit_ignoring_closed(
                ctx,
                ControlEvent::ModelLoadStateChanged {
                    provider_id: provider_id.clone(),
                    model_id: Some(target_model.clone()),
                    state: ModelLoadState::Failed(err.to_string()),
                },
            )
            .await;
        }
    }
}

fn active_models_for_provider(
    active_streams: &StdMutex<HashMap<ConversationId, ActiveStreamEntry>>,
    provider_id: &ProviderId,
    exclude_conv: Option<&ConversationId>,
) -> Vec<ModelId> {
    let guard = active_streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut models = Vec::new();
    for (conv_id, entry) in guard.iter() {
        if &entry.provider_id == provider_id
            && exclude_conv != Some(conv_id)
            && !models.contains(&entry.model_id)
        {
            models.push(entry.model_id.clone());
        }
    }
    models
}

async fn collect_completion_stats(
    provider: &Arc<dyn AiProvider>,
    sse_usage: Option<TokenUsage>,
    shutdown: &CancellationToken,
) -> Option<InferenceStats> {
    let hw_stats = if shutdown.is_cancelled() {
        None
    } else if let Some(telemetry) = provider.as_hardware_telemetry() {
        match tokio::time::timeout(
            STATS_FETCH_TIMEOUT,
            telemetry.last_inference_stats(shutdown.child_token()),
        )
        .await
        {
            Ok(Ok(stats)) => stats,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "best-effort last_inference_stats failed");
                None
            }
            Err(_) => {
                tracing::debug!("best-effort last_inference_stats timed out");
                None
            }
        }
    } else {
        None
    };

    merge_inference_stats(hw_stats, sse_usage)
}

fn merge_inference_stats(
    hw_stats: Option<InferenceStats>,
    sse_usage: Option<TokenUsage>,
) -> Option<InferenceStats> {
    let hw = hw_stats.unwrap_or_default();
    let usage = sse_usage.unwrap_or_default();
    let merged = InferenceStats {
        prompt_tokens: hw.prompt_tokens.or(usage.prompt_tokens),
        completion_tokens: hw.completion_tokens.or(usage.completion_tokens),
        tokens_per_second: hw.tokens_per_second.or(usage.tokens_per_second),
        time_to_first_token_ms: hw.time_to_first_token_ms,
    };

    let has_any = merged.prompt_tokens.is_some()
        || merged.completion_tokens.is_some()
        || merged.tokens_per_second.is_some()
        || merged.time_to_first_token_ms.is_some();

    has_any.then_some(merged)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::domain::{ConversationId, MessageId};

    struct NoopRepaint;

    impl RepaintSignal for NoopRepaint {
        fn request_repaint(&self) {}
    }

    #[test]
    fn poll_frame_updates_never_observes_terminal_control_ahead_of_pre_flush_deltas() {
        let repaint: Arc<dyn RepaintSignal> = Arc::new(NoopRepaint);
        let coalescer = StreamDeltaCoalescer::new(repaint);
        let (command_tx, _command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (control_tx, control_rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);

        let mut handle = CoreHandle {
            command_tx,
            control_rx,
            coalescer: coalescer.clone(),
            shutdown_token: CancellationToken::new(),
        };

        let conv_id = ConversationId::new_ulid();
        let prod_conv = conv_id.clone();
        let producer = std::thread::spawn(move || {
            for i in 0..500 {
                let msg_id = MessageId::new(format!("msg-{i}"));
                coalescer.push_content(&prod_conv, &msg_id, "head-");
                coalescer.push_content(&prod_conv, &msg_id, "tail");
                coalescer.flush_stream(&prod_conv, &msg_id);
                control_tx
                    .blocking_send(ControlEvent::GenerationCompleted {
                        conversation_id: prod_conv.clone(),
                        message_id: msg_id,
                    })
                    .unwrap();
            }
        });

        let mut buffered_text: HashMap<MessageId, String> = HashMap::new();
        let mut completed_count = 0usize;

        while completed_count < 500 {
            let (deltas, controls) = handle.poll_frame_updates();
            for delta in deltas {
                buffered_text
                    .entry(delta.message_id)
                    .or_default()
                    .push_str(&delta.content_append);
            }
            for evt in controls {
                if let ControlEvent::GenerationCompleted { message_id, .. } = evt {
                    assert_eq!(
                        buffered_text.get(&message_id).map(String::as_str),
                        Some("head-tail"),
                        "terminal event observed before pre-flush tail delta for {message_id}"
                    );
                    completed_count += 1;
                }
            }
            std::thread::yield_now();
        }

        producer.join().unwrap();
        assert_eq!(completed_count, 500);
    }
}
