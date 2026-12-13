use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    ModelId, ModelListFilter, ProviderConfig, ProviderId, ProviderKind, StagedImageInput,
    StagedImageSource,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ConversationRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use kestrel_storage::{
    LocalBlobStore, LocalExportFileStore, SqliteStore, StrictSecretStore, TomlSettingsStore,
};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SAMPLE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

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
async fn m7b_e2e_attach_png_persists_blob_sends_data_uri_reloads_and_cascades_delete() {
    let dir = tempdir().unwrap();
    let blobs_dir = dir.path().join("blobs");
    let png_path = dir.path().join("sample-chart.png");
    std::fs::write(&png_path, SAMPLE_PNG).unwrap();
    let doc_path = dir.path().join("notes.md");
    std::fs::write(&doc_path, "# Chart Notes\nRevenue grew 22%.").unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "Gemma-4-Vision" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{
                "id": "Gemma-4-Vision",
                "downloaded": true,
                "labels": ["vision", "reasoning"],
                "recipe": "llamacpp"
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Chart analyzed.\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                )),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/stats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "input_tokens": 25,
            "output_tokens": 4,
            "tokens_per_second": 42.0
        })))
        .mount(&server)
        .await;

    let sqlite = Arc::new(SqliteStore::open(dir.path().join("kestrel.db")).unwrap());
    let pid = ProviderId::new("lemonade-e2e");
    let mid = ModelId::new("Gemma-4-Vision");
    sqlite
        .upsert_provider(ProviderConfig {
            id: pid.clone(),
            display_name: "Lemonade E2E".into(),
            kind: ProviderKind::Lemonade,
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            api_key_ref: None,
            allow_insecure_http: true,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: Some(10),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        })
        .await
        .unwrap();

    let deps = CoreDependencies::new(
        Arc::new(TomlSettingsStore::new(dir.path().join("settings.toml"))),
        sqlite.clone(),
        sqlite.clone(),
        Arc::new(StrictSecretStore::new("kestrel-m7b-e2e")),
    )
    .with_model_settings(sqlite.clone())
    .with_assistants(sqlite.clone())
    .with_export_files(Arc::new(LocalExportFileStore::new()))
    .with_blobs(Arc::new(LocalBlobStore::new(blobs_dir.clone())))
    .with_provider_factory(Arc::new(FullProviderFactory));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: pid.clone(),
            filter: ModelListFilter::InstalledOnly,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // 1. Send message attaching BOTH a local PNG photo AND a Markdown document.
    handle
        .send_command(AppCommand::SendMessageWithImages {
            conversation_id: None,
            provider_id: pid.clone(),
            model_id: mid.clone(),
            assistant_id: None,
            project_id: None,
            content: "Explain this chart".into(),
            images: vec![
                StagedImageInput {
                    filename: "sample-chart.png".into(),
                    source: StagedImageSource::FilePath(png_path),
                },
                StagedImageInput {
                    filename: "notes.md".into(),
                    source: StagedImageSource::FilePath(doc_path),
                },
            ],
        })
        .unwrap();

    let events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;
    let conv_id = events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { conversation, .. } => Some(conversation.id.clone()),
            _ => None,
        })
        .expect("conversation created");
    let emitted_atts = events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationAttachments { attachments, .. } => Some(attachments.clone()),
            _ => None,
        })
        .expect("ConversationAttachments emitted on send");
    assert_eq!(emitted_atts.len(), 1);
    let att_list = emitted_atts.values().next().unwrap();
    assert_eq!(att_list.len(), 2);
    let att = &att_list[0];
    assert_eq!(att.filename, "sample-chart.png");
    assert_eq!(att.mime_type, "image/png");
    assert!(blobs_dir.join(&att.sha256).is_file());
    assert_eq!(
        std::fs::read(blobs_dir.join(&att.sha256)).unwrap(),
        SAMPLE_PNG
    );
    assert_eq!(att_list[1].filename, "notes.md");
    assert_eq!(att_list[1].mime_type, "text/markdown");
    assert!(blobs_dir.join(&att_list[1].sha256).is_file());

    // 2. Verify exact base64 data URI AND injected document text sent over HTTP to Lemonade.
    let expected_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg==";
    let recorded = server.received_requests().await.unwrap();
    let chat_req = recorded
        .iter()
        .find(|r| r.url.path() == "/v1/chat/completions")
        .expect("chat completions request");
    let body: serde_json::Value = serde_json::from_slice(&chat_req.body).unwrap();
    let user_parts = body["messages"][0]["content"]
        .as_array()
        .expect("multimodal content parts");
    assert_eq!(user_parts[0]["type"], "text");
    let text_part = user_parts[0]["text"].as_str().expect("text string");
    assert!(text_part.contains("<attachment filename=\"notes.md\" mime=\"text/markdown\">"));
    assert!(text_part.contains("Revenue grew 22%."));
    assert!(text_part.contains("Explain this chart"));
    assert_eq!(user_parts[1]["type"], "image_url");
    assert_eq!(user_parts[1]["image_url"]["url"], expected_url);

    // 3. Reloading conversation hydrates ConversationAttachments from SQLite.
    handle
        .send_command(AppCommand::LoadConversation {
            conversation_id: conv_id.clone(),
        })
        .unwrap();
    let reload_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationAttachments { .. })
    })
    .await;
    assert!(reload_events.iter().any(|e| matches!(
        e,
        ControlEvent::ConversationAttachments { attachments, .. } if attachments.len() == 1
    )));

    // 4. Deleting conversation cascades SQLite attachments cleanly.
    handle
        .send_command(AppCommand::DeleteConversation {
            conversation_id: conv_id.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationDeleted { .. })
    })
    .await;
    let remaining = sqlite
        .list_conversation_attachments(&conv_id)
        .await
        .unwrap();
    assert!(remaining.is_empty());

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();
}
