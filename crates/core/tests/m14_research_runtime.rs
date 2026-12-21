use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::domain::{
    AppSettings, ChatRequest, ChatStreamEvent, ConversationId, ConversationRecord,
    ConversationSummary, FinishReason, Message, MessageFinalize, MessageId, ModelId, ModelInfo,
    ModelListFilter, ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind,
    ProviderStatus, SearchHit, SecretRef, ToolApprovalDecision,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDeltaCoalescer};
use kestrel_core::permissions::PermissionAuditEvent;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, ProviderFactory, ResearchPdfExporter, WebSearchProvider,
};
use kestrel_core::ports::storage::{
    ConversationRepository, ExportFileStore, PermissionAuditRepository, ProviderRepository,
    ResearchRepository, SecretStore, SettingsStore,
};
use kestrel_core::research::{
    ResearchBudget, ResearchClaimRecord, ResearchExportFormat, ResearchReport, ResearchSessionId,
    ResearchSessionRecord, ResearchSessionStatus, ResearchSourceId, ResearchSourceRecord,
};
use kestrel_core::runtime::{AppCore, CoreDependencies};
use kestrel_core::slash_commands::{SlashCommand, parse_slash_command};
use kestrel_core::web_tools::{WebFetchResult, WebSearchHit};
use tokio_util::sync::CancellationToken;

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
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
        let s = AppSettings::default();
        *self.0.lock().unwrap() = s.clone();
        Box::pin(async move { Ok(s) })
    }
}

struct MemConvs;
impl ConversationRepository for MemConvs {
    fn create_conversation(
        &self,
        _: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_conversation<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn update_conversation(
        &self,
        _: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_conversations(&self) -> BoxFuture<'_, Result<Vec<ConversationSummary>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn append_message(&self, _: Message) -> BoxFuture<'_, Result<(), StorageError>> {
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
    fn finalize_message(&self, _: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::Database("unused".into())) })
    }
    fn list_active_branch<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn list_all_messages<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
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

struct MemProviders(Vec<ProviderConfig>);
impl ProviderRepository for MemProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        let out = self.0.clone();
        Box::pin(async move { Ok(out) })
    }
    fn upsert_provider(&self, _: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(&'a self, _: &'a ProviderId) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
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

#[derive(Default)]
struct MemAudit(Mutex<Vec<PermissionAuditEvent>>);
impl PermissionAuditRepository for MemAudit {
    fn record_permission_audit(
        &self,
        ev: PermissionAuditEvent,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0.lock().unwrap().push(ev);
        Box::pin(async { Ok(()) })
    }
    fn list_permission_audits<'a>(
        &'a self,
        _: Option<&'a kestrel_core::domain::ProjectId>,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<PermissionAuditEvent>, StorageError>> {
        let out = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(out) })
    }
}

#[derive(Default)]
struct MemResearch(Mutex<HashMap<String, ResearchSessionRecord>>);
impl ResearchRepository for MemResearch {
    fn upsert_session(&self, r: ResearchSessionRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0.lock().unwrap().insert(r.id.as_str().to_owned(), r);
        Box::pin(async { Ok(()) })
    }
    fn get_session<'a>(
        &'a self,
        id: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Option<ResearchSessionRecord>, StorageError>> {
        let out = self.0.lock().unwrap().get(id.as_str()).cloned();
        Box::pin(async move { Ok(out) })
    }
    fn list_sessions<'a>(
        &'a self,
        _: Option<&'a kestrel_core::domain::ProjectId>,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<ResearchSessionRecord>, StorageError>> {
        let out = self.0.lock().unwrap().values().cloned().collect();
        Box::pin(async move { Ok(out) })
    }
    fn delete_session<'a>(
        &'a self,
        _: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }
    fn upsert_source(&self, _: ResearchSourceRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_sources<'a>(
        &'a self,
        _: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchSourceRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn mark_source_claims_extracted<'a>(
        &'a self,
        _: &'a ResearchSourceId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn replace_claims<'a>(
        &'a self,
        _: &'a ResearchSessionId,
        _: Vec<ResearchClaimRecord>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_claims<'a>(
        &'a self,
        _: &'a ResearchSessionId,
    ) -> BoxFuture<'a, Result<Vec<ResearchClaimRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn replace_source_chunks<'a>(
        &'a self,
        _: &'a ResearchSessionId,
        _: &'a ResearchSourceId,
        _: &'a str,
        _: &'a str,
        _: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn search_chunks_fts<'a>(
        &'a self,
        _: &'a ResearchSessionId,
        _: &'a str,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(ResearchSourceId, String, String, String)>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[derive(Default)]
struct MemExports(Mutex<HashMap<PathBuf, Vec<u8>>>);
impl ExportFileStore for MemExports {
    fn write_utf8_atomic<'a>(
        &'a self,
        p: &'a Path,
        c: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0
            .lock()
            .unwrap()
            .insert(p.to_path_buf(), c.as_bytes().to_vec());
        Box::pin(async { Ok(()) })
    }
    fn write_bytes_atomic<'a>(
        &'a self,
        p: &'a Path,
        b: &'a [u8],
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        self.0.lock().unwrap().insert(p.to_path_buf(), b.to_vec());
        Box::pin(async { Ok(()) })
    }
    fn read_utf8_bounded<'a>(
        &'a self,
        _: &'a Path,
        _: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

struct FakePdf;
impl ResearchPdfExporter for FakePdf {
    fn render_pdf<'a>(
        &'a self,
        _: &'a ResearchReport,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async { Ok(b"%PDF-1.4\nfake".to_vec()) })
    }
}

struct FakeWeb;
impl WebSearchProvider for FakeWeb {
    fn search<'a>(
        &'a self,
        _: &'a str,
        _: usize,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<WebSearchHit>, ProviderError>> {
        Box::pin(async {
            Ok(vec![WebSearchHit {
                title: "S1".into(),
                url: "https://example.com/ok".into(),
                snippet: "snip".into(),
                published_at: None,
            }])
        })
    }
    fn fetch_page<'a>(
        &'a self,
        url: &'a str,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<WebFetchResult, ProviderError>> {
        let u = url.to_owned();
        Box::pin(async move {
            Ok(WebFetchResult {
                url: u.clone(),
                final_url: u,
                content_type: "text/html".into(),
                title: Some("OK".into()),
                extracted_text: "Rust is fast.".into(),
                truncated: false,
            })
        })
    }
}

struct FakeAi(ProviderId);
impl AiProvider for FakeAi {
    fn id(&self) -> &ProviderId {
        &self.0
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }
    fn display_name(&self) -> &str {
        "Fake"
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
                version: None,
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
        Box::pin(async { Ok(Vec::new()) })
    }
    fn chat_stream(
        &self,
        _: ChatRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        Box::pin(async {
            Ok(Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta("[]".into())),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ])) as ChatEventStream)
        })
    }
}

struct FakeFactory;
impl ProviderFactory for FakeFactory {
    fn build(
        &self,
        cfg: &ProviderConfig,
        _: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::new(FakeAi(cfg.id.clone())))
    }
}

#[test]
fn slash_research_parses_with_and_without_args() {
    let parsed = parse_slash_command("/research Rust async").expect("parses");
    assert_eq!(parsed.command, SlashCommand::Research);
    assert_eq!(parsed.args, "Rust async");

    let bare = parse_slash_command("/research").expect("parses bare");
    assert_eq!(bare.command, SlashCommand::Research);
    assert_eq!(bare.args, "");
}

#[tokio::test]
async fn start_requires_approval_even_when_web_disabled_and_exports_all_formats() {
    let settings = AppSettings {
        web_search_enabled: false,
        ..AppSettings::default()
    };
    let provider_id = ProviderId::new("remote-ok");
    let provider_cfg = ProviderConfig {
        id: provider_id.clone(),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "Remote".into(),
        base_url: "https://api.example.com".into(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: Default::default(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 0,
        updated_at: 0,
    };
    let audit = Arc::new(MemAudit::default());
    let repo = Arc::new(MemResearch::default());
    let exports = Arc::new(MemExports::default());
    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(settings))),
        Arc::new(MemConvs),
        Arc::new(MemProviders(vec![provider_cfg])),
        Arc::new(MemSecrets),
    )
    .with_permission_audit(audit.clone())
    .with_research_repo(repo.clone())
    .with_web_search_provider(Arc::new(FakeWeb))
    .with_export_files(exports.clone())
    .with_research_pdf_exporter(Arc::new(FakePdf))
    .with_provider_factory(Arc::new(FakeFactory));

    let repaint: Arc<dyn RepaintSignal> = Arc::new(NoopRepaint);
    let coalescer = StreamDeltaCoalescer::with_repaint_interval(repaint.clone(), Duration::ZERO);
    let (mut handle, join) = AppCore::spawn_with_coalescer(deps, repaint, coalescer);

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    // Wait until InitialStateLoaded so provider registry is hydrated.
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = handle.recv_control().await {
            if matches!(ev, ControlEvent::InitialStateLoaded { .. }) {
                break;
            }
        }
    })
    .await
    .unwrap();

    // 1) Start with web_search_enabled == false → MUST still emit approval modal.
    handle
        .send_command(AppCommand::StartDeepResearch {
            conversation_id: None,
            project_id: None,
            provider_id: provider_id.clone(),
            model_id: ModelId::new("m1"),
            topic: "Rust safety".into(),
            budget: ResearchBudget {
                allow_private_and_http: true, // MUST be stripped by runtime
                ..ResearchBudget::default()
            },
        })
        .unwrap();

    let (approval_id, session_id) = tokio::time::timeout(Duration::from_secs(3), async {
        let mut aid = None;
        let mut sid = None;
        while let Some(ev) = handle.recv_control().await {
            match ev {
                ControlEvent::ResearchSessionUpdated(rec) => {
                    assert!(!rec.budget.allow_private_and_http);
                    sid = Some(rec.id);
                }
                ControlEvent::ToolApprovalRequested(req) => {
                    assert_eq!(req.qualified_name, "research__run");
                    aid = Some(req.approval_id);
                    break;
                }
                _ => {}
            }
        }
        (aid.unwrap(), sid.unwrap())
    })
    .await
    .unwrap();

    handle
        .send_command(AppCommand::RespondToolApproval {
            approval_id,
            decision: ToolApprovalDecision::Approve,
        })
        .unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = handle.recv_control().await {
            if let ControlEvent::ResearchSessionUpdated(rec) = ev
                && rec.status == ResearchSessionStatus::Completed
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(audit.0.lock().unwrap().iter().any(|e| e.outcome == "allow"));

    // 2) Resume within approved budget skips modal!
    handle
        .send_command(AppCommand::ResumeDeepResearch {
            session_id: session_id.clone(),
            additional_query: None,
            extra_budget: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = handle.recv_control().await {
            if matches!(ev, ControlEvent::ToolApprovalRequested(_)) {
                panic!("resume without expanding budget must not prompt again");
            }
            if let ControlEvent::ResearchSessionUpdated(rec) = ev
                && rec.status == ResearchSessionStatus::Completed
            {
                break;
            }
        }
    })
    .await
    .unwrap();

    // 3) Export MD, JSON, PDF atomically.
    for (fmt, path) in [
        (ResearchExportFormat::Markdown, "/tmp/r.md"),
        (ResearchExportFormat::Json, "/tmp/r.json"),
        (ResearchExportFormat::Pdf, "/tmp/r.pdf"),
    ] {
        handle
            .send_command(AppCommand::ExportResearchReport {
                session_id: session_id.clone(),
                format: fmt,
                destination_path: PathBuf::from(path),
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = handle.recv_control().await {
                if matches!(ev, ControlEvent::ResearchReportExported { .. }) {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
    assert!(
        exports
            .0
            .lock()
            .unwrap()
            .contains_key(Path::new("/tmp/r.pdf"))
    );
    assert_eq!(
        exports
            .0
            .lock()
            .unwrap()
            .get(Path::new("/tmp/r.pdf"))
            .unwrap(),
        b"%PDF-1.4\nfake"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = join.await;
}
