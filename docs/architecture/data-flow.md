# Data Flow, State Diagrams & Persistence Architecture

**Date:** 2026-11-29 *(Revised post-M0 architectural review)*

---

## 1. Runtime Threading & Reliable Event Flow

Kestrel isolates the `egui` rendering thread from all I/O and separates **coalescible streaming text deltas** from **mandatory control/lifecycle events** so a burst of fast tokens can never cause dropped errors, cancellations, or persistence confirmations.

```mermaid
flowchart LR
    subgraph UIThread["UI Thread (eframe / egui)"]
        View["Passive Views + Incremental Cached Markdown"]
        State["UiViewState (in-memory cache)"]
    end

    subgraph Runtime["Background Tokio Runtime"]
        Core["kestrel-core Services + Task Registry"]
        Relay["Ordered StreamDelta Coalescer (<=60 Hz)"]
        Prov["kestrel-providers (HTTP / SSE)"]
    end

    subgraph StorageThread["Dedicated SQLite Worker Thread"]
        DB["rusqlite (WAL + verified FTS5)"]
        FS["TOML Settings + Blob Files + Keyring"]
    end

    View -- "AppCommand (bounded mpsc: 64)" --> Core
    Core -- "Text / Reasoning chunks" --> Relay
    Relay -- "Coalesced ordered deltas + request_repaint()" --> State
    Core -- "Mandatory ControlEvent (reliable bounded mpsc: 256, never dropped)" --> State
    State --> View
    Core <--> Prov
    Core <--> DB
    Core <--> FS
```

### Event Delivery & Ordering Contract

| Event Category | Mechanism | Backpressure / Drop Policy | Ordering Guarantee |
|---|---|---|---|
| **UI → Core commands (`AppCommand`)** | Bounded `mpsc` (capacity `64`) | Non-blocking `try_send` from UI callbacks (low-frequency user actions); logs/surfaces warning if unexpectedly saturated. | FIFO per sender. |
| **Streaming text & reasoning updates (`StreamDelta`)** | Per-stream ordered accumulator (`String` append buffer) flushed to UI on a ≤60 Hz (~16 ms) cadence + `egui::Context::request_repaint()` | **Coalesced, never discarded:** multiple incoming tokens merge in exact order into one chunk while the UI is busy, bounding repaint rate and preventing queue flooding. | Exact token order preserved per `(ConversationId, MessageId)`. |
| **Mandatory control & lifecycle events (`ControlEvent`)** | Dedicated bounded `mpsc` (capacity `256`) — covers `MessagePersisted`, `GenerationStarted`, `GenerationCompleted`, `GenerationStopped`, `GenerationFailed`, `ModelStateChanged`, `ProviderStatusChanged`, `DownloadCompleted/Failed`, `ConversationLoaded` | **Never dropped:** producer awaits capacity (`send().await`) if full rather than dropping. UI drains all pending control events each frame. | **Strict barrier:** Before emitting any terminal stream `ControlEvent` (`GenerationCompleted`, `GenerationStopped`, `GenerationFailed`), the background task flushes the stream's coalesced `StreamDelta` buffer first so no tail tokens arrive out-of-order after completion. |

### Partial Persistence Cadence (Verifiable Crash-Recovery Contract)
1. **Before HTTP request:** User prompt row is committed atomically to SQLite (along with conversation `updated_at` and deterministic title on turn 1). Only after persistence succeeds is `MessagePersisted` emitted and the provider request dispatched.
2. **Stream start:** Assistant message row is inserted with `status = 'streaming'` and `conversations.active_leaf_message_id` is updated atomically.
3. **During streaming (explicit checkpoint cadence):** Accumulated `content` and `reasoning` are checkpointed to SQLite every **2 seconds OR 2 KiB** of newly buffered text (whichever comes first), keeping disk writes negligible while bounding worst-case crash loss to ≤2 s / ≤2 KiB.
4. **Stream termination (`Completed`, `Stopped`, `Failed`):** Final text, reasoning, token usage/speed, error metadata, and terminal `status` are committed atomically in one transaction *before* emitting the terminal `ControlEvent` to the UI.
5. **Explicit cancellation:** `AppCommand::CancelGeneration { conversation_id }` triggers the active `CancellationToken`; the task stops reading the HTTP stream, flushes pending `StreamDelta`s, commits `status = 'stopped'` atomically, and emits `ControlEvent::GenerationStopped`.

---

## 2. Application State Diagrams

### 2.1 Chat Turn Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> PersistingUserPrompt : "SendMessage"
    PersistingUserPrompt --> EnsuringModelReady : "User message committed"
    EnsuringModelReady --> CoordinatingLocalModel : "Lemonade model unloaded"
    CoordinatingLocalModel --> LoadingModel : "Slot ready / idle unloaded"
    CoordinatingLocalModel --> Failed : "Active local stream conflict"
    LoadingModel --> Streaming : "Model loaded & stream opened"
    LoadingModel --> RecoveringPreviousModel : "Switch load failed after unload"
    RecoveringPreviousModel --> Failed : "Error reported (+ restore status)"
    EnsuringModelReady --> Streaming : "Model ready & stream opened"
    Streaming --> Streaming : "Coalesced deltas + 2s/2KiB checkpoint"
    Streaming --> Completed : "Flush deltas + final commit + ControlEvent"
    Streaming --> Stopped : "Cancel + flush + final commit + ControlEvent"
    Streaming --> Failed : "Error + flush + final commit + ControlEvent"
    Completed --> Idle
    Stopped --> Idle
    Failed --> Idle
```

### 2.2 Lemonade Provider Connection State

```mermaid
stateDiagram-v2
    [*] --> Unknown
    Unknown --> Probing : "Startup / Manual Refresh"
    Probing --> Connected : "GET {prefix}/health OK"
    Probing --> Offline : "Connection refused / Timeout"
    Probing --> AuthError : "HTTP 401 / 403"
    Offline --> Probing : "Retry / URL updated"
    AuthError --> Probing : "API key updated"
    Connected --> Probing : "Refresh / Request failed"
```

---

## 3. Persistence Architecture (`kestrel-storage`)

See [ADR-0003](../decisions/ADR-0003-persistence-sqlite-toml-keyring.md) for the rationale vs Jan's JSONL + `localStorage` split.

### 3.1 On-Disk Directory Layout (XDG / OS Standard)

Using standard platform directories (XDG on Linux, `%APPDATA%` on Windows, `~/Library/Application Support` on macOS), overridable exclusively via `--data-dir`:

```text
<app_config_dir>/kestrel/
└── settings.toml              # Versioned user preferences (schema_version = 1)

<app_data_dir>/kestrel/
├── kestrel.db                 # SQLite database (WAL mode, foreign_keys = ON, verified FTS5)
├── kestrel.db-wal
├── kestrel.db-shm
├── blobs/                     # Content-addressed attachments/images (M7)
│   └── <sha256_prefix>/<sha256>
└── logs/                      # Rotating structured log files
    └── kestrel.log
```

### 3.2 SQLite Schema v1 & FTS5 Verification

All schema changes execute through ordered, transactional SQL migrations tracked in `schema_migrations`. On database initialization (and enforced by an automated M1 integration test), `kestrel-storage` verifies that FTS5 is genuinely compiled into the bundled SQLite binary (`sqlite_compileoption_used('ENABLE_FTS5')` + creating `search_fts` and running a real `MATCH` query).

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);

CREATE TABLE providers (
    id TEXT PRIMARY KEY,                  -- e.g. "lemonade-local", ULID for custom
    kind TEXT NOT NULL,                   -- "lemonade" | "openai_compatible"
    display_name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_prefix TEXT NOT NULL DEFAULT '/v1',
    enabled INTEGER NOT NULL DEFAULT 1,
    api_key_ref TEXT,                     -- "keyring:<key>" | "env:<VAR>" | NULL (session-only; NEVER raw secret)
    config_json TEXT NOT NULL DEFAULT '{}', -- non-secret timeouts, headers, allow_insecure_http, custom models
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE assistants (
    id TEXT PRIMARY KEY,                  -- ULID
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    system_prompt TEXT NOT NULL DEFAULT '',
    default_provider_id TEXT,
    default_model_id TEXT,
    params_json TEXT NOT NULL DEFAULT '{}', -- sampling overrides
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE conversations (
    id TEXT PRIMARY KEY,                  -- ULID (monotonically sortable)
    title TEXT NOT NULL,
    provider_id TEXT,
    model_id TEXT,
    assistant_id TEXT,
    active_leaf_message_id TEXT,          -- persists active branch tip across restarts (M3+ / M6 switcher)
    system_prompt TEXT NOT NULL DEFAULT '',
    params_json TEXT NOT NULL DEFAULT '{}',
    archived INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_conversations_updated ON conversations(updated_at DESC);

CREATE TABLE messages (
    id TEXT PRIMARY KEY,                  -- ULID
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    parent_id TEXT REFERENCES messages(id) ON DELETE CASCADE, -- tree structure; deleting a node removes its downstream subtree transactionally
    role TEXT NOT NULL CHECK(role IN ('system', 'user', 'assistant', 'tool')),
    content TEXT NOT NULL DEFAULT '',
    reasoning TEXT,                       -- optional thinking/CoT text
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
    id TEXT PRIMARY KEY,                  -- ULID (populated in M7)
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

-- Durable user-authored per-model preferences (survives catalog refreshes)
CREATE TABLE model_user_settings (
    provider_id TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    sampling_params_json TEXT NOT NULL DEFAULT '{}',
    capability_overrides_json TEXT NOT NULL DEFAULT '{}',
    context_length_override INTEGER,      -- optional user-configured context window for remote models
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (provider_id, model_id)
);

-- Full-text search index over conversation titles and message contents
CREATE VIRTUAL TABLE search_fts USING fts5(
    conversation_id UNINDEXED,
    message_id UNINDEXED,
    title,
    content
);
```

### 3.3 Domain Semantics, Parameter Precedence & Policies

- **Message tree semantics (consistent from M3 through M6):**
  - Every message links to its predecessor via `parent_id`; `conversations.active_leaf_message_id` tracks the active branch tip persisted across restarts.
  - **Edit user message / Regenerate assistant reply:** Creates a non-destructive sibling row under the same `parent_id` and updates `active_leaf_message_id` atomically in SQLite. If the subsequent inference fails mid-stream, the sibling row persists cleanly as `status = 'error'` with its partial text (and the prior sibling branch remains intact). M6 adds the `< 1/2 >` switcher UI with zero schema rewrite.
  - **Edit assistant message:** Creates a sibling row with updated text without triggering re-generation.
  - **Delete message:** Deletes the selected message and its downstream subtree (`ON DELETE CASCADE`) + corresponding `search_fts` rows inside a single transaction after confirmation, repointing `active_leaf_message_id` to the deleted node's `parent_id` (or latest surviving sibling).
  - **Continue stopped reply:** Capability-gated per model (`ModelCapabilities::supports_assistant_prefill == Supported`); reopens the stopped assistant row and resumes via assistant-prefix prefill.
  - **Same-thread input while streaming:** Send is disabled while the current conversation is actively streaming (user clicks Stop / presses `Esc` first); no persisted draft queue in M3.
- **Conversation auto-titling:** Deterministic clean truncation of the first user prompt (trimmed single line, ≤60 chars, always manually editable)—zero extra LLM calls, zero hidden VRAM/token cost.
- **Sampling parameter precedence:** Resolved dynamically at request time via `Conversation overrides > Assistant defaults > Per-model user settings (model_user_settings) > App Inference Defaults (settings.toml)`. Non-standard samplers (`top_k`, `min_p`, penalties) are filtered automatically when the target model's `ModelCapabilities::supports_extended_samplers != Supported`.
- **Context window & overflow policy:**
  - `ChatService` never silently truncates conversation history; it sends the active branch verbatim and surfaces typed `ProviderError::ContextLimitExceeded` if the limit is hit.
  - Composer context gauge displays server-reported `last_turn_tokens / ctx_size` when window size is known (from Lemonade options or `model_user_settings.context_length_override`), or `last_turn_tokens` only when unknown—never fabricating token counts and adding zero heavy tokenizer dependencies.
- **Secrets policy (strict zero-disk):** `providers.api_key_ref` stores `"keyring:<entry>"`, `"env:<VAR_NAME>"`, or `NULL` (session-only in-memory key cleared on exit). If no OS keyring daemon is active on Linux, Kestrel refuses plaintext disk writes and directs the user to `env:VAR_NAME` or session-only entry. Windows Credential Manager and macOS Keychain are documented and tested alongside Linux Secret Service.
- **Data directory & Reset policy:** Data directory path is read-only in Settings (with an **Open Data Folder** action) and configurable solely via `--data-dir` CLI flag. **Reset Settings** resets `settings.toml` defaults only and never silently deletes SQLite conversations or providers.

### 3.4 Startup Recovery & Clean Shutdown
- **Unclean shutdown recovery:** On startup, `kestrel-storage` transitions any orphaned `status IN ('streaming', 'pending')` messages from a previous crashed run to `status = 'stopped'` in a single transaction, preserving all checkpointed text.
- **Atomic TOML settings:** Write to `settings.toml.tmp`, `sync_all()`, then atomic `rename` over `settings.toml`.
- **Safe shutdown:** Closing the window cancels active streams (flushing final deltas and persisting `status = 'stopped'`), signals the SQLite worker thread to drain queued writes and run `PRAGMA wal_checkpoint(PASSIVE)`, then exits cleanly.

---

## 4. UI Rendering & Incremental Caching Pipeline (`kestrel-ui`)

1. **Lazy conversation loading:** Opening Kestrel loads only the sidebar summary list (`id`, `title`, `updated_at`, `model_id`). Selecting a conversation loads its active branch asynchronously into `ActiveConversationCache`.
2. **Incremental per-block Markdown cache:** Each `MessageId` stores `(content_revision, Vec<CachedBlock>)` where syntax-highlighted code blocks cache their `egui::text::LayoutJob`.
   - **Historical messages:** Never re-parsed or re-highlighted across frames unless theme, font scale, or wrap width changes.
   - **Actively streaming message:** Completed top-level Markdown blocks (paragraphs, headings, closed fenced code blocks, lists) are frozen in `CachedBlock`; incoming coalesced deltas re-parse **only the trailing open block** rather than re-parsing the entire message on every token.
3. **Viewport virtualization:** The conversation scroll view tracks measured per-message heights and skips layout/painting for messages outside `[viewport_top - overscan, viewport_bottom + overscan]`.
4. **Idle CPU discipline:** Zero background timers in `egui::App::update()`. Repaints are purely event-driven (`input`, coalesced `StreamDelta`, or `ControlEvent`), except for an explicit 5 s timer only while the user has the **Hardware** tab open.
