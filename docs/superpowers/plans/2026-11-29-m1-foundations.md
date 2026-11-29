# M1 Foundations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build Kestrel's M1 foundation — an inverted Ports & Adapters Cargo workspace with headless core contracts and event runtime, SQLite WAL + verified FTS5 + versioned TOML + strict zero-disk secret storage, remote endpoint security guards, a minimal event-driven `egui`/`eframe` desktop shell, clean shutdown, and the first recorded release baseline.

**Architecture:** `kestrel-core` owns all domain models, port traits, typed errors, and the split reliable-control / coalesced-delta event runtime with zero dependency on HTTP, SQLite, or `egui`. `kestrel-storage`, `kestrel-providers`, and `kestrel-ui` depend inward on `kestrel-core`, and `apps/desktop` (`kestrel-desktop`) serves as the thin composition root wiring concrete adapters into `AppCore` and launching `eframe`.

**Tech Stack:** Rust 2024 edition (`resolver = "2"`, MSRV `1.95`, host-tested `1.98.1`), `egui`/`eframe` `0.37` (AccessKit enabled), `tokio` `1.54` + `tokio-util`, `rusqlite` `0.43` (`bundled`, WAL + FTS5), `serde`/`serde_json`/`toml`, `keyring`, `thiserror`, `tracing`/`tracing-subscriber`, `ulid`, `url`, `dirs`.

**Spec:** `docs/superpowers/specs/2026-11-29-kestrel-design.md` (with detailed contracts in `AGENTS.md`, `docs/architecture/overview.md`, `docs/architecture/provider-system.md`, `docs/architecture/data-flow.md`, `docs/benchmarks/baseline.md`, and `docs/implementation/roadmap.md`).

## Global Constraints

- Workspace location: `/home/heus/Work/kestrel`.
- Rust edition `2024`, Cargo `resolver = "2"`, `rust-version = "1.95"`.
- Enforce `unsafe_code = "forbid"` via `[workspace.lints.rust] unsafe_code = "forbid"` in root `Cargo.toml` and `[lints] workspace = true` in every workspace member crate.
- Strict inverted dependency DAG: `kestrel-core` MUST NOT depend on `kestrel-storage`, `kestrel-providers`, `kestrel-ui`, `egui`, `eframe`, `reqwest`, `rusqlite`, or `keyring`. `kestrel-ui` MUST NOT depend on `kestrel-storage` or `kestrel-providers`.
- No business logic, HTTP, SQLite, keyring, or file I/O inside `crates/ui-egui`, and no continuous repaint loops in `eframe::App::update()`.
- Zero decorative UI: M1 UI renders only working surfaces (collapsible sidebar shell, Settings → General & Appearance, clear M1 status) — no fake chat composer or fake model buttons.
- Zero plaintext API keys on disk: secrets resolve strictly via `keyring:<id>`, `env:<VAR_NAME>`, or session-only memory.
- Verification gate before closing M1: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`, plus real release-build startup/idle/Wayland measurements logged in `docs/benchmarks/baseline.md`.

## Review Focus

1. **Corrupted or future-version `settings.toml` on startup:** Hand-edited invalid TOML or a `schema_version > 1` file must return a typed `StorageError` without silently overwriting or deleting the user's file (pinned in Task 3).
2. **Non-loopback HTTP URL edge cases (`0.0.0.0`, LAN IPv4, embedded credentials `http://user:pass@host`):** Sending credentials over plain HTTP to non-loopback hosts (including `0.0.0.0`) must be rejected with `ProviderError::InsecureEndpointBlocked` unless explicitly opted in; embedded URL credentials must always be rejected (pinned in Task 4).
3. **Mid-stream crash leaving `streaming`/`pending` rows in SQLite:** Reopening `kestrel.db` must transition orphaned `streaming`/`pending` rows to `stopped` while preserving their checkpointed text and leaving `completed` rows untouched (pinned in Task 3).
4. **High-rate token bursts preceding a terminal control event:** Rapid streaming updates must coalesce in exact token order, never drop `ControlEvent::GenerationCompleted` / `GenerationFailed`, and flush all buffered text strictly *before* the UI observes the terminal control event (pinned in Task 2).
5. **Deleting a middle message in a branched tree:** Must transactionally cascade-delete the downstream subtree, purge matching `search_fts` rows, and update `conversations.active_leaf_message_id` to a valid surviving node rather than leaving a dangling pointer (pinned in Task 3).

---

## File Structure Overview

```text
/home/heus/Work/kestrel/
├── .gitignore
├── Cargo.toml                                # Workspace root + shared deps + [workspace.lints.rust]
├── apps/desktop/
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs                           # CLI args (--data-dir, --log-level, --measure-startup), logging, composition root
│       └── paths.rs                          # XDG/OS config & data dir resolution with --data-dir override
└── crates/
    ├── core/
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── error.rs                      # CoreError, ProviderError, StorageError
    │       ├── domain.rs                     # IDs, RecipeId/BackendId, capabilities, settings, conversation/message types
    │       ├── ports/
    │       │   ├── mod.rs
    │       │   ├── provider.rs               # AiProvider, ModelLifecycle, ModelCatalog, ModelOptions, HardwareTelemetry, ProviderRegistry
    │       │   └── storage.rs                # ConversationRepository, ProviderRepository, ModelSettingsRepository, SettingsStore, SecretStore
    │       ├── events.rs                     # AppCommand, ControlEvent, StreamDelta, StreamDeltaCoalescer, RepaintSignal
    │       └── runtime.rs                    # AppCore command loop, SettingsService, clean shutdown
    ├── storage/
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── migrations.rs                 # schema_migrations runner + SQLite v1 DDL + FTS5 runtime check
    │       ├── sqlite.rs                     # Dedicated SQLite worker thread implementing core repository ports
    │       ├── settings_toml.rs              # Atomic versioned settings.toml implementing SettingsStore
    │       └── secrets.rs                    # Strict zero-disk SecretStore (keyring + env: + session memory)
    ├── providers/
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── security.rs                   # URL validation + non-loopback plain-HTTP credential guard
    │       └── defaults.rs                   # Default Lemonade provider config factory (127.0.0.1:13305, /v1)
    └── ui-egui/
        ├── Cargo.toml
        └── src/
            ├── lib.rs
            ├── theme.rs                      # Dark/Light palette tokens + font scaling
            ├── state.rs                      # Passive UiViewState + ControlEvent/StreamDelta folding
            ├── repaint.rs                    # EguiRepaintSignal implementing core RepaintSignal
            └── app.rs                        # KestrelApp (eframe::App), sidebar shell, Settings (General + Appearance), AccessKit labels
```

---

### Task 1: Workspace Scaffold and Core Domain + Port Contracts (`kestrel-core`)

**Files:**
- Create: `.gitignore`
- Create: `Cargo.toml`
- Create: `crates/core/Cargo.toml`
- Create: `crates/core/src/lib.rs`
- Create: `crates/core/src/error.rs`
- Create: `crates/core/src/domain.rs`
- Create: `crates/core/src/ports/mod.rs`
- Create: `crates/core/src/ports/provider.rs`
- Create: `crates/core/src/ports/storage.rs`
- Test: `crates/core/tests/domain_and_ports.rs`

**Interfaces:**
- Consumes: none (workspace leaf).
- Produces:
  - IDs & open identifiers: `ConversationId(String)`, `MessageId(String)`, `ProviderId(String)`, `ModelId(String)`, `RecipeId(String)`, `BackendId(String)` (plus `new_ulid()` helpers).
  - Capability types: `CapabilitySupport { Supported, Unsupported, Unknown }`, `ProviderCapabilities`, `ModelCapabilities`, `ModelLoadPolicy { SingleActiveAutoUnload, ServerManaged, ManualOnly }`.
  - Domain models: `AppSettings` (`schema_version: u32` = `1`, `theme: ThemePreference`, `font_scale: f32`, `sidebar_collapsed: bool`, `window_size: [f32; 2]`, `model_load_policy: ModelLoadPolicy`, `auto_unload_on_switch: bool`), `ProviderConfig`, `ProviderKind`, `SecretRef { Keyring(String), EnvVar(String), SessionOnly }`, `ModelInfo`, `ConversationSummary`, `Message`, `MessageRole`, `MessageStatus`, `ChatRequest`, `ChatStreamEvent`, `FinishReason`, `TokenUsage`, `ModelUserSettings`.
  - Typed errors: `CoreError`, `ProviderError` (including `InsecureEndpointBlocked`), `StorageError` (including `UnsupportedSchemaVersion`, `InvalidConfig`, `Fts5Unavailable`, `KeyringUnavailable`).
  - Ports: `AiProvider`, `ModelLifecycle`, `ModelCatalog`, `ModelOptions`, `HardwareTelemetry`, `ProviderRegistry`, `ConversationRepository`, `ProviderRepository`, `ModelSettingsRepository`, `SettingsStore`, `SecretStore`.

- [ ] **Step 1: Initialize git repository and create `.gitignore` + root `Cargo.toml`**

Initialize git inside `/home/heus/Work/kestrel`, add `.gitignore` (`target/`, `*.db`, `*.db-wal`, `*.db-shm`), and write root `Cargo.toml` with `members = ["crates/core"]` (expanding members as each crate is added), `resolver = "2"`, `[workspace.package] edition = "2024", rust-version = "1.95"`, `[workspace.lints.rust] unsafe_code = "forbid"`, and shared `[workspace.dependencies]`.

- [ ] **Step 2: Write the failing integration test `crates/core/tests/domain_and_ports.rs`**

```rust
use kestrel_core::domain::{
    AppSettings, BackendId, CapabilitySupport, ModelCapabilities, RecipeId, SecretRef,
};
use kestrel_core::error::StorageError;
use kestrel_core::ports::provider::ProviderRegistry;

#[test]
fn open_backend_and_recipe_ids_preserve_unknown_server_values() {
    let backend = BackendId::new("npu-future-v2");
    let recipe = RecipeId::new("custom-engine");
    assert_eq!(backend.as_str(), "npu-future-v2");
    assert_eq!(recipe.as_str(), "custom-engine");
}

#[test]
fn model_capabilities_default_conservatively() {
    let caps = ModelCapabilities::default();
    assert_eq!(caps.supports_assistant_prefill, CapabilitySupport::Unknown);
    assert_eq!(caps.supports_extended_samplers, CapabilitySupport::Unknown);
    assert_eq!(caps.supports_reasoning, CapabilitySupport::Unknown);
    assert_eq!(caps.context_length, None);
}

#[test]
fn secret_ref_rejects_raw_plaintext_values() {
    assert_eq!(
        SecretRef::parse("keyring:openai-prod").unwrap(),
        SecretRef::Keyring("openai-prod".into())
    );
    assert_eq!(
        SecretRef::parse("env:OPENAI_API_KEY").unwrap(),
        SecretRef::EnvVar("OPENAI_API_KEY".into())
    );
    assert!(matches!(
        SecretRef::parse("sk-raw-secret-12345"),
        Err(StorageError::InvalidSecretRef(_))
    ));
}

#[test]
fn settings_validate_schema_version() {
    let valid = AppSettings::default();
    assert_eq!(valid.schema_version, AppSettings::CURRENT_SCHEMA_VERSION);
    assert!(valid.validate().is_ok());

    let future = AppSettings {
        schema_version: AppSettings::CURRENT_SCHEMA_VERSION + 1,
        ..Default::default()
    };
    assert!(matches!(
        future.validate(),
        Err(StorageError::UnsupportedSchemaVersion { found: 2, supported: 1 })
    ));
}

#[test]
fn provider_registry_preserves_insertion_order_and_replaces_in_place() {
    let registry = ProviderRegistry::new();
    assert!(registry.is_empty());
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p kestrel-core --test domain_and_ports` (in `/home/heus/Work/kestrel`)
Expected: FAIL because `crates/core` modules do not exist yet.

- [ ] **Step 4: Implement `crates/core` domain types, errors, and port traits**

Create `crates/core/Cargo.toml` (with `[lints] workspace = true` and ONLY domain dependencies: `serde`, `serde_json`, `thiserror`, `tokio` with `sync`/`rt`/`time`, `tokio-util`, `futures-core`, `ulid`, `tracing`), `error.rs`, `domain.rs`, `ports/provider.rs`, `ports/storage.rs`, `ports/mod.rs`, and `lib.rs`.
Ensure every async port trait is object-safe (`BoxFuture<'_, Result<..., ...>>` returning `Pin<Box<dyn Future<...> + Send + '_>>`) so `Arc<dyn Port>` works cleanly across adapters and in-memory test fakes.

- [ ] **Step 5: Run tests and lints to verify Task 1 passes**

Run: `cargo test -p kestrel-core && cargo clippy -p kestrel-core --all-targets`
Expected: PASS with 0 warnings.

- [ ] **Step 6: Commit**

```bash
git add .gitignore Cargo.toml Cargo.lock crates/core
git commit -m "feat(core): scaffold workspace and define domain contracts and ports"
```

---

### Task 2: Split Event Runtime, Ordered StreamDelta Coalescer & SettingsService (`kestrel-core`)

**Files:**
- Create: `crates/core/src/events.rs`
- Create: `crates/core/src/runtime.rs`
- Modify: `crates/core/src/lib.rs`
- Test: `crates/core/tests/event_runtime.rs`

**Interfaces:**
- Consumes: Task 1 types (`AppSettings`, `ConversationId`, `MessageId`, `CoreError`, `SettingsStore`, `ConversationRepository`, `ProviderRepository`, `SecretStore`).
- Produces:
  - `pub trait RepaintSignal: Send + Sync { fn request_repaint(&self); }`
  - `AppCommand` (`LoadInitialState`, `UpdateSettings(AppSettings)`, `ResetSettings`, `Shutdown`)
  - `ControlEvent` (`InitialStateLoaded { settings: AppSettings, conversations: Vec<ConversationSummary> }`, `SettingsUpdated(AppSettings)`, `GenerationCompleted { conversation_id, message_id }`, `GenerationFailed { conversation_id, message_id, error: String }`, `ErrorBanner(String)`, `ShutdownComplete`)
  - `StreamDelta { pub conversation_id: ConversationId, pub message_id: MessageId, pub content_append: String, pub reasoning_append: String }`
  - `StreamDeltaCoalescer` with `push_content(&self, conv_id, msg_id, chunk)`, `push_reasoning(&self, conv_id, msg_id, chunk)`, `drain_ready(&self) -> Vec<StreamDelta>`, and `flush_stream(&self, conv_id, msg_id)` (barrier called strictly before terminal `ControlEvent`).
  - `CoreHandle` (`send_command(&self, cmd: AppCommand) -> Result<(), CoreError>`, `try_recv_control(&mut self) -> Option<ControlEvent>`, `drain_stream_deltas(&self) -> Vec<StreamDelta>`, `command_sender(&self) -> mpsc::Sender<AppCommand>`, `shutdown_token(&self) -> CancellationToken`).
  - `AppCore::spawn(deps: CoreDependencies, repaint: Arc<dyn RepaintSignal>) -> (CoreHandle, JoinHandle<()>)` with bounded `AppCommand` (`64`) and never-dropped `ControlEvent` (`256`, `send().await`).

- [ ] **Step 1: Write the failing runtime & coalescer tests in `crates/core/tests/event_runtime.rs`**

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use kestrel_core::domain::{AppSettings, ConversationId, MessageId, ThemePreference};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal, StreamDeltaCoalescer};
use kestrel_core::runtime::{AppCore, CoreDependencies};

#[tokio::test]
async fn coalescer_merges_burst_in_exact_order_before_terminal_control_event() {
    // Push 500 small content chunks + 100 reasoning chunks via StreamDeltaCoalescer,
    // verify repaint notifications stay bounded, invoke flush_stream barrier before
    // emitting ControlEvent::GenerationCompleted, and assert drained deltas concatenate
    // to the exact original 500-token sequence with zero drops and zero post-terminal tails.
}

#[tokio::test]
async fn control_channel_never_drops_events_under_backpressure() {
    // Fill ControlEvent channel (capacity 256) with 300 events from a background producer
    // while consumer drains them; assert all 300 arrive in exact FIFO order with zero loss.
}

#[tokio::test]
async fn app_core_loads_updates_resets_settings_and_shuts_down_cleanly() {
    // Wire AppCore with in-memory FakeSettingsStore + FakeRepos + CountingRepaintSignal.
    // Send LoadInitialState -> receive InitialStateLoaded.
    // Send UpdateSettings (ThemePreference::Light, font_scale = 1.15) -> receive SettingsUpdated and verify fake store persisted it.
    // Send ResetSettings -> receive SettingsUpdated(AppSettings::default()).
    // Send Shutdown -> receive ShutdownComplete and JoinHandle finishes within 1s.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-core --test event_runtime`
Expected: FAIL because `events` and `runtime` modules do not exist.

- [ ] **Step 3: Implement `crates/core/src/events.rs` and `crates/core/src/runtime.rs`**

Implement `StreamDeltaCoalescer` using a `std::sync::Mutex<HashMap<(ConversationId, MessageId), StreamDelta>>` (held only for O(1) string append/take, never across `.await`) with a 16 ms repaint throttle window (≤60 Hz) and an explicit `flush_stream` method that forces immediate repaint readiness before any terminal `ControlEvent::Generation*` is sent on the reliable `mpsc::channel(256)` via `.send().await`. Implement `AppCore::spawn` handling `LoadInitialState`, `UpdateSettings`, `ResetSettings`, and `Shutdown`.

- [ ] **Step 4: Run tests and clippy to verify Task 2 passes**

Run: `cargo test -p kestrel-core && cargo clippy -p kestrel-core --all-targets`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): add split reliable control event runtime and ordered stream coalescer"
```

---

### Task 3: SQLite WAL + Verified FTS5, Versioned TOML Settings & Strict Zero-Disk Secrets (`kestrel-storage`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/storage"` to `members`)
- Create: `crates/storage/Cargo.toml`
- Create: `crates/storage/src/lib.rs`
- Create: `crates/storage/src/migrations.rs`
- Create: `crates/storage/src/sqlite.rs`
- Create: `crates/storage/src/settings_toml.rs`
- Create: `crates/storage/src/secrets.rs`
- Test: `crates/storage/tests/storage_integration.rs`

**Interfaces:**
- Consumes: Task 1 ports (`ConversationRepository`, `ProviderRepository`, `ModelSettingsRepository`, `SettingsStore`, `SecretStore`, `StorageError`, `AppSettings`, `SecretRef`, `ConversationSummary`, `Message`, `MessageStatus`, `ProviderConfig`, `ModelUserSettings`).
- Produces:
  - `SqliteStore::open(db_path: PathBuf) -> Result<SqliteStore, StorageError>` (spawns dedicated SQLite worker thread, runs migrations + FTS5 runtime check + orphan crash recovery, implements `ConversationRepository`, `ProviderRepository`, `ModelSettingsRepository`, and `pub async fn shutdown(&self) -> Result<(), StorageError>` running `PRAGMA wal_checkpoint(PASSIVE)`).
  - `TomlSettingsStore::new(path: PathBuf) -> TomlSettingsStore` (implements `SettingsStore` with atomic `tmp` + `sync_all` + `rename` and `reset()` touching only `settings.toml`).
  - `StrictSecretStore::new(service_name: impl Into<String>) -> StrictSecretStore` (implements `SecretStore`: resolves `keyring:<id>` via `keyring::Entry`, `env:<VAR>` via `std::env::var`, and `SessionOnly` via in-memory `RwLock<HashMap<ProviderId, String>>`; refuses plaintext disk storage).

- [ ] **Step 1: Add `crates/storage` to workspace and write failing integration tests in `crates/storage/tests/storage_integration.rs`**

```rust
#[tokio::test]
async fn sqlite_verifies_fts5_at_runtime_and_executes_match_query() {
    // Open SqliteStore in TempDir. Assert startup succeeded (ENABLE_FTS5 == 1).
    // Create conversation + message containing "Vulkan RDNA3 llama.cpp",
    // search via FTS5 MATCH "RDNA3", assert conversation & message returned.
}

#[tokio::test]
async fn sqlite_startup_recovers_orphaned_streaming_rows_without_touching_completed() {
    // Seed a DB with one 'streaming' message ("partial text"), one 'pending' message,
    // and one 'completed' message ("done"). Reopen SqliteStore on same file.
    // Assert 'streaming' and 'pending' became 'stopped' with "partial text" intact,
    // and 'completed' stayed 'completed'.
}

#[tokio::test]
async fn deleting_middle_message_cascades_subtree_purges_fts_and_repoints_active_leaf() {
    // Build tree: u1 -> a1 -> u2 -> a2 (active_leaf = a2), plus sibling a1_alt under u1.
    // Delete a1. Assert u2 and a2 are deleted, search_fts no longer matches u2/a2 text,
    // a1_alt survives, and conversations.active_leaf_message_id points to a valid surviving node (a1_alt or u1).
}

#[tokio::test]
async fn toml_settings_atomic_roundtrip_reset_and_rejects_corrupt_or_future_schema() {
    // Missing file -> returns AppSettings::default().
    // Save modified settings -> reopen -> values match.
    // Write invalid TOML -> load returns Err(StorageError::InvalidConfig(_)) and does NOT overwrite file.
    // Write schema_version = 99 -> load returns Err(StorageError::UnsupportedSchemaVersion { found: 99, supported: 1 }) and does NOT overwrite file.
    // Reset -> restores default schema_version = 1 TOML atomically.
}

#[tokio::test]
async fn strict_secret_store_resolves_env_and_session_and_never_writes_plaintext_files() {
    // Test SecretRef::EnvVar resolution, SessionOnly in-memory set/get/clear,
    // and verify zero secret files are created in TempDir.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-storage --test storage_integration`
Expected: FAIL because `crates/storage` implementation does not exist yet.

- [ ] **Step 3: Implement `migrations.rs`, `sqlite.rs`, `settings_toml.rs`, `secrets.rs`, and `lib.rs`**

- `migrations.rs`: Enable `WAL`, `synchronous = NORMAL`, `foreign_keys = ON`, `busy_timeout = 5000`; check `SELECT sqlite_compileoption_used('ENABLE_FTS5')` returning `StorageError::Fts5Unavailable` if `0`; run transactional v1 DDL exactly matching `docs/architecture/data-flow.md` §3.2 (`schema_migrations`, `providers`, `assistants`, `conversations` with `active_leaf_message_id`, `messages` with `parent_id REFERENCES messages(id) ON DELETE CASCADE`, `attachments`, `model_metadata_cache`, `model_user_settings`, `search_fts` FTS5); run startup recovery `UPDATE messages SET status = 'stopped' WHERE status IN ('streaming', 'pending')`.
- `sqlite.rs`: Single dedicated `std::thread` processing typed request enum over bounded channel (`tokio::sync::mpsc` + `oneshot`), executing all CRUD, FTS5 search, subtree delete + `search_fts` cleanup + `active_leaf_message_id` repointing transactionally, and `PRAGMA wal_checkpoint(PASSIVE)` on `shutdown()`.
- `settings_toml.rs`: Atomic `write` to `.tmp` sibling + `sync_all()` + `rename`; strict validation on load (never overwrites corrupt/future-version files).
- `secrets.rs`: `StrictSecretStore` supporting `keyring` + `env:` + session-only map.

- [ ] **Step 4: Run tests and clippy to verify Task 3 passes**

Run: `cargo test -p kestrel-storage && cargo clippy -p kestrel-storage --all-targets`
Expected: PASS with 0 warnings (including real FTS5 `MATCH` test).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/storage
git commit -m "feat(storage): add SQLite WAL+FTS5 worker, atomic TOML settings, and strict secret store"
```

---

### Task 4: Providers Crate Skeleton & Remote Endpoint Security Guard (`kestrel-providers`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/providers"` to `members`)
- Create: `crates/providers/Cargo.toml`
- Create: `crates/providers/src/lib.rs`
- Create: `crates/providers/src/security.rs`
- Create: `crates/providers/src/defaults.rs`
- Test: `crates/providers/tests/endpoint_security.rs`

**Interfaces:**
- Consumes: Task 1 types (`ProviderConfig`, `ProviderId`, `ProviderKind`, `ProviderError`).
- Produces:
  - `pub struct ValidatedEndpoint { pub base_url: Url, pub api_prefix: String, pub is_loopback: bool }`
  - `pub fn validate_endpoint(base_url: &str, api_prefix: &str) -> Result<ValidatedEndpoint, ProviderError>`
  - `pub fn ensure_credential_transport_safe(endpoint: &ValidatedEndpoint, has_credentials: bool, allow_insecure_http: bool) -> Result<(), ProviderError>`
  - `pub fn default_lemonade_config() -> ProviderConfig` (`id = "lemonade-local"`, `base_url = "http://127.0.0.1:13305"`, `api_prefix = "/v1"`, `enabled = true`).

- [ ] **Step 1: Add `crates/providers` to workspace and write failing tests in `crates/providers/tests/endpoint_security.rs`**

```rust
use kestrel_core::error::ProviderError;
use kestrel_providers::defaults::default_lemonade_config;
use kestrel_providers::security::{ensure_credential_transport_safe, validate_endpoint};

#[test]
fn loopback_http_is_allowed_for_credentials() {
    for host in ["http://127.0.0.1:13305", "http://localhost:13305", "http://[::1]:13305"] {
        let ep = validate_endpoint(host, "/v1").unwrap();
        assert!(ep.is_loopback);
        assert!(ensure_credential_transport_safe(&ep, true, false).is_ok());
    }
}

#[test]
fn non_loopback_plain_http_blocks_credentials_unless_explicitly_confirmed() {
    for host in ["http://api.example.com", "http://192.168.1.20:8080", "http://0.0.0.0:13305"] {
        let ep = validate_endpoint(host, "/v1").unwrap();
        assert!(!ep.is_loopback);
        assert!(matches!(
            ensure_credential_transport_safe(&ep, true, false),
            Err(ProviderError::InsecureEndpointBlocked { .. })
        ));
        assert!(ensure_credential_transport_safe(&ep, true, true).is_ok());
    }
}

#[test]
fn rejects_embedded_url_credentials_and_non_http_schemes() {
    assert!(validate_endpoint("https://user:pass@api.example.com", "/v1").is_err());
    assert!(validate_endpoint("file:///etc/passwd", "/v1").is_err());
}

#[test]
fn default_lemonade_uses_v1_prefix_and_13305() {
    let cfg = default_lemonade_config();
    assert_eq!(cfg.base_url, "http://127.0.0.1:13305");
    assert_eq!(cfg.api_prefix, "/v1");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-providers --test endpoint_security`
Expected: FAIL because `crates/providers` modules do not exist yet.

- [ ] **Step 3: Implement `security.rs`, `defaults.rs`, and `lib.rs` in `crates/providers`**

Parse URLs with the `url` crate, check scheme (`http` | `https`), reject non-empty `username()`/`password()`, treat host as loopback ONLY when `IpAddr::is_loopback()` (`127.0.0.0/8`, `::1`) or case-insensitive `"localhost"` (explicitly NOT `0.0.0.0`), normalize trailing slashes on `base_url` and leading/trailing slashes on `api_prefix`. Depend only on `kestrel-core` + `url` (no HTTP endpoints yet — Lemonade/OpenAI clients arrive in M2/M5).

- [ ] **Step 4: Run tests and clippy to verify Task 4 passes**

Run: `cargo test -p kestrel-providers && cargo clippy -p kestrel-providers --all-targets`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/providers
git commit -m "feat(providers): add crate skeleton, URL/TLS credential guard, and Lemonade defaults"
```

---

### Task 5: Minimal Event-Driven Native Shell with AccessKit (`kestrel-ui`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/ui-egui"` to `members`)
- Create: `crates/ui-egui/Cargo.toml`
- Create: `crates/ui-egui/src/lib.rs`
- Create: `crates/ui-egui/src/theme.rs`
- Create: `crates/ui-egui/src/repaint.rs`
- Create: `crates/ui-egui/src/state.rs`
- Create: `crates/ui-egui/src/app.rs`
- Test: `crates/ui-egui/tests/shell_behavior.rs`

**Interfaces:**
- Consumes: Task 1–2 types (`CoreHandle`, `AppCommand`, `ControlEvent`, `RepaintSignal`, `AppSettings`, `ThemePreference`, `ConversationSummary`).
- Produces:
  - `EguiRepaintSignal::new(ctx: egui::Context) -> EguiRepaintSignal` (implements `RepaintSignal`).
  - `UiLaunchInfo { pub data_dir: PathBuf, pub config_path: PathBuf, pub measure_startup_origin: Option<Instant>, pub on_open_folder: Box<dyn Fn(&Path) + Send> }`
  - `KestrelApp::new(cc: &eframe::CreationContext<'_>, core: CoreHandle, info: UiLaunchInfo) -> Self` (implements `eframe::App` with `update()`).

- [ ] **Step 1: Add `crates/ui-egui` to workspace and write failing UI state/frame tests in `crates/ui-egui/tests/shell_behavior.rs`**

```rust
#[test]
fn idle_frame_does_not_request_continuous_repaint() {
    // Run an egui::Context frame rendering UiViewState with no active animations/events.
    // Assert ctx.has_requested_repaint() is false (protects ~0% idle CPU invariant).
}

#[test]
fn folding_control_events_updates_settings_and_sidebar_state() {
    // Apply ControlEvent::InitialStateLoaded and ControlEvent::SettingsUpdated
    // to UiViewState; assert theme, font_scale, sidebar_collapsed, and conversation list update cleanly.
}

#[test]
fn ui_actions_emit_commands_without_direct_io() {
    // Trigger theme toggle and Reset Settings via UiViewState action helper;
    // assert AppCommand::UpdateSettings and AppCommand::ResetSettings are emitted on the command channel.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-ui --test shell_behavior`
Expected: FAIL because `crates/ui-egui` modules do not exist yet.

- [ ] **Step 3: Implement `theme.rs`, `repaint.rs`, `state.rs`, `app.rs`, and `lib.rs` in `crates/ui-egui`**

- `crates/ui-egui/Cargo.toml`: depend ONLY on `kestrel-core`, `egui`, `eframe` (with AccessKit enabled), `tracing`.
- `theme.rs`: Dark and Light `egui::Visuals` with WCAG AA contrast tokens and `apply_theme(ctx, &AppSettings)` (applying `font_scale` via `pixels_per_point` / text styles).
- `app.rs`: Minimal, honest M1 shell:
  - Drains `core.drain_stream_deltas()` and all `core.try_recv_control()` at top of `update()`.
  - Collapsible left sidebar (`Ctrl+B` shortcut) with **Home** and **Settings** (`Ctrl+,`) navigation (no fake chat composer or fake model buttons!).
  - **Home** pane: concise M1 status card showing ready storage/core state and that Lemonade integration arrives in M2.
  - **Settings** pane with two working tabs:
    - **General:** read-only `data_dir` & `settings.toml` paths, **Open Data Folder** button (invokes `info.on_open_folder` callback wired by `kestrel-desktop`, keeping OS process spawning out of `kestrel-ui`), and **Reset Settings** button (with confirmation dialog; resets `settings.toml` only).
    - **Appearance:** Theme selector (`System` / `Dark` / `Light`) and Font Scale slider (`0.85×`–`1.40×`), immediately dispatching `AppCommand::UpdateSettings`.
  - Assigns clear AccessKit semantic labels (`widget_info`) on sidebar toggle, nav buttons, and settings controls.
  - Logs cold/warm startup elapsed time once on the very first painted frame when `measure_startup_origin` is `Some`.
  - Never calls `ctx.request_repaint()` inside idle `update()`.

- [ ] **Step 4: Run tests and clippy to verify Task 5 passes**

Run: `cargo test -p kestrel-ui && cargo clippy -p kestrel-ui --all-targets`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/ui-egui
git commit -m "feat(ui): add minimal event-driven egui shell with theme tokens and AccessKit"
```

---

### Task 6: Desktop Composition Root, Clean Shutdown & First M1 Baseline (`kestrel-desktop`)

**Files:**
- Modify: `Cargo.toml` (add `"apps/desktop"` to `members`)
- Create: `apps/desktop/Cargo.toml`
- Create: `apps/desktop/src/paths.rs`
- Create: `apps/desktop/src/main.rs`
- Modify: `docs/benchmarks/baseline.md` (record actual M1 release-build baseline row)
- Modify: `AGENTS.md` (update Current Milestone notes if needed only upon completion)
- Test: unit tests in `apps/desktop/src/paths.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `kestrel-core` (`AppCore`, `CoreDependencies`, `AppCommand`), `kestrel-storage` (`SqliteStore`, `TomlSettingsStore`, `StrictSecretStore`), `kestrel-providers` (`default_lemonade_config`), `kestrel-ui` (`KestrelApp`, `EguiRepaintSignal`, `UiLaunchInfo`).
- Produces: runnable native binary `kestrel-desktop` supporting `--data-dir <PATH>`, `--log-level <FILTER>`, and `--measure-startup`.

- [ ] **Step 1: Add `apps/desktop` to workspace and write failing path-resolution unit tests in `apps/desktop/src/paths.rs`**

```rust
#[cfg(test)]
mod tests {
    use super::AppPaths;

    #[test]
    fn cli_data_dir_override_isolates_db_settings_and_logs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        assert_eq!(paths.db_path, dir.path().join("kestrel.db"));
        assert_eq!(paths.settings_path, dir.path().join("settings.toml"));
        assert_eq!(paths.logs_dir, dir.path().join("logs"));
        assert_eq!(paths.blobs_dir, dir.path().join("blobs"));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-desktop`
Expected: FAIL because `AppPaths::resolve` is not implemented yet.

- [ ] **Step 3: Implement `apps/desktop/src/paths.rs` and `apps/desktop/src/main.rs`**

- `paths.rs`: Resolves platform XDG/OS config & data directories via `dirs`, or places `settings.toml`, `kestrel.db`, `blobs/`, and `logs/` cleanly inside `--data-dir` when specified (creating directories if missing).
- `main.rs`:
  - Records `startup_origin = Instant::now()` at line 1 of `main()`.
  - Parses simple CLI flags (`--data-dir`, `--log-level`, `--measure-startup`) without heavy CLI crate bloat.
  - Initializes `tracing-subscriber` with `EnvFilter`.
  - Builds a multi-thread Tokio runtime, opens `SqliteStore`, `TomlSettingsStore`, `StrictSecretStore`, seeds default Lemonade `ProviderConfig` if `providers` table is empty, loads initial `AppSettings` for initial window size, and runs `eframe::run_native`.
  - Inside `eframe::run_native` creator closure, instantiates `EguiRepaintSignal::new(cc.egui_ctx.clone())`, spawns `AppCore`, retains a cloned `command_sender` + `JoinHandle` in outer `Option` slots for clean post-exit drain, and wires `on_open_folder` using the OS opener (`xdg-open` on Linux, `open` on macOS, `explorer` on Windows).
  - After `eframe::run_native` returns, sends `AppCommand::Shutdown` on the retained `command_sender`, awaits the core `JoinHandle` and `SqliteStore::shutdown()` (WAL checkpoint) with a bounded 3 s timeout, and shuts down Tokio cleanly.

- [ ] **Step 4: Run the full workspace verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
```
Expected: All commands exit 0 with 0 warnings and all unit/integration/FTS5/recovery/security tests passing.

- [ ] **Step 5: Build release binary, verify real lifecycle & Wayland basics, and record real M1 baseline**

Run:
```bash
cargo build --release -p kestrel-desktop
```
Verify manually / via `--data-dir <temp> --measure-startup`:
1. App starts cleanly, creates `kestrel.db` and `settings.toml`, persists theme & window size across restart, and exits cleanly with exit code 0.
2. Check Wayland basics on the host (window render, resize, scaling).
3. Capture real release measurements (warm/cold `--measure-startup`, 30 s idle `pidstat`, 60 s idle `/proc/<pid>/status` `VmRSS`) and record the exact values + commit SHA + environment in `docs/benchmarks/baseline.md` (never fabricate any metric that cannot be measured in the current environment; explicitly note any environment limitation).

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock apps/desktop docs/benchmarks/baseline.md
git commit -m "feat(desktop): wire M1 composition root, clean shutdown, and record M1 baseline"
```
