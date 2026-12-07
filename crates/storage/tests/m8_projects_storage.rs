use kestrel_core::domain::{
    BackgroundJobId, BackgroundJobRecord, BackgroundJobStatus, ConversationId, ConversationRecord,
    ProjectFileId, ProjectFileRecord, ProjectId, ProjectRecord, SamplingParams,
};
use kestrel_core::ports::storage::{
    BackgroundJobRepository, ConversationRepository, ProjectRepository,
};
use kestrel_storage::SqliteStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use rusqlite::Connection;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn m8_sqlite_v2_to_v3_migration_projects_fts_rag_and_job_orphan_recovery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy_v2.db");

    // 1. Seed a realistic v2 database (has mcp_servers, no projects/project_id/background_jobs).
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, 1700000000);
             INSERT INTO schema_migrations (version, applied_at) VALUES (2, 1700000100);
             CREATE TABLE providers (
                 id TEXT PRIMARY KEY, kind TEXT NOT NULL, display_name TEXT NOT NULL,
                 base_url TEXT NOT NULL, api_prefix TEXT NOT NULL DEFAULT '/v1',
                 enabled INTEGER NOT NULL DEFAULT 1, api_key_ref TEXT,
                 config_json TEXT NOT NULL DEFAULT '{}', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE TABLE assistants (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
                 system_prompt TEXT NOT NULL DEFAULT '', default_provider_id TEXT, default_model_id TEXT,
                 params_json TEXT NOT NULL DEFAULT '{}', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE TABLE conversations (
                 id TEXT PRIMARY KEY, title TEXT NOT NULL, provider_id TEXT, model_id TEXT,
                 assistant_id TEXT, active_leaf_message_id TEXT, system_prompt TEXT NOT NULL DEFAULT '',
                 params_json TEXT NOT NULL DEFAULT '{}', archived INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE TABLE messages (
                 id TEXT PRIMARY KEY,
                 conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
                 parent_id TEXT REFERENCES messages(id) ON DELETE CASCADE,
                 role TEXT NOT NULL, content TEXT NOT NULL DEFAULT '', reasoning TEXT,
                 status TEXT NOT NULL, provider_id TEXT, model_id TEXT,
                 error_code TEXT, error_message TEXT, prompt_tokens INTEGER,
                 completion_tokens INTEGER, tokens_per_second REAL,
                 metadata_json TEXT NOT NULL DEFAULT '{}', created_at INTEGER NOT NULL, completed_at INTEGER
             );
             CREATE TABLE attachments (
                 id TEXT PRIMARY KEY, message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                 filename TEXT NOT NULL, mime_type TEXT NOT NULL, size_bytes INTEGER NOT NULL,
                 sha256 TEXT NOT NULL, rel_path TEXT NOT NULL, created_at INTEGER NOT NULL
             );
             CREATE TABLE model_metadata_cache (
                 provider_id TEXT NOT NULL, model_id TEXT NOT NULL, display_name TEXT NOT NULL,
                 recipe TEXT, size_bytes INTEGER, downloaded INTEGER NOT NULL DEFAULT 0,
                 capabilities_json TEXT NOT NULL DEFAULT '{}', options_json TEXT NOT NULL DEFAULT '{}',
                 updated_at INTEGER NOT NULL, PRIMARY KEY (provider_id, model_id)
             );
             CREATE TABLE model_user_settings (
                 provider_id TEXT NOT NULL, model_id TEXT NOT NULL,
                 sampling_params_json TEXT NOT NULL DEFAULT '{}',
                 capability_overrides_json TEXT NOT NULL DEFAULT '{}',
                 context_length_override INTEGER, updated_at INTEGER NOT NULL,
                 PRIMARY KEY (provider_id, model_id)
             );
             CREATE TABLE mcp_servers (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, command TEXT NOT NULL,
                 args_json TEXT NOT NULL DEFAULT '[]', env_json TEXT NOT NULL DEFAULT '{}',
                 enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE search_fts USING fts5(conversation_id UNINDEXED, message_id UNINDEXED, title, content);
             INSERT INTO conversations (id, title, created_at, updated_at) VALUES ('v2-conv', 'Legacy V2 Chat', 100, 100);",
        )
        .unwrap();
    }

    // 2. Reopen with SqliteStore -> forward migrates v2 -> v3 preserving existing v2 conversation.
    let store = SqliteStore::open(db_path.clone()).expect("v2 -> v3 upgrade should succeed");
    let convs = store.list_conversations().await.unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].id.as_str(), "v2-conv");
    assert_eq!(convs[0].project_id, None);

    // 3. Project CRUD + project_files + FTS5 lexical RAG chunks.
    let pid = ProjectId::new("proj-1");
    let proj = ProjectRecord {
        id: pid.clone(),
        name: "Kestrel Core".into(),
        goal: "Zero-latency native AI".into(),
        instructions: "Write idiomatic Rust.".into(),
        root_dir: Some("/tmp/repo".into()),
        default_provider_id: None,
        default_model_id: None,
        archived: false,
        created_at: 100,
        updated_at: 100,
    };
    store.upsert_project(proj.clone()).await.unwrap();
    assert_eq!(store.list_projects(true).await.unwrap(), vec![proj]);

    let fid = ProjectFileId::new("pf-1");
    store
        .add_project_file(
            ProjectFileRecord {
                id: fid.clone(),
                project_id: pid.clone(),
                filename: "design.md".into(),
                mime_type: "text/markdown".into(),
                size_bytes: 64,
                sha256: "abc123".into(),
                rel_path: "blobs/abc123".into(),
                created_at: 200,
            },
            vec![
                "Kestrel uses WAL mode and FTS5 for instant search.".into(),
                "Dynamic context budgets keep 4B models sharp.".into(),
            ],
        )
        .await
        .unwrap();

    let hits = store
        .search_project_chunks(&pid, "FTS5 instant", 5)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].filename, "design.md");
    assert!(hits[0].content.contains("FTS5"));

    // 4. Bind a conversation to the project, then delete project -> conversation detached (not deleted) & chunks purged!
    let bound_conv = ConversationRecord {
        id: ConversationId::new("conv-in-proj"),
        title: "Bound Chat".into(),
        project_id: Some(pid.clone()),
        provider_id: None,
        model_id: None,
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 300,
        updated_at: 300,
    };
    store.create_conversation(bound_conv).await.unwrap();

    // 5. Persist an active running job, shut down, reopen -> orphan recovery marks it cancelled!
    let job = BackgroundJobRecord {
        id: BackgroundJobId::new("job-orphan"),
        project_id: Some(pid.clone()),
        conversation_id: None,
        kind: "index_project_file".into(),
        title: "Indexing large spec".into(),
        status: BackgroundJobStatus::Running,
        progress: 0.5,
        summary: "Running…".into(),
        error_message: None,
        checkpoint_json: json!({"step": 1}),
        created_at: 400,
        updated_at: 400,
        completed_at: None,
    };
    store.upsert_job(job).await.unwrap();
    store.shutdown().await.unwrap();

    let reopened = SqliteStore::open(db_path.clone()).unwrap();
    let jobs = reopened.list_jobs(10).await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, BackgroundJobStatus::Cancelled);

    reopened.delete_project(&pid).await.unwrap();
    let detached = reopened
        .get_conversation(&ConversationId::new("conv-in-proj"))
        .await
        .unwrap()
        .expect("conversation must survive project deletion");
    assert_eq!(detached.project_id, None);
    assert!(
        reopened
            .search_project_chunks(&pid, "FTS5", 5)
            .await
            .unwrap()
            .is_empty()
    );

    reopened.shutdown().await.unwrap();

    let conn = Connection::open(&db_path).unwrap();
    let max_version: u32 = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(max_version, CURRENT_DB_SCHEMA_VERSION);
    assert_eq!(CURRENT_DB_SCHEMA_VERSION, 3);
}
