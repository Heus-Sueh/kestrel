# AGENTS.md — Kestrel Engineering Contract

This document defines the architectural rules, workflow discipline, and quality standards for human contributors and AI agents working on **Kestrel** *(working name)*.

## 1. Project Purpose

Build a native, high-performance desktop AI client in Rust + `egui`/`eframe` inspired by the core usability of Jan AI, eliminating the startup latency, memory footprint, and rendering sluggishness of web-based desktop shells.

- **Independent implementation:** Study Jan AI strictly as an observable product reference; never copy source code, branding, logos, or proprietary visual assets.
- **Methodological reference:** Adopt Craft Anything's `STUDY → BUILD → CHECK → REFINE` discipline proportionally (evidence-driven research, strict crate boundaries, headless-first services, real end-to-end verification) without reproducing its reverse-engineering framework (`ToolSpec`, clean-room mode, WASM viewer, or premature `xtask` machinery).
- **Measure, test, refine:** Performance targets and architectural conventions are working hypotheses validated by real measurements and tests—never dogma.

## 2. Current Milestone

- **Completed milestones:**
  - `M0 — Research and Specification`
  - `M1 — Foundations` (merged to `main` at `ef520bf`; live Hyprland/Wayland first-frame paint verified at `501.14 ms` with clean shutdown).
  - `M2 — Lemonade Provider` (merged to `main` at `176b6b5`; 98 workspace tests + `fmt` + `clippy -D warnings` passing; live `lemond` `2026.42.1` integration test `lemonade_live_server_smoke_lifecycle_stream_cancel_and_stats` passed in `26.64s` and live Hyprland/Wayland GUI streaming verified with `Gemma-4-E4B-it-GGUF` at `48.9 tok/s`, `TTFT 483 ms`).
  - `M3 — Functional Chat & Conversation Persistence` (merged to `main` at `4ddf5e4`; 136 workspace tests + `fmt` + `clippy -D warnings` passing; live `lemond` `2026.42.1` integration test passed in `49.56s`; live Hyprland/Wayland GUI verified with `Gemma-4-E4B-it-GGUF` at `46.0 tok/s`, collapsible reasoning, server context gauge `332 / 131072 tokens`, and warm Claude/ChatGPT desktop layout).
  - `M4 — Model Management & Hardware Telemetry` (merged to `main` at `5f08cec`; 154 workspace tests + `fmt` + `clippy -D warnings` passing; both live `lemond` `2026.42.1` integration tests `lemonade_live_m4_catalog_options_and_hardware_telemetry` and `lemonade_live_server_smoke_lifecycle_stream_cancel_and_stats` passed in `41.45s`; live Hyprland/Wayland GUI verified with `137.45 ms` first-frame paint, 100-model catalog, per-model options drawer & serialized reload, and visible-only 5 s hardware telemetry for `AMD Radeon RX 7600 (gfx1102)` + 16 recipes).
  - `M5 — Additional Providers (OpenAI-Compatible & Remote Security)` (merged to `main` at `1fe7496`; 177 workspace tests + `fmt` + `clippy -D warnings` passing; both live `lemond` `2026.42.1` integration tests passed in `45.61s`; OpenAI-compatible remote provider adapter, zero-disk OS keyring / `env:VAR` / session-only API key resolution, HTTPS enforcement with explicit insecure-HTTP opt-in and `Insecure HTTP` badge, multi-provider selector & per-model overrides UI, and raw-bytes zero-disk E2E tests verified).
  - `M6 — UX Polish, Virtualization, Accessibility & Performance Refinement + fastframe v0.19.0 Adoption` (merged to `main` at `47405f3`; 193 workspace tests + `fmt` + `clippy -D warnings` passing; variable-height `VirtualMessageList` [500m `p99 = 0.44 ms`, 1,000m `p99 = 0.69 ms`, 8 rows rendered/frame], `Ctrl+K` debounced FTS5 Quick Search [10,000-msg `p50 = 0.30 ms`, `p99 = 0.72 ms`], `< 1 / N >` message branching UI, zero-SQLite Temporary Chat, Cool Slate & Cyan-Teal WCAG 2.2 AA Light/Dark palette, `egui`/`eframe 0.38.0`, and `fastframe v0.19.0` foundation + `fastframe-ui` desktop components [`Inter 4.001` multi-weight + `JetBrains Mono`, off-thread colour emoji, Lucide SVG icons, Wayland scroll physics, `Dialog`, `Alert`, `TabBar`, `Button`, `Kbd`, `Tag`, `Progress`, `Slider`] verified live on Hyprland/Wayland).
  - `M7 — Advanced Capabilities` (`M7a` Assistants + Export/Import, `M7b` Multimodal/PDF/Clipboard/fastframe Attachment & DragStyle, `M7c` Pure-Rust Stdio MCP Client + Approval-Gated Tool Calling + SQLite v2, `M7d` Zero-GUI Headless `kestrel-cli`; 223 workspace tests + `fmt` + `clippy -D warnings` passing).
  - `M8 — Projects, Sessions, Context Engine & Background Jobs` (merged to `main` at `a7f688b`; SQLite v3, Adaptive Context Management, Context Observability & Inspector, lexical project RAG, session tabs, Fork, Background Jobs, A/B eval suite; 232 tests passing).
  - `M9 — Skills System (SKILL.md), Prompt Templates & Structured Output Reliability` (merged to `main` at `1280b75`; extended on `feat/m10-6a-goal-integrity` with the **Small-Model Optimization & Adaptive Skill Orchestration Engine** [Parts A–O]: optional `kestrel-skill.yaml` metadata manifests, deterministic `classify_task` + weighted `select_and_resolve_skills` with cycle/conflict detection, progressive Skill loading & conservative deduplication, prefix-stable `compose_adaptive_prompt` + task templates, runtime-owned `StructuredWorkingMemory` [SQLite `v9`], contextual tool filtering + `normalize_tool_error`, `run_deterministic_workflow`, 13-category failure classification + targeted repair, objective completion evidence verification, `ModelProfileRegistry`, project-isolated `ExecutionResultCache`, resource-aware `recommend_inference_plan`, 8-mode reproducible eval/calibration harness, optional distillation dataset validation, and skill pinning in UI).
  - `M10 — Unified Tool Runtime & Coding Agent` (merged to `main` at `5621db3`; Unified `ToolRegistry`, `crates/tools-coding`, Planner + Executor + Self-Verification + Loop/Budget/Progress guardrails + Checkpointing/Recovery + Dynamic Replanning, AST, LSP stdio client, Hybrid Search RRF + `/v1/embeddings`/`/v1/rerank`, Staged Diff Review UI, real-Git E2E; 257 tests passing).
  - `M10.5 — Zero-Configuration Managed Runtime, First-Run Onboarding & Progressive Disclosure` (merged to `main`; `ManagedLemonadeRuntime`, 1-click starter onboarding, Progressive Disclosure, Jan-inspired WCAG 2.2 AA palette, `fastframe-ui` `CodeEditor`/`TextView`/`Tree`/`Table`/`DiffView`/`Notifications`/`ResizablePanelGroup` adoption, on-demand Agent Workspace panel with side-by-side preview & project-chat persistence, and `propose_edit` diff/line-number guardrail; 289 tests passing + `fmt` + `clippy -D warnings`).
  - `M10.6a — Goal Integrity & Policy Authority` (implemented on `feat/m10-6a-goal-integrity`; `GoalContract`, `InstructionAuthority`, `TrustSource`, `PolicyGate`, drift/omission detectors, Real-Time Agent Activity System [SQLite `v6`], Plan Mode UX + Unified Message Resource References + Integrated Read-Only Workspace Preview [SQLite `v7`]).
  - `M10.6b — Context Reliability & Prompt Cache Efficiency` (implemented on `feat/m10-6a-goal-integrity`; `TokenizerProfile`, upfront Output Token Reservation, KV-cache stable system prefix + deterministic tool/skill sorting, Context-Aware Tool Output Limits, Adaptive Attachment Ingestion, automatic Context Overflow Detection & Recovery, and `ContextQualityMetrics`).
  - `M10.6c — Vector Retrieval, Native Web Tools & Isolated Subagents` (implemented on `feat/m10-6a-goal-integrity`; SQLite `v8` `VectorStore` + `embedding_cache` + `IncrementalVectorIndexer` + `HybridRetriever` [FTS5 + Vector + RRF with clean FTS5 fallback], `WebSearchProvider` + `HttpWebSearchProvider` [Exa keyless hosted MCP default + SearXNG/Tavily + SSRF/redirect guards + `M10.6a` Trust Boundaries], `SubagentOrchestrator` + `HardwareConcurrencyPolicy` [attenuated child contracts + single active local inference on `<= 16 GiB` VRAM], `SkillPackManifest` validation/install, **Tool Call Reliability & Structural Recovery** [`crates/core/src/tool_reliability/`], and **Hybrid Decision Intelligence & Adaptive Agent Control** [`crates/core/src/decision/`: 11-action taxonomy, 7-tier priority `DeterministicDecisionEngine`, bounded `DecisionContextBuilder`, policy-filtered finite candidate generation & `DecisionValidator`, provider-independent Reranker/Classifier/Generative `DecisionModel` adapters, resource-aware `DecisionResourceScheduler`, leakage-free `DecisionTrace` datasets, and 7-baseline evaluation & end-to-end promotion gate]).
  - `M11 — Work Agent & Unified Artifact Generation System` (implemented on `feat/m10-6a-goal-integrity`; new `crates/tools-work` crate [`unsafe_code = "forbid"`] registered as `WorkToolProvider` under namespace `"work"` in `ToolRegistry`, content-based multi-format ingestion [PDF, DOCX, XLSX via `calamine`, CSV, PPTX, Markdown, TXT, HTML, CSS, SVG, Mermaid, LaTeX, Images], pluggable `OcrProvider` [`TesseractOcrProvider` + vision-gated `VisionModelOcrProvider`], isolated defense-in-depth read-only `TempSqlWorkspace` [`PRAGMA query_only = ON` + SQLite `AuthAction` authorizer + lexical/`EXPLAIN` validation + timeout/output caps + bounded M9 auto-repair], hierarchical contextual chunking & summary-first recursive retrieval reusing M10.6c `VectorStore`, Shared Artifact Generation Pipeline with versioned `DesignTokens`/`TemplateRegistry` and deterministic Rust renderers [Markdown, CSV, XLSX via `rust_xlsxwriter`, DOCX, PPTX, PDF 1.4, HTML/CSS, controlled interactive Dashboards with static fallback, sanitized SVG, PNG via `resvg`, Mermaid, LaTeX `.tex` + optional isolated `-no-shell-escape` compilation], Data Visualization & Infographic engine with strict data provenance, Goal Contract scope validation & structural version diffs, SQLite `v10` `project_file_versions` Artifact Library persistence, Project Workbench UI [`Chat`/`Artifacts`/`History`/`Sources`], and format-aware read-only sandboxed Workspace Previews; see `docs/architecture/m11-work-agent.md`).
- **Active milestone:** `M12 — Intelligent Model Routing & Hardware Advisor` (ready to start after local merge of `feat/m10-6a-goal-integrity`).
- **Next milestone:** `M13 — Persistent & Episodic Memory`.
- **Rule:** Do not start implementing a milestone before the preceding milestone's acceptance criteria are verified. Never claim M2+ Lemonade milestones complete using only mocked HTTP servers; live Lemonade server verification is mandatory for sign-off.

## 3. Workspace & Crate Responsibilities *(Target M1+ Layout)*

```text
kestrel/
├── apps/
│   └── desktop/            # kestrel-desktop: composition root, eframe host, logging, clean shutdown
└── crates/
    ├── core/               # kestrel-core: domain models, ports (traits), headless services, event runtime, typed errors
    ├── providers/          # kestrel-providers: HTTP/SSE adapters implementing core provider ports (Lemonade, OpenAI-compat)
    ├── storage/            # kestrel-storage: SQLite (WAL + FTS5 + migrations), TOML settings, blobs, keyring adapter implementing core storage ports
    └── ui-egui/            # kestrel-ui: native design system, AccessKit semantics, passive views, incremental cached Markdown
```

*Splitting rule:* Extract sub-crates (e.g., `provider-lemonade`, `hardware`) only when a concrete compile-time, testing, or dependency-isolation benefit is demonstrated.

## 4. Strict Architecture Rules

1. **No business logic in `crates/ui-egui`:** The UI crate renders cached view state and dispatches `AppCommand`s. It MUST NEVER perform HTTP requests, SQL queries, filesystem I/O, model loading, or provider lifecycle orchestration.
2. **Never block the UI thread:** All network, database, keyring, and model operations run on dedicated background tasks/workers (`tokio` runtime + dedicated SQLite worker thread).
3. **Headless first & inverted dependencies (Ports & Adapters):**
   - `kestrel-core` defines domain models and port traits (`AiProvider`, optional provider capability ports, `ConversationRepository`, `ProviderRepository`, `ModelSettingsRepository`, `SettingsStore`, `SecretStore`) and MUST NOT depend on `kestrel-providers`, `kestrel-storage`, `reqwest`, `rusqlite`, or `egui`.
   - `kestrel-providers` implements core provider ports (`kestrel-providers → kestrel-core`).
   - `kestrel-storage` implements core persistence/secret ports (`kestrel-storage → kestrel-core`).
   - `kestrel-ui` consumes core view models, commands, and events (`kestrel-ui → kestrel-core`).
   - `kestrel-desktop` is the composition root wiring concrete adapters (`kestrel-desktop → {kestrel-ui, kestrel-core, kestrel-providers, kestrel-storage}`).
4. **Traits and registries for open extension points:** Use traits + registries for AI providers and future catalog/export/tool extensions. Preserve unknown server-advertised identifiers (e.g., Lemonade recipe/backend names) as open string newtypes rather than closed enums. Use enums only for genuinely closed sets.
5. **Explicit provider & per-model capabilities:** Resolve capabilities at the right granularity (`Provider → Model → Capabilities`). Never assume every provider or every model supports prefill continuation, reasoning tokens, extended samplers, or lifecycle control.
6. **Reliable control events vs coalescible streaming deltas:** Never drop control/lifecycle events (errors, completion, cancellation, persistence confirmation) when a channel fills. Coalesce high-frequency streaming text deltas separately while preserving strict text order and flushing pending text before any terminal control event.
7. **Structured typed errors:** Use `thiserror` across library crates; never pass untyped error strings as control-flow state.
8. **Versioned persistence & secret hygiene:** All SQLite schemas and TOML config files carry explicit schema versions with forward migrations. API keys are NEVER written to SQLite, TOML, or any file on disk in plaintext; resolve them exclusively via the OS keyring (`keyring:<id>`), explicit environment variable references (`env:VAR_NAME`), or session-only in-memory input. Non-loopback remote endpoints require HTTPS by default and explicit user confirmation before sending credentials over plain HTTP.
9. **No decorative UI:** Do not add buttons, toggles, or panels whose backing behavior is unimplemented.
10. **Simplicity-First UX Principle ("Powerful by default, simple by design"):** Manage local inference lifecycle automatically (Zero-Configuration Startup), run context/RAG/skills/repair/verification automatically by default (Automatic Intelligence), and isolate technical settings & diagnostics behind Progressive Disclosure (`AppSettings::advanced_mode`, off by default).

## 5. Toolchain, Safety & Coding Conventions

- **Rust edition & resolver:** Rust 2024 edition (`resolver = "2"`).
- **Toolchain policy (kept distinct):**
  - **MSRV:** `1.98.0` (governed by `egui`/`eframe 0.38.0`, `fastframe v0.19.0`, and Rust 2024 edition).
  - **Development toolchain (tested locally):** `rustc 1.98.1` (newer stable releases such as `1.100.1` exist as of 2026-11-29).
  - **CI toolchain:** Validate both MSRV (`1.98.0`) and current stable.
  - **Dependency versions:** Resolved and pinned via `Cargo.lock`.
- **Workspace-wide `unsafe_code = "forbid"` enforcement:** `#![forbid(unsafe_code)]` is per-crate, NOT automatic across a workspace. Enforce it consistently across all workspace crates via root `Cargo.toml`:
  ```toml
  [workspace.lints.rust]
  unsafe_code = "forbid"
  ```
  And in every member crate's `Cargo.toml`:
  ```toml
  [lints]
  workspace = true
  ```
  *(External dependencies remain unaffected.)*
- **Concurrency:**
  - Bounded channels for commands and mandatory control events; separate ordered coalescing relay for streaming token deltas.
  - Explicit cancellation via `tokio_util::sync::CancellationToken` on every streaming chat request, model pull, and health probe.
  - No unbounded `tokio::spawn` loops; all long-lived tasks register with a shutdown token and drain cleanly on exit.
- **Logging:** Structured `tracing` spans/events (`tracing-subscriber` with `EnvFilter`); never log API keys, auth headers, or full user prompts at `INFO` level.
- **Formatting & linting:** `rustfmt` defaults and clean `cargo clippy --workspace --all-targets`.

## 6. Performance & Platform Requirements

- **Event-driven repaint only:** `eframe` must NOT spin in continuous repaint mode. Call `egui::Context::request_repaint()` only on user input or incoming background updates (streaming text flushed at ≤60 Hz).
- **Incremental Markdown caching:** Cache parsed top-level blocks and syntax-highlighted `LayoutJob`s per `(MessageId, content_revision)`; during streaming, freeze completed blocks and re-parse only the trailing active block.
- **Virtualize long conversations and model lists:** Only lay out items intersecting the visible viewport.
- **No SQLite reads inside `egui::App::update()`:** Hydrate conversation slices asynchronously into UI view state.
- **Accessibility & Wayland:** Keep AccessKit semantic accessibility enabled from the `kestrel-ui` foundation. On Linux/Wayland, explicitly verify fractional scaling, window resize, clipboard, IME, and keyboard shortcuts—never treat a green Linux build as Wayland verification.
- **Measure before claiming wins:** Distinguish **Target**, **Baseline**, and **Regression Threshold** in `docs/benchmarks/baseline.md`; never fabricate benchmarks.

## 7. Dependency Rules

- Justify every new crate in `docs/architecture/overview.md` (or an ADR if architecturally significant).
- Prefer lean, well-maintained crates with minimal transitive trees.
- Standardize on `rustls` via `reqwest` (no OpenSSL dependency).
- Keep `egui`/`eframe` strictly confined to `crates/ui-egui` and `apps/desktop`.

## 8. Verification & Testing Protocol

Every milestone requires:
- Unit tests (domain logic, state transitions, message-tree failure consistency, SSE parsing, error mapping) running headlessly via in-memory fake ports in `kestrel-core`.
- Persistence tests (SQLite migrations, **actual FTS5 table creation + `MATCH` query verification**, transactional partial-stream checkpointing and crash recovery, atomic TOML writes).
- Provider contract tests using deterministic mock HTTP servers (`wiremock`).
- **Real Lemonade integration verification** (starting M2): mocked tests are necessary for CI determinism but NEVER sufficient proof of real Lemonade compatibility.

Standard verification commands *(M1+)*:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

Document any skipped or environment-gated test (e.g., live Lemonade server tests when `LEMONADE_TEST_URL` is unset) explicitly in test output and handoff notes.

## 9. Known Limitations & Open Risks

- Local `lemond` `2026.42.1` is installed on the development host (`localhost:13305`, `/v1` prefix and M2/M4 endpoints `/v1/health`, `/v1/models?show_all=true`, `/v1/models/{id}/options`, `/v1/pull`, `/v1/delete`, `/v1/downloads`, `/v1/downloads/control`, `/v1/system-info`, `/v1/system-stats`, `/v1/stats`, `/v1/chat/completions` verified live against `lemond` `2026.42.1`).
- Native colour emoji rendering is now handled off the UI thread via `fastframe-emoji` (`EmojiPlugin` + platform emoji font discovery), superseding the earlier `egui` monochrome-only emoji `▯` limitation.
- Project name `kestrel` remains provisional.
