use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kestrel_core::domain::{
    BackendId, CapabilitySupport, ModelCapabilityOverrides, ModelId, ModelListFilter,
    ModelLoadOptions, ModelUserSettings, ProviderConfig, ProviderId, ProviderKind, PullRequest,
    SamplingParams,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ModelSettingsRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::LemonadeProvider;
use kestrel_storage::{SqliteStore, StrictSecretStore, TomlSettingsStore};
use tempfile::tempdir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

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
    poll_interval: Option<Duration>,
) -> (Arc<SqliteStore>, CoreHandle, tokio::task::JoinHandle<()>) {
    let sqlite = Arc::new(SqliteStore::open(dir.join("kestrel.db")).unwrap());
    if sqlite.list_providers().await.unwrap().is_empty() {
        sqlite
            .upsert_provider(lemonade_provider_for(provider_url))
            .await
            .unwrap();
    }
    let settings = Arc::new(TomlSettingsStore::new(dir.join("settings.toml")));
    let secrets = Arc::new(StrictSecretStore::new("kestrel-e2e-m4"));
    let mut deps = CoreDependencies::new(settings, sqlite.clone(), sqlite.clone(), secrets)
        .with_model_settings(sqlite.clone())
        .with_provider_factory(Arc::new(TestLemonadeFactory));
    if let Some(interval) = poll_interval {
        deps = deps.with_telemetry_poll_interval(interval);
    }
    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;
    (sqlite, handle, join)
}

async fn shutdown_core(mut handle: CoreHandle, join: tokio::task::JoinHandle<()>) {
    handle.send_command(AppCommand::Shutdown).unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ShutdownComplete)).await;
    join.await.unwrap();
}

struct CountingJsonResponder {
    counter: Arc<AtomicUsize>,
    payload: serde_json::Value,
}

impl Respond for CountingJsonResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.counter.fetch_add(1, Ordering::SeqCst);
        ResponseTemplate::new(200).set_body_json(self.payload.clone())
    }
}

#[tokio::test]
async fn e2e_m4_catalog_pull_cancel_and_confirmed_delete() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param("show_all", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [
                {
                    "id": "Gemma-4-E4B-it-GGUF",
                    "recipe": "llamacpp",
                    "downloaded": true,
                    "size": 5.56,
                    "labels": ["chat", "llamacpp"]
                },
                {
                    "id": "Qwen3-8B-Catalog",
                    "recipe": "llamacpp",
                    "downloaded": false,
                    "size": 4.90,
                    "labels": ["chat", "llamacpp"]
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "Gemma-4-E4B-it-GGUF", "recipe": "llamacpp" }]
        })))
        .mount(&server)
        .await;

    // First pull is delayed so CancelPull interrupts it cleanly.
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .insert_header("content-type", "text/event-stream")
                .set_body_string("event: progress\ndata: {\"percent\": 10}\n\n"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // Second pull completes with named SSE progress + complete frames.
    let sse_pull = concat!(
        "event: progress\n",
        "data: {\"id\":\"dl-42\",\"file\":\"qwen3.gguf\",\"bytes_downloaded\":500000,\"bytes_total\":1000000,\"percent\":50}\n\n",
        "event: complete\n",
        "data: {\"id\":\"dl-42\",\"file\":\"qwen3.gguf\",\"bytes_downloaded\":1000000,\"bytes_total\":1000000,\"percent\":100}\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/pull"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_pull),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/delete"))
        .and(body_json(
            serde_json::json!({ "model_name": "Qwen3-8B-Catalog" }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "deleted",
            "model_name": "Qwen3-8B-Catalog"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let tmp = tempdir().unwrap();
    let (sqlite, mut handle, join) = spawn_e2e_core(tmp.path(), server.uri(), None).await;
    let provider_id = ProviderId::new("lemonade-local");

    // 1. Refresh full catalog (show_all=true).
    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: provider_id.clone(),
            filter: ModelListFilter::AllCatalog,
        })
        .unwrap();
    let events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;
    let listed = events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ModelsListed { models, .. } => Some(models),
            _ => None,
        })
        .unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        listed
            .iter()
            .any(|m| m.id.as_str() == "Qwen3-8B-Catalog" && !m.downloaded)
    );

    // 2. Start pull and cancel cleanly.
    handle
        .send_command(AppCommand::PullModel {
            provider_id: provider_id.clone(),
            request: PullRequest {
                model_id: ModelId::new("Qwen3-8B-Catalog"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    handle
        .send_command(AppCommand::CancelPull {
            provider_id: provider_id.clone(),
            model_id: ModelId::new("Qwen3-8B-Catalog"),
        })
        .unwrap();
    let cancel_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullCancelled { .. })
    })
    .await;
    assert!(cancel_events.iter().any(|e| matches!(
        e,
        ControlEvent::ModelPullCancelled { model_id, .. } if model_id.as_str() == "Qwen3-8B-Catalog"
    )));

    // 3. Complete pull emits progress + completed.
    handle
        .send_command(AppCommand::PullModel {
            provider_id: provider_id.clone(),
            request: PullRequest {
                model_id: ModelId::new("Qwen3-8B-Catalog"),
                checkpoint: None,
                recipe: None,
            },
        })
        .unwrap();
    let pull_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelPullCompleted { .. })
    })
    .await;
    assert!(pull_events.iter().any(|e| matches!(
        e,
        ControlEvent::ModelPullProgress { event, .. }
            if event.download_id.as_deref() == Some("dl-42") && event.percent == Some(50.0)
    )));
    // Drain post-pull ModelsListed refresh.
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // 4. Seed SQLite per-model settings, verify unconfirmed delete is blocked, then confirmed delete cleans SQLite.
    sqlite
        .upsert_model_settings(ModelUserSettings {
            provider_id: provider_id.clone(),
            model_id: ModelId::new("Qwen3-8B-Catalog"),
            context_length_override: Some(16384),
            sampling_params: SamplingParams {
                temperature: Some(0.5),
                ..Default::default()
            },
            capability_overrides: ModelCapabilityOverrides::default(),
            updated_at: 100,
        })
        .await
        .unwrap();
    assert!(
        sqlite
            .get_model_settings(&provider_id, &ModelId::new("Qwen3-8B-Catalog"))
            .await
            .unwrap()
            .is_some()
    );

    handle
        .send_command(AppCommand::DeleteModel {
            provider_id: provider_id.clone(),
            model_id: ModelId::new("Qwen3-8B-Catalog"),
            confirm: false,
        })
        .unwrap();
    let err_events = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
    assert!(!err_events.is_empty());

    handle
        .send_command(AppCommand::DeleteModel {
            provider_id: provider_id.clone(),
            model_id: ModelId::new("Qwen3-8B-Catalog"),
            confirm: true,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ModelDeleted { model_id, .. } if model_id.as_str() == "Qwen3-8B-Catalog"
        )
    })
    .await;
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    assert!(
        sqlite
            .get_model_settings(&provider_id, &ModelId::new("Qwen3-8B-Catalog"))
            .await
            .unwrap()
            .is_none(),
        "confirmed delete must clean up SQLite model_user_settings row"
    );

    shutdown_core(handle, join).await;
}

#[tokio::test]
async fn e2e_m4_model_options_persist_across_restart_and_flag_reload() {
    let server = MockServer::start().await;
    let model_id = ModelId::new("Gemma-4-E4B-it-GGUF");
    let provider_id = ProviderId::new("lemonade-local");

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "Gemma-4-E4B-it-GGUF", "recipe": "llamacpp" }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{
                "id": "Gemma-4-E4B-it-GGUF",
                "recipe": "llamacpp",
                "downloaded": true,
                "size": 5.56,
                "labels": ["chat"]
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/models/Gemma-4-E4B-it-GGUF/options"))
        .and(body_json(serde_json::json!({
            "ctx_size": 16384,
            "llamacpp_backend": "rocm-preview",
            "llamacpp_device": "Vulkan0",
            "llamacpp_args": "--parallel 1",
            "merge_args": true
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok"
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models/Gemma-4-E4B-it-GGUF/options"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model_name": "Gemma-4-E4B-it-GGUF",
            "recipe": "llamacpp",
            "resolved_ctx_size": 16384,
            "defaults": { "ctx_size": 4096, "llamacpp_backend": "vulkan" },
            "saved": {
                "ctx_size": 16384,
                "llamacpp_backend": "rocm-preview",
                "llamacpp_device": "Vulkan0",
                "llamacpp_args": "--parallel 1",
                "merge_args": true
            },
            "effective": {
                "ctx_size": 16384,
                "llamacpp_backend": "rocm-preview",
                "llamacpp_device": "Vulkan0",
                "llamacpp_args": "--parallel 1",
                "merge_args": true
            }
        })))
        .mount(&server)
        .await;

    let tmp = tempdir().unwrap();

    // Session 1: Save options on a currently loaded model -> reload_required == true.
    {
        let (_sqlite, mut handle, join) = spawn_e2e_core(tmp.path(), server.uri(), None).await;
        handle
            .send_command(AppCommand::SaveModelOptions {
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                server_options: Some(ModelLoadOptions {
                    ctx_size: Some(16384),
                    backend: Some(BackendId::new("rocm-preview")),
                    device: Some("Vulkan0".into()),
                    extra_args: Some("--parallel 1".into()),
                    merge_args: Some(true),
                }),
                user_settings: ModelUserSettings {
                    provider_id: provider_id.clone(),
                    model_id: model_id.clone(),
                    context_length_override: Some(16384),
                    sampling_params: SamplingParams {
                        temperature: Some(0.45),
                        top_p: Some(0.85),
                        max_tokens: Some(1024),
                        ..Default::default()
                    },
                    capability_overrides: ModelCapabilityOverrides {
                        supports_reasoning: Some(CapabilitySupport::Supported),
                        ..Default::default()
                    },
                    updated_at: 0,
                },
            })
            .unwrap();

        let saved_events = recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::ModelOptionsSaved { .. })
        })
        .await;
        assert!(saved_events.iter().any(|e| matches!(
            e,
            ControlEvent::ModelOptionsSaved {
                reload_required: true,
                user_settings,
                ..
            } if user_settings.context_length_override == Some(16384)
                && user_settings.sampling_params.temperature == Some(0.45)
        )));

        shutdown_core(handle, join).await;
    }

    // Session 2: Restart AppCore against the same SQLite DB -> LoadModelOptions & RefreshModels hydrate cleanly.
    {
        let (_sqlite, mut handle, join) = spawn_e2e_core(tmp.path(), server.uri(), None).await;
        handle
            .send_command(AppCommand::LoadModelOptions {
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
            })
            .unwrap();
        let loaded_events = recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::ModelOptionsLoaded { .. })
        })
        .await;
        let (server_opts, user_settings) = loaded_events
            .iter()
            .find_map(|e| match e {
                ControlEvent::ModelOptionsLoaded {
                    server_options,
                    user_settings,
                    ..
                } => Some((server_options.clone(), user_settings.clone())),
                _ => None,
            })
            .unwrap();
        let server_opts = server_opts.expect("server options should load from GET /options");
        assert_eq!(server_opts.ctx_size, Some(16384));
        assert_eq!(
            server_opts.backend.as_ref().map(|b| b.as_str()),
            Some("rocm-preview")
        );
        let user_settings = user_settings.expect("SQLite user settings must survive restart");
        assert_eq!(user_settings.context_length_override, Some(16384));
        assert_eq!(user_settings.sampling_params.temperature, Some(0.45));
        assert_eq!(
            user_settings.capability_overrides.supports_reasoning,
            Some(CapabilitySupport::Supported)
        );

        handle
            .send_command(AppCommand::RefreshModels {
                provider_id: provider_id.clone(),
                filter: ModelListFilter::InstalledOnly,
            })
            .unwrap();
        let list_events = recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::ModelsListed { .. })
        })
        .await;
        let models = list_events
            .iter()
            .find_map(|e| match e {
                ControlEvent::ModelsListed { models, .. } => Some(models),
                _ => None,
            })
            .unwrap();
        assert_eq!(models[0].capabilities.context_length, Some(16384));
        assert_eq!(
            models[0].capabilities.supports_reasoning,
            CapabilitySupport::Supported
        );

        shutdown_core(handle, join).await;
    }
}

#[tokio::test]
async fn e2e_m4_hardware_telemetry_polls_only_while_visible_and_stops_on_hide() {
    let server = MockServer::start().await;
    let stats_hits = Arc::new(AtomicUsize::new(0));

    Mock::given(method("GET"))
        .and(path("/v1/system-info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "OS Version": "Linux-7.2.15 (Omarchy 4.5.0)",
            "Processor": "Intel(R) Core(TM) i7-8700K",
            "Physical Memory": "15.56 GB",
            "devices": {
                "amd_gpu": [{
                    "available": true,
                    "family": "gfx1102",
                    "integrated": false,
                    "name": "AMD Radeon RX 7600 (gfx1102)",
                    "virtual_mem_gb": 7.8,
                    "vram_gb": 8.0
                }]
            },
            "model_storage": {
                "path": "/home/heus/.cache/huggingface/hub",
                "free_bytes": 204_217_896_960u64,
                "used_bytes": 305_725_583_360u64,
                "total_bytes": 509_943_480_320u64
            },
            "recipes": {
                "llamacpp": {
                    "backends": {
                        "vulkan": { "state": "installed", "devices": ["amd_gpu", "cpu"] },
                        "rocm-next": { "state": "installable", "devices": ["amd_gpu"] }
                    }
                }
            }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/system-stats"))
        .respond_with(CountingJsonResponder {
            counter: stats_hits.clone(),
            payload: serde_json::json!({
                "cpu_percent": 12.5,
                "gpu_percent": 27.0,
                "memory_gb": 5.9,
                "vram_gb": 4.81
            }),
        })
        .mount(&server)
        .await;

    let tmp = tempdir().unwrap();
    let (_sqlite, mut handle, join) =
        spawn_e2e_core(tmp.path(), server.uri(), Some(Duration::from_millis(60))).await;
    let provider_id = ProviderId::new("lemonade-local");

    // 1. Before entering Hardware tab: zero /v1/system-stats HTTP requests.
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        stats_hits.load(Ordering::SeqCst),
        0,
        "telemetry poller must not poll /v1/system-stats when Hardware tab is hidden"
    );

    // 2. Entering Hardware tab fetches SystemInfo and polls SystemStats periodically.
    handle
        .send_command(AppCommand::SetHardwareTelemetryVisible {
            provider_id: Some(provider_id.clone()),
            visible: true,
        })
        .unwrap();

    let mut saw_info = false;
    let mut stats_events = 0usize;
    for _ in 0..16 {
        let evt = tokio::time::timeout(Duration::from_secs(3), handle.recv_control())
            .await
            .expect("timed out waiting for telemetry events")
            .expect("control channel closed");
        match evt {
            ControlEvent::SystemInfoUpdated { info: Ok(info), .. } => {
                assert_eq!(info.gpus.len(), 1);
                assert_eq!(info.gpus[0].family.as_deref(), Some("gfx1102"));
                assert!(info.model_storage.is_some());
                assert!(info.recipes.iter().any(|r| {
                    r.recipe.as_str() == "llamacpp"
                        && r.backends.iter().any(|b| b.backend.as_str() == "rocm-next")
                }));
                saw_info = true;
            }
            ControlEvent::SystemStatsUpdated {
                stats: Ok(stats), ..
            } => {
                assert_eq!(stats.gpu_percent, Some(27.0));
                assert!(stats.vram_used_bytes.is_some());
                stats_events += 1;
            }
            _ => {}
        }
        if saw_info && stats_events >= 2 {
            break;
        }
    }
    assert!(saw_info, "expected SystemInfoUpdated on entering Hardware");
    assert!(
        stats_events >= 2,
        "expected repeated SystemStatsUpdated ticks while Hardware tab is visible"
    );

    // 3. Leaving Hardware tab immediately stops /v1/system-stats polling.
    handle
        .send_command(AppCommand::SetHardwareTelemetryVisible {
            provider_id: None,
            visible: false,
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let count_after_hide = stats_hits.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(260)).await;
    let count_later = stats_hits.load(Ordering::SeqCst);
    assert_eq!(
        count_after_hide, count_later,
        "expected zero additional /v1/system-stats HTTP requests after hiding Hardware tab"
    );

    shutdown_core(handle, join).await;
}
