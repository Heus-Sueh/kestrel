# M2 Lemonade Provider Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement real local inference through `LemonadeProvider` (HTTP/SSE client, health/models/load/unload/telemetry, configurable server-aware model lifecycle coordination with failed-switch recovery, and a vertical-slice streaming/cancellation UI), verified by deterministic `wiremock` contract tests AND a real live Lemonade Server (`lemond 2026.42.1`).

**Architecture:** `kestrel-providers` implements `kestrel-core`'s `AiProvider`, `ModelLifecycle`, and `HardwareTelemetry` ports on top of a shared `reqwest` (`rustls`) + `eventsource-stream` OpenAI-compatible SSE engine. `kestrel-core` adds server-aware `ModelService` lifecycle coordination and active-stream orchestration piping deltas through `StreamDeltaCoalescer` and mandatory `ControlEvent`s. `kestrel-ui` adds a minimal, honest M2 Providers view and quick-inference vertical slice, and `kestrel-desktop` wires live `LemonadeProvider` registration into `ProviderRegistry`.

**Tech Stack:** Rust 2024 edition (`resolver = "2"`, MSRV `1.95`), `reqwest` `0.13` (`rustls`, `json`, `stream`), `eventsource-stream` `0.2`, `futures-util`, `tokio`, `tokio-util`, `egui`/`eframe` `0.37`, `wiremock` (dev).

**Spec:** `docs/superpowers/specs/2026-11-29-kestrel-design.md`, `docs/architecture/provider-system.md`, `docs/architecture/data-flow.md`, `docs/implementation/roadmap.md` (M2).

## Global Constraints

- Workspace location: `/home/heus/Work/kestrel`.
- Rust edition `2024`, Cargo `resolver = "2"`, `rust-version = "1.95"`, `[workspace.lints.rust] unsafe_code = "forbid"` inherited via `[lints] workspace = true`.
- Strict inverted dependency DAG: `kestrel-core` MUST NOT depend on `reqwest`, `eventsource-stream`, `rusqlite`, `keyring`, `egui`, or `eframe`. `kestrel-providers` depends inward on `kestrel-core` only (+ HTTP/SSE crates). `kestrel-ui` depends inward on `kestrel-core` only (+ `egui`/`eframe`/`tracing`).
- Default Lemonade endpoint: `http://127.0.0.1:13305`, configurable prefix defaulting to `/v1` (`/api/v1` supported when configured; never hardcoded).
- Open server identifiers: preserve unknown `RecipeId`/`BackendId` strings, tiers, and extra JSON fields from `/v1/system-info` and `/v1/health` with tolerant `serde` deserialization (`#[serde(default)]`, zero `deny_unknown_fields`).
- Never silently spawn duplicate `lemond` / `lemonade-server` processes; never invoke `/internal/shutdown`.
- Never log API keys or `Authorization` headers; enforce `validate_endpoint` + `ensure_credential_transport_safe` on every outgoing provider request.
- M2 acceptance requires BOTH deterministic `wiremock` contract tests AND verification against a real running Lemonade Server (`lemond 2026.42.1` is installed at `/usr/bin/lemond`) — never treat mocked tests alone as proof of M2 completion.
- Environment note: Use `CARGO_HOME=/tmp/kestrel-cargo-home` if host `~/.cargo` cache has not been cleaned.

## Review Focus

1. **Inline `<think>...</think>` split across arbitrary SSE chunk boundaries:** Chunks such as `"<thi"`, `"nk>plan</th"`, `"ink>answer"` must route thinking text to `ChatStreamEvent::ReasoningDelta` and answer text to `ChatStreamEvent::ContentDelta` without dropping characters or leaking partial tags (pinned in Task 1).
2. **Failed model switch after auto-unload (`ModelLoadPolicy::SingleActiveAutoUnload`):** When unloading Model A succeeds and loading Model B fails (e.g., `OutOfMemory`), `ModelService` must attempt best-effort restoration of Model A and report whether A was restored rather than stranding the user silently (pinned in Task 3).
3. **Mid-stream cancellation racing with trailing tokens:** Cancelling an active stream must stop reading promptly, flush buffered deltas strictly before emitting `ControlEvent::GenerationStopped`, and never emit both `GenerationStopped` and `GenerationCompleted` (pinned in Task 3).
4. **Unexpected/extra JSON fields or missing optional keys from live Lemonade responses:** Tolerant deserialization must accept unknown fields, missing `version`/`size`/`labels`, and unknown backend/recipe identifiers without returning `ProtocolError` (pinned in Task 2).
5. **Lemonade offline/unreachable on startup:** Startup probe must fail fast (short connect timeout), keep the desktop app responsive, and surface actionable `lemond` startup guidance without blocking window launch or spawning duplicate daemons (pinned in Tasks 3–5).

---

## File Structure Overview

```text
/home/heus/Work/kestrel/
├── Cargo.toml                                      # Add reqwest (rustls/json/stream), eventsource-stream, futures-util, wiremock
├── crates/
│   ├── providers/
│   │   ├── Cargo.toml
│   │   ├── src/
│   │   │   ├── lib.rs
│   │   │   ├── http.rs                             # Shared reqwest client builder, timeouts, safe auth headers, HTTP -> ProviderError mapping
│   │   │   ├── sse.rs                              # OpenAI-compatible SSE stream parser + cross-chunk <think> splitter + CancellationToken abort
│   │   │   └── lemonade.rs                         # LemonadeProvider implementing AiProvider, ModelLifecycle, HardwareTelemetry
│   │   └── tests/
│   │       ├── sse_and_http.rs                     # Unit + wiremock tests for SSE framing, <think> splitting, error mapping, cancel/timeout
│   │       ├── lemonade_contract.rs                # Deterministic wiremock contract tests for all M2 Lemonade endpoints
│   │       └── lemonade_live.rs                    # #[ignore] live integration test gated by LEMONADE_TEST_URL
│   ├── core/
│   │   ├── src/
│   │   │   ├── domain.rs                           # Add ProviderBinaryHint / ModelSwitchOutcome / QuickPromptSummary if needed
│   │   │   ├── events.rs                           # Extend AppCommand & ControlEvent for M2 provider/model/stream lifecycle
│   │   │   ├── model_service.rs                    # Server-aware ModelService (SingleActiveAutoUnload + restore, ServerManaged, ManualOnly)
│   │   │   └── runtime.rs                          # Wire ProviderRegistry, ModelService, active stream tasks, cancellation & clean shutdown
│   │   └── tests/
│   │       └── lemonade_service.rs                 # Headless async tests for model coordination, failed-switch restore, streaming & cancel
│   ├── ui-egui/
│   │   ├── src/
│   │   │   ├── state.rs                            # Provider/model view state, live stream buffer, reasoning text, inference stats
│   │   │   └── app.rs                              # Providers tab (Lemonade config/status/guidance/Load-Unload) + Home M2 quick-stream slice
│   │   └── tests/
│   │       └── shell_behavior.rs                   # Extend tests for offline guidance, model picker, streaming, stop, zero idle repaints
└── apps/desktop/
    └── src/
        └── main.rs                                 # Instantiate LemonadeProvider into ProviderRegistry, detect lemond on PATH, non-blocking startup probe
```

---

### Task 1: Shared HTTP Transport & OpenAI-Compatible SSE Parser (`kestrel-providers`)

**Files:**
- Modify: `Cargo.toml` (add `reqwest`, `eventsource-stream`, `futures-util`, `wiremock`)
- Modify: `crates/providers/Cargo.toml`
- Create: `crates/providers/src/http.rs`
- Create: `crates/providers/src/sse.rs`
- Modify: `crates/providers/src/lib.rs`
- Test: `crates/providers/tests/sse_and_http.rs`

**Interfaces:**
- Consumes: `kestrel-core` (`ChatRequest`, `ChatStreamEvent`, `FinishReason`, `ProviderError`, `TokenUsage`, `MessageRole`, `SamplingParams`), Task 4 (`ValidatedEndpoint`, `validate_endpoint`, `ensure_credential_transport_safe`).
- Produces:
  - `pub struct HttpTimeouts { pub connect: Duration, pub request: Duration, pub stream_idle: Duration }`
  - `pub struct ProviderHttpClient` (`new`, `endpoint()`, `build_url(path: &str) -> Url`, `get_json`, `post_json`, `post_sse_stream`) enforcing `ensure_credential_transport_safe`, applying `Authorization: Bearer` without logging secrets, and mapping network/timeout/HTTP error bodies into typed `ProviderError` (`Unreachable`, `Unauthorized`, `Timeout`, `ModelNotFound`, `ContextLimitExceeded`, `OutOfMemory`, `RateLimited`, `Cancelled`, `ProtocolError`).
  - `pub fn parse_openai_sse_stream(response: reqwest::Response, idle_timeout: Duration, cancel: CancellationToken) -> ChatEventStream` handling fragmented SSE lines, `[DONE]`, `delta.content`, `delta.reasoning_content`, cross-chunk `<think>...</think>` tag parsing, `usage`, and `finish_reason`.

- [ ] **Step 1: Add HTTP/SSE dependencies to workspace and write failing tests in `crates/providers/tests/sse_and_http.rs`**

```rust
#[tokio::test]
async fn sse_parser_handles_fragmented_chunks_and_cross_chunk_think_tags() {
    // Serve OpenAI SSE stream splitting "<think>plan</think>Hello world" across
    // chunks: "<thi", "nk>pl", "an</th", "ink>Hello ", "world", followed by usage + [DONE].
    // Assert exact ReasoningDelta concatenation == "plan", ContentDelta == "Hello world",
    // Usage populated, and Finished { finish_reason: Stop }.
}

#[tokio::test]
async fn sse_parser_handles_reasoning_content_field_and_cancellation() {
    // Verify delta.reasoning_content emits ReasoningDelta and cancelling CancellationToken
    // terminates the stream promptly with ProviderError::Cancelled.
}

#[tokio::test]
async fn http_error_mapping_classifies_auth_oom_context_rate_limit_and_timeout() {
    // wiremock responses for 401 -> Unauthorized, 404 -> ModelNotFound,
    // 429 with Retry-After: 5 -> RateLimited { retry_after_secs: Some(5) },
    // 400 "context length exceeded" -> ContextLimitExceeded,
    // 500 "out of memory" -> OutOfMemory, and delayed response -> Timeout.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-providers --test sse_and_http --offline` (after single `cargo fetch` for new crates)
Expected: FAIL because `http` and `sse` modules do not exist.

- [ ] **Step 3: Implement `crates/providers/src/http.rs` and `crates/providers/src/sse.rs`**

- Configure `reqwest` with `default-features = false, features = ["rustls-tls", "json", "stream"]` (verify exact feature name on `reqwest 0.13`, e.g., `rustls` vs `rustls-tls`, zero OpenSSL!).
- Implement a small stateful `ThinkTagSplitter` inside `sse.rs` buffering partial `<think>` / `</think>` prefixes cleanly across chunk boundaries and flushing remaining buffered text on stream finish.
- Wrap stream reads with `tokio::select!` on `cancel.cancelled()` and `tokio::time::timeout(idle_timeout, ...)`.

- [ ] **Step 4: Verify Task 1 passes**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo check -p kestrel-providers --lib --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-providers --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo clippy -p kestrel-providers --all-targets --offline -- -D warnings && CARGO_HOME=/tmp/kestrel-cargo-home cargo fmt --all -- --check`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/providers
git commit -m "feat(providers): add shared rustls HTTP client and OpenAI SSE parser with think-tag splitting"
```

---

### Task 2: `LemonadeProvider` Adapter & Contract + Live Integration Tests (`kestrel-providers`)

**Files:**
- Create: `crates/providers/src/lemonade.rs`
- Modify: `crates/providers/src/lib.rs`
- Test: `crates/providers/tests/lemonade_contract.rs`
- Test: `crates/providers/tests/lemonade_live.rs`

**Interfaces:**
- Consumes: Task 1 (`ProviderHttpClient`, `HttpTimeouts`, `parse_openai_sse_stream`), `kestrel-core` ports (`AiProvider`, `ModelLifecycle`, `HardwareTelemetry`, `ProviderConfig`, `ProviderStatus`, `LoadedModelInfo`, `ModelInfo`, `ModelListFilter`, `LoadOptions`, `SystemInfo`, `SystemStats`, `InferenceStats`, `SecretStore`).
- Produces:
  - `pub struct LemonadeProvider` (`new(config: ProviderConfig, api_key: Option<String>) -> Result<Self, ProviderError>`, implementing `AiProvider`, `ModelLifecycle`, and `HardwareTelemetry`).
  - Tolerant Lemonade JSON DTOs (`#[serde(default)]`, open `RecipeId`/`BackendId` strings, preserving extra unknown fields in `raw`/`extra`).

- [ ] **Step 1: Write failing contract tests (`lemonade_contract.rs`) and gated live test (`lemonade_live.rs`)**

```rust
// crates/providers/tests/lemonade_contract.rs
#[tokio::test]
async fn lemonade_health_parses_loaded_models_and_tolerates_extra_fields() {
    // Mock GET /v1/health with all_models_loaded[], version, max_loaded_models, and unknown_future_field.
    // Assert ProviderStatus fields parsed accurately without error.
}

#[tokio::test]
async fn lemonade_models_merges_loaded_state_and_supports_show_all_filter() {
    // Mock GET /v1/models and GET /v1/models?show_all=true + /v1/health.
    // Assert InstalledOnly vs AllCatalog URL query, loaded flag merged, open RecipeId preserved,
    // and conservative per-model ModelCapabilities populated from labels.
}

#[tokio::test]
async fn lemonade_load_unload_system_info_stats_and_chat_stream_contracts() {
    // Mock POST /v1/load (verify ctx_size, llamacpp_backend, llamacpp_device, llamacpp_args,
    // merge_args, save_options JSON body), POST /v1/unload (single model & all),
    // GET /v1/system-info (including an unknown future backend "npu-v3" with tier/devices),
    // GET /v1/system-stats, GET /v1/stats, and POST /v1/chat/completions SSE stream.
    // Also verify configurable non-default prefix (e.g., "/api/v1") routes correctly.
}
```
And in `crates/providers/tests/lemonade_live.rs`:
- `#[ignore = "requires a live Lemonade server (set LEMONADE_TEST_URL=http://127.0.0.1:13305)"]` test exercising real `health_check`, `system_info`, `list_models(InstalledOnly)`, and—when an installed model exists (or `LEMONADE_TEST_MODEL` is set)—`load_model`, `chat_stream` (verifying non-empty streamed tokens), mid-stream cancel, `last_inference_stats`, and `unload_model`.

- [ ] **Step 2: Run contract test to verify it fails**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-providers --test lemonade_contract --offline`
Expected: FAIL because `LemonadeProvider` does not exist.

- [ ] **Step 3: Implement `crates/providers/src/lemonade.rs`**

- Map endpoints via `self.http.build_url(...)` using configured `api_prefix` (default `/v1`):
  - `GET /health`, `GET /models` (+ `?show_all=true`), `POST /load`, `POST /unload`, `GET /system-info`, `GET /system-stats`, `GET /stats`, `POST /chat/completions`.
- Use operation-appropriate timeouts (`health`/`system-info`/`system-stats`: connect 2 s, total 5 s; `load`: connect 3 s, total 300 s; `chat_stream`: connect 5 s, idle 120 s or `config.request_timeout_secs`).
- Parse `system-info` `recipes.{recipe}.backends.{backend}` dynamically into `Vec<RecipeBackends>` with open `RecipeId`/`BackendId` strings, never hardcoding a closed enum.
- Infer per-model `ModelCapabilities` conservatively from model `labels` (`"reasoning"` -> `Supported`, `"vision"` -> `Supported`, `"tool-calling"`/`"tools"` -> `Supported`; leave unknown capabilities `CapabilitySupport::Unknown`).

- [ ] **Step 4: Verify Task 2 passes**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo check -p kestrel-providers --lib --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-providers --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo clippy -p kestrel-providers --all-targets --offline -- -D warnings && CARGO_HOME=/tmp/kestrel-cargo-home cargo fmt --all -- --check`
Expected: PASS with 0 warnings (contract tests green, live test compiled and `#[ignore]`d cleanly).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): implement LemonadeProvider adapter with wiremock contract and live tests"
```

---

### Task 3: Server-Aware `ModelService` & Streaming Orchestration (`kestrel-core`)

**Files:**
- Modify: `crates/core/src/domain.rs` (add `LocalServerBinaryState` & `ModelSwitchOutcome` if helpful)
- Modify: `crates/core/src/events.rs` (extend `AppCommand` & `ControlEvent` for M2)
- Create: `crates/core/src/model_service.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/core/src/lib.rs`
- Test: `crates/core/tests/lemonade_service.rs`

**Interfaces:**
- Consumes: `kestrel-core` ports (`AiProvider`, `ModelLifecycle`, `HardwareTelemetry`, `ProviderRegistry`, `ProviderRepository`, `SecretStore`), `StreamDeltaCoalescer`, `emit_control_event`.
- Produces:
  - `pub trait ProviderFactory: Send + Sync { fn build(&self, config: &ProviderConfig, secret: Option<String>) -> Result<Arc<dyn AiProvider>, ProviderError>; }` (keeps `kestrel-core` 100% free of concrete HTTP adapters — `kestrel-desktop` injects the concrete factory!).
  - `ModelService` with per-provider async mutex coordinating `ensure_model_loaded(provider, model_id, options, policy, has_other_active_stream, cancel)` and `unload_model(...)`:
    - `SingleActiveAutoUnload`: consults live `health_check()` first; if `model_id` is already loaded -> no-op; if another local stream is active on a conflicting model -> returns typed conflict error; if idle -> unloads conflicting loaded model(s) before calling `load_model`. If `load_model` fails after unloading model A, attempts best-effort restore of model A and returns structured `ModelSwitchError { target, cause, previous_model, previous_restored }`.
    - `ServerManaged`: skips client auto-unload (lets Lemonade's `max_loaded_models`/`auto_evict` manage slots) while still checking live health and avoiding mid-stream conflicts.
    - `ManualOnly`: refuses implicit load when unloaded and tells user to load explicitly.
  - Extended `AppCommand`: `ProbeProvider { provider_id }`, `RefreshModels { provider_id, filter }`, `LoadModel { provider_id, model_id, options }`, `UnloadModel { provider_id, model_id }`, `SendQuickPrompt { provider_id, model_id, prompt }`, `CancelGeneration { conversation_id }`, `UpdateProviderConfig(ProviderConfig)`.
  - Extended `ControlEvent`: `ProviderHealthUpdated { provider_id, status: Result<ProviderStatus, String>, unreachable_hint: Option<String> }`, `ModelsListed { provider_id, models: Vec<ModelInfo> }`, `ModelLoadStateChanged { provider_id, model_id: Option<ModelId>, state: ModelLoadState }`, `GenerationStarted { conversation_id, message_id, provider_id, model_id }`, `GenerationStopped { conversation_id, message_id }`, `GenerationStatsUpdated { conversation_id, message_id, stats: InferenceStats }`, `ProviderConfigSaved(ProviderConfig)`.

- [ ] **Step 1: Write failing headless service tests in `crates/core/tests/lemonade_service.rs`**

```rust
#[tokio::test]
async fn single_active_auto_unload_blocks_conflicting_stream_and_unloads_when_idle() {
    // Fake provider reports Model A loaded.
    // 1. With active stream on Model A, requesting Model B fails with conflict error (no unload called).
    // 2. When idle, requesting Model B calls unload(Model A) then load(Model B).
}

#[tokio::test]
async fn failed_model_switch_attempts_to_restore_previous_model() {
    // Fake provider has Model A loaded; load(Model B) fails with OutOfMemory.
    // Assert ModelService unloads A, tries load(B), sees OOM, calls load(A) to restore,
    // and reports previous_model = Some(A), previous_restored = true.
}

#[tokio::test]
async fn streaming_quick_prompt_flushes_deltas_before_completion_and_handles_cancel() {
    // 1. Complete stream: assert GenerationStarted -> coalesced deltas -> GenerationCompleted
    //    (all deltas observable before terminal event) -> GenerationStatsUpdated.
    // 2. Mid-stream CancelGeneration: assert stream aborts promptly, partial deltas flush strictly
    //    before GenerationStopped, and GenerationCompleted is NEVER emitted.
}

#[tokio::test]
async fn offline_provider_probe_emits_graceful_status_without_crashing_core() {
    // Fake provider returns ProviderError::Unreachable.
    // Assert ControlEvent::ProviderHealthUpdated reports Err(...) cleanly and AppCore stays responsive.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-core --test lemonade_service --offline`
Expected: FAIL because `model_service` and extended commands/events do not exist.

- [ ] **Step 3: Implement `model_service.rs` and update `domain.rs`, `events.rs`, `runtime.rs`, `lib.rs`**

- Keep `kestrel-core` strictly free of `reqwest`/`rusqlite`/`egui` (verify `cargo check -p kestrel-core --lib --offline`).
- Keep the full workspace compiling on Task 3's commit: provide a default `UnsupportedProviderFactory` (or `CoreDependencies::with_provider_factory(...)` builder) so existing `apps/desktop` and `event_runtime.rs` continue compiling cleanly until Task 5 injects `DesktopProviderFactory`.
- Track active stream `CancellationToken`s in `AppCore` (`HashMap<ConversationId, (ProviderId, ModelId, CancellationToken)>`), cancelling and draining them cleanly on `AppCommand::Shutdown`.
- Respect `StreamDeltaCoalescer::flush_stream` barrier strictly before emitting `GenerationCompleted`, `GenerationStopped`, or `GenerationFailed`.
- Ensure `UpdateProviderConfig` validates/persists via `ProviderRepository`, rebuilds the provider via `ProviderFactory` into `ProviderRegistry`, emits `ProviderConfigSaved`, and triggers `ProbeProvider`.

- [ ] **Step 4: Verify Task 3 passes**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo check -p kestrel-core --lib --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo test --workspace --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo clippy --workspace --all-targets --offline -- -D warnings && CARGO_HOME=/tmp/kestrel-cargo-home cargo fmt --all -- --check`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): add server-aware ModelService coordination and streaming orchestration"
```

---

### Task 4: Vertical-Slice Providers & Quick-Inference Streaming UI (`kestrel-ui`)

**Files:**
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Test: `crates/ui-egui/tests/shell_behavior.rs`

**Interfaces:**
- Consumes: Task 3 extended `AppCommand`, `ControlEvent`, `StreamDelta`, `ProviderConfig`, `ProviderStatus`, `ModelInfo`, `ModelLoadState`, `InferenceStats`.
- Produces:
  - Updated `UiLaunchInfo` adding `pub lemonade_binary_detected: bool` (read-only hint computed by `kestrel-desktop` to tailor offline guidance without spawning processes in `kestrel-ui`).
  - Sidebar navigation: **Home** (M2 Quick Local Inference slice), **Providers** (Lemonade connection/status/models/load-unload), **Settings** (General + Appearance).
  - Passive `UiViewState` holding provider configs, live health status, installed models, selected `(ProviderId, ModelId)`, active quick-stream `(ConversationId, MessageId, content, reasoning, stats, streaming_flag)`, and model load busy states.

- [ ] **Step 1: Add failing UI tests in `crates/ui-egui/tests/shell_behavior.rs`**

```rust
#[test]
fn providers_view_renders_offline_lemond_guidance_and_dispatches_probe_and_load() {
    // Fold ProviderHealthUpdated(Err("unreachable")) -> assert guidance mentions `lemond`
    // and Test Connection dispatches AppCommand::ProbeProvider.
    // Fold ModelsListed + click Load -> assert AppCommand::LoadModel dispatched.
}

#[test]
fn quick_inference_folds_stream_deltas_reasoning_and_dispatches_stop() {
    // Fold GenerationStarted -> StreamDelta(reasoning + content) -> assert rendered text &
    // Stop button visible while Send is disabled; trigger Stop -> AppCommand::CancelGeneration;
    // fold GenerationStopped -> Send re-enabled, partial text preserved, idle frames request 0 repaints.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-ui --test shell_behavior --offline`
Expected: FAIL because new M2 UI views/state helpers do not exist.

- [ ] **Step 3: Implement M2 Providers & Quick-Stream UI in `crates/ui-egui/src/{state.rs,app.rs}`**

- **Providers view:**
  - Lemonade connection card: status dot + badge (`Connected v<ver> · N loaded` / `Offline` / `Probing…`), editable Base URL (`http://127.0.0.1:13305`) and API Prefix (`/v1`), **Save & Test** button (`UpdateProviderConfig`), **Refresh** button (`ProbeProvider` + `RefreshModels`), and clear startup/shutdown guidance when offline (`lemond` if detected on host, or install link `https://lemonade-server.ai/docs/`).
  - Installed Models section: lists installed models with recipe/size/loaded badge and explicit **Load** / **Unload** buttons (disabled with spinner while loading/unloading).
- **Home M2 Quick-Stream slice:**
  - Model picker dropdown (picking an unloaded model sets target only — never auto-loads on browse).
  - Prompt input (`Enter` sends when idle, `Shift+Enter` newline; Send disabled while streaming; **Stop** button / `Esc` sends `CancelGeneration`).
  - Scrollable streamed response area with collapsible **Reasoning** section (when `reasoning` is non-empty), live content text, and post-completion throughput footer (`N.N tok/s · prompt/completion tokens` only when reported).
  - Strictly zero continuous repaints when idle; AccessKit semantic labels on all new controls.

- [ ] **Step 4: Verify Task 4 passes**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo check -p kestrel-ui --lib --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo test --workspace --offline && CARGO_HOME=/tmp/kestrel-cargo-home cargo clippy --workspace --all-targets --offline -- -D warnings && CARGO_HOME=/tmp/kestrel-cargo-home cargo fmt --all -- --check`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/ui-egui
git commit -m "feat(ui): add M2 Lemonade providers view and quick-inference streaming slice"
```

---

### Task 5: Desktop Provider Wiring & Real Live Lemonade Server Verification (`kestrel-desktop`)

**Files:**
- Modify: `apps/desktop/Cargo.toml` (if needed)
- Modify: `apps/desktop/src/main.rs`
- Modify: `AGENTS.md` / `docs/benchmarks/baseline.md` (only if live Lemonade verification completes; otherwise document exact live test status honestly)
- Test: `apps/desktop/src/main.rs` (unit tests for `DesktopProviderFactory` + startup provider registration)

**Interfaces:**
- Consumes: `kestrel-providers::LemonadeProvider`, `kestrel-core::ProviderFactory`, `kestrel-core::AppCommand::ProbeProvider`.
- Produces: runnable `kestrel-desktop` wired to live `LemonadeProvider` instances, non-blocking startup health probe, and read-only `PATH` check for `lemond` / `lemonade-server`.

- [ ] **Step 1: Write failing desktop wiring test in `apps/desktop/src/main.rs`**

```rust
#[tokio::test]
async fn desktop_provider_factory_builds_lemonade_provider_and_registers_on_bootstrap() {
    // Bootstrap in TempDir -> verify ProviderRegistry contains "lemonade-local"
    // built via DesktopProviderFactory with default http://127.0.0.1:13305 and /v1.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `CARGO_HOME=/tmp/kestrel-cargo-home cargo test -p kestrel-desktop --offline`
Expected: FAIL because `DesktopProviderFactory` is not implemented yet.

- [ ] **Step 3: Wire `DesktopProviderFactory`, startup non-blocking probe, and `PATH` binary check in `apps/desktop/src/main.rs`**

- Implement `DesktopProviderFactory` constructing `LemonadeProvider` for `ProviderKind::Lemonade` (and returning `ProviderError::Unsupported { capability: "openai_compatible (scheduled for M5)" }` for `OpenAiCompatible` until M5).
- On bootstrap, load enabled providers from `ProviderRepository`, resolve optional `api_key_ref` via `SecretStore`, register them in `ProviderRegistry`, and enqueue non-blocking `AppCommand::ProbeProvider` + `AppCommand::RefreshModels` after `LoadInitialState` so window startup is never delayed when `lemond` is offline.
- Check read-only whether `lemond` or `lemonade-server` exists on `PATH` to set `UiLaunchInfo::lemonade_binary_detected`.

- [ ] **Step 4: Run full automated verification gate & release build**

Run:
```bash
CARGO_HOME=/tmp/kestrel-cargo-home cargo fmt --all -- --check
CARGO_HOME=/tmp/kestrel-cargo-home cargo clippy --workspace --all-targets --offline -- -D warnings
CARGO_HOME=/tmp/kestrel-cargo-home cargo test --workspace --offline
CARGO_HOME=/tmp/kestrel-cargo-home cargo build --release -p kestrel-desktop --offline
```
Expected: All exit 0 with 0 warnings.

- [ ] **Step 5: Run Live Lemonade Verification (`lemond 2026.42.1`)**

Verify against a real running Lemonade Server (`LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture`):
- Capture real JSON shapes from `/v1/health`, `/v1/system-info`, and `/v1/models` to confirm our DTOs parse real `lemond 2026.42.1` responses with zero errors.
- If a local model is downloaded on the host, prove full load → streamed completion → cancel → stats → unload against the live server.
- If `lemond` is not running or has no downloaded model inside the sandbox, report this transparently and provide the exact host command so M2 is only signed off once live inference succeeds on the host!

- [ ] **Step 6: Commit**

```bash
git add apps/desktop
git commit -m "feat(desktop): wire LemonadeProvider factory and non-blocking startup probe"
```
