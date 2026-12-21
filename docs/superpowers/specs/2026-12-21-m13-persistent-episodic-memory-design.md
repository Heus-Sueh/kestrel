# M13 — Persistent & Episodic Memory Design Spec

**Date:** 2026-12-21  
**Branch:** `feat/m10-6a-goal-integrity`  
**Hardware Profile:** AMD Radeon RX 7600 (8 GB VRAM, `gfx1102`), Intel i7-8700K (6c/12t AVX2), 16 GB RAM, Linux x86_64  
**Status:** Approved (2026-12-21)

---

## 1. Intent & Why

Users currently have to repeat durable project context (architectural decisions, chosen crates, `AGENTS.md` rules, RX 7600 8 GB limits) in every new chat session, and verified bug/error fixes are forgotten across sessions so local models (1.7B–8B) repeat failed attempts.

At the same time, memory becomes counterproductive — causing users to disable it — if it records guesses/hallucinations as facts, resurfaces superseded decisions, leaks across projects or into Temporary Chats, bloats prompts / invalidates KV-cache, or captures items silently without user control.

M13 introduces a lean, deterministic, scope-isolated durable memory system built entirely over Kestrel's existing Rust runtime, SQLite FTS5, `VectorStore` (`M10.6c`), `EvidenceRef` (`state_store.rs`), and `BackgroundJobs`.

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- Persist **Global**, **Project**, and **Episodic** memories in SQLite `v13` (`memories` + `memories_fts`) plus per-project **Decision History** (`decision_history`).
- Enforce verification before persistence: **`Episodic` memories require a verifiable `EvidenceRef`** (`FileExists`, `CommandSuccess`, `ToolOutput`, or `UserConfirmed`); `EvidenceRef::Note` alone is rejected.
- Give `decision_history` explicit lifecycle status (`active` / `superseded` / `deprecated`) and `superseded_by`, retrieving **only `active`** decisions automatically.
- Combine SQLite FTS5 lexical retrieval and existing `VectorStore` dense retrieval via `rrf_fuse` (`retrieval.rs`), degrading cleanly to pure FTS5 when no embedding provider/model is configured.
- Inject at most **top 3–5** relevant items (`<= 400` tokens total) into `task_volatile_block` in `compose_adaptive_prompt`, preserving `persistent_prefix` and KV-cache stability.
- Guarantee **absolute zero read/write isolation** in `TemporaryChat` (`run_ephemeral_chat_turn*`) and strict scope isolation across projects (`memory:global` vs. `memory:project:<project_id>`).
- Default `MemoryCapturePolicy` to **`Ask`**, with UI selector for `Ask` / `AutoWithBadge` / `Off`, plus a full **Memory Inspector** (view, search, edit, pin, delete, consolidate, conflict visibility, Global vs. Project filter) with immediate FTS5 and `VectorStore` consistency.
- Run deterministic background consolidation (exact-hash/lexical dedup without fact loss, optional TTL expiration for non-pinned entries, and conflict flagging).

### Non-Goals
- Knowledge Graph (`memory_entities` / `memory_relations`) — deferred to a later optional extension.
- Replacing or migrating `execution_patterns` / `failure_patterns` (SQLite `v9`), which remain M9 offline diagnostics only.
- Running any auxiliary neural model or second GPU inference alongside the active chat model (RX 7600 8 GB VRAM).
- Changing `StructuredWorkingMemory` (`working_memory_states`), which remains active-turn runtime state.

### Anti-Goals (Failure even if it technically works)
- Silently writing LLM-inferred assumptions or unverified `Note` text into `Episodic` memory.
- Injecting memories into `persistent_prefix` (breaking KV-cache across turns).
- Returning `superseded` or `deprecated` decisions in automatic prompt injection.
- Leaking any Project A memory into Project B or any memory into `TemporaryChat`.
- Leaving stale vectors or FTS5 rows behind after editing, expiring, consolidating, or deleting a memory.

## 3. Constraints

- **Pure Rust, zero new Cargo dependencies, `unsafe_code = "forbid"`**, no Python.
- **No business logic or I/O in `crates/ui-egui`**; event-driven updates only (**0 idle repaints**), AccessKit semantics, Dark/Light WCAG 2.2 AA parity, `Simple Mode` clean.
- **Single local inference model active at a time** (RX 7600 8 GB VRAM); consolidation, dedup, conflict detection, and FTS5 retrieval run deterministically on CPU.
- **Untrusted data boundary:** injected memory text is wrapped as context data (never capable of overriding `GoalContract`, `InstructionAuthority`, or `PermissionManager`).
- **Both `apps/desktop/src/main.rs` and `apps/cli/src/runtime.rs`** must wire `.with_memory_repo(sqlite.clone())` so CLI and Desktop share identical behavior (avoiding the earlier `NoopLearnRepository` trap).

## 4. Approaches Considered

| Approach | Summary | Trade-offs | Outcome |
| --- | --- | --- | --- |
| **A — Lean 2-table schema (`memories` + `memories_fts` + `decision_history`)** | Unified store for Global/Project/Episodic + explicit-status decision log; reuses `VectorStore`, `rrf_fuse`, `EvidenceRef`, `BackgroundJobs`; keeps M9 `v9` tables untouched; defers Knowledge Graph. | Simple `v12 -> v13` migration, zero duplicate retrieval/UI logic, zero extra VRAM; no graph traversal yet. | **Picked by user** |
| **B — Reuse `execution_patterns` / `failure_patterns` (`v9`) for episodic** | Store facts in `memories` and wire `v9` failure tables into chat retrieval. | Splits FTS5, `VectorStore`, pinning, TTL, edits, and deletes across 3 tables; `failure_patterns` enforces `expires_at NOT NULL` and lacks `pinned`/`source_ref`. | Rejected |
| **C — Include Knowledge Graph (`memory_entities` / `memory_relations`) in `v13`** | Extract and query entity/relation triples immediately. | Brittle triple extraction on 4B–8B local models, higher latency/token overhead, larger error surface before flat + episodic memory is validated. | Rejected (deferred) |

## 5. Architecture & Design (Builder-Ready)

### 5.1 Core Domain & Policy (`crates/core/src/memory.rs`)

- **`MemoryKind`** (closed enum): `Global` | `Project` | `Episodic`.
- **`MemoryCapturePolicy`** (closed enum, default `Ask`, persisted on `AppSettings::memory_capture_policy` — governs *capture* only; recall of user-approved memories runs on all non-ephemeral turns):
  - `Ask`: queue candidate suggestions for explicit user approval (never persisted silently).
  - `AutoWithBadge`: automatically persist **only** verified candidates (`EvidenceRef::verify` passing for `Episodic`, or explicit user-stated durable facts/decisions), emit a subtle UI badge/notification referencing the saved memory ID, and allow one-click Edit/Undo/Delete.
  - `Off`: disable automatic capture and candidate suggestions; manual CRUD and recall of existing approved memories remain active (disabled only in `TemporaryChat` or by deleting entries). *(Builder call — user may override to suppress recall too.)*
- **`MemoryRecord`**:
  - `id: MemoryId` (ULID newtype)
  - `kind: MemoryKind`
  - `project_id: Option<ProjectId>` (`None` iff `kind == Global`; `Some(_)` required for `Project` and optional-or-scoped `Some(_)` for project `Episodic`; `Episodic` with `None` is only allowed when explicitly marked global by the user, otherwise inherits active `project_id`)
  - `title: String` (concise label, capped at 120 chars)
  - `content: String` (canonical fact/fix, capped at 1,000 chars)
  - `content_sha256: String` (SHA-256 hex of normalized lowercase trimmed `content`, reusing `sha2`)
  - `source_ref: String` (origin reference, e.g. `conv:<id>:msg:<id>`, `file:<rel_path>`, `cmd:<id>`, or `user:manual`)
  - `evidence_ref: Option<EvidenceRef>` (**mandatory** when `kind == Episodic`; constructor/validator strictly rejects `None` and `EvidenceRef::Note { .. }` for `Episodic`!)
  - `pinned: bool`
  - `conflict_group_id: Option<String>` (populated by consolidation when two active records in the same scope share high topic overlap with contradictory values/negations)
  - `expires_at: Option<i64>` (optional Unix timestamp TTL; ignored when `pinned == true`)
  - `access_count: u32`, `last_used_at: Option<i64>`
  - `created_at: i64`, `updated_at: i64`
- **`DecisionStatus`** (closed enum): `Active` | `Superseded` | `Deprecated`.
- **`DecisionRecord`**:
  - `id: DecisionId` (ULID newtype)
  - `project_id: ProjectId` (decisions are strictly project-scoped)
  - `title: String`
  - `summary: String`
  - `rationale: String`
  - `status: DecisionStatus` (default `Active`)
  - `superseded_by: Option<DecisionId>` (when transitioning an existing decision to `Superseded`, updates it atomically in the same transaction)
  - `source_ref: String`
  - `evidence_ref: Option<EvidenceRef>` (`Note` rejected when marked verified; user confirmation `UserConfirmed` allowed)
  - `created_at: i64`, `updated_at: i64`
- **Verification helper (`validate_episodic_evidence` + `EvidenceRef::verify`):**
  - **Runtime episodic capture:** MUST pass existing `EvidenceRef::verify` (`crates/core/src/state_store.rs`) against the real workspace filesystem and session execution ledger (never just enum shape).
  - **Repository defense-in-depth:** `MemoryRepository::upsert_memory` also rejects `None`, `EvidenceRef::Note { .. }`, and `CommandSuccess { exit_code != 0, .. }` for `Episodic` records.
  - **Manual creation (Inspector / CLI):** explicitly attaches `EvidenceRef::UserConfirmed` (user confirmation itself is the evidence); `FileExists` is only permitted when an active `project_root` exists. *(Builder call.)*
- **Hybrid Retrieval (`MemoryRetriever`)**:
  - Scope keys in `VectorStore`: `"memory:global"` and `"memory:project:<project_id>"`.
  - Decision vector scope key: `"decision:project:<project_id>"` (or indexed with prefix `"decision:<id>"` inside `"memory:project:<project_id>"` and filtered by `status == Active` in SQLite). *Builder call:* keep vectors for a project under `"memory:project:<project_id>"` with entry IDs `"mem:<id>"` and `"dec:<id>"` so a single `search_similar` call ranks memories and active decisions together before SQLite status/expiry filtering.
  - **Vector write & backfill policy (RX 7600 8 GB safe — builder call):** On save/edit/delete, remove any stale vector synchronously via `delete_vector` so outdated text is never recalled. Compute a new dense vector asynchronously **only** when an embedding model is already available without evicting/swapping the active GPU chat model (or via a separate non-GPU/remote provider); otherwise persist with FTS5 only. Provide a `Reindex` pass inside Consolidation to backfill missing vectors once an embedding model is available.
  - **Conflict behavior during retrieval (builder call):** When multiple active memories share a `conflict_group_id`, inject **at most one** (prefer `pinned`, else newest `updated_at`) annotated `[conflict]` so small 1.7B–8B models are never handed contradicting facts.
  - Combines FTS5 `MATCH` candidates (excluding expired non-pinned rows and non-`Active` decisions) with optional `VectorStore::search_similar` hits via `rrf_fuse` (`DEFAULT_RRF_K`), boosting `pinned` items mildly and breaking ties by recency (`updated_at`).
  - Falls back transparently to FTS5-only if no embedding provider/model is available or embedding call fails.
  - Caps injected selection at **`MAX_INJECTED_MEMORIES = 5`** (default target 3–5) and **`MEMORY_PROMPT_TOKEN_BUDGET = 400`** tokens (`TokenizerProfile`).
- **Prompt Injection Formatting (`format_memory_context_block`)**:
  - Placed strictly in **`AdaptivePromptBundle::task_volatile_block`** (never `persistent_prefix`).
  - Wrapped in `<untrusted_data source="memory">...</untrusted_data>` with concise bullet lines showing `[mem:<short_id> | scope | source_ref]` or `[dec:<short_id> | active | source_ref]`.
  - Never includes `superseded` / `deprecated` decisions or expired entries.
  - Never called in `run_ephemeral_chat_turn*` (`TemporaryChat`).
- **Deterministic Consolidation (`consolidate_scope`)**:
  - Purges expired non-pinned rows (`expires_at <= now && !pinned`) along with their FTS5 triggers and `VectorStore` entries.
  - Deduplicates identical `content_sha256` entries within the same `(scope, kind)` by keeping the oldest/pinned/highest-evidence record, summing `access_count`, preserving the richer `source_ref` list if needed, and deleting redundant rows + vectors.
  - Flags near-duplicate contradicting pairs in the same scope (high lexical token overlap + negation mismatch or distinct version/value literals) by assigning a shared `conflict_group_id` for explicit user resolution — never silently deleting conflicting facts! Records explicitly dismissed pair hashes in `dismissed_conflicts` (JSON list or table column) so clicking `Consolidate now` never re-flags an intentionally dismissed pair. *(Builder call.)*

### 5.2 Storage Ports & SQLite `v13` (`crates/core/src/ports/storage.rs`, `crates/storage/`)

- **Increment `CURRENT_DB_SCHEMA_VERSION` from `12` to `13`** in `crates/storage/src/migrations.rs`.
- **Add single-entry `delete_vector(&self, id: &str, scope_key: &str)`** to `VectorStore` trait (`storage.rs`) and implement in `SqliteStore` + all test fakes (`NoopVectorStore`, in-memory fakes).
- **New `MemoryRepository` trait** (`crates/core/src/ports/storage.rs`) + `NoopMemoryRepository` default + `SqliteStore` impl:
  - `upsert_memory`, `get_memory`, `list_memories(scope_filter, query, include_expired, limit)`, `search_memories_fts(project_id, query, now, limit)`, `delete_memory(id)` (also removes vector entry atomically/immediately)
  - `upsert_decision`, `get_decision`, `list_decisions(project_id, status_filter, limit)`, `supersede_decision(old_id, new_decision)` (single SQLite transaction), `delete_decision(id)` (also removes vector entry)
  - `record_memory_access(ids, now)`
  - `purge_expired_memories(now)` (returns deleted `(id, scope_key)` so caller cleans vectors cleanly)
  - `mark_conflict_group(ids, group_id)`
- **Tables (`MIGRATION_V13_SQL`)**:
  - `memories` (PK `id`, `kind`, `project_id REFERENCES projects(id) ON DELETE CASCADE`, `title`, `content`, `content_sha256`, `source_ref`, `evidence_ref_json`, `pinned`, `conflict_group_id`, `expires_at`, `access_count`, `last_used_at`, `created_at`, `updated_at`) + index on `(project_id, kind, pinned, updated_at DESC)` and `(content_sha256)`.
  - `memories_fts` (`VIRTUAL TABLE ... USING fts5(id UNINDEXED, title, content, source_ref, content='memories', content_rowid='rowid')` + `INSERT`/`UPDATE`/`DELETE` triggers keeping FTS5 consistent automatically).
  - `decision_history` (PK `id`, `project_id NOT NULL REFERENCES projects(id) ON DELETE CASCADE`, `title`, `summary`, `rationale`, `status NOT NULL`, `superseded_by`, `source_ref`, `evidence_ref_json`, `created_at`, `updated_at`) + index on `(project_id, status, updated_at DESC)`.
  - `decision_history_fts` (`VIRTUAL TABLE ... USING fts5(id UNINDEXED, title, summary, rationale, content='decision_history', content_rowid='rowid')` + triggers) so decision search works identically with or without embeddings.
- **Candidate Generation Mechanism (approved — Option 1: Deterministic + Explicit, zero extra LLM/VRAM):**
  - **Runtime episodic hook:** Tracks failed → succeeded tool/command recovery pairs within a turn/session. Only when the corrective step passes real `EvidenceRef::verify` (`FileExists`, `CommandSuccess { exit_code: 0 }`, or `ToolOutput`) is an `Episodic` candidate produced — preventing noisy entries on routine exit-0 commands.
  - **Explicit user triggers:** Quick `"Save to memory"` action on chat messages, `/remember` slash command, and Inspector `+ Add Memory` / `+ Add Decision` forms create `Global`/`Project` memories and `DecisionRecord` entries backed by `EvidenceRef::UserConfirmed`.
  - No `memory__propose` LLM tool is added in M13 (keeps tool schema budgets tight for 4B–8B local models).
- **Pending Memory Candidates (builder call):**
  - Owned in-memory by `crates/core` runtime (`Vec<MemoryCandidate>`) — NOT solely `crates/ui-egui` — tagged with `(project_id, conversation_id)` so CLI and Desktop share parity, switching projects never leaks a Project A candidate into Project B, and unapproved candidates drop cleanly on restart without touching SQLite.
- **Additional verified runtime seams to update:**
  - `crates/core/src/runtime.rs:9202-9210` (`is_agentic_or_structured_turn`): include `!memory_context_block.is_empty()` so plain unbound chats also receive Global memories via `task_volatile_block` while leaving `persistent_prefix` untouched.
  - `crates/core/src/runtime.rs:11409` (`handle_delete_project_cmd`): call `vector_store.delete_vectors_for_scope(&format!("memory:project:{}", project_id.as_str()))` when deleting a project so orphaned vectors are cleaned up immediately.

### 5.3 Runtime Integration (`crates/core/src/runtime.rs`)

- Wire `.with_memory_repo(Arc<dyn MemoryRepository>)` into runtime builder, `apps/desktop/src/main.rs`, and `apps/cli/src/runtime.rs`.
- Add `AppSettings::memory_capture_policy: MemoryCapturePolicy` (default `Ask`, serde default for backwards-compatible TOML loading).
- On normal persisted chat turns (`handle_send_message_with_images_cmd` — **never** `run_ephemeral_chat_turn*`):
  - Query `MemoryRetriever` for `(bound_project_id, latest_user_query)` on every normal persisted turn (retrieval of user-approved memories runs regardless of `memory_capture_policy`; it is disabled strictly in `TemporaryChat` or when no matching memories exist).
  - Pass formatted memory block into `AdaptivePromptInput::memory_context_block` (appended to `task_volatile_block` only, bounded at `<= 400` tokens).
  - Emit a non-intrusive `MemoryAutoSaved` / `MemoryCandidateSuggested` event when a verified episodic fix (`EvidenceRef` passing `validate_episodic_evidence`) completes or the user explicitly confirms a durable fact/decision.
- Add `AppCommand` variants: `ListMemories`, `SaveMemory`, `DeleteMemory`, `TogglePinMemory`, `ListDecisions`, `SaveDecision`, `SupersedeDecision`, `DeleteDecision`, `ApproveMemoryCandidate`, `DismissMemoryCandidate`, `ConsolidateMemories`, `SetMemoryCapturePolicy`.
- Add `AppEvent` variants: `MemoriesLoaded`, `DecisionsLoaded`, `MemoryCandidateSuggested`, `MemoryAutoSaved`, `MemoryConsolidationCompleted`, `MemoryOperationFailed`.
- Add optional `kestrel-core` consolidation dispatch via existing `BackgroundJobs` runner (or immediate deterministic command).

### 5.4 UI (`crates/ui-egui`)

- Add **`Memory`** tab inside the existing unified **`Workspace`** route (or sidebar item under `WORKSPACE` alongside `Knowledge`, `Skills`, `Prompts`, `Tools` — *builder call:* add `ActiveView::Memory` or sub-tab inside `Knowledge`? Keeping a compact **`Memory`** entry in the `WORKSPACE` group keeps it out of `Simple Mode`'s primary chat area and avoids overloading `Knowledge` document collections!).
- Inspector view (`crates/ui-egui/src/memory_view.rs`):
  - Filter toggle: `Global` / `Active Project` / `All` (only showing the active project's memories — never listing other projects' memories when scoped).
  - Sub-tabs: `Memories` (showing `Global`/`Project`/`Episodic` badges, `pinned` star, `conflict` warning badge, `source_ref` + `evidence_ref` summary, TTL expiry if set) and `Decisions` (showing `Active` / `Superseded` / `Deprecated` filter + "Supersede" action).
  - Search box (debounced FTS5 + hybrid trigger), manual `+ Add Memory` / `+ Add Decision`, inline Edit, Pin/Unpin, Delete with confirmation, and `Consolidate now` button.
  - Capture policy selector (`Ask` / `AutoWithBadge` / `Off`) synced with `AppSettings`.
- In `chat_view.rs` / `app.rs`:
  - `Ask` mode: compact non-blocking candidate approval pill/card (Approve / Edit / Dismiss) — never auto-saves silently.
  - `AutoWithBadge` mode: subtle badge on the turn showing `"Saved to memory"` with click-to-inspect/undo.
  - `TemporaryChat`: shows zero memory pills and never reads/writes memory.
- Maintain **0 idle repaints**, **AccessKit** labels, Dark/Light WCAG 2.2 AA tokens, zero I/O in `ui-egui`.

## 6. Verification Plan

1. **Core unit tests (`crates/core/tests/m13_memory.rs`):**
   - `Episodic` memory strictly rejects `None` and `EvidenceRef::Note` and non-zero `CommandSuccess`; accepts `FileExists`, `CommandSuccess { exit_code: 0 }`, `ToolOutput`, `UserConfirmed`.
   - Hybrid RRF retrieval merges FTS5 + `VectorStore` hits and degrades cleanly to FTS5-only with zero errors when no embedding provider exists.
   - `MemoryRetriever` excludes `superseded` / `deprecated` decisions and expired non-pinned records; respects `MAX_INJECTED_MEMORIES = 5` and `<= 400` token cap.
   - `compose_adaptive_prompt` places memory strictly in `task_volatile_block` and leaves `persistent_prefix` byte-for-byte identical with/without memory.
   - Consolidation purges expired non-pinned entries, deduplicates identical `content_sha256` without losing evidence/pin state, and marks conflicting pairs with `conflict_group_id`.
2. **Storage integration tests (`crates/storage/tests/m13_memory_storage.rs`):**
   - Migration `v12 -> v13` on an existing database + actual `memories_fts` and `decision_history_fts` `MATCH` queries.
   - Strict project isolation (Project A never returned when querying Project B or Global).
   - `delete_memory` / `delete_decision` / `purge_expired_memories` keep SQLite, FTS5, and `VectorStore` immediately consistent.
   - `supersede_decision` atomically marks old decision `Superseded` with `superseded_by = new.id`.
3. **Runtime isolation test:**
   - `TemporaryChat` (`run_ephemeral_chat_turn*`) performs zero memory reads and zero memory writes even with `MemoryCapturePolicy::AutoWithBadge` active and matching memories present.
4. **UI test (`crates/ui-egui/tests/m13_memory_ui.rs`):**
   - Inspector renders Global/Project memories, Decision statuses, conflict badge, and capture policy selector in Dark/Light with **0 idle repaints** and AccessKit labels.
5. **Standard gates:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --offline --locked -- -D warnings`
   - `cargo test --workspace --offline --locked`

## 7. Left to the Builder

- Exact lexical heuristic thresholds for conflict detection inside `consolidate_scope` (keep deterministic, conservative — prefer false negatives over noisy false conflicts).
- Exact ULID generation helper (reuse `ConversationId::new_ulid()` pattern).
- Optional `Settings → General` duplicate link to `memory_capture_policy` alongside the Memory Inspector control.
- Visual styling details matching existing `fastframe-ui` / `crates/ui-egui/src/theme.rs` tokens.
