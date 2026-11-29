# Implementation Roadmap

**Date:** 2026-11-29 *(Revised post-M0 architectural review)*  
**Workflow:** `STUDY → BUILD → CHECK → REFINE` per milestone. Never mark a milestone done until its real acceptance criteria and workspace checks pass.

Standard verification gate for every code milestone (M1–M7):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

---

## M0 — Research and Specification *(Current — Revised, Pending Final Approval)*

- **Deliverables:** All 14 documents under `README.md`, `AGENTS.md`, `docs/superpowers/specs/`, `docs/research/`, `docs/architecture/`, `docs/benchmarks/`, `docs/implementation/`, and `docs/decisions/ADR-0001..0004`.
- **Exit Criteria:** User approves revised M0 architecture (inverted Ports & Adapters DAG, workspace lints, `/v1` Lemonade prefix policy, split control/delta event contract, per-model capabilities, target/baseline/regression benchmarks) before M1 scaffolding begins.

---

## M1 — Foundations *(Tightly Scoped: Workspace, Core Contracts, Event Runtime & Storage)*

- **Goal:** Build only the solid workspace foundation—inverted crate DAG, domain contracts/ports, reliable command/event runtime, verified SQLite/FTS5/TOML persistence, and a minimal event-driven `eframe` window (no premature full UI or provider endpoints).
- **Deliverables:**
  - Root `Cargo.toml` (`edition = "2024"`, `resolver = "2"`, `rust-version = "1.95"`, `[workspace.lints.rust] unsafe_code = "forbid"`) + `[lints] workspace = true` in every crate.
  - `crates/core`: Domain models, provider & storage port traits (`AiProvider`, `ModelLifecycle`, `ModelCatalog`, `ModelOptions`, `HardwareTelemetry`, `ConversationRepository`, `ProviderRepository`, `ModelSettingsRepository`, `SettingsStore`, `SecretStore`), `ProviderRegistry`, two-level `ProviderCapabilities` / `ModelCapabilities`, `AppCommand`, reliable `ControlEvent` + ordered `StreamDelta` coalescer, `CancellationToken` lifecycle, `SettingsService`, headless unit tests with in-memory fakes.
  - `crates/storage`: Dedicated SQLite worker thread (`rusqlite` bundled, WAL, `foreign_keys = ON`), `schema_migrations` + v1 schema (`conversations.active_leaf_message_id`, `messages.parent_id` cascade, `model_user_settings`, `search_fts`), **explicit automated FTS5 runtime verification test** (`ENABLE_FTS5` + table creation + `MATCH` query), startup crash-recovery test, atomic versioned `settings.toml`, strict zero-disk secret adapter (`keyring` + `env:VAR_NAME` + session-only memory).
  - `crates/providers`: Crate skeleton compiling against `kestrel-core` ports (no concrete endpoints yet; URL/TLS validation helpers).
  - `crates/ui-egui`: Minimal event-driven `eframe` shell (Dark/Light tokens, AccessKit enabled, collapsible sidebar placeholder + Settings → General/Appearance), zero continuous repaints.
  - `apps/desktop`: Composition root (`kestrel-desktop`), `tracing-subscriber`, `--data-dir`, `--measure-startup`, clean shutdown drain.
- **Acceptance Criteria:**
  1. `kestrel-core` compiles and passes full headless tests with zero dependency on `egui`, `reqwest`, or `rusqlite`.
  2. SQLite v1 migration, real FTS5 `MATCH` query, atomic `settings.toml`, and orphaned-streaming crash recovery all pass automated tests.
  3. App starts cleanly on Linux/Wayland, persists theme/window settings across restart, verifies Wayland resize/scaling basics, shuts down cleanly without hanging threads, and records the first M1 baseline row in `docs/benchmarks/baseline.md`.

---

## M2 — Lemonade Provider (Real Local Inference First)

- **Goal:** Implement `LemonadeProvider` in `crates/providers` and prove real local inference end-to-end against a live Lemonade Server on the development host *before* expanding the full chat UI.
- **Prerequisites:** Install and run `lemonade-server` on the dev host; verify actual route prefix (`/v1` vs `/api/v1` compatibility), capture live JSON/SSE fixtures for `/v1/health`, `/v1/system-info`, `/v1/models`, `/v1/chat/completions`, `/v1/stats`, and check `/v1/downloads*`.
- **Deliverables:**
  - Shared `reqwest` (`rustls`) + `eventsource-stream` HTTP/SSE engine in `crates/providers` implementing `kestrel-core` provider ports.
  - `LemonadeProvider` implementing `AiProvider`, `ModelLifecycle`, `HardwareTelemetry` with configurable base URL & prefix (default `/v1`), preserving open `RecipeId`/`BackendId` strings.
  - Server-aware `ModelService` lifecycle coordination (`ModelLoadPolicy::SingleActiveAutoUnload` default, `ServerManaged`, `ManualOnly`) with explicit failed-switch recovery.
  - Provider status panel + actionable install/start/stop guidance (never silently spawns duplicate servers).
  - Minimal vertical-slice UI to select an installed Lemonade model, load/unload it, stream a response through the ordered coalescer + reliable control channel, and stop generation.
  - Deterministic `wiremock` contract tests **plus** gated live Lemonade integration test (`LEMONADE_TEST_URL=... cargo test -- --ignored`).
- **Acceptance Criteria:**
  1. Against a **real running Lemonade server**, a real local GGUF model loads, streams tokens cleanly in the desktop app, cancels mid-stream without losing control events, reports throughput stats, and unloads cleanly.
  2. When Lemonade is stopped/absent, Kestrel starts cleanly and displays actionable setup/start guidance without crashing.

---

## M3 — Functional Chat & Conversation Persistence

- **Goal:** Deliver a fast, durable daily-driver chat experience backed by SQLite and incremental cached Markdown.
- **Deliverables:**
  - Full conversation CRUD (`New Chat`, deterministic auto-titling from first prompt, rename, delete, switch, newest-first sidebar with live streaming indicator).
  - Message persistence with verifiable **2 s / 2 KiB** streaming checkpoints, non-destructive sibling tree (`parent_id` + `active_leaf_message_id`) for Edit/Regenerate, transactional subtree Delete + FTS5 sync, and mid-edit/mid-regenerate failure-consistency tests.
  - Incremental block-cached Markdown rendering (completed blocks frozen; only trailing open block re-parsed during streaming) + cached `syntect` syntax-highlighted code blocks with Copy button.
  - Collapsible reasoning/thinking blocks (`reasoning_content` / `<think>`).
  - Message actions: Copy, Edit (user re-runs; assistant edits without re-running), Regenerate, Delete, and capability-gated **Continue** (`ModelCapabilities::supports_assistant_prefill == Supported`).
  - Model selector popover (lazy load on Send), per-conversation system prompt editor, sampling parameter controls with dynamic resolution (`Conversation > Assistant > Per-model > App Default`), sticky scroll + jump-to-bottom.
  - Keyboard shortcuts (`Ctrl+N`, `Ctrl+B`, `Ctrl+,`, `Enter`/`Shift+Enter`, `Esc` stop) + Wayland clipboard/IME verification + AccessKit labels.
- **Acceptance Criteria:**
  1. Multi-turn conversations survive application restarts intact; provider disconnect mid-stream preserves prompt + checkpointed partial text and delivers `ControlEvent::GenerationFailed`.
  2. Mid-edit / mid-regenerate failure tests prove message tree and `search_fts` remain consistent.
  3. M3 baseline (idle RSS, stream frame p99 across 10/100/500 messages, conversation load) recorded in `docs/benchmarks/baseline.md`.

---

## M4 — Model Management & Hardware Telemetry

- **Goal:** Full Lemonade model catalog, downloads, deletion, per-model `llama.cpp` configuration, and live hardware visibility.
- **Deliverables:**
  - Models view: Installed / Loaded / Available catalog via `GET {prefix}/models?show_all=true`, search & filter, metadata (size, recipe, labels).
  - `ModelCatalog` implementation: `POST {prefix}/pull` (`stream: true`) with live download progress + cancellation (and `/v1/downloads` + `/v1/downloads/control` integration if supported by verified server version); `POST {prefix}/delete` with confirmation modal.
  - `ModelOptions` implementation: per-model configuration drawer exposing **only** server-advertised open backend/device IDs from `{prefix}/system-info`, `ctx_size`, `llamacpp_args`, and durable per-model sampling defaults in `model_user_settings`. Saving options on an already-loaded model persists via `{prefix}/models/{id}/options` and shows a **"Reload to apply"** badge.
  - Hardware settings tab: host/recipe/backend summary from `{prefix}/system-info` and visible-only 5 s polling of `{prefix}/system-stats` (zero polling when closed).
- **Acceptance Criteria:**
  1. Against a live Lemonade server, user browses catalog, pulls a model with live progress (and verifies cancel), configures backend/context size using server-discovered open identifiers, loads & chats, and deletes a test model cleanly.
  2. Leaving Hardware tab immediately stops background telemetry polling.

---

## M5 — Additional Providers (OpenAI-Compatible & Remote Security)

- **Goal:** Support arbitrary remote or local OpenAI-compatible endpoints cleanly and securely.
- **Deliverables:**
  - `OpenAiCompatibleProvider` reusing the shared HTTP/SSE engine.
  - Remote endpoint security: URL validation, HTTPS (`rustls`) default for non-loopback hosts, explicit user confirmation + warning badge before sending credentials over plain HTTP to non-loopback hosts.
  - Providers settings UI: add/edit/enable/disable/delete custom OpenAI-compatible providers, **Test Connection**, **Refresh Models**, manual model IDs, optional `context_length_override` and per-model capability overrides in `model_user_settings`.
  - Strict zero-disk secret UX: OS keyring (`keyring:<id>`) + `env:VAR_NAME` reference + session-only memory option; documented verification across Linux (with and without Secret Service), Windows, and macOS.
  - Contract tests covering auth errors, `429` rate limits, insecure HTTP blocking, sampler filtering (`supports_extended_samplers`), and SSE edge cases.
- **Acceptance Criteria:**
  1. User configures an OpenAI-compatible provider, verifies connectivity, refreshes models, and streams a chat completion without touching Lemonade.
  2. Zero API keys appear in `settings.toml`, `kestrel.db`, or log files; plain HTTP non-loopback credential sends are blocked unless explicitly confirmed.

---

## M6 — UX Polish, Virtualization, Accessibility & Performance Refinement

- **Goal:** Polish scale performance, keyboard/AccessKit ergonomics, and comparative UX fidelity.
- **Deliverables:**
  - Variable-height message virtualization (`VirtualMessageList`) validated on 1,000+ message conversations.
  - Quick Search modal (`Ctrl+K`) backed by SQLite FTS5.
  - Message branching/versioning UI (`< 1/2 >`) wired directly to the `parent_id` + `active_leaf_message_id` tree already persisted since M3.
  - Temporary (ephemeral) chats excluded from SQLite.
  - Full keyboard-only workflow audit, AccessKit screen-reader/focus audit, Wayland full checklist verification, UI zoom (`Ctrl++`/`-`/`0`), and Shortcuts settings screen.
  - Comparative UX check against `docs/research/jan-ui-map.md` and full regression benchmark pass in `docs/benchmarks/baseline.md`.
- **Acceptance Criteria:**
  1. All regression thresholds vs M3/M1 baselines pass (or any delta is profiled, explained, and refined).
  2. Complete keyboard-only chat workflow and Wayland checklist pass on the reference host.

---

## M7 — Advanced Capabilities *(Post-Core, Prioritized Individually)*

Each item requires its own mini-STUDY & design review so core stability and low footprint are never compromised:
1. **Assistant Profiles:** Named reusable assistants (system prompt, default model, sampler presets).
2. **Export / Import:** Trait-based conversation exporters (Markdown, JSON) and backup restore.
3. **Multimodal & Image Input:** Filesystem blob store (`blobs/<sha256>`), image attachment UI gated by `ModelCapabilities::supports_vision`.
4. **MCP Client & Tool Calling:** Headless MCP client in `kestrel-core`, gated by `ModelCapabilities::supports_tools`, with explicit user approval dialogs.
5. **CLI / MCP Interface or Native Extensions:** Built cleanly on top of `kestrel-core` + adapters without touching `kestrel-ui`.
