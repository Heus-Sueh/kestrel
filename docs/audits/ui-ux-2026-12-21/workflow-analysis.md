# Workflow Analysis

Evaluation of Kestrel's six primary user workflows based on source inspection and live session evidence.

## 1. Daily Chat (New Chat → Stream → Follow-up → Search)
- **Starting point:** `New Chat` (`Ctrl+N`) or `Ctrl+K` Quick Search.
- **Strengths:** Clean distraction-free composer, lazy model selector, zero-layout-shift hover/focus action strip (`Copy` / `Edit` / `Regenerate` / `⋯`), temporary chat clearly marked, incremental Markdown + code copy, reliable stop (`Esc`).
- **Friction & gaps:**
  - `Background Jobs (1)` lingers in sidebar footer after jobs complete (`F-05`).
  - Destructive `DeleteMemory` inline button in chat lacks confirmation (`F-04`).
  - Midpoint `·` strings in status pills (`F-11`).

## 2. Deep Research (`/research <topic>`)
- **Starting point:** `/research <topic>` in composer (or bare `/research` to switch harness).
- **Strengths:** Single upfront runtime-driven approval modal displaying exact budget (no per-URL spam), honest `Failed` state with real `429` error when search fails, `Dismiss` button, orphan terminal runs hidden on restart (`2b789a6`), serialized local GPU locking.
- **Friction & gaps:**
  - `Export MD / JSON / PDF` writes to a bare relative filename in process CWD (`F-01`).
  - No UI to configure `EXA_API_KEY`, `TAVILY_API_KEY`, or `KESTREL_SEARXNG_URL` when Exa free tier rate-limits (`F-13`).
  - `Open report` displays raw Markdown syntax instead of rendered Markdown (`F-14`).

## 3. Learn Mode (Create Notebook → Attach Source → Study → Master)
- **Starting point:** Sidebar `Learn` → `Learn Home` → Create notebook with source picker.
- **Strengths:** Streamlined 3-tab right panel (`Guia` / `Flashcards` / `Quiz`), auto-generates Study Pack on open when sources are attached (`36eef9a`), read-only `learn__retrieve_sources` auto-approved in `Approve for Me` (`484adf6`), UTF-8-safe citations, completion card `"Trilha concluída!"` with next actions, isolated hidden notebook conversations (`2b789a6`).
- **Friction & gaps:**
  - Mixed PT-BR copy inside an otherwise English app shell (`F-02`).
  - Legacy `learn_panel.rs` still mounted in `agent_panel.rs:70`, creating two divergent Learn surfaces (`F-03`).

## 4. Projects & Workspace Coding/Work Agent
- **Starting point:** Sidebar `Projects` → Open project (active project pill in sidebar & chat header) → Chat / Workbench (`Artifacts`/`History`/`Sources`).
- **Strengths:** Clear active project indicator, single-row project cards with `⋯` menu, approval-gated edits with staged diff review, sandboxed read-only previews.
- **Friction & gaps:**
  - `Library → Tools` vs `Settings → Tools` overlap (`F-03`).
  - Unnecessary technical terms (`5 atomic DAG mutations`) in `workspace_view.rs:368` (`F-12`).

## 5. Models, Providers & Hardware
- **Starting point:** Sidebar `Models` / `Settings → Hardware` / Footer status link.
- **Strengths:** Grouped horizontal rows, collapsed `Advanced options`, download progress bar, visible-only 5 s telemetry polling, consistent `26 px` button height.
- **Friction & gaps:**
  - `models_view.rs` (16) and `providers_view.rs` (9) still mix `egui::Button::new` with `fastframe_ui::Button` (`F-08`).
  - No Web Search provider setup alongside LLM Providers (`F-13`).

## 6. Library Management (Memory, Skills, Prompts, Assistants, Tools)
- **Starting point:** Sidebar `Library` section (Advanced Mode).
- **Strengths:** `Prompts` duplication fixed (`b61397f`), single-project selector + `Supersede` in Memory Decisions, read-only visibility for built-in skills in Advanced Mode.
- **Friction & gaps:**
  - One-click unconfirmed deletes on `Memory`, `Decision`, `Skill`, and `Prompt Template` (`F-04`).
  - Leftover dead `SkillsViewTab` state (`F-10`).
