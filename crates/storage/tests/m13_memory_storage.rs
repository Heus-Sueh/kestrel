use kestrel_core::domain::{ProjectId, ProjectRecord};
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryId, MemoryKind, MemoryRecord,
    MemoryScopeFilter, conflict_pair_key, decision_vector_id, memory_scope_key, memory_vector_id,
    normalize_content_sha256,
};
use kestrel_core::ports::storage::{MemoryRepository, ProjectRepository, VectorStore};
use kestrel_core::retrieval::VectorEntry;
use kestrel_core::state_store::EvidenceRef;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use kestrel_storage::sqlite::SqliteStore;
use tempfile::TempDir;

async fn open_store() -> (TempDir, SqliteStore) {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(dir.path().join("kestrel.db")).unwrap();
    (dir, store)
}

async fn seed_project(store: &SqliteStore, id: &str) -> ProjectId {
    let pid = ProjectId::new(id);
    store
        .upsert_project(ProjectRecord {
            id: pid.clone(),
            name: format!("Project {id}"),
            goal: "Test".into(),
            instructions: String::new(),
            root_dir: None,
            default_provider_id: None,
            default_model_id: None,
            archived: false,
            created_at: 100,
            updated_at: 100,
        })
        .await
        .unwrap();
    pid
}

fn mem(
    id: &str,
    kind: MemoryKind,
    project_id: Option<ProjectId>,
    title: &str,
    content: &str,
    evidence: Option<EvidenceRef>,
) -> MemoryRecord {
    MemoryRecord {
        id: MemoryId::new(id),
        kind,
        project_id,
        category: if kind == MemoryKind::Global {
            kestrel_core::memory::MemoryCategory::Preference
        } else {
            kestrel_core::memory::MemoryCategory::ProjectContext
        },
        origin: kestrel_core::memory::MemoryOrigin::Explicit,
        durability: kestrel_core::memory::MemoryDurability::Permanent,
        confidence: 1.0,
        revision: 1,
        source_observation_ids: Vec::new(),
        title: title.into(),
        content: content.into(),
        content_sha256: normalize_content_sha256(content),
        source_ref: "user:manual".into(),
        evidence_ref: evidence,
        pinned: false,
        conflict_group_id: None,
        expires_at: None,
        access_count: 0,
        last_used_at: None,
        created_at: 100,
        updated_at: 100,
    }
}

#[tokio::test]
async fn migration_v12_to_v13_and_fts5_isolation_work_end_to_end() {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 13) };
    let (_dir, store) = open_store().await;
    let p1 = seed_project(&store, "p1").await;
    let p2 = seed_project(&store, "p2").await;

    let g = mem(
        "g1",
        MemoryKind::Global,
        None,
        "GPU limit",
        "RX 7600 8GB VRAM serialize local inference",
        None,
    );
    let m1 = mem(
        "m1",
        MemoryKind::Project,
        Some(p1.clone()),
        "TLS crate",
        "Use rustls exclusively without OpenSSL",
        None,
    );
    let m2 = mem(
        "m2",
        MemoryKind::Project,
        Some(p2.clone()),
        "Secret p2",
        "Project two private rustls token rule",
        None,
    );
    store.upsert_memory(g).await.unwrap();
    store.upsert_memory(m1).await.unwrap();
    store.upsert_memory(m2).await.unwrap();

    // Repository rejects unverified Episodic note.
    let bad = mem(
        "bad",
        MemoryKind::Episodic,
        Some(p1.clone()),
        "Guess",
        "Probably fixed",
        Some(EvidenceRef::Note {
            text: "unverified".into(),
        }),
    );
    assert!(store.upsert_memory(bad).await.is_err());

    // Project 1 FTS sees Global + P1, never P2.
    let hits = store
        .search_memories_fts(Some(&p1), "rustls", 200, 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id.as_str(), "m1");

    // Global-only FTS never sees P1 or P2.
    let global_hits = store
        .search_memories_fts(None, "rustls", 200, 10)
        .await
        .unwrap();
    assert!(global_hits.is_empty());

    // FTS5 sanitizer handles special chars & unmatched quotes without crashing.
    assert!(
        store
            .search_memories_fts(Some(&p1), "c++ \"unclosed:quote*", 200, 10)
            .await
            .is_ok()
    );

    // Scope list check.
    let p1_all = store
        .list_memories(
            &MemoryScopeFilter::GlobalAndProject(p1.clone()),
            None,
            false,
            200,
            20,
        )
        .await
        .unwrap();
    assert_eq!(p1_all.len(), 2);
}

#[tokio::test]
async fn delete_purge_and_supersede_keep_fts5_and_vectors_consistent() {
    let (_dir, store) = open_store().await;
    let p1 = seed_project(&store, "p1").await;

    let mut m = mem(
        "m-exp",
        MemoryKind::Episodic,
        Some(p1.clone()),
        "Clippy fix",
        "Use cargo clippy offline flag",
        Some(EvidenceRef::CommandSuccess {
            command_id: "cmd-1".into(),
            exit_code: 0,
        }),
    );
    m.expires_at = Some(50);
    store.upsert_memory(m.clone()).await.unwrap();
    let scope = memory_scope_key(Some(&p1));
    store
        .upsert_vector(VectorEntry {
            id: memory_vector_id(&m.id),
            scope_key: scope.clone(),
            content_sha256: m.content_sha256.clone(),
            model_id: "embed-1".into(),
            embedding: vec![1.0, 0.0],
            metadata_json: "{}".into(),
            updated_at: 100,
        })
        .await
        .unwrap();
    assert_eq!(store.purge_expired_memories(100).await.unwrap(), 1);
    assert!(store.get_memory(&m.id).await.unwrap().is_none());
    assert!(
        store
            .list_scope_vectors(&scope, "embed-1")
            .await
            .unwrap()
            .is_empty()
    );

    // Supersede decision atomically removes old decision vector & marks status Superseded.
    let d_old = DecisionRecord {
        id: DecisionId::new("d-old"),
        project_id: p1.clone(),
        title: "Zip crate v2".into(),
        summary: "Stay on zip 2.x".into(),
        rationale: "Initial choice".into(),
        status: DecisionStatus::Active,
        superseded_by: None,
        source_ref: "user:manual".into(),
        evidence_ref: Some(EvidenceRef::UserConfirmed),
        created_at: 100,
        updated_at: 100,
    };
    store.upsert_decision(d_old.clone()).await.unwrap();
    store
        .upsert_vector(VectorEntry {
            id: decision_vector_id(&d_old.id),
            scope_key: scope.clone(),
            content_sha256: "abc".into(),
            model_id: "embed-1".into(),
            embedding: vec![0.0, 1.0],
            metadata_json: "{}".into(),
            updated_at: 100,
        })
        .await
        .unwrap();

    let d_new = DecisionRecord {
        id: DecisionId::new("d-new"),
        project_id: p1.clone(),
        title: "Zip crate v9".into(),
        summary: "Upgrade to zip 9.x for RUSTSEC fixes".into(),
        rationale: "Patches CVE advisories".into(),
        status: DecisionStatus::Active,
        superseded_by: None,
        source_ref: "user:manual".into(),
        evidence_ref: Some(EvidenceRef::UserConfirmed),
        created_at: 200,
        updated_at: 200,
    };
    store
        .supersede_decision(&d_old.id, d_new.clone())
        .await
        .unwrap();

    let fetched_old = store.get_decision(&d_old.id).await.unwrap().unwrap();
    assert_eq!(fetched_old.status, DecisionStatus::Superseded);
    assert_eq!(fetched_old.superseded_by, Some(d_new.id.clone()));
    let fts_dec = store.search_decisions_fts(&p1, "Zip", 10).await.unwrap();
    assert_eq!(fts_dec.len(), 1);
    assert_eq!(fts_dec[0].id, d_new.id);
    assert!(
        store
            .list_scope_vectors(&scope, "embed-1")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn dismissed_conflict_pair_persists_across_reopen() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("reopen.db");
    let pair = conflict_pair_key(&MemoryId::new("b"), &MemoryId::new("a"));
    {
        let store = SqliteStore::open(db_path.clone()).unwrap();
        store.dismiss_conflict_pair(&pair, 123).await.unwrap();
    }
    let reopened = SqliteStore::open(db_path).unwrap();
    assert_eq!(
        reopened.list_dismissed_conflicts().await.unwrap(),
        vec![pair]
    );
}

#[tokio::test]
async fn migration_v15_persists_category_origin_durability_confidence_and_revision() {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 15) };
    let (_dir, store) = open_store().await;
    let mut rec = mem(
        "m-v15",
        MemoryKind::Global,
        None,
        "GPU hardware",
        "Uses AMD RX 7600 8 GB VRAM on Linux",
        Some(EvidenceRef::UserConfirmed),
    );
    rec.category = kestrel_core::memory::MemoryCategory::TechnicalContext;
    rec.origin = kestrel_core::memory::MemoryOrigin::Explicit;
    rec.durability = kestrel_core::memory::MemoryDurability::Permanent;
    rec.confidence = 0.95;
    rec.revision = 3;
    rec.source_observation_ids = vec!["obs-1".to_owned(), "obs-2".to_owned()];

    store.upsert_memory(rec.clone()).await.unwrap();
    let loaded = store.get_memory(&rec.id).await.unwrap().unwrap();
    assert_eq!(loaded.category, rec.category);
    assert_eq!(loaded.origin, rec.origin);
    assert_eq!(loaded.durability, rec.durability);
    assert!((loaded.confidence - 0.95).abs() < 1e-5);
    assert_eq!(loaded.revision, 3);
    assert_eq!(loaded.source_observation_ids, rec.source_observation_ids);
}

#[tokio::test]
async fn observations_enforce_idempotency_project_isolation_and_expired_lease_recovery() {
    use kestrel_core::memory::{
        ObservationEventType, ObservationStatus, build_sanitized_observation,
    };

    let (_dir, store) = open_store().await;
    let p1 = seed_project(&store, "obs-p1").await;
    let p2 = seed_project(&store, "obs-p2").await;
    let sid = kestrel_core::domain::ConversationId::new("sess-1");

    let obs1 = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        Some(p1.clone()),
        Some(sid.clone()),
        "conv:sess-1:msg:1",
        "Neste projeto usamos SQLite. Authorization: Bearer sk-supersecret1234567890",
        "{}",
        1_000,
    )
    .expect("valid observation");
    assert!(
        !obs1.sanitized_content.contains("sk-supersecret"),
        "secret must be redacted before storage: {}",
        obs1.sanitized_content
    );
    assert!(obs1.sanitized_content.contains("[REDACTED_SECRET]"));

    // Idempotent insert: second identical observation for same (event_type, session, sha256) ignored.
    assert!(store.record_observation(obs1.clone()).await.unwrap());
    let dup = build_sanitized_observation(
        ObservationEventType::UserMessageReceived,
        Some(p1.clone()),
        Some(sid.clone()),
        "conv:sess-1:msg:1",
        "Neste projeto usamos SQLite. Authorization: Bearer sk-supersecret1234567890",
        "{}",
        1_005,
    )
    .unwrap();
    assert!(!store.record_observation(dup).await.unwrap());

    // Project isolation: p2 sees 0 pending observations.
    assert_eq!(
        store
            .count_pending_observations(&MemoryScopeFilter::ProjectOnly(p2.clone()), 1_010)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .count_pending_observations(&MemoryScopeFilter::ProjectOnly(p1.clone()), 1_010)
            .await
            .unwrap(),
        1
    );

    // Worker 1 claims with 60s lease -> worker 2 cannot claim while lease active.
    let claimed1 = store
        .claim_pending_observations(
            &MemoryScopeFilter::ProjectOnly(p1.clone()),
            "w1",
            1_010,
            60,
            10,
        )
        .await
        .unwrap();
    assert_eq!(claimed1.len(), 1);
    assert_eq!(claimed1[0].status, ObservationStatus::Processing);
    assert_eq!(claimed1[0].worker_id.as_deref(), Some("w1"));
    assert_eq!(claimed1[0].processing_started_at, Some(1_010));
    assert_eq!(claimed1[0].lease_expires_at, Some(1_070));
    assert_eq!(claimed1[0].attempt_count, 1);

    let claimed_while_active = store
        .claim_pending_observations(
            &MemoryScopeFilter::ProjectOnly(p1.clone()),
            "w2",
            1_050,
            60,
            10,
        )
        .await
        .unwrap();
    assert!(claimed_while_active.is_empty());

    // After lease expiry (t=1_080 >= 1_070), worker 2 automatically recovers and claims it!
    let recovered = store
        .claim_pending_observations(
            &MemoryScopeFilter::ProjectOnly(p1.clone()),
            "w2",
            1_080,
            60,
            10,
        )
        .await
        .unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].worker_id.as_deref(), Some("w2"));
    assert_eq!(recovered[0].attempt_count, 2);

    // Stale worker w1 cannot complete w2's lease; w2 succeeds.
    assert!(
        !store
            .complete_observation(&recovered[0].id, "w1", 1_085)
            .await
            .unwrap()
    );
    assert!(
        store
            .complete_observation(&recovered[0].id, "w2", 1_085)
            .await
            .unwrap()
    );
    let processed = store
        .list_observations(
            &MemoryScopeFilter::ProjectOnly(p1.clone()),
            Some(ObservationStatus::Processed),
            10,
        )
        .await
        .unwrap();
    assert_eq!(processed.len(), 1);
    assert_eq!(processed[0].processed_at, Some(1_085));
}

#[tokio::test]
async fn rebuild_memory_indexes_reindexes_canonical_memories_and_decisions() {
    let (_dir, store) = open_store().await;
    let p1 = seed_project(&store, "p-rebuild").await;
    store
        .upsert_memory(mem(
            "m-r1",
            MemoryKind::Global,
            None,
            "Vulkan backend",
            "Prefer Vulkan llama.cpp on AMD RX 7600",
            Some(EvidenceRef::UserConfirmed),
        ))
        .await
        .unwrap();
    store
        .upsert_decision(DecisionRecord {
            id: DecisionId::new("d-r1"),
            project_id: p1.clone(),
            title: "Canonical store".into(),
            summary: "SQLite remains canonical with Markdown as editable projection".into(),
            rationale: "Transactional integrity".into(),
            status: DecisionStatus::Active,
            superseded_by: None,
            source_ref: "user:manual".into(),
            evidence_ref: Some(EvidenceRef::UserConfirmed),
            created_at: 100,
            updated_at: 100,
        })
        .await
        .unwrap();

    let count = store.rebuild_memory_indexes().await.unwrap();
    assert_eq!(count, 2);

    let mem_hits = store
        .search_memories_fts(Some(&p1), "Vulkan", 200, 10)
        .await
        .unwrap();
    assert_eq!(mem_hits.len(), 1);
    let dec_hits = store
        .search_decisions_fts(&p1, "Canonical", 10)
        .await
        .unwrap();
    assert_eq!(dec_hits.len(), 1);
}
