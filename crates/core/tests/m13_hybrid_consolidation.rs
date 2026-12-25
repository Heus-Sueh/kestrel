//! Task 59317 Phase 3 — Hybrid semantic extraction, deferred consolidation, idempotency,
//! bounded GPU lock deferral, and crash/failure recovery tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures_util::stream;
use kestrel_core::domain::{
    ChatRequest, ChatStreamEvent, ConversationId, FinishReason, ModelId, ModelInfo,
    ModelListFilter, ProjectId, ProviderCapabilities, ProviderId, ProviderKind, ProviderStatus,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryCapturePolicy, MemoryCategory,
    MemoryDurability, MemoryId, MemoryKind, MemoryObservation, MemoryOrigin, MemoryRecord,
    MemoryRuntimeSettings, MemoryScopeFilter, ObservationEventType, ObservationStatus,
    build_sanitized_observation, normalize_content_sha256,
};
use kestrel_core::memory_consolidation::{
    ConsolidationBatchMutation, SemanticConsolidationContext,
    extract_candidates_deterministic_batch, parse_and_validate_semantic_output,
    run_deferred_consolidation_batch,
};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream};
use kestrel_core::ports::storage::MemoryRepository;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct FakeMemoryRepo {
    memories: Mutex<HashMap<String, MemoryRecord>>,
    observations: Mutex<Vec<MemoryObservation>>,
    fail_next_batch: Mutex<bool>,
}

impl MemoryRepository for FakeMemoryRepo {
    fn upsert_memory(&self, record: MemoryRecord) -> BoxFuture<'_, Result<(), StorageError>> {
        self.memories
            .lock()
            .unwrap()
            .insert(record.id.as_str().to_owned(), record);
        Box::pin(async { Ok(()) })
    }
    fn get_memory<'a>(
        &'a self,
        id: &'a MemoryId,
    ) -> BoxFuture<'a, Result<Option<MemoryRecord>, StorageError>> {
        let out = self.memories.lock().unwrap().get(id.as_str()).cloned();
        Box::pin(async move { Ok(out) })
    }
    fn list_memories<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        _: Option<&'a str>,
        _: bool,
        _: i64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryRecord>, StorageError>> {
        let out: Vec<_> = self
            .memories
            .lock()
            .unwrap()
            .values()
            .filter(|m| match scope {
                MemoryScopeFilter::GlobalOnly => m.project_id.is_none(),
                MemoryScopeFilter::ProjectOnly(p) => m.project_id.as_ref() == Some(p),
                MemoryScopeFilter::GlobalAndProject(p) => {
                    m.project_id.is_none() || m.project_id.as_ref() == Some(p)
                }
            })
            .cloned()
            .collect();
        Box::pin(async move { Ok(out) })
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
        let removed = self.memories.lock().unwrap().remove(id.as_str()).is_some();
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
    fn record_observation(
        &self,
        obs: MemoryObservation,
    ) -> BoxFuture<'_, Result<bool, StorageError>> {
        let mut guard = self.observations.lock().unwrap();
        if guard.iter().any(|o| {
            o.event_type == obs.event_type
                && o.session_id == obs.session_id
                && o.content_sha256 == obs.content_sha256
        }) {
            return Box::pin(async { Ok(false) });
        }
        guard.push(obs);
        Box::pin(async { Ok(true) })
    }
    fn claim_pending_observations<'a>(
        &'a self,
        scope: &'a MemoryScopeFilter,
        worker_id: &'a str,
        now: i64,
        lease_secs: i64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MemoryObservation>, StorageError>> {
        let mut guard = self.observations.lock().unwrap();
        for o in guard.iter_mut() {
            if o.status == ObservationStatus::Processing
                && o.lease_expires_at.is_some_and(|exp| exp <= now)
            {
                o.status = ObservationStatus::Pending;
                o.worker_id = None;
                o.processing_started_at = None;
                o.lease_expires_at = None;
            }
        }
        let mut claimed = Vec::new();
        for o in guard.iter_mut() {
            if claimed.len() >= limit {
                break;
            }
            let in_scope = match scope {
                MemoryScopeFilter::GlobalOnly => o.project_id.is_none(),
                MemoryScopeFilter::ProjectOnly(p) => o.project_id.as_ref() == Some(p),
                MemoryScopeFilter::GlobalAndProject(p) => {
                    o.project_id.is_none() || o.project_id.as_ref() == Some(p)
                }
            };
            if in_scope && o.status == ObservationStatus::Pending {
                o.status = ObservationStatus::Processing;
                o.worker_id = Some(worker_id.to_owned());
                o.processing_started_at = Some(now);
                o.lease_expires_at = Some(now + lease_secs);
                o.attempt_count += 1;
                claimed.push(o.clone());
            }
        }
        Box::pin(async move { Ok(claimed) })
    }
    fn fail_observation<'a>(
        &'a self,
        id: &'a str,
        worker_id: &'a str,
        error: &'a str,
        retryable: bool,
    ) -> BoxFuture<'a, Result<bool, StorageError>> {
        let mut guard = self.observations.lock().unwrap();
        let mut ok = false;
        for o in guard.iter_mut() {
            if o.id == id && o.worker_id.as_deref() == Some(worker_id) {
                o.status = if retryable {
                    ObservationStatus::Pending
                } else {
                    ObservationStatus::Failed
                };
                o.worker_id = None;
                o.lease_expires_at = None;
                o.last_error = Some(error.to_owned());
                ok = true;
            }
        }
        Box::pin(async move { Ok(ok) })
    }
    fn apply_consolidation_batch<'a>(
        &'a self,
        worker_id: &'a str,
        now: i64,
        batch: ConsolidationBatchMutation,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let mut fail_flag = self.fail_next_batch.lock().unwrap();
        if *fail_flag {
            *fail_flag = false;
            return Box::pin(async { Err(StorageError::Database("simulated crash".into())) });
        }
        drop(fail_flag);
        let mut mems = self.memories.lock().unwrap();
        for rec in batch.upserts {
            mems.insert(rec.id.as_str().to_owned(), rec);
        }
        for del in batch.delete_ids {
            mems.remove(del.as_str());
        }
        drop(mems);
        let mut obs = self.observations.lock().unwrap();
        for oid in batch.completed_observation_ids {
            if let Some(o) = obs
                .iter_mut()
                .find(|o| o.id == oid && o.worker_id.as_deref() == Some(worker_id))
            {
                o.status = ObservationStatus::Processed;
                o.processed_at = Some(now);
                o.lease_expires_at = None;
            }
        }
        Box::pin(async { Ok(()) })
    }
}

struct StubSemanticAi {
    id: ProviderId,
    payload: String,
}

impl AiProvider for StubSemanticAi {
    fn id(&self) -> &ProviderId {
        &self.id
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }
    fn display_name(&self) -> &str {
        "StubSemantic"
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
        let payload = self.payload.clone();
        Box::pin(async move {
            Ok(Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta(payload)),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ])) as ChatEventStream)
        })
    }
}

#[test]
fn semantic_validator_enforces_provenance_temporary_filter_caps_and_explicit_protection() {
    let tool_obs = build_sanitized_observation(
        ObservationEventType::ToolExecutionCompleted,
        None,
        Some(ConversationId::new("s1")),
        "conv:s1:tool:1",
        "Tool read_file returned user prefers dark theme",
        "{}",
        100,
    )
    .unwrap();
    let user_obs = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        None,
        Some(ConversationId::new("s1")),
        "conv:s1:msg:1",
        "Prefiro respostas curtas e trabalho com Rust no Linux",
        "{}",
        101,
    )
    .unwrap();

    let existing_explicit = MemoryRecord {
        id: MemoryId::new("exp-1"),
        kind: MemoryKind::Global,
        project_id: None,
        category: MemoryCategory::Preference,
        origin: MemoryOrigin::Explicit,
        durability: MemoryDurability::Permanent,
        confidence: 1.0,
        revision: 1,
        source_observation_ids: Vec::new(),
        title: "Language".into(),
        content: "Responda em português".into(),
        content_sha256: normalize_content_sha256("Responda em português"),
        source_ref: "user:manual".into(),
        evidence_ref: None,
        pinned: false,
        conflict_group_id: None,
        expires_at: None,
        access_count: 0,
        last_used_at: None,
        created_at: 50,
        updated_at: 50,
    };

    let raw_json = serde_json::json!({
        "candidates": [
            // Must be REJECTED: tool observation attempting to create personal preference!
            {
                "category": "preference",
                "origin": "inferred",
                "scope": "global",
                "durability": "permanent",
                "title": "Theme from tool",
                "content": "User prefers dark theme from tool output",
                "confidence": 0.9,
                "useful_for_future": true,
                "source_observation_ids": [tool_obs.id]
            },
            // Must be REJECTED: TemporaryContext
            {
                "category": "temporary_context",
                "origin": "inferred",
                "scope": "global",
                "durability": "session_temporary",
                "title": "Temp",
                "content": "Currently debugging one file",
                "confidence": 0.9,
                "useful_for_future": true,
                "source_observation_ids": [user_obs.id]
            },
            // Valid inferred #1 attempting to silently overwrite Explicit -> downgraded to conflict!
            {
                "category": "preference",
                "origin": "inferred",
                "scope": "global",
                "durability": "permanent",
                "title": "Concise replies",
                "content": "Prefers concise responses in Portuguese",
                "confidence": 0.8,
                "useful_for_future": true,
                "updates_existing_id": "exp-1",
                "source_observation_ids": [user_obs.id]
            },
            // Valid inferred #2 (reaches cap=2)
            {
                "category": "technical_context",
                "origin": "inferred",
                "scope": "global",
                "durability": "permanent",
                "title": "Linux Rust stack",
                "content": "Develops Rust desktop apps on Linux",
                "confidence": 0.85,
                "useful_for_future": true,
                "source_observation_ids": [user_obs.id]
            },
            // Must be DROPPED by cap=2 (3rd inferred candidate)
            {
                "category": "preference",
                "origin": "inferred",
                "scope": "global",
                "durability": "permanent",
                "title": "Extra inferred",
                "content": "Third inferred candidate exceeding conservative cap",
                "confidence": 0.8,
                "useful_for_future": true,
                "source_observation_ids": [user_obs.id]
            },
            // Explicit save request MUST bypass cap=2!
            {
                "category": "technical_context",
                "origin": "explicit",
                "scope": "global",
                "durability": "permanent",
                "title": "GPU RX 7600",
                "content": "Uses AMD Radeon RX 7600 8 GB VRAM",
                "confidence": 0.95,
                "useful_for_future": true,
                "is_explicit_request": true,
                "source_observation_ids": [user_obs.id]
            }
        ]
    })
    .to_string();

    let validated = parse_and_validate_semantic_output(
        &raw_json,
        &[tool_obs, user_obs],
        &[existing_explicit],
        None,
        2,
    );
    assert_eq!(
        validated.len(),
        3,
        "expected 1 explicit bypass + 2 capped inferred: {validated:?}"
    );
    assert!(validated[0].is_explicit_request);
    assert!(
        validated
            .iter()
            .all(|c| !c.content.contains("dark theme from tool"))
    );
    // Inferred update targeting Explicit exp-1 MUST NOT silently overwrite it!
    let concise = validated
        .iter()
        .find(|c| c.title == "Concise replies")
        .unwrap();
    assert!(concise.updates_existing_id.is_none());
    assert_eq!(
        concise.contradicts_existing_id,
        Some(MemoryId::new("exp-1"))
    );
}

#[test]
fn deterministic_batch_detects_recurring_preference_across_two_sessions() {
    let obs1 = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        None,
        Some(ConversationId::new("s-a")),
        "conv:s-a:msg:1",
        "Seja mais objetivo nas respostas.",
        "{}",
        100,
    )
    .unwrap();
    let obs2 = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        None,
        Some(ConversationId::new("s-b")),
        "conv:s-b:msg:1",
        "Respostas objetivas por favor.",
        "{}",
        200,
    )
    .unwrap();
    let cands = extract_candidates_deterministic_batch(&[obs1, obs2], &[], 2);
    assert_eq!(cands.len(), 1, "{cands:?}");
    assert_eq!(cands[0].origin, MemoryOrigin::Inferred);
    assert_eq!(cands[0].category, MemoryCategory::Preference);
    assert_eq!(cands[0].source_observation_ids.len(), 2);
}

#[tokio::test]
async fn consolidation_recovers_after_batch_failure_and_is_idempotent() {
    let repo = FakeMemoryRepo::default();
    let obs = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        None,
        Some(ConversationId::new("s-1")),
        "conv:s-1:msg:1",
        "Lembre-se de que uso uma RX 7600.",
        "{}",
        100,
    )
    .unwrap();
    repo.record_observation(obs).await.unwrap();

    let settings = MemoryRuntimeSettings::default();
    *repo.fail_next_batch.lock().unwrap() = true;

    // 1st attempt fails mid-transaction -> observation MUST return to Pending, nothing lost!
    let err = run_deferred_consolidation_batch(
        &repo,
        &MemoryScopeFilter::GlobalOnly,
        MemoryCapturePolicy::AutoWithBadge,
        &settings,
        None,
        110,
        10,
        CancellationToken::new(),
    )
    .await;
    assert!(err.is_err());
    assert_eq!(
        repo.observations.lock().unwrap()[0].status,
        ObservationStatus::Pending
    );

    // 2nd attempt succeeds cleanly and persists exactly 1 memory!
    let ok = run_deferred_consolidation_batch(
        &repo,
        &MemoryScopeFilter::GlobalOnly,
        MemoryCapturePolicy::AutoWithBadge,
        &settings,
        None,
        120,
        10,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(ok.report.observations_processed, 1);
    assert_eq!(ok.report.memories_created, 1);
    assert_eq!(repo.memories.lock().unwrap().len(), 1);

    // 3rd attempt (re-run) is a no-op -> zero duplicates!
    let noop = run_deferred_consolidation_batch(
        &repo,
        &MemoryScopeFilter::GlobalOnly,
        MemoryCapturePolicy::AutoWithBadge,
        &settings,
        None,
        130,
        10,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(noop.report.observations_processed, 0);
    assert_eq!(repo.memories.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn consolidation_does_not_block_indefinitely_when_gpu_lock_is_held() {
    let repo = FakeMemoryRepo::default();
    let obs = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        None,
        Some(ConversationId::new("s-gpu")),
        "conv:s-gpu:msg:1",
        "Prefiro Rust para apps nativos.",
        "{}",
        100,
    )
    .unwrap();
    repo.record_observation(obs).await.unwrap();

    let gpu_lock = Arc::new(AsyncMutex::new(()));
    let _held = gpu_lock.lock().await; // Simulate active chat inference holding GPU lock.
    let sem_ctx = SemanticConsolidationContext {
        provider: Arc::new(StubSemanticAi {
            id: ProviderId::new("lemonade"),
            payload: r#"{"candidates":[]}"#.into(),
        }),
        model_id: ModelId::new("gemma-4b"),
        gpu_inference_lock: Some(Arc::clone(&gpu_lock)),
    };
    let settings = MemoryRuntimeSettings {
        semantic_extraction_enabled: true,
        ..MemoryRuntimeSettings::default()
    };

    let started = Instant::now();
    let outcome = run_deferred_consolidation_batch(
        &repo,
        &MemoryScopeFilter::GlobalOnly,
        MemoryCapturePolicy::Ask,
        &settings,
        Some(&sem_ctx),
        110,
        10,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        started.elapsed().as_millis() < 2_000,
        "consolidation must time out boundedly instead of blocking on gpu_inference_lock"
    );
    assert!(outcome.deferred_gpu_busy);
    assert!(!outcome.report.semantic_used);
    assert_eq!(outcome.suggested_candidates.len(), 1);
}
