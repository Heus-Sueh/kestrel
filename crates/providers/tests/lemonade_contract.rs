use std::collections::BTreeMap;

use futures_util::StreamExt;
use kestrel_core::domain::{
    BackendId, CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, FinishReason,
    LoadOptions, MessageRole, ModelId, ModelListFilter, ProviderConfig, ProviderId, ProviderKind,
    RecipeId, SamplingParams, TokenUsage,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::LemonadeProvider;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_json, header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_config(base_url: &str, api_prefix: &str) -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("lemonade-test"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Test".to_owned(),
        base_url: base_url.to_owned(),
        api_prefix: api_prefix.to_owned(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 0,
        updated_at: 0,
    }
}

#[test]
fn lemonade_constructor_validates_endpoint_and_reports_capabilities() {
    let bad_cfg = make_config("not a valid url", "/v1");
    assert!(matches!(
        LemonadeProvider::new(bad_cfg, None),
        Err(ProviderError::InvalidEndpoint { .. })
    ));

    let remote_http_cfg = make_config("http://lemonade.example.com:13305", "/v1");
    assert!(matches!(
        LemonadeProvider::new(remote_http_cfg.clone(), Some("secret-key".to_owned())),
        Err(ProviderError::InsecureEndpointBlocked { .. })
    ));

    let mut allowed_remote = remote_http_cfg;
    allowed_remote.allow_insecure_http = true;
    assert!(LemonadeProvider::new(allowed_remote, Some("secret-key".to_owned())).is_ok());

    let loopback_cfg = make_config("http://127.0.0.1:13305", "/v1");
    let provider = LemonadeProvider::new(loopback_cfg, Some("loopback-key".to_owned()))
        .expect("loopback HTTP with api_key should succeed");

    assert_eq!(provider.id(), &ProviderId::new("lemonade-test"));
    assert_eq!(provider.kind(), ProviderKind::Lemonade);
    assert_eq!(provider.display_name(), "Lemonade Test");

    let caps = provider.provider_capabilities();
    assert!(caps.supports_lifecycle);
    assert!(caps.supports_hardware_telemetry);
    assert!(caps.supports_catalog);
    assert!(caps.supports_per_model_options);

    assert!(provider.as_model_lifecycle().is_some());
    assert!(provider.as_hardware_telemetry().is_some());
    assert!(provider.as_model_catalog().is_some());
    assert!(provider.as_model_options().is_some());
}

#[tokio::test]
async fn lemonade_health_parses_loaded_models_and_tolerates_extra_fields() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "version": "9.3.3",
            "max_loaded_models": 2,
            "model_loaded": "Llama-3.2-1B-Instruct-Hybrid",
            "all_models_loaded": [
                {
                    "model_name": "Llama-3.2-1B-Instruct-Hybrid",
                    "recipe": "ryzenai-llm",
                    "backend": "oga-hybrid",
                    "type": "llm",
                    "device": "gpu npu",
                    "pinned": true,
                    "slot_pool": "shared",
                    "pid": 4242,
                    "launch_command": ["ryzenai-server", "--ctx-size", "4096"]
                },
                {
                    "model_name": "nomic-embed-text-v1-GGUF",
                    "recipe": "llamacpp",
                    "type": "embedding",
                    "device": "gpu",
                    "recipe_options": {
                        "ctx_size": 8192,
                        "llamacpp_backend": "rocm"
                    }
                }
            ],
            "unknown_future_field": {
                "nested": [1, 2, 3],
                "flag": true
            }
        })))
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");
    let status = provider
        .health_check(CancellationToken::new())
        .await
        .expect("health_check should succeed");

    assert!(status.healthy);
    assert_eq!(status.version.as_deref(), Some("9.3.3"));
    assert_eq!(status.max_loaded_models, Some(2));
    assert_eq!(status.loaded_models.len(), 2);

    assert_eq!(
        status.loaded_models[0].model_id,
        ModelId::new("Llama-3.2-1B-Instruct-Hybrid")
    );
    assert_eq!(
        status.loaded_models[0].recipe,
        Some(RecipeId::new("ryzenai-llm"))
    );
    assert_eq!(
        status.loaded_models[0].backend,
        Some(BackendId::new("oga-hybrid"))
    );
    assert_eq!(status.loaded_models[0].device.as_deref(), Some("gpu npu"));
    assert_eq!(status.loaded_models[0].model_type.as_deref(), Some("llm"));

    assert_eq!(
        status.loaded_models[1].model_id,
        ModelId::new("nomic-embed-text-v1-GGUF")
    );
    assert_eq!(
        status.loaded_models[1].recipe,
        Some(RecipeId::new("llamacpp"))
    );
    assert_eq!(
        status.loaded_models[1].backend,
        Some(BackendId::new("rocm"))
    );
    assert_eq!(status.loaded_models[1].device.as_deref(), Some("gpu"));
    assert_eq!(
        status.loaded_models[1].model_type.as_deref(),
        Some("embedding")
    );
}

#[tokio::test]
async fn lemonade_health_tolerates_omitted_status_null_arrays_and_max_models_map() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "2026.42.1",
            "all_models_loaded": null,
            "max_models": {
                "llm": 3,
                "embedding": 1
            }
        })))
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");
    let status = provider
        .health_check(CancellationToken::new())
        .await
        .expect("health_check with omitted status should succeed on HTTP 200");

    assert!(status.healthy);
    assert_eq!(status.version.as_deref(), Some("2026.42.1"));
    assert!(status.loaded_models.is_empty());
    assert_eq!(status.max_loaded_models, Some(3));
}

#[tokio::test]
async fn lemonade_models_merges_loaded_state_and_supports_show_all_filter() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param_is_missing("show_all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {
                    "id": "Qwen3-0.6B-GGUF",
                    "checkpoint": "unsloth/Qwen3-0.6B-GGUF:Q4_0",
                    "recipe": "llamacpp",
                    "size": 0.5,
                    "context_length": 8192,
                    "downloaded": true,
                    "labels": ["reasoning", "tool-calling", "hot"],
                    "future_field": "ignored"
                },
                {
                    "id": "Gemma-3-4b-it-GGUF",
                    "checkpoint": "ggml-org/gemma-3-4b-it-GGUF:Q4_K_M",
                    "recipe": "oga-future",
                    "size_bytes": 3_876_208_640_u64,
                    "downloaded": true,
                    "labels": ["vision", "tools"]
                },
                {
                    "id": "Plain-Model"
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param("show_all", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {
                    "id": "Qwen3-0.6B-GGUF",
                    "recipe": "llamacpp",
                    "size": 0.5,
                    "downloaded": true,
                    "labels": ["reasoning"]
                },
                {
                    "id": "Catalog-Only-70B",
                    "checkpoint": "meta/Llama-3.3-70B:Q4_K_M",
                    "recipe": "llamacpp",
                    "size": 42.5,
                    "downloaded": false,
                    "labels": ["reasoning"]
                },
                {
                    "id": "Missing-Downloaded-Flag",
                    "recipe": "llamacpp"
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "all_models_loaded": [
                {
                    "model_name": "Qwen3-0.6B-GGUF",
                    "recipe": "llamacpp",
                    "recipe_options": {
                        "llamacpp_backend": "vulkan"
                    }
                }
            ]
        })))
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");

    let installed = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("list_models InstalledOnly should succeed");

    assert_eq!(installed.len(), 3);

    let qwen = &installed[0];
    assert_eq!(qwen.id, ModelId::new("Qwen3-0.6B-GGUF"));
    assert_eq!(qwen.provider_id, ProviderId::new("lemonade-test"));
    assert_eq!(qwen.recipe, Some(RecipeId::new("llamacpp")));
    assert_eq!(qwen.backend, Some(BackendId::new("vulkan")));
    assert_eq!(qwen.size_bytes, Some(536_870_912));
    assert!(qwen.downloaded);
    assert!(qwen.loaded);
    assert_eq!(
        qwen.capabilities.supports_reasoning,
        CapabilitySupport::Supported
    );
    assert_eq!(
        qwen.capabilities.supports_tools,
        CapabilitySupport::Supported
    );
    assert_eq!(
        qwen.capabilities.supports_vision,
        CapabilitySupport::Unknown
    );
    assert_eq!(
        qwen.capabilities.supports_assistant_prefill,
        CapabilitySupport::Unknown
    );
    assert_eq!(
        qwen.capabilities.supports_extended_samplers,
        CapabilitySupport::Unknown
    );
    assert_eq!(qwen.capabilities.context_length, Some(8192));

    let gemma = &installed[1];
    assert_eq!(gemma.id, ModelId::new("Gemma-3-4b-it-GGUF"));
    assert_eq!(gemma.recipe, Some(RecipeId::new("oga-future")));
    assert_eq!(gemma.size_bytes, Some(3_876_208_640));
    assert!(!gemma.loaded);
    assert_eq!(
        gemma.capabilities.supports_vision,
        CapabilitySupport::Supported
    );
    assert_eq!(
        gemma.capabilities.supports_tools,
        CapabilitySupport::Supported
    );
    assert_eq!(
        gemma.capabilities.supports_reasoning,
        CapabilitySupport::Unknown
    );

    let plain = &installed[2];
    assert!(plain.downloaded);
    assert!(!plain.loaded);
    assert_eq!(plain.size_bytes, None);

    let catalog = provider
        .list_models(ModelListFilter::AllCatalog, CancellationToken::new())
        .await
        .expect("list_models AllCatalog should succeed");

    assert_eq!(catalog.len(), 3);
    assert!(catalog[0].loaded);
    assert!(catalog[0].downloaded);
    assert_eq!(catalog[1].id, ModelId::new("Catalog-Only-70B"));
    assert!(!catalog[1].downloaded);
    assert!(!catalog[1].loaded);
    assert_eq!(
        catalog[1].capabilities.supports_reasoning,
        CapabilitySupport::Supported
    );
    assert!(!catalog[2].downloaded);
}

#[tokio::test]
async fn lemonade_models_survives_health_probe_failure_best_effort() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {
                    "id": "Qwen3-0.6B-GGUF",
                    "downloaded": true,
                    "loaded": true
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(503).set_body_string("temporarily unavailable"))
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");
    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("list_models should succeed even if health_check fails");

    assert_eq!(models.len(), 1);
    assert!(models[0].loaded);
}

#[tokio::test]
async fn lemonade_load_unload_system_info_stats_and_chat_stream_contracts() {
    let server = MockServer::start().await;

    // 1. POST /v1/load with full LoadOptions
    Mock::given(method("POST"))
        .and(path("/v1/load"))
        .and(body_json(json!({
            "model_name": "Qwen3-0.6B-GGUF",
            "ctx_size": 8192,
            "llamacpp_backend": "rocm-next",
            "llamacpp_device": "gpu:0",
            "llamacpp_args": "--flash-attn on",
            "merge_args": true,
            "save_options": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "message": "Loaded model: Qwen3-0.6B-GGUF"
        })))
        .mount(&server)
        .await;

    // 2. POST /v1/load with default LoadOptions (optional fields omitted)
    Mock::given(method("POST"))
        .and(path("/v1/load"))
        .and(body_json(json!({
            "model_name": "Minimal-Model"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success"
        })))
        .mount(&server)
        .await;

    // 3. POST /v1/unload single model
    Mock::given(method("POST"))
        .and(path("/v1/unload"))
        .and(body_json(json!({
            "model_name": "Qwen3-0.6B-GGUF"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "message": "Model unloaded successfully"
        })))
        .mount(&server)
        .await;

    // 4. POST /v1/unload all models ({})
    Mock::given(method("POST"))
        .and(path("/v1/unload"))
        .and(body_json(json!({})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "message": "All models unloaded"
        })))
        .mount(&server)
        .await;

    // 5. GET /v1/system-info with open recipes/backends including unknown "npu-v3"
    let system_info_payload = json!({
        "os": "Linux 6.12 x86_64",
        "processor": "AMD Ryzen AI 9 HX 375",
        "system_ram_gb": 16.0,
        "devices": {
            "cpu": { "name": "i7-8700K", "cores": 6 },
            "amd_gpu": [{ "name": "AMD Radeon RX 7600", "vram_gb": 8.0 }]
        },
        "recipes": {
            "llamacpp": {
                "default_backend": "vulkan",
                "backends": {
                    "vulkan": {
                        "state": "installed",
                        "tier": "primary",
                        "devices": ["cpu", "amd_gpu"],
                        "version": "b7869",
                        "format": "gguf"
                    },
                    "npu-v3": {
                        "state": "installable",
                        "tier": "experimental",
                        "devices": ["amd_npu"],
                        "future_capability": "int4-hybrid"
                    }
                }
            },
            "future-recipe": {
                "backends": {
                    "custom-accel": {
                        "state": "installed",
                        "devices": ["npu0"]
                    }
                }
            }
        }
    });
    Mock::given(method("GET"))
        .and(path("/v1/system-info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(system_info_payload.clone()))
        .mount(&server)
        .await;

    // 6. GET /v1/system-stats
    let system_stats_payload = json!({
        "cpu_percent": 14.5,
        "memory_gb": 6.0,
        "gpu_percent": 52.0,
        "vram_gb": 2.5,
        "vram_total_bytes": 8_589_934_592_u64,
        "npu_percent": null
    });
    Mock::given(method("GET"))
        .and(path("/v1/system-stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(system_stats_payload.clone()))
        .mount(&server)
        .await;

    // 7. GET /v1/stats (present)
    Mock::given(method("GET"))
        .and(path("/v1/stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "prompt_tokens": 24,
            "completion_tokens": 12,
            "tokens_per_second": 48.5,
            "time_to_first_token_ms": 115.2
        })))
        .mount(&server)
        .await;

    // 8. POST /v1/chat/completions SSE stream
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"<think>step\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"</think>Hi!\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3,\"total_tokens\":13,\"tokens_per_second\":41.0}}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(json!({
            "model": "Qwen3-0.6B-GGUF",
            "messages": [
                { "role": "system", "content": "Be brief." },
                { "role": "user", "content": "Hello" }
            ],
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": 0.5,
            "max_tokens": 64,
            "stop": ["END"]
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");
    let lifecycle = provider
        .as_model_lifecycle()
        .expect("lifecycle port present");
    let telemetry = provider
        .as_hardware_telemetry()
        .expect("telemetry port present");

    lifecycle
        .load_model(
            &ModelId::new("Qwen3-0.6B-GGUF"),
            LoadOptions {
                ctx_size: Some(8192),
                backend: Some(BackendId::new("rocm-next")),
                device: Some("gpu:0".to_owned()),
                extra_args: Some("--flash-attn on".to_owned()),
                merge_args: true,
                save_options: true,
            },
            CancellationToken::new(),
        )
        .await
        .expect("load_model with full options should succeed");

    lifecycle
        .load_model(
            &ModelId::new("Minimal-Model"),
            LoadOptions::default(),
            CancellationToken::new(),
        )
        .await
        .expect("load_model with default options should succeed");

    lifecycle
        .unload_model(
            Some(&ModelId::new("Qwen3-0.6B-GGUF")),
            CancellationToken::new(),
        )
        .await
        .expect("unload single model should succeed");

    lifecycle
        .unload_model(None, CancellationToken::new())
        .await
        .expect("unload all models should succeed");

    let sys_info = telemetry
        .system_info(CancellationToken::new())
        .await
        .expect("system_info should succeed");
    assert_eq!(sys_info.os.as_deref(), Some("Linux 6.12 x86_64"));
    assert_eq!(sys_info.cpu.as_deref(), Some("AMD Ryzen AI 9 HX 375"));
    assert_eq!(sys_info.total_ram_bytes, Some(16 * 1024 * 1024 * 1024_u64));
    assert_eq!(sys_info.raw, system_info_payload);
    assert_eq!(sys_info.recipes.len(), 2);

    let llamacpp = sys_info
        .recipes
        .iter()
        .find(|r| r.recipe == RecipeId::new("llamacpp"))
        .expect("llamacpp recipe present");
    let npu_v3 = llamacpp
        .backends
        .iter()
        .find(|b| b.backend == BackendId::new("npu-v3"))
        .expect("unknown future backend npu-v3 preserved");
    assert_eq!(npu_v3.state, "installable");
    assert_eq!(npu_v3.tier.as_deref(), Some("experimental"));
    assert_eq!(npu_v3.devices, vec!["amd_npu".to_owned()]);
    assert_eq!(
        npu_v3
            .extra
            .get("future_capability")
            .and_then(Value::as_str),
        Some("int4-hybrid")
    );

    let sys_stats = telemetry
        .system_stats(CancellationToken::new())
        .await
        .expect("system_stats should succeed");
    assert_eq!(sys_stats.cpu_percent, Some(14.5));
    assert_eq!(sys_stats.gpu_percent, Some(52.0));
    assert_eq!(
        sys_stats.vram_used_bytes,
        Some((2.5 * 1_073_741_824.0_f64) as u64)
    );
    assert_eq!(sys_stats.vram_total_bytes, Some(8_589_934_592));
    assert_eq!(sys_stats.ram_used_bytes, Some(6 * 1024 * 1024 * 1024_u64));
    assert_eq!(sys_stats.raw, system_stats_payload);

    let stats = telemetry
        .last_inference_stats(CancellationToken::new())
        .await
        .expect("last_inference_stats should succeed")
        .expect("stats should be Some");
    assert_eq!(stats.prompt_tokens, Some(24));
    assert_eq!(stats.completion_tokens, Some(12));
    assert_eq!(stats.tokens_per_second, Some(48.5));
    assert_eq!(stats.time_to_first_token_ms, Some(115.2));

    let request = ChatRequest {
        model: ModelId::new("Qwen3-0.6B-GGUF"),
        messages: vec![
            ChatMessage::text(MessageRole::System, "Be brief."),
            ChatMessage::text(MessageRole::User, "Hello"),
        ],
        params: SamplingParams {
            temperature: Some(0.5),
            max_tokens: Some(64),
            stop: vec!["END".to_owned()],
            ..SamplingParams::default()
        },
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };
    let mut stream = provider
        .chat_stream(request, CancellationToken::new())
        .await
        .expect("chat_stream should open SSE stream");
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev.expect("stream event should not fail"));
    }

    assert_eq!(
        events,
        vec![
            ChatStreamEvent::ReasoningDelta("step".to_owned()),
            ChatStreamEvent::ContentDelta("Hi!".to_owned()),
            ChatStreamEvent::Usage(TokenUsage {
                prompt_tokens: Some(10),
                completion_tokens: Some(3),
                total_tokens: Some(13),
                tokens_per_second: Some(41.0),
            }),
            ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            },
        ]
    );
}

#[tokio::test]
async fn lemonade_stats_handles_404_empty_and_lemonade_seconds_fields() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/stats"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "error": { "message": "No stats recorded yet" }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");
    let telemetry = provider.as_hardware_telemetry().expect("telemetry port");

    let missing = telemetry
        .last_inference_stats(CancellationToken::new())
        .await
        .expect("404 /stats should map to Ok(None)");
    assert_eq!(missing, None);

    let server_lemond = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "time_to_first_token": 1.25,
            "tokens_per_second": 33.33,
            "input_tokens": 128,
            "output_tokens": 42
        })))
        .mount(&server_lemond)
        .await;

    let lemond_provider =
        LemonadeProvider::new(make_config(&server_lemond.uri(), "/v1"), None).expect("valid");
    let stats = lemond_provider
        .as_hardware_telemetry()
        .expect("telemetry")
        .last_inference_stats(CancellationToken::new())
        .await
        .expect("stats ok")
        .expect("stats present");
    assert_eq!(stats.prompt_tokens, Some(128));
    assert_eq!(stats.completion_tokens, Some(42));
    assert_eq!(stats.tokens_per_second, Some(33.33));
    assert_eq!(stats.time_to_first_token_ms, Some(1250.0));
}

#[tokio::test]
async fn lemonade_supports_custom_api_prefix_headers_and_live_lemond_system_info_shape() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v1/health"))
        .and(header("authorization", "Bearer test-token"))
        .and(header("x-kestrel-client", "m2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/system-info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "OS Version": "Linux-6.12.0-arch1-1",
            "Processor": "Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz",
            "Physical Memory": "16.0 GB",
            "recipes": {}
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/system-stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "primary_gpu_id": "amd-rx7600",
            "gpus": [
                {
                    "id": "igpu",
                    "gpu_percent": 1.0,
                    "vram_used_bytes": 1000,
                    "vram_total_bytes": 2000
                },
                {
                    "id": "amd-rx7600",
                    "gpu_percent": 77.5,
                    "vram_used_bytes": 3_000_000_000_u64,
                    "vram_total_bytes": 8_589_934_592_u64
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .and(header("authorization", "Bearer test-token"))
        .and(header("x-kestrel-client", "m2"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                ),
        )
        .mount(&server)
        .await;

    let mut cfg = make_config(&server.uri(), "/api/v1");
    cfg.custom_headers
        .insert("X-Kestrel-Client".to_owned(), "m2".to_owned());
    cfg.request_timeout_secs = Some(15);

    let provider =
        LemonadeProvider::new(cfg, Some("test-token".to_owned())).expect("valid custom prefix");

    let health = provider
        .health_check(CancellationToken::new())
        .await
        .expect("custom prefix health");
    assert!(health.healthy);

    let telemetry = provider.as_hardware_telemetry().expect("telemetry");
    let info = telemetry
        .system_info(CancellationToken::new())
        .await
        .expect("live-shaped system-info");
    assert_eq!(info.os.as_deref(), Some("Linux-6.12.0-arch1-1"));
    assert_eq!(
        info.cpu.as_deref(),
        Some("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz")
    );
    assert_eq!(info.total_ram_bytes, Some(16 * 1024 * 1024 * 1024_u64));

    let stats = telemetry
        .system_stats(CancellationToken::new())
        .await
        .expect("gpus array system-stats");
    assert_eq!(stats.gpu_percent, Some(77.5));
    assert_eq!(stats.vram_used_bytes, Some(3_000_000_000));
    assert_eq!(stats.vram_total_bytes, Some(8_589_934_592));

    let mut stream = provider
        .chat_stream(
            ChatRequest {
                model: ModelId::new("test-model"),
                messages: vec![ChatMessage::text(MessageRole::User, "ping")],
                params: SamplingParams::default(),
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("custom prefix chat stream");

    let mut content = String::new();
    let mut finished = false;
    while let Some(item) = stream.next().await {
        match item.expect("stream event") {
            ChatStreamEvent::ContentDelta(chunk) => content.push_str(&chunk),
            ChatStreamEvent::Finished { .. } => finished = true,
            _ => {}
        }
    }
    assert_eq!(content, "ok");
    assert!(finished);
}

#[tokio::test]
async fn lemonade_handles_load_errors_empty_stats_size_variants_and_debug_redaction() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "degraded",
            "model_loaded": "Fallback-Model"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {
                    "id": "Int-GiB-Model",
                    "size": 4,
                    "context_length": -1,
                    "max_context_window": 32768
                },
                {
                    "id": "Large-Byte-Size-Model",
                    "size": 4_000_000_000_u64
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/load"))
        .and(body_json(json!({ "model_name": "Oom-Model" })))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "error": { "message": "failed to allocate VRAM: out of memory" }
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/load"))
        .and(body_json(json!({ "model_name": "Missing-Model" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "error",
            "message": "Model not found: Missing-Model"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;

    let mut cfg = make_config(&server.uri(), "/v1");
    cfg.custom_headers
        .insert("X-Api-Key".to_owned(), "super-secret-header".to_owned());
    let provider =
        LemonadeProvider::new(cfg, Some("super-secret-bearer".to_owned())).expect("valid");

    let debug_text = format!("{provider:?}");
    assert!(!debug_text.contains("super-secret-bearer"));
    assert!(!debug_text.contains("super-secret-header"));

    let health = provider
        .health_check(CancellationToken::new())
        .await
        .expect("degraded status parses cleanly");
    assert!(!health.healthy);
    assert_eq!(health.loaded_models.len(), 1);
    assert_eq!(
        health.loaded_models[0].model_id,
        ModelId::new("Fallback-Model")
    );

    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("size variants should parse");
    assert_eq!(models[0].size_bytes, Some(4 * 1024 * 1024 * 1024_u64));
    assert_eq!(models[0].capabilities.context_length, Some(32768));
    assert_eq!(models[1].size_bytes, Some(4_000_000_000));

    let lifecycle = provider.as_model_lifecycle().expect("lifecycle");
    let oom_err = lifecycle
        .load_model(
            &ModelId::new("Oom-Model"),
            LoadOptions::default(),
            CancellationToken::new(),
        )
        .await
        .expect_err("OOM load should return error");
    assert!(matches!(oom_err, ProviderError::OutOfMemory { .. }));

    let missing_err = lifecycle
        .load_model(
            &ModelId::new("Missing-Model"),
            LoadOptions::default(),
            CancellationToken::new(),
        )
        .await
        .expect_err("status=error not found should map to ModelNotFound");
    assert!(matches!(
        missing_err,
        ProviderError::ModelNotFound { ref model } if model == "Missing-Model"
    ));

    let empty_stats = provider
        .as_hardware_telemetry()
        .expect("telemetry")
        .last_inference_stats(CancellationToken::new())
        .await
        .expect("empty stats JSON succeeds");
    assert_eq!(empty_stats, None);
}

#[tokio::test]
async fn lemonade_chat_stream_forwards_all_sampling_params_prefill_and_timeout() {
    use std::time::Duration;

    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_json(json!({
            "model": "Qwen3-0.6B-GGUF",
            "messages": [
                { "role": "user", "content": "Complete this" },
                { "role": "assistant", "content": "Sure, here is" }
            ],
            "stream": true,
            "stream_options": { "include_usage": true },
            "temperature": 0.25,
            "top_p": 0.9,
            "max_tokens": 128,
            "top_k": 40,
            "min_p": 0.05,
            "repeat_penalty": 1.1,
            "frequency_penalty": 0.2,
            "presence_penalty": 0.1,
            "stop": ["\n\n", "STOP"]
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\" the answer.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                ),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let provider =
        LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).expect("valid provider");

    let mut stream = provider
        .chat_stream(
            ChatRequest {
                model: ModelId::new("Qwen3-0.6B-GGUF"),
                messages: vec![ChatMessage::text(MessageRole::User, "Complete this")],
                params: SamplingParams {
                    temperature: Some(0.25),
                    top_p: Some(0.9),
                    max_tokens: Some(128),
                    top_k: Some(40),
                    min_p: Some(0.05),
                    repeat_penalty: Some(1.1),
                    frequency_penalty: Some(0.2),
                    presence_penalty: Some(0.1),
                    stop: vec!["\n\n".to_owned(), "STOP".to_owned()],
                },
                assistant_prefill: Some("Sure, here is".to_owned()),
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("chat_stream with full sampling params should succeed");

    let mut collected = String::new();
    while let Some(ev) = stream.next().await {
        if let ChatStreamEvent::ContentDelta(chunk) = ev.expect("event ok") {
            collected.push_str(&chunk);
        }
    }
    assert_eq!(collected, " the answer.");

    let timeout_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(1300))
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&timeout_server)
        .await;

    let mut timeout_cfg = make_config(&timeout_server.uri(), "/v1");
    timeout_cfg.request_timeout_secs = Some(1);
    let timeout_provider = LemonadeProvider::new(timeout_cfg, None).expect("valid");
    let err = timeout_provider
        .chat_stream(
            ChatRequest {
                model: ModelId::new("Qwen3-0.6B-GGUF"),
                messages: vec![ChatMessage::text(MessageRole::User, "Hello")],
                params: SamplingParams::default(),
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
            },
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("delayed server should trigger configured request_timeout_secs");
    assert!(matches!(err, ProviderError::Timeout { .. }));
}

#[tokio::test]
async fn lemonade_infers_tool_calling_for_gemma4_even_without_tools_label() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {
                    "id": "Gemma-4-E4B-it-GGUF",
                    "recipe": "llamacpp",
                    "labels": ["reasoning", "vision"]
                },
                {
                    "id": "Custom-Plain-Model",
                    "recipe": "llamacpp",
                    "labels": []
                }
            ]
        })))
        .mount(&server)
        .await;

    let provider = LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).unwrap();
    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(
        models[0].capabilities.supports_tools,
        CapabilitySupport::Supported,
        "Gemma-4-E4B-it-GGUF must infer tool-calling support even when server omits 'tools' label"
    );
    assert_eq!(
        models[1].capabilities.supports_tools,
        CapabilitySupport::Unknown,
        "unknown custom models must keep conservative Unknown default"
    );
}

#[tokio::test]
async fn lemonade_chat_stream_normalizes_multiple_or_late_system_messages_to_index_zero() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                ),
        )
        .expect(1)
        .mount(&server)
        .await;

    let provider = LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).unwrap();
    let req = ChatRequest {
        model: ModelId::new("user.Jan-v3.5-4B-Q4_K_M"),
        messages: vec![
            ChatMessage::text(MessageRole::System, "Primary system."),
            ChatMessage::text(MessageRole::User, "Hello Qwen3"),
            ChatMessage::text(MessageRole::System, "Late system guidance."),
        ],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };

    let mut stream = provider
        .chat_stream(req, CancellationToken::new())
        .await
        .expect("stream opens");
    while stream.next().await.is_some() {}

    let received = server.received_requests().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&received[0].body).unwrap();
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(
        msgs[0]["content"],
        "Primary system.\n\nLate system guidance."
    );
    assert_eq!(msgs[1]["role"], "user");
    assert_eq!(msgs[1]["content"], "Hello Qwen3");
}

#[tokio::test]
async fn lemonade_requires_explicit_vision_label_to_avoid_missing_mmproj_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "id": "user.LFM3-Omni-2B-Q4_K_M", "recipe": "llamacpp", "downloaded": true, "labels": ["chat", "custom"] },
                { "id": "Qwen3.5-9B-GGUF", "recipe": "llamacpp", "downloaded": true, "labels": ["vision"] },
                { "id": "LFM3-1.7B-GGUF", "recipe": "llamacpp", "downloaded": true, "labels": [] }
            ]
        })))
        .mount(&server)
        .await;

    let provider = LemonadeProvider::new(make_config(&server.uri(), "/v1"), None).unwrap();
    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .expect("list models");
    let find = |id: &str| models.iter().find(|m| m.id.as_str() == id).unwrap();

    // Unlabeled user GGUF models lack verified `mmproj` wiring and must stay `Unknown`.
    assert_eq!(
        find("user.LFM3-Omni-2B-Q4_K_M")
            .capabilities
            .supports_vision,
        CapabilitySupport::Unknown
    );
    // Models carrying Lemonade's explicit `"vision"` label are advertised as `Supported`.
    assert_eq!(
        find("Qwen3.5-9B-GGUF").capabilities.supports_vision,
        CapabilitySupport::Supported
    );
    assert_eq!(
        find("LFM3-1.7B-GGUF").capabilities.supports_vision,
        CapabilitySupport::Unknown
    );
}
