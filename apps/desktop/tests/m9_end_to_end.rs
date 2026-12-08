//! M9 End-to-End integration test:
//! Wires `LocalSkillStore`, `SqliteStore` (v4), `AppCore`, and `LemonadeProvider` against
//! deterministic `wiremock`, proving third-party `SKILL.md` + `references/` injection on `@skill`
//! invocation and Context Observability trace recording.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    ConversationId, ModelId, ProjectId, ProjectRecord, ProviderConfig, ProviderId, ProviderKind,
    SkillScope,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ProjectRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies};
use kestrel_providers::LemonadeProvider;
use kestrel_storage::{
    LocalBlobStore, LocalSkillStore, SqliteStore, StrictSecretStore, TomlSettingsStore,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct TestProviderFactory;
impl ProviderFactory for TestProviderFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?))
    }
}

#[tokio::test]
async fn m9_e2e_third_party_skill_and_references_inject_into_outgoing_prompt_and_trace() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "Gemma-4-E4B-it-GGUF" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "Gemma-4-E4B-it-GGUF",
                "recipe": "llamacpp",
                "downloaded": true,
                "context_length": 8192
            }]
        })))
        .mount(&server)
        .await;
    let sse = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices": [{
                "index": 0,
                "delta": { "content": "Audit complete." },
                "finish_reason": "stop"
            }]
        })
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(tmp.path().join("kestrel.db")).unwrap());
    let settings_store = Arc::new(TomlSettingsStore::new(tmp.path().join("settings.toml")));
    let secret_store = Arc::new(StrictSecretStore::new("kestrel-m9-e2e"));
    let skill_store = Arc::new(LocalSkillStore::new(tmp.path().join("skills")));

    let provider_id = ProviderId::new("lemonade-e2e");
    sqlite
        .upsert_provider(ProviderConfig {
            id: provider_id.clone(),
            kind: ProviderKind::Lemonade,
            display_name: "Lemonade E2E".into(),
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: true,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 1,
            updated_at: 1,
        })
        .await
        .unwrap();

    // Create a project with a `.agents/skills/` third-party skill + reference file.
    let project_root = tmp.path().join("repo-alpha");
    let third_party = project_root.join(".agents/skills/sec-audit");
    fs::create_dir_all(third_party.join("references")).unwrap();
    fs::write(
        third_party.join("SKILL.md"),
        "---\nname: Security Audit\ndescription: Checks security invariants\ntags: [security]\n---\nRULE_MARKER_ALPHA: Never store API keys on disk.\n",
    )
    .unwrap();
    fs::write(
        third_party.join("references/checklist.md"),
        "REF_MARKER_BETA: Verify TLS for remote providers.",
    )
    .unwrap();

    let project_id = ProjectId::new("proj-alpha");
    sqlite
        .upsert_project(ProjectRecord {
            id: project_id.clone(),
            name: "Alpha".into(),
            goal: "Ship secure client".into(),
            instructions: "Be concise.".into(),
            root_dir: Some(project_root.to_string_lossy().into_owned()),
            default_provider_id: Some(provider_id.clone()),
            default_model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
            archived: false,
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
        .with_skill_store(skill_store)
        .with_skills_repo(sqlite.clone())
        .with_blobs(Arc::new(LocalBlobStore::new(tmp.path().join("blobs"))))
        .with_provider_factory(Arc::new(TestProviderFactory));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();

    // Reload skills in project scope and verify discovery.
    handle
        .send_command(AppCommand::ReloadSkills {
            project_id: Some(project_id.clone()),
        })
        .unwrap();
    let discovered = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ControlEvent::SkillsUpdated(list)) = handle.recv_control().await
                && list.iter().any(|s| s.slug == "sec-audit")
            {
                return list;
            }
        }
    })
    .await
    .expect("timed out waiting for SkillsUpdated");
    assert_eq!(discovered[0].scope, SkillScope::Project(project_id.clone()));

    // Create a project-bound conversation and send a prompt invoking `@sec-audit`.
    handle
        .send_command(AppCommand::CreateConversationInProject {
            project_id: Some(project_id.clone()),
            provider_id: Some(provider_id.clone()),
            model_id: Some(ModelId::new("Gemma-4-E4B-it-GGUF")),
        })
        .unwrap();
    let conv_id: ConversationId = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ControlEvent::ConversationLoaded { conversation, .. }) =
                handle.recv_control().await
            {
                return conversation.id;
            }
        }
    })
    .await
    .expect("timed out waiting for ConversationLoaded");

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id),
            provider_id,
            model_id: ModelId::new("Gemma-4-E4B-it-GGUF"),
            content: "Please run @sec-audit on our provider module.".into(),
        })
        .unwrap();

    let mut saw_skill_trace = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match handle.recv_control().await {
                Some(ControlEvent::ContextAssembled { report, .. }) => {
                    if report
                        .trace
                        .iter()
                        .any(|t| t.category == "skill" && t.label.contains("@sec-audit"))
                    {
                        saw_skill_trace = true;
                    }
                }
                Some(ControlEvent::GenerationCompleted { .. }) => break,
                Some(ControlEvent::GenerationFailed { error, .. }) => {
                    panic!("unexpected generation failure: {error}")
                }
                None => panic!("core channel closed"),
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for GenerationCompleted");
    assert!(
        saw_skill_trace,
        "ContextAssembled trace must record injected @sec-audit skill"
    );

    // Inspect actual wire payload sent to mock Lemonade server.
    let reqs = server.received_requests().await.unwrap();
    let chat_req = reqs
        .iter()
        .find(|r| r.method == "POST" && r.url.path() == "/v1/chat/completions")
        .expect("expected POST /v1/chat/completions");
    let body: Value = serde_json::from_slice(&chat_req.body).unwrap();
    let sys_text = body["messages"][0]["content"].as_str().unwrap_or("");
    assert!(
        sys_text.contains("RULE_MARKER_ALPHA"),
        "expected SKILL.md body in system message, got: {sys_text}"
    );
    assert!(
        sys_text.contains("REF_MARKER_BETA"),
        "expected auxiliary reference file in system message, got: {sys_text}"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = join.await;
    sqlite.shutdown().await.unwrap();
}
