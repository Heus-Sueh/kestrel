# M3 — Functional Chat & Conversation Persistence Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver a fast, durable daily-driver chat experience backed by SQLite (with verifiable 2 s / 2 KiB streaming checkpoints, non-destructive `parent_id` tree Edit/Regenerate/Delete, and FTS5 sync) and an incremental block-cached Markdown + `syntect` `egui` chat workspace.

**Architecture:** Extend `kestrel-core`'s storage ports and add a headless `ChatService` + runtime command handlers (auto-titling, sampling precedence, capability-gated Continue, 2 s / 2 KiB checkpointing, and tree-safe Edit/Regenerate/Delete) with zero HTTP/SQLite/`egui` dependencies in `kestrel-core`. Implement transactional SQLite/FTS5 mutations in `kestrel-storage`, build an incremental block-cached `pulldown-cmark` + pure-Rust `syntect` renderer and modular chat/sidebar views in `kestrel-ui`, and wire `ModelSettingsRepository` + frame-time diagnostics in `kestrel-desktop`.

**Tech Stack:** Rust 2024 (`rust-version = "1.95"`), `egui`/`eframe 0.37` (AccessKit + `glow`/Wayland), `rusqlite 0.43` (bundled WAL + FTS5), `pulldown-cmark 0.13`, `syntect 5` (`default-fancy`, pure-Rust regex), `tokio 1`, `tokio-util 0.7`, `thiserror 2`, `wiremock 0.6` (dev).

**Spec:** [docs/superpowers/specs/2026-11-29-kestrel-design.md](../specs/2026-11-29-kestrel-design.md), [docs/architecture/data-flow.md](../../architecture/data-flow.md), [docs/research/jan-ui-map.md](../../research/jan-ui-map.md), [docs/decisions/ADR-0004-egui-markdown-and-virtualization.md](../../decisions/ADR-0004-egui-markdown-and-virtualization.md), and [docs/implementation/roadmap.md](../../implementation/roadmap.md) (M3).

## Global Constraints

- Rust 2024 edition (`resolver = "2"`), MSRV `1.95.0`; workspace-wide `[workspace.lints.rust] unsafe_code = "forbid"` inherited via `[lints] workspace = true` in every crate.
- Strict inverted Ports & Adapters DAG: `kestrel-core` MUST NOT depend on `kestrel-providers`, `kestrel-storage`, `reqwest`, `rusqlite`, `egui`, `pulldown-cmark`, or `syntect`; `kestrel-ui` MUST NEVER perform HTTP requests, SQLite queries, filesystem I/O, or `tokio::spawn` business workflows.
- Split event reliability: coalesced `StreamDelta` buffers MUST be flushed (`StreamDeltaCoalescer::flush_stream`) strictly before emitting any terminal `ControlEvent::Generation*`; `ControlEvent` uses async backpressure and is never dropped.
- Persistence & durability: `settings.toml` stays backward-compatible at `schema_version = 1` (`#[serde(default)]` for new fields); streaming checkpoints commit every **2 s OR 2 KiB** of newly buffered text; terminal state + `search_fts` sync commits atomically before terminal control events; `ChatService` never silently truncates conversation history.
- Zero continuous idle repaints in `egui::App`; zero decorative UI controls (do not render unimplemented Models or Quick Search `Ctrl+K` buttons in M3); AccessKit labels required on all interactive controls and message regions; WCAG AA contrast in Dark and Light themes.
- Every new external crate (`pulldown-cmark`, `syntect`) MUST be justified in `docs/architecture/overview.md`; no OpenSSL or C regex (`onig`) dependencies.
- Never claim M3 complete without verifying live multi-turn persistence + streaming against `lemond` and recording real M3 baselines in `docs/benchmarks/baseline.md`.

## Review Focus

1. **IME composition `Enter` in composer:** Pressing `Enter` while confirming an IME candidate (dead keys / CJK) must not prematurely submit the message — pinned in Task 5 (`composer_does_not_send_on_enter_during_ime_composition`).
2. **Mid-stream mutation race on an active conversation:** Dispatching `SendMessage`, `EditMessage`, `RegenerateMessage`, `ContinueMessage`, `DeleteMessage`, or `DeleteConversation` while that conversation already has an active stream must be rejected cleanly with `ControlEvent::ErrorBanner` without corrupting SQLite rows or releasing the live stream guard — pinned in Task 2 (`mutating_conversation_while_streaming_is_rejected_cleanly`).
3. **Unclosed fenced code blocks and partial Markdown tables during streaming:** Streaming an unclosed ` ```lang ` fence or row-by-row table must never panic, prematurely freeze broken syntax, or trigger full-message re-parses of completed earlier blocks — pinned in Task 3 (`streaming_unclosed_fence_and_partial_table_stay_incremental`).
4. **FTS5 index drift across rename, finalize, reopen-continue, and delete:** `search_fts` must never retain stale titles, duplicate rows for a reopened/finalized message, or orphaned rows after conversation/subtree deletion or mid-edit/mid-regenerate failures — pinned in Task 1 (`sqlite_fts5_stays_consistent_across_rename_finalize_reopen_and_delete`) and Task 6 (`e2e_mid_edit_and_mid_regenerate_failure_preserves_tree_and_fts_consistency`).
5. **Multi-byte UTF-8 boundaries in auto-titling and 2 KiB checkpoints:** Prompts with accented Portuguese characters or 4-byte emojis exceeding 60 chars or streaming chunks crossing 2,048 bytes must never panic on UTF-8 slicing — pinned in Task 2 (`auto_title_and_2kib_checkpoint_handle_multibyte_utf8_cleanly`).

---

## File Structure Map

| File | Action | Responsibility |
|---|---|---|
| `Cargo.toml` | Modify | Add workspace deps `pulldown-cmark` (`0.13`, `default-features = false`) and `syntect` (`5`, `default-features = false`, `features = ["default-fancy"]`). |
| `docs/architecture/overview.md` | Modify | Document exact M3 `pulldown-cmark` + pure-Rust `syntect` dependency justification. |
| `crates/core/src/domain.rs` | Modify | Add `AppSettings::{default_sampling, default_system_prompt}` with validation, `MessageFinalize`, and `SamplingParams::validate()`. |
| `crates/core/src/ports/storage.rs` | Modify | Extend `ConversationRepository` with `get_conversation`, `update_conversation`, `delete_conversation`, `checkpoint_message`, `finalize_message`, `reopen_stopped_message`. |
| `crates/storage/src/sqlite.rs` | Modify | Implement the 6 new transactional SQLite + FTS5 repository methods in `SqliteStore`. |
| `crates/core/src/chat_service.rs` | Create | Pure headless domain logic: `auto_title_from_prompt`, `resolve_model_capabilities`, `resolve_sampling_params`, `CheckpointPolicy`/`StreamCheckpointTracker`, `build_chat_messages`. |
| `crates/core/src/events.rs` | Modify | Add M3 `AppCommand`s and `ControlEvent`s for conversation CRUD, chat turns, edits, regenerate, delete, continue, and config updates. |
| `crates/core/src/runtime.rs` | Modify | Wire `ModelSettingsRepository` in `CoreDependencies` and implement M3 command handlers + checkpointed streaming loop in `AppCore`. |
| `crates/core/src/lib.rs` | Modify | Export `pub mod chat_service;`. |
| `crates/ui-egui/Cargo.toml` | Modify | Depend on workspace `pulldown-cmark` and `syntect`. |
| `crates/ui-egui/src/markdown.rs` | Create | Incremental block-cached Markdown parser + `OnceLock` `syntect` `LayoutJob` cache + code block widget with native Copy button. |
| `crates/ui-egui/src/state.rs` | Modify | Add `ActiveConversationState`, `MessageUiEntry` (with `content_revision`), per-conversation streaming map, edit/config drafts, `SettingsTab::Inference`, and M3 event folding. |
| `crates/ui-egui/src/sidebar.rs` | Create | Left sidebar: `+ New Chat`, navigation, newest-first conversation list with live streaming indicators, inline rename, delete trigger, and Lemonade status pill. |
| `crates/ui-egui/src/chat_view.rs` | Create | Chat workspace: header + lazy model picker popover + params/system-prompt drawer, sticky-scroll message feed, collapsible reasoning, message actions, error card, context gauge, and IME-safe composer. |
| `crates/ui-egui/src/app.rs` | Modify | Route to `sidebar` & `chat_view`, wire global shortcuts (`Ctrl+N`, `Ctrl+B`, `Ctrl+,`, `Esc`), confirmation modals, `SettingsTab::Inference`, and frame-time ring buffer (`FrameTimeStats`). |
| `crates/ui-egui/src/lib.rs` | Modify | Export `markdown`, `sidebar`, `chat_view`, and new public state/diagnostic types. |
| `apps/desktop/src/main.rs` | Modify | Wire `SqliteStore` as `ModelSettingsRepository` into `CoreDependencies` and add `--measure-frames` CLI flag. |
| `docs/benchmarks/baseline.md` | Modify | Add M3 baseline capture commands and record measured M3 host/synthetic results. |

---

### Task 1: Persistent Chat Storage Contracts, `AppSettings` Inference Defaults, and `SqliteStore` Mutations

**Files:**
- Modify: `crates/core/src/domain.rs`
- Modify: `crates/core/src/ports/storage.rs`
- Modify: `crates/storage/src/sqlite.rs`
- Modify: `crates/core/tests/domain_and_ports.rs`
- Modify: `crates/core/tests/event_runtime.rs`
- Modify: `crates/core/tests/lemonade_service.rs`
- Modify: `crates/storage/tests/storage_integration.rs`

**Interfaces:**
- Consumes: Existing `ConversationRecord`, `ConversationSummary`, `Message`, `MessageStatus`, `TokenUsage`, `SamplingParams`, `SqliteStore` worker thread.
- Produces:
  - `AppSettings` fields (all `#[serde(default)]`, `schema_version = 1`):
    - `pub default_sampling: SamplingParams`
    - `pub default_system_prompt: String`
  - `SamplingParams::validate(&self) -> Result<(), StorageError>` (rejects non-finite floats, negative `temperature`/`top_p`/`min_p`/`repeat_penalty`, `top_p > 1.0`, `min_p > 1.0`, `max_tokens == Some(0)`).
  - `pub struct MessageFinalize` in `kestrel_core::domain`:
    - `pub conversation_id: ConversationId`
    - `pub message_id: MessageId`
    - `pub content: String`
    - `pub reasoning: Option<String>`
    - `pub status: MessageStatus`
    - `pub error_code: Option<String>`
    - `pub error_message: Option<String>`
    - `pub usage: Option<TokenUsage>`
    - `pub metadata: serde_json::Value`
    - `pub completed_at: i64`
  - New `ConversationRepository` trait methods:
    - `fn get_conversation<'a>(&'a self, conversation_id: &'a ConversationId) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>>;`
    - `fn update_conversation(&self, conv: ConversationRecord) -> BoxFuture<'_, Result<(), StorageError>>;`
    - `fn delete_conversation<'a>(&'a self, conversation_id: &'a ConversationId) -> BoxFuture<'a, Result<(), StorageError>>;`
    - `fn checkpoint_message<'a>(&'a self, message_id: &'a MessageId, content: &'a str, reasoning: Option<&'a str>) -> BoxFuture<'a, Result<(), StorageError>>;`
    - `fn finalize_message(&self, update: MessageFinalize) -> BoxFuture<'_, Result<(), StorageError>>;`
    - `fn reopen_stopped_message<'a>(&'a self, conversation_id: &'a ConversationId, message_id: &'a MessageId) -> BoxFuture<'a, Result<Message, StorageError>>;`

- [ ] **Step 1: Write failing tests in `crates/core/tests/domain_and_ports.rs` and `crates/storage/tests/storage_integration.rs`**

Add assertions covering:
1. `settings_validate_default_sampling_and_backward_compat_toml`: deserializing an M1/M2 `settings.toml` without `default_sampling` or `default_system_prompt` yields valid defaults; non-finite `temperature` (`f32::NAN`), `top_p: Some(1.5)`, or `max_tokens: Some(0)` fails `AppSettings::validate()`.
2. `sqlite_conversation_crud_checkpoint_finalize_and_reopen_roundtrip`:
   - `create_conversation` -> `get_conversation` returns exact fields -> `update_conversation` updates `title`, `system_prompt`, `params`, `model_id`, `updated_at`.
   - `append_message` (`status = Streaming`) -> `checkpoint_message` updates `content` and `reasoning` while keeping `status = Streaming`; calling `checkpoint_message` on a `Completed` message returns `Err(StorageError::Database(_))`.
   - `finalize_message` commits final `content`, `reasoning`, `status = Stopped`, `usage`, `completed_at`, and updates `conversations.updated_at`.
   - `reopen_stopped_message` transitions that `Stopped` assistant row back to `Streaming`, clears `completed_at`/`error_code`/`error_message`, sets `active_leaf_message_id`, and returns the existing `content`; calling it on a `User` or `Completed` message returns an error.
3. `sqlite_fts5_stays_consistent_across_rename_finalize_reopen_and_delete` *(Review Focus #4)*:
   - Renaming a conversation via `update_conversation` makes the new title searchable via `search_fts` and removes the old title hit.
   - Finalizing a streaming message indexes its final text in `search_fts`; reopening + finalizing with continued text yields **exactly one** `search_fts` hit for that `message_id` (no duplicate rows).
   - `delete_conversation` removes the conversation, cascades all messages, and leaves zero `search_fts` rows for that `conversation_id`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kestrel-core --test domain_and_ports && cargo test -p kestrel-storage --test storage_integration`
Expected: FAIL to compile (`get_conversation`, `checkpoint_message`, `MessageFinalize`, `default_sampling` not defined).

- [ ] **Step 3: Implement domain types, port methods, fake-repo stubs in core tests, and `SqliteStore` handlers**

1. In `crates/core/src/domain.rs`: add `SamplingParams::validate()`, `AppSettings::{default_sampling, default_system_prompt}` (validated in `AppSettings::validate()`), and `MessageFinalize`.
2. In `crates/core/src/ports/storage.rs`: add the 6 methods to `ConversationRepository`. Update existing in-memory fake `ConversationRepository` implementations in `crates/core/tests/{domain_and_ports.rs,event_runtime.rs,lemonade_service.rs}` so workspace tests compile cleanly.
3. In `crates/storage/src/sqlite.rs`: add corresponding `DbRequest` variants and transactional handlers:
   - `handle_update_conversation`: updates `conversations` row (returning `StorageError::NotFound` if 0 rows affected), deletes `search_fts WHERE conversation_id = ?1 AND message_id IS NULL`, and inserts updated title row.
   - `handle_delete_conversation`: deletes `search_fts WHERE conversation_id = ?1` and `DELETE FROM conversations WHERE id = ?1` (returning `StorageError::NotFound` if 0 rows affected).
   - `handle_checkpoint_message`: `UPDATE messages SET content = ?1, reasoning = ?2 WHERE id = ?3 AND status = 'streaming'`; returns `StorageError::NotFound` / `StorageError::Database` if row missing or not `'streaming'`.
   - `handle_finalize_message`: rejects `MessageStatus::Streaming` / `MessageStatus::Pending`; transactionally updates `messages` row, updates `conversations.updated_at = MAX(updated_at, completed_at)`, deletes `search_fts WHERE conversation_id = ?1 AND message_id = ?2`, and inserts new `search_fts` row with final `content`.
   - `handle_reopen_stopped_message`: transactionally checks `role = 'assistant'` and `status = 'stopped'` for `(message_id, conversation_id)`, updates `status = 'streaming', error_code = NULL, error_message = NULL, completed_at = NULL`, sets `conversations.active_leaf_message_id = message_id`, and returns the updated `Message`.

- [ ] **Step 4: Run verification tests**

Run: `cargo test -p kestrel-core && cargo test -p kestrel-storage`
Expected: PASS (all existing + 3 new tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/core crates/storage
git commit -m "feat(storage): add chat CRUD, streaming checkpoints, finalize/reopen, and FTS5 sync"
```

---

### Task 2: Headless `ChatService`, Auto-Titling, Sampling Precedence, 2 s / 2 KiB Checkpointing, and `AppCore` Chat Orchestration

**Files:**
- Create: `crates/core/src/chat_service.rs`
- Modify: `crates/core/src/lib.rs`
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs`
- Test: `crates/core/tests/chat_service.rs`

**Interfaces:**
- Consumes: Task 1 `ConversationRepository` methods, `MessageFinalize`, `AppSettings::{default_sampling, default_system_prompt}`, existing `ModelService`, `ModelSettingsRepository`, `StreamDeltaCoalescer`, `emit_control_event`.
- Produces:
  - `kestrel_core::chat_service`:
    - `pub const DEFAULT_CONVERSATION_TITLE: &str = "New Chat";`
    - `pub const MAX_AUTO_TITLE_CHARS: usize = 60;`
    - `pub const DEFAULT_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(2);`
    - `pub const DEFAULT_CHECKPOINT_BYTES: usize = 2048;`
    - `pub fn auto_title_from_prompt(prompt: &str) -> String`
    - `pub fn resolve_model_capabilities(base: ModelCapabilities, overrides: Option<&ModelCapabilityOverrides>, context_override: Option<u32>) -> ModelCapabilities`
    - `pub fn resolve_sampling_params(conversation: &SamplingParams, assistant: Option<&SamplingParams>, per_model: Option<&SamplingParams>, app_default: &SamplingParams, capabilities: ModelCapabilities) -> SamplingParams`
    - `pub fn build_chat_messages(system_prompt: &str, branch: &[Message]) -> Vec<ChatMessage>`
    - `pub struct CheckpointPolicy { pub interval: Duration, pub min_bytes: usize }`
    - `pub struct StreamCheckpointTracker` (`new(policy, started_at)`, `record_bytes(&mut self, added_bytes: usize, now: Instant) -> bool`, `mark_checkpointed(&mut self, now: Instant)`).
  - `CoreDependencies::with_model_settings(self, model_settings: Arc<dyn ModelSettingsRepository>) -> Self` and `CoreDependencies::with_checkpoint_policy(self, policy: CheckpointPolicy) -> Self` (defaults: `NoopModelSettingsRepository` and `CheckpointPolicy::default()` = 2 s / 2 KiB).
  - New `AppCommand` variants in `kestrel_core::events`:
    - `CreateConversation { provider_id: Option<ProviderId>, model_id: Option<ModelId> }`
    - `LoadConversation { conversation_id: ConversationId }`
    - `RenameConversation { conversation_id: ConversationId, title: String }`
    - `DeleteConversation { conversation_id: ConversationId }`
    - `UpdateConversationConfig { conversation_id: ConversationId, provider_id: Option<ProviderId>, model_id: Option<ModelId>, system_prompt: String, params: SamplingParams }`
    - `SendMessage { conversation_id: Option<ConversationId>, provider_id: ProviderId, model_id: ModelId, content: String }`
    - `EditMessage { conversation_id: ConversationId, message_id: MessageId, new_content: String }`
    - `RegenerateMessage { conversation_id: ConversationId, message_id: MessageId }`
    - `DeleteMessage { conversation_id: ConversationId, message_id: MessageId }`
    - `ContinueMessage { conversation_id: ConversationId, message_id: MessageId }`
  - New `ControlEvent` variants in `kestrel_core::events`:
    - `ConversationsUpdated(Vec<ConversationSummary>)`
    - `ConversationLoaded { conversation: ConversationRecord, messages: Vec<Message> }`
    - `ConversationDeleted { conversation_id: ConversationId }`
    - `MessagePersisted { conversation_id: ConversationId, message: Message }`
    - `MessageUpdated { conversation_id: ConversationId, message: Message }`

- [ ] **Step 1: Write failing headless tests in `crates/core/tests/chat_service.rs`**

Include tests with concrete assertions for every contract:
1. `auto_title_and_2kib_checkpoint_handle_multibyte_utf8_cleanly` *(Review Focus #5)*:
   - `auto_title_from_prompt("  Olá\n\tmundo   com 🚀 emojis e acentuação muito longa para testar truncamento seguro em sessenta caracteres  ")` returns ≤60 chars, valid UTF-8, single-line, ending in `…`; empty/whitespace returns `"New Chat"`.
   - Streaming multi-byte UTF-8 chunks crossing 2,048 bytes triggers `checkpoint_message` with exact accumulated UTF-8 content before stream completion.
2. `sampling_precedence_and_capability_filtering`:
   - Verifies `Conversation > Assistant > Per-model (ModelUserSettings) > App Default`.
   - When `supports_extended_samplers != Supported`, `top_k`, `min_p`, and `repeat_penalty` are stripped to `None` while `temperature`, `top_p`, `max_tokens`, `frequency_penalty`, `presence_penalty`, and `stop` remain intact.
3. `send_message_creates_conversation_auto_titles_checkpoints_2s_and_2kib_and_commits_terminal`:
   - Turn 1 with `conversation_id: None` creates conversation, auto-titles from prompt, persists user prompt before calling provider, inserts `streaming` assistant row, checkpoints on both ≥2 KiB and ≥2 s intervals (verified deterministically with `tokio::time::pause()` + `advance` / custom policy), flushes stream deltas strictly before `MessageUpdated` + `GenerationCompleted`, and preserves user title on Turn 2.
4. `disconnect_mid_stream_preserves_prompt_checkpoint_and_emits_generation_failed`:
   - Provider streams >2 KiB then returns `Err(ProviderError::Unreachable { .. })`: SQLite/repo holds user prompt + partial assistant text with `status = Error` + `error_code`, coalescer flushes partial text before `GenerationFailed`.
5. `edit_user_edit_assistant_regenerate_and_mid_stream_failure_consistency`:
   - Editing a **user** message creates a non-destructive sibling under the same `parent_id`, updates `active_leaf_message_id`, and streams a fresh assistant reply.
   - Editing an **assistant** message creates a `Completed` sibling under the same `parent_id` with **zero** provider calls.
   - Mid-stream failure during user Edit and during `RegenerateMessage` persists the failed sibling as `status = Error` with partial text while leaving the original sibling branch untouched in storage.
6. `continue_message_is_strictly_capability_gated_and_appends_to_stopped_row`:
   - Rejected with `ErrorBanner` when `supports_assistant_prefill` is `Unknown` or `Unsupported`.
   - Succeeds when `Supported` (either from provider `ModelInfo` or `ModelUserSettings` override): sends `ChatRequest.assistant_prefill == Some(existing_content)`, appends streamed chunks onto existing content/reasoning, and finalizes the reopened row as `Completed`.
7. `mutating_conversation_while_streaming_is_rejected_cleanly` *(Review Focus #2)*:
   - While a stream is actively running on `conv_id`, dispatching `SendMessage`, `EditMessage`, `RegenerateMessage`, `ContinueMessage`, `DeleteMessage`, or `DeleteConversation` for `conv_id` emits `ControlEvent::ErrorBanner` without modifying storage or disrupting the running stream; `CancelGeneration` then stops the stream cleanly.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-core --test chat_service`
Expected: FAIL to compile (`chat_service` module and new `AppCommand`/`ControlEvent` variants not defined).

- [ ] **Step 3: Implement `crates/core/src/chat_service.rs`, `events.rs`, and `runtime.rs`**

- Keep `SendQuickPrompt` working for backward compatibility with M2 tests in `crates/core/tests/lemonade_service.rs`.
- Resolve `ModelInfo` capabilities from a per-provider model cache updated on `RefreshModels` (plus `ModelSettingsRepository::get_model_settings` overrides).
- In `run_persisted_chat_turn`: reserve `ActiveStreamGuard` before spawning; persist user row (when applicable) before calling `ModelService::ensure_model_loaded`; persist `streaming` assistant row; on each chunk push to `StreamDeltaCoalescer` and invoke `checkpoint_message` when `StreamCheckpointTracker` trips (2 s or 2 KiB); on completion/cancel/error call `coalescer.flush_stream`, commit `finalize_message`, release `ActiveStreamGuard` via `control_tx.reserve()` barrier, emit `MessageUpdated`, terminal `Generation*`, `GenerationStatsUpdated` (if reported), and `ConversationsUpdated`.
- Use `error_code_for_provider_error(&ProviderError) -> &'static str` (`"unreachable"`, `"timeout"`, `"context_limit"`, `"out_of_memory"`, `"auth"`, `"rate_limited"`, `"cancelled"`, `"provider_error"`) so UI error cards render structured categories without string heuristics.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kestrel-core`
Expected: PASS (all existing M1/M2 tests + all 7 `chat_service` tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): add ChatService, 2s/2KiB streaming checkpoints, tree Edit/Regenerate/Continue, and sampling precedence"
```

---

### Task 3: Incremental Block-Cached Markdown + Pure-Rust `syntect` Renderer

**Files:**
- Modify: `Cargo.toml`
- Modify: `crates/ui-egui/Cargo.toml`
- Modify: `docs/architecture/overview.md`
- Create: `crates/ui-egui/src/markdown.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Test: `crates/ui-egui/tests/markdown_cache.rs`

**Interfaces:**
- Consumes: `kestrel_core::domain::MessageId`, `crate::theme::ThemeTokens`, `pulldown_cmark`, `syntect`.
- Produces (`kestrel_ui::markdown`):
  - `pub struct MarkdownRenderStyle { pub dark_mode: bool, pub font_scale: f32, pub wrap_width: f32 }`
  - `pub struct MarkdownCacheMetrics { pub frozen_block_count: usize, pub has_trailing_block: bool, pub total_parses: u64, pub last_reparsed_bytes: usize }`
  - `pub struct MarkdownBlockCache`
    - `pub fn new() -> Self`
    - `pub fn render_message(&mut self, ui: &mut egui::Ui, tokens: &ThemeTokens, message_id: &MessageId, content_revision: u64, source: &str, style: MarkdownRenderStyle) -> MarkdownRenderResponse` (where `MarkdownRenderResponse { pub copied_code: Option<String> }`)
    - `pub fn metrics_for(&self, message_id: &MessageId) -> Option<MarkdownCacheMetrics>`
    - `pub fn retain_messages(&mut self, active_ids: &std::collections::HashSet<MessageId>)`
    - `pub fn clear(&mut self)`

- [ ] **Step 1: Add workspace dependencies & justify in `docs/architecture/overview.md`**

In root `Cargo.toml`:
```toml
pulldown-cmark = { version = "0.13", default-features = false }
syntect = { version = "5", default-features = false, features = ["default-fancy"] }
```
Add both to `crates/ui-egui/Cargo.toml` and update the Markdown row in `docs/architecture/overview.md` explaining the pure-Rust `default-fancy` choice (no C `oniguruma` build dependency) and ADR-0004 incremental caching design. Fetch crates once into Cargo cache if offline build requires lockfile update.

- [ ] **Step 2: Write failing tests in `crates/ui-egui/tests/markdown_cache.rs`**

1. `historical_message_reuses_cache_with_zero_reparses_and_invalidates_on_theme_or_width`:
   - Rendering the same `(MessageId, content_revision = 1)` across 3 frames keeps `total_parses == 1`.
   - Changing `dark_mode`, `font_scale`, or `wrap_width` (beyond bucket threshold) invalidates and re-builds the cache once.
2. `streaming_append_freezes_completed_blocks_and_reparses_only_trailing_block`:
   - Stream a 4-block message (heading, paragraph, closed Rust fenced code block, trailing paragraph) incrementing `content_revision` per delta: assert `frozen_block_count == 3` and `last_reparsed_bytes` equals only the trailing paragraph byte length (strictly `< source.len() / 2`).
3. `streaming_unclosed_fence_and_partial_table_stay_incremental` *(Review Focus #3)*:
   - Appending tokens inside an unclosed ```` ```rust ```` block keeps it in `trailing_block` (not prematurely frozen); once closing ```` ``` ```` + blank line arrives, it freezes with a syntax-highlighted `LayoutJob` (`sections.len() > 1` for Rust keywords).
   - Streaming a GFM table row-by-row and nested bullet/numbered lists renders without panics, preserves all cell/item text, and requests zero idle repaints.
4. `code_block_copy_button_triggers_clipboard_copy`:
   - Rendering a message with a fenced code block exposes an AccessKit-labeled Copy button whose click returns `copied_code == Some(code_body)` and calls `ui.ctx().copy_text(...)`.

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p kestrel-ui --test markdown_cache`
Expected: FAIL to compile (`markdown` module not defined).

- [ ] **Step 4: Implement `crates/ui-egui/src/markdown.rs`**

- Implement a deterministic top-level block boundary scanner (`split_completed_prefix(source: &str) -> usize`) that tracks open fence state (backtick/tilde count >= 3, matching closing fence), open table/list/blockquote continuation, and freezes completed blocks on blank-line boundaries outside fences.
- Parse frozen prefix incrementally (advancing `frozen_prefix_len` only on newly closed blocks) and parse `source[frozen_prefix_len..]` as `trailing_block` using `pulldown_cmark::Parser::new_ext(slice, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS)`.
- Highlight fenced code blocks via a module-level `OnceLock<(SyntaxSet, ThemeSet)>` into cached `egui::text::LayoutJob`s (mapped to `ThemeTokens` background/border/mono font), with fallback plain monospace `LayoutJob` for unknown languages.
- Render headings, paragraphs, inline bold/italic/strikethrough/code/links, blockquotes, lists (nested), tables, thematic breaks, and styled code blocks with language header + `Copy` button.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -p kestrel-ui --test markdown_cache`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock docs/architecture/overview.md crates/ui-egui
git commit -m "feat(ui): add incremental block-cached Markdown and pure-Rust syntect renderer"
```

---

### Task 4: Chat View State, Sidebar Conversation CRUD, Inference Defaults Settings, and Event Folding

**Files:**
- Modify: `crates/ui-egui/src/state.rs`
- Create: `crates/ui-egui/src/sidebar.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Modify: `crates/ui-egui/src/app.rs` (minimal wiring for new `SettingsTab::Inference` + `sidebar` extraction)
- Modify: `crates/ui-egui/tests/shell_behavior.rs`

**Interfaces:**
- Consumes: Task 1 `AppSettings::{default_sampling, default_system_prompt}`, Task 2 M3 `AppCommand` & `ControlEvent` variants.
- Produces:
  - `SettingsTab::Inference` added to `kestrel_ui::state::SettingsTab`.
  - `ActiveView::Chat` (or `ActiveView::Home` preserved as primary Chat workspace — keep `ActiveView::Home` as default chat view to preserve existing public enum compatibility while rendering the full Chat experience!).
  - `MessageUiEntry` in `kestrel_ui::state`:
    - `pub message: Message`
    - `pub content_revision: u64`
    - `pub reasoning_expanded: bool`
  - `ActiveConversationState` in `kestrel_ui::state`:
    - `pub conversation: Option<ConversationRecord>`
    - `pub messages: Vec<MessageUiEntry>`
    - `pub composer_text: String`
    - `pub editing_message: Option<(MessageId, String)>`
    - `pub renaming_title: Option<String>`
    - `pub system_prompt_draft: String`
    - `pub params_draft: SamplingParams`
    - `pub params_drawer_open: bool`
    - `pub model_picker_open: bool`
    - `pub sticky_scroll: bool`
    - `pub jump_to_bottom_visible: bool`
    - `pub last_turn_tokens: Option<u32>`
    - `pub known_context_length: Option<u32>`
  - `PendingConfirmation` enum (`ResetSettings`, `DeleteConversation { id: ConversationId, title: String }`, `DeleteMessage { conversation_id: ConversationId, message_id: MessageId }`).
  - `UiViewState` methods:
    - `is_conversation_streaming(&self, conversation_id: &ConversationId) -> bool`
    - `active_conversation_streaming(&self) -> bool`
    - `resolved_model_capabilities(&self, provider_id: &ProviderId, model_id: &ModelId) -> ModelCapabilities`
    - `begin_new_chat(&mut self, commands: &mut Vec<AppCommand>)`
    - `select_conversation(&mut self, conversation_id: ConversationId, commands: &mut Vec<AppCommand>)`
    - `submit_composer(&mut self, commands: &mut Vec<AppCommand>)`
    - `submit_message_edit(&mut self, commands: &mut Vec<AppCommand>)`
    - `request_regenerate(&mut self, message_id: MessageId, commands: &mut Vec<AppCommand>)`
    - `request_continue(&mut self, message_id: MessageId, commands: &mut Vec<AppCommand>)`
    - `confirm_pending_action(&mut self, commands: &mut Vec<AppCommand>)`
  - `kestrel_ui::sidebar::render_sidebar(...)`.

- [ ] **Step 1: Write failing tests in `crates/ui-egui/tests/shell_behavior.rs`**

Add tests asserting:
1. `conversation_list_and_active_thread_fold_persisted_events_and_streaming_indicator`:
   - `ConversationsUpdated`, `ConversationLoaded`, `MessagePersisted`, `StreamDelta`, `MessageUpdated`, and `GenerationCompleted` update `UiViewState` in exact order, bump `content_revision` on streamed deltas, track active streaming per `ConversationId` even after switching to another conversation, and clear the sidebar streaming indicator on completion.
2. `sidebar_renders_newest_first_conversations_rename_delete_modal_and_new_chat_button`:
   - Headless `egui` render confirms `+ New Chat` emits `CreateConversation` (or prepares fresh chat), clicking a conversation emits `LoadConversation`, delete triggers `PendingConfirmation::DeleteConversation` and confirming emits `DeleteConversation`, and zero idle repaints occur.
3. `inference_settings_tab_persists_default_sampling_and_system_prompt`:
   - Editing `default_system_prompt` and `default_sampling.temperature` in `SettingsTab::Inference` emits `AppCommand::UpdateSettings` with the updated values.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kestrel-ui --test shell_behavior`
Expected: FAIL to compile (`ActiveConversationState`, `SettingsTab::Inference`, `sidebar` not defined).

- [ ] **Step 3: Implement `crates/ui-egui/src/state.rs`, `crates/ui-egui/src/sidebar.rs`, and wire sidebar + `SettingsTab::Inference` in `app.rs`**

- Extract sidebar rendering out of `app.rs` into `crates/ui-egui/src/sidebar.rs` with AccessKit labels on every conversation item, rename/delete action, and Lemonade status pill.
- Never render unimplemented nav items (no dead Models or Search `Ctrl+K` buttons in M3).
- Ensure sidebar streaming badge uses a crisp static indicator (`Streaming` / `[⟳]`) without requesting continuous animation repaints when idle.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kestrel-ui`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/ui-egui
git commit -m "feat(ui): add conversation state folding, sidebar CRUD, and Inference settings tab"
```

---

### Task 5: Full Chat Workspace View, Message Actions, IME-Safe Composer, Shortcuts, and Frame Diagnostics

**Files:**
- Create: `crates/ui-egui/src/chat_view.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Test: `crates/ui-egui/tests/chat_ui.rs`

**Interfaces:**
- Consumes: Task 3 `MarkdownBlockCache`, Task 4 `UiViewState`, `ActiveConversationState`, `MessageUiEntry`, `PendingConfirmation`.
- Produces:
  - `kestrel_ui::chat_view::render_chat_view(...)`
  - `kestrel_ui::app::FrameTimeStats { pub samples: usize, pub p50_ms: f64, pub p95_ms: f64, pub p99_ms: f64 }`
  - `UiLaunchInfo::measure_frames: bool` (default `false`; when `true`, logs `FrameTimeStats` summary on clean exit and exposes `KestrelApp::frame_time_stats()`).

- [ ] **Step 1: Write failing tests in `crates/ui-egui/tests/chat_ui.rs`**

1. `chat_view_renders_markdown_collapsible_reasoning_actions_and_stats`:
   - Renders a multi-turn conversation containing Markdown headings + Rust fenced code block + collapsible reasoning + `TokenUsage` footer; verifies reasoning toggles cleanly, Copy copies message text, Edit/Regenerate/Delete dispatch the expected commands/modals.
2. `continue_button_is_strictly_gated_on_supports_assistant_prefill`:
   - On a `Stopped` assistant message: **Continue** button is absent when `supports_assistant_prefill` is `Unknown` or `Unsupported`, and appears + dispatches `AppCommand::ContinueMessage` when `Supported`.
3. `composer_does_not_send_on_enter_during_ime_composition` *(Review Focus #1)*:
   - Feeding `egui::Event::Ime(ImeEvent::Enabled)` + `Preedit("ni")` followed by `Key::Enter` does NOT dispatch `SendMessage`; after `ImeEvent::Commit("你")` + `ImeEvent::Disabled`, pressing `Enter` dispatches `SendMessage`, and `Shift+Enter` inserts a newline without sending.
4. `composer_disables_send_while_streaming_and_esc_stops_generation`:
   - While current thread is streaming, `Send` is disabled, `Stop` button is visible, and pressing `Esc` (with no modal open) dispatches `AppCommand::CancelGeneration`.
5. `shortcuts_ctrl_n_focuses_composer_and_sticky_scroll_shows_jump_to_bottom`:
   - `Ctrl+N` starts a new chat and requests focus on composer; detaching scroll upward sets `jump_to_bottom_visible = true` and clicking **"Jump to latest ↓"** re-anchors `sticky_scroll = true`.
6. `context_gauge_displays_server_reported_tokens_without_fabricating_window`:
   - Shows `128 / 8192 tokens` when `known_context_length == Some(8192)`, `128 tokens` when `known_context_length == None`, and hides when `last_turn_tokens == None`.
7. `compact_viewport_chat_and_params_drawer_scroll_without_idle_repaints`:
   - Renders full chat + params/system-prompt drawer + error card at `320×240 @ 1.40×` with AccessKit labels and `ctx.has_requested_repaint() == false` on steady idle frames.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kestrel-ui --test chat_ui`
Expected: FAIL to compile (`chat_view` / `FrameTimeStats` not defined).

- [ ] **Step 3: Implement `crates/ui-egui/src/chat_view.rs` and wire into `crates/ui-egui/src/app.rs`**

- Centered readable chat column (`max_width = 760.0` with graceful shrink on narrow viewports).
- Header: conversation title with inline rename (`[✎]`), lazy model picker popover (selecting a model updates conversation/selected model without emitting `LoadModel`), and params/system-prompt drawer toggle (`[⚙]` — saves via `AppCommand::UpdateConversationConfig`).
- Sticky auto-scroll via `ScrollArea::vertical().stick_to_bottom(state.active_chat.sticky_scroll)` + scroll-offset detection to detach on upward user scroll and show floating **"Jump to latest ↓"** button.
- Inline error card on `MessageStatus::Error`: shows `error_code` + `error_message`, **Retry** (`RegenerateMessage`), and **Copy Diagnostics**.
- Track IME composition state in `KestrelApp` from `ctx.input(|i| ...)` (`Event::Ime(Enabled | Preedit(_))` sets `ime_composing = true`; `Commit(_) | Disabled` clears `ime_composing = false`) so `Enter` never sends mid-composition.
- Record per-frame `logic + ui` elapsed ms into a fixed 512-entry ring buffer (`FrameTimeStats`) with zero heap allocations per frame.
- Retain `MarkdownBlockCache` entries strictly for the active conversation's message IDs when switching or deleting conversations so memory stays bounded.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p kestrel-ui`
Expected: PASS (all existing + `markdown_cache` + `shell_behavior` + `chat_ui` tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/ui-egui
git commit -m "feat(ui): implement full M3 chat workspace, message actions, IME-safe composer, and frame stats"
```

---

### Task 6: Desktop Composition Root, Cross-Crate End-to-End Verification, and M3 Baseline Capture

**Files:**
- Modify: `apps/desktop/Cargo.toml` (add `egui`, `serde_json`, `wiremock` to `[dev-dependencies]`, and `macros` to `tokio` dev features if needed for `#[tokio::test]`)
- Modify: `apps/desktop/src/main.rs`
- Create: `apps/desktop/tests/m3_end_to_end.rs`
- Modify: `docs/benchmarks/baseline.md`

**Interfaces:**
- Consumes: Task 1 `SqliteStore` (`ModelSettingsRepository`), Task 2 `AppCore` + M3 commands/events, Task 5 `UiLaunchInfo::measure_frames` + `FrameTimeStats`, `kestrel_providers::LemonadeProvider`.
- Produces:
  - `apps/desktop/src/main.rs`: wires `CoreDependencies::with_model_settings(Arc::clone(&sqlite) as Arc<dyn ModelSettingsRepository>)` and CLI flag `--measure-frames`.
  - `apps/desktop/tests/m3_end_to_end.rs`: cross-crate integration & synthetic M3 benchmark verification tests.

- [ ] **Step 1: Write failing tests in `apps/desktop/src/main.rs` (CLI `--measure-frames`) and `apps/desktop/tests/m3_end_to_end.rs`**

In `apps/desktop/tests/m3_end_to_end.rs` (real `SqliteStore` + `AppCore` + `LemonadeProvider` + `wiremock`):
1. `e2e_multi_turn_chat_persists_across_sqlite_restart`:
   - Runs 2 full turns through `AppCore` + `LemonadeProvider` (mocked via `wiremock`) into a temp `kestrel.db`, cleanly shuts down `AppCore` + `SqliteStore`, reopens a fresh `SqliteStore` + `AppCore`, loads the conversation, and asserts auto-title, both user/assistant turns, `active_leaf_message_id`, usage stats, and `search_fts` matches survived intact.
2. `e2e_disconnect_mid_stream_preserves_2kib_checkpoint_and_delivers_failed`:
   - Mock server streams >2 KiB of SSE chunks then abruptly truncates/errors; verifies SQLite retains user prompt + checkpointed partial assistant text with `status = 'error'` and UI receives flushed partial deltas strictly before `ControlEvent::GenerationFailed`.
3. `e2e_mid_edit_and_mid_regenerate_failure_preserves_tree_and_fts_consistency` *(Review Focus #4)*:
   - Completes Turn 1 (`u1 -> a1`), then triggers `EditMessage(u1)` with mock server failing mid-stream (`u1_v2 -> a1_v2 [error]`), then triggers `RegenerateMessage(a1)` failing mid-stream: proves original `u1 -> a1` branch remains intact in SQLite, failed siblings persist with `status = 'error'` and partial content, `search_fts` matches surviving text cleanly, and deleting the failed sibling via `DeleteMessage` restores `active_leaf_message_id` to the intact branch and purges its FTS rows.
4. `e2e_synthetic_m3_load_and_streaming_frame_metrics`:
   - Seeds 10, 100, and 500 Markdown+code messages into a real temp `SqliteStore`, measures `list_active_branch` load latency and headless `egui` streaming frame p95/p99 via `MarkdownBlockCache` + `KestrelApp`, asserting deterministic completion with zero panics and logging measured numbers (`--nocapture`) for baseline verification.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kestrel-desktop`
Expected: FAIL (`--measure-frames` not recognized; `m3_end_to_end` fails until `ModelSettingsRepository` wiring and test harness exist).

- [ ] **Step 3: Wire `ModelSettingsRepository` and `--measure-frames` in `apps/desktop/src/main.rs` and update `docs/benchmarks/baseline.md`**

- Pass `Arc::clone(&sqlite)` into `CoreDependencies::with_model_settings(...)` in `bootstrap_app`.
- Add `--measure-frames` flag to `CliOptions`, `parse_args`, `HELP_TEXT`, and `UiLaunchInfo`.
- Update `docs/benchmarks/baseline.md` with exact M3 host benchmark commands (idle RSS, 10/100/500-message conversation load & streaming frame p99, and Wayland clipboard/IME checklist).

- [ ] **Step 4: Run full workspace verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
Expected: exit 0 across all 5 crates with zero warnings and all M1 + M2 + M3 tests passing (`lemonade_live` remains `ignored` unless `LEMONADE_TEST_URL` is set).

- [ ] **Step 5: Commit**

```bash
git add apps/desktop docs/benchmarks/baseline.md
git commit -m "feat(desktop): wire ModelSettingsRepository, --measure-frames, and M3 end-to-end verification"
```

---

## M3 Sign-Off Gate (Live Host Verification Before Advancing to M4)

Before marking M3 complete in `AGENTS.md`:
1. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
2. Run live `lemond` verification (`LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture`).
3. Launch `./target/release/kestrel-desktop --measure-startup --measure-frames` on Hyprland/Wayland against live `lemond`:
   - Create a multi-turn chat, verify Markdown + `syntect` code block Copy, collapsible reasoning, Edit, Regenerate, Delete, restart the app, and confirm conversations survive intact.
   - Verify Wayland clipboard copy/paste, IME composition (`Enter` does not send mid-composition), fractional scaling, and shortcuts (`Ctrl+N`, `Ctrl+B`, `Ctrl+,`, `Esc`).
   - Record real M3 host baselines (idle RSS, conversation load, streaming frame p95/p99) in `docs/benchmarks/baseline.md`.
