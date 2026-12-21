# M13 — Persistent & Episodic Memory Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build durable, scope-isolated Global/Project/Episodic memories and lifecycle-tracked `DecisionHistory` (`active`/`superseded`/`deprecated`) with hybrid FTS5 + `VectorStore` RRF retrieval, deterministic consolidation, `Ask`-default capture policy, strict `TemporaryChat` isolation, and a Memory Inspector UI.

**Architecture:** One unified SQLite `v13` schema (`memories` + `memories_fts`, `decision_history` + `decision_history_fts`), pure-Rust domain/consolidation/retrieval logic in `crates/core/src/memory.rs`, single-entry vector deletion added to `VectorStore`, runtime integration strictly in `task_volatile_block` (`top 3–5`, `<= 400` tokens) with deterministic `erro -> correção` episodic candidate hooks and explicit `/remember` + message action triggers, and a passive `crates/ui-egui/src/memory_view.rs` inspector.

**Tech Stack:** Rust 2024 (`MSRV 1.98.0`), `rusqlite` (`bundled`, `modern_sqlite`, FTS5), `sha2`, `serde`/`serde_json`, `tokio`, `egui`/`eframe 0.38.0`, `fastframe-ui`.

**Spec:** [2026-12-21-m13-persistent-episodic-memory-design.md](file:///home/heus/Work/kestrel/docs/superpowers/specs/2026-12-21-m13-persistent-episodic-memory-design.md)

## Global Constraints

- Zero new Cargo dependencies; `unsafe_code = "forbid"` across every workspace crate; no Python.
- Hardware target: AMD RX 7600 (8 GB VRAM), i7-8700K, 16 GB RAM, Linux x86_64 — **never** load/swap/evict GPU models just to compute memory embeddings.
- `Episodic` memories require verifiable `EvidenceRef` (`FileExists`, `CommandSuccess { exit_code: 0 }`, `ToolOutput`, `UserConfirmed`); reject `None`, `EvidenceRef::Note`, and non-zero `CommandSuccess` in both runtime (`EvidenceVerifier::verify`) and repository (defense-in-depth).
- Absolute zero read/write isolation in `TemporaryChat` (`run_ephemeral_chat_turn*`), even under `AutoWithBadge`.
- Memory injection goes **only** into `AdaptivePromptBundle::task_volatile_block` (`MAX_INJECTED_MEMORIES = 5`, `MEMORY_PROMPT_TOKEN_BUDGET = 400`), leaving `persistent_prefix` byte-for-byte identical.
- `MemoryCapturePolicy` defaults to `Ask`; `Off` stops capture/suggestions only (approved memories remain recallable unless deleted).
- Both `apps/desktop/src/main.rs` and `apps/cli/src/runtime.rs` must wire `.with_memory_repo(sqlite.clone())`.
- `crates/ui-egui`: zero business logic or I/O, `0 idle repaints`, AccessKit labels, Dark/Light WCAG 2.2 AA parity, `Simple Mode` clean.
- Verification gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --offline --locked -- -D warnings`, `cargo test --workspace --offline --locked`.

## Review Focus

1. **Unbound plain chat receiving Global memory:** `runtime.rs:9202-9210` previously dropped `task_volatile_block` when `!is_agentic_or_structured_turn`; verify plain chats still receive Global memories while leaving `persistent_prefix` intact. (Pinned in Task 3.)
2. **Project deletion orphaning vectors:** deleting a project must call `vector_store.delete_vectors_for_scope("memory:project:<id>")` in addition to SQLite `ON DELETE CASCADE`. (Pinned in Task 3.)
3. **Project switch leaking pending `Ask` candidates:** switching from Project A to Project B must hide Project A's unapproved `MemoryCandidate`s and reject approving a stale candidate into the wrong project. (Pinned in Task 3.)
4. **FTS5 special characters in user query (e.g., `c++`, `foo:bar`, unmatched quotes):** `search_memories_fts` / `search_decisions_fts` must sanitize queries safely and never fail the chat turn with an SQLite FTS5 syntax error. (Pinned in Task 2.)
5. **Re-flagging a dismissed conflict on repeated `Consolidate now`:** dismissing a conflict group must persist the dismissed pair key so subsequent consolidation runs skip it cleanly. (Pinned in Task 1 & Task 2.)

---

## File Structure

- Create: `crates/core/src/memory.rs` — Domain types, evidence validation, conflict detection, deterministic consolidation, `MemoryRetriever` (hybrid RRF + FTS5 fallback), and prompt formatter (`<untrusted_data source="memory">`).
- Modify: `crates/core/src/lib.rs`, `crates/core/src/domain.rs` (`AppSettings::memory_capture_policy`), `crates/core/src/slash_commands.rs` (`SlashCommand::Remember`), `crates/core/src/small_model/prompt_and_memory.rs` (`AdaptivePromptInput::memory_context_block`).
- Modify: `crates/core/src/ports/storage.rs` (`VectorStore::delete_vector`, `MemoryRepository`, `NoopMemoryRepository`), `crates/core/src/events.rs` (`AppCommand` / `AppEvent` variants), `crates/core/src/runtime.rs` (builder wiring, `MemoryCandidate` queue, `erro -> correção` episodic hook, prompt injection, delete-project vector cleanup, command handlers).
- Modify: `crates/storage/src/migrations.rs` (`CURRENT_DB_SCHEMA_VERSION = 13`, `MIGRATION_V13_SQL`), `crates/storage/src/sqlite.rs` (`delete_vector` + `MemoryRepository` impl + FTS5 query sanitizer).
- Modify: `apps/desktop/src/main.rs`, `apps/cli/src/runtime.rs` (`.with_memory_repo(sqlite.clone())`).
- Create: `crates/ui-egui/src/memory_view.rs` — Memory Inspector (`Memories` / `Decisions` sub-tabs, scope filter, search, add/edit/pin/delete/supersede/consolidate, capture policy selector).
- Modify: `crates/ui-egui/src/state.rs`, `crates/ui-egui/src/sidebar.rs`, `crates/ui-egui/src/app.rs`, `crates/ui-egui/src/chat_view.rs`, `crates/ui-egui/src/lib.rs`.
- Tests: `crates/core/tests/m13_memory.rs`, `crates/storage/tests/m13_memory_storage.rs`, `crates/ui-egui/tests/m13_memory_ui.rs`.

---

### Task 1: Core Memory Domain, Evidence Guard, Consolidation & Hybrid Retriever

**Files:**
- Create: `crates/core/src/memory.rs`
- Modify: `crates/core/src/lib.rs`, `crates/core/src/domain.rs` (add `memory_capture_policy: MemoryCapturePolicy`), `crates/core/src/slash_commands.rs` (add `SlashCommand::Remember { text: String }`), `crates/core/src/small_model/prompt_and_memory.rs` (`AdaptivePromptInput::memory_context_block`)
- Test: `crates/core/tests/m13_memory.rs`

**Interfaces:**
- Produces: `MemoryId`, `DecisionId`, `MemoryKind`, `MemoryCapturePolicy` (`Ask` default, `AutoWithBadge`, `Off`), `MemoryRecord`, `MemoryScopeFilter`, `DecisionStatus` (`Active`, `Superseded`, `Deprecated`), `DecisionRecord`, `MemoryCandidate`, `MemoryConsolidationReport`, `MemoryRetrievalItem`, `MAX_INJECTED_MEMORIES = 5`, `MEMORY_PROMPT_TOKEN_BUDGET = 400`, `memory_scope_key(project_id: Option<&ProjectId>) -> String`, `normalize_content_sha256(content: &str) -> String`, `validate_episodic_evidence_shape(evidence: Option<&EvidenceRef>) -> Result<(), MemoryValidationError>`, `validate_memory_record(&MemoryRecord) -> Result<(), MemoryValidationError>`, `consolidate_records(...) -> MemoryConsolidationPlan`, `format_memory_context_block(items: &[MemoryRetrievalItem], token_budget: usize, tokenizer: TokenizerProfile) -> String`, `MemoryRetriever::retrieve(...)`.

- [ ] **Step 1: Write failing tests in `crates/core/tests/m13_memory.rs`**
  - `episodic_rejects_none_note_and_nonzero_exit_and_accepts_verifiable_evidence`
  - `hybrid_retriever_fuses_fts_and_vectors_and_falls_back_cleanly_without_embeddings`
  - `retriever_excludes_superseded_deprecated_and_expired_non_pinned_and_caps_count_and_tokens`
  - `conflict_group_injects_at_most_one_item_preferring_pinned_then_newest`
  - `consolidation_dedups_by_sha256_purges_expired_non_pinned_and_skips_dismissed_conflict_pairs`
  - `adaptive_prompt_places_memory_only_in_task_volatile_block_preserving_persistent_prefix`
- [ ] **Step 2: Run targeted test to verify it fails**
  - `cargo test -p kestrel-core --test m13_memory --offline --locked` (expected: compile fail — `memory` module missing).
- [ ] **Step 3: Implement `crates/core/src/memory.rs` and wire exports + `AppSettings::memory_capture_policy` + `SlashCommand::Remember` + `AdaptivePromptInput::memory_context_block`**
  - Keep `persistent_prefix` untouched when `memory_context_block` is `Some(...)`; append strictly to `volatile_parts` inside `compose_adaptive_prompt`.
  - Wrap injected lines in `<untrusted_data source="memory">...</untrusted_data>` with `[mem:<short> | <scope> | <source_ref>]` / `[dec:<short> | active | <source_ref>]` and `[conflict]` marker when `conflict_group_id.is_some()`.
  - `conflict_pair_key(a, b)` sorts the two `id` strings lexicographically (`"<min>:<max>"`) so dismissal is order-independent.
- [ ] **Step 4: Run tests to verify pass**
  - `cargo test -p kestrel-core --test m13_memory --offline --locked`
  - Also run existing affected tests (`m9_small_model_optimization`, `slash_and_eval_97415_62841`, `storage_integration` if `AppSettings` literals exist — update any struct literals cleanly).
- [ ] **Step 5: Commit**
  - Stage Task 1 files? *Note:* keep workspace green across commits; if `storage_integration.rs` needs the new `AppSettings` field, include it in Task 1 or commit Task 1+2 cleanly at verified green checkpoints!

### Task 2: Storage Ports, SQLite `v13` Migration & FTS5/Vector Consistency

**Files:**
- Modify: `crates/core/src/ports/storage.rs` (`VectorStore::delete_vector`, `MemoryRepository`, `NoopMemoryRepository`)
- Modify: `crates/storage/src/migrations.rs` (`CURRENT_DB_SCHEMA_VERSION = 13`, `MIGRATION_V13_SQL`: `memories`, `memories_fts` + triggers, `decision_history`, `decision_history_fts` + triggers, `dismissed_memory_conflicts`)
- Modify: `crates/storage/src/sqlite.rs` (`delete_vector` + full `MemoryRepository` impl + `sanitize_fts5_query`)
- Modify: any test fakes implementing `VectorStore` (`NoopVectorStore`, `m10_6c_retrieval_subagents_packs.rs`, etc.)
- Test: `crates/storage/tests/m13_memory_storage.rs`

**Interfaces:**
- Consumes: Task 1 types (`MemoryRecord`, `DecisionRecord`, `DecisionStatus`, `MemoryScopeFilter`, `validate_memory_record`).
- Produces: `VectorStore::delete_vector(&self, id: &str, scope_key: &str)`, `MemoryRepository` methods (`upsert_memory`, `get_memory`, `list_memories`, `search_memories_fts`, `delete_memory`, `upsert_decision`, `get_decision`, `list_decisions`, `search_decisions_fts`, `supersede_decision`, `delete_decision`, `record_memory_access`, `purge_expired_memories`, `mark_conflict_group`, `clear_conflict_group`, `dismiss_conflict_pair`, `list_dismissed_conflicts`).

- [ ] **Step 1: Write failing tests in `crates/storage/tests/m13_memory_storage.rs`**
  - `migration_v12_to_v13_creates_tables_and_fts5_triggers`
  - `project_isolation_never_leaks_across_projects_or_global`
  - `fts5_query_sanitizer_handles_special_chars_and_unmatched_quotes`
  - `supersede_decision_updates_old_to_superseded_atomically`
  - `delete_memory_and_purge_expired_keep_fts5_and_vectors_consistent`
  - `dismissed_conflict_pair_persists_across_reopen`
- [ ] **Step 2: Run test to verify it fails**
  - `cargo test -p kestrel-storage --test m13_memory_storage --offline --locked`
- [ ] **Step 3: Implement `VectorStore::delete_vector`, `MemoryRepository`, `MIGRATION_V13_SQL`, and `SqliteStore` handlers**
  - Enforce `validate_memory_record` inside `handle_upsert_memory` so repository callers cannot bypass the `Episodic` evidence guard.
  - Inside `handle_delete_memory` / `handle_delete_decision`, remove the matching vector row in the same SQLite worker transaction (`DELETE FROM vector_entries WHERE id = ?1 AND scope_key = ?2`) so FTS5 and `VectorStore` stay atomically consistent.
- [ ] **Step 4: Run tests to verify pass**
  - `cargo test -p kestrel-storage --offline --locked`
- [ ] **Step 5: Verify checkpoint** (`fmt` + `clippy -p kestrel-core -p kestrel-storage --all-targets -- -D warnings`).

### Task 3: Runtime Wiring, Deterministic Episodic Hook, `TemporaryChat` Isolation & Project Cleanup

**Files:**
- Modify: `crates/core/src/events.rs` (`AppCommand` & `AppEvent` memory variants)
- Modify: `crates/core/src/runtime.rs` (`.with_memory_repo(...)`, in-memory `Vec<MemoryCandidate>` queue tagged with `(project_id, conversation_id)`, `is_agentic_or_structured_turn` update at `:9202-9210`, `handle_delete_project_cmd` vector cleanup at `:11409`, `/remember` handling, `erro -> correção` verified episodic hook using `EvidenceVerifier::verify`, non-GPU-evicting async embedding helper, `TemporaryChat` zero read/write guarantee)
- Modify: `apps/desktop/src/main.rs`, `apps/cli/src/runtime.rs` (`.with_memory_repo(sqlite.clone())`)
- Test: extend `crates/core/tests/m13_memory.rs` (or `m13_memory_runtime.rs`)

**Interfaces:**
- Consumes: Task 1 & Task 2 `MemoryRepository`, `MemoryRetriever`, `EvidenceVerifier::verify`.
- Produces: Runtime handling for `ListMemories`, `SaveMemory`, `DeleteMemory`, `TogglePinMemory`, `ListDecisions`, `SaveDecision`, `SupersedeDecision`, `DeleteDecision`, `ApproveMemoryCandidate`, `DismissMemoryCandidate`, `DismissMemoryConflict`, `ConsolidateMemories`, `SetMemoryCapturePolicy`, `SaveMessageToMemory` + corresponding `AppEvent`s (`MemoriesLoaded`, `DecisionsLoaded`, `MemoryCandidateSuggested`, `MemoryAutoSaved`, `MemoryConsolidationCompleted`, `MemoryOperationFailed`).

- [ ] **Step 1: Write failing runtime tests**
  - `ephemeral_temporary_chat_performs_zero_memory_reads_and_writes_even_in_auto_mode`
  - `plain_unbound_chat_receives_global_memory_in_volatile_block_only`
  - `pending_candidates_stay_isolated_per_project_and_reject_cross_project_approval`
  - `deleting_project_cleans_up_project_memory_vectors`
  - `verified_error_to_fix_creates_episodic_candidate_in_ask_and_persists_in_auto_with_badge`
- [ ] **Step 2: Run tests to verify failure**
- [ ] **Step 3: Implement `events.rs`, `runtime.rs`, `apps/desktop/src/main.rs`, and `apps/cli/src/runtime.rs`**
  - Track pending failed tool signatures per turn; only when a subsequent tool/command recovers and passes `EvidenceVerifier::verify` against the real workspace/ledger, construct an `Episodic` candidate (respecting `Ask` / `AutoWithBadge` / `Off`).
  - Never trigger embedding model loading/switching on the GPU provider — only embed if an already-loaded or separate non-evicting embedding provider is configured.
- [ ] **Step 4: Run tests to verify pass**
  - `cargo test -p kestrel-core -p kestrel-cli --offline --locked`

### Task 4: Memory Inspector UI, Chat Action & Badges (`crates/ui-egui`)

**Files:**
- Create: `crates/ui-egui/src/memory_view.rs`
- Modify: `crates/ui-egui/src/lib.rs`, `crates/ui-egui/src/state.rs` (`ActiveView::Memory`, memory UI state, event folding, command dispatch), `crates/ui-egui/src/sidebar.rs` (`Memory` entry under `WORKSPACE` group), `crates/ui-egui/src/app.rs` (render `ActiveView::Memory`), `crates/ui-egui/src/chat_view.rs` (`"Save to memory"` in message overflow menu, non-blocking `Ask` candidate card, `AutoWithBadge` chip — hidden in `TemporaryChat`)
- Test: `crates/ui-egui/tests/m13_memory_ui.rs`

- [ ] **Step 1: Write failing UI test `crates/ui-egui/tests/m13_memory_ui.rs`**
  - `memory_inspector_renders_memories_decisions_conflicts_and_policy_dark_light_zero_idle_repaints`
  - `temporary_chat_hides_memory_candidate_and_autosave_badges`
  - `accesskit_exposes_memory_inspector_controls`
- [ ] **Step 2: Run test to verify failure**
- [ ] **Step 3: Implement `memory_view.rs` and wire `state.rs` / `sidebar.rs` / `app.rs` / `chat_view.rs`**
  - Keep `Simple Mode` clean (no internal IDs, no raw JSON `evidence_ref` unless `advanced_mode == true`).
  - Keep hover action strip height fixed (`0` layout shift) when adding `"Save to memory"` to the `⋯` menu.
  - Reuse existing `theme.rs` tokens and `fastframe-ui` components.
- [ ] **Step 4: Run UI tests**
  - `cargo test -p kestrel-ui --offline --locked`

### Task 5: Final Verification, Release Checks & Atomic Commits

- [ ] **Step 1: Run full workspace gates**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --offline --locked -- -D warnings`
  - `cargo test --workspace --offline --locked`
- [ ] **Step 2: Update `docs/implementation/roadmap.md`** (mark `M13` status accurately as implemented, without claiming live `lemond` verification if not run).
- [ ] **Step 3: Commit atomically** on `feat/m10-6a-goal-integrity` (docs/spec/plan commit + green M13 implementation commit + any `learn_mode.jsonl` line committed separately).
