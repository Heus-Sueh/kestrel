# M4 — Model Management & Hardware Telemetry Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver full Lemonade model catalog browsing, streaming model pull with progress/pause/cancel and confirmed deletion, per-model `llama.cpp` runtime & sampling configuration using server-advertised open backends, and visible-only 5 s hardware telemetry in Kestrel.

**Architecture:** Extend `kestrel-core`'s domain/port/event contracts for catalog downloads, server-side model options, and explicit telemetry visibility gating (zero HTTP/SQLite/`egui` deps in `kestrel-core`). Implement `ModelCatalog` and `ModelOptions` plus enriched `/v1/system-info` parsing in `LemonadeProvider` against live-verified `lemond 2026.42.1` endpoints, orchestrate pull/cancel/delete/options/5 s visible-only telemetry polling inside `AppCore`, and expose passive `Models` and `Settings → Hardware` views in `kestrel-ui` matching Kestrel's warm Claude/ChatGPT desktop design system.

**Tech Stack:** Rust 2024 (`rust-version = "1.95"`), `egui`/`eframe 0.37` (AccessKit + `glow`/Wayland), `reqwest` (`rustls`), `rusqlite 0.43` (bundled WAL + FTS5), `tokio 1`, `tokio-util 0.7`, `thiserror 2`, `wiremock 0.6` (dev). No new external crate dependencies required.

**Spec:** [docs/implementation/roadmap.md](../../implementation/roadmap.md) (M4), [docs/superpowers/specs/2026-11-29-kestrel-design.md](../specs/2026-11-29-kestrel-design.md), [docs/architecture/data-flow.md](../../architecture/data-flow.md), [docs/research/jan-ui-map.md](../../research/jan-ui-map.md), and live-verified `lemond 2026.42.1` endpoint evidence captured at M4 start (`GET /v1/models?show_all=true`, `GET/POST /v1/models/{id}/options`, `POST /v1/pull` named SSE `event: progress|complete|error`, `POST /v1/delete`, `GET /v1/downloads`, `POST /v1/downloads/control`, `GET /v1/system-info`, `GET /v1/system-stats`).

## Global Constraints

- Rust 2024 edition (`resolver = "2"`), MSRV `1.95.0`; workspace-wide `[workspace.lints.rust] unsafe_code = "forbid"` inherited via `[lints] workspace = true` in every crate.
- Strict inverted Ports & Adapters DAG: `kestrel-core` MUST NOT depend on `kestrel-providers`, `kestrel-storage`, `reqwest`, `rusqlite`, or `egui`; `kestrel-ui` MUST NEVER perform HTTP requests, SQLite queries, filesystem I/O, or `tokio::spawn` tasks.
- Open extension points: preserve unknown server-advertised recipe/backend/device identifiers as open strings (`RecipeId`, `BackendId`, `String`) — never hardcode a closed enum of GPU backends (`vulkan`/`rocm`/`cpu`/`cuda`).
- Reliable control events: `ControlEvent` is never dropped (`send().await`); every pull, delete, options request, and telemetry poll accepts explicit `CancellationToken` and drains cleanly on `Shutdown`.
- Zero continuous idle repaints in `egui::App`; zero decorative UI; AccessKit semantic labels on all interactive controls; WCAG AA contrast (`>= 4.5:1`) in Dark and Light themes; zero missing Unicode tofu glyphs (`▯`).
- Visible-only hardware telemetry: 5 s `/v1/system-stats` polling runs ONLY while `Settings → Hardware` is actively visible and cancels immediately upon leaving that tab or view.
- Never claim M4 complete without verifying live Lemonade (`lemond 2026.42.1`) integration and live Hyprland/Wayland UI behavior.

## Review Focus

1. **Unconfirmed or mid-stream model deletion:** Dispatching `DeleteModel` with `confirm: false`, or targeting a model currently active in a chat stream or pull, must be rejected cleanly without issuing `POST /v1/delete` or corrupting active conversations — pinned in Task 2 (`lemonade_delete_rejects_unconfirmed_and_maps_422_not_found`) and Task 3 (`delete_model_rejects_unconfirmed_and_active_stream_conflict`).
2. **Hardware telemetry polling leak when leaving `Settings → Hardware`:** Navigating from `Settings(Hardware)` to `Settings(General)`, `Home`, `Models`, or `Providers` must immediately cancel the 5 s `/v1/system-stats` poller so zero subsequent HTTP requests occur — pinned in Task 3 (`hardware_telemetry_poller_runs_only_while_visible_and_stops_immediately`) and Task 4 (`hardware_tab_toggles_visible_telemetry_and_renders_open_backends`).
3. **Named SSE `event: error` and mid-pull cancellation on `POST /v1/pull`:** Live `lemond 2026.42.1` returns `HTTP 200 text/event-stream` with `event: error` + JSON `{"code":...,"error":...}` for failing pulls; the adapter must map `event: error` to `ProviderError` (never hanging or reporting completion) and `CancelPull` must abort the HTTP stream, invoke best-effort `/v1/downloads/control` cancel when `download_id` is known, and release the pull guard — pinned in Task 2 (`lemonade_pull_parses_named_sse_progress_complete_error_and_cancel`) and Task 3 (`pull_model_streams_progress_handles_cancel_and_blocks_duplicates`).
4. **Path-segment percent-encoding for `/v1/models/{id}/options`:** Model IDs containing `/`, `:`, or spaces (e.g., `user.org/model:Q4`) must be percent-encoded as a single path segment in `GET`/`POST /v1/models/{id}/options` — pinned in Task 2 (`lemonade_model_options_percent_encodes_id_and_roundtrips_get_post`).
5. **Open server-advertised backends & `"Reload to apply"` state on loaded models:** Unknown backend IDs (e.g., `"rocm-preview"`) returned by `/v1/system-info` must populate the Options Drawer verbatim without panicking, and saving options on an already-loaded model must persist both server options and SQLite `model_user_settings` and surface `"Reload to apply"` without auto-reloading mid-chat — pinned in Task 3 (`save_model_options_persists_server_and_sqlite_and_flags_reload_when_loaded`) and Task 4 (`models_view_filters_catalog_shows_pull_progress_options_and_reload_badge`).

---

## File Structure Map

| File | Action | Responsibility |
|---|---|---|
| `crates/core/src/domain.rs` | Modify | Add `ModelServerOptions`, `DownloadInfo`, `DownloadAction`, `GpuDeviceInfo`, `StorageInfo`; extend `ModelLoadOptions`, `PullProgressEvent`, `SystemInfo`. |
| `crates/core/src/ports/provider.rs` | Modify | Add default-unsupported `list_downloads` & `control_download` to `ModelCatalog`, and `get_model_options` to `ModelOptions`. |
| `crates/core/src/events.rs` | Modify | Add M4 `AppCommand` and `ControlEvent` variants for pull/cancel/downloads/delete, model options, system info, and visible-only telemetry. |
| `crates/providers/src/http.rs` | Modify | Add `post_raw_sse_stream` (named `event:` + `data:` SSE frame parser with UTF-8 split safety and cancellation) and `percent_encode_path_segment` helper. |
| `crates/providers/src/lemonade.rs` | Modify | Enable `supports_catalog` & `supports_per_model_options`; implement `ModelCatalog`, `ModelOptions`, and enriched `SystemInfo` (`gpus`, `model_storage`) against verified `lemond 2026.42.1` contracts. |
| `crates/core/src/runtime.rs` | Modify | Add `AppCore` M4 command handlers (`active_pulls`, `PullModel`, `CancelPull`, `ControlDownload`, `DeleteModel`, `LoadModelOptions`, `SaveModelOptions`, `FetchSystemInfo`, `SetHardwareTelemetryVisible` with configurable poll interval). |
| `crates/ui-egui/src/state.rs` | Modify | Add `ActiveView::Models`, `SettingsTab::Hardware`, `PendingConfirmation::DeleteModel`, pull/options/hardware UI state structs, visibility transition tracking, and M4 event folding. |
| `crates/ui-egui/src/models_view.rs` | Create | Passive Claude/ChatGPT-styled Models catalog view (All/Installed/Loaded filter, search, download progress + pause/resume/cancel, load/unload, delete trigger, per-model Options Drawer with server-discovered open backends & "Reload to apply"). |
| `crates/ui-egui/src/hardware_view.rs` | Create | Passive `Settings → Hardware` tab (OS/CPU/RAM/storage summary, live 5 s CPU/GPU/VRAM/RAM/NPU meters, discovered GPUs & open recipes/backends table, offline fallback). |
| `crates/ui-egui/src/sidebar.rs` | Modify | Add `Models` navigation item to the left rail (now backed by real M4 functionality). |
| `crates/ui-egui/src/app.rs` | Modify | Wire `ActiveView::Models`, `SettingsTab::Hardware`, `DeleteModel` confirmation modal, and automatic `SetHardwareTelemetryVisible` emission on view transitions. |
| `crates/ui-egui/src/lib.rs` | Modify | Export `models_view`, `hardware_view`, and new public UI state types. |
| `crates/providers/tests/lemonade_m4_contract.rs` | Create | Deterministic `wiremock` contract tests for all M4 Lemonade endpoints & Review Focus #1/#3/#4. |
| `crates/core/tests/m4_model_and_hardware.rs` | Create | Headless `AppCore` tests for pull/cancel/delete, options + reload flag, and visible-only telemetry poller (#1/#2/#3/#5). |
| `crates/ui-egui/tests/m4_models_hardware_ui.rs` | Create | Headless `egui` + AccessKit tests for Models catalog, pull progress, Options Drawer open backends, Reload badge, Hardware visibility gating, and zero idle repaints (#2/#5). |
| `apps/desktop/tests/m4_end_to_end.rs` | Create | Real `SqliteStore` + `AppCore` + `wiremock` E2E test covering M4 lifecycle, restart durability, and telemetry stop-on-hide. |
| `crates/providers/tests/lemonade_live.rs` | Modify | Add `#[ignore]` live `lemond` M4 verification test (`lemonade_live_m4_catalog_options_and_hardware_telemetry`). |
| `docs/benchmarks/baseline.md` | Modify | Document M4 live verification commands and telemetry/catalog validation status. |

---

### Task 1: Core Domain Contracts, M4 Provider Ports, and M4 Command/Event Variants

**Files:**
- Modify: `crates/core/src/domain.rs`
- Modify: `crates/core/src/ports/provider.rs`
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs` (match-arm stubs returning `ErrorBanner` or no-op only if needed to compile cleanly across workspace before Task 3)
- Modify: `crates/ui-egui/src/state.rs` (exhaustive match arm update for new `ControlEvent`s)
- Test: `crates/core/tests/domain_and_ports.rs`

**Interfaces:**
- Consumes: Existing `BackendId`, `RecipeId`, `ModelId`, `ProviderId`, `ModelUserSettings`, `SamplingParams`, `ModelLoadOptions`, `PullRequest`, `PullProgressEvent`, `SystemInfo`, `SystemStats`.
- Produces:
  - `crates/core/src/domain.rs`:
    - `ModelLoadOptions { pub ctx_size: Option<u32>, pub backend: Option<BackendId>, pub device: Option<String>, pub extra_args: Option<String>, pub merge_args: Option<bool> }`
    - `ModelServerOptions { pub model_id: ModelId, pub recipe: Option<RecipeId>, pub ctx_size: Option<i32>, pub resolved_ctx_size: Option<u32>, pub backend: Option<BackendId>, pub device: Option<String>, pub extra_args: Option<String>, pub merge_args: Option<bool>, pub saved: serde_json::Value, pub defaults: serde_json::Value }`
    - `PullProgressEvent { pub status: String, pub download_id: Option<String>, pub file: Option<String>, pub downloaded_bytes: Option<u64>, pub total_bytes: Option<u64>, pub percent: Option<f32>, pub done: bool }`
    - `DownloadAction { Pause, Resume, Cancel }` (with `as_str(&self) -> &'static str`)
    - `DownloadInfo { pub id: String, pub model_id: Option<ModelId>, pub status: String, pub file: Option<String>, pub downloaded_bytes: Option<u64>, pub total_bytes: Option<u64>, pub percent: Option<f32>, pub paused: bool }`
    - `GpuDeviceInfo { pub name: String, pub vendor: String, pub family: Option<String>, pub vram_bytes: Option<u64>, pub virtual_mem_bytes: Option<u64>, pub integrated: Option<bool>, pub available: bool }`
    - `StorageInfo { pub path: String, pub free_bytes: u64, pub used_bytes: u64, pub total_bytes: u64 }`
    - `SystemInfo` extended with `pub gpus: Vec<GpuDeviceInfo>` and `pub model_storage: Option<StorageInfo>` (both `#[serde(default)]`).
  - `crates/core/src/ports/provider.rs`:
    - `ModelCatalog::list_downloads(&self, cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ProviderError>>` (default `Err(ProviderError::Unsupported { capability: "downloads listing" })`)
    - `ModelCatalog::control_download<'a>(&'a self, download_id: &'a str, action: DownloadAction, cancel: CancellationToken) -> BoxFuture<'a, Result<(), ProviderError>>` (default `Err(ProviderError::Unsupported { capability: "download control" })`)
    - `ModelOptions::get_model_options<'a>(&'a self, model_id: &'a ModelId, cancel: CancellationToken) -> BoxFuture<'a, Result<ModelServerOptions, ProviderError>>` (default `Err(ProviderError::Unsupported { capability: "get model options" })`)
  - `crates/core/src/events.rs`:
    - New `AppCommand` variants: `PullModel`, `CancelPull`, `ControlDownload`, `DeleteModel`, `LoadModelOptions`, `SaveModelOptions`, `FetchSystemInfo`, `SetHardwareTelemetryVisible`.
    - New `ControlEvent` variants: `ModelPullProgress`, `ModelPullCompleted`, `ModelPullCancelled`, `ModelPullFailed`, `DownloadsListed`, `ModelDeleted`, `ModelOptionsLoaded`, `ModelOptionsSaved`, `SystemInfoUpdated`, `SystemStatsUpdated`.

- [ ] **Step 1: Write failing tests in `crates/core/tests/domain_and_ports.rs`**
  Add `m4_domain_types_and_port_defaults_roundtrip` asserting:
  - `DownloadAction::{Pause, Resume, Cancel}.as_str()` returns `"pause"`, `"resume"`, `"cancel"`.
  - `ModelServerOptions`, `DownloadInfo`, `GpuDeviceInfo`, `StorageInfo`, and extended `SystemInfo`/`PullProgressEvent` serialize and deserialize cleanly with serde defaults.
  - Object-safe `Arc<dyn ModelCatalog>` and `Arc<dyn ModelOptions>` default methods return `Err(ProviderError::Unsupported { .. })`.

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p kestrel-core --test domain_and_ports`
  Expected: FAIL to compile (`ModelServerOptions`, `DownloadAction`, `DownloadInfo`, `GpuDeviceInfo`, `StorageInfo` undefined).

- [ ] **Step 3: Implement domain types, port defaults, M4 `AppCommand`/`ControlEvent` variants, and compile-clean exhaustive match arms**
  Update `domain.rs`, `ports/provider.rs`, `events.rs`, `runtime.rs` (temporary `ErrorBanner` stub arms until Task 3), `crates/providers/src/lemonade.rs` (initialize `gpus: Vec::new(), model_storage: None` in `map_system_info` until Task 2), and `crates/ui-egui/src/state.rs` (no-op match arms until Task 4).

- [ ] **Step 4: Run workspace checks**
  Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
  Expected: PASS (all existing + new domain/port tests green, 0 warnings).

- [ ] **Step 5: Commit**
  `git commit -m "feat(core): add M4 domain types, provider port extensions, and command/event contracts"`

---

### Task 2: `LemonadeProvider` M4 Adapter (`ModelCatalog`, `ModelOptions`, Named SSE Pull, Enriched `SystemInfo`)

**Files:**
- Modify: `crates/providers/src/http.rs`
- Modify: `crates/providers/src/lemonade.rs`
- Create: `crates/providers/tests/lemonade_m4_contract.rs`

**Interfaces:**
- Consumes: Task 1 `ModelCatalog`, `ModelOptions`, `HardwareTelemetry`, `ModelServerOptions`, `ModelLoadOptions`, `PullRequest`, `PullProgressEvent`, `DownloadInfo`, `DownloadAction`, `GpuDeviceInfo`, `StorageInfo`.
- Produces:
  - `ProviderHttpClient::post_raw_sse_stream<T: Serialize>(&self, url: Url, body: &T, idle_timeout: Duration, cancel: CancellationToken) -> Result<BoxStream<'static, Result<(Option<String>, String), ProviderError>>, ProviderError>` in `crates/providers/src/http.rs`.
  - `pub(crate) fn percent_encode_path_segment(segment: &str) -> String` in `crates/providers/src/http.rs` (RFC 3986 unreserved `A-Z a-z 0-9 - . _ ~` pass through; all other UTF-8 bytes encoded as `%XX`).
  - `LemonadeProvider::provider_capabilities()` returning `supports_catalog: true`, `supports_per_model_options: true`, `as_model_catalog() -> Some(self)`, `as_model_options() -> Some(self)`.
  - Full `ModelCatalog` + `ModelOptions` implementations and enriched `map_system_info` (extracting `devices.{amd_gpu, nvidia_gpu}` into `SystemInfo::gpus` and `model_storage` into `SystemInfo::model_storage`).

- [ ] **Step 1: Write failing contract tests in `crates/providers/tests/lemonade_m4_contract.rs`**
  Cover all 5 verified `lemond 2026.42.1` contracts plus Review Focus #1, #3, #4:
  1. `lemonade_pull_parses_named_sse_progress_complete_error_and_cancel` *(Review Focus #3)*:
     - `POST /v1/pull` receives `{"model_name": "Qwen3-4B-GGUF", "stream": true}`.
     - Streams `event: progress` (with `percent`, `bytes_downloaded`/`bytes_total`, `file`, `id`), then `event: complete` -> emits `PullProgressEvent` with `done: false` then `done: true`.
     - Streams `HTTP 200 text/event-stream` with `event: error` + `data: {"code":"unknown_model","error":"..."}` -> yields `Err(ProviderError::ModelNotFound | ProtocolError)` (never `done: true`).
     - Cancelling `CancellationToken` mid-stream aborts cleanly with `ProviderError::Cancelled` (or stream termination).
  2. `lemonade_downloads_list_and_control_endpoints`:
     - `GET /v1/downloads` parses active/paused entries into `Vec<DownloadInfo>`; `404` maps to `ProviderError::Unsupported`.
     - `POST /v1/downloads/control` sends `{"id":"dl-1","action":"pause"|"resume"|"cancel"}`.
  3. `lemonade_delete_rejects_unconfirmed_and_maps_422_not_found` *(Review Focus #1)*:
     - `delete_model(&id, false, cancel)` returns `Err` WITHOUT issuing any HTTP request (verified via `wiremock` `expect(0)`).
     - `delete_model(&id, true, cancel)` sends `POST /v1/delete` with `{"model_name": "..."}`; succeeds on `200`, maps `422 {"error":"Model not found: ..."}` to `ProviderError::ModelNotFound`.
  4. `lemonade_model_options_percent_encodes_id_and_roundtrips_get_post` *(Review Focus #4)*:
     - `get_model_options(&ModelId::new("user.org/model:Q4"), cancel)` hits `GET /v1/models/user.org%2Fmodel%3AQ4/options`, parses `defaults`, `effective`, `saved`, `resolved_ctx_size`, `llamacpp_backend`, `llamacpp_device`, `llamacpp_args`, `merge_args`.
     - `save_model_options` hits `POST /v1/models/user.org%2Fmodel%3AQ4/options` with JSON payload and succeeds on `200`.
  5. `lemonade_system_info_extracts_rdna3_gpus_storage_and_open_backends`:
     - Feeds the exact live `lemond 2026.42.1` `/v1/system-info` JSON structure (including `amd_gpu`, `nvidia_gpu`, `model_storage`, `recipes.llamacpp.backends.{vulkan, rocm, cpu, cuda}`, plus an unknown backend `"rocm-preview"`), asserting `gpus`, `model_storage`, and open `BackendId` descriptors parse accurately without loss.

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p kestrel-providers --test lemonade_m4_contract`
  Expected: FAIL (`as_model_catalog()` returns `None` / `as_model_options()` returns `None`).

- [ ] **Step 3: Implement raw named SSE stream, path percent-encoding, `ModelCatalog`, `ModelOptions`, and enriched `map_system_info`**
  - In `crates/providers/src/http.rs`: add `percent_encode_path_segment` and `post_raw_sse_stream` (tracks `current_event: Option<String>` and `data_lines: Vec<String>`, flushes on blank line `\n\n` or `\r\n\r\n`, handles split UTF-8 chunks via `Utf8ChunkDecoder` reuse or `from_utf8` remainder buffer, enforces `CancellationToken` + idle timeout).
  - In `crates/providers/src/lemonade.rs`: implement `ModelCatalog`, `ModelOptions`, enable capability flags, and enrich `map_system_info` for `devices.{amd_gpu, nvidia_gpu}` and `model_storage`.

- [ ] **Step 4: Run verification**
  Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test -p kestrel-providers`
  Expected: PASS (all contract & existing provider tests green).

- [ ] **Step 5: Commit**
  `git commit -m "feat(providers): implement Lemonade ModelCatalog, ModelOptions, and enriched SystemInfo"`

---

### Task 3: `AppCore` M4 Orchestration (Pull/Cancel/Delete, Model Options + Reload Flag, Visible-Only 5 s Telemetry Poller)

**Files:**
- Modify: `crates/core/src/runtime.rs`
- Create: `crates/core/tests/m4_model_and_hardware.rs`

**Interfaces:**
- Consumes: Task 1 domain/port/event types, `ModelSettingsRepository`, `ModelCatalog`, `ModelOptions`, `HardwareTelemetry`.
- Produces:
  - `CoreDependencies::with_telemetry_poll_interval(mut self, interval: Duration) -> Self` (default `Duration::from_secs(5)`).
  - Full `AppCore` handlers for all 8 M4 `AppCommand`s:
    - `PullModel` / `CancelPull` / `ControlDownload`: deduplicates concurrent pulls per `(provider_id, model_id)` in `active_pulls`, throttles/forwards `ModelPullProgress`, refreshes catalog (`AllCatalog`) on `ModelPullCompleted`, invokes best-effort `control_download(..., Cancel)` when cancelling a pull with a known `download_id`, emits `ModelPullCancelled`/`ModelPullFailed`, and cancels all pulls on `Shutdown`.
    - `DeleteModel`: rejects `confirm == false`, rejects if model is actively streaming or pulling, unloads first if loaded and idle, calls `catalog.delete_model(&model_id, true, cancel)`, deletes SQLite `model_user_settings`, emits `ModelDeleted`, and refreshes catalog.
    - `LoadModelOptions`: loads server options via `ModelOptions::get_model_options` (optional/graceful fallback if provider doesn't support it) + SQLite `ModelSettingsRepository::get_model_settings`, emits `ModelOptionsLoaded`.
    - `SaveModelOptions`: validates `user_settings.sampling_params.validate()`, persists `user_settings` to SQLite, persists `server_options` via `ModelOptions::save_model_options` when provided, checks live loaded status (`health_check`) to compute `reload_required`, emits `ModelOptionsSaved`, and refreshes `ModelsListed` so UI capabilities/context stay hydrated.
    - `FetchSystemInfo` & `SetHardwareTelemetryVisible`: cancels any existing telemetry poller task immediately on `visible: false` or provider change; when `visible: true`, fetches `system_info` once + immediately fetches `system_stats`, then polls `system_stats` on `telemetry_poll_interval` until cancelled or `Shutdown`.

- [ ] **Step 1: Write failing headless tests in `crates/core/tests/m4_model_and_hardware.rs`**
  1. `pull_model_streams_progress_handles_cancel_and_blocks_duplicates` *(Review Focus #3)*:
     - Streams progress events -> emits `ModelPullProgress` and `ModelPullCompleted`, refreshes models.
     - Duplicate `PullModel` for same `(provider_id, model_id)` while pulling emits `ErrorBanner` without starting a second pull.
     - `CancelPull` cancels active pull token, invokes `control_download(..., Cancel)` when `download_id` was observed, emits `ModelPullCancelled`, and allows subsequent re-pull.
     - Pull stream error emits `ModelPullFailed` and releases active pull guard.
  2. `delete_model_rejects_unconfirmed_and_active_stream_conflict` *(Review Focus #1)*:
     - `DeleteModel { confirm: false, .. }` emits `ErrorBanner` and never calls `catalog.delete_model`.
     - `DeleteModel { confirm: true, .. }` while an active chat stream uses that model emits `ErrorBanner` and never calls `unload_model` or `delete_model`.
     - `DeleteModel { confirm: true, .. }` on an idle loaded model unloads it, calls `delete_model(..., true)`, removes `model_user_settings`, emits `ModelDeleted`, and refreshes models.
  3. `save_model_options_persists_server_and_sqlite_and_flags_reload_when_loaded` *(Review Focus #5)*:
     - `LoadModelOptions` returns both server options and stored `ModelUserSettings`.
     - `SaveModelOptions` on an **unloaded** model saves to server & SQLite and emits `ModelOptionsSaved { reload_required: false, .. }`.
     - `SaveModelOptions` on an **already-loaded** model saves to server & SQLite and emits `ModelOptionsSaved { reload_required: true, .. }` (without auto-reloading).
     - Invalid sampling params (e.g., `top_p = 1.5`) reject cleanly with `ErrorBanner` before calling server or SQLite.
  4. `hardware_telemetry_poller_runs_only_while_visible_and_stops_immediately` *(Review Focus #2)*:
     - Uses a short test interval (`30 ms`) and an `AtomicUsize` counter on a fake `HardwareTelemetry`.
     - Before `SetHardwareTelemetryVisible { visible: true }`, count is `0`.
     - After `visible: true`, `SystemInfoUpdated` and >=2 `SystemStatsUpdated` events arrive.
     - After `SetHardwareTelemetryVisible { visible: false }`, record count, sleep `120 ms` (4× interval), and assert **0 additional** `system_stats` calls occurred.

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p kestrel-core --test m4_model_and_hardware`
  Expected: FAIL (`with_telemetry_poll_interval` missing / stub arms emit `ErrorBanner`).

- [ ] **Step 3: Implement M4 runtime orchestration in `crates/core/src/runtime.rs`**
  Wire `active_pulls`, `telemetry_poller`, `telemetry_poll_interval`, and all 8 command handlers cleanly with `CancellationToken` registration under `ctx.shutdown_token`.

- [ ] **Step 4: Run workspace checks**
  Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test -p kestrel-core`
  Expected: PASS (all core unit + M4 tests green, 0 warnings).

- [ ] **Step 5: Commit**
  `git commit -m "feat(core): orchestrate M4 model pulls, confirmed deletion, options, and visible-only hardware telemetry"`

---

### Task 4: M4 UI — Passive Models Catalog View, Per-Model Options Drawer, and Visible-Only Hardware Tab

**Files:**
- Modify: `crates/ui-egui/src/state.rs`
- Create: `crates/ui-egui/src/models_view.rs`
- Create: `crates/ui-egui/src/hardware_view.rs`
- Modify: `crates/ui-egui/src/sidebar.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Create: `crates/ui-egui/tests/m4_models_hardware_ui.rs`

**Interfaces:**
- Consumes: Task 1–3 M4 `AppCommand` & `ControlEvent` contracts, `ThemeTokens` (warm Claude/ChatGPT palette), `UiViewState`.
- Produces:
  - `ActiveView::Models`, `SettingsTab::Hardware`, `PendingConfirmation::DeleteModel { provider_id, model_id }`, `ModelsFilterTab { All, Installed, Loaded }`, `ModelPullUiState`, `ModelOptionsDrawerState`, `HardwareUiState`.
  - `UiViewState::open_models(&mut self, commands: &mut Vec<AppCommand>)` (switches to `ActiveView::Models`, triggers `RefreshModels { AllCatalog }` + `FetchSystemInfo` if needed, and emits `SetHardwareTelemetryVisible { visible: false }` if leaving Hardware).
  - Automatic telemetry visibility diffing in `UiViewState::sync_hardware_telemetry_visibility(&mut self, commands: &mut Vec<AppCommand>)` called whenever active view or settings tab changes (and in `render_shell_with_cache`), guaranteeing `SetHardwareTelemetryVisible { visible: true }` on entering `Settings(Hardware)` and `visible: false` immediately on leaving!
  - `render_models_view` in `crates/ui-egui/src/models_view.rs`:
    - Centered `max_width = 920.0` layout matching Kestrel's warm Claude/ChatGPT aesthetic (zero `▯` tofu glyphs, zero clipping).
    - `All` / `Installed` / `Loaded` filter pills, search box (`Search models…`), `Refresh Catalog` button.
    - Model rows with size (`5.56 GB`), recipe, labels, status badges, `"Reload to apply"` badge + `"Reload Now"` action when options changed while loaded, `Download` / `Load` / `Unload` / `Options` / `Delete` controls, and live download progress bar (`%` + `MB / GB` + file name) with `Pause`/`Resume` (when `download_id` present) + `Cancel`.
    - Per-model **Options Drawer**: open backend selector populated exclusively from `hardware.system_info.recipes[model.recipe].backends` (displaying `backend`, `state`, `devices` verbatim — including unknown backend IDs!), `ctx_size`, `llamacpp_device`, `llamacpp_args`, `merge_args` toggle, per-model sampling defaults (`temperature`, `top_p`, `max_tokens`), and `Save Options`.
  - `render_hardware_settings` in `crates/ui-egui/src/hardware_view.rs`:
    - Host overview card (OS, CPU, Total RAM, Model Storage path & free/total GB).
    - Live telemetry meters (`CPU`, `GPU`, `VRAM used / total GB`, `RAM used / total GB`, optional `NPU`) + manual `Refresh` button.
    - Discovered GPUs card & Recipes/Backends table listing all open recipes and backend states/devices.
    - Offline fallback card when Lemonade is unreachable.

- [ ] **Step 1: Write failing headless UI tests in `crates/ui-egui/tests/m4_models_hardware_ui.rs`**
  1. `models_view_filters_catalog_shows_pull_progress_options_and_reload_badge` *(Review Focus #5)*:
     - Renders `ActiveView::Models` with installed, loaded, and available catalog models; filters by `Installed`, `Loaded`, and search query.
     - Clicking `Download` emits `AppCommand::PullModel`; folding `ModelPullProgress` renders `%` + `Cancel` button; clicking `Cancel` emits `AppCommand::CancelPull`.
     - Clicking `Delete` opens confirmation modal (does NOT emit `DeleteModel` immediately); confirming emits `AppCommand::DeleteModel { confirm: true, .. }`.
     - Opening `Options` emits `AppCommand::LoadModelOptions`; folding `SystemInfoUpdated` containing an unknown open backend `"rocm-preview"` populates the backend selector verbatim; saving emits `AppCommand::SaveModelOptions`; folding `ModelOptionsSaved { reload_required: true, .. }` renders the `"Reload to apply"` badge.
  2. `hardware_tab_toggles_visible_telemetry_and_renders_open_backends` *(Review Focus #2)*:
     - Navigating to `Settings(Hardware)` emits `AppCommand::SetHardwareTelemetryVisible { visible: true, .. }`.
     - Folding `SystemInfoUpdated` + `SystemStatsUpdated` renders OS, CPU, GPU (`AMD Radeon RX 7600`), VRAM (`4.81 / 8.00 GB`), storage free space, and open backend states.
     - Navigating away to `Settings(General)` or `Home` or `Models` immediately emits `AppCommand::SetHardwareTelemetryVisible { visible: false, .. }`.
  3. `compact_viewport_models_and_hardware_scroll_without_idle_repaints`:
     - Renders both `ActiveView::Models` (with Options drawer open) and `Settings(Hardware)` at `320×240 @ 1.40×` font scale across settle frames, asserting zero continuous idle repaints and zero AccessKit panics.

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p kestrel-ui --test m4_models_hardware_ui`
  Expected: FAIL to compile (`ActiveView::Models`, `SettingsTab::Hardware`, `render_models_view`, `render_hardware_settings` not defined).

- [ ] **Step 3: Implement M4 UI state, `models_view.rs`, `hardware_view.rs`, `sidebar.rs` Models rail link, and `app.rs` routing + modal + visibility sync**
  Keep every button AccessKit-labeled, ASCII-safe (zero `▯` glyphs), and styled consistently with Kestrel's warm charcoal/alabaster + terracotta palette.

- [ ] **Step 4: Run workspace checks**
  Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`
  Expected: PASS (all existing + new UI tests green, including WCAG AA contrast and zero idle repaints).

- [ ] **Step 5: Commit**
  `git commit -m "feat(ui): add M4 Models catalog, pull progress, per-model options drawer, and visible-only Hardware tab"`

---

### Task 5: Desktop E2E Verification, Live Lemonade M4 Test, and Baseline Documentation

**Files:**
- Create: `apps/desktop/tests/m4_end_to_end.rs`
- Modify: `crates/providers/tests/lemonade_live.rs`
- Modify: `docs/benchmarks/baseline.md`

**Interfaces:**
- Consumes: Real `SqliteStore`, `AppCore`, `LemonadeProviderFactory`, `wiremock`, and live `LEMONADE_TEST_URL` (ignored by default).
- Produces:
  - `apps/desktop/tests/m4_end_to_end.rs` (3 real `SqliteStore` + `AppCore` + `wiremock` E2E tests):
    1. `e2e_m4_catalog_pull_cancel_and_confirmed_delete`: full catalog refresh (`show_all=true`), streaming pull progress + cancel + complete pull, and confirmed delete removing SQLite `model_user_settings`.
    2. `e2e_m4_model_options_persist_across_restart_and_flag_reload`: saves `ModelLoadOptions` (`POST /v1/models/{id}/options`) + `ModelUserSettings` to real SQLite on a loaded model -> asserts `reload_required == true`, restarts `AppCore` against same SQLite DB -> asserts `LoadModelOptions` and `RefreshModels` hydrate saved sampling & capability overrides cleanly.
    3. `e2e_m4_hardware_telemetry_polls_only_while_visible_and_stops_on_hide`: verifies real HTTP `/v1/system-info` + `/v1/system-stats` polling while visible and **0** HTTP requests to `/v1/system-stats` after `SetHardwareTelemetryVisible { visible: false }`.
  - `crates/providers/tests/lemonade_live.rs`: adds `#[ignore]` `lemonade_live_m4_catalog_options_and_hardware_telemetry` verifying live `/v1/models?show_all=true`, `/v1/system-info` (GPUs + storage + open `llamacpp` backends), `/v1/system-stats`, `/v1/downloads`, and `GET /v1/models/{installed_id}/options` against live `lemond` (non-destructive by default; optionally tests pull + cancel when `LEMONADE_TEST_PULL_MODEL` env var is explicitly set).
  - `docs/benchmarks/baseline.md`: documents M4 verification commands and live sign-off checklist.

- [ ] **Step 1: Write `apps/desktop/tests/m4_end_to_end.rs` and live test in `crates/providers/tests/lemonade_live.rs`**
  Ensure every test asserts real HTTP payloads, real SQLite persistence across restart, and clean shutdown.

- [ ] **Step 2: Run full workspace verification gate**
  Run:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
  Expected: PASS (0 warnings, all unit/storage/provider/UI/E2E tests green; live tests explicitly listed as ignored when `LEMONADE_TEST_URL` is unset).

- [ ] **Step 3: Update `docs/benchmarks/baseline.md` with M4 verification commands**

- [ ] **Step 4: Commit**
  `git commit -m "test(desktop): add M4 E2E tests, live Lemonade M4 test, and baseline docs"`

---

## M4 Sign-Off Gate (Mandatory Before Advancing `AGENTS.md` to M5)

1. `cargo fmt --all -- --check` — exit 0.
2. `cargo clippy --workspace --all-targets -- -D warnings` — exit 0.
3. `cargo test --workspace` — 100% pass.
4. Live `lemond` verification on host:
   ```bash
   LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture
   ```
5. Live Hyprland/Wayland GUI check (`cargo run --release -p kestrel-desktop -- --measure-startup --measure-frames`): browse catalog, test pull progress & cancel (or small test model pull/delete), configure open backend/ctx_size in Options Drawer and verify `"Reload to apply"`, verify live Hardware telemetry updates every 5 s while visible and stops immediately on leaving the Hardware tab.
