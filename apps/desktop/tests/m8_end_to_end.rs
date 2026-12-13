use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    BackgroundJobStatus, ModelId, ModelListFilter, ProjectId, ProjectRecord, ProviderConfig,
    ProviderId, ProviderKind, StagedImageInput, StagedImageSource,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ConversationRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::LemonadeProvider;
use kestrel_storage::{LocalBlobStore, SqliteStore, StrictSecretStore, TomlSettingsStore};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct LemonadeFactory;
impl ProviderFactory for LemonadeFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?))
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> ControlEvent
where
    F: FnMut(&ControlEvent) -> bool,
{
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ev = handle.recv_control().await.expect("open");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("timeout")
}

#[tokio::test]
async fn m8_full_stack_e2e_project_shared_file_rag_fork_and_sqlite_v3_persistence() {
    let dir = tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(dir.path().join("kestrel.db")).unwrap());
    let settings_store = Arc::new(TomlSettingsStore::new(dir.path().join("settings.toml")));
    let secret_store = Arc::new(StrictSecretStore::new("kestrel-m8-e2e"));
    let blobs = Arc::new(LocalBlobStore::new(dir.path().join("blobs")));

    let server = MockServer::start().await;
    let pid = ProviderId::new("lemonade-local");
    let mid = ModelId::new("gemma-4");

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "gemma-4" }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "gemma-4",
                "downloaded": true,
                "labels": [],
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
                .set_body_string(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"The codename is Hyperion.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                ),
        )
        .mount(&server)
        .await;

    sqlite
        .upsert_provider(ProviderConfig {
            id: pid.clone(),
            kind: ProviderKind::Lemonade,
            display_name: "Lemonade E2E".into(),
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 1,
            updated_at: 1,
        })
        .await
        .unwrap();

    let deps = CoreDependencies::new(settings_store, sqlite.clone(), sqlite.clone(), secret_store)
        .with_model_settings(sqlite.clone())
        .with_assistants(sqlite.clone())
        .with_projects(sqlite.clone())
        .with_jobs(sqlite.clone())
        .with_blobs(blobs)
        .with_provider_factory(Arc::new(LemonadeFactory));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: pid.clone(),
            filter: ModelListFilter::AllCatalog,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // 1. Create workspace project & index a shared reference document via BackgroundJob.
    let proj_id = ProjectId::new("proj-hyperion");
    handle
        .send_command(AppCommand::UpsertProject(ProjectRecord {
            id: proj_id.clone(),
            name: "Hyperion".into(),
            goal: "Launch desktop workspace".into(),
            instructions: "Cite project files accurately.".into(),
            root_dir: None,
            default_provider_id: Some(pid.clone()),
            default_model_id: Some(mid.clone()),
            archived: false,
            created_at: 10,
            updated_at: 10,
        }))
        .unwrap();
    recv_until(
        &mut handle,
        |e| matches!(e, ControlEvent::ProjectsUpdated(list) if list.len() == 1),
    )
    .await;

    let doc_path = dir.path().join("brief.md");
    std::fs::write(
        &doc_path,
        "# Brief\nRelease codename is Hyperion and target latency is sub-1ms.",
    )
    .unwrap();

    handle
        .send_command(AppCommand::AddProjectFile {
            project_id: proj_id.clone(),
            file: StagedImageInput {
                filename: "brief.md".into(),
                source: StagedImageSource::FilePath(doc_path),
            },
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::BackgroundJobsUpdated(jobs)
                if jobs.iter().any(|j| j.status == BackgroundJobStatus::Completed)
        )
    })
    .await;

    // 2. Start project session and send query -> wire request receives project instructions + RAG excerpt!
    handle
        .send_command(AppCommand::CreateConversationInProject {
            project_id: Some(proj_id.clone()),
            provider_id: None,
            model_id: None,
        })
        .unwrap();
    let conv_id = match recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ConversationLoaded { .. })
    })
    .await
    {
        ControlEvent::ConversationLoaded { conversation, .. } => conversation.id,
        _ => unreachable!(),
    };

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id.clone()),
            provider_id: pid,
            model_id: mid,
            content: "What is the release codename?".into(),
        })
        .unwrap();
    let msg_id = match recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await
    {
        ControlEvent::GenerationCompleted { message_id, .. } => message_id,
        _ => unreachable!(),
    };

    let wire_reqs = server.received_requests().await.unwrap();
    let chat_req = wire_reqs
        .iter()
        .find(|r| r.url.path() == "/v1/chat/completions")
        .expect("chat completions request");
    let body: Value = serde_json::from_slice(&chat_req.body).unwrap();
    let sys_prompt = body["messages"][0]["content"].as_str().unwrap_or("");
    assert!(sys_prompt.contains("Cite project files accurately."));
    // M10.6b keeps stable project instructions in messages[0] and injects volatile per-turn
    // RAG excerpts in a separate system message so KV-cache prefixes stay warm.
    let rag_msg = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| {
            m["role"].as_str() == Some("system")
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("<project_context file=\"brief.md\" chunk=\"0\">"))
        })
        .expect("RAG system message injected separately from stable prefix");
    assert!(
        rag_msg["content"]
            .as_str()
            .unwrap_or("")
            .contains("Hyperion")
    );

    // 3. Fork conversation -> persisted independently in SQLite v3 with same project_id.
    handle
        .send_command(AppCommand::ForkConversationFromMessage {
            conversation_id: conv_id.clone(),
            message_id: msg_id,
        })
        .unwrap();
    let forked_id = match recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ConversationLoaded { conversation, .. } if conversation.id != conv_id
        )
    })
    .await
    {
        ControlEvent::ConversationLoaded { conversation, .. } => {
            assert_eq!(conversation.project_id, Some(proj_id.clone()));
            conversation.id
        }
        _ => unreachable!(),
    };

    let persisted_convs = sqlite.list_conversations().await.unwrap();
    assert_eq!(persisted_convs.len(), 2);
    assert!(
        persisted_convs
            .iter()
            .all(|c| c.project_id.as_ref() == Some(&proj_id))
    );
    assert_eq!(
        sqlite.list_active_branch(&forked_id).await.unwrap().len(),
        2
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ShutdownComplete)).await;
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();
}
