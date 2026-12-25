use kestrel_core::domain::{ModelId, ProviderId};
use kestrel_core::ports::storage::{ExportFileStore, ResearchRepository};
use kestrel_core::research::{
    ClaimCitation, ClaimVerificationStatus, ConfidenceLevel, ResearchBudget, ResearchBudgetUsed,
    ResearchClaimId, ResearchClaimRecord, ResearchSessionId, ResearchSessionRecord,
    ResearchSessionStatus, ResearchSourceId, ResearchSourceRecord, ResearchStage, ResearchSummary,
    RetrievalMode,
};
use kestrel_storage::export_fs::LocalExportFileStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use kestrel_storage::sqlite::SqliteStore;
use tempfile::tempdir;

#[tokio::test]
async fn migration_v14_creates_tables_and_fts5_match() {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 14) };
    let dir = tempdir().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("kestrel.db")).expect("open db");

    let s1 = ResearchSessionId::new_ulid();
    let s2 = ResearchSessionId::new_ulid();
    let now = 1_700_000_000;
    for sid in [&s1, &s2] {
        store
            .upsert_session(ResearchSessionRecord {
                id: sid.clone(),
                project_id: None,
                conversation_id: None,
                job_id: None,
                provider_id: ProviderId::new("lemonade"),
                model_id: ModelId::new("m"),
                topic: "Vulkan shaders".to_owned(),
                status: ResearchSessionStatus::Running,
                current_stage: ResearchStage::Index,
                retrieval_mode: RetrievalMode::Fts5Only,
                sub_queries: vec!["vulkan".to_owned()],
                executed_queries: vec!["vulkan".to_owned()],
                pending_urls: Vec::new(),
                budget: ResearchBudget::default(),
                budget_used: ResearchBudgetUsed::default(),
                report_markdown: String::new(),
                report_artifact_version_id: None,
                summary: ResearchSummary::default(),
                error_message: None,
                created_at: now,
                updated_at: now,
                completed_at: None,
            })
            .await
            .expect("upsert session");
    }

    let src1 = ResearchSourceId::new_ulid();
    let src2 = ResearchSourceId::new_ulid();
    store
        .replace_source_chunks(
            &s1,
            &src1,
            "https://example.com/1",
            "RDNA3 Guide",
            vec!["AMD RX 7600 Vulkan async compute throughput benchmarks".to_owned()],
        )
        .await
        .expect("insert chunks s1");
    store
        .replace_source_chunks(
            &s2,
            &src2,
            "https://example.com/2",
            "Other Session",
            vec!["AMD RX 7600 Vulkan async compute unrelated session".to_owned()],
        )
        .await
        .expect("insert chunks s2");

    let hits = store
        .search_chunks_fts(&s1, "Vulkan async!", 5)
        .await
        .expect("fts5 search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, src1);
    assert_eq!(hits[0].1, "https://example.com/1");
}

#[tokio::test]
async fn research_repository_roundtrip_and_cascade_delete() {
    let dir = tempdir().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("kestrel.db")).expect("open db");

    let sid = ResearchSessionId::new_ulid();
    let src_id = ResearchSourceId::new_ulid();
    let now = 1_700_000_500;
    let session = ResearchSessionRecord {
        id: sid.clone(),
        project_id: None,
        conversation_id: None,
        job_id: None,
        provider_id: ProviderId::new("lemonade"),
        model_id: ModelId::new("test-model"),
        topic: "Local RAG".to_owned(),
        status: ResearchSessionStatus::Completed,
        current_stage: ResearchStage::PersistArtifacts,
        retrieval_mode: RetrievalMode::Hybrid,
        sub_queries: vec!["sqlite fts5".to_owned()],
        executed_queries: vec!["sqlite fts5".to_owned()],
        pending_urls: vec!["https://example.com/next".to_owned()],
        budget: ResearchBudget::default(),
        budget_used: ResearchBudgetUsed {
            sub_queries: 1,
            searches: 1,
            pages: 1,
        },
        report_markdown: "# Report".to_owned(),
        report_artifact_version_id: None,
        summary: ResearchSummary {
            total_sources: 1,
            supported_claims: 1,
            high_confidence_claims: 0,
            medium_confidence_claims: 1,
            contradicted_claims: 0,
            unsupported_claims: 0,
        },
        error_message: None,
        created_at: now,
        updated_at: now,
        completed_at: Some(now),
    };
    store.upsert_session(session.clone()).await.expect("upsert");

    let loaded = store
        .get_session(&sid)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(loaded, session);
    assert_eq!(store.list_sessions(None, 10).await.expect("list").len(), 1);

    let src = ResearchSourceRecord {
        id: src_id.clone(),
        session_id: sid.clone(),
        url: "https://example.com/a".to_owned(),
        final_url: "https://example.com/a".to_owned(),
        title: "FTS5".to_owned(),
        snippet: "snip".to_owned(),
        query: "sqlite fts5".to_owned(),
        content_sha256: "deadbeef".to_owned(),
        extracted_text: "SQLite FTS5 supports BM25 ranking.".to_owned(),
        truncated: false,
        claims_extracted: false,
        fetched_at: now,
    };
    store.upsert_source(src).await.expect("upsert source");
    store
        .mark_source_claims_extracted(&src_id)
        .await
        .expect("mark extracted");
    let sources = store.list_sources(&sid).await.expect("list sources");
    assert_eq!(sources.len(), 1);
    assert!(sources[0].claims_extracted);

    let claim = ResearchClaimRecord {
        id: ResearchClaimId::new_ulid(),
        session_id: sid.clone(),
        claim_text: "SQLite FTS5 supports BM25 ranking".to_owned(),
        verification_status: ClaimVerificationStatus::Supported,
        confidence: ConfidenceLevel::Medium,
        citations: vec![ClaimCitation {
            source_id: src_id.clone(),
            url: "https://example.com/a".to_owned(),
            quote: "SQLite FTS5 supports BM25 ranking.".to_owned(),
            char_start: 0,
            char_end: 33,
        }],
        contradicting_source_ids: Vec::new(),
        notes: String::new(),
        created_at: now,
    };
    store
        .replace_claims(&sid, vec![claim.clone()])
        .await
        .expect("replace claims");
    let claims = store.list_claims(&sid).await.expect("list claims");
    assert_eq!(claims, vec![claim]);

    store
        .replace_source_chunks(
            &sid,
            &src_id,
            "https://example.com/a",
            "FTS5",
            vec!["BM25 ranking inside SQLite".to_owned()],
        )
        .await
        .expect("chunks");

    assert!(store.delete_session(&sid).await.expect("delete"));
    assert!(
        store
            .get_session(&sid)
            .await
            .expect("get after delete")
            .is_none()
    );
    assert!(
        store
            .list_sources(&sid)
            .await
            .expect("sources after delete")
            .is_empty()
    );
    assert!(
        store
            .list_claims(&sid)
            .await
            .expect("claims after delete")
            .is_empty()
    );
    assert!(
        store
            .search_chunks_fts(&sid, "BM25", 5)
            .await
            .expect("fts after delete")
            .is_empty()
    );
}

#[tokio::test]
async fn export_file_store_write_bytes_atomic_writes_binary_pdf_bytes() {
    let dir = tempdir().expect("tempdir");
    let target = dir.path().join("nested").join("report.pdf");
    let payload = [0x25u8, 0x50, 0x44, 0x46, 0x2D, 0xFF, 0x00, 0xFE];
    let store = LocalExportFileStore::new();
    store
        .write_bytes_atomic(&target, &payload)
        .await
        .expect("write binary bytes");
    let read_back = std::fs::read(&target).expect("read back");
    assert_eq!(read_back, payload);
}
