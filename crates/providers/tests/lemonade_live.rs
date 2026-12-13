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
                messages: vec![ChatMessage::text(
                    MessageRole::User,
                    "Reply with one short sentence confirming you are online.",
                )],
                params: SamplingParams {
                    max_tokens: Some(64),
                    temperature: Some(0.2),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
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
            ChatStreamEvent::Usage(_) | ChatStreamEvent::ToolCallDelta { .. } => {}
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
                messages: vec![ChatMessage::text(
                    MessageRole::User,
                    "Count slowly from 1 to 500 with one number per line.",
                )],
                params: SamplingParams {
                    max_tokens: Some(256),
                    temperature: Some(0.2),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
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
            Ok(ChatStreamEvent::Usage(_)) | Ok(ChatStreamEvent::ToolCallDelta { .. }) => {}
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

#[tokio::test]
#[ignore = "requires a live Lemonade server (set LEMONADE_TEST_URL=http://127.0.0.1:13305)"]
async fn lemonade_live_m4_catalog_options_and_hardware_telemetry() {
    let base_url =
        std::env::var("LEMONADE_TEST_URL").unwrap_or_else(|_| "http://127.0.0.1:13305".to_owned());
    let api_prefix = std::env::var("LEMONADE_TEST_PREFIX").unwrap_or_else(|_| "/v1".to_owned());
    let api_key = std::env::var("LEMONADE_TEST_API_KEY").ok();

    let config = ProviderConfig {
        id: ProviderId::new("lemonade-live-m4"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Live M4".to_owned(),
        base_url,
        api_prefix,
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: Some(60),
        created_at: 0,
        updated_at: 0,
    };

    let provider =
        LemonadeProvider::new(config, api_key).expect("live LemonadeProvider config must be valid");
    let caps = provider.provider_capabilities();
    assert!(caps.supports_catalog, "Lemonade must advertise M4 catalog");
    assert!(
        caps.supports_per_model_options,
        "Lemonade must advertise M4 per-model options"
    );

    let catalog = provider
        .as_model_catalog()
        .expect("LemonadeProvider implements ModelCatalog");
    let options = provider
        .as_model_options()
        .expect("LemonadeProvider implements ModelOptions");
    let telemetry = provider
        .as_hardware_telemetry()
        .expect("LemonadeProvider implements HardwareTelemetry");

    // 1. Full catalog listing (?show_all=true).
    let all_models = provider
        .list_models(ModelListFilter::AllCatalog, CancellationToken::new())
        .await
        .expect("live /v1/models?show_all=true should succeed");
    assert!(
        !all_models.is_empty(),
        "live /v1/models?show_all=true returned empty catalog"
    );
    let installed_count = all_models.iter().filter(|m| m.downloaded).count();
    eprintln!(
        "Live M4 catalog: {} total models ({} installed)",
        all_models.len(),
        installed_count
    );

    // 2. Hardware /v1/system-info (GPUs, storage, open recipes/backends) + /v1/system-stats.
    let sys_info = telemetry
        .system_info(CancellationToken::new())
        .await
        .expect("live /v1/system-info should succeed");
    assert!(sys_info.raw.is_object());
    assert!(
        !sys_info.recipes.is_empty(),
        "expected server-advertised open recipes in /v1/system-info"
    );
    eprintln!(
        "Live M4 system-info: os={:?}, gpus={}, storage={:?}, recipes={}",
        sys_info.os,
        sys_info.gpus.len(),
        sys_info.model_storage.as_ref().map(|s| &s.path),
        sys_info.recipes.len()
    );

    let sys_stats = telemetry
        .system_stats(CancellationToken::new())
        .await
        .expect("live /v1/system-stats should succeed");
    eprintln!(
        "Live M4 system-stats: cpu={:?}%, gpu={:?}%, vram_used={:?}, ram_used={:?}",
        sys_stats.cpu_percent,
        sys_stats.gpu_percent,
        sys_stats.vram_used_bytes,
        sys_stats.ram_used_bytes
    );

    // 3. Active downloads endpoint (/v1/downloads) or clean Unsupported on older servers.
    match catalog.list_downloads(CancellationToken::new()).await {
        Ok(downloads) => eprintln!("Live M4 downloads: {} active", downloads.len()),
        Err(ProviderError::Unsupported { .. }) => {
            eprintln!("Live M4 server does not expose /v1/downloads (mapped cleanly)");
        }
        Err(other) => panic!("unexpected /v1/downloads error: {other:?}"),
    }

    // 4. Non-destructive GET /v1/models/{id}/options on first installed model.
    if let Some(installed) = all_models.iter().find(|m| m.downloaded) {
        let model_opts = options
            .get_model_options(&installed.id, CancellationToken::new())
            .await
            .expect("live GET /v1/models/{id}/options should succeed");
        assert_eq!(model_opts.model_id, installed.id);
        eprintln!(
            "Live M4 options for {}: recipe={:?}, resolved_ctx={:?}, backend={:?}",
            model_opts.model_id,
            model_opts.recipe,
            model_opts.resolved_ctx_size,
            model_opts.backend
        );
    } else {
        eprintln!("No installed model found; skipping live GET /v1/models/{{id}}/options check.");
    }

    // 5. Optional opt-in pull + immediate cancel test when LEMONADE_TEST_PULL_MODEL is set.
    if let Ok(pull_name) = std::env::var("LEMONADE_TEST_PULL_MODEL")
        && !pull_name.trim().is_empty()
    {
        let cancel = CancellationToken::new();
        let mut stream = catalog
            .pull_model(
                kestrel_core::domain::PullRequest {
                    model_id: ModelId::new(pull_name.trim().to_owned()),
                    checkpoint: None,
                    recipe: None,
                },
                cancel.clone(),
            )
            .await
            .expect("live pull_model stream should open");
        if let Some(first) = stream.next().await {
            eprintln!("Live M4 opt-in pull first event: {first:?}");
            cancel.cancel();
        }
    }
}
