use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, ConversationSummary, Message, MessageId,
    ProviderConfig, ProviderId, SearchHit, SecretRef, ThemePreference,
};
use kestrel_core::error::{CoreError, StorageError};
use kestrel_core::events::{
    AppCommand, COMMAND_CHANNEL_CAPACITY, CONTROL_CHANNEL_CAPACITY, ControlEvent, RepaintSignal,
    StreamDelta, StreamDeltaCoalescer, emit_control_event,
};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::{
    ConversationRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, SettingsService};
use tokio::sync::mpsc;

#[derive(Default)]
struct CountingRepaintSignal {
    count: AtomicUsize,
}

impl CountingRepaintSignal {
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl RepaintSignal for CountingRepaintSignal {
    fn request_repaint(&self) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct FakeSettingsState {
    current: AppSettings,
    save_calls: usize,
    reset_calls: usize,
    fail_load: Option<StorageError>,
    fail_save: Option<StorageError>,
    fail_reset: Option<StorageError>,
}

struct FakeSettingsStore {
    state: Mutex<FakeSettingsState>,
}

impl FakeSettingsStore {
    fn new(initial: AppSettings) -> Self {
        Self {
            state: Mutex::new(FakeSettingsState {
                current: initial,
                ..Default::default()
            }),
        }
    }

    fn current(&self) -> AppSettings {
        self.state.lock().unwrap().current.clone()
    }

    fn save_calls(&self) -> usize {
        self.state.lock().unwrap().save_calls
    }

    fn reset_calls(&self) -> usize {
        self.state.lock().unwrap().reset_calls
    }

    fn set_fail_save(&self, err: Option<StorageError>) {
        self.state.lock().unwrap().fail_save = err;
    }

    fn set_fail_load(&self, err: Option<StorageError>) {
        self.state.lock().unwrap().fail_load = err;
    }

    fn set_fail_reset(&self, err: Option<StorageError>) {
        self.state.lock().unwrap().fail_reset = err;
    }
}

impl SettingsStore for FakeSettingsStore {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let res = {
            let guard = self.state.lock().unwrap();
            match &guard.fail_load {
                Some(err) => Err(err.clone()),
                None => Ok(guard.current.clone()),
            }
        };
        Box::pin(async move { res })
    }

    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        let res = {
            let mut guard = self.state.lock().unwrap();
            guard.save_calls += 1;
            if let Some(err) = &guard.fail_save {
                Err(err.clone())
            } else {
                guard.current = settings.clone();
                Ok(())
            }
        };
        Box::pin(async move { res })
    }

    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let res = {
            let mut guard = self.state.lock().unwrap();
            guard.reset_calls += 1;
            if let Some(err) = &guard.fail_reset {
                Err(err.clone())
            } else {
                guard.current = AppSettings::default();
                Ok(guard.current.clone())
            }
        };
        Box::pin(async move { res })
    }
}

struct FakeConversationRepo {
    summaries: Vec<ConversationSummary>,
}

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
        let items = self.summaries.clone();
        Box::pin(async move { Ok(items) })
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

struct FakeProvidersAndSecrets;

impl ProviderRepository for FakeProvidersAndSecrets {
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

impl SecretStore for FakeProvidersAndSecrets {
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

fn make_deps(
    settings: Arc<FakeSettingsStore>,
    summaries: Vec<ConversationSummary>,
) -> CoreDependencies {
    let fake_repo = Arc::new(FakeProvidersAndSecrets);
    CoreDependencies::new(
        settings,
        Arc::new(FakeConversationRepo { summaries }),
        fake_repo.clone(),
        fake_repo,
    )
}

#[tokio::test]
async fn coalescer_merges_burst_in_exact_order_before_terminal_control_event() {
    let repaint = Arc::new(CountingRepaintSignal::default());
    let coalescer = StreamDeltaCoalescer::new(repaint.clone());
    let (control_tx, mut control_rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);

    let conv_id = ConversationId::new_ulid();
    let msg_id = MessageId::new_ulid();

    let mut expected_content = String::new();
    for i in 0..500 {
        let chunk = format!("c{i}|");
        expected_content.push_str(&chunk);
        coalescer.push_content(&conv_id, &msg_id, &chunk);
    }

    let mut expected_reasoning = String::new();
    for i in 0..100 {
        let chunk = format!("r{i}|");
        expected_reasoning.push_str(&chunk);
        coalescer.push_reasoning(&conv_id, &msg_id, &chunk);
    }

    // Repaint notifications during a <16 ms burst must remain tightly bounded (far below 600).
    let repaints_before_flush = repaint.count();
    assert!(
        (1..=2).contains(&repaints_before_flush),
        "expected bounded repaints during burst, got {repaints_before_flush}"
    );

    // Explicit flush barrier before emitting terminal ControlEvent.
    coalescer.flush_stream(&conv_id, &msg_id);
    assert!(
        repaint.count() >= repaints_before_flush,
        "flush_stream must keep repaint ready"
    );

    emit_control_event(
        &control_tx,
        repaint.as_ref(),
        ControlEvent::GenerationCompleted {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
        },
    )
    .await
    .unwrap();

    // Consumer polls control events FIRST, then drains stream deltas, and applies deltas
    // before folding control events (race-free happens-before UI update order).
    let evt = control_rx
        .try_recv()
        .expect("terminal event must be queued");
    let drained: Vec<StreamDelta> = coalescer.drain_ready();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].conversation_id, conv_id);
    assert_eq!(drained[0].message_id, msg_id);
    assert_eq!(drained[0].content_append, expected_content);
    assert_eq!(drained[0].reasoning_append, expected_reasoning);
    assert_eq!(
        evt,
        ControlEvent::GenerationCompleted {
            conversation_id: conv_id,
            message_id: msg_id,
        }
    );

    // Zero post-terminal tails remain.
    assert!(coalescer.drain_ready().is_empty());
}

#[tokio::test]
async fn coalescer_throttles_within_window_resets_after_16ms_and_isolates_streams() {
    let repaint = Arc::new(CountingRepaintSignal::default());
    let coalescer = StreamDeltaCoalescer::new(repaint.clone());

    let conv_a = ConversationId::new_ulid();
    let msg_a = MessageId::new_ulid();
    let conv_b = ConversationId::new_ulid();
    let msg_b = MessageId::new_ulid();

    // Empty chunks are ignored without triggering a repaint or creating entries.
    coalescer.push_content(&conv_a, &msg_a, "");
    coalescer.push_reasoning(&conv_a, &msg_a, "");
    assert_eq!(repaint.count(), 0);
    assert!(coalescer.drain_ready().is_empty());

    // First real chunk triggers repaint; rapid follow-ups across two streams coalesce within 16ms.
    coalescer.push_content(&conv_a, &msg_a, "hello ");
    coalescer.push_content(&conv_b, &msg_b, "alpha ");
    coalescer.push_content(&conv_a, &msg_a, "world");
    coalescer.push_reasoning(&conv_b, &msg_b, "think");
    assert_eq!(repaint.count(), 1);

    let batch1 = coalescer.drain_ready();
    assert_eq!(batch1.len(), 2);
    assert_eq!(batch1[0].conversation_id, conv_a);
    assert_eq!(batch1[0].content_append, "hello world");
    assert_eq!(batch1[0].reasoning_append, "");
    assert_eq!(batch1[1].conversation_id, conv_b);
    assert_eq!(batch1[1].content_append, "alpha ");
    assert_eq!(batch1[1].reasoning_append, "think");

    // Wait past the 16ms throttle window and push again; repaint should fire once more.
    tokio::time::sleep(Duration::from_millis(20)).await;
    coalescer.push_content(&conv_a, &msg_a, "!");
    assert_eq!(repaint.count(), 2);

    let batch2 = coalescer.drain_ready();
    assert_eq!(batch2.len(), 1);
    assert_eq!(batch2[0].content_append, "!");
}

#[tokio::test]
async fn coalescer_schedules_single_delayed_wakeup_when_throttled() {
    #[derive(Default)]
    struct DelayedRepaintSignal {
        immediate: AtomicUsize,
        delayed: Mutex<Vec<Duration>>,
    }
    impl RepaintSignal for DelayedRepaintSignal {
        fn request_repaint(&self) {
            self.immediate.fetch_add(1, Ordering::SeqCst);
        }
        fn request_repaint_after(&self, delay: Duration) {
            self.delayed.lock().unwrap().push(delay);
        }
    }

    let repaint = Arc::new(DelayedRepaintSignal::default());
    let coalescer =
        StreamDeltaCoalescer::with_repaint_interval(repaint.clone(), Duration::from_millis(50));
    let conv = ConversationId::new_ulid();
    let msg = MessageId::new_ulid();

    // First delta triggers immediate repaint; throttled burst schedules exactly ONE delayed wakeup.
    coalescer.push_content(&conv, &msg, "a");
    coalescer.push_content(&conv, &msg, "b");
    coalescer.push_content(&conv, &msg, "c");

    assert_eq!(repaint.immediate.load(Ordering::SeqCst), 1);
    let delays = repaint.delayed.lock().unwrap().clone();
    assert_eq!(
        delays.len(),
        1,
        "throttled deltas must schedule one delayed wakeup so trailing chunks are never stranded"
    );
    assert!(delays[0] <= Duration::from_millis(50));

    // Draining clears the scheduled flag so a subsequent throttled chunk can schedule again.
    let drained = coalescer.drain_ready();
    assert_eq!(drained[0].content_append, "abc");
    coalescer.push_content(&conv, &msg, "d");
    assert_eq!(repaint.delayed.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn control_channel_never_drops_events_under_backpressure() {
    assert_eq!(CONTROL_CHANNEL_CAPACITY, 256);

    let repaint = Arc::new(CountingRepaintSignal::default());
    let (tx, mut rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);
    let sent_count = Arc::new(AtomicUsize::new(0));
    let sent_clone = Arc::clone(&sent_count);
    let repaint_clone = repaint.clone();

    let producer = tokio::spawn(async move {
        for i in 0..300 {
            emit_control_event(
                &tx,
                repaint_clone.as_ref(),
                ControlEvent::ErrorBanner(format!("evt-{i}")),
            )
            .await
            .unwrap();
            sent_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    // Let producer fill all 256 slots and block on slot 257 (never dropping!).
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(sent_count.load(Ordering::SeqCst), 256);

    let mut received = Vec::with_capacity(300);
    while received.len() < 300 {
        let evt = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("timed out waiting for reliable control event")
            .expect("control channel closed prematurely");
        received.push(evt);
    }

    tokio::time::timeout(Duration::from_secs(1), producer)
        .await
        .expect("producer did not finish")
        .expect("producer task panicked");

    assert_eq!(sent_count.load(Ordering::SeqCst), 300);
    assert_eq!(received.len(), 300);
    for (idx, evt) in received.into_iter().enumerate() {
        assert_eq!(evt, ControlEvent::ErrorBanner(format!("evt-{idx}")));
    }
    assert_eq!(repaint.count(), 300);
}

#[tokio::test]
async fn app_core_loads_updates_resets_settings_and_shuts_down_cleanly() {
    let initial_settings = AppSettings {
        theme: ThemePreference::Dark,
        font_scale: 1.0,
        ..Default::default()
    };
    let seeded_summary = ConversationSummary {
        id: ConversationId::new_ulid(),
        title: "First chat".into(),
        project_id: None,
        provider_id: None,
        model_id: None,
        active_leaf_message_id: None,
        archived: false,
        created_at: 100,
        updated_at: 200,
    };

    let settings_store = Arc::new(FakeSettingsStore::new(initial_settings.clone()));
    let repaint = Arc::new(CountingRepaintSignal::default());
    let (mut handle, join_handle) = AppCore::spawn(
        make_deps(settings_store.clone(), vec![seeded_summary.clone()]),
        repaint.clone(),
    );

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    let loaded = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded,
        ControlEvent::InitialStateLoaded {
            settings: initial_settings,
            conversations: vec![seeded_summary],
            providers: Vec::new(),
        }
    );

    let updated_settings = AppSettings {
        theme: ThemePreference::Light,
        font_scale: 1.15,
        sidebar_collapsed: true,
        ..Default::default()
    };
    handle
        .send_command(AppCommand::UpdateSettings(updated_settings.clone()))
        .unwrap();
    let updated_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_evt,
        ControlEvent::SettingsUpdated(updated_settings.clone())
    );
    assert_eq!(settings_store.current(), updated_settings);
    assert_eq!(settings_store.save_calls(), 1);

    handle.send_command(AppCommand::ResetSettings).unwrap();
    let reset_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reset_evt,
        ControlEvent::SettingsUpdated(AppSettings::default())
    );
    assert_eq!(settings_store.current(), AppSettings::default());
    assert_eq!(settings_store.reset_calls(), 1);

    let shutdown_token = handle.shutdown_token();
    assert!(!shutdown_token.is_cancelled());
    handle.send_command(AppCommand::Shutdown).unwrap();

    let shutdown_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shutdown_evt, ControlEvent::ShutdownComplete);
    assert!(shutdown_token.is_cancelled());

    tokio::time::timeout(Duration::from_secs(1), join_handle)
        .await
        .expect("AppCore task must finish within 1s")
        .expect("AppCore task must not panic");

    assert!(handle.try_recv_control().is_none());
    assert!(handle.drain_stream_deltas().is_empty());
    assert!(repaint.count() >= 4);
}

#[tokio::test]
async fn app_core_rejects_invalid_settings_and_storage_errors_without_crashing() {
    let settings_store = Arc::new(FakeSettingsStore::new(AppSettings::default()));
    let repaint = Arc::new(CountingRepaintSignal::default());
    let (mut handle, join_handle) =
        AppCore::spawn(make_deps(settings_store.clone(), vec![]), repaint);

    // Invalid font_scale must fail validation before hitting the store.
    let invalid = AppSettings {
        font_scale: f32::NAN,
        ..Default::default()
    };
    handle
        .send_command(AppCommand::UpdateSettings(invalid))
        .unwrap();
    let err_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(err_evt, ControlEvent::ErrorBanner(_)));
    assert_eq!(settings_store.save_calls(), 0);

    // Simulated I/O error from SettingsStore must surface ErrorBanner without crashing.
    settings_store.set_fail_save(Some(StorageError::Io("disk full".into())));
    let valid_update = AppSettings {
        theme: ThemePreference::Light,
        ..Default::default()
    };
    handle
        .send_command(AppCommand::UpdateSettings(valid_update.clone()))
        .unwrap();
    let io_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(io_evt, ControlEvent::ErrorBanner(ref msg) if msg.contains("disk full")));
    assert_eq!(settings_store.save_calls(), 1);
    assert_eq!(settings_store.current(), AppSettings::default());

    // Clear fault and verify loop is still healthy.
    settings_store.set_fail_save(None);
    handle
        .send_command(AppCommand::UpdateSettings(valid_update.clone()))
        .unwrap();
    let ok_evt = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok_evt, ControlEvent::SettingsUpdated(valid_update));

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), handle.recv_control()).await;
    tokio::time::timeout(Duration::from_secs(1), join_handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn core_handle_reports_channel_full_and_closed() {
    assert_eq!(COMMAND_CHANNEL_CAPACITY, 64);

    let settings_store = Arc::new(FakeSettingsStore::new(AppSettings::default()));
    let repaint = Arc::new(CountingRepaintSignal::default());
    let (handle, join_handle) = AppCore::spawn(make_deps(settings_store, vec![]), repaint);

    // Fill all 64 slots synchronously before the runtime task is polled.
    for _ in 0..COMMAND_CHANNEL_CAPACITY {
        handle.send_command(AppCommand::LoadInitialState).unwrap();
    }
    let full_err = handle
        .send_command(AppCommand::LoadInitialState)
        .unwrap_err();
    assert_eq!(full_err, CoreError::ChannelFull);

    // Cancel and await exit, then verify ChannelClosed on send_command.
    handle.shutdown_token().cancel();
    tokio::time::timeout(Duration::from_secs(1), join_handle)
        .await
        .unwrap()
        .unwrap();

    let closed_err = handle
        .command_sender()
        .try_send(AppCommand::LoadInitialState)
        .map_err(|_| CoreError::ChannelClosed)
        .unwrap_err();
    assert_eq!(closed_err, CoreError::ChannelClosed);
    assert_eq!(
        handle
            .send_command(AppCommand::LoadInitialState)
            .unwrap_err(),
        CoreError::ChannelClosed
    );
}

#[tokio::test]
async fn settings_service_validates_before_persisting() {
    let store = Arc::new(FakeSettingsStore::new(AppSettings::default()));
    let service = SettingsService::new(store.clone());

    let bad_schema = AppSettings {
        schema_version: AppSettings::CURRENT_SCHEMA_VERSION + 1,
        ..Default::default()
    };
    let err = service.update(bad_schema).await.unwrap_err();
    assert!(matches!(
        err,
        CoreError::Storage(StorageError::UnsupportedSchemaVersion {
            found: 2,
            supported: 1
        })
    ));
    assert_eq!(store.save_calls(), 0);

    let loaded = service.load().await.unwrap();
    assert_eq!(loaded, AppSettings::default());
}

#[tokio::test]
async fn coalescer_flush_stream_bypasses_throttle_after_midstream_drain_before_generation_failed() {
    let repaint = Arc::new(CountingRepaintSignal::default());
    let coalescer = StreamDeltaCoalescer::new(repaint.clone());
    let (control_tx, mut control_rx) = mpsc::channel(CONTROL_CHANNEL_CAPACITY);

    let conv_id = ConversationId::new_ulid();
    let msg_id = MessageId::new_ulid();

    // Chunk 1 fires repaint #1, then UI drains immediately.
    coalescer.push_content(&conv_id, &msg_id, "partial ");
    assert_eq!(repaint.count(), 1);
    let first_drain = coalescer.drain_ready();
    assert_eq!(first_drain.len(), 1);
    assert_eq!(first_drain[0].content_append, "partial ");

    // Chunk 2 arrives within the 16ms window (throttled: repaint count stays 1).
    coalescer.push_content(&conv_id, &msg_id, "tail");
    assert_eq!(repaint.count(), 1);

    // Stream fails; flush_stream barrier must bypass throttle and signal repaint immediately
    // strictly before emitting GenerationFailed.
    coalescer.flush_stream(&conv_id, &msg_id);
    assert_eq!(repaint.count(), 2);

    emit_control_event(
        &control_tx,
        repaint.as_ref(),
        ControlEvent::GenerationFailed {
            conversation_id: conv_id.clone(),
            message_id: msg_id.clone(),
            error: "upstream reset".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(repaint.count(), 3);

    let drained = coalescer.drain_ready();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].content_append, "tail");
    assert_eq!(
        control_rx.try_recv().unwrap(),
        ControlEvent::GenerationFailed {
            conversation_id: conv_id,
            message_id: msg_id,
            error: "upstream reset".into(),
        }
    );
}

#[tokio::test]
async fn app_core_surfaces_load_and_reset_errors_and_exposes_coalescer_and_try_recv() {
    let settings_store = Arc::new(FakeSettingsStore::new(AppSettings::default()));
    let repaint = Arc::new(CountingRepaintSignal::default());
    let shared_coalescer = StreamDeltaCoalescer::new(repaint.clone());

    let (mut handle, join_handle) = AppCore::spawn_with_coalescer(
        make_deps(settings_store.clone(), vec![]),
        repaint,
        shared_coalescer.clone(),
    );

    // Push through shared coalescer and drain via CoreHandle.
    let conv_id = ConversationId::new_ulid();
    let msg_id = MessageId::new_ulid();
    shared_coalescer.push_content(&conv_id, &msg_id, "streamed");
    let deltas = handle.drain_stream_deltas();
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].content_append, "streamed");
    assert!(handle.coalescer().drain_ready().is_empty());

    // Fail LoadInitialState and verify ErrorBanner via try_recv_control polling.
    settings_store.set_fail_load(Some(StorageError::UnsupportedSchemaVersion {
        found: 99,
        supported: 1,
    }));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    let load_err = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(evt) = handle.try_recv_control() {
                break evt;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        load_err,
        ControlEvent::ErrorBanner(ref msg) if msg.contains("99")
    ));

    // Fail ResetSettings and verify ErrorBanner without killing loop.
    settings_store.set_fail_reset(Some(StorageError::Io("read-only fs".into())));
    handle.send_command(AppCommand::ResetSettings).unwrap();
    let reset_err = tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        reset_err,
        ControlEvent::ErrorBanner(ref msg) if msg.contains("read-only fs")
    ));

    handle.send_command(AppCommand::Shutdown).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), handle.recv_control())
            .await
            .unwrap()
            .unwrap(),
        ControlEvent::ShutdownComplete
    );
    tokio::time::timeout(Duration::from_secs(1), join_handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn core_handle_poll_frame_updates_drains_controls_and_deltas_cleanly() {
    let settings_store = Arc::new(FakeSettingsStore::new(AppSettings::default()));
    let repaint = Arc::new(CountingRepaintSignal::default());
    let (mut handle, join_handle) = AppCore::spawn(make_deps(settings_store, vec![]), repaint);

    let conv_id = ConversationId::new_ulid();
    let msg_id = MessageId::new_ulid();
    let updated = AppSettings {
        theme: ThemePreference::Light,
        font_scale: 1.2,
        ..Default::default()
    };

    handle
        .send_command(AppCommand::UpdateSettings(updated.clone()))
        .unwrap();
    handle.send_command(AppCommand::ResetSettings).unwrap();

    // Wait until AppCore has queued both ControlEvents.
    let mut collected_deltas = Vec::new();
    let mut collected_controls = Vec::new();
    handle.coalescer().push_content(&conv_id, &msg_id, "part1 ");
    handle.coalescer().push_content(&conv_id, &msg_id, "part2");
    handle.coalescer().flush_stream(&conv_id, &msg_id);

    tokio::time::timeout(Duration::from_secs(1), async {
        while collected_controls.len() < 2 {
            let (deltas, controls) = handle.poll_frame_updates();
            collected_deltas.extend(deltas);
            collected_controls.extend(controls);
            if collected_controls.len() < 2 {
                tokio::task::yield_now().await;
            }
        }
    })
    .await
    .unwrap();

    assert_eq!(collected_deltas.len(), 1);
    assert_eq!(collected_deltas[0].content_append, "part1 part2");
    assert_eq!(
        collected_controls,
        vec![
            ControlEvent::SettingsUpdated(updated),
            ControlEvent::SettingsUpdated(AppSettings::default()),
        ]
    );
    assert_eq!(handle.poll_frame_updates(), (Vec::new(), Vec::new()));

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), handle.recv_control()).await;
    tokio::time::timeout(Duration::from_secs(1), join_handle)
        .await
        .unwrap()
        .unwrap();
}
