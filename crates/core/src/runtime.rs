//! Headless core runtime loop, UI handle, and validated settings service.

use std::fmt;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::domain::{AppSettings, ConversationSummary};
use crate::error::CoreError;
use crate::events::{
    AppCommand, COMMAND_CHANNEL_CAPACITY, CONTROL_CHANNEL_CAPACITY, ControlEvent, RepaintSignal,
    StreamDelta, StreamDeltaCoalescer, emit_control_event,
};
use crate::ports::storage::{
    ConversationRepository, ProviderRepository, SecretStore, SettingsStore,
};

/// Port dependencies injected into [`AppCore::spawn`] by the composition root.
#[derive(Clone)]
pub struct CoreDependencies {
    pub settings: Arc<dyn SettingsStore>,
    pub conversations: Arc<dyn ConversationRepository>,
    pub providers: Arc<dyn ProviderRepository>,
    pub secrets: Arc<dyn SecretStore>,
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
    pub fn try_recv_control(&mut self) -> Option<ControlEvent> {
        self.control_rx.try_recv().ok()
    }

    /// Async receive for the next mandatory [`ControlEvent`].
    pub async fn recv_control(&mut self) -> Option<ControlEvent> {
        self.control_rx.recv().await
    }

    /// Drains all buffered coalesced [`StreamDelta`] items in deterministic stream order.
    #[must_use]
    pub fn drain_stream_deltas(&self) -> Vec<StreamDelta> {
        self.coalescer.drain_ready()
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
        let join_handle = tokio::spawn(run_event_loop(
            deps,
            repaint,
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

async fn run_event_loop(
    deps: CoreDependencies,
    repaint: Arc<dyn RepaintSignal>,
    mut command_rx: mpsc::Receiver<AppCommand>,
    control_tx: mpsc::Sender<ControlEvent>,
    shutdown_token: CancellationToken,
) {
    let settings_service = SettingsService::new(Arc::clone(&deps.settings));

    loop {
        tokio::select! {
            biased;
            () = shutdown_token.cancelled() => {
                tracing::debug!("AppCore shutting down via cancellation token");
                let _ = emit_control_event(&control_tx, repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                break;
            }
            maybe_cmd = command_rx.recv() => {
                match maybe_cmd {
                    Some(AppCommand::Shutdown) => {
                        tracing::debug!("AppCore received Shutdown command");
                        shutdown_token.cancel();
                        let _ = emit_control_event(&control_tx, repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                        break;
                    }
                    Some(cmd) => {
                        let event = handle_command(cmd, &deps, &settings_service).await;
                        if emit_control_event(&control_tx, repaint.as_ref(), event).await.is_err() {
                            tracing::debug!("ControlEvent receiver closed before delivery");
                        }
                    }
                    None => {
                        tracing::debug!("AppCommand senders dropped; shutting down AppCore");
                        shutdown_token.cancel();
                        let _ = emit_control_event(&control_tx, repaint.as_ref(), ControlEvent::ShutdownComplete).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn handle_command(
    cmd: AppCommand,
    deps: &CoreDependencies,
    settings_service: &SettingsService,
) -> ControlEvent {
    match cmd {
        AppCommand::LoadInitialState => match load_initial_state(deps, settings_service).await {
            Ok((settings, conversations)) => ControlEvent::InitialStateLoaded {
                settings,
                conversations,
            },
            Err(err) => {
                tracing::error!(error = %err, "failed to load initial state");
                ControlEvent::ErrorBanner(err.to_string())
            }
        },
        AppCommand::UpdateSettings(next) => match settings_service.update(next).await {
            Ok(saved) => ControlEvent::SettingsUpdated(saved),
            Err(err) => {
                tracing::warn!(error = %err, "failed to update settings");
                ControlEvent::ErrorBanner(err.to_string())
            }
        },
        AppCommand::ResetSettings => match settings_service.reset().await {
            Ok(defaults) => ControlEvent::SettingsUpdated(defaults),
            Err(err) => {
                tracing::error!(error = %err, "failed to reset settings");
                ControlEvent::ErrorBanner(err.to_string())
            }
        },
        AppCommand::Shutdown => ControlEvent::ShutdownComplete,
    }
}

async fn load_initial_state(
    deps: &CoreDependencies,
    settings_service: &SettingsService,
) -> Result<(AppSettings, Vec<ConversationSummary>), CoreError> {
    let settings = settings_service.load().await?;
    let conversations = deps.conversations.list_conversations().await?;
    Ok((settings, conversations))
}
