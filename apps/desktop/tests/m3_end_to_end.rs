use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Context, RawInput, Rect, Vec2, pos2};
use kestrel_core::domain::{
    ConversationId, ConversationRecord, Message, MessageId, MessageRole, MessageStatus, ModelId,
    ProviderConfig, ProviderId, ProviderKind, SamplingParams,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDelta};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ConversationRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::LemonadeProvider;
use kestrel_storage::{SqliteStore, StrictSecretStore, TomlSettingsStore};
use kestrel_ui::app::{FrameTimeStats, render_shell_with_cache};
use kestrel_ui::{MarkdownBlockCache, UiLaunchInfo, UiViewState};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct NoopRepaint;

impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct TestLemonadeFactory;

impl ProviderFactory for TestLemonadeFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?))
    }
}

fn lemonade_provider_for(base_url: String) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Mock".into(),
        base_url,
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: Some(10),
        created_at: 1,
        updated_at: 1,
    }
}

fn sse_chat_body(chunks: &[&str]) -> String {
    let mut out = String::new();
    for chunk in chunks {
        let payload = serde_json::json!({
            "id": "chatcmpl-test",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": { "content": chunk },
                "finish_reason": serde_json::Value::Null
            }]
        });
        out.push_str(&format!("data: {payload}\n\n"));
    }
    let finish = serde_json::json!({
        "id": "chatcmpl-test",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 12,
            "completion_tokens": 18,
            "total_tokens": 30
        }
    });
    out.push_str(&format!("data: {finish}\n\n"));
    out.push_str("data: [DONE]\n\n");
    out
}

async fn mount_healthy_model(server: &MockServer, model_id: &str) {
    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": model_id, "recipe": "llamacpp" }],
            "max_models": { "llm": 1 }
        })))
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "input_tokens": 12,
            "output_tokens": 18,
            "tokens_per_second": 46.5,
            "time_to_first_token": 0.25
        })))
        .mount(server)
        .await;
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> Vec<ControlEvent>
where
    F: FnMut(&ControlEvent) -> bool,
{
    let mut events = Vec::new();
    for _ in 0..64 {
        let evt = tokio::time::timeout(Duration::from_secs(5), handle.recv_control())
            .await
            .expect("timed out waiting for control event")
            .expect("control channel closed");
        let done = pred(&evt);
        events.push(evt);
        if done {
            return events;
        }
    }
    panic!("predicate not satisfied within 64 events: {events:?}");
}

async fn spawn_e2e_core(
    dir: &std::path::Path,
    provider_url: String,
) -> (Arc<SqliteStore>, CoreHandle, tokio::task::JoinHandle<()>) {
    let sqlite = Arc::new(SqliteStore::open(dir.join("kestrel.db")).unwrap());
    if sqlite.list_providers().await.unwrap().is_empty() {
        sqlite
            .upsert_provider(lemonade_provider_for(provider_url))
            .await
            .unwrap();
    }
    let settings = Arc::new(TomlSettingsStore::new(dir.join("settings.toml")));
    let secrets = Arc::new(StrictSecretStore::new("kestrel-e2e-test"));
    let deps = CoreDependencies::new(settings, sqlite.clone(), sqlite.clone(), secrets)
        .with_model_settings(sqlite.clone())
        .with_provider_factory(Arc::new(TestLemonadeFactory));
    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;
    (sqlite, handle, join)
}

#[tokio::test]
async fn e2e_multi_turn_chat_persists_across_sqlite_restart() {
    let server = MockServer::start().await;
    mount_healthy_model(&server, "gemma-4").await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_chat_body(&["Rust uses ", "ownership rules."])),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_chat_body(&["Borrowing ", "avoids copies."])),
        )
        .mount(&server)
        .await;

    let dir = tempdir().unwrap();

    // Session 1: run 2 turns and shut down cleanly.
    let conv_id = {
        let (sqlite, mut handle, join) = spawn_e2e_core(dir.path(), server.uri()).await;

        handle
            .send_command(AppCommand::SendMessage {
                conversation_id: None,
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("gemma-4"),
                content: "Explain Rust ownership and borrowing".into(),
            })
            .unwrap();
        let t1 = recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::GenerationCompleted { .. })
        })
        .await;
        let conv_id = t1
            .iter()
            .find_map(|e| match e {
                ControlEvent::GenerationCompleted {
                    conversation_id, ..
                } => Some(conversation_id.clone()),
                _ => None,
            })
            .unwrap();

        handle
            .send_command(AppCommand::SendMessage {
                conversation_id: Some(conv_id.clone()),
                provider_id: ProviderId::new("lemonade-local"),
                model_id: ModelId::new("gemma-4"),
                content: "How does borrowing help?".into(),
            })
            .unwrap();
        recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::GenerationCompleted { .. })
        })
        .await;

        handle.send_command(AppCommand::Shutdown).unwrap();
        join.await.unwrap();
        sqlite.shutdown().await.unwrap();
        conv_id
    };

    // Session 2: reopen fresh SqliteStore + AppCore and confirm full persistence.
    let (sqlite2, mut handle2, join2) = spawn_e2e_core(dir.path(), server.uri()).await;
    handle2
        .send_command(AppCommand::LoadConversation {
            conversation_id: conv_id.clone(),
        })
        .unwrap();
    let loaded = recv_until(&mut handle2, |e| {
        matches!(e, ControlEvent::ConversationLoaded { .. })
    })
    .await;
    let (conv, msgs) = loaded
        .into_iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded {
                conversation,
                messages,
            } => Some((conversation, messages)),
            _ => None,
        })
        .unwrap();

    assert_eq!(conv.title, "Explain Rust ownership and borrowing");
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[0].content, "Explain Rust ownership and borrowing");
    assert_eq!(msgs[1].content, "Rust uses ownership rules.");
    assert_eq!(msgs[1].status, MessageStatus::Completed);
    assert_eq!(msgs[1].usage.and_then(|u| u.tokens_per_second), Some(46.5));
    assert_eq!(msgs[2].content, "How does borrowing help?");
    assert_eq!(msgs[3].content, "Borrowing avoids copies.");

    let fts_hits = sqlite2.search_fts("ownership", 10).await.unwrap();
    assert!(!fts_hits.is_empty());

    handle2.send_command(AppCommand::Shutdown).unwrap();
    join2.await.unwrap();
    sqlite2.shutdown().await.unwrap();
}

#[tokio::test]
async fn e2e_disconnect_mid_stream_preserves_2kib_checkpoint_and_delivers_failed() {
    let server = MockServer::start().await;
    mount_healthy_model(&server, "gemma-4").await;

    // Emit >2 KiB of valid SSE chunks followed by a provider SSE error frame.
    let big_chunk = "A".repeat(2300);
    let mut sse = String::new();
    let chunk_json = serde_json::json!({
        "id": "chatcmpl-err",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "content": big_chunk },
            "finish_reason": serde_json::Value::Null
        }]
    });
    sse.push_str(&format!("data: {chunk_json}\n\n"));
    let err_json = serde_json::json!({
        "error": { "message": "backend disconnected mid-stream", "type": "server_error" }
    });
    sse.push_str(&format!("data: {err_json}\n\n"));

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;

    let dir = tempdir().unwrap();
    let (sqlite, mut handle, join) = spawn_e2e_core(dir.path(), server.uri()).await;

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "Preserve checkpoint prompt".into(),
        })
        .unwrap();

    let evts = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let (conv_id, msg_id) = evts
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationFailed {
                conversation_id,
                message_id,
                ..
            } => Some((conversation_id.clone(), message_id.clone())),
            _ => None,
        })
        .unwrap();

    let deltas = handle.drain_stream_deltas();
    assert!(
        deltas
            .iter()
            .any(|d| d.message_id == msg_id && d.content_append == big_chunk)
    );

    let branch = sqlite.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(branch.len(), 2);
    assert_eq!(branch[0].content, "Preserve checkpoint prompt");
    assert_eq!(branch[1].status, MessageStatus::Error);
    assert_eq!(branch[1].content, big_chunk);

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();
}

#[tokio::test]
async fn e2e_mid_edit_and_mid_regenerate_failure_preserves_tree_and_fts_consistency() {
    let server = MockServer::start().await;
    mount_healthy_model(&server, "gemma-4").await;

    // 1. Initial turn succeeds.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_chat_body(&["OriginalAlphaResponse"])),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // 2. Subsequent turns (edit + regenerate) fail mid-stream after partial text.
    let failing_sse = format!(
        "data: {}\n\ndata: {}\n\n",
        serde_json::json!({
            "id": "chatcmpl-fail",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": { "content": "PartialFailedBranchToken " },
                "finish_reason": serde_json::Value::Null
            }]
        }),
        serde_json::json!({
            "error": { "message": "upstream stream error", "type": "server_error" }
        })
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(failing_sse),
        )
        .mount(&server)
        .await;

    let dir = tempdir().unwrap();
    let (sqlite, mut handle, join) = spawn_e2e_core(dir.path(), server.uri()).await;

    // Turn 1
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
            content: "OriginalPromptSeed".into(),
        })
        .unwrap();
    let done1 = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let conv_id = done1
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationCompleted {
                conversation_id, ..
            } => Some(conversation_id.clone()),
            _ => None,
        })
        .unwrap();
    let orig_branch = sqlite.list_active_branch(&conv_id).await.unwrap();
    let u1_id = orig_branch[0].id.clone();
    let a1_id = orig_branch[1].id.clone();

    // Edit u1 -> creates u1_v2 + a1_v2 which fails mid-stream.
    handle
        .send_command(AppCommand::EditMessage {
            conversation_id: conv_id.clone(),
            message_id: u1_id.clone(),
            new_content: "EditedPromptBranch".into(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let edited_branch = sqlite.list_active_branch(&conv_id).await.unwrap();
    let u1_v2_id = edited_branch[0].id.clone();
    assert_eq!(edited_branch[1].status, MessageStatus::Error);
    assert_eq!(edited_branch[1].content, "PartialFailedBranchToken ");

    // Deleting the failed edited user branch restores active_leaf to original intact branch (u1 -> a1)
    // and purges EditedPromptBranch + PartialFailedBranchToken from search_fts.
    handle
        .send_command(AppCommand::DeleteMessage {
            conversation_id: conv_id.clone(),
            message_id: u1_v2_id,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationLoaded { .. })
    })
    .await;

    let restored = sqlite.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0].id, u1_id);
    assert_eq!(restored[1].id, a1_id);
    assert_eq!(restored[1].content, "OriginalAlphaResponse");
    assert!(
        sqlite
            .search_fts("EditedPromptBranch", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sqlite
            .search_fts("OriginalAlphaResponse", 10)
            .await
            .unwrap()
            .len(),
        1
    );

    // Regenerate a1 -> fails mid-stream, original a1 stays intact, deleting failed sibling restores a1.
    handle
        .send_command(AppCommand::RegenerateMessage {
            conversation_id: conv_id.clone(),
            message_id: a1_id.clone(),
        })
        .unwrap();
    let regen_fail = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationFailed { .. })
    })
    .await;
    let failed_regen_id = regen_fail
        .iter()
        .find_map(|e| match e {
            ControlEvent::GenerationFailed { message_id, .. } => Some(message_id.clone()),
            _ => None,
        })
        .unwrap();

    handle
        .send_command(AppCommand::DeleteMessage {
            conversation_id: conv_id.clone(),
            message_id: failed_regen_id,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationLoaded { .. })
    })
    .await;

    let final_branch = sqlite.list_active_branch(&conv_id).await.unwrap();
    assert_eq!(final_branch.len(), 2);
    assert_eq!(final_branch[1].id, a1_id);
    assert!(
        sqlite
            .search_fts("PartialFailedBranchToken", 10)
            .await
            .unwrap()
            .is_empty()
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();
}

#[tokio::test]
async fn e2e_synthetic_m3_load_and_streaming_frame_metrics() {
    let dir = tempdir().unwrap();
    let sqlite = SqliteStore::open(dir.path().join("bench-m3.db")).unwrap();

    for count in [10usize, 100, 500] {
        let conv_id = ConversationId::new(format!("conv-bench-{count}"));
        sqlite
            .create_conversation(ConversationRecord {
                id: conv_id.clone(),
                title: format!("Bench {count} messages"),
                project_id: None,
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

        let mut parent: Option<MessageId> = None;
        for i in 0..count {
            let role = if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            let content = if i % 2 == 1 {
                format!(
                    "### Turn {i}\n\nParagraph with **bold** and `code`.\n\n```rust\nfn step_{i}(x: usize) -> usize {{ x + {i} }}\n```\n"
                )
            } else {
                format!("Question {i} about Rust async scheduling.")
            };
            let msg_id = MessageId::new(format!("m-{count}-{i:04}"));
            sqlite
                .append_message(Message {
                    id: msg_id.clone(),
                    conversation_id: conv_id.clone(),
                    parent_id: parent.clone(),
                    role,
                    content,
                    reasoning: None,
                    status: MessageStatus::Completed,
                    provider_id: (role == MessageRole::Assistant)
                        .then(|| ProviderId::new("lemonade-local")),
                    model_id: (role == MessageRole::Assistant).then(|| ModelId::new("gemma-4")),
                    error_code: None,
                    error_message: None,
                    usage: None,
                    metadata: serde_json::json!({}),
                    created_at: 1000 + i as i64,
                    completed_at: Some(1000 + i as i64),
                })
                .await
                .unwrap();
            parent = Some(msg_id);
        }

        let load_start = Instant::now();
        let conv = sqlite.get_conversation(&conv_id).await.unwrap().unwrap();
        let messages = sqlite.list_active_branch(&conv_id).await.unwrap();
        let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(messages.len(), count);

        // Measure incremental streaming frames on the loaded thread.
        let ctx = Context::default();
        let mut cache = MarkdownBlockCache::new();
        let mut ime = false;
        let mut state = UiViewState::default();
        let info = UiLaunchInfo {
            data_dir: PathBuf::from("/tmp/kestrel-bench"),
            config_path: PathBuf::from("/tmp/kestrel-bench/settings.toml"),
            measure_startup_origin: None,
            measure_frames: true,
            lemonade_binary_detected: true,
            on_open_folder: Box::new(|_| Ok(())),
        };
        state.apply_control_event(ControlEvent::ConversationLoaded {
            conversation: conv,
            messages,
        });
        let stream_msg_id = MessageId::new(format!("stream-{count}"));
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
                created_at: 5000,
                completed_at: None,
            },
        });
        state.apply_control_event(ControlEvent::GenerationStarted {
            conversation_id: conv_id.clone(),
            message_id: stream_msg_id.clone(),
            provider_id: ProviderId::new("lemonade-local"),
            model_id: ModelId::new("gemma-4"),
        });

        // Warmup frame populates historical Markdown cache once.
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(
                    pos2(0.0, 0.0),
                    Vec2::new(1200.0, 800.0),
                )),
                ..Default::default()
            },
            |ui| {
                render_shell_with_cache(ui, &mut state, &info, &mut cache, &mut ime, &mut |_| {});
            },
        );
        out.textures_delta.clear();

        let mut frame_ms = Vec::with_capacity(20);
        for token_idx in 0..20 {
            state.apply_stream_delta(&StreamDelta {
                conversation_id: conv_id.clone(),
                message_id: stream_msg_id.clone(),
                content_append: format!("token{token_idx} "),
                reasoning_append: String::new(),
            });
            let t0 = Instant::now();
            let mut out = ctx.run_ui(
                RawInput {
                    time: Some(token_idx as f64 * 0.016),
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

        let stats = FrameTimeStats::from_samples(&frame_ms);
        assert_eq!(stats.samples, 20);
        eprintln!(
            "[M3 synthetic] messages={count} load_ms={load_ms:.2} stream_p50_ms={:.2} stream_p95_ms={:.2} stream_p99_ms={:.2}",
            stats.p50_ms, stats.p95_ms, stats.p99_ms
        );
    }

    sqlite.shutdown().await.unwrap();
}
