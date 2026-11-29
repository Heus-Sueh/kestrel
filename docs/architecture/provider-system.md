# Provider System Architecture

**Date:** 2026-11-29 *(Revised post-M0 architectural review)*  
**Port Definitions:** `crates/core` (`kestrel-core::ports::provider`)  
**Concrete Adapters:** `crates/providers` (`kestrel-providers`)

---

## 1. Architectural Goals

1. **Inverted dependency boundary (Ports & Adapters):** All provider port traits, domain request/response structs, capability descriptors, and `ProviderError` live in **`kestrel-core`**. Concrete HTTP/SSE adapters (`LemonadeProvider`, `OpenAiCompatibleProvider`) live in **`kestrel-providers`** and implement those traits.
2. **Two-level capability model (`Provider → Model → Capabilities`):** Separate provider-wide capabilities (can this server load/unload models, pull models, report hardware?) from **per-model capabilities** (does *this specific model* support assistant prefill, reasoning tokens, extended samplers, vision, or tools?).
3. **Open server identifiers (no closed backend enums):** Preserve Lemonade's server-reported recipe names, backend IDs, tiers, and formats as open string newtypes (`RecipeId(String)`, `BackendId(String)`) so future Lemonade releases work without recompiling Kestrel.
4. **Resilient & secure networking:** Explicit timeouts, `CancellationToken` on every call, `rustls` TLS, URL validation, and explicit confirmation before sending credentials over plain HTTP to any non-loopback host.

---

## 2. Port Trait Hierarchy & Registry *(Defined in `kestrel-core`)*

### 2.1 Core Provider Port

```rust
pub trait AiProvider: Send + Sync {
    fn id(&self) -> &ProviderId;
    fn kind(&self) -> ProviderKind;
    fn display_name(&self) -> &str;
    fn provider_capabilities(&self) -> ProviderCapabilities;

    fn health_check(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>>;

    fn list_models(
        &self,
        filter: ModelListFilter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>>;

    fn chat_stream(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>>;

    // Optional provider-level capability downcasts (default: None)
    fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> { None }
    fn as_model_catalog(&self) -> Option<&dyn ModelCatalog> { None }
    fn as_model_options(&self) -> Option<&dyn ModelOptions> { None }
    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> { None }
}
```

### 2.2 Explicit Optional Capability Ports

| Port Trait | Implemented By | Operations |
|---|---|---|
| **`ModelLifecycle`** | `LemonadeProvider` | `load_model(model_id, LoadOptions, cancel)`, `unload_model(Option<ModelId>, cancel)` |
| **`ModelCatalog`** | `LemonadeProvider` | `pull_model(PullRequest, cancel) -> PullProgressStream`, `delete_model(model_id, confirm, cancel)`, optional `list_downloads` / `control_download` (verified against live Lemonade `/v1/downloads*` in M2/M4) |
| **`ModelOptions`** | `LemonadeProvider` | `save_model_options(model_id, ModelLoadOptions, cancel)` |
| **`HardwareTelemetry`** | `LemonadeProvider` | `system_info(cancel) -> SystemInfo`, `system_stats(cancel) -> SystemStats`, `last_inference_stats(cancel) -> Option<InferenceStats>` |

### 2.3 Two-Level Capability Resolution (`Provider → Model → Capabilities`)

```text
Provider (ProviderCapabilities)
  ├── supports_lifecycle: bool          (load / unload)
  ├── supports_catalog: bool            (pull / delete / downloads)
  ├── supports_per_model_options: bool  (recipe / backend / ctx_size)
  └── supports_hardware_telemetry: bool (system-info / system-stats)
        │
        └── ModelInfo (ModelCapabilities)
              ├── supports_assistant_prefill: CapabilitySupport  (Supported | Unsupported | Unknown)
              ├── supports_reasoning: CapabilitySupport
              ├── supports_extended_samplers: CapabilitySupport  (top_k, min_p, repeat_penalty)
              ├── supports_vision: CapabilitySupport             (M7)
              ├── supports_tools: CapabilitySupport              (M7)
              └── context_length: Option<u32>                    (server-reported or user override)
```

- **Conservative defaults:** Never assume every model on Lemonade or an OpenAI-compatible host supports assistant prefill (`Continue`), reasoning tokens, or non-standard samplers (`top_k`, `min_p`).
- **Resolution order:** Live server/model metadata (e.g., Lemonade model labels/recipe info) → user-configured override in `model_user_settings` → conservative default (`Unknown`/`Unsupported` for risky params like assistant prefill or `top_k` on strict remote endpoints).
- **UI gating:** **Continue stopped reply** is shown only when the active model resolves `supports_assistant_prefill == Supported` (never blindly enabled for all models on a provider).

### 2.4 Provider Registry (`kestrel-core`)

```rust
pub struct ProviderRegistry {
    providers: HashMap<ProviderId, Arc<dyn AiProvider>>,
    order: Vec<ProviderId>, // deterministic display order (Lemonade local first)
}
```

Allows runtime registration, replacement, enabling/disabling, and removal without restarting the application, and lets `kestrel-core` unit tests inject lightweight in-memory fake providers with zero HTTP overhead.

---

## 3. Typed Stream & Error Contracts *(Defined in `kestrel-core`)*

### 3.1 Streaming Events (`ChatEventStream`)

- `ChatStreamEvent::ReasoningDelta(String)` — Thinking/reasoning chunk (`delta.reasoning_content` or parsed `<think>...</think>`).
- `ChatStreamEvent::ContentDelta(String)` — Final assistant text chunk.
- `ChatStreamEvent::Usage(TokenUsage)` — Prompt/completion/total token counts and optional `tokens_per_second`.
- `ChatStreamEvent::Finished { finish_reason: FinishReason }` — Clean terminal frame (`Stop`, `Length`, `ToolCalls`, `Other(String)`).

### 3.2 Typed Error Taxonomy (`ProviderError`)

```rust
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("provider unreachable at {endpoint}: {message}")]
    Unreachable { endpoint: String, message: String },

    #[error("authentication failed (HTTP {status})")]
    Unauthorized { status: u16 },

    #[error("insecure endpoint blocked: {endpoint} requires HTTPS or explicit confirmation")]
    InsecureEndpointBlocked { endpoint: String },

    #[error("request timed out after {elapsed_ms} ms")]
    Timeout { elapsed_ms: u64 },

    #[error("model '{model}' not found")]
    ModelNotFound { model: String },

    #[error("context limit exceeded ({details})")]
    ContextLimitExceeded { details: String },

    #[error("out of memory while loading or running model ({details})")]
    OutOfMemory { details: String },

    #[error("rate limited (retry after {retry_after_secs:?}s)")]
    RateLimited { retry_after_secs: Option<u64> },

    #[error("operation cancelled")]
    Cancelled,

    #[error("unsupported capability: {capability}")]
    Unsupported { capability: &'static str },

    #[error("invalid provider response (HTTP {status:?}): {message}")]
    ProtocolError { status: Option<u16>, message: String },
}
```

---

## 4. Lemonade Provider Design (`LemonadeProvider`)

### 4.1 Endpoint Configuration & Prefix Policy
- **Default base URL:** `http://127.0.0.1:13305`
- **Default API prefix:** **`/v1`** (matches current Lemonade Server documentation reference: `/v1/health`, `/v1/load`, `/v1/pull`, `/v1/system-info`, `/v1/system-stats`, `/v1/models`, `/v1/chat/completions`).
- **Configurable prefix:** Base URL and API prefix are both configurable per provider entry; `/api/v1` is supported only if explicitly configured or verified as a compatibility route on the installed Lemonade version at the start of M2.
- **Optional headers:** `Authorization: Bearer <api_key>` when configured (resolved via OS keyring, `env:VAR_NAME`, or session-only memory).

### 4.2 Endpoint Mapping *(To Be Confirmed Against Live Server in M2)*

| Kestrel Operation | HTTP Call (Default Prefix `/v1`) | Notes |
|---|---|---|
| `health_check` | `GET {base}{prefix}/health` | Parses `status`, `version`, `all_models_loaded[]` (name, recipe, type, device, residency/slot pool), `max_loaded_models` / eviction hints if exposed. |
| `system_info` | `GET {base}{prefix}/system-info` | Parses host OS/CPU/RAM, storage, `devices[]`, and open map of `recipes -> backends` (preserving arbitrary backend IDs, tiers, states, and formats without a closed enum). |
| `system_stats` | `GET {base}{prefix}/system-stats` | Live GPU %, VRAM used/total; polled **only** when Hardware view is active. |
| `last_inference_stats` | `GET {base}{prefix}/stats` | Called optionally after chat completion finishes if SSE stream didn't include throughput stats. |
| `list_models(InstalledOnly)` | `GET {base}{prefix}/models` | Returns locally installed models + merges loaded status from `health`. |
| `list_models(AllCatalog)` | `GET {base}{prefix}/models?show_all=true` | Returns full Lemonade catalog (`checkpoint`, `recipe`, `size`, `downloaded`, `labels`). |
| `pull_model` | `POST {base}{prefix}/pull` (`stream: true`) | Streams SSE download progress; cancellation drops stream cleanly. |
| `downloads` *(evaluate live in M2/M4)* | `GET {base}{prefix}/downloads`, `POST {base}{prefix}/downloads/control` | Verify availability on target Lemonade version to support resumable/inspectable download queue management in M4. |
| `load_model` | `POST {base}{prefix}/load` | Sends `model_name` + optional `ctx_size`, `llamacpp_backend` (open string), `llamacpp_device`, `llamacpp_args`, `merge_args`, `save_options`. |
| `save_model_options` | `POST {base}{prefix}/models/{id}/options` | Persists per-model options without forcing immediate reload; if model is currently loaded, UI displays a **Reload to apply** action. |
| `unload_model` | `POST {base}{prefix}/unload` | Sends `{ "model_name": id }` or `{}` (unload all). |
| `delete_model` | `POST {base}{prefix}/delete` | Sends `{ "model_name": id }` (+ `confirm` if verified required on target Lemonade release). |
| `chat_stream` | `POST {base}{prefix}/chat/completions` | Shared OpenAI-compatible SSE client (`stream: true`). |

*Server shutdown policy:* Kestrel does **not** invoke `/internal/shutdown` or store a separate admin key; instead, the Providers view displays clear server startup and shutdown guidance (`lemonade-server serve` / stopping the local service).

### 4.3 Open Backend & Recipe Discovery (Zero Hardcoding)
1. On connection, `LemonadeProvider` fetches `GET {prefix}/system-info`.
2. It parses the `recipes` → `backends` structure into open typed structs (`RecipeId(String)`, `BackendId(String)`, `state: String`, `tier: Option<String>`, `devices: Vec<String>`, plus raw/extra metadata preserved).
3. Known backend names (e.g., `vulkan`, `rocm`, `cuda`, `cpu`, `metal`) may receive friendly display labels, while **any unknown backend identifier returned by a newer Lemonade version is preserved and displayed cleanly** without requiring a Kestrel update.
4. The Model Configuration UI exposes only backends/devices actually advertised by the connected server, plus `ctx_size` and optional `llamacpp_args`.

### 4.4 Server-Aware Local Model Lifecycle & Switch-Failure Recovery
- **Never silently spawn duplicate `lemonade-server` processes.** Probe `{prefix}/health` on startup (short connect timeout ~1.5 s) and show tailored install/start/stop guidance when unreachable.
- **Lazy load on Send (not on picker browse):** Picking an unloaded Lemonade model in the chat picker sets the conversation target without immediately calling `POST {prefix}/load`; loading occurs on Send or explicit Load in Models view.
- **Configurable, server-aware `ModelLoadPolicy` (not a hardcoded universal 1-model assumption):**
  - **`SingleActiveAutoUnload` *(Default — conservative for 16 GiB RAM / 8 GiB VRAM)*:** Before loading a new model, `ModelService` queries live `/health` state (respecting server-reported loaded models, `max_loaded_models`, and slot/resource pools rather than assuming every model shares one universal slot). If another conversation is actively streaming locally on a conflicting slot, block with a clear actionable error; if idle, unload the previous conflicting model before loading the new one.
  - **`ServerManaged`:** Delegates eviction/multi-model residency directly to Lemonade (`max_loaded_models` / `auto_evict`) while still blocking conflicting mutations mid-stream and surfacing clear server errors.
  - **`ManualOnly`:** Never auto-unloads; requires explicit user Load/Unload in Models view.
- **Explicit failed-switch recovery:** If `SingleActiveAutoUnload` unloads model A and `POST {prefix}/load` for model B fails (e.g., OOM or missing file), `ModelService` records the failure explicitly, does **not** pretend model B is active, and attempts best-effort restoration of model A (or presents a one-click **"Restore previous model (A)"** action if auto-restore is disabled/fails) so the user is never silently stranded with zero loaded models.

---

## 5. Generic OpenAI-Compatible Provider & Remote Security Policy

Reuses the shared `reqwest` (`rustls`) + `eventsource-stream` OpenAI chat completions engine:
- **Config:** `id`, `display_name`, `base_url`, optional `api_prefix` (default `/v1`), optional `api_key_ref` (`keyring:<id>` | `env:<VAR>` | session-only), optional custom headers, timeout settings, per-model overrides (`model_user_settings`), and manual model IDs.
- **Remote endpoint security:**
  - Validate URL syntax and scheme (`http`/`https` only; reject embedded credentials in URLs).
  - Enforce **HTTPS (`rustls` TLS)** by default for all non-loopback hosts.
  - Loopback hosts (`127.0.0.1`, `localhost`, `::1`) allow plain HTTP seamlessly (e.g., Lemonade, Ollama, local vLLM).
  - Attempting to send an API key / `Authorization` header over plain HTTP to any non-loopback host returns `ProviderError::InsecureEndpointBlocked` unless the user explicitly checks and confirms **"Allow sending credentials over unencrypted HTTP for this endpoint"** (persisted per provider with a visible warning badge).
- **Capabilities:** `ProviderCapabilities` reports inference/listing only (`as_model_lifecycle() == None`, etc.). Per-model `ModelCapabilities` defaults conservatively (`supports_assistant_prefill = Unsupported`, `supports_extended_samplers = Unsupported`) unless explicitly configured for a known-compatible endpoint.

---

## 6. Timeouts, Cancellation & Testing Strategy

- **Timeouts:**
  - Health / system-info / system-stats: connect `2 s`, total `5 s`.
  - Model load (`POST {prefix}/load`): connect `3 s`, total `300 s` (cancellable).
  - Model pull (`POST {prefix}/pull`): connect `5 s`, idle chunk timeout `60 s` (no total cap; cancellable).
  - Chat completion SSE: connect `5 s`, first-token / inter-chunk idle timeout configurable (default `120 s`).
- **Cancellation:** Every async port method accepts a `CancellationToken`. Cancelling aborts the HTTP stream immediately and releases the connection.
- **Contract & Live Tests:**
  - Deterministic `wiremock` suite covering fragmented SSE frames, `[DONE]`, reasoning deltas, HTTP 401/404/429/500, insecure non-loopback HTTP blocking, timeouts, cancellation, and Lemonade management JSON payloads.
  - Gated live integration tests (`LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -- --ignored`) verifying real model load, streamed response, stats, and unload against a real Lemonade server.
