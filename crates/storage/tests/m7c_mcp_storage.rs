use std::collections::BTreeMap;

use kestrel_core::domain::{McpServerConfig, McpServerId};
use kestrel_core::ports::storage::{ConversationRepository, McpServerRepository};
use kestrel_storage::SqliteStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use rusqlite::Connection;
use tempfile::tempdir;

#[tokio::test]
async fn m7c_sqlite_upgrades_v1_database_to_v2_and_persists_mcp_servers() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy_v1.db");

    // 1. Seed a realistic v1 database (no mcp_servers table, schema_migrations = [1]).
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, 1700000000);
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
             CREATE VIRTUAL TABLE search_fts USING fts5(conversation_id UNINDEXED, message_id UNINDEXED, title, content);
             INSERT INTO conversations (id, title, created_at, updated_at) VALUES ('v1-conv', 'Legacy Chat', 100, 100);",
        )
        .unwrap();
    }

    // 2. Open via SqliteStore -> forward migrates v1 -> v2 without losing v1 data.
    let store = SqliteStore::open(db_path.clone()).expect("v1 -> v2 upgrade should succeed");
    let convs = store.list_conversations().await.unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].id.as_str(), "v1-conv");

    // 3. Full McpServerRepository CRUD round-trip.
    assert!(store.list_mcp_servers().await.unwrap().is_empty());

    let mut env = BTreeMap::new();
    env.insert("API_TOKEN".to_owned(), "env:MY_API_TOKEN".to_owned());
    let mut srv = McpServerConfig {
        id: McpServerId::new("mcp-fs"),
        name: "Filesystem".to_owned(),
        command: "npx".to_owned(),
        args: vec![
            "-y".into(),
            "@modelcontextprotocol/server-filesystem".into(),
        ],
        env,
        enabled: true,
        created_at: 1000,
        updated_at: 1000,
    };
    store.upsert_mcp_server(srv.clone()).await.unwrap();

    let listed = store.list_mcp_servers().await.unwrap();
    assert_eq!(listed, vec![srv.clone()]);

    // Update in place
    srv.name = "Filesystem RO".to_owned();
    srv.enabled = false;
    srv.updated_at = 2000;
    store.upsert_mcp_server(srv.clone()).await.unwrap();

    let listed2 = store.list_mcp_servers().await.unwrap();
    assert_eq!(listed2.len(), 1);
    assert_eq!(listed2[0].name, "Filesystem RO");
    assert!(!listed2[0].enabled);

    // Delete
    store.delete_mcp_server(&srv.id).await.unwrap();
    assert!(store.list_mcp_servers().await.unwrap().is_empty());

    store.shutdown().await.unwrap();

    // Verify schema_migrations reached CURRENT_DB_SCHEMA_VERSION (2).
    let conn = Connection::open(&db_path).unwrap();
    let max_version: u32 = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(max_version, CURRENT_DB_SCHEMA_VERSION);
    assert_eq!(CURRENT_DB_SCHEMA_VERSION, 2);
}
