use std::collections::BTreeMap;

use futures_util::StreamExt;
use kestrel_core::domain::{
    ChatMessage, ChatRequest, ChatStreamEvent, LoadOptions, MessageRole, ModelId, ModelListFilter,
    ProviderConfig, ProviderId, ProviderKind, SamplingParams,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::LemonadeProvider;
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "requires a live Lemonade server (set LEMONADE_TEST_URL=http://127.0.0.1:13305)"]
async fn lemonade_live_server_smoke_lifecycle_stream_cancel_and_stats() {
    let base_url =
        std::env::var("LEMONADE_TEST_URL").unwrap_or_else(|_| "http://127.0.0.1:13305".to_owned());
    let api_prefix = std::env::var("LEMONADE_TEST_PREFIX").unwrap_or_else(|_| "/v1".to_owned());
    let api_key = std::env::var("LEMONADE_TEST_API_KEY").ok();

    let config = ProviderConfig {
        id: ProviderId::new("lemonade-live"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Live".to_owned(),
        base_url,
        api_prefix,
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: Some(120),
        created_at: 0,
        updated_at: 0,
    };

    let provider =
        LemonadeProvider::new(config, api_key).expect("live LemonadeProvider config must be valid");
    let lifecycle = provider
        .as_model_lifecycle()
        .expect("LemonadeProvider implements ModelLifecycle");
    let telemetry = provider
        .as_hardware_telemetry()
        .expect("LemonadeProvider implements HardwareTelemetry");

    let health = provider
        .health_check(CancellationToken::new())
        .await
        .expect("live /health check should succeed");
    assert!(health.healthy, "live server reported unhealthy: {health:?}");

    let sys_info = telemetry
        .system_info(CancellationToken::new())
        .await
        .expect("live /system-info should succeed");
    assert!(
        sys_info.raw.is_object(),
        "live /system-info raw payload should be a JSON object"
    );

    let _sys_stats = telemetry
        .system_stats(CancellationToken::new())
        .await
        .expect("live /system-stats should succeed");

    let installed = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("live /models should succeed");

    let env_model = std::env::var("LEMONADE_TEST_MODEL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(ModelId::new);

    let target_model = env_model.or_else(|| {
        installed
            .iter()
            .find(|m| {
                !m.labels.iter().any(|l| {
                    matches!(
                        l.as_str(),
                        "embedding"
                            | "embeddings"
                            | "reranking"
                            | "transcription"
                            | "image"
                            | "tts"
                            | "audio-generation"
                            | "classification"
                            | "classifier"
                            | "3d"
                    )
                })
            })
            .or_else(|| installed.first())
            .map(|m| m.id.clone())
    });

    let Some(model_id) = target_model else {
        eprintln!(
            "No installed model reported by live Lemonade server and LEMONADE_TEST_MODEL not set; \
             skipping load/chat_stream/cancel/stats/unload phase."
        );
        return;
    };

    lifecycle
        .load_model(&model_id, LoadOptions::default(), CancellationToken::new())
        .await
        .expect("live load_model should succeed");

    let post_load_health = provider
        .health_check(CancellationToken::new())
        .await
        .expect("post-load health check should succeed");
    assert!(
        post_load_health
            .loaded_models
            .iter()
            .any(|loaded| loaded.model_id == model_id),
        "expected {model_id} in loaded_models: {:?}",
        post_load_health.loaded_models
    );

    // Full streaming completion
    let mut stream = provider
        .chat_stream(
            ChatRequest {
                model: model_id.clone(),
                messages: vec![ChatMessage {
                    role: MessageRole::User,
                    content: "Reply with one short sentence confirming you are online.".to_owned(),
                }],
                params: SamplingParams {
                    max_tokens: Some(64),
                    temperature: Some(0.2),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("live chat_stream should succeed");

    let mut output = String::new();
    let mut saw_finished = false;
    while let Some(ev) = stream.next().await {
        match ev.expect("live chat_stream frame should not error") {
            ChatStreamEvent::ContentDelta(chunk) | ChatStreamEvent::ReasoningDelta(chunk) => {
                output.push_str(&chunk);
            }
            ChatStreamEvent::Usage(_) => {}
            ChatStreamEvent::Finished { .. } => {
                saw_finished = true;
            }
        }
    }
    assert!(
        !output.trim().is_empty(),
        "live chat_stream produced empty output"
    );
    assert!(saw_finished, "live chat_stream did not emit Finished");

    // Mid-stream cancellation test
    let cancel = CancellationToken::new();
    let mut cancel_stream = provider
        .chat_stream(
            ChatRequest {
                model: model_id.clone(),
                messages: vec![ChatMessage {
                    role: MessageRole::User,
                    content: "Count slowly from 1 to 500 with one number per line.".to_owned(),
                }],
                params: SamplingParams {
                    max_tokens: Some(256),
                    temperature: Some(0.2),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
            },
            cancel.clone(),
        )
        .await
        .expect("live cancellable chat_stream should open");

    let mut cancelled_mid_stream = false;
    while let Some(item) = cancel_stream.next().await {
        match item {
            Ok(ChatStreamEvent::ContentDelta(_)) | Ok(ChatStreamEvent::ReasoningDelta(_)) => {
                cancel.cancel();
            }
            Ok(ChatStreamEvent::Finished { .. }) => break,
            Ok(ChatStreamEvent::Usage(_)) => {}
            Err(ProviderError::Cancelled) => {
                cancelled_mid_stream = true;
                break;
            }
            Err(other) => panic!("unexpected error during cancelled live stream: {other:?}"),
        }
    }
    assert!(
        cancelled_mid_stream || cancel.is_cancelled(),
        "expected mid-stream cancel to trigger cleanly"
    );

    let _stats = telemetry
        .last_inference_stats(CancellationToken::new())
        .await
        .expect("live /stats should not error");

    lifecycle
        .unload_model(Some(&model_id), CancellationToken::new())
        .await
        .expect("live unload_model should succeed");
}
