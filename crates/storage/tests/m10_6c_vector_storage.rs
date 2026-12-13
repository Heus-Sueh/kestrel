//! M10.6c SQLite v8 Vector Storage & Persistent Embedding Cache Integration Tests.

use kestrel_core::ports::storage::VectorStore;
use kestrel_core::retrieval::{VectorEntry, cosine_similarity};
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use kestrel_storage::sqlite::SqliteStore;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn sqlite_v8_vector_store_and_embedding_cache_persist_across_restart() {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 8) };

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("m10_6c_vectors.db");

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();

        // Upsert 3 vectors in scope "project:alpha" and 1 in scope "project:beta".
        store
            .upsert_vector(VectorEntry {
                id: "alpha:auth".into(),
                scope_key: "project:alpha".into(),
                content_sha256: "sha_a1".into(),
                model_id: "embed-v1".into(),
                embedding: vec![1.0, 0.0, 0.0],
                metadata_json: json!({"filename": "auth.rs"}).to_string(),
                updated_at: 100,
            })
            .await
            .unwrap();

        store
            .upsert_vector(VectorEntry {
                id: "alpha:db".into(),
                scope_key: "project:alpha".into(),
                content_sha256: "sha_a2".into(),
                model_id: "embed-v1".into(),
                embedding: vec![0.0, 1.0, 0.0],
                metadata_json: json!({"filename": "db.rs"}).to_string(),
                updated_at: 101,
            })
            .await
            .unwrap();

        store
            .upsert_vector(VectorEntry {
                id: "alpha:hybrid".into(),
                scope_key: "project:alpha".into(),
                content_sha256: "sha_a3".into(),
                model_id: "embed-v1".into(),
                embedding: vec![0.7, 0.7, 0.0],
                metadata_json: json!({"filename": "hybrid.rs"}).to_string(),
                updated_at: 102,
            })
            .await
            .unwrap();

        store
            .upsert_vector(VectorEntry {
                id: "beta:secret".into(),
                scope_key: "project:beta".into(),
                content_sha256: "sha_b1".into(),
                model_id: "embed-v1".into(),
                embedding: vec![1.0, 0.0, 0.0],
                metadata_json: json!({"filename": "secret.rs"}).to_string(),
                updated_at: 103,
            })
            .await
            .unwrap();

        // Persist content-addressed embedding cache entry.
        store
            .put_cached_embedding("sha_cached_1", "embed-v1", vec![0.25, 0.5, 0.75])
            .await
            .unwrap();

        // Search inside project:alpha MUST NOT leak project:beta entries.
        let hits = store
            .search_similar("project:alpha", "embed-v1", &[1.0, 0.0, 0.0], 2)
            .await
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, "alpha:auth");
        assert!((hits[0].score - 1.0).abs() < 1e-5);
        assert_eq!(hits[1].id, "alpha:hybrid");
        assert!(
            (hits[1].score - cosine_similarity(&[1.0, 0.0, 0.0], &[0.7, 0.7, 0.0])).abs() < 1e-5
        );

        store.shutdown().await.unwrap();
    }

    // Reopen SQLite database and verify vectors, SHA-256 index check, and cache survived restart.
    let reopened = SqliteStore::open(db_path).unwrap();

    let listed = reopened
        .list_scope_vectors("project:alpha", "embed-v1")
        .await
        .unwrap();
    assert_eq!(listed.len(), 3);

    let sha = reopened
        .get_indexed_sha256("alpha:auth", "embed-v1")
        .await
        .unwrap();
    assert_eq!(sha.as_deref(), Some("sha_a1"));

    let cached = reopened
        .get_cached_embedding("sha_cached_1", "embed-v1")
        .await
        .unwrap();
    assert_eq!(cached, Some(vec![0.25, 0.5, 0.75]));

    // Updating an existing vector ID replaces embedding & SHA-256 cleanly (ON CONFLICT DO UPDATE).
    reopened
        .upsert_vector(VectorEntry {
            id: "alpha:auth".into(),
            scope_key: "project:alpha".into(),
            content_sha256: "sha_a1_v2".into(),
            model_id: "embed-v1".into(),
            embedding: vec![0.0, 0.0, 1.0],
            metadata_json: json!({"filename": "auth.rs", "rev": 2}).to_string(),
            updated_at: 200,
        })
        .await
        .unwrap();
    assert_eq!(
        reopened
            .get_indexed_sha256("alpha:auth", "embed-v1")
            .await
            .unwrap()
            .as_deref(),
        Some("sha_a1_v2")
    );

    // Scope deletion removes only project:alpha vectors, preserving project:beta.
    let deleted = reopened
        .delete_vectors_for_scope("project:alpha")
        .await
        .unwrap();
    assert_eq!(deleted, 3);
    let beta_left = reopened
        .list_scope_vectors("project:beta", "embed-v1")
        .await
        .unwrap();
    assert_eq!(beta_left.len(), 1);

    reopened.shutdown().await.unwrap();
}
