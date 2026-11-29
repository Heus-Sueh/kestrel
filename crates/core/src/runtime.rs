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
