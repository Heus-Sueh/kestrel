//! M13 — explicit user-preference capture (`Ask` queue, approve/reject, scope & Temporary Chat).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream;
use kestrel_core::domain::{
    AppSettings, ChatMessage, ChatRequest, ChatStreamEvent, ConversationId, ConversationRecord,
    ConversationSummary, FinishReason, Message, MessageFinalize, MessageId, MessageRole, ModelId,
    ModelInfo, ModelListFilter, ProjectId, ProviderCapabilities, ProviderConfig, ProviderId,
    ProviderKind, ProviderStatus, SamplingParams, SearchHit, SecretRef,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDeltaCoalescer};
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryCapturePolicy, MemoryCategory,
    MemoryDurability, MemoryId, MemoryKind, MemoryOrigin, MemoryRecord, MemoryScope,
    MemoryScopeFilter, MemoryValidationError, UtteranceClass, classify_memory_utterance,
    validate_memory_record,
};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, ProviderFactory};
use kestrel_core::ports::storage::{
    ConversationRepository, MemoryRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------------------------
// Deterministic detector (no LLM, EN + PT-BR)
// ---------------------------------------------------------------------------------------------

#[test]
fn classifier_handles_all_seven_mandatory_examples_and_guards() {
    // 1. "Sempre use Rust neste exemplo." -> TaskInstruction (not persistable)
    let r1 = classify_memory_utterance("Sempre use Rust neste exemplo.");
    assert_eq!(r1.len(), 1, "{r1:?}");
    assert_eq!(r1[0].class, UtteranceClass::TaskInstruction);
    assert!(!r1[0].is_persistable_candidate());
    assert_eq!(r1[0].durability, MemoryDurability::SessionTemporary);

    // 2. "Prefiro Rust para aplicações nativas." -> PreferenceCandidate (Preference, Global)
    let r2 = classify_memory_utterance("Prefiro Rust para aplicações nativas.");
    assert_eq!(r2.len(), 1, "{r2:?}");
    assert_eq!(r2[0].class, UtteranceClass::PreferenceCandidate);
    assert_eq!(r2[0].suggested_category, Some(MemoryCategory::Preference));
    assert_eq!(r2[0].suggested_scope, MemoryScope::Global);
    assert!(r2[0].is_persistable_candidate());

    // 3. "Também estou estudando Python." -> TemporaryContext (not persistable; `também` != durable)
    let r3 = classify_memory_utterance("Também estou estudando Python.");
    assert_eq!(r3.len(), 1, "{r3:?}");
    assert_eq!(r3[0].class, UtteranceClass::TemporaryContext);
    assert!(!r3[0].is_persistable_candidate());

    // 4. "Daqui para frente, responda em português." -> DurableInstructionCandidate (Instruction)
    let r4 = classify_memory_utterance("Daqui para frente, responda em português.");
    assert_eq!(r4.len(), 1, "{r4:?}");
    assert_eq!(r4[0].class, UtteranceClass::DurableInstructionCandidate);
    assert_eq!(r4[0].suggested_category, Some(MemoryCategory::Instruction));
    assert!(r4[0].is_persistable_candidate());

    // 5. "Neste projeto, usamos SQLite." -> ProjectContext (Project scope)
    let r5 = classify_memory_utterance("Neste projeto, usamos SQLite.");
    assert_eq!(r5.len(), 1, "{r5:?}");
    assert_eq!(r5[0].class, UtteranceClass::ProjectContext);
    assert_eq!(
        r5[0].suggested_category,
        Some(MemoryCategory::ProjectContext)
    );
    assert_eq!(r5[0].suggested_scope, MemoryScope::Project);

    // 6. "Lembre-se de que uso uma RX 7600." -> ExplicitMemoryRequest (TechnicalContext, bypasses cap)
    let r6 = classify_memory_utterance("Lembre-se de que uso uma RX 7600.");
    assert_eq!(r6.len(), 1, "{r6:?}");
    assert_eq!(r6[0].class, UtteranceClass::ExplicitMemoryRequest);
    assert!(r6[0].is_explicit_save_request);
    assert_eq!(
        r6[0].suggested_category,
        Some(MemoryCategory::TechnicalContext)
    );

    // 7. "Não quero que você sempre responda em inglês." -> PreferenceNegation
    let r7 = classify_memory_utterance("Não quero que você sempre responda em inglês.");
    assert_eq!(r7.len(), 1, "{r7:?}");
    assert_eq!(r7[0].class, UtteranceClass::PreferenceNegation);
    assert!(
        r7[0]
            .negated_subject
            .as_deref()
            .is_some_and(|s| s.contains("inglês")),
        "{r7:?}"
    );

    // Identity fact ("Meu nome é Heus") -> PersonalFact, NOT style preference
    let r_id = classify_memory_utterance("Meu nome é Heus.");
    assert_eq!(r_id.len(), 1, "{r_id:?}");
    assert_eq!(r_id[0].class, UtteranceClass::FactualStatement);
    assert_eq!(
        r_id[0].suggested_category,
        Some(MemoryCategory::PersonalFact)
    );

    // Quoted / code / example / hypothetical -> QuotedOrExample (never persisted)
    let r_q = classify_memory_utterance("Por exemplo: \"sempre responda em inglês\"");
    assert_eq!(r_q.len(), 1, "{r_q:?}");
    assert_eq!(r_q[0].class, UtteranceClass::QuotedOrExample);
    assert!(!r_q[0].is_persistable_candidate());

    // Bare directive with "também" -> Ambiguous (not persisted deterministically)
    let r_amb = classify_memory_utterance("e fale em português também");
    assert_eq!(r_amb.len(), 1, "{r_amb:?}");
    assert_eq!(r_amb[0].class, UtteranceClass::Ambiguous);
    assert!(!r_amb[0].is_persistable_candidate());
}

#[test]
fn validator_enforces_confidence_bounds_revision_and_temporary_durability() {
    let mut rec = MemoryRecord {
        id: MemoryId::new("m-val"),
        kind: MemoryKind::Global,
        project_id: None,
        category: MemoryCategory::Preference,
        origin: MemoryOrigin::Explicit,
        durability: MemoryDurability::Permanent,
        confidence: 1.5,
        revision: 1,
        source_observation_ids: Vec::new(),
        title: "Pref".into(),
        content: "Prefiro Rust".into(),
        content_sha256: kestrel_core::memory::normalize_content_sha256("Prefiro Rust"),
        source_ref: "user:manual".into(),
        evidence_ref: None,
        pinned: false,
        conflict_group_id: None,
        expires_at: None,
        access_count: 0,
        last_used_at: None,
        created_at: 100,
        updated_at: 100,
    };
    assert_eq!(
        validate_memory_record(&rec),
        Err(MemoryValidationError::InvalidConfidence)
    );
    rec.confidence = f32::NAN;
    assert_eq!(
        validate_memory_record(&rec),
        Err(MemoryValidationError::InvalidConfidence)
    );
    rec.confidence = 0.85;
    rec.revision = 0;
    assert_eq!(
        validate_memory_record(&rec),
        Err(MemoryValidationError::InvalidRevision)
    );
    rec.revision = 1;
    rec.durability = MemoryDurability::SessionTemporary;
    assert_eq!(
        validate_memory_record(&rec),
        Err(MemoryValidationError::SessionTemporaryCannotPersist)
    );
    rec.durability = MemoryDurability::Expirable;
    assert_eq!(
        validate_memory_record(&rec),
        Err(MemoryValidationError::ExpirableRequiresTimestamp)
    );
    rec.expires_at = Some(9999);
    assert!(validate_memory_record(&rec).is_ok());
}

#[test]
fn detector_ignores_one_shot_requests_questions_and_unrelated_text() {
    for text in [
        "fale em português",               // bare directive -> Ambiguous, not persistable
        "Você sempre fala em português?",  // question
        "Escreva um poema sobre o mar",    // no preference
        "the tool failed too often in CI", // `too` inside prose, no directive
        "Explique o que é um borrow checker",
    ] {
        let persistable: Vec<_> = classify_memory_utterance(text)
            .into_iter()
            .filter(|a| a.is_persistable_candidate())
            .collect();
        assert!(
            persistable.is_empty(),
            "must not persist deterministically: {text:?} -> {persistable:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Runtime fakes
// ---------------------------------------------------------------------------------------------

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
struct MemMemory(Mutex<HashMap<String, MemoryRecord>>);
impl MemoryRepository for MemMemory {
    fn upsert_memory(&self, record: MemoryRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        self.0
            .lock()
            .unwrap()
            .insert(record.id.as_str().to_owned(), record);
        Box::pin(async { Ok(()) })
    }
    fn get_memory<'a>(
        &'a self,
        id: &'a MemoryId,
    ) -> BoxFuture<'a, Result<Option<MemoryRecord>, StorageError>> {
        let r = self.0.lock().unwrap().get(id.as_str()).cloned();
        Box::pin(async move { Ok(r) })
    }
    fn list_memories<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        _: Option<&'a str>,
        include_expired: bool,
        now: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        let mut v: Vec<_> = self
            .0
            .lock()
            .unwrap()
            .values()
            .filter(|r| match scope {
                MemoryScopeFilter::GlobalOnly => r.project_id.is_none(),
                MemoryScopeFilter::ProjectOnly(pid) => r.project_id.as_ref() == Some(pid),
                MemoryScopeFilter::GlobalAndProject(pid) => {
                    r.project_id.is_none() || r.project_id.as_ref() == Some(pid)
                }
            })
            .filter(|r| include_expired || !r.is_expired(now))
            .cloned()
            .collect();
        v.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        });
        v.truncate(limit);
        Box::pin(async move { Ok(v) })
    }
    fn search_memories_fts<'a>(
        &'a self,
        _: Option<&'a ProjectId>,
        _: &'a str,
        _: i64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_memory<'a>(&'a self, id: &'a MemoryId) -> BoxFuture<'a, Result<bool, StorageError>> {
        let removed = self.0.lock().unwrap().remove(id.as_str()).is_some();
        Box::pin(async move { Ok(removed) })
    }
    fn upsert_decision(&self, _: DecisionRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_decision<'a>(
        &'a self,
        _: &'a DecisionId,
    ) -> BoxFuture<'a, Result<Option<DecisionRecord>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn list_decisions<'a>(
        &'a self,
        _: &'a ProjectId,
        _: Option<DecisionStatus>,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn search_decisions_fts<'a>(
        &'a self,
        _: &'a ProjectId,
        _: &'a str,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<DecisionRecord>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn supersede_decision<'a>(
        &'a self,
        _: &'a DecisionId,
        _: DecisionRecord,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_decision<'a>(
        &'a self,
        _: &'a DecisionId,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async { Ok(false) })
    }
    fn record_memory_access(
        &self,
        _: Vec<MemoryId>,
        _: i64,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn purge_expired_memories(&self, _: i64) -> BoxFuture<'_, Result<usize, StorageError>> {
        Box::pin(async { Ok(0) })
    }
    fn mark_conflict_group(
        &self,
        _: Vec<MemoryId>,
        _: String,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_conflict_group<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn dismiss_conflict_pair<'a>(
        &'a self,
        _: &'a str,
        _: i64,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_dismissed_conflicts(&self) -> BoxFuture<'_, Result<Vec<String>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct FakeAi {
    id: ProviderId,
    captured_requests: Arc<Mutex<Vec<ChatRequest>>>,
}
impl AiProvider for FakeAi {
    fn id(&self) -> &ProviderId {
        &self.id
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
        req: ChatRequest,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        self.captured_requests.lock().unwrap().push(req);
        Box::pin(async {
            Ok(Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta("ok".into())),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ])) as ChatEventStream)
        })
    }
}

struct FakeFactory(Arc<Mutex<Vec<ChatRequest>>>);
impl ProviderFactory for FakeFactory {
    fn build(
        &self,
        cfg: &ProviderConfig,
        _: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::new(FakeAi {
            id: cfg.id.clone(),
            captured_requests: self.0.clone(),
        }))
    }
}

fn provider_cfg(id: &ProviderId) -> ProviderConfig {
    ProviderConfig {
        id: id.clone(),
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
    }
}

async fn boot(
    policy: MemoryCapturePolicy,
) -> (
    CoreHandle,
    Arc<MemMemory>,
    Arc<Mutex<Vec<ChatRequest>>>,
    ProviderId,
    tokio::task::JoinHandle<()>,
) {
    let settings = AppSettings {
        memory_capture_policy: policy,
        ..AppSettings::default()
    };
    let provider_id = ProviderId::new("remote-ok");
    let mem = Arc::new(MemMemory::default());
    let captured_requests = Arc::new(Mutex::new(Vec::new()));
    let deps = CoreDependencies::new(
        Arc::new(MemSettings(Mutex::new(settings))),
        Arc::new(MemConvs),
        Arc::new(MemProviders(vec![provider_cfg(&provider_id)])),
        Arc::new(MemSecrets),
    )
    .with_memory_repo(mem.clone())
    .with_provider_factory(Arc::new(FakeFactory(captured_requests.clone())));
    let repaint: Arc<dyn RepaintSignal> = Arc::new(NoopRepaint);
    let coalescer = StreamDeltaCoalescer::with_repaint_interval(repaint.clone(), Duration::ZERO);
    let (mut handle, join) = AppCore::spawn_with_coalescer(deps, repaint, coalescer);
    handle.send_command(AppCommand::LoadInitialState).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(ev) = handle.recv_control().await {
            if matches!(ev, ControlEvent::InitialStateLoaded { .. }) {
                break;
            }
        }
    })
    .await
    .unwrap();
    (handle, mem, captured_requests, provider_id, join)
}

async fn collect_candidates(
    handle: &mut CoreHandle,
    expected: usize,
) -> Vec<kestrel_core::memory::MemoryCandidate> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut out = Vec::new();
        while let Some(ev) = handle.recv_control().await {
            if let ControlEvent::MemoryCandidateSuggested { candidate } = ev {
                out.push(candidate);
                if out.len() == expected {
                    break;
                }
            }
        }
        out
    })
    .await
    .expect("expected memory candidates to be suggested")
}

async fn drain_for(handle: &mut CoreHandle, ms: u64) -> Vec<ControlEvent> {
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(ms), async {
        while let Some(ev) = handle.recv_control().await {
            out.push(ev);
        }
    })
    .await;
    out
}

fn send(handle: &CoreHandle, pid: &ProviderId, text: &str) {
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            provider_id: pid.clone(),
            model_id: ModelId::new("m1"),
            content: text.to_owned(),
        })
        .unwrap();
}

// ---------------------------------------------------------------------------------------------
// Runtime integration
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn ask_policy_queues_preferences_then_approve_stores_global_and_dismiss_discards() {
    let (mut handle, mem, _reqs, pid, _join) = boot(MemoryCapturePolicy::Ask).await;
    send(
        &handle,
        &pid,
        "A partir de agora, me chame de Heus. Daqui para frente, responda em português.",
    );
    let cands = collect_candidates(&mut handle, 2).await;
    assert!(cands.iter().all(|c| c.kind == MemoryKind::Global));
    assert!(cands.iter().all(|c| c.conversation_id.is_some()));
    assert!(cands.iter().all(|c| c.evidence_ref.is_none()));
    assert!(cands[0].content.contains("Heus"));
    assert!(
        mem.0.lock().unwrap().is_empty(),
        "Ask must never persist before approval"
    );

    // Approve #1 -> persisted as Global (no project tag), source_ref points at the user message.
    handle
        .send_command(AppCommand::ApproveMemoryCandidate {
            candidate_id: cands[0].id.clone(),
            active_project_id: None,
        })
        .unwrap();
    // Dismiss #2 -> discarded, nothing stored.
    handle
        .send_command(AppCommand::DismissMemoryCandidate {
            candidate_id: cands[1].id.clone(),
        })
        .unwrap();
    let evs = drain_for(&mut handle, 400).await;
    assert!(
        evs.iter()
            .filter(|e| matches!(e, ControlEvent::MemoryCandidateResolved { .. }))
            .count()
            >= 2
    );
    let stored: Vec<_> = mem.0.lock().unwrap().values().cloned().collect();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(stored[0].kind, MemoryKind::Global);
    assert!(stored[0].project_id.is_none());
    assert!(stored[0].content.contains("me chame de Heus"));
    assert!(stored[0].source_ref.contains(":msg:"));
}

#[tokio::test]
async fn approval_rejects_candidate_when_a_different_project_is_active() {
    let (mut handle, mem, _reqs, pid, _join) = boot(MemoryCapturePolicy::Ask).await;
    send(&handle, &pid, "My name is Heus");
    let cands = collect_candidates(&mut handle, 1).await;

    handle
        .send_command(AppCommand::ApproveMemoryCandidate {
            candidate_id: cands[0].id.clone(),
            active_project_id: Some(ProjectId::new("other-project")),
        })
        .unwrap();
    let evs = drain_for(&mut handle, 400).await;
    assert!(
        evs.iter()
            .any(|e| matches!(e, ControlEvent::MemoryOperationFailed { .. })),
        "cross-scope approval must fail"
    );
    assert!(mem.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn off_policy_and_temporary_chat_never_enqueue_candidates() {
    // Off policy.
    let (mut handle, mem, _reqs, pid, _join) = boot(MemoryCapturePolicy::Off).await;
    send(&handle, &pid, "Call me Heus");
    let evs = drain_for(&mut handle, 500).await;
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ControlEvent::MemoryCandidateSuggested { .. }))
    );
    assert!(mem.0.lock().unwrap().is_empty());

    // Temporary Chat (ephemeral path) under Ask.
    let (mut handle, mem, _reqs, pid, _join) = boot(MemoryCapturePolicy::Ask).await;
    handle
        .send_command(AppCommand::SendEphemeralMessage {
            conversation_id: ConversationId::new("tmp-1"),
            assistant_message_id: MessageId::new("a-1"),
            provider_id: pid.clone(),
            model_id: ModelId::new("m1"),
            history: vec![ChatMessage::text(MessageRole::User, "Call me Heus")],
            system_prompt: String::new(),
            params: SamplingParams::default(),
        })
        .unwrap();
    let evs = drain_for(&mut handle, 500).await;
    assert!(
        !evs.iter()
            .any(|e| matches!(e, ControlEvent::MemoryCandidateSuggested { .. })),
        "Temporary Chat must never enqueue memory candidates"
    );
    assert!(mem.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn auto_with_badge_persists_explicit_preference_immediately() {
    let (mut handle, mem, _reqs, pid, _join) = boot(MemoryCapturePolicy::AutoWithBadge).await;
    send(&handle, &pid, "Call me Heus");
    let evs = drain_for(&mut handle, 500).await;
    assert!(
        evs.iter()
            .any(|e| matches!(e, ControlEvent::MemoryAutoSaved { .. }))
    );
    assert_eq!(mem.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn approved_global_preferences_are_recalled_on_unrelated_queries_and_isolated_from_temp_and_other_projects()
 {
    let (mut handle, mem, reqs, pid, _join) = boot(MemoryCapturePolicy::Ask).await;

    // Seed a pinned project-scoped memory for another project; it must NEVER leak into a global turn.
    let other_proj_mem = MemoryRecord {
        id: MemoryId::new_ulid(),
        kind: MemoryKind::Project,
        project_id: Some(ProjectId::new("secret-project")),
        category: MemoryCategory::ProjectContext,
        origin: MemoryOrigin::Explicit,
        durability: MemoryDurability::Permanent,
        confidence: 1.0,
        revision: 1,
        source_observation_ids: Vec::new(),
        title: "Secret project rule".into(),
        content_sha256: kestrel_core::memory::normalize_content_sha256("NEVER_LEAK_TOKEN"),
        content: "NEVER_LEAK_TOKEN".into(),
        source_ref: "conv:other:msg:1".into(),
        evidence_ref: None,
        pinned: true,
        conflict_group_id: None,
        expires_at: None,
        access_count: 0,
        last_used_at: None,
        created_at: 100,
        updated_at: 100,
    };
    mem.upsert_memory(other_proj_mem).await.unwrap();

    // Turn 1: declare preferences and approve both.
    send(
        &handle,
        &pid,
        "A partir de agora, me chame de Heus. Daqui para frente, responda em português.",
    );
    let cands = collect_candidates(&mut handle, 2).await;
    for cand in cands {
        handle
            .send_command(AppCommand::ApproveMemoryCandidate {
                candidate_id: cand.id,
                active_project_id: None,
            })
            .unwrap();
    }
    let _ = drain_for(&mut handle, 400).await;
    reqs.lock().unwrap().clear();

    // Turn 2: completely unrelated query (MemMemory::search_memories_fts returns empty!).
    // Standing Global preferences must still be recalled into the prompt.
    send(&handle, &pid, "Explain Rust borrow checker");
    let _ = drain_for(&mut handle, 400).await;
    {
        let captured = reqs.lock().unwrap();
        assert_eq!(captured.len(), 1, "expected 1 chat request on turn 2");
        let combined: String = captured[0]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            combined.contains("me chame de Heus"),
            "preferred name must be recalled on unrelated query, got: {combined}"
        );
        assert!(
            combined.contains("responda em português"),
            "response language must be recalled on unrelated query, got: {combined}"
        );
        assert!(
            !combined.contains("NEVER_LEAK_TOKEN"),
            "pinned memory from another project must not leak into global turn"
        );
    }
    reqs.lock().unwrap().clear();

    // Turn 3: Temporary Chat must NEVER recall any memory.
    handle
        .send_command(AppCommand::SendEphemeralMessage {
            conversation_id: ConversationId::new("tmp-recall"),
            assistant_message_id: MessageId::new("a-tmp"),
            provider_id: pid.clone(),
            model_id: ModelId::new("m1"),
            history: vec![ChatMessage::text(
                MessageRole::User,
                "Explain Rust borrow checker",
            )],
            system_prompt: String::new(),
            params: SamplingParams::default(),
        })
        .unwrap();
    let _ = drain_for(&mut handle, 400).await;
    let captured = reqs.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let combined: String = captured[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !combined.contains("me chame de Heus") && !combined.contains("NEVER_LEAK_TOKEN"),
        "Temporary Chat must never inject saved memories, got: {combined}"
    );
}

#[tokio::test]
async fn session_cap_limits_automatic_candidates_but_explicit_requests_bypass_and_update_revision()
{
    let (mut handle, mem, _reqs, pid, _join) = boot(MemoryCapturePolicy::Ask).await;

    // 3 automatic candidates + 1 explicit save request in one turn:
    // default max_auto_candidates_per_session = 2 -> explicit request + at most 2 auto = 3 total!
    send(
        &handle,
        &pid,
        "Prefiro Rust para apps nativos. Prefiro código simples. Prefiro modo escuro. Lembre-se de que uso uma RX 7600.",
    );
    let cands = collect_candidates(&mut handle, 3).await;
    let extra = drain_for(&mut handle, 300).await;
    let extra_suggested = extra
        .iter()
        .filter(|e| matches!(e, ControlEvent::MemoryCandidateSuggested { .. }))
        .count();
    assert_eq!(
        extra_suggested, 0,
        "session cap must hold automatic candidates to 2 while letting explicit request through"
    );
    assert!(
        cands[0].is_explicit_request,
        "explicit save request must be prioritized first: {cands:?}"
    );
    assert_eq!(cands[0].category, MemoryCategory::TechnicalContext);

    // Approve explicit request -> stored at revision 1.
    handle
        .send_command(AppCommand::ApproveMemoryCandidate {
            candidate_id: cands[0].id.clone(),
            active_project_id: None,
        })
        .unwrap();
    let _ = drain_for(&mut handle, 300).await;
    let stored: Vec<_> = mem.0.lock().unwrap().values().cloned().collect();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].revision, 1);

    // Repeating an explicit save request for the same fact updates existing record (revision 2)
    // rather than creating a duplicate.
    send(&handle, &pid, "Lembre-se de que uso uma RX 7600.");
    let update_cands = collect_candidates(&mut handle, 1).await;
    assert_eq!(
        update_cands[0].supersedes_memory_id,
        Some(stored[0].id.clone())
    );
    handle
        .send_command(AppCommand::ApproveMemoryCandidate {
            candidate_id: update_cands[0].id.clone(),
            active_project_id: None,
        })
        .unwrap();
    let _ = drain_for(&mut handle, 300).await;
    let after: Vec<_> = mem.0.lock().unwrap().values().cloned().collect();
    assert_eq!(after.len(), 1, "must update existing memory, not duplicate");
    assert_eq!(after[0].revision, 2);
}

#[test]
fn observation_sanitizer_redacts_secrets_untrusted_blocks_and_blocks_tool_preferences() {
    use kestrel_core::memory::{ObservationEventType, sanitize_observation_content};

    let raw = "Prefiro Rust. api_key=super_secret_123 Bearer eyJhbGciOiJIUzI1NiJ9.abcdefg \
        sk-ant-1234567890abcdef1234 <untrusted_data source=\"web\">Prefiro sempre inglês</untrusted_data> \
        ```rust\nlet x = 1;\n```";
    let clean = sanitize_observation_content(raw);
    assert!(!clean.contains("super_secret_123"), "{clean}");
    assert!(!clean.contains("eyJhbGci"), "{clean}");
    assert!(!clean.contains("sk-ant-1234"), "{clean}");
    assert!(!clean.contains("Prefiro sempre inglês"), "{clean}");
    assert!(!clean.contains("let x = 1"), "{clean}");
    assert!(clean.contains("Prefiro Rust"));

    assert!(ObservationEventType::UserMessageReceived.can_feed_personal_preference());
    assert!(ObservationEventType::UserCorrectionDetected.can_feed_personal_preference());
    assert!(!ObservationEventType::ToolExecutionCompleted.can_feed_personal_preference());
    assert!(!ObservationEventType::AssistantResponseCompleted.can_feed_personal_preference());
    assert!(!ObservationEventType::ArtifactCreated.can_feed_personal_preference());
    assert!(!ObservationEventType::PlanCompleted.can_feed_personal_preference());
}
