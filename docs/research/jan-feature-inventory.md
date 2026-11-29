# M0 Research: Jan AI Feature Inventory, Lemonade API & Craft Anything Methodology

**Date:** 2026-11-29  
**Primary Sources Inspected:**
- Local upstream clone of Jan AI (`janhq/jan`, `main` branch) at `/home/heus/Work/jan` (inspected strictly for observable product behavior, UI routes, workflows, and data concepts; zero source code copied).
- Lemonade Server documentation & repository (`lemonade-sdk/lemonade`, `lemonade-server.ai/docs`).
- Craft Anything documentation & repository (`storytold/craft-anything`, `AGENTS.md`, `docs/ROADMAP.md`).

**Product Scope Decision:** Lean core inspired by classic Jan AI — daily-driver native speed with local Lemonade inference and OpenAI-compatible remote providers. Heavy web-centric or experimental Jan additions (*Cowork*, *HTML Artifacts*, *Local API Server* duplication, *Claude Code launcher*, *JS runtime extensions*) are explicitly classified as **Out of Scope / Non-Goals**; *MCP*, *Tool Calling*, *Multimodal*, and *Export/Import* are deferred to **M7**.

---

## 1. Jan AI Observable Feature Inventory

Status legend:
- `Not Started (M#)` — In scope, planned for milestone `M#`.
- `Deferred (M7)` — Post-core advanced capability.
- `Out of Scope` — Confirmed in upstream Jan, intentionally excluded to protect native speed and architectural simplicity.

### 1.1 Chat & Conversation Management

| Feature | Description | User Workflow | Expected Behavior | Dependencies | Priority | Acceptance Criteria | Evidence / Reference | Status |
|---|---|---|---|---|---|---|---|---|
| **Conversation Sidebar & History** | Collapsible/resizable left sidebar listing conversations newest-first with quick actions. | Click **New Chat** (`Ctrl+N`), switch threads, rename, or delete a thread (or delete all). | Active thread highlights; background-streaming threads show a live spinner; switching threads never drops an active stream. | `kestrel-storage`, `kestrel-core`, `kestrel-ui` | **P0** | Creating, renaming, switching, and deleting conversations persist across restarts with <50 ms switch latency. | `/home/heus/Work/jan/web-app/src/components/left-sidebar/NavHistory.tsx`, `containers/ThreadList.tsx` | Not Started (M3) |
| **Conversation Search** | Instant modal search (`Ctrl+K`) over conversation titles (and optionally message content). | Press `Ctrl+K`, type query, navigate results with `↑`/`↓` + `Enter`, close with `Esc`. | Filters threads incrementally without blocking UI; shows empty state on no matches. | `kestrel-storage` (SQLite FTS5), `kestrel-ui` | **P1** | Searching 1,000+ stored messages returns ranked results in <20 ms with full keyboard navigation. | `/home/heus/Work/jan/web-app/src/containers/dialogs/SearchDialog.tsx` | Not Started (M3/M6) |
| **Message Composer & Shortcuts** | Auto-growing multiline input with keyboard submit and prompt recall. | Type prompt, press `Enter` to send (`Shift+Enter` for newline), `↑`/`↓` at boundary to recall recent prompt, click **Stop** (`Esc`) to cancel. | Respects IME composition; disables Send in the active thread while streaming until Stop/completion (other threads remain switchable). | `kestrel-core`, `kestrel-ui` | **P0** | Multiline entry, `Enter`/`Shift+Enter`, and immediate stream cancellation work reliably via keyboard and mouse. | `/home/heus/Work/jan/web-app/src/containers/ChatInput.tsx`, `lib/shortcuts/const.ts` | Not Started (M3) |
| **Streaming Token Display & Markdown** | Incremental token rendering with CommonMark/GFM formatting and syntax-highlighted code blocks. | Send prompt → watch response stream smoothly → copy code block or full message. | Smooth incremental rendering without re-parsing entire history; auto-scroll follows bottom unless user scrolls up (sticky scroll with jump-to-bottom button). | `kestrel-providers` (SSE), `kestrel-ui` (cached Markdown) | **P0** | Streaming at >80 tok/s maintains <16 ms UI frame time; code blocks display language header and one-click Copy button. | `/home/heus/Work/jan/web-app/src/containers/MessageItem.tsx`, `containers/RenderMarkdown.tsx` | Not Started (M3) |
| **Reasoning / Thinking Blocks** | Collapsible display for reasoning-capable models (`reasoning_content` / `<think>` tokens). | Model emits reasoning tokens → collapsible "Thinking…" / "Thought for Xs" block renders above final answer. | Streams visibly while active, auto-collapses when final answer starts, stays expandable on click. | `kestrel-providers`, `kestrel-ui` | **P1** | Reasoning tokens from local/remote reasoning models render in a collapsible block distinct from final output. | `/home/heus/Work/jan/web-app/src/containers/message/ChainOfThoughtGroup.tsx` | Not Started (M3/M6) |
| **Message Actions (Copy, Edit, Regenerate, Delete, Continue)** | Per-message hover/focus action bar. | Hover/focus message → Copy text, Edit user prompt (forks sibling branch & re-runs) or Edit assistant text (forks sibling without re-running), Regenerate last assistant reply (forks sibling), Delete message (removes downstream subtree after confirm), or Continue stopped reply (capability-gated to prefill-capable providers like Lemonade). | Stopped partial responses persist (`status=stopped`); sibling branches persist via `parent_id` + `active_leaf_message_id` from M3 so M6 adds switcher UI without rewrite. | `kestrel-core`, `kestrel-storage` | **P0** | Copy writes clipboard; Edit/Regenerate persist sibling branches; Delete cascades cleanly; Continue resumes stopped local replies; all survive restart. | `/home/heus/Work/jan/web-app/src/containers/MessageItem.tsx`, `routes/threads/$threadId.tsx` | Not Started (M3) |
| **Conversation Auto-Titling** | Automatic initial title for new conversations. | Send first user message in a new conversation. | Deterministically derives title by cleanly truncating the first user prompt (≤60 chars, single-line); always editable manually; zero extra LLM calls. | `kestrel-core`, `kestrel-storage` | **P0** | New conversations get an instant readable title without triggering secondary inference or token cost. | User design decision (M0 review) | Not Started (M3) |
| **Message Branching / Versioning** | Non-destructive sibling versions (`< 1/2 >`) when editing or regenerating. | Edit a past user message or regenerate → switch between sibling versions with `<` / `>`. | Tree-structured `parent_message_id` in SQLite preserves alternate branches without data loss. | `kestrel-storage`, `kestrel-core` | **P2** | Schema supports `parent_id` from M1; UI version switcher ships in M6 once core chat is solid. | `/home/heus/Work/jan/web-app/src/lib/message-branching.ts` | Not Started (M6) |
| **Token Speed & Context Usage Indicator** | Throughput (`tok/s`, prompt/completion tokens) and context window fill gauge. | Inspect footer of completed assistant message and composer context indicator. | Shows generation speed and token count when provided by Lemonade (`/v1/stats` or SSE `usage`) or remote APIs; warns when context nears limit. | `kestrel-providers`, `kestrel-ui` | **P1** | Accurate `tok/s` and token counts appear after Lemonade completion without inventing numbers when absent. | `/home/heus/Work/jan/web-app/src/containers/TokenSpeedIndicator.tsx`, `components/TokenCounter.tsx` | Not Started (M3/M6) |
| **Temporary / Ephemeral Chat** | Unsaved scratchpad conversation excluded from history and SQLite. | Start temporary chat → converse → close window/switch away. | Never writes thread or messages to SQLite; clearly badged in header. | `kestrel-core`, `kestrel-ui` | **P2** | Zero database rows created for temporary chats. | `/home/heus/Work/jan/web-app/src/services/threads/default.ts` | Not Started (M6) |

### 1.2 Models & Local Inference (Lemonade)

| Feature | Description | User Workflow | Expected Behavior | Dependencies | Priority | Acceptance Criteria | Evidence / Reference | Status |
|---|---|---|---|---|---|---|---|---|
| **Composer Model Selector** | Quick searchable dropdown inside chat to select active provider + model. | Open model picker → search → select local or remote model. | Groups local Lemonade models first; shows loaded badge; selecting an unloaded local model sets the target without immediately loading (loads lazily on Send or explicit Load). | `kestrel-core`, `kestrel-providers` | **P0** | Switching models updates active conversation target and reflects real loaded state from Lemonade `/v1/health`. | `/home/heus/Work/jan/web-app/src/containers/ComposerModelPicker.tsx` | Not Started (M2/M3) |
| **Model Discovery & Catalog** | Browse available and installed models exposed by Lemonade. | Open Models view → search/filter by Installed vs Available → inspect metadata (size, recipe, labels, checkpoint). | Queries `GET /v1/models?show_all=true`; distinguishes downloaded vs available models accurately. | `kestrel-providers` (`LemonadeProvider`) | **P0** | Displays live Lemonade model catalog with size, recipe, download state, and active load state. | `/home/heus/Work/jan/web-app/src/routes/hub/index.tsx`; Lemonade `GET /v1/models?show_all=true` | Not Started (M4) |
| **Model Download & Deletion** | Pull new models from Lemonade registry (or custom checkpoint) with live progress and cancellation; delete local models. | Click **Download** → watch progress bar/bytes → cancel if needed; click **Delete** with confirmation. | Streams SSE progress via `POST /v1/pull` (`stream: true`) and integrates `/v1/downloads*` where supported; supports cancellation; deletes via `POST /v1/delete` after explicit user confirmation. | `kestrel-providers`, `kestrel-core` | **P0** | Downloading a model reports live progress without blocking UI, handles errors cleanly, and refreshes installed list on completion. | `/home/heus/Work/jan/web-app/src/containers/DownloadManegement.tsx`; Lemonade `POST /v1/pull`, `POST /v1/delete`, `/v1/downloads*` | Not Started (M4) |
| **Model Load / Unload Lifecycle** | Explicit memory control over local models. | Click **Load** or **Unload** on a model row (or auto-load on first message). | Calls `POST /v1/load` / `POST /v1/unload`; syncs with `GET /v1/health` (`all_models_loaded`); uses configurable server-aware `ModelLoadPolicy` with failed-switch recovery. | `kestrel-providers` (`ModelLifecycle`) | **P0** | Real local model loads into Lemonade, streams tokens, and unloads cleanly freeing VRAM/RAM. | `/home/heus/Work/jan/web-app/src/routes/settings/providers/$providerName.tsx`; Lemonade `POST /v1/load`, `POST /v1/unload` | Not Started (M2) |
| **Per-Model Inference & llama.cpp Config** | Configure supported Lemonade/llama.cpp options per model (`ctx_size`, `llamacpp_backend`, `llamacpp_device`, `llamacpp_args`, durable sampling defaults). | Open Model Settings → pick backend (only server-reported open backend IDs from `/v1/system-info`) and context size → save (and click Reload to apply if already loaded). | Queries `/v1/system-info` and preserves open backend/tier IDs without a closed enum; persists recipe options via `POST /v1/models/{id}/options` and durable sampling defaults in `model_user_settings`. | `kestrel-providers`, `kestrel-storage` | **P1** | Only server-reported backends are selectable; unknown future backend IDs are preserved; saved options persist and apply on reload. | `/home/heus/Work/jan/web-app/src/containers/ModelSetting.tsx`; Lemonade `server_spec` | Not Started (M4) |
| **Sampling Parameter Controls** | Per-chat / per-assistant sampling controls (`temperature`, `top_p`, `top_k`, `min_p`, `max_tokens`, penalties). | Open Parameters drawer/popover → adjust sliders → reset to defaults. | Resolves dynamically via `Conversation > Assistant > Per-model > App Default`; omits non-standard samplers when target model's `ModelCapabilities::supports_extended_samplers != Supported`. | `kestrel-core`, `kestrel-ui` | **P1** | Sampling overrides visibly affect outgoing completion payloads and persist with thread/assistant. | `/home/heus/Work/jan/web-app/src/containers/SamplerPopover.tsx`, `lib/predefinedParams.ts` | Not Started (M3/M4) |

### 1.3 Assistants, Providers, Hardware & Settings

| Feature | Description | User Workflow | Expected Behavior | Dependencies | Priority | Acceptance Criteria | Evidence / Reference | Status |
|---|---|---|---|---|---|---|---|---|
| **System Prompts & Assistant Profiles** | Configure per-conversation system prompt (M3) and reusable named Assistant profiles with instructions + default sampler settings (M6/M7). | Edit system prompt in chat settings or create/select an Assistant in Settings → Assistants. | Injects system message at request time; deleting an assistant does not break historical threads. | `kestrel-storage`, `kestrel-core` | **P0 (prompt) / P2 (profiles)** | System prompt persists per conversation and is sent as first `system` message to provider. | `/home/heus/Work/jan/web-app/src/routes/settings/assistant.tsx`, `components/AssistantsMenu.tsx` | Not Started (M3 / M7) |
| **Lemonade Connection & Server Guidance** | Configure Lemonade base URL, prefix (default `/v1`), optional API key, connection status, and startup/shutdown guidance. | Open Providers → Lemonade → inspect status, test connection, view copyable start/stop guidance (`lemonade-server serve`). | Never spawns silent duplicate servers and does not invoke remote `/internal/shutdown` RPC; degrades gracefully when Lemonade is absent so remote providers still work. | `kestrel-providers`, `kestrel-storage` | **P0** | App launches cleanly without Lemonade installed, displays actionable setup/start/stop guidance, and reconnects cleanly when server comes up. | User spec §6; Lemonade `GET /v1/health` | Not Started (M2) |
| **Generic OpenAI-Compatible Providers** | Add/edit/enable/disable remote or local OpenAI-compatible endpoints (OpenAI, OpenRouter, Groq, Mistral, vLLM, Ollama, custom URL). | Open Providers → Add Provider → set Name, Base URL, API Key (keyring, `env:VAR_NAME`, or session-only) → Test Connection → Refresh Models. | Strictly zero plaintext secrets on disk; HTTPS by default for non-loopback hosts with explicit confirmation before plain HTTP credentials; tests `/models`; omits unsupported per-model samplers; streams `/chat/completions` SSE. | `kestrel-providers`, `kestrel-storage` | **P1** | User can add a custom OpenAI-compatible endpoint, verify connectivity, list models, and stream a chat response with zero secrets on disk. | `/home/heus/Work/jan/web-app/src/routes/settings/providers/$providerName.tsx` | Not Started (M5) |
| **Hardware & Resource Status** | Display host CPU/RAM and Lemonade-reported GPU/VRAM/open backend availability. | Open Settings → Hardware (or lightweight status indicator). | Pulls static hardware/recipe/backend capabilities from Lemonade `GET /v1/system-info` and visible-only telemetry from `GET /v1/system-stats` (plus minimal local OS fallback when Lemonade offline). **Zero background polling when Hardware view is closed.** | `kestrel-providers`, `kestrel-core` | **P1** | Displays accurate CPU, RAM, GPU, VRAM, and open server-advertised backends without burning idle CPU. | `/home/heus/Work/jan/web-app/src/routes/settings/hardware.tsx`, `system-monitor.tsx`; Lemonade `system-info`, `system-stats` | Not Started (M4) |
| **Core Application Settings** | General (read-only data path + Open Folder, log folder, Reset Settings for `settings.toml` only), Appearance (theme Dark/Light/System, font scale, accent, show token speed), Inference defaults, Providers, Storage, Hardware, Shortcuts reference, Advanced (timeouts, `auto_unload_on_switch`, log level). | Open Settings (`Ctrl+,`) → adjust preferences → changes apply immediately and persist in versioned TOML. | Atomic TOML writes; `--data-dir` CLI flag controls custom path; Reset Settings restores `settings.toml` defaults without wiping conversations. | `kestrel-storage`, `kestrel-ui` | **P0 (base) / P1 (full)** | Settings survive restarts, migrate cleanly across schema versions, and Reset Settings leaves conversations intact. | `/home/heus/Work/jan/web-app/src/routes/settings/{general,interface,hardware,shortcuts}.tsx` | Not Started (M1/M6) |
| **Error, Loading & Recovery States** | Explicit non-blocking states for model loading, server offline, OOM/context limit errors, network timeouts, and partial stream recovery. | Disconnect provider mid-stream or exceed context → see clear actionable error + retry/reload options; zero lost user data. | User prompt and partial assistant output remain persisted in SQLite; errors expose copyable diagnostics. | `kestrel-core`, `kestrel-storage`, `kestrel-ui` | **P0** | Provider crash or network drop mid-stream never corrupts or loses conversation history. | `/home/heus/Work/jan/web-app/src/routes/threads/$threadId.tsx` | Not Started (M2/M3) |

### 1.4 Deferred Capabilities (M7)

| Feature | Description | Upstream Jan Evidence | Target |
|---|---|---|---|
| **Multimodal & Image/File Attachments** | Attach images (vision models) and documents stored on filesystem with SQLite metadata links. | `routes/settings/attachments.tsx`, `ChatInput.tsx` | M7 |
| **MCP Client & Tool Calling** | Connect to MCP servers, render tool calls/results, and require user approval for sensitive tools. | `routes/settings/mcp-servers.tsx`, `ToolApprovalDialog` | M7 |
| **Conversation Export / Import** | Export threads to Markdown/JSON and import backups via trait-based exporters. | Core portability goal | M7 |
| **Full Assistant Profiles & Templates** | Rich assistant library with avatars, descriptions, and per-assistant defaults. | `routes/settings/assistant.tsx` | M7 |
| **Native Extension/Plugin Hooks** | Strictly scoped Rust/external extension points if concretely needed after M6. | `routes/settings/extensions/` | M7 (evaluate) |

### 1.5 Explicit Non-Goals (Out of Scope)

Confirmed present in upstream Jan AI (`/home/heus/Work/jan`), intentionally excluded to preserve native speed, small footprint, and clear architectural boundaries:
- **Bundled `llama.cpp` / MLX binary distribution & process management:** Delegated cleanly to Lemonade Server (avoids duplicating backend compilation, GPU driver matrices, and binary updates).
- **Embedded Local API Server (`localhost:1337`):** Redundant with Lemonade Server, which already exposes an OpenAI-compatible HTTP API.
- **Cowork agent workspace, Memories/Skills sandbox, and Claude Code launcher:** Heavy agentic shell product separate from a fast desktop AI chat client (`routes/cowork/*`, `routes/settings/claude-code.tsx`).
- **Interactive HTML/SVG Artifacts WebView preview:** Would re-introduce a web browser engine, directly violating the native-speed goal (`routes/artifacts.tsx`, `components/HtmlArtifact.tsx`).
- **Runtime JavaScript/npm Extension Host:** Requires embedding a JS runtime; incompatible with the pure-Rust native architecture (`extensions/`, `routes/settings/extensions/`).
- **Projects / RAG Vector DB subsystem:** Excluded from core scope (Option 1); may only be revisited post-M7 if users request it.
- **Telemetry / PostHog analytics:** Zero analytics or background phone-home telemetry (`routes/settings/privacy.tsx`).

---

## 2. Lemonade Server API & `llama.cpp` Findings

### 2.1 Confirmed API Surface (from `lemonade-sdk/lemonade` & `lemonade-server.ai/docs`)

- **Default server address:** `http://127.0.0.1:13305`.
- **Route prefix policy (revised post-M0 review):** Current official Lemonade Server documentation references native endpoints under **`/v1/*`** (`/v1/health`, `/v1/load`, `/v1/unload`, `/v1/pull`, `/v1/delete`, `/v1/models`, `/v1/system-info`, `/v1/system-stats`, `/v1/stats`, `/v1/downloads`, `/v1/downloads/control`, `/v1/chat/completions`), while some alternate docs/versions expose `/api/v1/*`. Kestrel MUST NOT hardcode `/api/v1` as canonical without live verification: default to **`/v1`**, keep both base URL and API prefix configurable, and verify actual routes against the installed Lemonade version at the start of M2.
- **Authentication:** Optional `Authorization: Bearer <LEMONADE_API_KEY>`.

| Endpoint (Default Prefix `/v1`) | Method | Purpose | Key Confirmed Request / Response Fields |
|---|---|---|---|
| `/v1/health` | `GET` | Server readiness & loaded models | Response: `status`, `version`, `all_models_loaded[]` (`model_name`, `recipe`, `type`, `device`, `residency_class`, `slot_pool`, `launch_command`), `pinned_models[]`, plus server residency/slot limits (`max_loaded_models` / `auto_evict` where exposed). |
| `/v1/system-info` | `GET` | Static hardware + open recipe/backend discovery | Response: `os`, `processor`, `system_ram_gb`, `models_dir`, `model_storage{free_bytes,total_bytes}`, `devices[]`, and open `recipes.{recipe}.backends.{backend}` map (preserving tier, state, devices, and format metadata without a closed backend enum). |
| `/v1/system-stats` | `GET` | Live lightweight GPU/VRAM telemetry | Response: `gpu_percent`, `vram_gb`, `primary_gpu_id`, `gpus[]`. |
| `/v1/stats` | `GET` | Last inference throughput metrics | Response: `model`, `prompt_tokens`, `completion_tokens`, `total_tokens`, `prompt_eval_duration_ms`, `eval_duration_ms`, `tokens_per_second`. |
| `/v1/models` | `GET` | Model listing (`?show_all=true` for full catalog) | Default returns downloaded models; `?show_all=true` adds downloadable catalog with `checkpoint`, `recipe`, `size`, `downloaded`, `labels`. |
| `/v1/models/{id}` | `GET` | Single model metadata | Detailed model entry. |
| `/v1/pull` | `POST` | Download / register model | Body: `model_name`, optional `checkpoint`/`recipe`, `stream: true` for SSE download progress updates. |
| `/v1/downloads` | `GET` | Inspect active/queued downloads | Additional current Lemonade endpoint useful for download tracking in M4 (verify exact schema live in M2). |
| `/v1/downloads/control` | `POST` | Control active downloads (pause/resume/cancel) | Additional current Lemonade endpoint useful for download queue control in M4 (verify exact schema live in M2). |
| `/v1/load` | `POST` | Pre-load model with optional overrides | Body: `model_name`, optional `ctx_size` (`-1` = auto), `llamacpp_backend` (open string), `llamacpp_device`, `llamacpp_args`, `merge_args`, `save_options`. |
| `/v1/models/{id}/options` | `POST` | Save per-model recipe options without loading | Persists options to Lemonade's `recipe_options.json`; `null` resets field. |
| `/v1/unload` | `POST` | Unload model(s) from memory | Body: optional `model_name` (empty unloads all). |
| `/v1/delete` | `POST` | Remove local model files (unloads first if active) | Body: `model_name` (and confirmation flag where required). |
| `/v1/install` / `uninstall` | `POST` | Install/remove backend runtimes | Backend framework lifecycle (evaluate UI exposure in M4). |
| `/v1/chat/completions` | `POST` | OpenAI-compatible chat inference | Standard OpenAI messages, sampling params, `stream: true` SSE deltas. |
| `/v1/docs` | `GET` | Live offline API spec | Useful for diagnostics/version verification at M2 startup. |

### 2.2 `llama.cpp` Backends, Open Identifiers & Configuration Precedence

- **Known common backends (parsed as open strings—NEVER a closed universal enum):** `vulkan`, `rocm`, `cuda`, `cpu`, `metal`, plus any future backend or tier identifier advertised by `/v1/system-info` (preserved transparently).
- **Server multi-model residency:** Lemonade exposes configurable `max_loaded_models` (default `1`) and `auto_evict`; Kestrel's client policy (`SingleActiveAutoUnload` default, `ServerManaged`, `ManualOnly`) consults live `/health` state rather than hardcoding a universal 1-model assumption.
- **Configuration precedence inside Lemonade:** Explicit `/v1/load` request fields > per-model saved `recipe_options.json` > CLI/environment server defaults > hardcoded recipe defaults.

### 2.3 Confirmed vs Unverified Assumptions (Must Verify Live in M2)

1. **Active route prefix (`/v1` vs `/api/v1` compatibility) and `/v1/downloads` + `/v1/downloads/control` schemas** on the installed Lemonade release.
2. **Exact SSE payload schema of `POST /v1/pull` (`stream: true`):** Confirm JSON field names and completion/error events from a live Lemonade server before finalizing M4 parsing.
3. **HTTP abort cancellation semantics:** Confirm whether dropping an open `reqwest` stream cleanly aborts an in-flight `llama-server` slot and `/v1/pull` download on the installed Lemonade version.
4. **Exact `GET /v1/system-info` and `GET /v1/system-stats` payloads on Linux + AMD RX 7600:** Capture live JSON fixtures including backend tier/format metadata; deserializers MUST tolerate unknown/optional fields (`#[serde(default)]`).
5. **`POST /v1/delete` confirmation field & error codes:** Confirm whether `confirm: true` is mandatory on the target Lemonade release.
6. **Per-model reasoning & assistant-prefill behavior in `/v1/chat/completions`:** Verify `delta.reasoning_content` vs `<think>` tags and verify which models/templates support assistant-prefill continuation (`ModelCapabilities::supports_assistant_prefill`).

---

## 3. Craft Anything Methodology Analysis (Adopted vs Not Adopted)

Inspected from `storytold/craft-anything` (`AGENTS.md`, `docs/ROADMAP.md`, workspace layout):

| Craft Anything Practice | Decision for Kestrel | Rationale |
|---|---|---|
| **`STUDY → BUILD → CHECK → REFINE` loop** | **Adopted** | Prevents speculative UI/abstractions; every milestone starts from verified API/UX behavior and ends with real verification. |
| **Headless-first core + thin `egui` consumer** | **Adopted** | Keeps UI thread fast, enables fast `cargo test` coverage without display servers, and leaves the door open to future CLI/MCP frontends. |
| **Strict workspace layering & `unsafe_code = "forbid"`** | **Adopted** | Enforces separation of concerns and memory safety with zero runtime cost. |
| **Operational `AGENTS.md` + structured `ROADMAP.md`** | **Adopted** | Keeps architectural invariants and milestone progress durable across sessions. |
| **Live target verification (no mocks-only sign-off)** | **Adopted** | Directly matches M2's requirement to prove real Lemonade model loading and streaming. |
| **Unified `ToolSpec` / `clean_room.rs` / `headless_parity.rs` across GUI+CLI+MCP** | **Not Adopted** | Specific to Craft Anything's reverse-engineering engine; Kestrel only ships a desktop app in M1–M6, so forcing CLI/MCP parity tables on day 1 is unnecessary overhead. |
| **12+ hyper-granular crates + custom `xtask` lock/layer checker from day 1** | **Not Adopted** | Over-engineered for a 5-crate workspace; Cargo's own dependency graph enforces DAG direction, and a lightweight `xtask` can be added later only if crate count grows past ~8. |
| **WebAssembly (`apps/web`) viewer target** | **Not Adopted** | Kestrel is explicitly a native desktop application built to escape browser/web constraints. |
