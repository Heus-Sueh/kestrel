# Design Specification: Kestrel — Native Rust + egui Desktop AI Client

**Date:** 2026-11-29 *(Revised post-M0 architectural review)*  
**Working Name / Path:** `kestrel` (`/home/heus/Work/kestrel`) *(provisional; easy to rename before M1)*  
**Status:** M0 Specification Revised — Ready for Final M1 Sign-Off

---

## 1. Intent & Why

Users running local LLMs on desktop hardware (e.g., 16 GiB RAM Linux workstations with AMD RDNA3 / NVIDIA / Intel GPUs) pay a heavy tax with web-based AI frontends like Jan AI (Electron/Tauri + WebView + React): sluggish startup, 400–900 MiB of idle RAM consumed by a browser runtime, janky scrolling on long Markdown threads, and needless complexity from sprawling web extensions.

**Kestrel** recreates the essential, polished daily-driver UX of classic Jan AI as a **pure native Rust + `egui`/`eframe` desktop application** paired with **Lemonade Server** as its primary local inference engine and **OpenAI-compatible providers** for remote/custom endpoints.

Kestrel must first prove three core outcomes before expanding scope:
1. The native `egui` UI delivers a fluid experience in long Markdown conversations.
2. Lemonade integration genuinely works end-to-end (model lifecycle, streaming, cancellation, telemetry).
3. `kestrel-core` stays genuinely independent of the UI and infrastructure, testable headlessly without opening a window.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **Native responsiveness & low footprint:** Directional targets (`<350 ms` cold start, `<0.5%` idle CPU, `<80 MiB` idle RSS, `p99 <16 ms` streaming frames) validated via real hardware baselines and regression thresholds—measured, tested, and refined rather than treated as cross-machine dogma.
- **Classic Jan daily-driver UX:** Conversation sidebar & history, instant FTS5 search (`Ctrl+K`), incremental block-cached streaming Markdown + syntax-highlighted code blocks, collapsible reasoning/thinking blocks, message actions (copy/edit/regenerate/delete/capability-gated continue), per-conversation system prompts & sampling controls, model catalog/download/load/unload, hardware visibility, AccessKit accessibility, and keyboard-first navigation.
- **Lemonade-first local inference:** Configurable prefix defaulting to **`/v1`** (current Lemonade docs reference; `/api/v1` only if verified/configured), open backend/recipe discovery from `/v1/system-info` (no closed backend enum), server-aware configurable model lifecycle policy with switch-failure recovery, and `/v1/downloads*` evaluation.
- **Headless-first Ports & Adapters architecture:** `kestrel-core` owns domain models and port traits with zero HTTP/SQLite/`egui` dependencies; adapters depend inward on `kestrel-core`.
- **Data durability & strict secret hygiene:** Transactional SQLite (WAL + runtime-verified FTS5 + migrations) with explicit 2 s / 2 KiB streaming checkpoints; strict zero-disk secret resolution (`keyring` + `env:VAR_NAME` + session-only memory) and HTTPS-by-default remote provider security.

### Explicit Non-Goals (Out of Scope)
- Bundling/compiling `llama.cpp` or MLX binaries inside Kestrel (delegated to external Lemonade Server).
- Running an embedded OpenAI-compatible Local API Server inside Kestrel (redundant with Lemonade).
- Upstream Jan's heavy/experimental surfaces: *Cowork*, *Claude Code* launcher, *HTML/SVG Artifacts* WebView renderer, runtime *JavaScript/npm extensions*, *Projects / RAG Vector DB*, and analytics/telemetry.
- Reproducing Craft Anything's full reverse-engineering framework (`ToolSpec`, clean-room mode, WASM viewer, premature `xtask` parity harnesses). Craft Anything is used strictly as a methodological discipline (`STUDY → BUILD → CHECK → REFINE`).

### Anti-Goals (Failure Modes Even If Technically Working)
- Blocking the `egui` thread with HTTP, SQLite, keyring, or file I/O.
- Dropping mandatory control/lifecycle events when streaming bursts saturate a queue.
- Re-parsing full multi-kilobyte Markdown messages on every incoming token.
- Shipping decorative UI controls whose backing actions do not work.
- Claiming Lemonade integration complete using only mocked HTTP servers.
- Copying Jan's source code, logos, branding, or proprietary visual assets.

---

## 3. Toolchain, Safety & Platform Constraints

- **Toolchain separation:**
  - **MSRV:** `1.95.0` (governed by `egui`/`eframe 0.37.x` and Rust 2024 edition).
  - **Development toolchain (verified on host):** `rustc 1.98.1` / `cargo 1.98.1` *(newer stable releases such as `1.100.1` exist as of 2026-11-29)*.
  - **CI toolchain:** Validates both MSRV (`1.95.0`) and current stable in M1+.
  - **Dependency versions:** Resolved and pinned via `Cargo.lock` (`egui`/`eframe 0.37.x`, `tokio 1.54.x`, `reqwest 0.13.x` with `rustls`, `eventsource-stream 0.2.x`, `rusqlite 0.43.x` bundled, `serde`/`toml`, `thiserror`, `tracing`, `keyring`).
- **Workspace-wide `unsafe_code = "forbid"`:** Enforced properly via `[workspace.lints.rust] unsafe_code = "forbid"` in root `Cargo.toml` and `[lints] workspace = true` in every workspace member crate (does not restrict external dependencies).
- **Reference host & cross-platform verification:** Linux x86_64 (Omarchy / Wayland / Hyprland), Intel i7-8700K, 16 GiB RAM, AMD Radeon RX 7600 (RDNA3). Explicit Wayland checklist (fractional scaling, resize, clipboard, IME, global shortcuts) + cross-platform keyring documentation/testing (Linux with/without Secret Service, Windows, macOS).
- **Lemonade host status:** `lemonade-server` is not yet installed on `PATH` on the dev host; app degrades gracefully when absent and requires a live Lemonade server before M2 sign-off.

---

## 4. Approaches Considered

1. **Approach 1 — Lean Event-Driven Ports-and-Adapters Workspace *(Selected & Refined)*:**
   5 focused crates (`kestrel-core` owning domain + port traits; `kestrel-providers`, `kestrel-storage`, `kestrel-ui` depending inward on `kestrel-core`; `kestrel-desktop` as composition root), using a split reliable `ControlEvent` channel + ordered `StreamDelta` coalescer (≤60 Hz) and dedicated SQLite worker thread.
   - *Why picked:* True core independence and fast headless testing with in-memory fakes without the boilerplate of 12 premature crates.
2. **Approach 2 — Hyper-Granular 12-Crate Workspace + `xtask` from Day 1 *(Rejected)*:**
   Premature fragmentation and high refactor friction before M2 validates real Lemonade boundaries.
3. **Approach 3 — Shared In-Memory Snapshot Store (`ArcSwap`/`RwLock`) *(Rejected)*:**
   Risks snapshot cloning overhead on long streaming histories and blurs headless service boundaries.

See [ADR-0001](../../decisions/ADR-0001-workspace-and-runtime-architecture.md) through [ADR-0004](../../decisions/ADR-0004-egui-markdown-and-virtualization.md) for full records.

---

## 5. Architecture & Key Decisions Summary

- **Inverted Dependency DAG:** `kestrel-desktop` → `{kestrel-ui, kestrel-core, kestrel-providers, kestrel-storage}`; `kestrel-ui`, `kestrel-providers`, `kestrel-storage` → `kestrel-core` only; `kestrel-core` has zero HTTP/SQLite/`egui` deps. ([overview.md](../../architecture/overview.md))
- **Two-Level Capability Model (`Provider → Model → Capabilities`):** Provider ports (`AiProvider`, `ModelLifecycle`, `ModelCatalog`, `ModelOptions`, `HardwareTelemetry`) live in `kestrel-core`. Per-model `ModelCapabilities` (`supports_assistant_prefill`, `supports_reasoning`, `supports_extended_samplers`, `supports_vision`, `supports_tools`, `context_length`) prevent assuming every model on Lemonade or an OpenAI-compatible host supports prefill or non-standard samplers. ([provider-system.md](../../architecture/provider-system.md))
- **Lemonade Integration:** External HTTP daemon on `http://127.0.0.1:13305` (configurable prefix, default **`/v1`**; `/api/v1` only if confirmed/configured in M2). Open `RecipeId`/`BackendId` strings preserve unknown future server backends and tier/format metadata. Guidance only for server start/stop (no `/internal/shutdown` RPC). ([provider-system.md](../../architecture/provider-system.md))
- **Configurable Server-Aware Local Model Policy *(Decision 3A, Refined)*:** Defaults to `SingleActiveAutoUnload` (consults live `/health` state and slot/residency info; blocks conflicting local loads mid-stream; auto-unloads idle conflicting local model on switch; explicitly reports and attempts/offers restoring model A if loading model B fails). Configurable to `ServerManaged` (respects Lemonade `max_loaded_models` / `auto_evict`) or `ManualOnly`. ([provider-system.md](../../architecture/provider-system.md))
- **Remote Provider Security:** URL validation, `rustls` HTTPS by default for non-loopback endpoints, and explicit user confirmation (`ProviderError::InsecureEndpointBlocked`) before sending credentials over plain HTTP to non-loopback hosts. ([provider-system.md](../../architecture/provider-system.md))
- **Split Event Contract & Verifiable Persistence Cadence:** Coalescible ordered `StreamDelta` buffer (≤60 Hz) separated from reliable, never-dropped `ControlEvent` channel (text buffer strictly flushed before terminal control events). Streaming partial text checkpoints to SQLite every **2 s OR 2 KiB**, with atomic terminal commits and startup orphan repair. ([data-flow.md](../../architecture/data-flow.md))
- **SQLite WAL + Verified FTS5 + Strict Zero-Disk Secrets *(Decision 1A)*:** v1 schema includes `conversations.active_leaf_message_id`, `messages.parent_id` cascade, durable `model_user_settings`, and `search_fts` verified at runtime by an M1 FTS5 `MATCH` test. Secrets resolve exclusively via `keyring:<id>`, `env:<VAR_NAME>`, or session-only memory—zero plaintext disk fallback. ([data-flow.md](../../architecture/data-flow.md))
- **Deterministic Auto-Titling *(Decision 2A)*:** Truncated first user prompt (≤60 chars, manually editable); zero extra LLM calls.
- **Incremental Markdown, Virtualization & AccessKit:** Freeze completed Markdown blocks and re-parse only the trailing active block while streaming; virtualize long threads; enable AccessKit from M1. ([jan-ui-map.md](../../research/jan-ui-map.md), [ADR-0004](../../decisions/ADR-0004-egui-markdown-and-virtualization.md))
- **Targets vs Baselines vs Regression Thresholds:** Benchmarks measure cold/warm startup, post-stabilization RSS, idle CPU, and streaming frame latency across fixed conversation sizes (10/100/500/1,000 messages) against reference-host baselines rather than cross-machine absolutes. ([baseline.md](../../benchmarks/baseline.md))
- **Scoped M1 Foundation:** M1 implements only workspace layout, `kestrel-core` domain contracts/ports, reliable event runtime, verified SQLite/FTS5/`settings.toml` persistence, and a minimal event-driven `eframe` shell before M2 validates live Lemonade integration. ([roadmap.md](../../implementation/roadmap.md))

---

## 6. Explicit Uncertainties & What Is Left to the Builder

### Must Be Verified Live at the Start of M2 (Cannot Be Guessed in M0)
1. Active Lemonade route prefix (`/v1` vs `/api/v1` compatibility) and availability/schemas of `/v1/downloads` and `/v1/downloads/control` on the installed server release.
2. Exact JSON field names in `POST /v1/pull` (`stream: true`) SSE progress events.
3. Exact nested JSON shape of `GET /v1/system-info` (recipes, backends, tiers, formats) and `GET /v1/system-stats` on Linux + AMD RX 7600.
4. Whether `POST /v1/delete` requires `confirm: true` on the installed Lemonade release.
5. Server-side behavior when the client drops an active `/v1/chat/completions` or `/v1/pull` HTTP stream mid-flight.
6. Per-model reasoning format (`delta.reasoning_content` vs `<think>`) and assistant-prefill compatibility across Lemonade models/templates.

### Left to the Builder (Implementation Details Settled During M1–M6)
- Internal submodule organization inside each crate.
- Exact bundled font files and WCAG AA color hex values.
- Choice between custom incremental `pulldown-cmark` + `syntect` renderer vs adapting `egui_commonmark` / `egui_markdown` after M3 profiling.
- Exact `criterion` benchmark harness and `wiremock` test fixture layout.
- Final project/binary name if the user chooses to rename `kestrel` before M1.
