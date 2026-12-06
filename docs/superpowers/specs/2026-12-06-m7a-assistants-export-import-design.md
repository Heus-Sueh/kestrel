# M7a Design Spec — Assistant Profiles & Conversation Export/Import

**Date:** 2026-12-06  
**Milestone:** `M7a` (first sequential sub-milestone of `M7 — Advanced Capabilities`)  
**Branch:** `feat/m7a-assistants-export-import`

## 1. Goals & Non-Goals

### Goals
1. **Reusable Assistant Profiles:** Named assistants backed by the existing SQLite `assistants` table (`MIGRATION_V1_SQL`, zero schema bump), storing `name`, `description`, `system_prompt`, optional default `(provider_id, model_id)`, and `SamplingParams`.
2. **Deterministic Sampling & System Prompt Precedence:**
   `Conversation explicit override > Bound Assistant profile > Per-model user settings > App inference defaults`.
3. **Trait-Based Conversation Export & Backup Restore:**
   - Open `ConversationExporter` trait in `kestrel-core` with built-in **Markdown** (active branch, readable transcript with optional reasoning details and stats) and **JSON** (versioned `schema_version = 1` lossless full message-tree export preserving `parent_id`, `active_leaf_message_id`, `assistant_id`, branches, and optional assistant profiles).
   - Full workspace backup export (`ExportAllBackup`) exporting all persisted conversations (full trees) + assistant profiles into one versioned JSON bundle — **strictly excluding secrets/API keys and ephemeral chats**.
   - Atomic backup/conversation import (`ImportBackupFromPath` & `ImportBackupJson`) with schema validation, conflict-safe ID remapping when IDs already exist (preserving parent/leaf links and assistant links cleanly), atomic SQLite persistence, and automatic SQLite FTS5 indexing.
4. **Native Zero-Bloat UI (`fastframe-ui` + `fastframe-icons`):**
   - Sidebar `Assistants` section (`Icon::Assistants`) with create/edit/delete CRUD (`fastframe_ui::Dialog` destructive confirmation) and one-click **"Start Chat"** launcher.
   - Assistant picker on Home / New Chat and Chat header/Params drawer (lazy model prefill — never auto-loads a model).
   - Export controls in Chat header (`Export` popover/bar: copy Markdown/JSON to clipboard or save to `<data_dir>/exports/<slug>-<ts>.{md,json}`) and Backup Export / Import card in `Settings → General` (with "Open Exports Folder" reusing `on_open_folder`).

### Non-Goals (Deferred to M7b–M7d)
- Multimodal/image attachments (`M7b`)
- MCP Client & Tool Calling (`M7c`)
- Standalone headless CLI binary (`M7d`)
- Heavy C-FFI file picker crates (`gtk-sys`/`rfd`)

## 2. Architecture & Crate Boundaries

- **`crates/core` (`kestrel-core`):**
  - `domain.rs`: `AssistantId`, `AssistantProfile`, `ExportFormat` (`Markdown`, `Json`), `ExportedConversation`, `KestrelBackupV1` (`schema_version = 1`, zero secret fields), `ImportSummary`.
  - `ports/storage.rs`:
    - `AssistantRepository` port (`list_assistants`, `get_assistant`, `upsert_assistant`, `delete_assistant`).
    - `ConversationRepository::list_all_messages(conversation_id)` (for lossless full-tree export) and `import_bundle(...)` (atomic conversation + message tree + FTS5 + assistant restore).
  - `export.rs`: `ConversationExporter` trait + `MarkdownExporter` + `JsonExporter` + backup serializer/validator (`parse_and_validate_backup`, deterministic ID remapping when target IDs already exist, secret-free guarantee).
  - `runtime.rs`:
    - Wire `assistants: Arc<dyn AssistantRepository>` into `AppCoreDeps` (default in-memory fake for existing headless tests if convenient or explicit wiring across all callers).
    - Commands: `UpsertAssistant`, `DeleteAssistant`, `SetConversationAssistant`, `ExportConversation`, `ExportAllBackup`, `ImportBackupFromPath`, `ImportBackupJson`.
    - Events: `AssistantsUpdated`, `ConversationExported`, `BackupExported`, `BackupImported`.
    - Deleting an assistant clears `conversations.assistant_id` on affected conversations without deleting conversation history.
- **`crates/storage` (`kestrel-storage`):**
  - Implement `AssistantRepository` on `SqliteStore` using the existing `assistants` table.
  - Implement `list_all_messages` and atomic transactional `import_bundle` (with FTS5 sync and `ON DELETE` / `assistant_id` clearing on assistant delete).
  - Atomic file write helper (`write_export_file_atomic`) and size-bounded UTF-8 reader (`read_import_file`, max 32 MiB) for disk exports/imports on the background runtime (never on UI thread).
- **`crates/ui-egui` (`kestrel-ui`):**
  - Pure view state & passive views: `assistants_view.rs`, chat header assistant selector + export actions (`Copy Markdown`, `Copy JSON`, `Save Markdown`, `Save JSON`), `Settings → General` Backup & Import card (export all to file, import from file path or pasted JSON, "Open Exports Folder").
  - `Icon::Assistants` (`lucide "bot"`) + `Icon::Export` (`lucide "download"`) in `icons.rs`.
  - Zero filesystem I/O inside `kestrel-ui`; zero idle repaints; WCAG 2.2 AA contrast; AccessKit labels on all controls.
- **`apps/desktop` (`kestrel-desktop`):**
  - Wire `SqliteStore` as `AssistantRepository` into `AppCoreDeps` and add `exports_dir` (`<data_dir>/exports`) to `UiLaunchInfo`.

## 3. Verification Criteria

1. `kestrel-core` unit tests: assistant CRUD, `Conversation > Assistant > Per-model > App` precedence, `MarkdownExporter` & `JsonExporter` round-trip, full-tree branch preservation, ID-collision remapping, corrupt/future-schema rejection, zero-secret guarantee.
2. `kestrel-storage` integration tests: SQLite `assistants` CRUD, clearing `conversations.assistant_id` on delete, `list_all_messages`, atomic `import_bundle` + FTS5 search on imported messages.
3. `kestrel-ui` headless tests: `Assistants` view CRUD + delete `Dialog`, assistant selector lazy model prefill, chat export buttons, Settings Backup/Import UI, compact `320×240` + zero idle repaints + AccessKit labels.
4. `kestrel-desktop` E2E test: create assistant → chat with assistant → export full backup JSON to disk → verify zero secrets on disk → import into fresh database → verify assistant, branches, and FTS5 search all restored cleanly.
5. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --offline -- -D warnings`, `cargo test --workspace --offline` all green.
