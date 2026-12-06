# M5 — Remote OpenAI-Compatible Providers & Zero-Disk Security Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver multi-provider support for arbitrary OpenAI-compatible remote and local endpoints with strict zero-disk secret hygiene (`keyring:<id>`, `env:VAR_NAME`, session-only memory), non-loopback HTTPS enforcement with explicit opt-in, per-model overrides (`model_user_settings`), and a clean multi-provider native UI without regressing Lemonade workflows.

**Architecture:** Extract a shared OpenAI chat completions DTO/parser helper (`openai_chat.rs`) in `kestrel-providers` and implement `OpenAiCompatibleProvider` on top of the existing `rustls` `ProviderHttpClient` and SSE parser. Add atomic `AppCommand::SaveProvider { config, secret_update }` and `AppCommand::DeleteProvider` with redacted `Debug` and hardened startup hydration in `kestrel-core`, then expose Approach-1 multi-provider management (`providers_view.rs`), provider switching + remote `model_user_settings` overrides in `models_view.rs`, and a grouped multi-provider chat model picker in `kestrel-ui`, wired via `DesktopProviderFactory` in `kestrel-desktop`.

**Tech Stack:** Rust 2024 (`rust-version = "1.95"`), `egui`/`eframe 0.37` (AccessKit + clipboard + `glow`/Wayland), `reqwest` (`rustls`), `eventsource-stream 0.2`, `keyring 3`, `rusqlite 0.43` (bundled WAL + FTS5, v1 schema unchanged), `tokio 1`, `tokio-util 0.7`, `thiserror 2`, `wiremock 0.6` (dev). Zero new external crate dependencies.

**Spec:** [docs/superpowers/specs/2026-12-05-m5-openai-compatible-providers-design.md](../specs/2026-12-05-m5-openai-compatible-providers-design.md), [docs/implementation/roadmap.md](../../implementation/roadmap.md) (M5), [docs/architecture/provider-system.md](../../architecture/provider-system.md), [docs/decisions/ADR-0003-persistence-sqlite-toml-keyring.md](../../decisions/ADR-0003-persistence-sqlite-toml-keyring.md).

## Global Constraints

- Rust 2024 edition (`resolver = "2"`), MSRV `1.95.0`; workspace-wide `[workspace.lints.rust] unsafe_code = "forbid"` inherited via `[lints] workspace = true` in every crate.
- Strict inverted Ports & Adapters DAG: `kestrel-core` MUST NOT depend on `kestrel-providers`, `kestrel-storage`, `reqwest`, `rusqlite`, `keyring`, or `egui`; `kestrel-ui` MUST NEVER perform HTTP requests, SQLite queries, filesystem I/O, keyring calls, or `tokio::spawn` tasks.
- Zero-disk secret hygiene: API keys and credential headers are NEVER written to `kestrel.db`, `settings.toml`, or any file on disk, and NEVER printed in `Debug` or `tracing` logs. When an OS keyring daemon is unavailable, fail cleanly with `StorageError::KeyringUnavailable` and direct the user to `env:VAR_NAME` or `Session Only (Memory)`.
- Remote transport security: non-loopback plain `http://` endpoints with configured credentials (`api_key_ref.is_some()` or resolved `api_key.is_some()` or sensitive custom header) MUST fail with `ProviderError::InsecureEndpointBlocked` unless `allow_insecure_http == true`.
- No SQLite schema migration (v1 `providers` and `model_user_settings` already contain all required columns); no new external crates.
- No decorative UI (`AGENTS.md` Rule #9): do not expose `supports_reasoning` in UI; do not show Load/Unload/Pull/Delete model buttons on non-lifecycle/non-catalog providers; preserve unedited `SamplingParams` fields when saving `model_user_settings`.
- Zero continuous idle repaints in `egui::App`; stable widget IDs (`.id_salt(...)` / `ui.push_id(...)`); WCAG 2.2 AA contrast (`>= 4.5:1` text, `>= 3:1` controls/focus rings); AccessKit labels; clean layout down to `320×240`.
- Never claim M5 complete without `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, full `cargo test --workspace`, raw-bytes zero-secret E2E check, and live Lemonade regression verification.

## Review Focus

1. **Sensitive credential headers smuggled into SQLite `custom_headers`:** Submitting `Authorization`, `X-Api-Key`, `Api-Key`, `Proxy-Authorization`, `Cookie`, or `*-api-key`/`*-secret` via `custom_headers` must be rejected before SQLite persistence (pointing to the zero-disk API Key field), and `ProviderConfig`'s `Debug` output must redact header values — pinned in Task 1 (`sensitive_custom_header_guard_and_redacted_debug`), Task 3 (`save_provider_rejects_sensitive_custom_headers_and_aborts_cleanly`), and Task 4 (`providers_view_blocks_sensitive_custom_headers_and_shows_insecure_http_guard`).
2. **Unset `env:VAR` or deleted `keyring:<id>` (`Ok(None)`) bypassing auth or `InsecureEndpointBlocked`:** Both at startup hydration and on `SaveProvider`, a configured `SecretRef::Keyring` or `SecretRef::EnvVar` resolving to `Ok(None)` must NEVER silently register an unauthenticated provider, and configuring non-loopback plain `http://` with an unset `env:VAR` must still trigger `InsecureEndpointBlocked` unless `allow_insecure_http == true` — pinned in Task 2 (`openai_compatible_blocks_non_loopback_http_even_before_secret_resolves`) and Task 3 (`startup_hydration_and_save_handle_missing_keyring_and_unset_env_safely`).
3. **Custom OpenAI-compatible gateways that disable `GET /v1/models` (`404`/`405`):** When `custom_models` is populated and `GET /models` returns `404` or `405`, `health_check` must still report reachable (with an explanatory status note) and `list_models` must return the deduplicated manual `custom_models` entries cleanly — pinned in Task 2 (`openai_compatible_models_merges_custom_and_falls_back_on_404_405`).
4. **Silent clobbering of unedited `SamplingParams` when saving remote `ModelOptions`:** Saving `context_length_override` or `ModelCapabilityOverrides` in the Options Drawer must preserve previously persisted `frequency_penalty`, `presence_penalty`, `stop`, and `top_k`/`min_p`/`repeat_penalty` values rather than overwriting them with `None`/`Vec::new()` — pinned in Task 4 (`models_view_remote_options_drawer_preserves_sampling_and_wires_extended_samplers`).
5. **Deleting or disabling a provider while a conversation is actively streaming on it (or deleting `lemonade-local`):** `DeleteProvider` must refuse deleting `"lemonade-local"` and refuse deleting (and `SaveProvider` must refuse disabling) any provider with an active chat stream, while succeeding cleanly when idle and cleaning up keyring/session secrets and cascaded `model_user_settings` — pinned in Task 3 (`delete_and_disable_provider_enforce_builtin_and_active_stream_guards`).

---

## File Structure Map

| File | Action | Responsibility |
|---|---|---|
| `crates/core/src/domain.rs` | Modify | Add `is_sensitive_custom_header(&str) -> bool`, `is_non_loopback_plain_http(&str) -> bool`, and manual redacted `fmt::Debug` on `ProviderConfig`. |
| `crates/core/src/events.rs` | Modify | Add `ProviderSecretUpdate` (with redacted `fmt::Debug`), `AppCommand::SaveProvider`, `AppCommand::DeleteProvider`, and `ControlEvent::ProviderDeleted`. |
| `crates/core/tests/domain_and_ports.rs` | Modify | Unit tests for sensitive header classification, non-loopback HTTP helper, and redacted `Debug` on `ProviderConfig` & `ProviderSecretUpdate`. |
| `crates/providers/src/http.rs` | Modify | Delegate `is_sensitive_header` to `kestrel_core::domain::is_sensitive_custom_header`; add `has_configured_credentials: bool` support in `ProviderHttpClient::new_with_credential_hint` (keeping `new` compatible). |
| `crates/providers/src/openai_chat.rs` | Create | Shared OpenAI `/chat/completions` request DTO builder (`build_chat_request_dto`) and `/models` response DTOs used by both `LemonadeProvider` and `OpenAiCompatibleProvider`. |
| `crates/providers/src/lemonade.rs` | Modify | Reuse `crate::openai_chat::build_chat_request_dto` and pass `config.api_key_ref.is_some()` to `ProviderHttpClient`. |
| `crates/providers/src/openai_compatible.rs` | Create | `OpenAiCompatibleProvider` implementing `AiProvider` (`health_check`, `list_models` with `custom_models` merge + 404/405 fallback, `chat_stream`, conservative `ModelCapabilities`, redacted `Debug`). |
| `crates/providers/src/lib.rs` | Modify | Export `OpenAiCompatibleProvider`. |
| `crates/providers/tests/openai_compatible_contract.rs` | Create | `wiremock` contract tests for `OpenAiCompatibleProvider` (models, custom fallback, SSE/reasoning/cancel, sampler omission, 401/403/429/400/timeout, `InsecureEndpointBlocked`, redacted `Debug`). |
| `crates/core/src/runtime.rs` | Modify | Implement `handle_save_provider`, `handle_delete_provider`, hardened `hydrate_registry_from_configs`, non-Lemonade `unreachable_guidance`, and remote model-options capability refresh. |
| `crates/core/tests/m5_providers_and_secrets.rs` | Create | Headless `AppCore` tests for `SaveProvider`, `DeleteProvider`, keyring unavailable, missing/unset secrets (`Ok(None)`), startup hydration errors, active-stream guards, and remote `model_user_settings` overrides. |
| `crates/storage/tests/storage_integration.rs` | Modify | Add zero-disk raw-bytes verification and provider-delete cascade test for remote `ProviderConfig` + `model_user_settings`. |
| `crates/ui-egui/src/state.rs` | Modify | Add `ProviderSecretMode`, `NewProviderDraft`, extended `ProviderUiState`, `PendingConfirmation::DeleteProvider`, `models_selected_provider_id`, `ModelOptionsDrawerState` base-`SamplingParams` preservation + extended sampler drafts, `ProviderDeleted` folding, and secret draft zeroing on submit. |
| `crates/ui-egui/src/providers_view.rs` | Create | Multi-provider `Providers` view (Approach 1: selector strip with status + `Insecure HTTP` badge, `+ Add Provider` with presets, editor with non-loopback HTTP guard, zero-disk API key UX, non-secret custom headers, manual models, Lemonade vs remote lower panel). |
| `crates/ui-egui/src/models_view.rs` | Modify | Add provider switcher strip; hide Lemonade-only controls for non-catalog providers; remote `Options` drawer with `Context Length Override`, sampling + conditional `Top-K`/`Min-P`/`Repeat Penalty`, and wired `Assistant Prefill` / `Extended Samplers` overrides. |
| `crates/ui-egui/src/chat_view.rs` | Modify | Multi-provider model picker across all enabled providers (`[Provider] model_id` when >1 provider enabled, lazy binding without load badges for remote models). |
| `crates/ui-egui/src/sidebar.rs` | Modify | Show `+N remote` indicator alongside Lemonade status in the footer pill when remote providers are enabled. |
| `crates/ui-egui/src/app.rs` & `crates/ui-egui/src/lib.rs` | Modify | Wire `providers_view::render_providers_view`, `DeleteProvider` confirmation modal, rollback on `SaveProvider` dispatch failure, and export `providers_view`. |
| `crates/ui-egui/tests/m5_providers_ui.rs` | Create | Headless `egui` + AccessKit tests for multi-provider `Providers`, remote `Models`/Options drawer, grouped chat picker, `320×240` zero-idle-repaint verification, and WCAG AA contrast. |
| `apps/desktop/src/main.rs` | Modify | Wire `ProviderKind::OpenAiCompatible` in `DesktopProviderFactory` and probe all enabled providers on startup. |
| `apps/desktop/tests/m5_end_to_end.rs` | Create | End-to-end test with real `SqliteStore` + `StrictSecretStore` + `OpenAiCompatibleProvider` + `wiremock` asserting chat streaming, restart durability, and zero API key bytes in `kestrel.db` and `settings.toml`. |
| `AGENTS.md` | Modify | Align M5 milestone description with `docs/implementation/roadmap.md` (Assistants remain in M7). |

---

### Task 1: Core Contracts, Sensitive Header Guard, Redacted `Debug`, and Provider Lifecycle Commands

**Files:**
- Modify: `crates/core/src/domain.rs`
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs` (minimal compile-clean match arms for new `AppCommand`s; full logic in Task 3)
- Modify: `crates/ui-egui/src/state.rs` (minimal compile-clean match arm for `ControlEvent::ProviderDeleted`; full logic in Task 4)
- Test: `crates/core/tests/domain_and_ports.rs`

**Interfaces:**
- Consumes: Existing `ProviderConfig`, `ProviderId`, `SecretRef`, `AppCommand`, `ControlEvent`.
- Produces:
  - `crates/core/src/domain.rs`:
    - `pub fn is_sensitive_custom_header(name: &str) -> bool` — returns `true` for case-insensitive `authorization`, `proxy-authorization`, `x-api-key`, `api-key`, `x-auth-token`, `x-access-token`, `cookie`, `set-cookie`, `x-secret`, or suffixes `-api-key`, `-auth-token`, `-secret`; returns `false` for `HTTP-Referer`, `X-Title`, `OpenAI-Organization`, `OpenAI-Project`, `Accept`, `User-Agent`.
    - `pub fn is_non_loopback_plain_http(base_url: &str) -> bool` — pure std check returning `true` iff trimmed URL starts with case-insensitive `http://` and its authority host is non-empty and NOT `localhost`, `localhost.`, IPv4 loopback (`127.0.0.0/8`), or IPv6 loopback (`[::1]`).
    - Manual `impl fmt::Debug for ProviderConfig` redacting `custom_headers` values as `"<redacted>"` (showing only header names).
  - `crates/core/src/events.rs`:
    - `#[derive(Clone, PartialEq, Eq)] pub enum ProviderSecretUpdate { Unchanged, StoreKeyring { key: String, secret: String }, SetEnvVar(String), SetSessionOnly(String), Clear }` with manual `fmt::Debug` that NEVER prints `secret` (renders `"<redacted>"`).
    - `AppCommand::SaveProvider { config: ProviderConfig, secret_update: ProviderSecretUpdate }`
    - `AppCommand::DeleteProvider { provider_id: ProviderId }`
    - `ControlEvent::ProviderDeleted { provider_id: ProviderId }`

- [ ] **Step 1: Write failing tests in `crates/core/tests/domain_and_ports.rs`**

Add `sensitive_custom_header_guard_and_redacted_debug` asserting:
- `is_sensitive_custom_header` returns `true` for `"Authorization"`, `"x-api-key"`, `"Api-Key"`, `"Proxy-Authorization"`, `"Cookie"`, `"X-Custom-Api-Key"`, `"X-Provider-Secret"` and `false` for `"HTTP-Referer"`, `"X-Title"`, `"OpenAI-Organization"`, `"OpenAI-Project"`.
- `is_non_loopback_plain_http` returns `true` for `"http://api.example.com"`, `"http://192.168.1.50:8000/v1"`, `"HTTP://10.0.0.5:11434"` and `false` for `"https://api.openai.com"`, `"http://127.0.0.1:13305"`, `"http://localhost:11434"`, `"http://[::1]:8080"`, `""`.
- `format!("{provider_cfg:?}")` contains header keys (e.g. `"X-Title"`) and `"<redacted>"`, and does NOT contain custom header values.
- `format!("{:?}", ProviderSecretUpdate::StoreKeyring { key: "k1".into(), secret: "sk-secret-123".into() })` and `ProviderSecretUpdate::SetSessionOnly("sk-session-456".into())` contain `"<redacted>"` and do NOT contain `"sk-secret-123"` or `"sk-session-456"`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-core --test domain_and_ports --offline`
Expected: FAIL to compile (`is_sensitive_custom_header`, `is_non_loopback_plain_http`, `ProviderSecretUpdate` undefined).

- [ ] **Step 3: Implement domain helpers, redacted `Debug`, and event variants**

Implement `is_sensitive_custom_header`, `is_non_loopback_plain_http`, and manual `fmt::Debug for ProviderConfig` in `crates/core/src/domain.rs`.
Add `ProviderSecretUpdate` (with redacted `fmt::Debug`), `AppCommand::SaveProvider`, `AppCommand::DeleteProvider`, and `ControlEvent::ProviderDeleted` in `crates/core/src/events.rs`.
Add compile-clean exhaustive match arms in `crates/core/src/runtime.rs` (temporarily emitting `ErrorBanner("not yet wired")` for `SaveProvider`/`DeleteProvider` until Task 3) and `crates/ui-egui/src/state.rs` (no-op arm for `ControlEvent::ProviderDeleted` until Task 4).

- [ ] **Step 4: Run tests and clippy to verify Task 1**

Run: `cargo clippy --workspace --all-targets --offline -- -D warnings && cargo test -p kestrel-core --test domain_and_ports --offline`
Expected: PASS (0 warnings, all tests green).

- [ ] **Step 5: Commit Task 1**

```bash
git add crates/core/src/domain.rs crates/core/src/events.rs crates/core/src/runtime.rs crates/core/tests/domain_and_ports.rs crates/ui-egui/src/state.rs
git commit -m "feat(core): add M5 sensitive header guard, redacted Debug, and provider lifecycle commands"
```

---

### Task 2: Shared OpenAI Chat Helper, Transport Security Tightening, and `OpenAiCompatibleProvider`

**Files:**
- Modify: `crates/providers/src/http.rs`
- Create: `crates/providers/src/openai_chat.rs`
- Modify: `crates/providers/src/lemonade.rs`
- Create: `crates/providers/src/openai_compatible.rs`
- Modify: `crates/providers/src/lib.rs`
- Create: `crates/providers/tests/openai_compatible_contract.rs`

**Interfaces:**
- Consumes: `kestrel_core::domain::{is_sensitive_custom_header, CapabilitySupport, ChatRequest, ModelCapabilities, ModelId, ModelInfo, ModelListFilter, ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus}`, `ProviderHttpClient`, `validate_endpoint`, `ensure_credential_transport_safe`, `parse_openai_sse_stream`.
- Produces:
  - `crates/providers/src/http.rs`:
    - `ProviderHttpClient::new_with_credential_hint(endpoint: ValidatedEndpoint, api_key: Option<String>, has_configured_credentials: bool, allow_insecure_http: bool, custom_headers: BTreeMap<String, String>, connect_timeout: Duration) -> Result<Self, ProviderError>` — sets `has_credentials = api_key.is_some() || has_configured_credentials || has_sensitive_custom_header` before calling `ensure_credential_transport_safe`. Existing `ProviderHttpClient::new(...)` delegates with `has_configured_credentials = false`.
  - `crates/providers/src/openai_chat.rs`:
    - `pub(crate) struct ChatCompletionRequestDto<'a>`, `pub(crate) fn build_chat_request_dto(request: &ChatRequest) -> ChatCompletionRequestDto<'_>`
    - `pub(crate) struct OpenAiModelsListDto`, `pub(crate) struct OpenAiModelEntryDto` (extracts `id`, optional `context_length` / `max_context_length` / `max_model_len`, tolerates unknown extra fields).
  - `crates/providers/src/openai_compatible.rs`:
    - `pub struct OpenAiCompatibleProvider` (redacted `fmt::Debug`, `impl AiProvider`, all optional capability downcasts return `None`)
    - `pub fn new(config: ProviderConfig, api_key: Option<String>) -> Result<Self, ProviderError>`

- [ ] **Step 1: Write failing contract tests in `crates/providers/tests/openai_compatible_contract.rs`**

Add `wiremock` contract tests covering:
1. `openai_compatible_blocks_non_loopback_http_even_before_secret_resolves`:
   - `http://api.example.com` + `api_key_ref: Some(SecretRef::EnvVar("OPENAI_API_KEY".into()))` + `api_key: None` + `allow_insecure_http: false` -> `Err(ProviderError::InsecureEndpointBlocked { .. })`.
   - Same config with `allow_insecure_http: true` -> `Ok(_)`.
   - `http://api.example.com` + `api_key: Some("sk-test")` + `allow_insecure_http: false` -> `Err(ProviderError::InsecureEndpointBlocked { .. })`.
   - `http://127.0.0.1:11434` + `api_key: Some("sk-local")` + `allow_insecure_http: false` -> `Ok(_)`.
   - `https://api.example.com` + `api_key: Some("sk-remote")` + `allow_insecure_http: false` -> `Ok(_)`.
   - `format!("{provider:?}")` redacts `"sk-remote"` and custom header values.
2. `openai_compatible_models_merges_custom_and_falls_back_on_404_405`:
   - `GET /v1/models` returns `gpt-4o-mini` (with `context_length: 128000`) and `custom-a`; `config.custom_models` contains `["custom-a", "manual-only"]` -> returns deduplicated entries with server metadata preserved for `custom-a`, `context_length: Some(128000)` for `gpt-4o-mini`, `context_length: None` for `manual-only`, and conservative defaults (`supports_assistant_prefill: Unsupported`, `supports_extended_samplers: Unsupported`, `supports_reasoning: Unknown`).
   - When `GET /v1/models` returns `404` or `405` and `config.custom_models = ["manual-model"]`: `health_check` returns `Ok(ProviderStatus { reachable: true, .. })` and `list_models` returns `[ModelInfo { id: "manual-model", .. }]`.
   - When `GET /v1/models` returns `404` and `config.custom_models` is empty: `health_check` and `list_models` return `Err(_)`.
3. `openai_compatible_chat_stream_forwards_headers_filters_samplers_and_handles_reasoning_and_cancel`:
   - Sends `Authorization: Bearer sk-live` + non-secret custom header (`X-Title: Kestrel`) to `POST /v1/chat/completions`.
   - Verifies JSON body omits `top_k`, `min_p`, `repeat_penalty` when `None` in `ChatRequest.params`, and includes them when `Some(...)`.
   - Streams `reasoning_content` + `<think>` + `content` + `usage` + `[DONE]` into `ChatStreamEvent::{ReasoningDelta, ContentDelta, Usage, Finished}`.
   - Verifies cancellation via `CancellationToken` aborts stream cleanly.
4. `openai_compatible_maps_auth_rate_limit_context_limit_and_timeout_errors`:
   - `401` / `403` -> `ProviderError::Unauthorized { status }`.
   - `429` with `Retry-After: 7` -> `ProviderError::RateLimited { retry_after_secs: Some(7) }`.
   - `400` with `"maximum context length exceeded"` -> `ProviderError::ContextLimitExceeded { .. }`.
   - Slow endpoint exceeding `request_timeout_secs` -> `ProviderError::Timeout { .. }`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-providers --test openai_compatible_contract --offline`
Expected: FAIL to compile (`OpenAiCompatibleProvider` undefined).

- [ ] **Step 3: Implement `http.rs` update, `openai_chat.rs`, `lemonade.rs` reuse, and `openai_compatible.rs`**

- In `crates/providers/src/http.rs`, delegate `is_sensitive_header` to `kestrel_core::domain::is_sensitive_custom_header` and add `ProviderHttpClient::new_with_credential_hint`.
- Extract `ChatCompletionRequestDto`, `ChatMessageDto`, `StreamOptionsDto`, `build_chat_request_dto`, and `OpenAiModelsListDto` / `OpenAiModelEntryDto` into `crates/providers/src/openai_chat.rs`.
- Update `crates/providers/src/lemonade.rs` to use `crate::openai_chat::build_chat_request_dto` and `ProviderHttpClient::new_with_credential_hint(..., config.api_key_ref.is_some(), ...)`.
- Implement `OpenAiCompatibleProvider` in `crates/providers/src/openai_compatible.rs` and export it in `crates/providers/src/lib.rs`:
  - `new`: check `config.kind == ProviderKind::OpenAiCompatible`, validate endpoint, build `ProviderHttpClient::new_with_credential_hint(..., config.api_key_ref.is_some(), ...)`.
  - `health_check`: `GET {prefix}/models` with connect `5s` / total `min(request_timeout, 10s)`; treat `404`/`405` as reachable only when `!self.config.custom_models.is_empty()`.
  - `list_models`: `GET {prefix}/models` merged with deduplicated `config.custom_models`, conservative `ModelCapabilities`, deterministic sort by `id`.
  - `chat_stream`: `POST {prefix}/chat/completions` with `build_chat_request_dto(&request)` and `stream_idle` from `config.request_timeout_secs` (default `120s`).

- [ ] **Step 4: Run all `kestrel-providers` tests and clippy**

Run: `cargo clippy --workspace --all-targets --offline -- -D warnings && cargo test -p kestrel-providers --offline`
Expected: PASS (all existing Lemonade + HTTP/SSE/security tests + all 4 new `openai_compatible_contract` tests green).

- [ ] **Step 5: Commit Task 2**

```bash
git add crates/providers/src/http.rs crates/providers/src/openai_chat.rs crates/providers/src/lemonade.rs crates/providers/src/openai_compatible.rs crates/providers/src/lib.rs crates/providers/tests/openai_compatible_contract.rs
git commit -m "feat(providers): add OpenAiCompatibleProvider and shared OpenAI chat helper"
```

---

### Task 3: `AppCore` Multi-Provider CRUD, Atomic Zero-Disk Secrets, Startup Hydration Hardening, and Storage Zero-Disk Verification

**Files:**
- Modify: `crates/core/src/runtime.rs`
- Create: `crates/core/tests/m5_providers_and_secrets.rs`
- Modify: `crates/storage/tests/storage_integration.rs`

**Interfaces:**
- Consumes: `ProviderSecretUpdate`, `is_sensitive_custom_header`, `AppCommand::{SaveProvider, DeleteProvider, UpdateProviderConfig}`, `ControlEvent::{ProviderConfigSaved, ProviderDeleted, ProviderHealthUpdated, ModelsListed, ModelOptionsSaved}`, `ProviderRepository`, `ModelSettingsRepository`, `SecretStore`, `ProviderFactory`.
- Produces:
  - `AppCore` handling:
    - `AppCommand::SaveProvider { config, secret_update }` (and `UpdateProviderConfig(config)` delegating with `ProviderSecretUpdate::Unchanged`)
    - `AppCommand::DeleteProvider { provider_id }`
    - Hardened `hydrate_registry_from_configs` returning startup per-provider error list emitted as `ControlEvent::ProviderHealthUpdated { provider_id, status: Err(reason), unreachable_hint: None }` right after `InitialStateLoaded`
    - `unreachable_guidance(ProviderKind::OpenAiCompatible, endpoint)` returning clean non-Lemonade guidance
    - `handle_save_model_options_cmd` working cleanly with `server_options: None` and emitting `ModelOptionsSaved { reload_required: false, .. }`

- [ ] **Step 1: Write failing tests in `crates/core/tests/m5_providers_and_secrets.rs` and `crates/storage/tests/storage_integration.rs`**

In `crates/core/tests/m5_providers_and_secrets.rs`, write tests with in-memory fake `SecretStore` (supporting configurable `KeyringUnavailable` error & `NoEntry` = `Ok(None)`), fake `ProviderFactory`, fake `AiProvider`, and fake repos:
1. `save_provider_supports_keyring_env_session_clear_and_unchanged_atomically`:
   - Creating a provider with `StoreKeyring { key, secret }` stores in keyring, persists `SecretRef::Keyring(key)`, registers provider, emits `ProviderConfigSaved`, and triggers probe + model refresh.
   - Updating with `SetSessionOnly`, `SetEnvVar`, `Clear`, and `Unchanged` cleans up superseded keyring/session secrets and passes the expected secret to `ProviderFactory::build`.
   - When `SecretStore::store_keyring` returns `StorageError::KeyringUnavailable`, save aborts cleanly with an actionable `ErrorBanner` mentioning `env:VAR_NAME` / session-only, writes nothing to `ProviderRepository`, and leaves existing registry intact.
2. `save_provider_rejects_sensitive_custom_headers_and_aborts_cleanly`:
   - `custom_headers` containing `Authorization` or `X-Api-Key` fails validation with `ErrorBanner`, never mutates `SecretStore`, `ProviderRepository`, or `ProviderRegistry`.
3. `startup_hydration_and_save_handle_missing_keyring_and_unset_env_safely`:
   - On `LoadInitialState` when an enabled provider has `SecretRef::Keyring("missing")` returning `Ok(None)` or `Err(KeyringUnavailable)`, OR `SecretRef::EnvVar("UNSET_KEY")` returning `Ok(None)`: provider is NOT registered in `ProviderRegistry` (zero unauthenticated builds) and `ProviderHealthUpdated { status: Err(_), .. }` is emitted right after `InitialStateLoaded`.
   - On `SaveProvider` with `SetEnvVar("UNSET_KEY")` where `resolve` returns `Ok(None)`:
     - If `ProviderFactory::build` rejects (e.g. `InsecureEndpointBlocked`), save aborts cleanly without persisting.
     - If endpoint is valid (`https://...`), config is persisted to `ProviderRepository`, provider remains unregistered, and `ProviderConfigSaved` + `ProviderHealthUpdated { status: Err(_), .. }` are emitted.
4. `delete_and_disable_provider_enforce_builtin_and_active_stream_guards`:
   - `DeleteProvider { provider_id: "lemonade-local" }` fails cleanly with `ErrorBanner` and leaves it in SQLite/registry.
   - While a conversation is actively streaming on `openai-1`, `DeleteProvider` and `SaveProvider { enabled: false }` both fail cleanly with `ErrorBanner`.
   - Once stream completes, `DeleteProvider { provider_id: "openai-1" }` deletes keyring & session secrets, removes from registry & repo, and emits `ControlEvent::ProviderDeleted`.
5. `remote_model_user_settings_overrides_apply_to_chat_sampling_and_continue`:
   - `SaveModelOptions { server_options: None, user_settings }` on an `OpenAiCompatible` provider persists `context_length_override`, `top_k`/`min_p`/`repeat_penalty`, `supports_extended_samplers: Supported`, and `supports_assistant_prefill: Supported`, emits `ModelOptionsSaved { reload_required: false, .. }`, and subsequent `SendMessage` / `ContinueMessage` honors the extended samplers and assistant prefill.

In `crates/storage/tests/storage_integration.rs`, add `sqlite_remote_provider_stores_zero_secrets_and_cascades_model_settings`:
- Upserts an `OpenAiCompatible` provider with `SecretRef::Keyring("openai-main")` and `SecretRef::SessionOnly` (verified `api_key_ref` stored as `NULL`), saves `ModelUserSettings`, scans raw SQLite database file bytes to confirm zero plaintext secrets appear, deletes the provider, and confirms `get_model_settings` returns `Ok(None)`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p kestrel-core --test m5_providers_and_secrets --offline`
Expected: FAIL (stubs return `"not yet wired"`).

- [ ] **Step 3: Implement `handle_save_provider`, `handle_delete_provider`, hardened startup hydration, and remote guidance in `crates/core/src/runtime.rs`**

Follow §5.2 of the design spec verbatim:
- Validate non-empty `display_name` & `base_url`, trim & deduplicate `custom_models`, reject empty header keys and `is_sensitive_custom_header(key)`.
- Check active streams before disabling (`!config.enabled`) or deleting (`DeleteProvider`).
- Build prospective `(api_key_ref, secret)` and run `provider_factory.build(&prospective_cfg, prospective_secret)` BEFORE mutating `SecretStore` or `ProviderRepository`.
- Handle `SetEnvVar` unset (`Ok(None)`) after transport validation passes by persisting config, keeping provider unregistered, and emitting `ProviderConfigSaved` + `ProviderHealthUpdated(Err(...))`.
- Handle `KeyringUnavailable` on `store_keyring` by emitting actionable `ErrorBanner` and aborting without persisting.
- Clean up replaced keyring/session entries on mode change or `DeleteProvider`.
- On `SaveProvider` with `enabled && built`: spawn probe, and when probe succeeds trigger `RefreshModels(InstalledOnly)` so models hydrate automatically.
- Harden `hydrate_registry_from_configs` to emit `ProviderHealthUpdated(Err(...))` after `InitialStateLoaded` for missing/failing keyring, unset `env:VAR`, or factory build errors (`InsecureEndpointBlocked`, invalid URL), never registering an unauthenticated provider when a `Keyring` or `EnvVar` ref is configured.
- Update `unreachable_guidance` for `ProviderKind::OpenAiCompatible`.

- [ ] **Step 4: Run core & storage tests and clippy**

Run: `cargo clippy --workspace --all-targets --offline -- -D warnings && cargo test -p kestrel-core -p kestrel-storage --offline`
Expected: PASS (0 warnings, all core & storage tests green).

- [ ] **Step 5: Commit Task 3**

```bash
git add crates/core/src/runtime.rs crates/core/tests/m5_providers_and_secrets.rs crates/storage/tests/storage_integration.rs
git commit -m "feat(core): implement atomic SaveProvider/DeleteProvider, zero-disk secret lifecycle, and hardened hydration"
```

---

### Task 4: Multi-Provider Native UI (`Providers`, `Models`, Remote Options Drawer, Grouped Chat Picker & Sidebar)

**Files:**
- Modify: `crates/ui-egui/src/state.rs`
- Create: `crates/ui-egui/src/providers_view.rs`
- Modify: `crates/ui-egui/src/models_view.rs`
- Modify: `crates/ui-egui/src/chat_view.rs`
- Modify: `crates/ui-egui/src/sidebar.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Create: `crates/ui-egui/tests/m5_providers_ui.rs`

**Interfaces:**
- Consumes: `ProviderSecretUpdate`, `is_sensitive_custom_header`, `is_non_loopback_plain_http`, `AppCommand::{SaveProvider, DeleteProvider, RefreshModels, ProbeProvider, LoadModelOptions, SaveModelOptions}`, `ControlEvent::{ProviderConfigSaved, ProviderDeleted, ProviderHealthUpdated, ModelsListed, ModelOptionsLoaded, ModelOptionsSaved}`.
- Produces:
  - `crates/ui-egui/src/state.rs`:
    - `pub enum ProviderSecretMode { None, Keyring, EnvVar, SessionOnly }`
    - `pub enum ProviderPreset { Custom, OpenAi, OpenRouter, Groq, OllamaLocal }` (pure field prefill helper)
    - `PendingConfirmation::DeleteProvider { provider_id: ProviderId, display_name: String }`
    - Extended `ProviderUiState` with editor drafts (`draft_display_name`, `draft_enabled`, `draft_allow_insecure_http`, `draft_timeout_secs`, `draft_secret_mode`, `draft_secret_input`, `draft_env_var`, `draft_custom_headers: Vec<(String, String)>`, `draft_custom_models`, `has_session_secret: bool`) and `new_provider_draft: Option<ProviderUiState>`
    - `UiViewState::begin_add_provider(preset: ProviderPreset)`, `save_active_provider_with_secret() -> Option<AppCommand>` (clears `draft_secret_input` immediately on dispatch!), `request_delete_provider(...)`, `models_selected_provider_id: Option<ProviderId>`
    - `ModelOptionsDrawerState` preserving `loaded_sampling_params: SamplingParams` + `top_k_draft`, `min_p_draft`, `repeat_penalty_draft` (shown only when effective `supports_extended_samplers == Supported`) and wired capability override toggles (`supports_assistant_prefill`, `supports_extended_samplers` — omitting decorative `supports_reasoning`)
  - `crates/ui-egui/src/providers_view.rs`:
    - `pub fn render_providers_view(ui: &mut Ui, state: &mut UiViewState, info: &UiLaunchInfo, tokens: &ThemeTokens, on_command: &mut dyn FnMut(AppCommand))`

- [ ] **Step 1: Write failing UI tests in `crates/ui-egui/tests/m5_providers_ui.rs`**

Write headless `egui` + AccessKit tests covering:
1. `providers_view_add_preset_insecure_http_guard_sensitive_header_and_secret_buffer_clearing`:
   - Clicking `+ Add Provider` opens the draft OpenAI-compatible form; applying a preset (`OpenAI`) populates `https://api.openai.com`, `/v1`, and `OPENAI_API_KEY` env hint.
   - Entering `http://remote.example.com:8000` shows the non-loopback HTTP warning text and explicit `"Allow sending credentials over unencrypted HTTP for this endpoint"` checkbox; saving with `allow_insecure_http == true` renders the `"Insecure HTTP"` badge on the provider pill.
   - Entering a sensitive custom header (`X-Api-Key`) shows an inline validation error and does NOT emit `AppCommand::SaveProvider`.
   - Entering a Session-only or OS Keyring API key and clicking `Save & Test` emits `AppCommand::SaveProvider { config, secret_update }` and immediately clears `draft_secret_input` in `UiViewState`.
   - Clicking `Delete Provider` on a saved OpenAI-compatible provider opens `PendingConfirmation::DeleteProvider` modal (never deletes immediately); confirming emits `AppCommand::DeleteProvider`; `Lemonade (Local)` does NOT show a `Delete Provider` button.
2. `models_view_remote_options_drawer_preserves_sampling_and_wires_extended_samplers`:
   - With both Lemonade and an enabled OpenAI-compatible provider, `Models` view displays the provider switcher strip.
   - Selecting the OpenAI-compatible provider hides Lemonade-only `Installed`/`Loaded` tabs and `Pull`/`Load`/`Unload`/`Delete` actions, while showing `Refresh Models` and per-model `Options`.
   - Opening `Options` on a remote model whose `ModelUserSettings` already has `frequency_penalty: Some(0.3)`, `presence_penalty: Some(0.2)`, `stop: vec!["END".into()]` hides Lemonade `llama.cpp` fields, does NOT render a decorative `Reasoning` capability selector, reveals `Top-K`/`Min-P`/`Repeat Penalty` inputs when `Extended Samplers` is set to `Supported`, and saving emits `AppCommand::SaveModelOptions { server_options: None, user_settings }` with `frequency_penalty: Some(0.3)`, `presence_penalty: Some(0.2)`, `stop: vec!["END"]`, updated `context_length_override`, `top_k`, and `capability_overrides` all preserved!
3. `chat_picker_lists_multi_provider_models_and_320x240_settles_with_zero_idle_repaints`:
   - Chat/Home model picker lists both Lemonade and enabled OpenAI-compatible models with `[Provider Name]` labels and no `[Loaded]` badge on remote models; picking a remote model sets `selected_model` lazily without emitting `LoadModel`.
   - Rendering `Providers` (with multiple providers + insecure warning), `Models` (remote selected + Options drawer open), and `Home` at `320×240` @ `1.40×` font scale settles with zero idle repaints (`!ctx.has_requested_repaint()`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-ui --test m5_providers_ui --offline`
Expected: FAIL to compile (`ProviderSecretMode`, `ProviderPreset`, `providers_view` undefined).

- [ ] **Step 3: Implement UI state & views following `egui`, `egui-ui-design`, and `egui-review` skills**

- Update `crates/ui-egui/src/state.rs`: add types, draft validation (including `is_sensitive_custom_header`), immediate clearing of `draft_secret_input` after emitting `SaveProvider`, `ProviderDeleted` cleanup, `models_selected_provider_id`, and `ModelOptionsDrawerState` base `SamplingParams` preservation + extended sampler drafts.
- Create `crates/ui-egui/src/providers_view.rs`: implement Approach 1 multi-provider UI with stable `.id_salt(...)` / `ui.push_id(...)`, WCAG 2.2 AA tokens, focus rings on accent/action buttons, password-masked secret input (`TextEdit::password(true)`), non-loopback HTTP warning + checkbox + `Insecure HTTP` badge, non-secret custom headers editor, manual models input, and Lemonade vs remote lower section.
- Update `crates/ui-egui/src/models_view.rs`: provider switcher, remote-aware action visibility, remote-mode Options Drawer (hiding `llama.cpp` controls when `provider.kind != ProviderKind::Lemonade`, showing `Context Length Override`, wired `Assistant Prefill` & `Extended Samplers` selectors, and conditional `Top-K`/`Min-P`/`Repeat Penalty` inputs).
- Update `crates/ui-egui/src/chat_view.rs`, `crates/ui-egui/src/sidebar.rs`, `crates/ui-egui/src/app.rs`, and `crates/ui-egui/src/lib.rs`: multi-provider grouped model picker, sidebar `+N remote` status suffix, `DeleteProvider` confirmation modal, and rollback on `SaveProvider` send error.

- [ ] **Step 4: Run all UI tests and clippy**

Run: `cargo clippy --workspace --all-targets --offline -- -D warnings && cargo test -p kestrel-ui --offline`
Expected: PASS (0 warnings, all existing `chat_ui`, `m4_models_hardware_ui`, `markdown_cache`, `shell_behavior`, and new `m5_providers_ui` tests green).

- [ ] **Step 5: Commit Task 4**

```bash
git add crates/ui-egui/src/state.rs crates/ui-egui/src/providers_view.rs crates/ui-egui/src/models_view.rs crates/ui-egui/src/chat_view.rs crates/ui-egui/src/sidebar.rs crates/ui-egui/src/app.rs crates/ui-egui/src/lib.rs crates/ui-egui/tests/m5_providers_ui.rs
git commit -m "feat(ui): add M5 multi-provider management, zero-disk secret UX, and remote model options"
```

---

### Task 5: Desktop Wiring, E2E Zero-Secret Verification, Docs Alignment, and Live Lemonade Regression

**Files:**
- Modify: `apps/desktop/src/main.rs`
- Create: `apps/desktop/tests/m5_end_to_end.rs`
- Modify: `AGENTS.md`

**Interfaces:**
- Consumes: `kestrel_providers::OpenAiCompatibleProvider`, `AppCore`, `SqliteStore`, `StrictSecretStore`, `TomlSettingsStore`, `AppCommand::{SaveProvider, DeleteProvider, ProbeProvider, RefreshModels, SaveModelOptions, SendMessage}`, `ProviderSecretUpdate`.
- Produces:
  - `DesktopProviderFactory::build` supporting both `ProviderKind::Lemonade` and `ProviderKind::OpenAiCompatible`.
  - Startup probing in `apps/desktop/src/main.rs` probing all enabled persisted providers cleanly.
  - Full M5 E2E integration test verifying remote streaming, restart persistence, and raw-bytes zero-disk secret guarantees.

- [ ] **Step 1: Write failing E2E test in `apps/desktop/tests/m5_end_to_end.rs`**

Write `e2e_m5_openai_compatible_provider_streaming_security_and_zero_disk_secrets`:
- Starts a `wiremock::MockServer` mocking `GET /v1/models` and `POST /v1/chat/completions` (verifying `Authorization: Bearer <secret>` + custom non-secret header `X-Title: Kestrel`, verifying extended samplers omitted by default and sent once `supports_extended_samplers = Supported` is saved in `model_user_settings`, streaming `reasoning_content` + `content` + `usage` + `[DONE]`).
- Boots real `SqliteStore` + `StrictSecretStore` + `TomlSettingsStore` + `AppCore` (with seeded `lemonade-local` untouched!) wired with a factory supporting `LemonadeProvider` and `OpenAiCompatibleProvider`.
- Verifies non-loopback plain `http://remote.invalid` + `SetSessionOnly("sk-blocked")` without `allow_insecure_http` is rejected (`ErrorBanner` with insecure HTTP error) and NOT persisted.
- Creates a valid OpenAI-compatible provider against the `wiremock` loopback server using `ProviderSecretUpdate::SetSessionOnly("sk-e2e-never-on-disk-99999".into())`, `custom_models: vec!["manual-gpt".into()]`, `custom_headers: { "X-Title": "Kestrel" }`.
- Probes, refreshes models (asserting both server-listed and `manual-gpt` appear), updates `model_user_settings` (`context_length_override: Some(64000)`, `supports_extended_samplers: Some(Supported)`, `top_k: Some(40)`), and streams a chat completion end-to-end through `SendMessage` without touching Lemonade.
- Shuts down `AppCore`, **reads raw bytes of `kestrel.db` (and `-wal` if present) and `settings.toml`**, and asserts `"sk-e2e-never-on-disk-99999"` appears **zero times** on disk.
- Reopens `SqliteStore` and confirms the OpenAI-compatible provider config, `model_user_settings`, and streamed conversation persisted cleanly across restart, while `api_key_ref` is `None` (session-only key cleared on restart).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p kestrel-desktop --test m5_end_to_end --offline`
Expected: FAIL (until `DesktopProviderFactory` and desktop wiring are complete, or compile/runtime failure).

- [ ] **Step 3: Wire `OpenAiCompatibleProvider` in `apps/desktop/src/main.rs` and align `AGENTS.md`**

- In `apps/desktop/src/main.rs`:
  - Import `OpenAiCompatibleProvider` from `kestrel_providers`.
  - Update `DesktopProviderFactory::build` to construct `OpenAiCompatibleProvider::new(config.clone(), secret)?` for `ProviderKind::OpenAiCompatible`.
  - On startup, enqueue `AppCommand::ProbeProvider` and `AppCommand::RefreshModels { filter: ModelListFilter::InstalledOnly }` for every enabled persisted provider (keeping Lemonade's `AllCatalog` refresh intact).
- In `AGENTS.md`:
  - Update Active Milestone M5 description so it matches `docs/implementation/roadmap.md` (Remote OpenAI-Compatible Providers, zero-disk OS keyring/`env:VAR`/session secrets, HTTPS enforcement with explicit insecure-HTTP warning, multi-provider & per-model overrides UI; Assistants remain in M7).

- [ ] **Step 4: Run full workspace verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace --offline
```
Expected: ALL PASS with 0 warnings and 0 failures (only the 2 `#[ignore]` live `LEMONADE_TEST_URL` tests skipped in offline sandbox).

- [ ] **Step 5: Commit Task 5**

```bash
git add apps/desktop/src/main.rs apps/desktop/tests/m5_end_to_end.rs AGENTS.md
git commit -m "feat(desktop): wire OpenAiCompatibleProvider, add M5 E2E zero-secret test, and align docs"
```

- [ ] **Step 6: Host Live Verification (before M5 sign-off)**

Run on the development host with `lemond` running:
```bash
LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture
cargo run --release -p kestrel-desktop -- --measure-startup --measure-frames
```
Verify live Lemonade regression passes (2/2), and verify multi-provider UI (`+ Add Provider`, insecure-HTTP guard, zero-disk key modes, Models switcher, Chat grouped picker) on Wayland/Hyprland before merging to `main`.
