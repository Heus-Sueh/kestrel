use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    AssistantId, AssistantProfile, ConversationId, ExportFormat, ModelId, ProviderConfig,
    ProviderId, ProviderKind, SamplingParams, SecretRef,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{
    AssistantRepository, ConversationRepository, ProviderRepository, SecretStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use kestrel_storage::{LocalExportFileStore, SqliteStore, StrictSecretStore, TomlSettingsStore};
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

fn sse_chat_response(text: &str) -> ResponseTemplate {
    let body = format!(
        "data: {{\"id\":\"chatcmpl-m7a\",\"choices\":[{{\"delta\":{{\"content\":{:?}}}}}]}}\n\n\
         data: {{\"id\":\"chatcmpl-m7a\",\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: [DONE]\n\n",
        text
    );
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

#[tokio::test]
async fn e2e_m7a_assistant_precedence_zero_secret_backup_export_and_fresh_db_restore() {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_chat_response(
            "Assistant response containing UniqueBackupRestoreMarker.",
        ))
        .mount(&mock_server)
        .await;

    let dir = tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(dir.path().join("kestrel.db")).unwrap());
    let settings = Arc::new(TomlSettingsStore::new(dir.path().join("settings.toml")));
    let secrets = Arc::new(StrictSecretStore::new("kestrel-m7a-e2e-test"));
    let secret_token = "sk-m7a-ultra-secret-must-never-appear-in-backup";

    let provider_id = ProviderId::new("openai-m7a");
    let model_id = ModelId::new("m7a-model");
    sqlite
        .upsert_provider(ProviderConfig {
            id: provider_id.clone(),
            kind: ProviderKind::OpenAiCompatible,
            display_name: "OpenAI M7a".to_owned(),
            base_url: mock_server.uri(),
            api_prefix: "/v1".to_owned(),
            enabled: true,
            api_key_ref: Some(SecretRef::SessionOnly),
            allow_insecure_http: true,
            custom_headers: BTreeMap::new(),
            custom_models: vec![model_id.as_str().to_owned()],
            request_timeout_secs: Some(30),
            created_at: 1,
            updated_at: 1,
        })
        .await
        .unwrap();
    secrets
        .set_session_secret(&provider_id, secret_token.to_owned())
        .await
        .unwrap();

    let deps = CoreDependencies::new(settings, sqlite.clone(), sqlite.clone(), secrets)
        .with_model_settings(sqlite.clone())
        .with_assistants(sqlite.clone())
        .with_export_files(Arc::new(LocalExportFileStore::new()))
        .with_provider_factory(Arc::new(FullProviderFactory));
    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. Create a reusable assistant profile.
    let assistant = AssistantProfile {
        id: AssistantId::new("asst-m7a-rust"),
        name: "Rust Reviewer".to_owned(),
        description: "Reviews Rust code".to_owned(),
        system_prompt: "You are a strict Rust compiler engineer.".to_owned(),
        default_provider_id: Some(provider_id.clone()),
        default_model_id: Some(model_id.clone()),
        params: SamplingParams {
            temperature: Some(0.25),
            ..SamplingParams::default()
        },
        created_at: 100,
        updated_at: 100,
    };
    handle
        .send_command(AppCommand::UpsertAssistant(assistant.clone()))
        .unwrap();
    recv_until(
        &mut handle,
        |e| matches!(e, ControlEvent::AssistantsUpdated(list) if list.len() == 1),
    )
    .await;

    // 2. Start a conversation bound to the assistant and send a real streaming turn.
    handle
        .send_command(AppCommand::CreateConversationWithAssistant {
            assistant_id: Some(assistant.id.clone()),
            provider_id: None,
            model_id: None,
        })
        .unwrap();
    let created_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationLoaded { .. })
    })
    .await;
    let conv_id: ConversationId = created_events
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConversationLoaded { conversation, .. } => {
                assert_eq!(conversation.assistant_id.as_deref(), Some("asst-m7a-rust"));
                assert_eq!(conversation.model_id.as_ref(), Some(&model_id));
                Some(conversation.id.clone())
            }
            _ => None,
        })
        .expect("ConversationLoaded");

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id.clone()),
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
            content: "Review this Pin<Box<T>> usage.".to_owned(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    // Verify outgoing HTTP request carried the assistant's system prompt and temperature 0.25.
    let reqs = mock_server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(
        body["messages"][0]["content"],
        "You are a strict Rust compiler engineer."
    );
    assert!((body["temperature"].as_f64().unwrap() - 0.25).abs() < 1e-4);

    // 3. Export single conversation Markdown + full zero-secret JSON backup to disk.
    let md_path = dir.path().join("exports").join("chat.md");
    handle
        .send_command(AppCommand::ExportConversation {
            conversation_id: conv_id.clone(),
            format: ExportFormat::Markdown,
            target_path: Some(md_path.clone()),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ConversationExported {
                saved_path: Some(_),
                ..
            }
        )
    })
    .await;
    let md_disk = std::fs::read_to_string(&md_path).unwrap();
    assert!(md_disk.contains("Assistant: Rust Reviewer"));
    assert!(md_disk.contains("UniqueBackupRestoreMarker"));

    let backup_path = dir.path().join("exports").join("backup.json");
    handle
        .send_command(AppCommand::ExportAllBackup {
            target_path: backup_path.clone(),
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::BackupExported {
                assistants_count: 1,
                conversations_count: 1,
                messages_count: 2,
                ..
            }
        )
    })
    .await;

    // Raw backup bytes on disk MUST NEVER contain any API key/secret.
    let raw_backup = std::fs::read_to_string(&backup_path).unwrap();
    assert!(!raw_backup.contains(secret_token));

    // 4. Re-import into the SAME database: colliding IDs are remapped cleanly.
    handle
        .send_command(AppCommand::ImportBackupFromPath {
            path: backup_path.clone(),
        })
        .unwrap();
    let remap_events = recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::BackupImported { .. })
    })
    .await;
    let remap_summary = remap_events
        .iter()
        .find_map(|e| match e {
            ControlEvent::BackupImported { summary } => Some(summary.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(remap_summary.assistants_imported, 1);
    assert_eq!(remap_summary.conversations_imported, 1);
    assert_eq!(remap_summary.messages_imported, 2);
    assert!(remap_summary.remapped_ids >= 4);

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();

    // 5. Restore backup into a brand-new SQLite database and verify full state + FTS5 search.
    let fresh_dir = tempdir().unwrap();
    let fresh_sqlite = Arc::new(SqliteStore::open(fresh_dir.path().join("fresh.db")).unwrap());
    let fresh_settings = Arc::new(TomlSettingsStore::new(
        fresh_dir.path().join("settings.toml"),
    ));
    let fresh_secrets = Arc::new(StrictSecretStore::new("kestrel-m7a-fresh"));
    let fresh_deps = CoreDependencies::new(
        fresh_settings,
        fresh_sqlite.clone(),
        fresh_sqlite.clone(),
        fresh_secrets,
    )
    .with_model_settings(fresh_sqlite.clone())
    .with_assistants(fresh_sqlite.clone())
    .with_export_files(Arc::new(LocalExportFileStore::new()));
    let (mut fresh_handle, fresh_join) = AppCore::spawn(fresh_deps, Arc::new(NoopRepaint));

    fresh_handle
        .send_command(AppCommand::ImportBackupFromPath { path: backup_path })
        .unwrap();
    recv_until(&mut fresh_handle, |e| {
        matches!(
            e,
            ControlEvent::BackupImported { summary }
                if summary.assistants_imported == 1
                    && summary.conversations_imported == 1
                    && summary.messages_imported == 2
                    && summary.remapped_ids == 0
        )
    })
    .await;

    assert_eq!(fresh_sqlite.list_assistants().await.unwrap().len(), 1);
    let restored_hits = fresh_sqlite
        .search_fts("UniqueBackupRestoreMarker", 10)
        .await
        .unwrap();
    assert_eq!(restored_hits.len(), 1);

    fresh_handle.send_command(AppCommand::Shutdown).unwrap();
    fresh_join.await.unwrap();
    fresh_sqlite.shutdown().await.unwrap();
}
