use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::context::{
    ContextBudgetConfig, assemble_context, assemble_context_adaptive, chunk_document_text,
};
use kestrel_core::domain::{
    AppSettings, BackgroundJobRecord, BackgroundJobStatus, ChatMessage, ChatRequest,
    ChatStreamEvent, ConversationId, ConversationRecord, ConversationSummary, FinishReason,
    Message, MessageFinalize, MessageId, MessageRole, ModelCapabilities, ModelId, ModelInfo,
    ModelListFilter, ProjectChunkHit, ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord,
    ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus, SearchHit,
    SecretRef, StagedImageInput, StagedImageSource, StoredBlob, ToolDefinition,
    ToolExecutionContext, ToolExecutionResult, ToolSafetyClass, classify_attachment_bytes,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, ProviderFactory};
use kestrel_core::ports::storage::{
    BackgroundJobRepository, BlobStore, ConversationRepository, ProjectRepository,
    ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_core::tools::{NativeToolCallResult, NativeToolProvider};
use tokio_util::sync::CancellationToken;

#[test]
fn context_engine_enforces_dynamic_budget_prunes_tools_deduplicates_rag_and_retrieves_history() {
    let long_tool_output = "X".repeat(2500);
    let mut history = vec![
        ChatMessage::text(MessageRole::System, "Be concise."),
        ChatMessage::text(
            MessageRole::User,
            "Earlier we decided to use quantum_protocol_42 for telemetry framing.",
        ),
        ChatMessage::text(
            MessageRole::Assistant,
            "Acknowledged: quantum_protocol_42 is the selected framing.",
        ),
        ChatMessage {
            role: MessageRole::Tool,
            content: long_tool_output,
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc_old".into()),
        },
    ];
    // Add many unrelated filler turns to exceed the tight budget.
    for i in 0..16 {
        history.push(ChatMessage::text(
            MessageRole::User,
            format!(
                "Unrelated filler turn {i}: discussing mundane logistics and scheduling details for topic {i}."
            ),
        ));
        history.push(ChatMessage::text(
            MessageRole::Assistant,
            format!(
                "Noted filler response {i}: tracking those scheduling details for topic {i} without issue."
            ),
        ));
    }
    history.push(ChatMessage::text(
        MessageRole::User,
        "Remind me which framing we chose for quantum_protocol_42?",
    ));

    let rag_chunks = vec![
        ProjectChunkHit {
            file_id: ProjectFileId::new("f1"),
            filename: "spec.md".into(),
            chunk_index: 0,
            sha256: "sha-spec".into(),
            content: "Spec: quantum_protocol_42 uses 16-byte headers.".into(),
        },
        // Duplicate of the same chunk -> must be deduplicated!
        ProjectChunkHit {
            file_id: ProjectFileId::new("f1"),
            filename: "spec.md".into(),
            chunk_index: 0,
            sha256: "sha-spec".into(),
            content: "Spec: quantum_protocol_42 uses 16-byte headers.".into(),
        },
    ];

    let cfg = ContextBudgetConfig::for_context_length(Some(1024), Some(256));
    let (assembled, report) = assemble_context(
        history,
        &rag_chunks,
        "Remind me which framing we chose for quantum_protocol_42?",
        &cfg,
    );

    assert_eq!(report.injected_rag_chunks, 1);
    assert_eq!(report.deduplicated_chunks, 1);
    assert_eq!(report.pruned_tool_messages, 1);
    assert!(report.compressed_messages > 0);
    assert!(
        report.retrieved_historical_messages >= 1,
        "expected selective history retrieval to pull back quantum_protocol_42 turn"
    );
    assert!(
        assembled
            .iter()
            .any(|m| m.content.contains("quantum_protocol_42") && m.role != MessageRole::System),
        "relevant earlier turn must be preserved"
    );
    // M10.6b Prompt Cache-Aware Context Management keeps messages[0] immutable and places
    // volatile per-turn RAG excerpts in a separate System message for KV-cache prefix reuse.
    assert!(
        assembled.iter().any(|m| {
            m.role == MessageRole::System
                && m.content
                    .contains("<project_context file=\"spec.md\" chunk=\"0\">")
        }),
        "RAG chunk must be injected as a system context message"
    );
}

#[test]
fn context_engine_prunes_oversized_short_history_before_returning_a_prompt() {
    let older = "old conversation detail ".repeat(160);
    let latest = "Please summarize the current plan.".to_owned();
    let messages = vec![
        ChatMessage::text(MessageRole::System, "Follow the user's request."),
        ChatMessage::text(MessageRole::User, older.clone()),
        ChatMessage::text(MessageRole::Assistant, older),
        ChatMessage::text(MessageRole::User, latest.clone()),
    ];
    let config = ContextBudgetConfig::for_context_length(Some(1024), Some(256));
    let (assembled, report) = assemble_context_adaptive(messages, &[], &[], &latest, &config);

    assert!(
        report.estimated_prompt_tokens <= report.budget_tokens,
        "short histories must not bypass the absolute context budget: {} > {}",
        report.estimated_prompt_tokens,
        report.budget_tokens
    );
    assert!(assembled.iter().any(|message| message.content == latest));
    assert!(
        !assembled
            .iter()
            .any(|message| message.content.contains("old conversation detail"))
    );
}

#[test]
fn chunk_document_text_respects_utf8_boundaries_and_overlap() {
    let paragraph = "Análise técnica de sistemas distribuídos com acentuação e emojis 🚀.\n\n";
    let doc = paragraph.repeat(25);
    let chunks = chunk_document_text(&doc, 220, 40);
    assert!(chunks.len() > 3);
    for chunk in &chunks {
        assert!(!chunk.is_empty());
        assert!(chunk.chars().count() <= 220);
    }
}

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct WorkspaceBrowserProbe(Arc<Mutex<Vec<(PathBuf, String, serde_json::Value)>>>);
impl NativeToolProvider for WorkspaceBrowserProbe {
    fn namespace(&self) -> &str {
        "coding"
    }
    fn safety_class(&self, _: &str) -> ToolSafetyClass {
        ToolSafetyClass::ReadOnly
    }
    fn list_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        if ctx.project_root.is_none() {
            return Vec::new();
        }
        ["list_dir", "read_file"]
            .into_iter()
            .map(|name| ToolDefinition {
                server_id: kestrel_core::domain::McpServerId::new("native-coding"),
                server_name: "Coding Agent".into(),
                name: name.into(),
                qualified_name: format!("coding__{name}"),
                description: "Workspace read".into(),
                input_schema: serde_json::json!({"type":"object"}),
            })
            .collect()
    }
    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        call_id: String,
        name: &'a str,
        args: serde_json::Value,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        self.0
            .lock()
            .unwrap()
            .push((ctx.project_root.clone().unwrap(), name.to_owned(), args));
        let content = if name == "list_dir" {
            "src/\nREADME.md".to_owned()
        } else {
            "File: README.md\n# Hello".to_owned()
        };
        Box::pin(async move {
            Ok(NativeToolCallResult {
                result: ToolExecutionResult {
                    tool_call_id: call_id,
                    content,
                    is_error: false,
                },
                staged_edit: None,
            })
        })
    }
}

struct MemSettings(Mutex<AppSettings>);
impl SettingsStore for MemSettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }
    fn save<'a>(&'a self, s: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        *self.0.lock().unwrap() = s.clone();
        Box::pin(async { Ok(()) })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        let d = AppSettings::default();
        *self.0.lock().unwrap() = d.clone();
        Box::pin(async move { Ok(d) })
    }
}

struct MemSecrets;
impl SecretStore for MemSecrets {
    fn resolve<'a>(
        &'a self,
        _: &'a ProviderId,
        _: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _: &'a ProviderId,
        _: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct MemProviders(Mutex<Vec<ProviderConfig>>);
impl ProviderRepository for MemProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let list = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_provider(&self, provider: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        g.retain(|p| p.id != provider.id);
        g.push(provider);
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().retain(|p| &p.id != id);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemConversations {
    convs: Mutex<HashMap<ConversationId, ConversationRecord>>,
    msgs: Mutex<HashMap<ConversationId, Vec<Message>>>,
}

impl ConversationRepository for MemConversations {
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.convs.lock().unwrap().insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }
    fn get_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let c = self.convs.lock().unwrap().get(id).cloned();
        Box::pin(async move { Ok(c) })
    }
    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.convs.lock().unwrap().insert(conv.id.clone(), conv);
        Box::pin(async { Ok(()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.convs.lock().unwrap().remove(id);
        self.msgs.lock().unwrap().remove(id);
        Box::pin(async { Ok(()) })
    }
    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        let out = self
            .convs
            .lock()
            .unwrap()
            .values()
            .map(|c| ConversationSummary {
                id: c.id.clone(),
                title: c.title.clone(),
                project_id: c.project_id.clone(),
                provider_id: c.provider_id.clone(),
                model_id: c.model_id.clone(),
                active_leaf_message_id: c.active_leaf_message_id.clone(),
                archived: c.archived,
                created_at: c.created_at,
                updated_at: c.updated_at,
            })
            .collect();
        Box::pin(async move { Ok(out) })
    }
    fn append_message(&self, msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        if let Some(c) = self.convs.lock().unwrap().get_mut(&msg.conversation_id) {
            c.active_leaf_message_id = Some(msg.id.clone());
        }
        self.msgs
            .lock()
            .unwrap()
            .entry(msg.conversation_id.clone())
            .or_default()
            .push(msg);
        Box::pin(async { Ok(()) })
    }
    fn checkpoint_message<'a>(
        &'a self,
        _: &'a MessageId,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut guard = self.msgs.lock().unwrap();
        for list in guard.values_mut() {
            if let Some(m) = list.iter_mut().find(|m| m.id == update.message_id) {
                m.content = update.content.clone();
                m.status = update.status;
                m.completed_at = Some(update.completed_at);
            }
        }
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("unused".into())) })
    }
    fn list_active_branch<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let list = self
            .msgs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(list) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        id: &'a ConversationId,
        target: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        let all = self
            .msgs
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for m in all {
            let is_target = &m.id == target;
            out.push(m);
            if is_target {
                break;
            }
        }
        Box::pin(async move { Ok(out) })
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _: &'a str,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[derive(Default)]
struct MemProjects {
    projects: Mutex<HashMap<ProjectId, ProjectRecord>>,
    files: Mutex<HashMap<ProjectId, Vec<ProjectFileRecord>>>,
    chunks: Mutex<HashMap<ProjectId, Vec<ProjectChunkHit>>>,
}

impl ProjectRepository for MemProjects {
    fn list_projects(
        &self,
        include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<ProjectRecord>, StorageError>> {
        let out = self
            .projects
            .lock()
            .unwrap()
            .values()
            .filter(|p| include_archived || !p.archived)
            .cloned()
            .collect();
        Box::pin(async move { Ok(out) })
    }
    fn get_project<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Option<ProjectRecord>, StorageError>> {
        let p = self.projects.lock().unwrap().get(project_id).cloned();
        Box::pin(async move { Ok(p) })
    }
    fn upsert_project(&self, project: ProjectRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        self.projects
            .lock()
            .unwrap()
            .insert(project.id.clone(), project);
        Box::pin(async { Ok(()) })
    }
    fn delete_project<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.projects.lock().unwrap().remove(project_id);
        self.files.lock().unwrap().remove(project_id);
        self.chunks.lock().unwrap().remove(project_id);
        Box::pin(async { Ok(()) })
    }
    fn list_project_files<'a>(
        &'a self,
        project_id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<ProjectFileRecord>, StorageError>> {
        let out = self
            .files
            .lock()
            .unwrap()
            .get(project_id)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(out) })
    }
    fn add_project_file(
        &self,
        file: ProjectFileRecord,
        chunks: Vec<String>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        let pid = file.project_id.clone();
        for (i, text) in chunks.into_iter().enumerate() {
            self.chunks
                .lock()
                .unwrap()
                .entry(pid.clone())
                .or_default()
                .push(ProjectChunkHit {
                    file_id: file.id.clone(),
                    filename: file.filename.clone(),
                    chunk_index: i as u32,
                    sha256: file.sha256.clone(),
                    content: text,
                });
        }
        self.files
            .lock()
            .unwrap()
            .entry(pid)
            .or_default()
            .push(file);
        Box::pin(async { Ok(()) })
    }
    fn delete_project_file<'a>(
        &'a self,
        project_id: &'a ProjectId,
        file_id: &'a ProjectFileId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        if let Some(list) = self.files.lock().unwrap().get_mut(project_id) {
            list.retain(|f| &f.id != file_id);
        }
        if let Some(list) = self.chunks.lock().unwrap().get_mut(project_id) {
            list.retain(|c| &c.file_id != file_id);
        }
        Box::pin(async { Ok(()) })
    }
    fn search_project_chunks<'a>(
        &'a self,
        project_id: &'a ProjectId,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<ProjectChunkHit>, StorageError>> {
        let q = query.to_lowercase();
        let hits = self
            .chunks
            .lock()
            .unwrap()
            .get(project_id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                q.split_whitespace()
                    .filter(|w| w.len() >= 3)
                    .any(|w| c.content.to_lowercase().contains(w))
            })
            .take(limit)
            .collect();
        Box::pin(async move { Ok(hits) })
    }
}

#[derive(Default)]
struct MemJobs(Mutex<Vec<BackgroundJobRecord>>);
impl BackgroundJobRepository for MemJobs {
    fn list_jobs(
        &self,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<BackgroundJobRecord>, StorageError>> {
        let list = self
            .0
            .lock()
            .unwrap()
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect();
        Box::pin(async move { Ok(list) })
    }
    fn upsert_job(&self, job: BackgroundJobRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        let mut g = self.0.lock().unwrap();
        g.retain(|j| j.id != job.id);
        g.push(job);
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct MemBlobs(Mutex<HashMap<String, Vec<u8>>>);
impl BlobStore for MemBlobs {
    fn store_image_bytes(&self, bytes: Vec<u8>) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        self.store_attachment_bytes("img.png".into(), bytes)
    }
    fn store_attachment_bytes(
        &self,
        filename: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        Box::pin(async move {
            let (_, mime) = classify_attachment_bytes(&filename, &bytes)?;
            let sha = format!("{:064x}", bytes.len() + filename.len() * 17);
            let rel = format!("blobs/{sha}");
            let size_bytes = bytes.len() as u64;
            self.0.lock().unwrap().insert(rel.clone(), bytes);
            Ok(StoredBlob {
                sha256: sha,
                rel_path: rel,
                mime_type: mime.to_owned(),
                size_bytes,
            })
        })
    }
    fn read_blob<'a>(&'a self, rel_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        let found = self.0.lock().unwrap().get(rel_path).cloned();
        Box::pin(async move { found.ok_or_else(|| StorageError::NotFound(rel_path.to_owned())) })
    }
    fn read_file_bounded<'a>(
        &'a self,
        _: &'a Path,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async { Err(StorageError::NotFound("unused".into())) })
    }
}

struct RecordingProvider {
    id: ProviderId,
    models: Vec<ModelInfo>,
    requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl AiProvider for RecordingProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }
    fn display_name(&self) -> &str {
        "Recording"
    }
    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }
    fn health_check(
        &self,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: Some("1.0".into()),
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }
    fn list_models(
        &self,
        _: ModelListFilter,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        let m = self.models.clone();
        Box::pin(async move { Ok(m) })
    }
    fn chat_stream(
        &self,
        req: ChatRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        self.requests.lock().unwrap().push(req);
        let s: ChatEventStream = Box::pin(stream::iter(vec![
            Ok(ChatStreamEvent::ContentDelta("Project reply ok.".into())),
            Ok(ChatStreamEvent::Finished {
                finish_reason: FinishReason::Stop,
            }),
        ]));
        Box::pin(async move { Ok(s) })
    }
}

struct StaticFactory(Arc<dyn AiProvider>);
impl ProviderFactory for StaticFactory {
    fn build(
        &self,
        _: &ProviderConfig,
        _: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::clone(&self.0))
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> ControlEvent
where
    F: FnMut(&ControlEvent) -> bool,
{
    tokio::time::timeout(Duration::from_secs(5), async {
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
async fn m8_core_project_instructions_shared_file_job_rag_and_fork_conversation() {
    let pid = ProviderId::new("local");
    let mid = ModelId::new("gemma-4");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingProvider {
        id: pid.clone(),
        models: vec![ModelInfo {
            id: mid.clone(),
            display_name: "Gemma 4".into(),
            provider_id: pid.clone(),
            recipe: None,
            backend: None,
            size_bytes: None,
            downloaded: true,
            loaded: true,
            capabilities: ModelCapabilities {
                context_length: Some(8192),
                ..Default::default()
            },
            labels: Vec::new(),
        }],
        requests: Arc::clone(&requests),
    });

    let convs = Arc::new(MemConversations::default());
    let projects = Arc::new(MemProjects::default());
    let jobs = Arc::new(MemJobs::default());
    let browser_calls = Arc::new(Mutex::new(Vec::new()));
    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(AppSettings::default()))),
        convs.clone(),
        Arc::new(MemProviders(Mutex::new(vec![ProviderConfig {
            id: pid.clone(),
            kind: ProviderKind::Lemonade,
            display_name: "Local".into(),
            base_url: "http://127.0.0.1:13305".into(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 1,
            updated_at: 1,
        }]))),
        Arc::new(MemSecrets),
    )
    .with_projects(projects.clone())
    .with_jobs(jobs.clone())
    .with_blobs(Arc::new(MemBlobs::default()))
    .with_provider_factory(Arc::new(StaticFactory(provider)))
    .with_native_tool_provider(Arc::new(WorkspaceBrowserProbe(Arc::clone(&browser_calls))));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    // 1. Create project with goal & custom instructions.
    let proj_id = ProjectId::new("proj-apollo");
    handle
        .send_command(AppCommand::UpsertProject(ProjectRecord {
            id: proj_id.clone(),
            name: "Apollo".into(),
            goal: "Ship Rust telemetry cleanly".into(),
            instructions: "Always respond with structured bullet points.".into(),
            root_dir: Some("/tmp/kestrel-apollo-workspace".into()),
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

    handle
        .send_command(AppCommand::BrowseWorkspace {
            project_id: proj_id.clone(),
            relative_path: ".".into(),
        })
        .unwrap();
    assert!(matches!(
        recv_until(&mut handle, |event| matches!(event, ControlEvent::WorkspaceEntriesLoaded { .. })).await,
        ControlEvent::WorkspaceEntriesLoaded { ref project_id, ref relative_path, entries: Ok(ref entries) }
            if project_id == &proj_id && relative_path == "." && entries == &["src/", "README.md"]
    ));
    handle
        .send_command(AppCommand::ReadWorkspaceFile {
            project_id: proj_id.clone(),
            relative_path: "README.md".into(),
        })
        .unwrap();
    assert!(matches!(
        recv_until(&mut handle, |event| matches!(event, ControlEvent::WorkspaceFileLoaded { .. })).await,
        ControlEvent::WorkspaceFileLoaded { ref project_id, ref relative_path, content: Ok(ref content) }
            if project_id == &proj_id && relative_path == "README.md" && content == "# Hello"
    ));
    {
        let calls = browser_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(
            calls
                .iter()
                .all(|(root, _, _)| root == Path::new("/tmp/kestrel-apollo-workspace"))
        );
        assert_eq!(calls[0].1, "list_dir");
        assert_eq!(calls[0].2["path"], ".");
        assert_eq!(calls[1].1, "read_file");
        assert_eq!(calls[1].2["path"], "README.md");
    }

    let missing_project = ProjectId::new("missing-root");
    handle
        .send_command(AppCommand::BrowseWorkspace {
            project_id: missing_project.clone(),
            relative_path: ".".into(),
        })
        .unwrap();
    assert!(matches!(
        recv_until(&mut handle, |event| matches!(event, ControlEvent::WorkspaceEntriesLoaded { .. })).await,
        ControlEvent::WorkspaceEntriesLoaded { ref project_id, entries: Err(_), .. }
            if project_id == &missing_project
    ));
    assert_eq!(browser_calls.lock().unwrap().len(), 2);

    // 2. Add shared file -> triggers background indexing job -> completes!
    handle
        .send_command(AppCommand::AddProjectFile {
            project_id: proj_id.clone(),
            file: StagedImageInput {
                filename: "architecture.md".into(),
                source: StagedImageSource::Bytes(
                    b"# Architecture\nThe orbiter uses beacon_frequency 1420MHz.".to_vec(),
                ),
            },
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::BackgroundJobsUpdated(list)
                if list.iter().any(|j| j.status == BackgroundJobStatus::Completed)
        )
    })
    .await;

    // 3. Create session in project & send prompt -> verifies project instructions + RAG chunk injected.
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
        ControlEvent::ConversationLoaded { conversation, .. } => {
            assert_eq!(conversation.project_id, Some(proj_id.clone()));
            conversation.id
        }
        _ => unreachable!(),
    };

    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: Some(conv_id.clone()),
            provider_id: pid.clone(),
            model_id: mid.clone(),
            content: "What is the orbiter beacon_frequency?".into(),
        })
        .unwrap();
    let completed_msg_id = match recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await
    {
        ControlEvent::GenerationCompleted { message_id, .. } => message_id,
        _ => unreachable!(),
    };

    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let sys = &reqs[0].messages[0];
        assert_eq!(sys.role, MessageRole::System);
        assert!(sys.content.contains("Ship Rust telemetry cleanly"));
        assert!(
            sys.content
                .contains("Always respond with structured bullet points.")
        );
        // M10.6b keeps stable project instructions in messages[0] and volatile per-turn RAG
        // in a separate System message for KV-cache prefix reuse.
        assert!(reqs[0].messages.iter().any(|m| {
            m.role == MessageRole::System && m.content.contains("beacon_frequency 1420MHz")
        }));
    }

    // 4. Fork conversation from assistant message -> creates independent conversation with same project_id.
    handle
        .send_command(AppCommand::ForkConversationFromMessage {
            conversation_id: conv_id.clone(),
            message_id: completed_msg_id,
        })
        .unwrap();
    match recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ConversationLoaded { conversation, .. } if conversation.id != conv_id
        )
    })
    .await
    {
        ControlEvent::ConversationLoaded {
            conversation,
            messages,
        } => {
            assert_eq!(conversation.project_id, Some(proj_id.clone()));
            assert!(conversation.title.ends_with("(Fork)"));
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[1].content, "Project reply ok.");
        }
        _ => unreachable!(),
    }

    // 5. Lazy first-turn send with project_id persists project binding and reloads cleanly.
    handle
        .send_command(AppCommand::SendMessageWithImages {
            conversation_id: None,
            provider_id: pid,
            model_id: mid,
            assistant_id: None,
            project_id: Some(proj_id.clone()),
            content: "First lazy message inside project".into(),
            images: Vec::new(),
        })
        .unwrap();
    let lazy_conv_id = match recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ConversationLoaded { conversation, .. }
                if conversation.id != conv_id
                    && !conversation.title.ends_with("(Fork)")
                    && conversation.project_id.as_ref() == Some(&proj_id)
        )
    })
    .await
    {
        ControlEvent::ConversationLoaded { conversation, .. } => {
            assert_eq!(conversation.project_id, Some(proj_id.clone()));
            assert!(
                conversation.system_prompt.is_empty(),
                "project-bound lazy conversation should defer to dynamic project instructions"
            );
            conversation.id
        }
        _ => unreachable!(),
    };
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::GenerationCompleted { conversation_id, .. }
                if conversation_id == &lazy_conv_id
        )
    })
    .await;
    handle
        .send_command(AppCommand::LoadConversation {
            conversation_id: lazy_conv_id.clone(),
        })
        .unwrap();
    match recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::ConversationLoaded { conversation, .. }
                if conversation.id == lazy_conv_id
        )
    })
    .await
    {
        ControlEvent::ConversationLoaded { conversation, .. } => {
            assert_eq!(conversation.project_id, Some(proj_id));
        }
        _ => unreachable!(),
    }

    handle.send_command(AppCommand::Shutdown).unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ShutdownComplete)).await;
    join.await.unwrap();
}
