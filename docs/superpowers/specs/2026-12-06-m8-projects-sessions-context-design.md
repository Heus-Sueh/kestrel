# M8 — Projects, Sessions, Context Engine & Background Jobs Design Specification

**Date:** 2026-12-06  
**Branch:** `feat/m8-projects-sessions-context`  
**Status:** Active Implementation

## 1. Goal

Transform Kestrel from single-stream conversations into a **project-scoped workspace** with:
1. **Projects & Independent Context:** named projects with `goal`, `instructions`, optional `root_dir`, optional default provider/model, archive/rename/delete, and isolated conversation lists.
2. **Shared Project Files & Lexical RAG:** content-addressed project files (`blobs/<sha256>`) indexed into SQLite FTS5 chunks (`project_chunks_fts`) and automatically retrieved into project chat turns with SHA-256 prompt deduplication.
3. **Tabbed Sessions & Response Forking:** open multiple conversations in tabs per project (`SessionTabs`) and fork any persisted message into a new independent session (`ForkConversationFromMessage`) preserving ancestry without mutating the source thread.
4. **Background Jobs:** cancellable off-UI-thread `JobRunner` persisted in SQLite (`background_jobs`) with progress reporting, startup orphan recovery, and clean shutdown drain.
5. **Context Engine (`kestrel-core::context`):** Dynamic Context Budget, Context Pruning (historical oversized tool outputs), Prompt Deduplication, Selective History Retrieval, and Context Compression so 4B–14B local models stay fast and accurate within real model context limits.

## 2. Schema Migration (`v2 -> v3`)

- Forward-only transactional migration in `crates/storage/src/migrations.rs` (`CURRENT_DB_SCHEMA_VERSION = 3`):
  - `projects` table
  - `ALTER TABLE conversations ADD COLUMN project_id TEXT REFERENCES projects(id) ON DELETE SET NULL` + index `idx_conversations_project`
  - `project_files` table (`ON DELETE CASCADE` from `projects`)
  - `project_chunks_fts` (`USING fts5(project_id UNINDEXED, file_id UNINDEXED, filename, chunk_index UNINDEXED, sha256 UNINDEXED, content)`)
  - `background_jobs` table
- On startup, orphaned `queued`/`running` jobs transition cleanly to `cancelled`.

## 3. Precedence & Isolation Invariants

- **System prompt precedence:** `Conversation.system_prompt` > `Project.instructions (+ Project.goal)` > `Assistant.system_prompt` > `AppSettings.default_system_prompt`.
- **Shared project RAG:** only conversations bound to `project_id` query `project_chunks_fts` for that `project_id`. Temporary chats never write to SQLite or leak across projects.
- **Zero UI I/O & 0 idle repaints:** UI renders cached project/tab/job state and dispatches `AppCommand`s only.
