use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use kestrel_core::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, FinishReason, MessageRole,
    ModelId, ModelListFilter, ProviderConfig, ProviderId, ProviderKind, SamplingParams, SecretRef,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::OpenAiCompatibleProvider;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sample_openai_config(base_url: &str) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("openai-remote"),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "OpenAI Remote".into(),
        base_url: base_url.to_owned(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: Some(SecretRef::SessionOnly),
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: Some(30),
        created_at: 1,
        updated_at: 1,
    }
}

#[test]
fn openai_compatible_blocks_non_loopback_http_even_before_secret_resolves() {
    // 1. Non-loopback plain HTTP with configured api_key_ref (even when secret is currently None!) MUST block.
    let mut env_cfg = sample_openai_config("http://api.example.com");
    env_cfg.api_key_ref = Some(SecretRef::EnvVar("OPENAI_API_KEY".into()));
    env_cfg.allow_insecure_http = false;
    assert!(matches!(
        OpenAiCompatibleProvider::new(env_cfg.clone(), None),
        Err(ProviderError::InsecureEndpointBlocked { .. })
    ));

    // Explicit opt-in allows it.
    env_cfg.allow_insecure_http = true;
    assert!(OpenAiCompatibleProvider::new(env_cfg, None).is_ok());

    // 2. Non-loopback plain HTTP with resolved API key and no opt-in MUST block.
    let raw_cfg = sample_openai_config("http://api.example.com");
    assert!(matches!(
        OpenAiCompatibleProvider::new(raw_cfg, Some("sk-test".into())),
        Err(ProviderError::InsecureEndpointBlocked { .. })
    ));

    // 3. Loopback plain HTTP is allowed seamlessly.
    let local_cfg = sample_openai_config("http://127.0.0.1:11434");
    assert!(OpenAiCompatibleProvider::new(local_cfg, Some("sk-local".into())).is_ok());

    // 4. HTTPS remote succeeds and Debug output redacts API key and custom header values.
    let mut https_cfg = sample_openai_config("https://api.example.com");
    https_cfg
        .custom_headers
        .insert("X-Title".into(), "secret-header-value-999".into());
    let provider = OpenAiCompatibleProvider::new(https_cfg, Some("sk-remote-secret-777".into()))
        .expect("HTTPS remote provider builds");
    assert_eq!(provider.kind(), ProviderKind::OpenAiCompatible);
    let caps = provider.provider_capabilities();
    assert!(!caps.supports_lifecycle);
    assert!(!caps.supports_catalog);
    assert!(!caps.supports_per_model_options);
    assert!(!caps.supports_hardware_telemetry);
    assert!(provider.as_model_lifecycle().is_none());
    assert!(provider.as_model_catalog().is_none());
    assert!(provider.as_model_options().is_none());
    assert!(provider.as_hardware_telemetry().is_none());

    let dbg = format!("{provider:?}");
    assert!(
        !dbg.contains("sk-remote-secret-777"),
        "API key leaked: {dbg}"
    );
    assert!(
        !dbg.contains("secret-header-value-999"),
        "custom header value leaked: {dbg}"
    );
}

#[tokio::test]
async fn openai_compatible_models_merges_custom_and_falls_back_on_404_405() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer sk-list-test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {
                    "id": "gpt-4o-mini",
                    "object": "model",
                    "owned_by": "openai",
                    "context_length": 128000
                },
                {
                    "id": "custom-a",
                    "object": "model",
                    "max_model_len": 32768
                }
            ]
        })))
        .mount(&server)
        .await;

    let mut cfg = sample_openai_config(&server.uri());
    cfg.custom_models = vec!["custom-a".into(), "manual-only".into(), "  ".into()];
    let provider =
        OpenAiCompatibleProvider::new(cfg, Some("sk-list-test".into())).expect("build provider");

    let status = provider
        .health_check(CancellationToken::new())
        .await
        .expect("health_check ok");
    assert!(status.healthy);

    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("list_models ok");

    assert_eq!(models.len(), 3);
    let gpt = models
        .iter()
        .find(|m| m.id.as_str() == "gpt-4o-mini")
        .expect("gpt-4o-mini present");
    assert_eq!(gpt.capabilities.context_length, Some(128000));
    assert_eq!(
        gpt.capabilities.supports_assistant_prefill,
        CapabilitySupport::Unsupported
    );
    assert_eq!(
        gpt.capabilities.supports_extended_samplers,
        CapabilitySupport::Unsupported
    );
    assert_eq!(
        gpt.capabilities.supports_reasoning,
        CapabilitySupport::Unknown
    );
    assert!(gpt.downloaded);
    assert!(!gpt.loaded);

    let custom_a = models
        .iter()
        .find(|m| m.id.as_str() == "custom-a")
        .expect("custom-a deduplicated");
    assert_eq!(custom_a.capabilities.context_length, Some(32768));

    let manual = models
        .iter()
        .find(|m| m.id.as_str() == "manual-only")
        .expect("manual-only merged");
    assert_eq!(manual.capabilities.context_length, None);

    // 404 / 405 fallback when custom_models is non-empty vs empty.
    let server_404 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
        .mount(&server_404)
        .await;

    let mut cfg_manual = sample_openai_config(&server_404.uri());
    cfg_manual.custom_models = vec!["manual-model".into()];
    let prov_manual =
        OpenAiCompatibleProvider::new(cfg_manual, Some("sk-404".into())).expect("build");
    let health_manual = prov_manual
        .health_check(CancellationToken::new())
        .await
        .expect("404 with manual models counts as reachable");
    assert!(health_manual.healthy);
    let listed_manual = prov_manual
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("404 falls back to manual models");
    assert_eq!(listed_manual.len(), 1);
    assert_eq!(listed_manual[0].id.as_str(), "manual-model");

    let cfg_empty = sample_openai_config(&server_404.uri());
    let prov_empty =
        OpenAiCompatibleProvider::new(cfg_empty, Some("sk-404".into())).expect("build");
    assert!(
        prov_empty
            .health_check(CancellationToken::new())
            .await
            .is_err()
    );
    assert!(
        prov_empty
            .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn openai_compatible_chat_stream_forwards_headers_filters_samplers_and_handles_reasoning_and_cancel()
 {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Plan.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"<think>Deep</think>Hello \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"world!\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer sk-live"))
        .and(header("x-title", "Kestrel"))
        .and(body_partial_json(json!({
            "model": "gpt-4o-mini",
            "stream": true
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = sample_openai_config(&server.uri());
    cfg.custom_headers
        .insert("X-Title".into(), "Kestrel".into());
    let provider = OpenAiCompatibleProvider::new(cfg, Some("sk-live".into())).expect("build");

    // 1. Standard params (extended samplers omitted).
    let req = ChatRequest {
        model: ModelId::new("gpt-4o-mini"),
        messages: vec![ChatMessage::text(MessageRole::User, "Say hi")],
        params: SamplingParams {
            temperature: Some(0.5),
            ..Default::default()
        },
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };

    let mut stream = provider
        .chat_stream(req, CancellationToken::new())
        .await
        .expect("stream starts");
    let mut reasoning = String::new();
    let mut content = String::new();
    let mut usage_tokens = None;
    let mut finish = None;
    while let Some(item) = stream.next().await {
        match item.expect("valid sse event") {
            ChatStreamEvent::ReasoningDelta(r) => reasoning.push_str(&r),
            ChatStreamEvent::ContentDelta(c) => content.push_str(&c),
            ChatStreamEvent::Usage(u) => {
                usage_tokens = Some((u.prompt_tokens, u.completion_tokens))
            }
            ChatStreamEvent::Finished { finish_reason } => finish = Some(finish_reason),
            ChatStreamEvent::ToolCallDelta { .. } => {}
        }
    }
    assert_eq!(reasoning, "Plan.Deep");
    assert_eq!(content, "Hello world!");
    assert_eq!(usage_tokens, Some((Some(12), Some(5))));
    assert_eq!(finish, Some(FinishReason::Stop));

    // Verify wire JSON omitted extended samplers.
    let received = server.received_requests().await.expect("recorded requests");
    let first_json: serde_json::Value =
        serde_json::from_slice(&received[0].body).expect("json body");
    assert!(first_json.get("top_k").is_none());
    assert!(first_json.get("min_p").is_none());
    assert!(first_json.get("repeat_penalty").is_none());

    // 2. When extended samplers ARE populated in ChatRequest (after capability check), they are sent.
    let req_ext = ChatRequest {
        model: ModelId::new("gpt-4o-mini"),
        messages: vec![ChatMessage::text(MessageRole::User, "With extended")],
        params: SamplingParams {
            top_k: Some(40),
            min_p: Some(0.05),
            repeat_penalty: Some(1.1),
            ..Default::default()
        },
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancelled = provider.chat_stream(req_ext.clone(), cancel).await;
    assert!(matches!(cancelled, Err(ProviderError::Cancelled)));

    let mut stream2 = provider
        .chat_stream(req_ext, CancellationToken::new())
        .await
        .expect("stream 2 starts");
    while stream2.next().await.is_some() {}
    let received2 = server.received_requests().await.expect("recorded requests");
    let second_json: serde_json::Value =
        serde_json::from_slice(&received2[1].body).expect("json body");
    assert_eq!(second_json.get("top_k").and_then(|v| v.as_u64()), Some(40));
    assert!(second_json.get("min_p").is_some());
    assert!(second_json.get("repeat_penalty").is_some());
}

#[tokio::test]
async fn openai_compatible_maps_auth_rate_limit_context_limit_and_timeout_errors() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(401).set_body_string("invalid api key"))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let cfg = sample_openai_config(&server.uri());
    let provider = OpenAiCompatibleProvider::new(cfg, Some("sk-bad".into())).expect("build");
    assert!(matches!(
        provider.health_check(CancellationToken::new()).await,
        Err(ProviderError::Unauthorized { status: 401 })
    ));

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "7")
                .set_body_string("rate limited"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    assert!(matches!(
        provider.health_check(CancellationToken::new()).await,
        Err(ProviderError::RateLimited {
            retry_after_secs: Some(7)
        })
    ));

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": {"message": "maximum context length exceeded"}})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let req = ChatRequest {
        model: ModelId::new("gpt-4o-mini"),
        messages: vec![ChatMessage::text(MessageRole::User, "huge prompt")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };
    assert!(matches!(
        provider.chat_stream(req, CancellationToken::new()).await,
        Err(ProviderError::ContextLimitExceeded { .. })
    ));

    let slow_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(3))
                .set_body_json(json!({"data": []})),
        )
        .mount(&slow_server)
        .await;
    let mut slow_cfg = sample_openai_config(&slow_server.uri());
    slow_cfg.request_timeout_secs = Some(1);
    let slow_provider = OpenAiCompatibleProvider::new(slow_cfg, None).expect("build");
    assert!(matches!(
        slow_provider.health_check(CancellationToken::new()).await,
        Err(ProviderError::Timeout { .. })
    ));
}

#[tokio::test]
async fn openai_compatible_models_tolerates_negative_and_overflow_context_lengths() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                { "id": "neg-ctx-model", "context_length": -1 },
                { "id": "huge-ctx-model", "max_model_len": 5000000000_i64 },
                { "id": "good-ctx-model", "max_context_length": 32768 }
            ]
        })))
        .mount(&server)
        .await;

    let provider =
        OpenAiCompatibleProvider::new(sample_openai_config(&server.uri()), None).expect("build");
    let health = provider
        .health_check(CancellationToken::new())
        .await
        .expect("health_check tolerates -1 and overflow context lengths");
    assert!(health.healthy);

    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("list_models tolerates -1 and overflow context lengths");
    assert_eq!(models.len(), 3);
    assert_eq!(
        models
            .iter()
            .find(|m| m.id.as_str() == "neg-ctx-model")
            .unwrap()
            .capabilities
            .context_length,
        None
    );
    assert_eq!(
        models
            .iter()
            .find(|m| m.id.as_str() == "huge-ctx-model")
            .unwrap()
            .capabilities
            .context_length,
        None
    );
    assert_eq!(
        models
            .iter()
            .find(|m| m.id.as_str() == "good-ctx-model")
            .unwrap()
            .capabilities
            .context_length,
        Some(32768)
    );
}
