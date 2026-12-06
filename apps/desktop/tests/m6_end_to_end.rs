use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Context, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    ChatMessage, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, ModelId, ProviderConfig, ProviderId, ProviderKind, SamplingParams,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDelta};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ConversationRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use kestrel_storage::{SqliteStore, StrictSecretStore, TomlSettingsStore};
use kestrel_ui::app::{FrameTimeStats, UiLaunchInfo, render_shell_with_cache};
use kestrel_ui::markdown::MarkdownBlockCache;
use kestrel_ui::state::UiViewState;
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct FullProviderFactory;
impl ProviderFactory for FullProviderFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        match config.kind {
            ProviderKind::Lemonade => Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?)),
            ProviderKind::OpenAiCompatible => Ok(Arc::new(OpenAiCompatibleProvider::new(
                config.clone(),
                secret,
            )?)),
        }
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> Vec<ControlEvent>
where
    F: FnMut(&ControlEvent) -> bool,
{
    let mut events = Vec::new();
    for _ in 0..96 {
        let evt = tokio::time::timeout(Duration::from_secs(5), handle.recv_control())
            .await
            .expect("timed out waiting for control event")
            .expect("control channel closed");
        let matched = pred(&evt);
        events.push(evt);
        if matched {
            return events;
        }
    }
    panic!("predicate not satisfied within 96 events: {events:?}");
}

fn mock_openai_provider_config(base_url: String) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("openai-m6"),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "OpenAI M6".into(),
        base_url,
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: true,
        custom_headers: BTreeMap::new(),
        custom_models: vec!["m6-model".into()],
        request_timeout_secs: Some(30),
        created_at: 1,
        updated_at: 1,
    }
}

fn sse_chat_response(text: &str) -> ResponseTemplate {
    let body = format!(
        "data: {{\"id\":\"chatcmpl-1\",\"choices\":[{{\"delta\":{{\"content\":{:?}}}}}]}}\n\n\
         data: {{\"id\":\"chatcmpl-1\",\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: [DONE]\n\n",
        text
    );
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

#[tokio::test]
async fn e2e_temporary_chat_streams_and_leaves_zero_rows_in_sqlite_and_fts5() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("kestrel-ephemeral.db");
    let settings_path = dir.path().join("settings.toml");

    let sentinel_prompt = "EPHEMERAL_NEVER_PERSIST_PROMPT_77889";
    let sentinel_reply = "EPHEMERAL_NEVER_PERSIST_REPLY_99112";

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_chat_response(sentinel_reply))
        .mount(&server)
        .await;

    let sqlite = Arc::new(SqliteStore::open(db_path.clone()).unwrap());
    sqlite
        .upsert_provider(mock_openai_provider_config(server.uri()))
        .await
        .unwrap();

    let deps = CoreDependencies::new(
        Arc::new(TomlSettingsStore::new(settings_path)),
        sqlite.clone(),
        sqlite.clone(),
        Arc::new(StrictSecretStore::new("kestrel-m6-e2e-ephemeral")),
    )
    .with_model_settings(sqlite.clone())
    .with_provider_factory(Arc::new(FullProviderFactory));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    let temp_cid = ConversationId::new_ulid();
    let temp_asst = MessageId::new_ulid();
    handle
        .send_command(AppCommand::SendEphemeralMessage {
            conversation_id: temp_cid.clone(),
            assistant_message_id: temp_asst.clone(),
            provider_id: ProviderId::new("openai-m6"),
            model_id: ModelId::new("m6-model"),
            history: vec![ChatMessage {
                role: MessageRole::User,
                content: sentinel_prompt.to_owned(),
            }],
            system_prompt: String::new(),
            params: SamplingParams::default(),
        })
        .unwrap();

    let mut streamed = String::new();
    let events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    for delta in handle.drain_stream_deltas() {
        streamed.push_str(&delta.content_append);
    }
    assert_eq!(streamed, sentinel_reply);
    assert!(
        events.iter().all(|e| !matches!(
            e,
            ControlEvent::ConversationLoaded { .. } | ControlEvent::MessagePersisted { .. }
        )),
        "ephemeral turn must never persist conversations or messages"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();

    // Verify 0 conversations and 0 FTS hits in SQLite.
    assert!(sqlite.list_conversations().await.unwrap().is_empty());
    assert!(
        sqlite
            .search_fts(sentinel_prompt, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        sqlite
            .search_fts(sentinel_reply, 10)
            .await
            .unwrap()
            .is_empty()
    );

    sqlite.shutdown().await.unwrap();

    // Raw file bytes scan: neither prompt nor reply ever hit SQLite disk files.
    let raw_db = std::fs::read(&db_path).unwrap();
    assert!(
        !raw_db
            .windows(sentinel_prompt.len())
            .any(|w| w == sentinel_prompt.as_bytes()),
        "ephemeral prompt leaked into raw SQLite file"
    );
    assert!(
        !raw_db
            .windows(sentinel_reply.len())
            .any(|w| w == sentinel_reply.as_bytes()),
        "ephemeral reply leaked into raw SQLite file"
    );
}

#[tokio::test]
async fn e2e_branch_switch_and_fts5_quick_search_roundtrip() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("kestrel-m6-branch.db");
    let settings_path = dir.path().join("settings.toml");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_chat_response("First version answer about Vulkan"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_chat_response("Second version answer about ROCm"))
        .mount(&server)
        .await;

    let sqlite = Arc::new(SqliteStore::open(db_path).unwrap());
    sqlite
        .upsert_provider(mock_openai_provider_config(server.uri()))
        .await
        .unwrap();

    let deps = CoreDependencies::new(
        Arc::new(TomlSettingsStore::new(settings_path)),
        sqlite.clone(),
        sqlite.clone(),
        Arc::new(StrictSecretStore::new("kestrel-m6-e2e-branch")),
    )
    .with_model_settings(sqlite.clone())
    .with_provider_factory(Arc::new(FullProviderFactory));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("openai-m6"),
            model_id: ModelId::new("m6-model"),
            content: "Compare Vulkan and ROCm".into(),
        })
        .unwrap();

    let first_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let cid = first_events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { conversation, .. } => Some(conversation.id.clone()),
            _ => None,
        })
        .unwrap();
    let a1 = first_events
        .iter()
        .find_map(|e| match e {
            ControlEvent::MessagePersisted { message, .. }
                if message.role == MessageRole::Assistant =>
            {
                Some(message.id.clone())
            }
            _ => None,
        })
        .unwrap();

    // Regenerate -> creates sibling v2 and emits ConversationBranchInfo immediately.
    handle
        .send_command(AppCommand::RegenerateMessage {
            conversation_id: cid.clone(),
            message_id: a1.clone(),
        })
        .unwrap();
    let regen_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    assert!(
        regen_events
            .iter()
            .any(|e| matches!(e, ControlEvent::ConversationBranchInfo { branch_siblings, .. } if !branch_siblings.is_empty())),
        "regenerate must emit ConversationBranchInfo immediately"
    );

    // Switch back to v1 and confirm active branch content is restored.
    handle
        .send_command(AppCommand::SwitchMessageBranch {
            conversation_id: cid.clone(),
            target_message_id: a1.clone(),
        })
        .unwrap();
    let switch_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationBranchInfo { .. })
    })
    .await;
    let loaded_branch = switch_events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { messages, .. } => Some(messages.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(loaded_branch.last().unwrap().id, a1);
    assert_eq!(
        loaded_branch.last().unwrap().content,
        "First version answer about Vulkan"
    );

    // Quick Search FTS5 finds the conversation via AppCommand::SearchConversations.
    handle
        .send_command(AppCommand::SearchConversations {
            request_id: 7,
            query: "Vulkan".into(),
            limit: 10,
        })
        .unwrap();
    let search_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::SearchResults { request_id: 7, .. })
    })
    .await;
    let hits = search_events
        .iter()
        .find_map(|e| match e {
            ControlEvent::SearchResults { hits, .. } => Some(hits.clone()),
            _ => None,
        })
        .unwrap();
    assert!(hits.iter().any(|h| h.conversation_id == cid));

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();
}

#[tokio::test]
async fn e2e_m6_virtualized_1000_message_load_and_streaming_benchmark() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("m6-virtual-bench.db");
    let sqlite = SqliteStore::open(db_path).unwrap();

    for count in [100usize, 500, 1000] {
        let conv_id = ConversationId::new(format!("bench-m6-{count}"));
        sqlite
            .create_conversation(ConversationRecord {
                id: conv_id.clone(),
                title: format!("Virtualized Bench {count}"),
                provider_id: Some(ProviderId::new("lemonade-local")),
                model_id: Some(ModelId::new("gemma-4")),
                assistant_id: None,
                active_leaf_message_id: None,
                system_prompt: String::new(),
                params: SamplingParams::default(),
                archived: false,
                created_at: 1000,
                updated_at: 1000,
            })
            .await
            .unwrap();

        let mut parent = None;
        for idx in 0..count {
            let msg_id = MessageId::new(format!("m6-{count}-{idx:04}"));
            let role = if idx % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            let content = if idx % 2 == 0 {
                format!("Question #{idx}: explain Rust memory safety and `egui` virtualization.")
            } else {
                format!(
                    "Answer #{idx} with **Markdown**:\n\n```rust\nfn vstep_{idx}(x: usize) -> usize {{ x * 2 }}\n```"
                )
            };
            sqlite
                .append_message(Message {
                    id: msg_id.clone(),
                    conversation_id: conv_id.clone(),
                    parent_id: parent,
                    role,
                    content,
                    reasoning: None,
                    status: MessageStatus::Completed,
                    provider_id: Some(ProviderId::new("lemonade-local")),
                    model_id: Some(ModelId::new("gemma-4")),
                    error_code: None,
                    error_message: None,
                    usage: None,
                    metadata: serde_json::json!({}),
                    created_at: 1000 + idx as i64,
                    completed_at: Some(1000 + idx as i64),
                })
                .await
                .unwrap();
            parent = Some(msg_id);
        }

        let load_start = Instant::now();
        let conv = sqlite.get_conversation(&conv_id).await.unwrap().unwrap();
        let messages = sqlite.list_active_branch(&conv_id).await.unwrap();
        let siblings = sqlite
            .list_branch_siblings(&conv_id, &messages)
            .await
            .unwrap();
        let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(messages.len(), count);
        assert!(siblings.is_empty());

        let ctx = Context::default();
        let mut cache = MarkdownBlockCache::new();
        let mut ime = false;
        let mut state = UiViewState::default();
        let info = UiLaunchInfo {
            data_dir: PathBuf::from("/tmp/kestrel-m6-bench"),
            config_path: PathBuf::from("/tmp/kestrel-m6-bench/settings.toml"),
            measure_startup_origin: None,
            measure_frames: true,
            lemonade_binary_detected: true,
            on_open_folder: Box::new(|_| Ok(())),
        };
        state.apply_control_event(ControlEvent::ConversationLoaded {
            conversation: conv,
            messages,
        });
        let stream_msg_id = MessageId::new(format!("stream-m6-{count}"));
        state.apply_control_event(ControlEvent::MessagePersisted {
            conversation_id: conv_id.clone(),
            message: Message {
                id: stream_msg_id.clone(),
                conversation_id: conv_id.clone(),
                parent_id: parent,
                role: MessageRole::Assistant,
                content: String::new(),
                reasoning: None,
                status: MessageStatus::Streaming,
                provider_id: Some(ProviderId::new("lemonade-local")),
                model_id: Some(ModelId::new("gemma-4")),
                error_code: None,
                error_message: None,
                usage: None,
                metadata: serde_json::json!({}),
                created_at: 9000,
                completed_at: None,
            },
        });
        state.apply_control_event(ControlEvent::GenerationStarted {
            conversation_id: conv_id.clone(),
            message_id: stream_msg_id.clone(),
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
        });

        // Warmup frames let virtual list measure the visible trailing window once.
        for warm in 0..3 {
            let mut out = ctx.run_ui(
                RawInput {
                    time: Some(warm as f64 * 0.05),
                    screen_rect: Some(Rect::from_min_size(
                        pos2(0.0, 0.0),
                        Vec2::new(1200.0, 800.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    render_shell_with_cache(
                        ui,
                        &mut state,
                        &info,
                        &mut cache,
                        &mut ime,
                        &mut |_| {},
                    );
                },
            );
            out.textures_delta.clear();
        }

        let mut frame_ms = Vec::with_capacity(30);
        for token_idx in 0..30 {
            state.apply_stream_delta(&StreamDelta {
                conversation_id: conv_id.clone(),
                message_id: stream_msg_id.clone(),
                content_append: format!("token{token_idx} "),
                reasoning_append: String::new(),
            });
            let t0 = Instant::now();
            let mut out = ctx.run_ui(
                RawInput {
                    time: Some(0.2 + token_idx as f64 * 0.016),
                    screen_rect: Some(Rect::from_min_size(
                        pos2(0.0, 0.0),
                        Vec2::new(1200.0, 800.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    render_shell_with_cache(
                        ui,
                        &mut state,
                        &info,
                        &mut cache,
                        &mut ime,
                        &mut |_| {},
                    );
                },
            );
            out.textures_delta.clear();
            frame_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }

        let rendered = cache.virtual_list.last_rendered_count();
        assert!(
            rendered <= 25,
            "virtual list must bound rendered items at count={count}, got {rendered}"
        );

        let stats = FrameTimeStats::from_samples(&frame_ms);
        eprintln!(
            "[M6 virtualized] messages={count} rendered={rendered} load_plus_siblings_ms={load_ms:.2} stream_p50_ms={:.2} stream_p95_ms={:.2} stream_p99_ms={:.2}",
            stats.p50_ms, stats.p95_ms, stats.p99_ms
        );
    }

    sqlite.shutdown().await.unwrap();
}
