# Implementation Roadmap

**Date:** 2026-12-21 *(Updated with Task 97440 UI/UX redesign, M17 Learn Mode streamlining, M12/M13 status, and M14 active)*  
**Workflow:** `STUDY → BUILD → CHECK → REFINE` per milestone. Never mark a milestone done until its real acceptance criteria and workspace checks pass.

Standard verification gate for every code milestone (M1+):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Simplicity-First UX Principle *(Cross-Milestone Product Contract)*

Kestrel must provide a straightforward, local-first AI experience for non-technical users. Its primary experience must remain accessible without requiring knowledge of inference runtimes, context windows, RAG, tool calling, or agent orchestration.

- **Zero-Configuration Startup:** Users must never need to independently install, configure, or launch an inference server. Kestrel manages the inference runtime lifecycle internally (initialization, startup, health supervision, error recovery, clean shutdown), handles backend selection automatically, and guides users through **Download Kestrel → Open → Download a model → Start chatting.**
- **Automatic Intelligence:** Context optimization, RAG, skills, structured output repair, evaluation/verification, and routing operate automatically by default without manual tuning.
- **Progressive Disclosure:** Technical configuration and diagnostic tools (`Providers`, `Context Inspector`, `MCP`, `Background Jobs`, advanced samplers, `Skills & Templates` authoring) remain optional and isolated behind an explicit **Advanced / Developer Mode** toggle (off by default) or revealed only when directly relevant to the user's current action.
- **Core Principle:** **Powerful by default, simple by design.**
- **UI/UX roadmap:** current shipped workflows, design tokens, guardrails, and prioritized follow-up work are tracked in [`ui-ux-roadmap.md`](ui-ux-roadmap.md).

---

## M0 — Research and Specification *(Completed)*

- **Deliverables:** All 14 documents under `README.md`, `AGENTS.md`, `docs/superpowers/specs/`, `docs/research/`, `docs/architecture/`, `docs/benchmarks/`, `docs/implementation/`, and `docs/decisions/ADR-0001..0004`.
- **Exit Criteria:** User approves revised M0 architecture (inverted Ports & Adapters DAG, workspace lints, `/v1` Lemonade prefix policy, split control/delta event contract, per-model capabilities, target/baseline/regression benchmarks) before M1 scaffolding begins.

---

## M1 — Foundations *(Tightly Scoped: Workspace, Core Contracts, Event Runtime & Storage)*

- **Goal:** Build only the solid workspace foundation—inverted crate DAG, domain contracts/ports, reliable command/event runtime, verified SQLite/FTS5/TOML persistence, and a minimal event-driven `eframe` window (no premature full UI or provider endpoints).
- **Deliverables:**
  - Root `Cargo.toml` (`edition = "2024"`, `resolver = "2"`, `rust-version = "1.98"`, `[workspace.lints.rust] unsafe_code = "forbid"`) + `[lints] workspace = true` in every crate.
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

## Agentic Workspace & Small-Model Intelligence Roadmap *(Post-M7: M8–M16)*

Architectural invariants preserved across every milestone below:
- **Zero business logic or I/O in `kestrel-ui`**; event-driven repaint only (**0 idle repaints**) with AccessKit labels and WCAG 2.2 AA contrast.
- **Delegate to runtimes & specialized libraries; never duplicate:** leverage Lemonade / `llama.cpp` capabilities (Grammar-Constrained Decoding, `/v1/embeddings`, `/v1/rerank`, Speculative Decoding, native Tool Calling, Reasoning Effort) and isolated domain crates (`crates/tools-coding`, `crates/tools-work`, `crates/voice`, `crates/email`) rather than reimplementing runtime features inside `kestrel-core`.
- **Small-Model First Reliability:** optimize context budgets, structured outputs, schema validation, targeted repair, hybrid RAG, and verifiable execution so 4B–14B local models stay accurate and fast.
- **Unified safety & approval gate:** every sensitive or external operation (terminal commands, file writes outside project root, Git commits, MCP tools, code execution, sending email) passes through the explicit approval flow and `CancellationToken` lifecycle introduced in `M7c`.
- **Versioned forward-only SQLite migrations** (`v3`, `v4`, ...) and **strict zero-disk secret hygiene** (OS keyring / `env:VAR_NAME` / session-only memory).

---

### High Priority — Core Agentic Workspace (M8–M11)

## M8 — Projects, Sessions, Context Engine & Background Jobs *(Completed)*

- **Goal:** Introduce project-scoped workspaces with shared files, tabbed sessions, response forking, cancellable background jobs, and the **Context Engine** + **lexical RAG** foundation for small-model reliability.
- **Deliverables:**
  - **SQLite migration `v3`:** `projects` table (`id`, `name`, `goal`, `instructions`, `root_dir`, `default_provider_id`, `default_model_id`, `archived`, timestamps), `project_files` table (shared project files/blobs + FTS5-indexed chunks), `background_jobs` table (persisted status/progress/checkpoint metadata), and nullable `conversations.project_id` FK.
  - **Projects & Sessions (`kestrel-core`):** project CRUD (create, rename, archive, delete), context/prompt precedence (`Session > Project > Assistant > Model > Global`), `ForkFromMessage` (branch any message into an independent session preserving ancestry), and an async `JobRunner` with bounded concurrency, progress events, and `CancellationToken` cancellation.
  - **Unified Real-Time Agent Event Foundation (`kestrel-core::activity` + SQLite `v6`):** provider-independent typed `AgentEvent` contract (18 lifecycle/progress/delta events), centralized `AgentEventDispatcher` with monotonic per-task sequencing, task/session association, `StreamDeltaCoalescer` integration, `JobRunner` progress emission, and durable `agent_activity_events` persistence with startup recovery.
  - **Context Engine (`kestrel-core::context`, High Priority):**
    - *Dynamic & Adaptive Context Management:* dynamically allocate and adapt token budgets based on task profile (`QuickChat`, `ToolHeavy`, `RagFocused`, `LongThread`) — prioritizing critical system/project instructions, reserving extra headroom for tool schemas/results when tools are active, shrinking irrelevant history for standalone queries, and retrieving additional project context during execution.
    - *Context Compression & Pruning:* summarize older turns once usage crosses a configurable threshold (e.g., 75%) and prune oversized historical tool outputs into compact summaries + references.
    - *Selective History Retrieval & Lexical RAG base:* retrieve relevant older turns and project-shared document chunks via SQLite FTS5 rather than blind head-truncation; deduplicate repeated file/chunk injections by SHA-256 (`Prompt Deduplication`).
    - *Context Observability:* capture and display a per-turn structured breakdown of tokens by category (`system/project`, `tools`, `rag`, `recent_history`, `retrieved_history`, `summary`, `output_reserve`), included items with explicit inclusion reasons, pruned/compressed counts, remaining budget, and per-session context change history.
  - **Evaluation & Regression Framework *(Cross-Milestone M8–M14, Medium Priority)*:**
    - Internal deterministic A/B evaluation harness comparing baseline (no optimizations) vs. Context Engine vs. Project RAG (and extended in M9/M10/M13 to Structured Output+Repair, Planner+Executor+Verification, and Memory) to measure fact recall, budget compliance, and token savings reproducibly.
  - **UI (`kestrel-ui`) & CLI (`kestrel-cli`):** project switcher & project-scoped conversation list in sidebar, tabbed sessions bar (`SessionTabs`) per project, shared project files panel, per-project instructions editor, fork button on messages, background jobs indicator/drawer, and `kestrel projects` CLI commands.
- **Acceptance Criteria:**
  1. Projects isolate instructions, shared files, and conversation history; existing `v2` conversations migrate cleanly from `v2 → v3`.
  2. Forking any message creates an independent session tab without mutating the original thread.
  3. Dynamic Context Budget, Context Pruning, Context Compression, and Selective History Retrieval pass deterministic unit tests proving prompt payloads stay within budget while preserving relevant earlier turns.
  4. Background jobs run off the UI thread, survive switching views, persist checkpoints/outcomes, and cancel cleanly on Stop or shutdown.

---

## M9 — Skills System (`SKILL.md`), Prompt Templates & Structured Output Reliability *(Completed)*

- **Goal:** Deliver Agent Skills (`SKILL.md`), parameterized Prompt Templates, and the **Structured Output + Schema Validation + Retry & Repair** engine backed by runtime Grammar-Constrained Decoding.
- **Deliverables:**
  - **Agent Skills (`kestrel-core` + `kestrel-storage`):** parse open Agent Skills (`SKILL.md` YAML frontmatter + Markdown body + `references/`, `scripts/`, `assets/`), global (`<data_dir>/skills/`) and project-scoped (`<project_root>/.kestrel/skills/`, `.agents/skills/`) discovery, external install, in-app creation/editing, per-skill enable/disable, `@skill` manual invocation, and automatic lightweight task-based selection shared across Chat, Coding Agent (`M10`), and Work Agent (`M11`).
  - **Prompt Templates:** reusable parameterized prompt templates (`{{var}}`) for common tasks integrated with Assistants and Skills.
  - **Structured Reliability Layer (`kestrel-core` + `kestrel-providers`, High Priority):**
    - *Grammar-Constrained Decoding (Runtime Integration):* pass `response_format` (`json_schema` / GBNF) to Lemonade / `llama.cpp` / OpenAI-compatible providers gated by `ModelCapabilities::supports_structured_output`.
    - *Structured Output + Schema Validation + Output Validation + Retry & Repair:* deterministic JSON Schema & domain rule validation in `kestrel-core` with bounded targeted repair loops sending only the validation error back to the model, integrated with `AgentEventDispatcher` to surface validation failures, repair retries, and approval/waiting states.
- **Acceptance Criteria:**
  1. Third-party `SKILL.md` packages load with auxiliary reference files without manual conversion; `@skill` and automatic selection respect global + active project scope.
  2. Structured Output tests prove `response_format` wire serialization, invalid-output rejection, and automatic targeted repair to valid schema-compliant JSON.

---

## M10 — Unified Tool Runtime & Coding Agent *(Completed)*

- **Goal:** Build a safe, local-first Coding Agent powered by a unified `ToolRegistry`, repository/AST/LSP intelligence, hybrid RAG, Planner + Executor + Self-Verification, reviewable Git diffs, and controlled command/code execution.
- **Deliverables:**
  - **Unified `ToolRegistry` & Agentic Execution (`kestrel-core`):**
    - Unify built-in native tools and external MCP servers (`M7c`) behind one capability gate and explicit approval pipeline.
    - *Task Decomposition, Planner + Executor, Chain of Tools & Self-Verification (High Priority):* structured JSON plan generation (`M9`), step-by-step tool chaining under explicit approval, and objective self-verification (compiler/test/schema checks) before completion.
    - *Execution Budget Management, Loop Detection & Progress Tracking (High Priority):* enforce hard configurable ceilings per task (max plan steps, max model calls, max tool calls, max token budget per run), detect repetitive `(tool, args)` or identical-error loops, and terminate cleanly with an actionable report when no measurable progress occurs.
    - *Checkpointing, Execution Recovery, Dependency Tracking & Dynamic Planning (Medium Priority):* persist plan step checkpoints in `background_jobs` so long runs recover after crash/timeout and replan only impacted downstream steps (`depends_on`); optional *Parallel Task Execution* for independent read-only steps (Low Priority).
    - *Real-Time Agent Activity & Feedback System (`kestrel-core::activity` + `kestrel-ui::activity_view`):* Planner, Executor, and `ToolRegistry` emit structured lifecycle/tool/progress/artifact events streamed to reusable Compact Activity View, Expanded Activity Timeline, parallel tool groups, partial results, and user cancel/recovery controls with zero idle repaints (see [`docs/architecture/agent-activity-system.md`](../architecture/agent-activity-system.md)).
  - **New crate `crates/tools-coding`:**
    - Repository indexing (`.gitignore`-aware via `ignore`), directory navigation, file reading, fast textual/regex search, **AST Parsing** (`tree-sitter`), and **LSP Integration** (stdio JSON-RPC client reusing the `mcp_stdio` pattern).
    - **Hybrid Search (lexical FTS5 + semantic `/v1/embeddings` via RRF)** and **Reranking** (via Lemonade/`llama.cpp` `/v1/rerank` when available), plus *Hierarchical Summarization* of repository files.
    - **Git Diff Engine (`similar`):** staged edits rendered as native diffs with **Accept / Reject / Apply** review prior to touching disk, plus Git `status`/`diff`/`log`/`commit` (explicit confirmation).
    - **Controlled Terminal & Code Execution:** sandboxed `WorkspacePolicy` restricted to `project.root_dir` with sensitive-path denylist (`.env`, SSH keys), bounded output, timeouts, live streaming, test-runner output parsing, and mandatory user approval.
- **Acceptance Criteria:**
  1. Access outside `project.root_dir`, terminal/code execution, and Git commits are blocked without explicit user approval.
  2. Proposed code edits render accurate diffs and only mutate files after user acceptance.
  3. Planner + Executor + Self-Verification + Execution Recovery pass end-to-end on a real local Git test repository.

---

## M10.5 — Zero-Configuration Managed Runtime, First-Run Onboarding & Progressive Disclosure *(Completed)*

- **Goal:** Deliver the **Simplicity-First UX Principle** (*"Powerful by default, simple by design"*) so non-technical users go directly from **Download Kestrel → Open → Download a model → Start chatting** with zero manual server setup and an uncluttered default interface.
- **Deliverables:**
  - **Managed Runtime Supervisor (`kestrel-core` + `kestrel-providers` + `apps/desktop`):**
    - `ManagedRuntimeController` port + `ManagedLemonadeRuntime` supervisor managing the local inference server lifecycle automatically: adopts an already-running local instance cleanly (`AdoptedExternal`) or spawns a managed child runtime (`<data_dir>/runtime/` or installed `lemond`/`lemonade-server`/`llama-server`) with `kill_on_drop(true)`, health readiness polling, 1-click restart/recovery on crash, and guaranteed child cleanup on app exit (never killing externally owned servers).
    - Lightweight host hardware detection (RAM, GPU/accelerator detection, recommended backend selection) powering automatic backend defaults and starter-model sizing.
    - Human-friendly error translator converting low-level HTTP/RPC/runtime errors into clear, actionable guidance.
  - **Zero-Configuration First-Run Onboarding (`kestrel-core::onboarding` + `kestrel-ui`):**
    - When no local models are installed yet, present a clean, jargon-free starter flow recommending 3 hardware-appropriate starter models (**Fast**, **Balanced**, **Quality**) with 1-click **Download & Chat** (`InstallStarterModel`: downloads with live progress, loads automatically, and transitions straight into chat).
  - **Progressive Disclosure (`AppSettings::advanced_mode: bool`, default `false`):**
    - **Simple Mode (default):** clean sidebar (`New Chat`, `Temporary Chat`, `Search`, `Projects`, `Models`, `Settings`) and distraction-free composer (message input, file attach, model selector, saved assistant selection, `@skill` autocomplete, plus `Diffs` only when pending edits exist). Hides raw token gauges, `Context Inspector`, `Providers`, `MCP`, `Background Jobs`, and skill/assistant authoring from the primary chat surface.
    - **Advanced / Developer Mode (explicit opt-in in *Settings → General*):** unlocks the full power-user surface (`Providers`, `Assistants`, `Skills & Templates`, `Context Inspector`, `Background Jobs`, `MCP`, sampling parameters, and diagnostics).
    - User workflow guide: [`m10.5-user-experience.md`](m10.5-user-experience.md).
    - **Live Agent Activity and Workspace Panel:** an on-demand Activity/Files side panel with ordered, human-readable tool progress; async, project-scoped, read-only source/document previews; and explicit safe-read approval preferences. See [`m10.5-agent-activity-panel.md`](m10.5-agent-activity-panel.md).
- **Acceptance Criteria:**
  1. `ManagedLemonadeRuntime` adopts an existing healthy server without spawning duplicates, spawns & supervises a managed child server when absent, restarts cleanly on demand, and terminates only managed children on shutdown.
  2. Starter model recommendation filters/sizes models for detected host RAM/GPU and 1-click `InstallStarterModel` completes download → load → chat readiness without manual provider setup.
  3. Default `Simple Mode` hides technical/diagnostic surfaces and skill/assistant authoring while exposing saved assistant selection and `@skill` completion; `Advanced Mode` exposes the authoring surfaces with 0 idle repaints and full AccessKit semantics.
  4. Users can create a project from a native folder chooser, review staged diffs in a file navigator, and see ordered live tool activity both in chat and in the on-demand Activity panel. The Files panel browses only the active project through `WorkspacePolicy`-checked tools and previews content read-only.
  5. Tool approvals default to asking every time. The optional safe-read mode auto-approves only read-only built-in Coding Agent tools; commands, edits, commits, MCP calls, and other servers remain approval-gated. Registered staged file creation works in a plain non-Git folder while preserving workspace confinement and sensitive-path checks.

---

## M10.6 — Goal Integrity, Context Reliability & Retrieval Foundation *(Critical / High Priority)*

- **Goal:** Establish a single central authority for **Goal Integrity & Execution Policy**, harden **Context Engine** reliability and KV-cache reuse for small local models, and introduce reusable **Vector Retrieval**, **Native Web Search/Fetch**, and **Hardware-Bounded Isolated Subagents** before building the Work Agent (`M11`) and later milestones (`M12–M14`).
- **Architectural Guardrails:**
  - *Single Goal Integrity Authority:* consolidate instruction hierarchy, goal state transitions, scope/policy enforcement, drift/omission checks, and trust boundaries into one dedicated subsystem (`kestrel-core`) instead of scattering ad-hoc guards across features.
  - *Deterministic Verification Base:* ground Goal Integrity and completion checks in structured contracts, checkpoints, policy rules, and tool/test evidence—never rely solely on a second LLM call.
  - *Optional Embeddings, FTS5-First Fallback:* support pluggable embedding models without requiring `all-MiniLM-L6-v2` (or any single model); Kestrel MUST remain fully functional on SQLite FTS5 whenever embeddings are unavailable.
  - *Hardware-Aware Concurrency:* enforce bounded parallelism respecting host RAM/VRAM; on 8 GB VRAM systems, default to **one active local inference at a time** (parallelizing only I/O, search, and read-only tools).
  - *Internal Evaluation Only:* benchmark Goal Integrity, context recovery, and retrieval quality inside Kestrel's deterministic A/B regression harness (`M8–M14`), never as a user-facing Model Arena.
- **Deliverables:**
  - **M10.6a — Goal Integrity & Policy Authority *(Critical Priority)*:**
    - *Persistent Goal Contract & Goal Anchoring:* store objective, scope, constraints, and success criteria outside the conversational history with durable checkpoint persistence so they survive context compression, crashes, and long-running resumes.
    - *Instruction Hierarchy & Trust Boundaries:* enforce strict precedence (`System/Policy > Goal Contract > User > Skill > External/Web/Tool Content`), isolating skill instructions (`Skill Instruction Isolation`) and untrusted external/web/tool outputs (`Web Content Trust Boundaries`) so they can never override goals, policies, or permissions.
    - *Goal State Machine & Controlled Goal Switching:* manage explicit states, transitions, sub-goals, and temporary goal switches with explicit return conditions back to the primary goal.
    - *Policy Enforcement & Tool Execution Gate:* validate every tool call against active goal scope, trust boundary, and permissions before execution.
    - *Drift Detection, Progress Consistency & Omission Detection:* deterministically detect divergence between the Goal Contract, active plan, and executed actions; flag skipped mandatory steps and verify objective completion criteria before marking tasks done.
    - *Plan Mode & User-Gated Execution + Unified Message Resource References (`SQLite v7`):* structured reviewable plans with revision-specific approval, step editing/dependency validation, clarification questions, checkpoint pause/resume & safe restart recovery, clickable inline resource chips, attachment/artifact/modified cards, and integrated read-only Workspace Panel previews (see [`docs/architecture/plan-mode-and-resources.md`](../architecture/plan-mode-and-resources.md)).
  - **M10.6b — Context Reliability & Prompt Cache Efficiency *(Critical / High Priority — Implemented)*:**
    - *Context Overflow Detection & Recovery:* `is_context_overflow_error` + `ContextBudgetConfig::compacted_for_recovery` automatically detect provider/runtime context-length errors, compact history/tools/RAG while preserving the anchored `GoalContract`, and retry cleanly up to 2 times.
    - *Tokenizer-Aware Token Counting & Output Token Reservation:* `TokenizerProfile` (`GemmaSentencePiece`, `LlamaBpe`, `QwenBpe`, `OpenAiCl100k`, `ConservativeFallback`) adjusts for code/CJK density and reserves completion headroom upfront.
    - *Prompt Cache-Aware Context Management:* separates volatile per-turn RAG/summary blocks from the immutable system/Goal Contract prefix, sorts tools (`sort_tools_deterministically`) and skills deterministically, and tracks `prefix_fingerprint` for `llama.cpp` / Lemonade KV-cache reuse.
    - *Context-Aware Tool Output Limits:* `bound_tool_output_for_budget` dynamically caps fresh tool results while preserving head (65%) and tail (35%) along UTF-8 boundaries.
    - *Adaptive Attachment Ingestion:* `ingest_document_adaptively` automatically chooses between `DirectInclusion`, `ExtractedText`, `ChunkedSelectiveRetrieval`, and `SummaryOnly` based on attachment size and budget.
    - *Context Quality Metrics:* `ContextQualityMetrics` (`goal_facts_preserved_pct`, `pinned_constraints_preserved`, `compression_ratio_pct`, `prefix_cache_stable`, `output_headroom_tokens`, `overflow_recovery_attempts`) surfaced in Context Inspector and verified in `crates/core/tests/m10_6b_context_reliability.rs`.
  - **M10.6c — Vector Retrieval, Native Web Tools & Isolated Subagents *(High / Medium Priority — Implemented)*:**
    - *Embedding Infrastructure, Vector Storage & Hybrid Retrieval (`SQLite v8`):* independent `EmbeddingProvider` port, `VectorStore` storage abstraction (`vector_entries` & `embedding_cache` tables in SQLite `v8`), `IncrementalVectorIndexer` with SHA-256 skip & persistent cache reuse, and `HybridRetriever` (FTS5 + Vector + RRF) degrading cleanly to FTS5 with zero errors when no embedding provider/model is configured.
    - *Native Web Search & Fetch Tools:* provider-agnostic `WebSearchProvider` port and `rustls`-backed `HttpWebSearchProvider` (SearXNG, Tavily, Exa, and custom JSON backends) + `WebToolProvider` (`web__search`, `web__fetch_page`, `ToolSafetyClass::ExternalNetwork`) enforcing SSRF/redirect blocking and `M10.6a` Trust Boundaries (`TrustSource::WebSearchResult` / `TrustSource::WebPage`).
    - *Isolated Subagents, Subagent Goal Isolation & Bounded Parallelism:* `SubagentOrchestrator` + `HardwareConcurrencyPolicy::from_hardware` enforcing attenuated child `GoalContract`s, tool/scope intersection, immutable parent contracts, and semaphore-governed concurrency (`max_concurrent_local_inference = 1` default on `<= 16 GiB` VRAM).
    - *Skill Packs & Plugin Packages:* `SkillPackManifest` validation (unique slugs, `env:VAR` secret hygiene, and `M10.6a` `Skill Instruction Isolation`), JSON export/import, and installation via `SkillStore` (see [`docs/architecture/m10-6c-retrieval-web-subagents.md`](../architecture/m10-6c-retrieval-web-subagents.md)).
- **Acceptance Criteria:**
  1. Deterministic tests prove prompt injection via skill bodies, fetched web content, or tool output cannot override `Goal Contract` constraints, permissions, or `Policy Enforcement` gates; skipped mandatory plan steps are caught by `Omission Detection`.
  2. Simulated runtime context-overflow errors trigger automatic compaction + Goal Contract anchoring + retry without corrupting history or losing the objective; prefix stability tests verify deterministic tool/prompt ordering for KV-cache reuse.
  3. `VectorStore` + `Embedding Cache` + incremental indexing pass round-trip and RRF hybrid retrieval tests, and degrade cleanly to FTS5 with zero errors when no embedding provider/model is configured.
  4. `WebSearchProvider` mock-HTTP tests verify search/fetch isolation, and `Isolated Subagents` tests prove subagent goal/permission confinement and hardware-bounded concurrency (default single active local inference).

---

## M11 — Work Agent (Documents, Spreadsheets, SQL & Presentations) *(Completed)*

- **Goal:** Enable reliable multi-file knowledge work across PDF, DOCX, XLSX, CSV, PPTX, Markdown, text, and images within projects using structured templates, SQL validation, and versioned outputs.
- **Deliverables:**
  - **New crate `crates/tools-work`** registered in `ToolRegistry` (`unsafe_code = "forbid"`):
    - **Document Parsing & OCR:** read/extract PDF, DOCX, XLSX (`calamine`), CSV, PPTX, Markdown/text, and images (`M7b`); pluggable **OCR** via Lemonade vision models or external OCR binary (e.g., Tesseract) when active model lacks vision.
    - **SQL Generation + Validation:** load CSV/XLSX tables into temporary *read-only* SQLite connections, validate generated SQL (`EXPLAIN` + read-only guard) before execution, and auto-repair invalid queries (`M9`).
    - **Layout Templates & Creation/Export:** create and edit Markdown reports, XLSX (`rust_xlsxwriter`), CSV, DOCX, and PPTX by having smaller models fill validated JSON layout schemas (`M9`) rendered deterministically by Rust templates.
    - **Contextual & Recursive Retrieval:** prefix document chunks with section context headers during indexing and support summary-first recursive drill-down across multi-file batches running in `BackgroundJobs` (`M8`).
    - **Artifact Scope Validation:** validate every generated or modified artifact against the active task's `Goal Contract` scope and permissions via `M10.6a` `Policy Enforcement`.
  - **Artifact Library, Previews & Versioning (`kestrel-storage` + `kestrel-ui`):** `project_file_versions` table and **Artifact Library & History** per project and session, **Sandboxed Artifact Previews** for HTML and generated artifacts in an isolated preview environment, version comparison (diff), export in compatible formats, and full reuse of `kestrel-core::activity` + `activity_view` for document processing, spreadsheet/SQL steps, artifact creation, and background document workflows.
- **Acceptance Criteria:**
  1. Round-trip tests verify parsing, SQL generation+validation, templated creation, editing, scope validation, and export across PDF/DOCX/XLSX/CSV/PPTX/Markdown fixtures.
  2. Multi-file tasks run asynchronously in `BackgroundJobs` with per-project/session Artifact Library history, sandboxed previews, and visual diff comparison inside the project.

---

### Recent Implemented Extensions & Planned Consolidation

- **Unified Agent Protocol & Harnesses (`Task 96410` — Partially Implemented):** single runtime with 5 declarative `HarnessProfile`s (`Chat`, `Code`, `Work`, `Research`, `Learn`), single authoritative `ExecutionPlan` DAG (`state_store.rs` + 5 atomic `task.*` mutations), and `config/model_profiles/*.toml` embedded via `include_str!` with optional runtime disk overrides. Pending: wire `banned_token_ids` (where backend supports it) and explicit lifecycle hooks (`before_tool_execution`, `on_task_verification`).
- **Chat Presentation Layer *(Completed)*:** read-only projection (`kestrel-core::presentation`) over `AgentEvent`, mandatory merge of `MessageRole::Tool` rows, `Simple` vs. `Advanced` visibility via `AppSettings::advanced_mode`, fixed 26 px zero-layout-shift hover action strip (`Copy`/`Edit`/`Regenerate` + `⋯`), and non-collapsed read-only approval callouts.
- **M17 — Learn Mode (`Tasks 97204 / 97210` — Implemented, CPU TTS Pending):** dedicated `ActiveView::Learn` sidebar route (`Learn Home` + `Learn Workspace`), SQLite `v12` (`learn_source_scopes`, `learn_progress`, `learn_flashcards`), isolated Learn conversations excluded from sidebar/tabs/SQLite listing (`4c571c6`), streamlined 3-tab UI (`Guia` / `Flashcards` / `Quiz` — removed decorative `Widget`/`SQL`/`Código`/`Áudio` tabs, `0716081`), source picker on notebook creation, deterministic flashcard-derived quiz with boilerplate meta-trivia filter (`f5a09ed`), `LearnLanguage` output selector (`Auto`, `pt-BR`, `EN`, `ES`, `FR`, `04bbab2`), read-only `learn__retrieve_sources` with `extracted_texts` cache, hidden `Tool`/`System` bubbles in tutor feed, and *no-cheat* tool policy. Pending: real local CPU TTS audio synthesis (`AudioOverview` UI stays hidden until implemented) and cleanup of unused `learn_panel.rs`.
- **UI/UX Redesign (`Task 97440` — Completed):** Graphite/Paper customizable theme tokens (`Dark`/`Light`/`System`, accent presets + hex, font size, reading width) via 4-control `Settings → Appearance` (`40a52ab`, `9826b90`), template-tell cleanup (removed terracotta remnants, midpoint `·`, hardcoded RGBA literals), unified `fastframe_ui::Button` replacing all 36 raw `ui.small_button` calls (`4e3782e`), anchored approval popover, single-row `Projects` cards, compact `Models` catalog (`bf56d1f`), active project indicator in sidebar & chat top bar (`af6626f`), and local release builds switched to `mold 3.0.0`.
- **Deterministic Slash Commands (`Task 97415` — Implemented):** `/plan`, `/status`, `/compact`, `/diff`, `/code`, `/doc`, `/sql`, `/study`, `/trace` via `kestrel-core::slash_commands`, composer autocomplete, and deterministic dispatch in `state.rs::submit_composer`.

---

### Later Phase — Routing, Intelligence, Voice & Productivity (M12–M16)

## M12 — Intelligent Model Routing & Hardware Advisor *(Core + UI Advisor Implemented)*

- **Goal:** Intelligently route sessions and sub-tasks across local, LAN remote, and cloud runtimes while providing data-driven hardware guidance and runtime tuning.
- **Deliverables:**
  - **Intelligent Model Router (`kestrel-core::routing`, extends `M4`/`M5`):**
    - *Capability-Based Routing & Task-Based Model Routing:* match tasks (chat, coding, vision, tools, structured output, embeddings, reranking) against resolved `ModelCapabilities` across Lemonade, Ollama, `llama.cpp` server, LM Studio, LAN remote, and cloud OpenAI-compatible endpoints.
    - *Complexity Estimation & Model Cascading:* lightweight complexity heuristics start on a fast small local model and escalate to a larger local/remote model only when validation/verification fails or complexity exceeds threshold.
    - *Model Specialization & Reasoning Effort Selection:* dedicated model roles (coder, vision, embedder, reranker) and `reasoning_effort` selection when supported by provider/model.
    - *Model-Specific Chat Templates & Runtime-Aware Model Tuning:* select appropriate chat templates per model family and adapt inference parameters (context, samplers, batch/thread options) to the model, runtime, and detected hardware.
  - **Hardware & Model Advisor (extends `M4` Hardware tab):**
    - Native CPU/RAM/GPU/VRAM & accelerator detection (`sysinfo` + Lemonade `/v1/system-info`), installed runtime & local model discovery.
    - Analytical RAM/VRAM estimator (`quantized_weights + KV_cache(ctx)`), quantization & context-size recommendations, **Speculative Decoding** target+draft pairing via `ModelOptions`/`llamacpp_args`, optional **Automatic MTP / Draft Model Discovery** *(Low / Optional, gated on runtime support)*, and hardware bottleneck alerts.
- **Acceptance Criteria:**
  1. Cascading and capability-based routing deterministically select eligible models, escalate on failed validation, and fall back cleanly when offline.
  2. Hardware Advisor estimates memory footprints accurately against test vectors, flags VRAM overflow independently of Lemonade, and applies runtime/model-aware defaults safely.

---

## M13 — Persistent & Episodic Memory (Global & Project-Scoped) *(Implemented)*

- **Goal:** Maintain durable, transparent, scope-isolated memory across conversations with episodic learning, decision history, consolidation, and optional knowledge graph.
- **Deliverables:**
  - **SQLite migration (`memories`, `decision_history`, optional `memory_entities`/`memory_relations`):**
    - *Persistent Memory (Global)*, *Project Memory (Isolated)*, *Episodic Memory* (completed tasks, errors, verified fixes), and *Decision History* (editable per-project decision log).
    - *Semantic Memory Retrieval & Hybrid Memory Search:* plug directly into `M10.6c`'s `EmbeddingProvider` + `VectorStore` to combine SQLite FTS5 lexical search and semantic vector retrieval via RRF (with transparent fallback to FTS5 when embeddings are unavailable), plus optional `/v1/rerank`, recency/relevance/project scoring, contextual memory retrieval, query expansion, and importing context from previous conversations.
    - *Memory Consolidation Quality Checks, Expiration & Conflict Resolution:* background consolidation job merging duplicates with quality/fidelity validation (preventing accidental fact loss), optional TTL expiration for non-pinned entries, conflict detection/resolution with explicit user visibility, and optional lightweight *Knowledge Graph* relations (Low Priority).
  - **User Control UI:** full Memory inspector (view, search, edit, pin, delete, Global vs. Project isolation) and configurable capture policy (ask / auto with badge / off).
- **Acceptance Criteria:**
  1. Project memories never leak across projects or into Temporary Chats (`M6`).
  2. Users can inspect, edit, consolidate, and permanently delete any memory with immediate FTS5 and vector index consistency (and clean FTS5-only operation without embeddings).

---

## M14 — Deep Research Agent *(Active — In Design)*

- **Goal:** Support thorough multi-source web research inside projects with evidence-backed verification, contradiction detection, and resumable reports.
- **Deliverables:**
  - **Web Research Foundation (reuses `M10.6a` & `M10.6c`):** build directly on `M10.6c`'s `WebSearchProvider` / native fetch tools, `M10.6c`'s `VectorStore` for **Semantic Document Retrieval** across extensive fetched sources (with FTS5 fallback), and `M10.6a`'s **Web Content Trust Boundaries** ensuring external pages, documents, and search snippets are always treated as untrusted data that cannot alter instructions or policies.
  - **Multi-stage pipeline (`BackgroundJobs`):** query decomposition & expansion → multi-source retrieval & recursive reading → **Contradiction Detection**, **Confidence Estimation**, and **Evidence-Based Hallucination Detection** (linking every report claim to retrieved source spans) → structured Markdown report with verifiable citations, reusing the unified `AgentEvent` & Activity UI system for live search progress, source collection, analysis stages, intermediate findings, and report generation.
  - **Project integration:** organize research by project, export reports (Markdown/JSON/PDF), and resume/extend saved research in new sessions.
- **Acceptance Criteria:**
  1. Every synthesized claim maps to verified source evidence or is explicitly flagged as unsupported/contradicted, and prompt-injection payloads embedded in fetched web documents never alter execution policies or tool permissions.
  2. Deterministic mock-HTTP E2E tests verify multi-source synthesis, semantic/hybrid retrieval over long documents, contradiction flagging, cancellation, and session resumption.

---

## M15 — Voice (Local Speech-to-Text & VAD)

- **Goal:** Enable low-latency local voice input directly inside the chat composer using local STT and Voice Activity Detection.
- **Deliverables:**
  - **New crate `crates/voice`:** off-UI-thread microphone capture (`cpal`) + **VAD (Voice Activity Detection)** to trim silence and detect speech endpoints automatically before transcription.
  - **Local STT adapter:** `/v1/audio/transcriptions` integration supporting Lemonade / `whisper.cpp` / OpenAI-compatible local speech models, configurable language, and load policy (**on-demand** vs. **keep loaded**).
  - **Composer UX:** visual recording/VAD/processing indicator inserting editable transcribed text into the composer before normal send.
- **Acceptance Criteria:**
  1. Audio capture, VAD, and transcription run strictly off the UI thread with clean cancellation and zero leaked audio streams.
  2. Transcribed text lands editable in the composer and respects the selected load policy.

---

## M16 — Personal Productivity & Media Extensions *(Independent Sub-Milestones)*

Each sub-milestone is independent and can be prioritized in any order after `M8`:

- **M16a — Notes & Tasks:**
  - SQLite tables `notes` and `tasks` linked to `project_id` and optionally `conversation_id`, full FTS5 search, task priorities, due dates, progress tracking, integrated calendar/date view in `egui`, and AI tools to organize/create notes and tasks.
- **M16b — Email Integration (`crates/email`):**
  - IMAP/SMTP and/or OAuth2 provider connectors with credentials/tokens stored strictly in the OS keyring (**zero secrets on disk**); tools to read, search, summarize, classify, and draft replies linked to projects/tasks; **mandatory explicit user confirmation before sending any email**.
- **M16c — Image Gallery & Generation:**
  - Image generation via `/v1/images/generations` (Lemonade SD/FLUX or compatible providers), persisted in `blobs/<sha256>` with `generated_images` metadata (`prompt`, `model_id`, parameters, `project_id`, timestamps).
  - Virtualized project-aware gallery view with viewer, external image import, prompt/history search & filtering, export, and direct chat/project integration.
