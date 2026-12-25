//! SQLite schema migrations, PRAGMA hardening, FTS5 verification, and crash recovery.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kestrel_core::error::StorageError;
use rusqlite::Connection;

/// Current SQLite schema version supported by this build.
pub const CURRENT_DB_SCHEMA_VERSION: u32 = 15;

const MIGRATION_V1_SQL: &str = r#"
CREATE TABLE providers (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_prefix TEXT NOT NULL DEFAULT '/v1',
    enabled INTEGER NOT NULL DEFAULT 1,
    api_key_ref TEXT,
    config_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE assistants (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    system_prompt TEXT NOT NULL DEFAULT '',
    default_provider_id TEXT,
    default_model_id TEXT,
    params_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE conversations (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    provider_id TEXT,
    model_id TEXT,
    assistant_id TEXT,
    active_leaf_message_id TEXT,
    system_prompt TEXT NOT NULL DEFAULT '',
    params_json TEXT NOT NULL DEFAULT '{}',
    archived INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_conversations_updated ON conversations(updated_at DESC);

CREATE TABLE messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    parent_id TEXT REFERENCES messages(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK(role IN ('system', 'user', 'assistant', 'tool')),
    content TEXT NOT NULL DEFAULT '',
    reasoning TEXT,
    status TEXT NOT NULL CHECK(status IN ('pending', 'streaming', 'completed', 'stopped', 'error')),
    provider_id TEXT,
    model_id TEXT,
    error_code TEXT,
    error_message TEXT,
    prompt_tokens INTEGER,
    completion_tokens INTEGER,
    tokens_per_second REAL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    completed_at INTEGER
);
CREATE INDEX idx_messages_conv_created ON messages(conversation_id, created_at ASC);
CREATE INDEX idx_messages_parent ON messages(parent_id);

CREATE TABLE attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE model_metadata_cache (
    provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    recipe TEXT,
    size_bytes INTEGER,
    downloaded INTEGER NOT NULL DEFAULT 0,
    capabilities_json TEXT NOT NULL DEFAULT '{}',
    options_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (provider_id, model_id)
);

CREATE TABLE model_user_settings (
    provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    sampling_params_json TEXT NOT NULL DEFAULT '{}',
    capability_overrides_json TEXT NOT NULL DEFAULT '{}',
    context_length_override INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (provider_id, model_id)
);

CREATE VIRTUAL TABLE search_fts USING fts5(
    conversation_id UNINDEXED,
    message_id UNINDEXED,
    title,
    content
);
"#;

const MIGRATION_V2_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_servers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    command TEXT NOT NULL,
    args_json TEXT NOT NULL DEFAULT '[]',
    env_json TEXT NOT NULL DEFAULT '{}',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

const MIGRATION_V3_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    goal TEXT NOT NULL DEFAULT '',
    instructions TEXT NOT NULL DEFAULT '',
    root_dir TEXT,
    default_provider_id TEXT,
    default_model_id TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

ALTER TABLE conversations ADD COLUMN project_id TEXT REFERENCES projects(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_conversations_project ON conversations(project_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS project_files (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_project_files_project ON project_files(project_id, created_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS project_chunks_fts USING fts5(
    project_id UNINDEXED,
    file_id UNINDEXED,
    filename,
    chunk_index UNINDEXED,
    sha256 UNINDEXED,
    content
);

CREATE TABLE IF NOT EXISTS background_jobs (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    conversation_id TEXT REFERENCES conversations(id) ON DELETE SET NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('queued', 'running', 'completed', 'cancelled', 'failed')),
    progress REAL NOT NULL DEFAULT 0.0,
    summary TEXT NOT NULL DEFAULT '',
    error_message TEXT,
    checkpoint_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    completed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_background_jobs_updated ON background_jobs(updated_at DESC);
"#;

const MIGRATION_V4_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS skill_states (
    skill_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS prompt_templates (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL,
    variables_json TEXT NOT NULL DEFAULT '[]',
    skill_slug TEXT,
    assistant_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_prompt_templates_updated ON prompt_templates(updated_at DESC);
"#;

const MIGRATION_V5_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS goal_contracts (
    id TEXT PRIMARY KEY,
    conversation_id TEXT REFERENCES conversations(id) ON DELETE CASCADE,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    objective TEXT NOT NULL,
    state_kind TEXT NOT NULL,
    plan_mode INTEGER NOT NULL DEFAULT 0,
    contract_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_goal_contracts_conversation
    ON goal_contracts(conversation_id)
    WHERE conversation_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_goal_contracts_project
    ON goal_contracts(project_id, updated_at DESC);
"#;

const MIGRATION_V6_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS agent_activity_events (
    event_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    session_id TEXT REFERENCES conversations(id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL,
    timestamp INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    UNIQUE(task_id, sequence)
);
CREATE INDEX IF NOT EXISTS idx_agent_activity_session
    ON agent_activity_events(session_id, timestamp ASC, sequence ASC);
CREATE INDEX IF NOT EXISTS idx_agent_activity_task
    ON agent_activity_events(task_id, sequence ASC);
"#;

const MIGRATION_V7_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS resources (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    session_id TEXT REFERENCES conversations(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    rel_path TEXT,
    storage_key TEXT,
    mime_type TEXT,
    size_bytes INTEGER,
    resource_type TEXT NOT NULL,
    origin TEXT NOT NULL,
    lifecycle TEXT NOT NULL,
    staged_edit_id TEXT,
    task_id TEXT,
    version INTEGER NOT NULL DEFAULT 1,
    resource_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_resources_session
    ON resources(session_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_resources_project
    ON resources(project_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS message_resources (
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    resource_id TEXT NOT NULL REFERENCES resources(id) ON DELETE CASCADE,
    presentation TEXT NOT NULL,
    block_index INTEGER NOT NULL,
    PRIMARY KEY(message_id, resource_id, block_index)
);
CREATE INDEX IF NOT EXISTS idx_message_resources_resource
    ON message_resources(resource_id);

CREATE TABLE IF NOT EXISTS execution_plans (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    session_id TEXT REFERENCES conversations(id) ON DELETE CASCADE,
    goal_contract_id TEXT,
    revision INTEGER NOT NULL,
    approved_revision INTEGER,
    state TEXT NOT NULL,
    plan_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_execution_plans_session
    ON execution_plans(session_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS plan_revisions (
    plan_id TEXT NOT NULL REFERENCES execution_plans(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    summary TEXT NOT NULL,
    material_change INTEGER NOT NULL DEFAULT 0,
    snapshot_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(plan_id, revision)
);
"#;

const MIGRATION_V8_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS vector_entries (
    id TEXT PRIMARY KEY,
    scope_key TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    model_id TEXT NOT NULL,
    dims INTEGER NOT NULL,
    embedding BLOB NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_vector_entries_scope_model
    ON vector_entries(scope_key, model_id);
CREATE INDEX IF NOT EXISTS idx_vector_entries_doc_model
    ON vector_entries(id, model_id);

CREATE TABLE IF NOT EXISTS embedding_cache (
    content_sha256 TEXT NOT NULL,
    model_id TEXT NOT NULL,
    dims INTEGER NOT NULL,
    embedding BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(content_sha256, model_id)
);
"#;

const MIGRATION_V9_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS working_memory_states (
    conversation_id TEXT PRIMARY KEY REFERENCES conversations(id) ON DELETE CASCADE,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    revision INTEGER NOT NULL,
    state_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS skill_execution_stats (
    skill_slug TEXT PRIMARY KEY,
    samples INTEGER NOT NULL DEFAULT 0,
    successes INTEGER NOT NULL DEFAULT 0,
    total_token_overhead INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS execution_patterns (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    task_type TEXT NOT NULL,
    pattern_json TEXT NOT NULL,
    verified INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_execution_patterns_project
    ON execution_patterns(project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS failure_patterns (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    category TEXT NOT NULL,
    signature TEXT NOT NULL,
    pattern_json TEXT NOT NULL,
    verified INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_failure_patterns_project_expiry
    ON failure_patterns(project_id, expires_at DESC);
"#;

const MIGRATION_V10_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS project_file_versions (
    version_id TEXT PRIMARY KEY,
    resource_id TEXT NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT REFERENCES conversations(id) ON DELETE SET NULL,
    original_filename TEXT NOT NULL,
    stored_path TEXT NOT NULL,
    mime_type TEXT,
    category TEXT NOT NULL,
    version_number INTEGER NOT NULL DEFAULT 1,
    originating_task_id TEXT,
    parent_version_id TEXT,
    change_description TEXT NOT NULL DEFAULT '',
    validation_status TEXT NOT NULL DEFAULT 'pending',
    acceptance_status TEXT NOT NULL DEFAULT 'pending',
    lifecycle_stage TEXT NOT NULL DEFAULT 'generated',
    content_sha256 TEXT NOT NULL DEFAULT '',
    provenance_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_project_file_versions_project
    ON project_file_versions(project_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_project_file_versions_resource
    ON project_file_versions(resource_id, version_number DESC);
CREATE INDEX IF NOT EXISTS idx_project_file_versions_session
    ON project_file_versions(session_id, created_at DESC);
"#;

const MIGRATION_V11_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS permission_audit_log (
    id TEXT PRIMARY KEY,
    timestamp INTEGER NOT NULL,
    project_id TEXT,
    conversation_id TEXT,
    approval_mode TEXT NOT NULL,
    category TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    target_resource TEXT,
    outcome TEXT NOT NULL,
    source TEXT NOT NULL,
    risk_level TEXT NOT NULL,
    binding_hash TEXT NOT NULL,
    reason TEXT NOT NULL,
    event_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_permission_audit_project
    ON permission_audit_log(project_id, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_permission_audit_session
    ON permission_audit_log(conversation_id, timestamp DESC);
CREATE INDEX IF NOT EXISTS idx_permission_audit_time
    ON permission_audit_log(timestamp DESC);

CREATE TABLE IF NOT EXISTS staged_edits (
    id TEXT PRIMARY KEY,
    project_id TEXT,
    conversation_id TEXT,
    rel_path TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    edit_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_staged_edits_project
    ON staged_edits(project_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_staged_edits_status
    ON staged_edits(status, created_at DESC);
"#;

const MIGRATION_V12_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS learn_source_scopes (
    plan_id TEXT PRIMARY KEY,
    locked INTEGER NOT NULL DEFAULT 1,
    sources_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS learn_progress (
    plan_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    node_kind TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    hints_used INTEGER NOT NULL DEFAULT 0,
    mastery_state TEXT NOT NULL,
    last_verified_at INTEGER,
    source_refs_json TEXT NOT NULL,
    PRIMARY KEY (plan_id, task_id)
);

CREATE TABLE IF NOT EXISTS learn_flashcards (
    id TEXT PRIMARY KEY,
    plan_id TEXT NOT NULL,
    due_at INTEGER NOT NULL,
    card_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_learn_flashcards_plan_due
    ON learn_flashcards(plan_id, due_at ASC);
"#;

const MIGRATION_V14_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS research_sessions (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    conversation_id TEXT REFERENCES conversations(id) ON DELETE SET NULL,
    job_id TEXT,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    topic TEXT NOT NULL,
    status TEXT NOT NULL,
    current_stage TEXT NOT NULL,
    retrieval_mode TEXT NOT NULL DEFAULT 'fts5_only',
    sub_queries_json TEXT NOT NULL DEFAULT '[]',
    executed_queries_json TEXT NOT NULL DEFAULT '[]',
    pending_urls_json TEXT NOT NULL DEFAULT '[]',
    budget_json TEXT NOT NULL DEFAULT '{}',
    budget_used_json TEXT NOT NULL DEFAULT '{}',
    report_markdown TEXT NOT NULL DEFAULT '',
    report_artifact_version_id TEXT,
    summary_json TEXT NOT NULL DEFAULT '{}',
    error_message TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    completed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_research_sessions_project_updated
    ON research_sessions(project_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS research_sources (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES research_sessions(id) ON DELETE CASCADE,
    url TEXT NOT NULL,
    final_url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    snippet TEXT NOT NULL DEFAULT '',
    query TEXT NOT NULL DEFAULT '',
    content_sha256 TEXT NOT NULL DEFAULT '',
    extracted_text TEXT NOT NULL DEFAULT '',
    truncated INTEGER NOT NULL DEFAULT 0,
    claims_extracted INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL,
    UNIQUE(session_id, url)
);
CREATE INDEX IF NOT EXISTS idx_research_sources_session
    ON research_sources(session_id, fetched_at ASC);

CREATE TABLE IF NOT EXISTS research_claims (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES research_sessions(id) ON DELETE CASCADE,
    claim_text TEXT NOT NULL,
    verification_status TEXT NOT NULL,
    confidence TEXT NOT NULL,
    citations_json TEXT NOT NULL DEFAULT '[]',
    contradicting_source_ids_json TEXT NOT NULL DEFAULT '[]',
    notes TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_research_claims_session
    ON research_claims(session_id, verification_status);

CREATE VIRTUAL TABLE IF NOT EXISTS research_chunks_fts USING fts5(
    session_id UNINDEXED,
    source_id UNINDEXED,
    url UNINDEXED,
    title,
    content
);
"#;

const MIGRATION_V13_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS memories (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    source_ref TEXT NOT NULL,
    evidence_ref_json TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    conflict_group_id TEXT,
    expires_at INTEGER,
    access_count INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memories_scope_pinned_updated
    ON memories(project_id, kind, pinned, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_memories_sha256
    ON memories(content_sha256);

CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
    id UNINDEXED,
    title,
    content,
    source_ref,
    content='memories',
    content_rowid='rowid'
);
CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
    INSERT INTO memories_fts(rowid, id, title, content, source_ref)
    VALUES (new.rowid, new.id, new.title, new.content, new.source_ref);
END;
CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, id, title, content, source_ref)
    VALUES ('delete', old.rowid, old.id, old.title, old.content, old.source_ref);
END;
CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, id, title, content, source_ref)
    VALUES ('delete', old.rowid, old.id, old.title, old.content, old.source_ref);
    INSERT INTO memories_fts(rowid, id, title, content, source_ref)
    VALUES (new.rowid, new.id, new.title, new.content, new.source_ref);
END;

CREATE TABLE IF NOT EXISTS decision_history (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    rationale TEXT NOT NULL,
    status TEXT NOT NULL,
    superseded_by TEXT,
    source_ref TEXT NOT NULL,
    evidence_ref_json TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_decision_history_project_status
    ON decision_history(project_id, status, updated_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS decision_history_fts USING fts5(
    id UNINDEXED,
    title,
    summary,
    rationale,
    content='decision_history',
    content_rowid='rowid'
);
CREATE TRIGGER IF NOT EXISTS decision_history_ai AFTER INSERT ON decision_history BEGIN
    INSERT INTO decision_history_fts(rowid, id, title, summary, rationale)
    VALUES (new.rowid, new.id, new.title, new.summary, new.rationale);
END;
CREATE TRIGGER IF NOT EXISTS decision_history_ad AFTER DELETE ON decision_history BEGIN
    INSERT INTO decision_history_fts(decision_history_fts, rowid, id, title, summary, rationale)
    VALUES ('delete', old.rowid, old.id, old.title, old.summary, old.rationale);
END;
CREATE TRIGGER IF NOT EXISTS decision_history_au AFTER UPDATE ON decision_history BEGIN
    INSERT INTO decision_history_fts(decision_history_fts, rowid, id, title, summary, rationale)
    VALUES ('delete', old.rowid, old.id, old.title, old.summary, old.rationale);
    INSERT INTO decision_history_fts(rowid, id, title, summary, rationale)
    VALUES (new.rowid, new.id, new.title, new.summary, new.rationale);
END;

CREATE TABLE IF NOT EXISTS dismissed_memory_conflicts (
    pair_key TEXT PRIMARY KEY,
    dismissed_at INTEGER NOT NULL
);
"#;

const MIGRATION_V15_SQL: &str = r#"
ALTER TABLE memories ADD COLUMN category TEXT NOT NULL DEFAULT 'project_context';
ALTER TABLE memories ADD COLUMN origin TEXT NOT NULL DEFAULT 'explicit';
ALTER TABLE memories ADD COLUMN durability TEXT NOT NULL DEFAULT 'permanent';
ALTER TABLE memories ADD COLUMN confidence REAL NOT NULL DEFAULT 1.0;
ALTER TABLE memories ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;
ALTER TABLE memories ADD COLUMN source_observation_ids_json TEXT NOT NULL DEFAULT '[]';

UPDATE memories
SET category = 'preference'
WHERE kind = 'global' AND category = 'project_context';

UPDATE memories
SET durability = 'expirable'
WHERE expires_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS memory_observations (
    id TEXT PRIMARY KEY,
    event_type TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    project_id TEXT REFERENCES projects(id) ON DELETE CASCADE,
    session_id TEXT,
    source_ref TEXT NOT NULL,
    sanitized_content TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'pending',
    worker_id TEXT,
    processing_started_at INTEGER,
    lease_expires_at INTEGER,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    processed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_memory_observations_status_lease
    ON memory_observations(status, lease_expires_at, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_memory_observations_scope_session
    ON memory_observations(project_id, session_id, status);
CREATE UNIQUE INDEX IF NOT EXISTS idx_memory_observations_idempotency
    ON memory_observations(event_type, COALESCE(session_id, ''), content_sha256);
"#;

pub(crate) fn map_db_err(err: rusqlite::Error) -> StorageError {
    StorageError::Database(err.to_string())
}

pub(crate) fn verify_fts5_flag(enabled: i64) -> Result<(), StorageError> {
    if enabled == 0 {
        return Err(StorageError::Fts5Unavailable);
    }
    Ok(())
}

/// Applies required PRAGMAs, verifies FTS5 support, executes transactional v1 DDL,
/// and transitions orphaned `streaming`/`pending` messages to `stopped`.
pub(crate) fn initialize_connection(
    conn: &mut Connection,
    is_file_db: bool,
) -> Result<(), StorageError> {
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(map_db_err)?;

    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(map_db_err)?;
    if is_file_db && !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::Database(format!(
            "expected WAL journal_mode for file database, got '{journal_mode}'"
        )));
    }

    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")
        .map_err(map_db_err)?;

    let fts5_flag: i64 = conn
        .query_row(
            "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| StorageError::Fts5Unavailable)?;
    verify_fts5_flag(fts5_flag)?;

    run_migrations(conn)?;
    recover_orphaned_streams(conn)?;

    Ok(())
}

fn run_migrations(conn: &mut Connection) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )
    .map_err(map_db_err)?;

    let current_version: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(map_db_err)?;

    if current_version < 0 {
        return Err(StorageError::Database(format!(
            "invalid negative schema_migrations version: {current_version}"
        )));
    }

    if current_version > i64::from(CURRENT_DB_SCHEMA_VERSION) {
        return Err(StorageError::UnsupportedSchemaVersion {
            found: u32::try_from(current_version).unwrap_or(u32::MAX),
            supported: CURRENT_DB_SCHEMA_VERSION,
        });
    }

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let applied_at = i64::try_from(now_secs).unwrap_or(i64::MAX);

    if current_version < 1 {
        tx.execute_batch(MIGRATION_V1_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 2 {
        tx.execute_batch(MIGRATION_V2_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 3 {
        tx.execute_batch(MIGRATION_V3_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (3, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 4 {
        tx.execute_batch(MIGRATION_V4_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (4, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 5 {
        tx.execute_batch(MIGRATION_V5_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (5, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 6 {
        tx.execute_batch(MIGRATION_V6_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (6, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 7 {
        tx.execute_batch(MIGRATION_V7_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (7, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 8 {
        tx.execute_batch(MIGRATION_V8_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (8, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 9 {
        tx.execute_batch(MIGRATION_V9_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (9, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 10 {
        tx.execute_batch(MIGRATION_V10_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (10, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 11 {
        tx.execute_batch(MIGRATION_V11_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (11, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 12 {
        tx.execute_batch(MIGRATION_V12_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (12, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 13 {
        tx.execute_batch(MIGRATION_V13_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (13, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 14 {
        tx.execute_batch(MIGRATION_V14_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (14, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    if current_version < 15 {
        tx.execute_batch(MIGRATION_V15_SQL).map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (15, ?1)",
            [applied_at],
        )
        .map_err(map_db_err)?;
    }

    tx.commit().map_err(map_db_err)?;
    Ok(())
}

fn recover_orphaned_streams(conn: &mut Connection) -> Result<(), StorageError> {
    let tx = conn.transaction().map_err(map_db_err)?;
    let orphaned: Vec<(String, String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, conversation_id, content
                 FROM messages
                 WHERE status IN ('streaming', 'pending')",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)?
    };

    let recovered = if orphaned.is_empty() {
        0
    } else {
        let updated = tx
            .execute(
                "UPDATE messages SET status = 'stopped' WHERE status IN ('streaming', 'pending')",
                [],
            )
            .map_err(map_db_err)?;
        for (message_id, conversation_id, content) in &orphaned {
            tx.execute(
                "DELETE FROM search_fts WHERE conversation_id = ?1 AND message_id = ?2",
                [conversation_id.as_str(), message_id.as_str()],
            )
            .map_err(map_db_err)?;
            tx.execute(
                "INSERT INTO search_fts (conversation_id, message_id, title, content)
                 VALUES (?1, ?2, '', ?3)",
                [
                    conversation_id.as_str(),
                    message_id.as_str(),
                    content.as_str(),
                ],
            )
            .map_err(map_db_err)?;
        }
        updated
    };
    let _ = tx.execute(
        "UPDATE background_jobs
         SET status = 'cancelled', summary = 'Interrupted by previous shutdown'
         WHERE status IN ('queued', 'running')",
        [],
    );

    // Recover orphaned active agent activity tasks so no persisted task ever appears
    // actively running after an application restart.
    let orphaned_tasks: Vec<(String, Option<String>, i64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT task_id, MAX(session_id), MAX(sequence)
                 FROM agent_activity_events
                 GROUP BY task_id
                 HAVING SUM(CASE WHEN event_type IN ('agent_completed', 'agent_failed', 'agent_cancelled') THEN 1 ELSE 0 END) = 0",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)?
    };
    if !orphaned_tasks.is_empty() {
        let now_ms = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(i64::MAX);
        let cancel_payload = serde_json::json!({
            "kind": "agent_cancelled",
            "reason": "Interrupted by previous shutdown",
            "interrupted_by_restart": true,
        })
        .to_string();
        for (idx, (task_id, session_id, max_seq)) in orphaned_tasks.iter().enumerate() {
            let event_id = format!("recovered_{task_id}_{idx}");
            let next_seq = max_seq.saturating_add(1);
            let _ = tx.execute(
                "INSERT OR IGNORE INTO agent_activity_events (
                    event_id, task_id, session_id, sequence, timestamp, event_type, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'agent_cancelled', ?6)",
                rusqlite::params![
                    event_id,
                    task_id,
                    session_id.as_deref(),
                    next_seq,
                    now_ms,
                    cancel_payload,
                ],
            );
        }
    }

    // Recover orphaned in-progress execution plans on startup so interrupted plans are never
    // presented as actively running and must pass safe checkpoint recovery before resuming.
    let orphaned_plans: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, plan_json FROM execution_plans WHERE state IN ('planning', 'executing')",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(map_db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(map_db_err)?
    };
    for (plan_id, raw_json) in orphaned_plans {
        if let Ok(mut plan) =
            serde_json::from_str::<kestrel_core::plan_mode::ExecutionPlan>(&raw_json)
        {
            kestrel_core::plan_mode::PlanManager::mark_recovered_interrupted(&mut plan);
            if let Ok(updated_json) = serde_json::to_string(&plan) {
                let _ = tx.execute(
                    "UPDATE execution_plans SET state = 'interrupted', plan_json = ?1, updated_at = ?2 WHERE id = ?3",
                    rusqlite::params![updated_json, plan.updated_at, plan_id],
                );
            }
        }
    }
    tx.commit().map_err(map_db_err)?;

    if recovered > 0 {
        tracing::warn!(
            recovered,
            "recovered orphaned streaming/pending messages to stopped on startup"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn verify_fts5_flag_rejects_zero_and_accepts_non_zero() {
        assert!(matches!(
            verify_fts5_flag(0),
            Err(StorageError::Fts5Unavailable)
        ));
        assert!(verify_fts5_flag(1).is_ok());
    }

    #[test]
    fn rejects_future_database_schema_version() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("future.db");
        let mut conn = Connection::open(&db_path).unwrap();
        initialize_connection(&mut conn, true).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (99, 1700000000)",
            [],
        )
        .unwrap();
        drop(conn);

        let mut reopened = Connection::open(&db_path).unwrap();
        let err = initialize_connection(&mut reopened, true).unwrap_err();
        assert_eq!(
            err,
            StorageError::UnsupportedSchemaVersion {
                found: 99,
                supported: CURRENT_DB_SCHEMA_VERSION
            }
        );
    }

    #[test]
    fn enables_wal_and_foreign_keys_pragmas() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("pragmas.db");
        let mut conn = Connection::open(&db_path).unwrap();
        initialize_connection(&mut conn, true).unwrap();

        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        let foreign_keys: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        let fts5: i64 = conn
            .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
                r.get(0)
            })
            .unwrap();

        assert!(journal_mode.eq_ignore_ascii_case("wal"));
        assert_eq!(foreign_keys, 1);
        assert_ne!(fts5, 0);
    }

    #[test]
    fn initialize_connection_configures_busy_timeout_before_wal_pragma() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("busy.db");

        let lock_conn = Connection::open(&db_path).unwrap();
        lock_conn
            .execute_batch(
                "CREATE TABLE lock_test (id INTEGER PRIMARY KEY);
                 BEGIN EXCLUSIVE;
                 INSERT INTO lock_test (id) VALUES (1);",
            )
            .unwrap();

        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            lock_conn.execute_batch("COMMIT;").unwrap();
        });

        let mut conn = Connection::open(&db_path).unwrap();
        // Simulate a connection opened without rusqlite's implicit default busy_timeout.
        conn.busy_timeout(Duration::ZERO).unwrap();
        initialize_connection(&mut conn, true).expect(
            "initialize_connection should wait via busy_timeout before PRAGMA journal_mode = WAL",
        );

        let busy_timeout_ms: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(busy_timeout_ms, 5000);

        releaser.join().unwrap();
    }
}
