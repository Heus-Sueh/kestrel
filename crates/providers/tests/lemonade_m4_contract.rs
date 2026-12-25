use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use kestrel_core::domain::{
    BackendId, DownloadAction, ModelId, ModelLoadOptions, ProviderConfig, ProviderId, ProviderKind,
    PullRequest, RecipeId,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::LemonadeProvider;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_provider(server: &MockServer) -> LemonadeProvider {
    let config = ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade (Local)".into(),
        base_url: server.uri(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: Some(5),
        created_at: 1,
        updated_at: 1,
    };
    LemonadeProvider::new(config, None).expect("valid loopback LemonadeProvider")
}

#[tokio::test]
async fn lemonade_pull_parses_named_sse_progress_complete_error_and_cancel() {
    let server = MockServer::start().await;

    // 1. Named SSE progress + complete sequence (matches live lemond 2026.42.1).
    let sse_ok = concat!(
        "event: progress\n",
        "data: {\"id\":\"dl-42\",\"file\":\"qwen3-q4.gguf\",\"bytes_downloaded\":524288000,\"bytes_total\":1048576000,\"percent\":50.0,\"status\":\"downloading\"}\n\n",
        "event: complete\n",
        "data: {\"id\":\"dl-42\",\"status\":\"complete\",\"percent\":100.0}\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .and(body_json(json!({
            "model_name": "Qwen3-4B-GGUF",
            "stream": true
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_ok),
        )
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    assert!(provider.provider_capabilities().supports_catalog);
    let catalog = provider
        .as_model_catalog()
        .expect("LemonadeProvider must expose ModelCatalog");

    let mut stream = catalog
        .pull_model(
            PullRequest::catalog(ModelId::new("Qwen3-4B-GGUF")),
            CancellationToken::new(),
        )
        .await
        .expect("pull stream should open");

    let first = stream
        .next()
        .await
        .expect("progress frame")
        .expect("valid progress");
    assert_eq!(first.download_id.as_deref(), Some("dl-42"));
    assert_eq!(first.file.as_deref(), Some("qwen3-q4.gguf"));
    assert_eq!(first.downloaded_bytes, Some(524_288_000));
    assert_eq!(first.total_bytes, Some(1_048_576_000));
    assert_eq!(first.percent, Some(50.0));
    assert!(!first.done);

    let second = stream
        .next()
        .await
        .expect("complete frame")
        .expect("valid complete");
    assert!(second.done);
    assert_eq!(second.percent, Some(100.0));
    assert!(stream.next().await.is_none());

    // 2. Named SSE `event: error` on HTTP 200 text/event-stream (live lemond 2026.42.1 contract).
    let sse_err = concat!(
        "event: error\n",
        "data: {\"code\":\"unknown_model\",\"error\":\"When registering a new model, the model name must include the user namespace.\"}\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .and(body_json(json!({
            "model_name": "__unknown_model__",
            "stream": true
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_err),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut err_stream = catalog
        .pull_model(
            PullRequest::catalog(ModelId::new("__unknown_model__")),
            CancellationToken::new(),
        )
        .await
        .expect("HTTP 200 SSE opens before yielding event: error");
    let item = err_stream.next().await.expect("must yield error item");
    assert!(
        matches!(
            item,
            Err(ProviderError::ModelNotFound { .. } | ProviderError::ProtocolError { .. })
        ),
        "event: error must map to ProviderError, got {item:?}"
    );

    // 3. Cancellation mid-pull aborts cleanly.
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .and(body_json(json!({
            "model_name": "Slow-Model",
            "stream": true
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        cancel_trigger.cancel();
    });
    let cancelled = catalog
        .pull_model(PullRequest::catalog(ModelId::new("Slow-Model")), cancel)
        .await;
    assert!(
        matches!(cancelled, Err(ProviderError::Cancelled)),
        "cancelled pull must return ProviderError::Cancelled"
    );
}

#[tokio::test]
async fn lemonade_downloads_list_and_control_endpoints() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": "dl-1",
                "model_name": "Qwen3-4B-GGUF",
                "status": "downloading",
                "file": "qwen3.gguf",
                "bytes_downloaded": 1000,
                "bytes_total": 4000,
                "percent": 25.0,
                "paused": false
            }
        ])))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/downloads/control"))
        .and(body_json(json!({"id": "dl-1", "action": "pause"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let catalog = provider.as_model_catalog().expect("ModelCatalog");

    let downloads = catalog
        .list_downloads(CancellationToken::new())
        .await
        .expect("downloads listed");
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].id, "dl-1");
    assert_eq!(
        downloads[0].model_id.as_ref().map(ModelId::as_str),
        Some("Qwen3-4B-GGUF")
    );
    assert_eq!(downloads[0].percent, Some(25.0));

    catalog
        .control_download("dl-1", DownloadAction::Pause, CancellationToken::new())
        .await
        .expect("pause control succeeds");

    // 404 on older servers maps cleanly to ProviderError::Unsupported.
    let old_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/downloads"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "not found"})))
        .mount(&old_server)
        .await;
    let old_provider = make_provider(&old_server);
    assert!(matches!(
        old_provider
            .as_model_catalog()
            .unwrap()
            .list_downloads(CancellationToken::new())
            .await,
        Err(ProviderError::Unsupported { .. })
    ));
}

#[tokio::test]
async fn lemonade_delete_rejects_unconfirmed_and_maps_422_not_found() {
    let server = MockServer::start().await;

    // 1. Unconfirmed delete must NEVER send any HTTP request!
    Mock::given(method("POST"))
        .and(path("/v1/delete"))
        .and(body_json(json!({"model_name": "Protected-Model"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .expect(0)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let catalog = provider.as_model_catalog().expect("ModelCatalog");
    let unconfirmed = catalog
        .delete_model(
            &ModelId::new("Protected-Model"),
            false,
            CancellationToken::new(),
        )
        .await;
    assert!(
        unconfirmed.is_err(),
        "confirm=false must be rejected locally without HTTP call"
    );

    // 2. Confirmed delete sends POST /v1/delete and maps 422 Model not found -> ProviderError::ModelNotFound.
    Mock::given(method("POST"))
        .and(path("/v1/delete"))
        .and(body_json(json!({"model_name": "Missing-Model"})))
        .respond_with(
            ResponseTemplate::new(422)
                .set_body_json(json!({"error": "Model not found: Missing-Model"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let missing = catalog
        .delete_model(
            &ModelId::new("Missing-Model"),
            true,
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(missing, Err(ProviderError::ModelNotFound { .. })),
        "422 Model not found should map to ModelNotFound, got {missing:?}"
    );

    Mock::given(method("POST"))
        .and(path("/v1/delete"))
        .and(body_json(json!({"model_name": "Disposable-Model"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .expect(1)
        .mount(&server)
        .await;
    catalog
        .delete_model(
            &ModelId::new("Disposable-Model"),
            true,
            CancellationToken::new(),
        )
        .await
        .expect("confirmed delete succeeds on 200");
}

#[tokio::test]
async fn lemonade_model_options_percent_encodes_id_and_roundtrips_get_post() {
    let server = MockServer::start().await;
    let encoded_path = "/v1/models/user.org%2Fmodel%3AQ4/options";

    Mock::given(method("GET"))
        .and(path(encoded_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "defaults": {
                "ctx_size": -1,
                "llamacpp_args": "--parallel 1",
                "llamacpp_backend": "vulkan",
                "llamacpp_device": "",
                "merge_args": true
            },
            "effective": {
                "ctx_size": 8192,
                "llamacpp_args": "--parallel 2",
                "llamacpp_backend": "rocm",
                "llamacpp_device": "ROCm0",
                "merge_args": false
            },
            "model_name": "user.org/model:Q4",
            "recipe": "llamacpp",
            "resolved_ctx_size": 8192,
            "saved": {
                "ctx_size": 8192,
                "llamacpp_backend": "rocm"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path(encoded_path))
        .and(body_json(json!({
            "ctx_size": 16384,
            "llamacpp_backend": "rocm-preview",
            "llamacpp_device": "Vulkan0",
            "llamacpp_args": "--flash-attn",
            "merge_args": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    assert!(provider.provider_capabilities().supports_per_model_options);
    let opts = provider
        .as_model_options()
        .expect("LemonadeProvider must expose ModelOptions");
    let model_id = ModelId::new("user.org/model:Q4");

    let loaded = opts
        .get_model_options(&model_id, CancellationToken::new())
        .await
        .expect("GET options succeeds");
    assert_eq!(loaded.recipe, Some(RecipeId::new("llamacpp")));
    assert_eq!(loaded.ctx_size, Some(8192));
    assert_eq!(loaded.resolved_ctx_size, Some(8192));
    assert_eq!(loaded.backend, Some(BackendId::new("rocm")));
    assert_eq!(loaded.device.as_deref(), Some("ROCm0"));
    assert_eq!(loaded.extra_args.as_deref(), Some("--parallel 2"));
    assert_eq!(loaded.merge_args, Some(false));

    opts.save_model_options(
        &model_id,
        ModelLoadOptions {
            ctx_size: Some(16_384),
            backend: Some(BackendId::new("rocm-preview")),
            device: Some("Vulkan0".into()),
            extra_args: Some("--flash-attn".into()),
            merge_args: Some(true),
        },
        CancellationToken::new(),
    )
    .await
    .expect("POST options succeeds");
}

#[tokio::test]
async fn lemonade_system_info_extracts_rdna3_gpus_storage_and_open_backends() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/system-info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "OS Version": "Linux-7.2.15-4-omarchy (Omarchy 4.5.0)",
            "Physical Memory": "15.55 GB",
            "Processor": "Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz",
            "devices": {
                "amd_gpu": [{
                    "available": true,
                    "family": "gfx1102",
                    "integrated": false,
                    "name": "AMD Radeon RX 7600 (gfx1102)",
                    "virtual_mem_gb": 7.8,
                    "vram_gb": 8.0
                }],
                "nvidia_gpu": [{
                    "available": false,
                    "error": "No NVIDIA discrete GPU found",
                    "name": ""
                }]
            },
            "model_storage": {
                "free_bytes": 204217896960u64,
                "path": "/home/heus/.cache/huggingface/hub",
                "total_bytes": 509943480320u64,
                "used_bytes": 305725583360u64
            },
            "recipes": {
                "llamacpp": {
                    "backends": {
                        "vulkan": {"state": "installed", "devices": ["amd_gpu", "cpu"], "version": "b11393"},
                        "rocm-preview": {"state": "installable", "devices": ["amd_gpu"], "version": "b11395"}
                    }
                }
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let telemetry = provider.as_hardware_telemetry().expect("HardwareTelemetry");
    let info = telemetry
        .system_info(CancellationToken::new())
        .await
        .expect("system_info succeeds");

    assert_eq!(info.gpus.len(), 1, "only available GPUs should be listed");
    assert_eq!(info.gpus[0].name, "AMD Radeon RX 7600 (gfx1102)");
    assert_eq!(info.gpus[0].vendor, "amd_gpu");
    assert_eq!(info.gpus[0].family.as_deref(), Some("gfx1102"));
    assert_eq!(info.gpus[0].vram_bytes, Some(8_589_934_592));
    assert_eq!(info.gpus[0].integrated, Some(false));

    let storage = info.model_storage.expect("model_storage parsed");
    assert_eq!(storage.path, "/home/heus/.cache/huggingface/hub");
    assert_eq!(storage.free_bytes, 204_217_896_960);
    assert_eq!(storage.total_bytes, 509_943_480_320);

    let llamacpp = info
        .recipes
        .iter()
        .find(|r| r.recipe.as_str() == "llamacpp")
        .expect("llamacpp recipe");
    assert!(
        llamacpp
            .backends
            .iter()
            .any(|b| b.backend.as_str() == "rocm-preview" && b.state == "installable"),
        "unknown server-advertised backend must be preserved verbatim"
    );
}

#[tokio::test]
async fn lemonade_pull_truncated_eof_errors_options_clears_null_and_gpu_omitted_available_survives()
{
    let server = MockServer::start().await;

    // 1. Truncated SSE /v1/pull (EOF after progress without event: complete / done: true) MUST return ProtocolError.
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("event: progress\ndata: {\"id\":\"dl-trunc\",\"percent\":20}\n\n"),
        )
        .expect(1)
        .mount(&server)
        .await;

    // 2. Model ID with space is percent-encoded, and None fields serialize as explicit null to clear saved options.
    Mock::given(method("POST"))
        .and(path("/v1/models/my%20model%2FQ4/options"))
        .and(body_json(json!({
            "ctx_size": null,
            "llamacpp_backend": null,
            "llamacpp_device": null,
            "llamacpp_args": null,
            "merge_args": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
        .expect(1)
        .mount(&server)
        .await;

    // 3. /v1/system-info GPU with omitted `available` field survives; `available: false` or non-empty `error` is skipped.
    Mock::given(method("GET"))
        .and(path("/v1/system-info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "devices": {
                "amd_gpu": [
                    { "name": "AMD RX 7600 (omitted available)", "vram_gb": 8.0 },
                    { "name": "Broken GPU", "error": "driver missing" }
                ],
                "nvidia_gpu": [
                    { "available": false, "name": "Disabled NVIDIA" }
                ]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let catalog = provider.as_model_catalog().unwrap();
    let mut stream = catalog
        .pull_model(
            PullRequest::catalog(ModelId::new("Truncated-Model")),
            CancellationToken::new(),
        )
        .await
        .expect("pull stream opens");
    let first = stream
        .next()
        .await
        .expect("first frame")
        .expect("progress ok");
    assert_eq!(first.percent, Some(20.0));
    let second = stream
        .next()
        .await
        .expect("EOF without complete must yield an explicit error");
    assert!(
        matches!(second, Err(ProviderError::ProtocolError { .. })),
        "expected ProtocolError on truncated pull SSE EOF, got {second:?}"
    );
    assert!(stream.next().await.is_none());

    let opts = provider.as_model_options().unwrap();
    opts.save_model_options(
        &ModelId::new("my model/Q4"),
        ModelLoadOptions {
            ctx_size: None,
            backend: None,
            device: None,
            extra_args: None,
            merge_args: Some(true),
        },
        CancellationToken::new(),
    )
    .await
    .expect("clearing options via null fields succeeds");

    let info = provider
        .as_hardware_telemetry()
        .unwrap()
        .system_info(CancellationToken::new())
        .await
        .expect("system_info succeeds");
    assert_eq!(info.gpus.len(), 1);
    assert_eq!(info.gpus[0].name, "AMD RX 7600 (omitted available)");
}

#[tokio::test]
async fn lemonade_pull_omits_recipe_for_builtin_catalog_models_and_keeps_it_for_user_models() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .and(body_json(json!({
            "model_name": "jina-reranker-v1-tiny-en-GGUF",
            "stream": true
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("event: complete\ndata: {\"percent\":100}\n\n"),
        )
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .and(body_json(json!({
            "model_name": "user.Custom-Reranker-GGUF",
            "stream": true,
            "checkpoint": "org/repo:Q4_K_M",
            "recipe": "llamacpp"
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("event: complete\ndata: {\"percent\":100}\n\n"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let catalog = provider.as_model_catalog().unwrap();

    let mut s1 = catalog
        .pull_model(
            PullRequest {
                model_id: ModelId::new("jina-reranker-v1-tiny-en-GGUF"),
                checkpoint: None,
                recipe: Some(RecipeId::new("llamacpp")),
                mmproj: None,
                labels: Vec::new(),
                source: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("builtin catalog pull succeeds");
    assert!(s1.next().await.unwrap().unwrap().done);

    let mut s2 = catalog
        .pull_model(
            PullRequest {
                model_id: ModelId::new("user.Custom-Reranker-GGUF"),
                checkpoint: Some("org/repo:Q4_K_M".into()),
                recipe: Some(RecipeId::new("llamacpp")),
                mmproj: None,
                labels: Vec::new(),
                source: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("custom user.* pull succeeds");
    assert!(s2.next().await.unwrap().unwrap().done);
}

#[tokio::test]
async fn lemonade_inspect_pull_variants_supports_bf16_mmproj_and_surfaces_arch_incompatibility() {
    use wiremock::matchers::query_param;

    let server = MockServer::start().await;

    // 1. Live `GET /v1/pull/variants` response for a BF16-only GGUF repo with optional mmproj.
    Mock::given(method("GET"))
        .and(path("/v1/pull/variants"))
        .and(query_param(
            "checkpoint",
            "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "checkpoint": "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF",
            "source": "huggingface",
            "recipe": "llamacpp",
            "repo_kind": "gguf",
            "suggested_name": "NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF",
            "suggested_labels": ["chat"],
            "mmproj_files": [],
            "draft_files": [],
            "variants": [
                {
                    "name": "BF16",
                    "primary_file": "NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16.gguf",
                    "files": ["NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16.gguf"],
                    "sharded": false,
                    "size_bytes": 8243634912_u64
                }
            ]
        })))
        .expect(1)
        .mount(&server)
        .await;

    // 2. Custom pull forwarding `mmproj`, `labels`, and `source` on `POST /v1/pull`.
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .and(body_json(json!({
            "model_name": "user.NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16",
            "stream": true,
            "checkpoint": "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF:BF16",
            "recipe": "llamacpp",
            "mmproj": "mmproj-f16.gguf",
            "labels": ["chat", "vision"],
            "source": "huggingface"
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("event: complete\ndata: {\"percent\":100}\n\n"),
        )
        .expect(1)
        .mount(&server)
        .await;

    // 3. Unsupported GGUF architecture error returned by `GET /v1/pull/variants`.
    Mock::given(method("GET"))
        .and(path("/v1/pull/variants"))
        .and(query_param("checkpoint", "org/unsupported-arch-gguf"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "GGUF architecture 'dory2' is not supported by Lemonade's shipped llama.cpp backends"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = make_provider(&server);
    let catalog = provider.as_model_catalog().unwrap();

    let info = catalog
        .inspect_pull_variants(
            "nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF",
            None,
            CancellationToken::new(),
        )
        .await
        .expect("inspect_pull_variants parses BF16 variant");
    assert_eq!(info.recipe, "llamacpp");
    assert_eq!(info.variants.len(), 1);
    assert_eq!(info.variants[0].name, "BF16");
    assert_eq!(info.variants[0].size_bytes, 8_243_634_912);

    let mut pull_stream = catalog
        .pull_model(
            PullRequest {
                model_id: ModelId::new("user.NVIDIA-Nemotron-Labs-Dory2.0-4B-BF16"),
                checkpoint: Some("nvidia/NVIDIA-Nemotron-Labs-Dory2.0-4B-GGUF:BF16".into()),
                recipe: Some(RecipeId::new("llamacpp")),
                mmproj: Some("mmproj-f16.gguf".into()),
                labels: vec!["chat".into(), "vision".into()],
                source: Some("huggingface".into()),
            },
            CancellationToken::new(),
        )
        .await
        .expect("BF16 custom pull with mmproj/labels succeeds");
    assert!(pull_stream.next().await.unwrap().unwrap().done);

    let err = catalog
        .inspect_pull_variants("org/unsupported-arch-gguf", None, CancellationToken::new())
        .await
        .expect_err("unsupported GGUF arch must return error");
    assert!(
        err.to_string().contains("dory2"),
        "expected server architecture error to be preserved, got: {err}"
    );
}
