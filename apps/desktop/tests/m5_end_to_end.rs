use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    CapabilitySupport, ModelCapabilityOverrides, ModelId, ModelUserSettings, ProviderConfig,
    ProviderId, ProviderKind, SamplingParams,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, ProviderSecretUpdate, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{
    ConversationRepository, ModelSettingsRepository, ProviderRepository,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider, default_lemonade_config};
use kestrel_storage::{SqliteStore, StrictSecretStore, TomlSettingsStore};
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{header, method, path};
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

#[tokio::test]
async fn e2e_m5_openai_compatible_provider_streaming_security_and_zero_disk_secrets() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("kestrel.db");
    let settings_path = dir.path().join("settings.toml");

    let secret_needle = "sk-e2e-never-on-disk-99999";

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header(
            "authorization",
            format!("Bearer {secret_needle}").as_str(),
        ))
        .and(header("x-title", "Kestrel"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                { "id": "gpt-4o-mini", "context_length": 128000 }
            ]
        })))
        .mount(&server)
        .await;

    let sse_reply = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Checking \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello from remote OpenAI-compatible!\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":6,\"total_tokens\":16}}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header(
            "authorization",
            format!("Bearer {secret_needle}").as_str(),
        ))
        .and(header("x-title", "Kestrel"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_reply),
        )
        .mount(&server)
        .await;

    let remote_id = ProviderId::new("openai-e2e");

    // Session 1: Lemonade seeded untouched; block insecure HTTP; save valid remote provider; override model settings; stream chat.
    {
        let sqlite = Arc::new(SqliteStore::open(db_path.clone()).unwrap());
        sqlite
            .upsert_provider(default_lemonade_config())
            .await
            .unwrap();
        let settings_store = Arc::new(TomlSettingsStore::new(settings_path.clone()));
        let secret_store = Arc::new(StrictSecretStore::new("kestrel-m5-e2e-test"));
        let deps =
            CoreDependencies::new(settings_store, sqlite.clone(), sqlite.clone(), secret_store)
                .with_model_settings(sqlite.clone())
                .with_provider_factory(Arc::new(FullProviderFactory));

        let (mut handle, task) = AppCore::spawn(deps, Arc::new(NoopRepaint));

        handle.send_command(AppCommand::LoadInitialState).unwrap();
        recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::InitialStateLoaded { .. })
        })
        .await;

        // 1. Non-loopback plain HTTP with credentials and allow_insecure_http=false MUST be blocked.
        let blocked_cfg = ProviderConfig {
            id: ProviderId::new("blocked-http"),
            kind: ProviderKind::OpenAiCompatible,
            display_name: "Blocked Plain HTTP".into(),
            base_url: "http://remote.invalid:8080".into(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: Some(15),
            created_at: 0,
            updated_at: 0,
        };
        handle
            .send_command(AppCommand::SaveProvider {
                config: blocked_cfg,
                secret_update: ProviderSecretUpdate::SetSessionOnly(secret_needle.to_owned()),
            })
            .unwrap();
        let err_evs = recv_until(&mut handle, |e| matches!(e, ControlEvent::ErrorBanner(_))).await;
        assert!(err_evs.iter().any(|e| matches!(
            e,
            ControlEvent::ErrorBanner(msg) if msg.contains("HTTPS") || msg.contains("insecure")
        )));
        assert!(
            !sqlite
                .list_providers()
                .await
                .unwrap()
                .iter()
                .any(|p| p.id.as_str() == "blocked-http"),
            "blocked insecure provider must not be persisted"
        );

        // 2. Save valid OpenAI-compatible provider with SessionOnly secret, custom header, and manual model.
        let valid_cfg = ProviderConfig {
            id: remote_id.clone(),
            kind: ProviderKind::OpenAiCompatible,
            display_name: "Mock OpenAI".into(),
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::from([("X-Title".to_owned(), "Kestrel".to_owned())]),
            custom_models: vec!["manual-gpt".into()],
            request_timeout_secs: Some(30),
            created_at: 0,
            updated_at: 0,
        };
        handle
            .send_command(AppCommand::SaveProvider {
                config: valid_cfg,
                secret_update: ProviderSecretUpdate::SetSessionOnly(secret_needle.to_owned()),
            })
            .unwrap();
        let listed_evs = recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::ModelsListed { provider_id, .. } if provider_id == &remote_id)
        })
        .await;
        let models = listed_evs
            .iter()
            .find_map(|e| match e {
                ControlEvent::ModelsListed {
                    provider_id,
                    models,
                } if provider_id == &remote_id => Some(models.clone()),
                _ => None,
            })
            .unwrap();
        assert!(models.iter().any(|m| m.id.as_str() == "gpt-4o-mini"));
        assert!(models.iter().any(|m| m.id.as_str() == "manual-gpt"));

        // 3. Configure per-model overrides (context_length_override + extended samplers) in SQLite.
        handle
            .send_command(AppCommand::SaveModelOptions {
                provider_id: remote_id.clone(),
                model_id: ModelId::new("gpt-4o-mini"),
                server_options: None,
                user_settings: ModelUserSettings {
                    provider_id: remote_id.clone(),
                    model_id: ModelId::new("gpt-4o-mini"),
                    context_length_override: Some(64_000),
                    sampling_params: SamplingParams {
                        top_k: Some(40),
                        ..Default::default()
                    },
                    capability_overrides: ModelCapabilityOverrides {
                        supports_extended_samplers: Some(CapabilitySupport::Supported),
                        ..Default::default()
                    },
                    updated_at: 0,
                },
            })
            .unwrap();
        recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::ModelsListed { provider_id, .. } if provider_id == &remote_id)
        })
        .await;

        // 4. Stream chat completion without touching Lemonade at all.
        handle
            .send_command(AppCommand::SendMessage {
                conversation_id: None,
                provider_id: remote_id.clone(),
                model_id: ModelId::new("gpt-4o-mini"),
                content: "Hello remote!".into(),
            })
            .unwrap();
        let chat_evs = recv_until(&mut handle, |e| {
            matches!(e, ControlEvent::GenerationCompleted { .. })
        })
        .await;
        assert!(chat_evs.iter().any(|e| matches!(
            e,
            ControlEvent::MessageUpdated { message, .. }
                if message.content.contains("Hello from remote OpenAI-compatible!")
                    && message.reasoning.as_deref() == Some("Checking ")
        )));

        // Verify wire request included top_k: 40 after extended sampler override.
        let reqs = server.received_requests().await.unwrap();
        let chat_req = reqs
            .iter()
            .find(|r| r.url.path() == "/v1/chat/completions")
            .expect("chat completions request recorded");
        let body: serde_json::Value = serde_json::from_slice(&chat_req.body).unwrap();
        assert_eq!(body.get("top_k").and_then(|v| v.as_u64()), Some(40));

        handle.send_command(AppCommand::Shutdown).unwrap();
        task.await.unwrap();
        sqlite.shutdown().await.unwrap();
    }

    // 5. Raw-bytes zero-disk secret scan across kestrel.db, -wal, and settings.toml!
    for candidate in [
        db_path.clone(),
        dir.path().join("kestrel.db-wal"),
        settings_path.clone(),
    ] {
        if candidate.exists() {
            let raw = std::fs::read(&candidate).unwrap();
            assert!(
                !raw.windows(secret_needle.len())
                    .any(|w| w == secret_needle.as_bytes()),
                "plaintext API key leaked into {}",
                candidate.display()
            );
        }
    }

    // 6. Restart durability: provider config, model_user_settings, and streamed conversation survive; session secret cleared.
    let reopened = SqliteStore::open(db_path).unwrap();
    let providers = reopened.list_providers().await.unwrap();
    assert_eq!(providers.len(), 2);
    let saved_remote = providers
        .iter()
        .find(|p| p.id == remote_id)
        .expect("remote provider persisted");
    assert_eq!(saved_remote.api_key_ref, None);
    assert_eq!(saved_remote.custom_models, vec!["manual-gpt".to_owned()]);
    assert_eq!(
        saved_remote
            .custom_headers
            .get("X-Title")
            .map(String::as_str),
        Some("Kestrel")
    );

    let saved_opts = reopened
        .get_model_settings(&remote_id, &ModelId::new("gpt-4o-mini"))
        .await
        .unwrap()
        .expect("model_user_settings persisted");
    assert_eq!(saved_opts.context_length_override, Some(64_000));
    assert_eq!(saved_opts.sampling_params.top_k, Some(40));

    let convs = reopened.list_conversations().await.unwrap();
    assert_eq!(convs.len(), 1);
    let branch = reopened.list_active_branch(&convs[0].id).await.unwrap();
    assert_eq!(branch.len(), 2);
    assert!(
        branch[1]
            .content
            .contains("Hello from remote OpenAI-compatible!")
    );

    reopened.shutdown().await.unwrap();
}
