# ADR-0002: Lemonade as Primary External Local Backend

- **Status:** Accepted *(Revised post-M0 architectural review)*
- **Date:** 2026-11-29

## Context

Upstream Jan AI bundles and supervises `llama.cpp` (and `mlx` on macOS) binaries directly inside the desktop app, pulling binary packaging, GPU driver/backend builds, and process crash supervision into the client. Kestrel delegates local inference cleanly to Lemonade Server (`lemonade-sdk/lemonade`).

During M0 review, three refinements were identified:
1. Current Lemonade Server documentation lists native endpoints under `/v1/*` (`/v1/health`, `/v1/load`, `/v1/pull`, `/v1/system-info`, `/v1/system-stats`, `/v1/downloads`, `/v1/downloads/control`), whereas older/alternate references mention `/api/v1/*`.
2. Backend/recipe identifiers in `/v1/system-info` should not be hardcoded into a closed enum; unknown future backends must be preserved.
3. Lemonade supports configurable `max_loaded_models` (default 1) and `auto_evict`, so a hardcoded 1-model assumption in Kestrel would contradict multi-model server setups.

## Decision

Integrate Lemonade strictly as an **external local HTTP service** via `LemonadeProvider` (in `kestrel-providers`, implementing `kestrel-core` ports):
1. **Configurable URL & prefix:** Default base URL `http://127.0.0.1:13305` and default prefix **`/v1`** (current Lemonade docs reference), configurable per provider entry; `/api/v1` is used only if verified/configured for the installed server version in M2.
2. **Open backend & recipe identifiers:** Represent recipe and backend names as open string newtypes (`RecipeId(String)`, `BackendId(String)`) preserving server-returned tiers, states, and formats rather than a closed enum.
3. **Never silently spawn duplicate `lemonade-server` processes; guidance only for shutdown:** Probe `{prefix}/health` on startup and show copyable install/start/stop guidance (no `/internal/shutdown` RPC or second admin key).
4. **Configurable, server-aware `ModelLoadPolicy` + switch-failure recovery:** Default to `SingleActiveAutoUnload` (conservative for 16 GiB RAM / 8 GiB VRAM) while consulting live `/health` state and supporting `ServerManaged` (delegates to Lemonade's `max_loaded_models`/`auto_evict`) and `ManualOnly`. If unloading model A succeeds and loading model B fails, report the error explicitly and attempt/offer restoring model A.
5. **Per-model capability resolution:** Resolve `supports_assistant_prefill`, `supports_reasoning`, `supports_extended_samplers`, etc. at `Provider → Model → Capabilities` granularity rather than assuming every model on Lemonade behaves identically.
6. **Graceful absence:** Kestrel remains fully usable with remote OpenAI-compatible providers when Lemonade is absent or stopped.

## Consequences

- **Positive:**
  - Keeps Kestrel tiny, fast to compile, and free of native C++/CUDA/ROCm/Vulkan SDK dependencies.
  - Future Lemonade backends and multi-model server configs work without breaking or recompiling Kestrel.
  - Failed model switches cannot silently strand the user with zero loaded models.
- **Negative / Trade-offs:**
  - Users install and run `lemonade-server` separately for local inference (mitigated by clear in-app status and copyable guidance).
  - Exact live Lemonade payloads (`/v1/pull` SSE, `/v1/downloads*`, `/v1/system-info`) must be verified against a real server at the start of M2.
