# M5 Design: Remote OpenAI-Compatible Providers & Zero-Disk Security

**Date:** 2026-12-05
**Milestone:** M5 — Additional Providers (OpenAI-Compatible & Remote Security)
**Reference Docs:** `docs/implementation/roadmap.md`, `docs/architecture/provider-system.md`, `docs/decisions/ADR-0003-persistence-sqlite-toml-keyring.md`, `AGENTS.md`

---

## 1. Intent & Why

Kestrel's M1–M4 milestones delivered a fast, native local-first desktop AI client built around Lemonade Server (`lemond`). In daily use, users also need to connect to remote or alternate OpenAI-compatible APIs (OpenAI, OpenRouter, Groq, Together, Ollama `/v1`, local/LAN vLLM or `llama.cpp` servers) from the same native shell—without regressing local Lemonade workflows, leaking API keys to disk or logs, or sending credentials over unencrypted HTTP by accident.

This milestone implements full multi-provider support for OpenAI-compatible endpoints while enforcing strict zero-disk secret hygiene and transport safety end-to-end across `kestrel-providers`, `kestrel-core`, `kestrel-storage`, `kestrel-ui`, and `kestrel-desktop`.

---

## 2. Scope: Goals, Non-Goals, and Anti-Goals

### Goals
1. **`OpenAiCompatibleProvider` adapter** in `crates/providers` reusing the shared `rustls` HTTP + SSE streaming engine (`ProviderHttpClient`, `parse_openai_sse_stream`) and a shared OpenAI chat completions helper (`openai_chat.rs`) also used by `LemonadeProvider`.
2. **Remote endpoint security:** URL normalization/validation, HTTPS (`rustls`) by default for non-loopback hosts, seamless plain HTTP on loopback (`127.0.0.1`, `localhost`, `::1`), and blocking credential transmission over non-loopback plain HTTP (`ProviderError::InsecureEndpointBlocked`) unless explicitly opted in per provider with a visible **"Insecure HTTP"** warning badge.
3. **Atomic multi-provider CRUD & zero-disk secret lifecycle** in `kestrel-core`: create, edit, enable/disable, and delete OpenAI-compatible providers; resolve and manage credentials strictly via OS keyring (`keyring:<id>`), explicit environment variable (`env:VAR_NAME`), or session-only in-memory storage.
4. **Per-model overrides for remote models:** allow configuring `context_length_override`, default sampling params (including optional `top_k`, `min_p`, `repeat_penalty` when `supports_extended_samplers == Supported`), and tri-state `ModelCapabilityOverrides` for actively wired runtime capabilities (`supports_assistant_prefill`, `supports_extended_samplers`) in existing SQLite `model_user_settings`, with conservative defaults (`Unsupported`/`Unknown`) for OpenAI-compatible models.
5. **Multi-provider native UI** in `crates/ui-egui`:
   - `Providers` view with top selector strip, `+ Add Provider` (with optional presets), active provider editor (endpoint, insecure-HTTP guard, zero-disk API key UX, custom headers, manual model IDs), `Save & Test`, `Refresh Models`, and confirmed `Delete Provider`.
   - `Models` view with provider switcher (when multiple enabled providers exist) and per-model options drawer supporting both Lemonade server options and remote `model_user_settings`.
   - Chat/Home model picker listing models across all enabled providers clearly grouped/labeled by provider without showing fake Load/Unload controls for non-lifecycle providers.
6. **Doc alignment:** align `AGENTS.md` active milestone M5 description with `docs/implementation/roadmap.md` (explicitly keeping Assistants in M7).

### Non-Goals
- **Assistants / system-prompt template profiles:** deferred to **M7** per `docs/implementation/roadmap.md` (SQLite `assistants` table remains untouched).
- **Non-OpenAI proprietary wire protocols** (e.g., native Anthropic Messages API or Gemini REST protocol): out of scope for M5.
- **Provider-level model downloads/pull/hardware telemetry** for generic OpenAI-compatible endpoints (`as_model_lifecycle()`, `as_model_catalog()`, `as_model_options()`, and `as_hardware_telemetry()` all return `None`).
- **Virtualization of 1,000+ models/messages or CJK/emoji font fallback:** deferred to **M6**.

### Anti-Goals (Must Never Happen)
- Plaintext API keys written to `kestrel.db`, `settings.toml`, or any file on disk, or leaked into `tracing` logs or `Debug` output.
- Silent fallback to plaintext disk storage when an OS keyring daemon (e.g., Linux Secret Service) is unavailable.
- Silently building an unauthenticated provider when a configured `keyring:<id>` secret fails to resolve at startup.
- Silently sending credentials over plain `http://` to a non-loopback host without explicit user opt-in.
- Regressing Lemonade local inference, model management, hardware telemetry, or zero-idle-repaint behavior.

---

## 3. Architectural Constraints

- **Inverted Ports & Adapters DAG:** `kestrel-core` has zero dependency on `reqwest`, `rusqlite`, `keyring`, or `egui`. `kestrel-ui` has zero HTTP, SQLite, filesystem, or keyring I/O.
- **Workspace safety:** `unsafe_code = "forbid"` workspace-wide; `rustls` only (no OpenSSL); zero new dependencies unless strictly justified in `docs/architecture/overview.md` (none are anticipated for M5—all required crates `reqwest`, `eventsource-stream`, `url`, `keyring`, `rusqlite`, `wiremock` are already in `Cargo.toml`).
- **No SQLite schema bump required:** SQLite v1 `providers` and `model_user_settings` tables already store `kind`, `api_key_ref`, `allow_insecure_http`, `custom_headers`, `custom_models`, `request_timeout_secs`, `sampling_params_json`, `capability_overrides_json`, and `context_length_override`.
- **UI/Accessibility standards:** Follow installed `egui` / `egui-ui-design` / `egui-review` skills—event-driven repaints only (zero idle repaints), stable widget IDs (`.id_salt(...)` / `push_id`), WCAG 2.2 AA contrast, focus rings (`>= 3:1`), AccessKit labels, and clean layout down to `320×240`.

---

## 4. Approaches Considered & Decisions

### Decision 1: HTTP/SSE Reuse & Secret Command Architecture
- **Approach A (Chosen):** Extract a shared internal `crates/providers/src/openai_chat.rs` helper used by both `LemonadeProvider` and `OpenAiCompatibleProvider`, and introduce an atomic `AppCommand::SaveProvider { config: ProviderConfig, secret_update: ProviderSecretUpdate }` + `AppCommand::DeleteProvider { provider_id: ProviderId }`.
  - *Why:* Eliminates chat DTO duplication between Lemonade and OpenAI-compatible providers and guarantees secret writes (`keyring`/`env`/`session`/`clear`), transport validation, SQLite persistence, registry update, and connectivity probe happen atomically with zero race window.
- **Approach B (Rejected):** Keep `UpdateProviderConfig` separate from a new `SetProviderSecret` command.
  - *Trade-off rejected:* Creates an ordering race where `Save & Test` could rebuild/probe the provider before the new API key is stored in the keyring or session store.

### Decision 2: Multi-Provider `Providers` View Layout
- **Approach 1 (Chosen):** Top horizontal-wrapped provider selector strip (showing each provider with status dot, disabled/insecure badges) + `+ Add Provider` button (with optional quick-fill presets), above a single centered (`~720px`) editor card for the selected provider.
  - *Why:* Preserves the clean Claude/ChatGPT desktop visual cadence established in M3/M4, stays usable at `320×240`, keeps keyboard/AccessKit traversal linear, and isolates validation/error state to the active provider.
- **Approach 2 (Rejected):** Vertically stacked collapsible accordion cards for every provider on one scrolling page.
  - *Trade-off rejected:* Cluttered with 3+ providers, harder keyboard/focus navigation, and prone to cross-provider validation confusion.

---

## 5. Detailed Design

### 5.1 `crates/providers` — Shared OpenAI Chat Helper & `OpenAiCompatibleProvider`

#### Shared `crates/providers/src/openai_chat.rs`
Extract from `lemonade.rs` into `pub(crate) mod openai_chat`:
- `ChatCompletionRequestDto`, `ChatMessageDto`, `StreamOptionsDto`, `build_chat_request_dto(&ChatRequest)`.
  - Standard fields: `model`, `messages`, `stream: true`, `stream_options: { include_usage: true }`, optional `temperature`, `top_p`, `max_tokens`, `frequency_penalty`, `presence_penalty`, `stop`.
  - Extended fields (`top_k`, `min_p`, `repeat_penalty`): `skip_serializing_if = "Option::is_none"`. When `kestrel-core::chat_service::resolve_sampling_params` strips them because `supports_extended_samplers != Supported`, they are completely omitted from the JSON payload.
- OpenAI `/models` response DTO (`OpenAiModelsListDto` with `data: Vec<OpenAiModelEntryDto>` tolerating extra/unknown fields, optional `owned_by`, optional `context_length` / `max_context_length` / `max_model_len` if advertised by gateways like OpenRouter/vLLM).

#### `crates/providers/src/openai_compatible.rs`
- `pub struct OpenAiCompatibleProvider { config: ProviderConfig, http: ProviderHttpClient }`
- **Constructor `OpenAiCompatibleProvider::new(config: ProviderConfig, api_key: Option<String>) -> Result<Self, ProviderError>`:**
  - Validates `config.kind == ProviderKind::OpenAiCompatible` (returns `ProviderError::ProtocolError` if mismatched).
  - Runs `validate_endpoint(&config.base_url, &config.api_prefix)?`.
  - Builds `ProviderHttpClient::new(endpoint, api_key, config.allow_insecure_http, config.custom_headers.clone(), connect_timeout)?`.
    - Enforces `ensure_credential_transport_safe` whenever `api_key.is_some()` **or** `config.api_key_ref.is_some()` **or** `has_sensitive_custom_header` (so configuring non-loopback plain `http://` with `env:VAR` or `keyring:<id>` is blocked immediately with `ProviderError::InsecureEndpointBlocked` even if the secret is currently unset, unless `allow_insecure_http == true`).
  - **Custom `Debug` impl:** never prints `api_key` or header values (delegates to `ProviderHttpClient`'s redacted `Debug`). `ProviderConfig` in `kestrel-core` also implements a redacted `Debug` for `custom_headers` values as defense-in-depth.
- **`AiProvider` implementation:**
  - `id()`, `kind() == ProviderKind::OpenAiCompatible`, `display_name()`.
  - `provider_capabilities()` -> all `false` (`supports_lifecycle: false`, `supports_catalog: false`, `supports_per_model_options: false`, `supports_hardware_telemetry: false`). All optional downcasts return `None`.
  - `health_check(cancel)`:
    - Issues `GET {base}{prefix}/models` with short probe timeout (`connect: 5s`, `request: 10s` or `config.request_timeout_secs` clamped).
    - `200 OK` (valid JSON) -> `Ok(ProviderStatus { reachable: true, version: None, loaded_models: Vec::new() })`.
    - `401` / `403` -> `Err(ProviderError::Unauthorized { status })`.
    - `429` -> `Err(ProviderError::RateLimited { retry_after_secs })`.
    - `404` / `405` -> if `config.custom_models` is non-empty, returns `Ok(ProviderStatus { reachable: true, version: Some("models endpoint unsupported; using manual models".into()), loaded_models: Vec::new() })` (so custom gateways without `/models` still show reachable when manually configured); otherwise returns the mapped `ProviderError`.
    - Network/TLS/timeout errors -> `ProviderError::Unreachable` / `ProviderError::Timeout`.
  - `list_models(_filter, cancel)`:
    - Calls `GET {base}{prefix}/models`.
    - Maps each returned entry into `ModelInfo` with conservative defaults:
      - `downloaded: true`, `loaded: false`
      - `capabilities`: `supports_assistant_prefill: CapabilitySupport::Unsupported`, `supports_reasoning: CapabilitySupport::Unknown`, `supports_extended_samplers: CapabilitySupport::Unsupported`, `supports_vision: CapabilitySupport::Unknown`, `supports_tools: CapabilitySupport::Unknown`, `context_length: entry.context_length` (only if explicitly reported by server, never fabricated).
    - Merges `config.custom_models` (trimmed, deduplicated by model ID; server metadata takes precedence if both list the same ID, manual entries fill in anything missing).
    - If `GET /models` returns `404` or `405` and `config.custom_models` is non-empty, returns the deduplicated `custom_models` entries cleanly instead of failing.
    - Sorts deterministically (preserving manual models first or alphabetical by ID—builder may pick alphabetical with manual-only clearly included).
  - `chat_stream(request, cancel)`:
    - Calls `POST {base}{prefix}/chat/completions` via `self.http.post_sse_stream(...)` using `openai_chat::build_chat_request_dto(&request)` and stream idle timeout (`config.request_timeout_secs` or default `120s`).
    - Reuses `parse_openai_sse_stream` (handles fragmented UTF-8, `delta.reasoning_content`, `<think>...</think>`, `[DONE]`, mid-stream JSON error frames, `429`/`401`/`400` context limit mapping, cancellation).
- Export `OpenAiCompatibleProvider` from `crates/providers/src/lib.rs` and wire `ProviderKind::OpenAiCompatible` in `DesktopProviderFactory` (`apps/desktop/src/main.rs`).

---

### 5.2 `crates/core` — Secret Updates, Multi-Provider CRUD & Runtime Hydration

#### Domain & Command Contracts
- **`ProviderSecretUpdate`** (in `crates/core/src/events.rs`, `Clone`, `PartialEq`, **custom redacted `Debug`** that NEVER prints secret values):
  ```rust
  pub enum ProviderSecretUpdate {
      Unchanged,
      StoreKeyring { key: String, secret: String },
      SetEnvVar(String),
      SetSessionOnly(String),
      Clear,
  }
  ```
- **Commands (`AppCommand`):**
  - `SaveProvider { config: ProviderConfig, secret_update: ProviderSecretUpdate }` — unified create/update command.
    - Keep `UpdateProviderConfig(ProviderConfig)` as a thin compatibility path delegating to `SaveProvider { config, secret_update: ProviderSecretUpdate::Unchanged }` so existing M2/M3/M4 tests stay green with minimal churn (or migrate internal callers cleanly).
  - `DeleteProvider { provider_id: ProviderId }`.
- **Events (`ControlEvent`):**
  - `ProviderDeleted { provider_id: ProviderId }`.
  - Existing `ProviderConfigSaved(ProviderConfig)` continues to notify the UI on both create and update.

#### Runtime Semantics (`crates/core/src/runtime.rs`)
1. **`handle_save_provider(ctx, mut config, secret_update, tasks)`:**
   - **Validation first (before mutating secrets or SQLite):**
     - Require non-empty `display_name` and `base_url`; assign a fresh `ProviderId::new_ulid()` if creating with empty ID (or require non-empty `id` generated by caller).
     - Trim `custom_models` (drop empty strings, deduplicate preserving order), trim `custom_headers` keys (reject empty header keys).
     - **Zero-disk sensitive header guard (Design Call):** Reject sensitive credential header names (`Authorization`, `Proxy-Authorization`, `X-Api-Key`, `Api-Key`, `Cookie`, `Set-Cookie`, case-insensitive, plus any header name containing `token`/`secret`/`key` auth patterns matching `kestrel-providers::http::is_sensitive_header`) inside `custom_headers` at validation/save time with an actionable error directing the user to the zero-disk API Key field. `custom_headers` in SQLite `config_json` is strictly for non-secret metadata headers (e.g., `HTTP-Referer`, `X-Title`, `OpenAI-Organization`).
     - Check active streams: if disabling a provider (`enabled == false`) that currently has an active chat stream, reject cleanly with an actionable `ErrorBanner` ("Stop active generation on this provider before disabling it").
     - Determine the *prospective* `api_key_ref` and *prospective* resolved secret state (without mutating keyring yet!) and run transport/config validation **before** persisting anything:
       - `Unchanged` -> resolve existing `config.api_key_ref` (if any).
       - `StoreKeyring { key, secret }` -> validate `SecretRef::parse(&format!("keyring:{key}"))`, require non-empty trimmed `secret`; prospective `api_key_ref = Some(SecretRef::Keyring(key))`, prospective secret = `Some(secret)`.
       - `SetEnvVar(var)` -> validate `SecretRef::parse(&format!("env:{var}"))`, prospective `api_key_ref = Some(SecretRef::EnvVar(var))`, resolve from `secrets.resolve(...)`.
       - `SetSessionOnly(secret)` -> require non-empty trimmed `secret`, prospective `api_key_ref = Some(SecretRef::SessionOnly)`, prospective secret = `Some(secret)`.
       - `Clear` -> prospective `api_key_ref = None`, prospective secret = `None`.
     - **Handling missing secrets (`Ok(None)`) & non-loopback HTTP check (Design Call):**
       - When `config.enabled`:
         - If `config.api_key_ref` is `Some(SecretRef::Keyring(k))` and `Unchanged` resolved to `Ok(None)` or `Err(err)`: emit actionable `ErrorBanner` and abort save (never silently downgrade to unauthenticated).
         - Always run `ctx.deps.provider_factory.build(&config, prospective_secret)` to enforce endpoint URL validation and `InsecureEndpointBlocked` (note: `OpenAiCompatibleProvider::new` / `LemonadeProvider::new` treat `config.api_key_ref.is_some()` as `has_credentials = true` so non-loopback plain `http://` with `env:VAR` is blocked immediately even when `VAR` is currently unset!).
         - If `config.api_key_ref` is `Some(SecretRef::EnvVar(var))` and `resolve` returned `Ok(None)` (env var not currently exported) **after** URL & transport security checks passed: persist the valid `ProviderConfig` to SQLite, leave the provider **unregistered** in `ProviderRegistry` (never send unauthenticated requests), emit `ProviderConfigSaved`, and immediately emit `ProviderHealthUpdated { provider_id, status: Err("Environment variable '<var>' is not set…"), unreachable_hint: None }` so the user can configure `env:VAR` ahead of time cleanly.
         - If `provider_factory.build` fails (e.g., `InvalidEndpoint`, `InsecureEndpointBlocked`, invalid custom header), emit `ErrorBanner` and return **without** writing to keyring, session store, or SQLite!
   - **Commit secret update (only after validation & factory build pass):**
     - `StoreKeyring { key, secret }` -> `secrets.store_keyring(&key, &secret).await`. If `StorageError::KeyringUnavailable(msg)` occurs, emit a clear actionable `ErrorBanner` guiding the user to `env:VAR_NAME` or `Session Only (Memory)` and abort save (never silently write plaintext to disk!). Clear any stale session secret for `provider_id`.
     - `SetEnvVar(_)` -> clear any stale session secret (and if previously `Keyring(old_key)`, delete old keyring entry best-effort).
     - `SetSessionOnly(secret)` -> `secrets.set_session_secret(&config.id, secret).await` (and if previously `Keyring(old_key)`, delete old keyring entry best-effort).
     - `Clear` -> delete previous `Keyring(old_key)` best-effort and `secrets.clear_session_secret(&config.id).await`.
   - **Persist to SQLite & update `ProviderRegistry`:**
     - Set `created_at` (preserve existing if updating, else `unix_timestamp_secs()`) and `updated_at = unix_timestamp_secs()`.
     - `ctx.deps.providers.upsert_provider(config.clone()).await`.
     - Update `ctx.registry` (register built provider if `enabled`, else remove).
     - Emit `ControlEvent::ProviderConfigSaved(config.clone())`.
     - If `enabled` and built: spawn `run_probe_provider` AND (when probe succeeds, or alongside probe) refresh models if desired (actually: on `Save & Test`, running `run_probe_provider` + `RefreshModels(InstalledOnly)` when reachable populates the model picker immediately!).
2. **`handle_delete_provider(ctx, provider_id, tasks)`:**
   - Refuse deleting the default local Lemonade provider (`provider_id == "lemonade-local"`) with an actionable error ("The built-in local Lemonade provider cannot be deleted; disable it instead.")—or allow disabling it cleanly.
   - Refuse deleting if any conversation is actively streaming on `provider_id`.
   - Look up existing `ProviderConfig` to clean up any `SecretRef::Keyring(key)` (best-effort) + `clear_session_secret(&provider_id)`.
   - Remove from `ProviderRegistry`, delete from `ProviderRepository` (cascading `model_user_settings` and `model_metadata_cache`).
   - Emit `ControlEvent::ProviderDeleted { provider_id }`.
3. **Startup hydration (`hydrate_registry_from_configs`) hardening (Design Call):**
   - Track per-provider startup issues (`Vec<(ProviderId, String)>`).
   - If `cfg.enabled` and `cfg.api_key_ref` is `Some(SecretRef::Keyring(k))` and `resolve_provider_secret` returns `Err(err)` **or** `Ok(None)` (`NoEntry`): do **NOT** build an unauthenticated provider—skip registering it and emit `ControlEvent::ProviderHealthUpdated { provider_id, status: Err(actionable_message), unreachable_hint: None }` right after `InitialStateLoaded`.
   - If `cfg.enabled` and `cfg.api_key_ref` is `Some(SecretRef::EnvVar(var))` and `resolve_provider_secret` returns `Err(err)` **or** `Ok(None)` (unset/empty env var): do **NOT** build an unauthenticated provider—skip registering it and emit `ControlEvent::ProviderHealthUpdated { provider_id, status: Err(format!("Environment variable '{var}' is not set…")), unreachable_hint: None }` right after `InitialStateLoaded`.
   - If `cfg.enabled` and `provider_factory.build(...)` returns `Err(err)` (e.g. `InsecureEndpointBlocked` or invalid URL): emit `ControlEvent::ProviderHealthUpdated { provider_id, status: Err(err.to_string()), unreachable_hint: None }` right after `InitialStateLoaded` so the UI immediately shows why the provider is unavailable instead of silent failure.
   - On `LoadInitialState` in `apps/desktop/src/main.rs`: startup probing probes all enabled providers that hydrated cleanly (Lemonade + enabled OpenAI-compatible providers) so remote models are ready without manual clicks.
4. **Per-model overrides hydration:**
   - Verify `handle_refresh_models` already hydrates `ModelUserSettings` (`context_length_override` and `capability_overrides`) onto every `ModelInfo` returned by `OpenAiCompatibleProvider::list_models` (it already does for Lemonade via `resolve_model_capabilities`—confirm and test for `OpenAiCompatible` models!).
   - Verify `handle_load_model_options_cmd` and `handle_save_model_options_cmd` work cleanly when `server_options: None` (remote provider with `as_model_options() == None`), and emit `ModelOptionsSaved { reload_required: false, .. }` + refresh effective capabilities on the in-memory `ModelInfo` list!
5. **`unreachable_guidance(kind, endpoint)`:**
   - For `ProviderKind::Lemonade`: keep existing `lemond` guidance.
   - For `ProviderKind::OpenAiCompatible`: return clean remote guidance ("Unable to reach OpenAI-compatible endpoint at {endpoint}. Verify the Base URL, network connectivity, and TLS/firewall settings.") without mentioning `lemond`.

---

### 5.3 `crates/storage` — Secret Hygiene & Cross-Platform Keyring Verification

- `StrictSecretStore` already implements `keyring:<id>`, `env:<VAR>`, and `SessionOnly` with zero plaintext disk writes and redacted `Debug`.
- Add explicit integration/verification tests in `crates/storage/tests/storage_integration.rs` (and `apps/desktop/tests/m5_end_to_end.rs`):
  - Saving a provider with `SecretRef::Keyring`, `SecretRef::EnvVar`, and `SecretRef::SessionOnly` leaves **zero** API key substrings anywhere in `kestrel.db` (raw bytes scan!) or `settings.toml`.
  - `SecretRef::Keyring` failure when keyring daemon is unavailable (simulated via fake `SecretStore` in core tests + real `StrictSecretStore` error mapping test) never writes plaintext files and returns `StorageError::KeyringUnavailable`.
  - Deleting a provider cascades `model_user_settings` and leaves zero orphaned rows.

---

### 5.4 `crates/ui-egui` — Multi-Provider UI (Approach 1)

#### 1. `Providers` View (`crates/ui-egui/src/providers_view.rs` — extracted from `app.rs` for cleanliness)
- **Top bar:** Heading `"Providers"` + subtitle + **`+ Add Provider`** primary button.
- **Provider Selector Strip** (horizontal wrapped pills):
  - One selectable pill per configured provider (`Lemonade (Local)` first, then custom OpenAI-compatible providers in order).
  - Each pill shows: status dot (`Connected` / `Offline` / `Error` / `Disabled` / `Probing…`), provider display name, and small warning tag **`Insecure HTTP`** if `!is_loopback && base_url.starts_with("http://") && allow_insecure_http`.
  - When **`+ Add Provider`** is clicked, opens a draft "New OpenAI-Compatible Provider" form right in the editor card with quick-fill preset buttons (`Custom`, `OpenAI`, `OpenRouter`, `Groq`, `Ollama Local`) that only populate `display_name`, `base_url`, `api_prefix`, and suggested `env:VAR` hint (never making network calls or hardcoding provider-specific code paths).
- **Selected Provider Editor Card** (scoped by `ui.push_id(editor_key, ...)`):
  - **Header:** Display Name (editable for OpenAI-compatible; read-only or editable for Lemonade), status badge, and **`Enabled`** checkbox/toggle.
  - **Connection fields:** `Base URL`, `API Prefix` (default `/v1`), optional `Request Timeout (s)` (blank = default 120 s).
  - **Non-loopback plain HTTP security guard:**
    - UI helper parses `base_url` cleanly (pure string/URL check, no network I/O).
    - Whenever `base_url` is plain `http://` targeting a non-loopback host, show a high-contrast `status_warn` callout:
      *"This endpoint uses unencrypted HTTP on a non-loopback host. Credentials are blocked unless you explicitly confirm below."*
    - Show explicit checkbox: **"Allow sending credentials over unencrypted HTTP for this endpoint"** (`draft_allow_insecure_http`).
  - **API Key (Zero-Disk) section:**
    - Mode selector (`None` | `OS Keyring` | `Environment Variable` | `Session Only (Memory)`).
    - Shows current persisted status badge without ever echoing a stored secret back (e.g., `"Key stored in OS keyring (keyring:<id>)"`, `"Using env:OPENAI_API_KEY"`, `"Active in session memory (cleared on exit)"`, or `"No API key configured"`).
    - For `OS Keyring` / `Session Only`: password-masked `TextEdit::singleline(...).password(true)` (`hint_text("Enter new API key (never saved to disk)")`) + `Clear Key` button when a key is currently set.
    - For `Environment Variable`: single-line `TextEdit` for `VAR_NAME` (prefixed visually with `env:`).
    - When `StorageError::KeyringUnavailable` error occurs, display actionable inline guidance suggesting `Environment Variable (env:VAR_NAME)` or `Session Only (Memory)`.
  - **Custom Headers (OpenAI-compatible):** collapsible or compact list of non-secret `Header Name` / `Header Value` rows (e.g. `HTTP-Referer`, `X-Title`) with `+ Add Header` and `Remove`; rejects credential headers (`Authorization`, `X-Api-Key`, etc.) with inline validation pointing to the zero-disk API Key section above.
  - **Manual Model IDs (OpenAI-compatible):** `TextEdit` (comma or newline separated) with helper text *"Optional: add model IDs manually if this endpoint does not expose `/models`."*
  - **Action row:**
    - **`Save & Test`** (accent button) -> validates locally and emits `AppCommand::SaveProvider { config, secret_update }` (then clears the password draft buffer in UI memory immediately on submit so raw secrets don't linger in `UiViewState`!).
    - **`Refresh Models`** (when saved & enabled) -> emits `AppCommand::RefreshModels { provider_id, filter: ModelListFilter::InstalledOnly }` + `ProbeProvider`.
    - **`Cancel`** (when creating a new draft provider).
    - **`Delete Provider`** (destructive text button, only for non-Lemonade saved providers) -> opens existing `PendingConfirmation::DeleteProvider { provider_id, display_name }` modal before emitting `AppCommand::DeleteProvider`.
- **Provider-specific lower section:**
  - If selected provider is `Lemonade`: keeps existing offline `lemond` guidance card + `Installed Models` (with `Load`/`Unload`).
  - If selected provider is `OpenAiCompatible`: shows non-Lemonade connection error card (if unreachable/unauthorized) + `Available Models` summary list (with `Configure` button opening the per-model Options drawer in `Models` view or inline link to `Models`).

#### 2. `Models` View (`crates/ui-egui/src/models_view.rs`)
- Add a clean **Provider Switcher** pill strip at the top when more than 1 enabled provider exists (defaults to Lemonade if enabled, else first enabled provider).
- **For Lemonade (`supports_catalog == true`):** unchanged M4 experience (`All` / `Installed` / `Loaded`, Pull/Cancel/Delete, Load/Unload, full `llama.cpp` + `model_user_settings` Options Drawer).
- **For OpenAI-compatible (`supports_catalog == false`):**
  - Hide Lemonade-only `Installed`/`Loaded` filter tabs and `Pull`/`Load`/`Unload`/`Delete` buttons (no decorative UI!).
  - Show `Refresh Models` button, search box, list of discovered + manual models (with badges for manual models, server/overridden context length, and enabled capabilities).
  - Each model row has an **`Options`** button opening the existing `ModelOptionsDrawerState` in **remote mode** (hides Lemonade-only `Backend`/`Device`/`Extra llama.cpp args` section, and exposes `Context Length Override`, per-model `Temperature`/`Top-P`/`Max Tokens`, explicit tri-state selectors for actively wired runtime capabilities—**`Assistant Prefill (Continue)`** and **`Extended Samplers (top_k, min_p, repeat_penalty)`**—and optional `Top-K` / `Min-P` / `Repeat Penalty` inputs shown when `Extended Samplers` resolves to `Supported`).
  - **Preserving unedited `SamplingParams` (Design Call):** `ModelOptionsDrawerState` retains the loaded `SamplingParams` base so saving preserves fields not edited in the drawer (`frequency_penalty`, `presence_penalty`, `stop`, and extended samplers when hidden) instead of resetting them to `Default`. `supports_reasoning` is intentionally omitted from the UI until wired to a runtime behavior (per `AGENTS.md` Rule #9, no decorative UI).

#### 3. Chat / Home Model Picker & Sidebar (`chat_view.rs`, `sidebar.rs`)
- **Model Picker (`Home` & `Chat` header):**
  - Lists models from **all enabled providers** (Lemonade installed models + all enabled OpenAI-compatible providers' models).
  - Label format when >1 enabled provider exists: `[Provider Name] model_id` (plus `[Loaded]` for loaded Lemonade models); when only Lemonade is enabled, keeps existing concise `model_id` format.
  - Selecting a remote model binds `(provider_id, model_id)` lazily without trying to call `load_model`.
  - **Continue** action remains strictly gated on `effective_capabilities.supports_assistant_prefill == Supported` (off by default for OpenAI-compatible models unless user explicitly overrides it in `model_user_settings`).
  - **Context Gauge** shows server/overridden `context_length` accurately without fabricating a default window when unknown.
- **Sidebar footer pill:**
  - Shows primary Lemonade status plus a subtle `+N remote` count when remote providers are enabled (clicking opens `Providers`).

---

### 5.5 Testing & Verification Plan

1. **Provider Contract Tests (`crates/providers/tests/openai_compatible_contract.rs` using `wiremock`):**
   - `GET /v1/models` parsing + merging `custom_models` + graceful `404`/`405` fallback when `custom_models` is populated.
   - `POST /v1/chat/completions` streaming SSE (`ContentDelta`, `ReasoningDelta` via `reasoning_content` and `<think>`, `Usage`, `Finished`), cancellation mid-stream, and custom headers forwarding.
   - Sampler filtering verification: `top_k`, `min_p`, `repeat_penalty` omitted from JSON wire payload when `supports_extended_samplers != Supported` and included when `Supported`.
   - Error classification: `401`/`403` -> `Unauthorized`, `429` + `Retry-After` -> `RateLimited`, `400` context length -> `ContextLimitExceeded`, timeout -> `Timeout`.
   - Remote security: non-loopback `http://` with API key or sensitive custom header returns `InsecureEndpointBlocked` unless `allow_insecure_http == true`; loopback `http://127.0.0.1` and `https://` succeed.
   - `Debug` redaction: API key and custom header values never appear in `{:?}`.
2. **Core Headless Tests (`crates/core/tests/m5_providers_and_secrets.rs`):**
   - `SaveProvider` create/edit with `StoreKeyring`, `SetEnvVar`, `SetSessionOnly`, `Clear`, and `Unchanged`.
   - Keyring unavailable (`StorageError::KeyringUnavailable`) aborts save cleanly with actionable error and zero disk writes.
   - Startup hydration with failing keyring or `InsecureEndpointBlocked` surfaces `ProviderHealthUpdated(Err(...))` and never registers an unauthenticated provider.
   - `DeleteProvider` cleans up secrets, removes from registry, cascades `model_user_settings`, rejects deleting `lemonade-local`, and rejects deleting while actively streaming.
   - Per-model `model_user_settings` overrides (`context_length_override`, `supports_extended_samplers`, `supports_assistant_prefill`) apply end-to-end during `SendMessage` and `ContinueMessage` on an `OpenAiCompatible` provider.
3. **UI Tests (`crates/ui-egui/tests/m5_providers_ui.rs`):**
   - Multi-provider `Providers` view: `+ Add Provider` presets, non-loopback HTTP warning + checkbox + `Insecure HTTP` badge, zero-disk key mode switching & password buffer clearing after submit, custom headers, manual models, delete confirmation modal.
   - `Models` view provider switcher + remote `Options` drawer (no Lemonade-only fields; persists `context_length_override` & `ModelCapabilityOverrides`).
   - Chat model picker displays both Lemonade and remote models cleanly; `320×240` layout settles with zero idle repaints; WCAG AA contrast & AccessKit labels verified.
4. **Desktop E2E Test (`apps/desktop/tests/m5_end_to_end.rs`):**
   - Real `SqliteStore` + `StrictSecretStore` + `OpenAiCompatibleProvider` against `wiremock` (plus Lemonade seeded untouched): create OpenAI-compatible provider with `env:VAR` and `SessionOnly`, probe, refresh models, stream chat completion, verify SQLite persistence, and **scan raw bytes of `kestrel.db` and `settings.toml` to assert zero occurrences of the API key**.
5. **Workspace & Live Regression Gates:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - Live Lemonade regression check (`LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture`) and Wayland GUI verification.

---

## 6. Left to the Builder

- Exact file split between `app.rs` and `providers_view.rs` (keeping modules focused and cohesive).
- Exact preset list values (e.g., OpenAI `https://api.openai.com`, OpenRouter `https://openrouter.ai/api`, Groq `https://api.groq.com/openai`, Ollama Local `http://127.0.0.1:11434`, all with `/v1` prefix).
- Exact ordering of merged `list_models` entries (deterministic alphabetical or manual-first).
- Exact wording of helper captions and tooltips (provided they follow `egui-ui-design` clarity and AccessKit guidelines).
