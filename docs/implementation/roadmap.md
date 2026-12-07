# Implementation Roadmap

**Date:** 2026-12-06 *(Expanded post-M7c to include Agentic Workspace & Post-M7 phases M8–M16)*  
**Workflow:** `STUDY → BUILD → CHECK → REFINE` per milestone. Never mark a milestone done until its real acceptance criteria and workspace checks pass.

Standard verification gate for every code milestone (M1+):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## M0 — Research and Specification *(Completed)*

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

## M7 — Advanced Capabilities *(M7a–M7c Completed; M7d Optional/Next)*

Each item requires its own mini-STUDY & design review so core stability and low footprint are never compromised:
1. **M7a — Assistant Profiles & Export/Import *(Completed)*:** Named reusable assistants (system prompt, default model, sampler presets), curated starter presets, trait-based Markdown/JSON conversation exporters, and atomic zero-secret backup import/restore.
2. **M7b — Multimodal & Document Attachments *(Completed)*:** Content-addressed filesystem blob store (`blobs/<sha256>`), native multi-file picker, Wayland clipboard paste, drag-and-drop styling, vision capability gating (`ModelCapabilities::supports_vision`), and text/code/PDF document context injection.
3. **M7c — MCP Client & Tool Calling *(Completed)*:** Pure-Rust stdio JSON-RPC 2.0 MCP client (`StdioMcpClient`), SQLite schema `v2` (`mcp_servers`), OpenAI/Lemonade `tools`/`tool_calls` streaming wire support, strict `ModelCapabilities::supports_tools` gating, mandatory per-call user approval dialog, collapsible `MessageRole::Tool` cards, and `Settings → Tools`.
4. **M7d — Headless CLI (`kestrel-cli`) *(Completed on `feat/m7d-headless-cli`)*:** Thin headless CLI (`apps/cli`, binary `kestrel`) built directly on top of `kestrel-core`, `kestrel-storage`, and `kestrel-providers` with zero GUI (`egui`/`eframe`) dependencies (`chat`, `models`, `providers`, `conversations`, `assistants`, `mcp`, `--json`, `--ephemeral`, safe-by-default `--tool-policy deny`).

---

## Agentic Workspace Roadmap *(Post-M7: M8–M16)*

Architectural invariants preserved across every milestone below:
- **Zero business logic or I/O in `kestrel-ui`**; event-driven repaint only (**0 idle repaints**) with AccessKit labels and WCAG 2.2 AA contrast.
- **Keep `kestrel-core` lean and dependency-free of UI/HTTP/SQLite:** extract new workspace crates (`crates/tools-coding`, `crates/tools-work`, `crates/voice`, `crates/email`) *only* when a milestone introduces heavy or isolated domain dependencies, wired via traits and registries.
- **Unified safety & approval gate:** every sensitive or external operation (terminal commands, file writes outside project root, Git commits, MCP tools, sending email) passes through the explicit approval flow and `CancellationToken` lifecycle introduced in `M7c`.
- **Versioned forward-only SQLite migrations** (`v3`, `v4`, ...) and **strict zero-disk secret hygiene** (OS keyring / `env:VAR_NAME` / session-only memory).

---

### High Priority — Core Agentic Workspace (M8–M11)

## M8 — Projects, Sessions & Background Jobs

- **Goal:** Introduce project-scoped workspaces with shared files, tabbed sessions, response forking, independent context/instructions, and cancellable background task execution.
- **Deliverables:**
  - **SQLite migration `v3`:** `projects` table (`id`, `name`, `goal`, `instructions`, `root_dir`, `default_provider_id`, `default_model_id`, `archived`, timestamps), `project_files` table (linking project-shared blobs or local file references), `background_jobs` table, and nullable `conversations.project_id` FK.
  - **Core services (`kestrel-core`):** project CRUD (create, rename, archive, delete), context/prompt precedence (`Session > Project > Assistant > Model > Global`), `ForkFromMessage` (branch a response into a new session preserving ancestry), and an async `JobRunner` with bounded concurrency, progress events, and `CancellationToken` cancellation.
  - **UI (`kestrel-ui`):** project switcher & scoped conversation history in sidebar, tabbed sessions bar (`SessionTabs`) within the active project, shared project files panel, per-project instructions editor, and background jobs indicator/drawer.
- **Acceptance Criteria:**
  1. Projects isolate instructions, shared files, and conversation history; existing non-project conversations migrate cleanly from `v2 → v3`.
  2. Forking any message creates an independent session tab without mutating the original thread.
  3. Background jobs run off the UI thread, survive switching tabs/views, report progress, and cancel cleanly on user Stop or app shutdown.

---

## M9 — Skills System (`SKILL.md` & Agent Skills Compatibility)

- **Goal:** Provide reusable, composable agent instruction packages compatible with the open Agent Skills (`SKILL.md`) format for both Coding Agent and Work Agent.
- **Deliverables:**
  - **Agent Skills parser & registry (`kestrel-core` + `kestrel-storage`):** parse `SKILL.md` (YAML frontmatter `name`/`description` + Markdown body) plus auxiliary files (`references/`, `scripts/`, `assets/`), supporting global (`<data_dir>/skills/`) and project-scoped (`<project_root>/.kestrel/skills/` and compatible `.agents/skills/`) discovery.
  - **Installation & management:** install external skills from local folder/archive/URL (read-only import), create and edit `SKILL.md` directly inside Kestrel, enable/disable skills individually, and preserve compatibility with skills authored for other Agent Skills tools.
  - **Activation & progressive loading:** manual invocation via `@skill` autocomplete in the chat composer **and** automatic task-based selection (advertising lightweight metadata and loading full `SKILL.md`/references on demand to conserve context window).
  - **Shared agent integration:** expose active skills uniformly to Chat, Coding Agent (`M10`), and Work Agent (`M11`).
- **Acceptance Criteria:**
  1. Valid third-party `SKILL.md` packages load with their auxiliary reference files without manual conversion.
  2. `@skill` activation and automatic selection both inject only enabled skills from global + active project scope, respecting context limits.
  3. Creating, editing, toggling, and removing skills updates availability immediately with zero UI-thread file I/O.

---

## M10 — Unified Tool Runtime & Coding Agent

- **Goal:** Turn Kestrel into a safe, local-first coding agent capable of indexing repositories, searching code, proposing reviewable diffs, running terminal commands/tests, and working with Git.
- **Deliverables:**
  - **Unified `ToolRegistry` (`kestrel-core`):** generalize `M7c` tool dispatch so built-in native tools and external MCP servers share one schema, capability gate, and explicit approval pipeline.
  - **New crate `crates/tools-coding`:**
    - Repository indexing (`.gitignore`-aware traversal via `ignore`), directory navigation, file reading/analysis, fast textual/regex search, and persistent per-project repo index in SQLite/FTS5 (plus optional semantic code search backed by local `/v1/embeddings` when available, with lexical fallback).
    - Safe file creation/editing via staged patches (`similar`) — never silently overwriting files.
    - Terminal command execution with bounded output, timeouts, live streaming, and `CancellationToken` kill.
    - Git integration (`status`, `diff`, `log`, `commit` with explicit confirmation) and test-runner execution + failure analysis/fix suggestions.
  - **Security & Review UX (`kestrel-ui`):**
    - `WorkspacePolicy` restricting file/command access to `project.root_dir` with sensitive-path denylist (`.env`, SSH/private keys) and explicit confirmation before any sensitive operation.
    - Native diff viewer for proposed edits with **Accept / Reject / Apply** review before mutating disk.
- **Acceptance Criteria:**
  1. Attempts to read/write outside `project.root_dir` or run terminal commands/commits without explicit approval are blocked and tested.
  2. Agent-proposed edits render accurate diffs and only touch disk upon user acceptance.
  3. Indexing, searching, editing, running tests, and creating a commit succeed end-to-end on a real local Git test repository.

---

## M11 — Work Agent (Documents, Spreadsheets & Presentations)

- **Goal:** Enable multi-file knowledge work across PDF, DOCX, XLSX, CSV, PPTX, Markdown, text, and images within projects, including generation, editing, versioning, and export.
- **Deliverables:**
  - **New crate `crates/tools-work`** registered in `ToolRegistry` (pure-Rust / `unsafe_code = "forbid"`):
    - **Read & extract:** PDF, DOCX (`zip` + XML), XLSX (`calamine`), CSV (`csv`), PPTX (`zip` + XML), Markdown/plain text, and images (`M7b`).
    - **Create, edit & export:** structured reports (Markdown/HTML/PDF), spreadsheets (XLSX via `rust_xlsxwriter`, CSV), documents (DOCX), and presentations (PPTX).
    - **Multi-file batch workflows:** process multiple project files in a single task using `BackgroundJobs` (`M8`).
  - **Versioning & UI (`kestrel-storage` + `kestrel-ui`):**
    - `project_file_versions` table tracking artifact revisions and change history.
    - In-project preview of generated documents/tables/slides, version comparison (textual/structural diff), and export in compatible formats.
- **Acceptance Criteria:**
  1. Round-trip automated tests verify reading, extracting, creating, editing, and exporting PDF/DOCX/XLSX/CSV/PPTX/Markdown fixtures.
  2. Multi-file analysis tasks run asynchronously in `BackgroundJobs` and persist versioned outputs linked to the active project.
  3. Version comparison highlights edits between document revisions cleanly inside the project view.

---

### Later Phase — Routing, Intelligence, Voice & Productivity (M12–M16)

## M12 — Advanced Model Routing & Hardware Advisor

- **Goal:** Give users intelligent control over where each session runs (local, LAN remote, cloud) and data-driven hardware guidance for choosing and tuning local models.
- **Deliverables:**
  - **Model Routing (extends `M4`/`M5`):**
    - Per-session provider & model selection, global defaults, and `reasoning_effort` control when supported by the provider/model.
    - Presets and local discovery for multiple local runtimes (Lemonade, Ollama, `llama.cpp` server, LM Studio) alongside remote LAN and cloud OpenAI-compatible endpoints.
    - Configurable **Auto-Router** mapping task categories (fast chat, coding, vision, tool calling, deep reasoning) to preferred provider/model profiles, while preserving live connection & active-model status indicators.
  - **Hardware & Model Advisor (extends `M4` Hardware tab):**
    - Native host detection (CPU, RAM, GPU, VRAM, acceleration backends, installed local runtimes, locally available models) combining `sysinfo` with Lemonade `/v1/system-info`.
    - Analytical RAM/VRAM estimator (`quantized_weights + KV_cache(context_length)`), quantization recommendations (`Q4_K_M`, `Q6_K`, `Q8_0`, etc.), safe context-size suggestions, runtime-specific parameter hints, and explicit hardware bottleneck warnings (e.g., partial RAM offload).
- **Acceptance Criteria:**
  1. Auto-router deterministically routes task classes according to user rules and falls back cleanly when a target provider is offline.
  2. Hardware Advisor accurately estimates memory footprints against known model parameter/quantization test vectors and flags VRAM overflow without requiring Lemonade to be running.

---

## M13 — Persistent Memory (Global & Project-Scoped)

- **Goal:** Retain useful preferences, facts, and project context across conversations with strict scope isolation and full user transparency/control.
- **Deliverables:**
  - **SQLite migration (`memories` table):** `scope` (`global` | `project`), optional `project_id`, `category`, `content`, `source_conversation_id`, optional `embedding` vector, timestamps, plus FTS5 indexing.
  - **Retrieval & import:** automatic context retrieval combining FTS5/BM25 and optional semantic search (when a local/remote embedding model is configured), plus importing selected context from prior conversations.
  - **User control UI:** dedicated Memory manager (view, search, edit, delete, filter by Global vs. Project), strict isolation between global and project memory, and configurable capture policy (ask before saving / auto-save with transparent badge / off).
- **Acceptance Criteria:**
  1. Project-scoped memories never leak into other projects or Temporary Chats (`M6`).
  2. Users can inspect, edit, disable, and permanently delete any stored memory with immediate FTS5/index consistency.

---

## M14 — Deep Research Agent

- **Goal:** Support thorough multi-source web research inside projects with verifiable citations, contradiction detection, and resumable reports.
- **Deliverables:**
  - **Pluggable Web Search & Fetch ports (`kestrel-core` + `kestrel-providers`):** configurable search backends (e.g., local SearXNG, Brave, Tavily, DuckDuckGo) and clean HTML/article extraction over `rustls`.
  - **Multi-stage research pipeline (`BackgroundJobs`):** query decomposition → multi-source search & page reading → fact extraction & cross-source verification → contradiction identification → structured Markdown report with inline citations and reference list.
  - **Project integration:** organize research runs by project, export reports (Markdown/JSON/PDF), and resume/extend a prior research report in a new session.
- **Acceptance Criteria:**
  1. Every claim in a generated research report links to retrieved source URLs captured in the run ledger.
  2. Deterministic mock-HTTP E2E tests verify multi-source synthesis, contradiction flagging, cancellation mid-run, and resuming a saved research session.

---

## M15 — Voice (Local Speech-to-Text Input)

- **Goal:** Enable low-latency local voice input directly inside the chat composer without cloud lock-in.
- **Deliverables:**
  - **New crate `crates/voice`:** off-UI-thread microphone capture (`cpal`) with clean device teardown and live recording level/state indicator.
  - **Local STT adapter:** `/v1/audio/transcriptions` integration supporting Lemonade / `whisper.cpp` / OpenAI-compatible local speech models, configurable transcription language, and load policy (**on-demand** vs. **keep loaded** for low first-utterance latency).
  - **Composer UX:** visual recording & processing indicator, inserting transcribed text into the composer for review/editing before sending through the normal chat flow.
- **Acceptance Criteria:**
  1. Recording and transcription run strictly off the UI thread with clean cancellation and zero leaked audio streams.
  2. Transcribed text lands editable in the composer (never auto-sent without user action) and respects the selected load policy.

---

## M16 — Personal Productivity & Media Extensions *(Independent Sub-Milestones)*

Each sub-milestone is independent and can be prioritized in any order after `M8`:

- **M16a — Notes & Tasks:**
  - SQLite tables `notes` and `tasks` linked to `project_id` and optionally `conversation_id`, full FTS5 search, task priorities, due dates, progress states, integrated calendar/date view in `egui`, and AI tools to organize/create notes and tasks.
- **M16b — Email Integration (`crates/email`):**
  - IMAP/SMTP and/or OAuth2 provider connectors with credentials/tokens stored strictly in the OS keyring (**zero secrets on disk**); tools to read, search, summarize, classify, and draft replies linked to projects/tasks; **mandatory explicit user confirmation before sending any email**.
- **M16c — Image Gallery & Generation:**
  - Image generation via `/v1/images/generations` (Lemonade SD/FLUX or compatible providers), persisted in `blobs/<sha256>` with `generated_images` metadata (`prompt`, `model_id`, parameters, `project_id`, timestamps).
  - Virtualized project-aware gallery view with full viewer, external image import, prompt/history search & filtering, export, and direct chat/project integration.
