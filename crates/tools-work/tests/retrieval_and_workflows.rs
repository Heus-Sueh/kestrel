//! M11 §35 & §37 Tests: Hierarchical Contextual Chunking, Summary-First Recursive Retrieval,
//! VectorStore Hybrid Fusion, Budget Enforcement, and Multi-File Batch Workflows + Checkpoint Recovery.

use std::sync::{Arc, Mutex};

use kestrel_core::activity::{ProgressIndicator, ToolProgressReporter};
use kestrel_core::domain::ToolExecutionContext;
use kestrel_core::ports::storage::VectorStore;
use kestrel_core::resources::ResourceId;
use kestrel_core::retrieval::VectorEntry;
use kestrel_core::tools::NativeToolProvider;
use kestrel_storage::SqliteStore;
use kestrel_tools_work::WorkToolProvider;
use kestrel_tools_work::document::parse_document_bytes;
use kestrel_tools_work::retrieval::{
    EvidenceKind, chunk_document_hierarchically, chunks_to_indexable_documents, recursive_retrieve,
};
use kestrel_tools_work::workflow::run_document_batch;
use tokio_util::sync::CancellationToken;

struct RecordingProgress(Arc<Mutex<Vec<(String, ProgressIndicator)>>>);

impl ToolProgressReporter for RecordingProgress {
    fn report(&self, message: String, progress: ProgressIndicator) {
        self.0.lock().unwrap().push((message, progress));
    }
}

#[tokio::test]
async fn contextual_chunking_summary_first_recursive_retrieval_and_hybrid_vector_store() {
    let md1 = b"# Financial Report 2026\n\n## Revenue\n\nNorth America revenue increased by 22% to 540M USD.\n\n## Risks\n\nSupply chain delays impacted Q3 shipments in Europe.\n";
    let md2 = b"# Product Roadmap\n\n## Q4 Launch\n\nKestrel Work Agent introduces deterministic PDF and XLSX pipelines.\n";

    let doc1 = parse_document_bytes("financial_2026.md", md1).unwrap();
    let doc2 = parse_document_bytes("roadmap.md", md2).unwrap();

    let res1 = ResourceId::new("res-fin-2026");
    let res2 = ResourceId::new("res-roadmap");

    let chunks = chunk_document_hierarchically(&doc1, &res1, 512);
    assert!(!chunks.is_empty());
    assert!(
        chunks
            .iter()
            .all(|c| c.evidence_kind == EvidenceKind::VerifiedSource)
    );
    assert!(
        chunks[0]
            .formatted_text
            .contains("Document: Financial Report 2026")
    );
    assert!(chunks[0].formatted_text.contains("Resource: res-fin-2026"));

    // Index chunks into Kestrel's REAL SQLite v8/v10 VectorStore (no second vector DB!)
    let dir = tempfile::tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(dir.path().join("kestrel.db")).unwrap());
    let vector_store: Arc<dyn VectorStore> = sqlite.clone();
    let indexables = chunks_to_indexable_documents(&chunks);
    for (idx, item) in indexables.iter().enumerate() {
        let emb = if item.content.contains("Supply chain") {
            vec![0.0, 1.0, 0.0]
        } else {
            vec![1.0, 0.0, 0.0]
        };
        vector_store
            .upsert_vector(VectorEntry {
                id: item.id.clone(),
                scope_key: "proj:demo".to_owned(),
                content_sha256: item.content_sha256.clone(),
                model_id: "test-embed".to_owned(),
                embedding: emb,
                metadata_json: item.metadata_json.clone(),
                updated_at: idx as i64 + 1,
            })
            .await
            .unwrap();
    }

    let result = recursive_retrieve(
        "Europe supply chain delays",
        &[(res1.clone(), doc1), (res2.clone(), doc2)],
        400,
        4,
        Some((&vector_store, "proj:demo", "test-embed", &[0.0, 1.0, 0.0])),
    )
    .await;

    assert!(result.used_vector_search);
    assert!(result.total_estimated_tokens <= 400);
    // Summaries are explicitly marked Summary; chunks are explicitly marked VerifiedSource.
    assert!(
        result
            .matched_documents
            .iter()
            .all(|d| d.evidence_kind == EvidenceKind::Summary)
    );
    assert!(
        result
            .verified_chunks
            .iter()
            .all(|c| c.chunk.evidence_kind == EvidenceKind::VerifiedSource)
    );
    assert!(
        result
            .verified_chunks
            .iter()
            .any(|c| c.chunk.raw_body.contains("Supply chain delays"))
    );

    sqlite.shutdown().await.unwrap();
}

#[tokio::test]
async fn multi_file_batch_handles_partial_failure_progress_and_checkpoint_recovery() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.md"), "# Doc A\nValid markdown.").unwrap();
    std::fs::write(dir.path().join("b.csv"), "k,v\nx,1\ny,2\n").unwrap();
    // Corrupt PDF triggers partial failure without aborting valid files.
    std::fs::write(dir.path().join("bad.pdf"), b"not-a-valid-pdf").unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let reporter: Arc<dyn ToolProgressReporter> = Arc::new(RecordingProgress(Arc::clone(&events)));

    let paths = vec![
        "a.md".to_owned(),
        "b.csv".to_owned(),
        "bad.pdf".to_owned(),
        "missing.txt".to_owned(),
    ];

    let (run1, docs1) = run_document_batch(
        dir.path(),
        &paths,
        2,
        None,
        Some(Arc::clone(&reporter)),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(run1.succeeded_count, 2);
    assert_eq!(run1.failed_count, 2);
    assert_eq!(docs1.len(), 2);
    assert!(!events.lock().unwrap().is_empty());

    // Simulate restart recovery with saved checkpoint: a.md & b.csv MUST NOT be re-processed!
    let (run2, docs2) = run_document_batch(
        dir.path(),
        &paths,
        2,
        Some(&run1.checkpoint),
        Some(reporter),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(run2.skipped_recovered_count, 2);
    assert_eq!(
        docs2.len(),
        0,
        "completed files must not be re-extracted after recovery"
    );

    // Verify WorkToolProvider registers cleanly into ToolRegistry contract.
    let provider = WorkToolProvider::new();
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: Some(dir.path().to_path_buf()),
        conversation_id: None,
    };
    let tools = provider.list_tools(&ctx);
    assert!(
        tools
            .iter()
            .any(|t| t.qualified_name == "work__inspect_document")
    );
    assert!(
        tools
            .iter()
            .any(|t| t.qualified_name == "work__execute_readonly_sql")
    );
    assert!(
        tools
            .iter()
            .any(|t| t.qualified_name == "work__create_artifact")
    );
    assert!(
        tools
            .iter()
            .any(|t| t.qualified_name == "work__create_chart")
    );
    assert!(
        tools
            .iter()
            .any(|t| t.qualified_name == "work__create_diagram")
    );
    assert!(
        tools
            .iter()
            .any(|t| t.qualified_name == "work__create_web_artifact")
    );

    let call = provider
        .call_tool(
            &ctx,
            "tc-1".to_owned(),
            "work__inspect_spreadsheet",
            serde_json::json!({ "path": "b.csv" }),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        !call.result.is_error,
        "unexpected error: {}",
        call.result.content
    );
    assert!(
        call.result
            .content
            .contains("\"source_filename\": \"b.csv\"")
    );
}
