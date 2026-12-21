# Open WebUI–Inspired Workspace, Chat & Project UX/UI Redesign

**Status:** Phase A (Research & Architecture) + Phase B (HTML/CSS Prototype) — **awaiting design approval before native `egui` implementation.**  
**Scope:** UX/UI architecture and native component design for Kestrel (`crates/ui-egui`), reusing existing `kestrel-core` / `kestrel-storage` / `kestrel-tools-*` subsystems with zero duplicate backend registries.  
**Core principle:** *Powerful by default, simple by design.*

---

## 1. Open WebUI UX Research (Official Docs Reference)

Sources consulted: Open WebUI official documentation (`docs.openwebui.com`) covering Workspace (`Models`, `Knowledge`, `Prompts`, `Skills`, `Tools`), Chat Composer, Slash Commands, `#` References, Model Selector, Folders, Channels, Artifacts, Keyboard Shortcuts, and Citations.

### 1.1 Open WebUI → Kestrel Pattern Mapping

| # | Pattern | How it works in Open WebUI | UX problem it solves | Effectiveness & trade-offs | Adaptation for Kestrel | Backing Kestrel subsystem | Change type |
|---|---|---|---|---|---|---|---|
| 1 | **Grouped Sidebar + Collapsible Workspace** | Sidebar splits core chats/folders from a centralized `Workspace` destination (`Models`, `Knowledge`, `Prompts`, `Skills`, `Tools`). | Prevents flat, crowded top-level navigation as features grow. | Effective for power users; can overwhelm casual users if always expanded. | Keep **Simple Mode** ultra-clean (`Chat`, `Projects`, `Search`, `Activity` + `Chats` list + `Settings`). Place `Workspace` (`Assistants & Models`, `Knowledge`, `Skills`, `Prompts`, `Tools`, `Specialization`) in a collapsible group defaulting to collapsed in Simple Mode and expanded in Advanced Mode. | `sidebar.rs`, `AppSettings::advanced_mode` | UI only |
| 2 | **Custom Models / Persona Presets** | `Workspace > Models` wraps any base model with system prompt, params, Knowledge, Tools, and Skills as a selectable preset card. | Users stop rebuilding prompts and attachments on every chat. | Very effective; risk is users confusing presets with fine-tuned weights. | Unify into **Assistants & Models** with two clear tabs (`Assistants` vs `Base Models`) and an explicit inline notice distinguishing a *reusable preset* from *base model weights / specialization*. | `assistants_view.rs`, `models_view.rs`, `AssistantProfile`, M4/M10.5 Runtime Controller | UI + minor view-model fields (tags, icon, version history display) |
| 3 | **Knowledge Collections (RAG)** | `Workspace > Knowledge` manages persistent collections of documents with upload, indexing, and attachment to models/chats. | Eliminates re-uploading the same PDFs/docs across threads. | Great mental model; weak when indexing state or chunk errors are opaque. | Surface real indexing/embedding status (FTS5 + Vector RRF), source provenance, preview, and reindex actions directly over M8/M10.6 `VectorStore` + M11 document ingestion. | `crates/core/src/retrieval/`, `crates/tools-work/`, SQLite `v8`/`v10` | UI + read-only status projection |
| 4 | **Reusable Prompts via `/`** | `Workspace > Prompts` stores templates with dynamic input variables (`text`, `select`, `date`) and version history; invoked via `/slug` in composer. | Eliminates copy-pasting complex prompts and standardizes workflows. | High leverage; needs clean inline variable forms before sending. | Promote **Prompt Templates** out of `SkillsViewTab` into a dedicated Workspace **Prompts** library with categories, favorites, preview, and `/` composer picker + variable form popover. | M9 `PromptTemplateRecord`, `skills_view.rs` | UI reorganization + `/` picker |
| 5 | **Skills Playbooks via `$`** | `Workspace > Skills` stores Markdown behavioral playbooks toggled manually or referenced inline with `$`. | Separates *how to do work* (instructions) from *what can execute* (tools). | Very clean conceptual separation; avoids bloating system prompts. | Dedicated **Skills** library over M9 `SkillRegistry` + Task 96410 unified Work Skills metadata (`formats`, `tools`, `operations`, `harness_ids`), with `$` composer invocation and progressive disclosure of metadata. | M9 `SkillRegistry`, `small_model/skill_registry.rs`, `harness.rs` | UI + `$` trigger migration |
| 6 | **Tools Management** | `Workspace > Tools` centralizes custom scripts/MCP/OpenAPI integrations with schema visibility and enable/disable toggles. | Makes capabilities discoverable instead of burying them in System Settings. | Clear in Workspace; risky if users can't see *permission impact* before enabling. | Promote **Tools** out of `Settings → Tools` into `Workspace > Tools`, showing source (`Built-in`, `MCP`, `Connector`), permission category (`Read/Create/Modify/Execute/Delete/External`), input schema inspector, and controlled test runner. | `ToolRegistry`, MCP client, `PermissionManager` (Task 74629) | UI reorganization + read-only inspector |
| 7 | **Contextual Composer Triggers** | Typing `/` (prompts), `#` (knowledge/files/URLs), `$` (skills) attaches context inline as chips; `+` houses secondary toggles. | Keeps the composer calm while making rich context 1 keystroke away. | Fast for repeat users; triggers must be discoverable via compact buttons/hints. | Composer hosts compact **Model/Assistant selector**, **compact icon-only toolbar** (`Attach`, `Search`, `Plan`, `Harness`, `Approval Mode`, `+`), and inline autocomplete for `@` (resources), `/` (prompts), `$` (skills). Selected items render as removable chips with no raw ULIDs. | `chat_view.rs`, `ResourceRegistry` (58321), `SkillRegistry` | UI + trigger parser update (see §4.2) |
| 8 | **Model Selector with Presets** | Single searchable picker combines base models and custom model presets; supports quick switching and status feedback. | Reduces header clutter and keeps model choice next to the prompt. | Effective; Open WebUI's dual header/composer can confuse state. | Single source of truth in the **composer's immediate context** (removing duplicate header picker clutter when desired, while keeping conversation title + contextual panel toggle in header). Clearly distinguish `Loaded`, `Installed`, `Loading`, `Downloadable`, and `Unavailable`, plus Assistant presets. | `models_view.rs`, `ActiveChat`, M10.5 `ManagedLemonadeRuntime` | UI consolidation |
| 9 | **Side Artifacts / Contextual Panel** | Side panel renders generated HTML/SVG/code beside chat with version selector and close/reopen. | Lets users inspect and iterate on artifacts without losing chat scroll position. | High value; Open WebUI lacks unified diff review + project file tree + task timeline. | Evolve `agent_panel.rs` into a unified **resizable tabbed contextual panel** supporting `Activity`, `Files`, `Artifacts`, `Sources`, `Knowledge`, `Code Editor`, `Diff Review`, `Task Details`, `History`, and `Preview`. Diff Review stays inside the Workspace Code Editor (never back in composer). | `agent_panel.rs`, `diff_editor.rs`, `resource_view.rs`, M11 artifacts | UI extension |
| 10 | **Folders & Context Organization** | Folders group chats and resources neatly in the sidebar and can share context. | Prevents flat chat history chaos. | Good for grouping; lacks structured tasks, files, and job views. | Elevate M8 **Projects** into full 7-tab workspaces (`Overview`, `Chats`, `Files`, `Tasks`, `Knowledge`, `Artifacts`, `History`), showing tabs only when meaningful. Preserve strict project isolation. | `projects_view.rs`, M8 Projects/Sessions, M11 `project_file_versions`, DAG `ExecutionPlan` | UI upgrade |
| 11 | **Command Palette (`Ctrl+K`)** | Keyboard overlay searches chats, quick actions, and shortcuts globally. | Cuts navigation hops across dense workspaces. | Essential for keyboard-first desktop UX. | Expand `search_modal.rs` from 6 static actions + FTS5 chats into a categorized fuzzy **Search & Command Palette** covering conversations, projects, assistants, models, knowledge, documents, skills, prompts, tools, artifacts, settings, and actions. | `search_modal.rs`, SQLite FTS5, in-memory UI catalogs | UI + query aggregation |
| 12 | **Citations & Provenance** | Inline citation chips link generated claims directly back to source chunks/pages/URLs. | Builds trust and makes hallucination checking effortless. | Critical for Work & Research harnesses. | Reuse M10.6a/M11 `MessageResourceReference` chips opening directly into the contextual `Sources` / `Preview` panel with page/sheet/slide or URL trust badges (`External / Untrusted`). | `resource_view.rs`, `TrustSource`, M11 provenance | UI refinement |
| 13 | **Empty / Error / Loading States & History** | Version switching on artifacts/prompts; guided empty cards. | Reduces fear of losing edits and eliminates blank-screen confusion. | Open WebUI occasionally hides granular runtime errors. | Define explicit 9-state matrix per major screen (`Initial`, `Empty`, `Loading`, `Success`, `Error`, `Disabled`, `Permission Denied`, `Unavailable`, `Recovery`). | All views + `fastframe-ui` (`Empty`, `Alert`, `Dialog`) | Design standard + UI |
| 14 | **Multi-user Channels** | Real-time team channels with `@model` tagging. | Multi-human collaboration. | **Not applicable** to Kestrel's single-user local-first desktop model. | Explicitly **out of scope** (keep Kestrel local-first without multi-user account/channel complexity). | — | Intentionally skipped |

---

## 2. Current Kestrel UI Audit (Verified Against Codebase)

Audited files in `/home/heus/Work/kestrel/crates/ui-egui/src/`:

| Module | Current State | Verified UX Issues / Redundancies |
|---|---|---|
| `sidebar.rs` (732 lines) | Flat list: `New Chat`, `Temporary Chat`, `Search`, `Projects`, `Assistants`, `Skills`, `Models`, conditional `Providers`, `Settings`, then `Chats`. | **1.** No grouping between Global, Workspace, and System. **2.** No top-level `Activity` entry (jobs/agent runs only visible inside chat or side rail). **3.** `Knowledge`, `Prompts`, `Tools`, `Specialization` have no Workspace homes. **4.** `Providers` appears only as a flat item when `advanced_mode` is on. |
| `chat_view.rs` (4,068 lines) | Model selector sits in header; composer bottom bar recently converted to compact icon-only controls (`Paperclip`, `Globe`, `Lightbulb`, `Harness`, `ApprovalMode`). `@` triggers Skills. | **1.** Header holds model choice instead of composer context. **2.** `@` collides with the desired resource-reference model (`@` files/projects/knowledge, `$` skills, `/` prompts). **3.** Message actions lack a clean overflow menu for secondary actions (`Fork`, `Reference`, `View execution details`). **4.** File is very large (4k+ lines) and mixes toolbar, streaming, header, and tabs. |
| `assistants_view.rs` (417 lines) | Simple card list + basic inline editor (name, system prompt, default model, sampler preset). | **1.** Disconnected from `Models` (users juggle two separate tabs). **2.** No tags, icons, search/filter, duplicate, import/export, Knowledge/Skills/Tools associations, Evaluation summary, or config version history. **3.** No explicit disclaimer distinguishing *Assistant preset* from *base model weights*. |
| `models_view.rs` (1,436 lines) | Full M4 catalog (`Installed` / `Loaded` / `Available`), HF GGUF install, pull progress, Options Drawer. | Rich backend capability already works, but visually disconnected from `Assistants` presets and uses slightly different button/card styling than `assistants_view.rs` and `skills_view.rs`. |
| `skills_view.rs` (684 lines) | Combines `Agent Skills (SKILL.md)` AND `Prompt Templates` under `SkillsViewTab`. | **1.** Prompts feel buried inside Skills. **2.** Missing Workspace-consistent search/filter bar, metadata badges from Task 96410 (`formats`, `harness_ids`, `operations`), and clear empty/recovery states. |
| `tools_view.rs` (430 lines) | Lives inside `Settings → Tools`; manages stdio MCP servers only. | **1.** Hides built-in Coding/Work/Web/Task tools completely. **2.** No schema inspector, permission-category tags, controlled test view, or Skill/Assistant cross-links. |
| `projects_view.rs` (1,148 lines) | Simplified project creation + M11 `ProjectWorkbenchTab` (`Chat`, `Artifacts`, `History`, `Sources`). | Missing unified **Overview** dashboard, dedicated **Chats** list, **Files** browser, **Tasks** (DAG `ExecutionPlan` + background jobs), and **Knowledge** tab. |
| `agent_panel.rs` (1,189 lines) | Resizable side panel with 2 segmented tabs: `Activity` and `Files` (with `diff_editor.rs` & preview embedded inside `Files`). | **1.** Only 2 fixed tabs; no multi-resource tab strip (`Preview`, `Sources`, `Knowledge`, `Artifacts`, `Code Editor`, `Diff Review`, `Task Details`, `History`). **2.** Opening an artifact from chat jumps into `Files` instead of opening a dedicated contextual tab. |
| `search_modal.rs` (430 lines) | `Ctrl+K` modal with 6 hardcoded actions + FTS5 conversation hits. | Cannot search Projects, Assistants, Models, Knowledge, Documents, Skills, Prompts, Tools, Artifacts, or Settings. |
| `activity_view.rs` (797 lines) | Clean reusable `render_activity_card` component (`Compact` + expandable timeline). | Used inside Chat & Agent Panel, but lacks a dedicated global `Activity` view consolidating running/completed agent tasks, background jobs, and pending approvals. |
| `theme.rs` (549 lines) | **Obsidian Dark** (`#121212` / `#171717` / `#1E1E1E` / `#B84E34` terracotta) & **Warm Neutral Light** (`#FFFFFF` / `#F5F5F4` / `#B0442A`). Inter + JetBrains Mono + Lucide SVGs. | Palette & WCAG 2.2 AA contrast tokens are already strong and distinctive — **preserve Kestrel's identity**; standardize card radii, button heights, spacing, and empty/error/loading states across all views. |

---

## 3. Proposed Global Navigation Architecture

Compact left sidebar organized into **3 semantic sections** + recent `Chats` list + bottom runtime status pill:

```text
Kestrel                              [◧]
────────────────────────────────────────
[ New Chat                     Ctrl+N ]
[ Search / Command Palette     Ctrl+K ]

GLOBAL
  Chat                                (active conversation or empty state)
  Projects                            (workspaces with tabs)
  Activity                            (runs, background jobs, pending approvals)

WORKSPACE                     [▾ / ▸] (collapsed by default in Simple Mode;
  Assistants & Models                 expanded in Advanced Mode)
  Knowledge
  Skills
  Prompts
  Tools
  Specialization              (advanced only / clearly labelled)

CHATS                                 (newest-first list; hover menu:
  • Quarterly report analysis          Rename · Move to Project · Delete)
  • Fix JWT skew validation
  • Temporary chat hint...

────────────────────────────────────────
SYSTEM
  Settings                     Ctrl+,
  ● Lemonade · 1 loaded               (opens Runtime & Diagnostics sheet)
```

### Simple Mode vs Advanced Mode (Progressive Disclosure)
- **Simple Mode (default):**
  - Sidebar shows `New Chat`, `Search`, `Global` (`Chat`, `Projects`, `Activity` with badge only when active/waiting), collapsed `Workspace` toggle (1 click reveals all reusable resources), `Chats`, `Settings`, and quiet runtime status pill.
  - Chat composer keeps icon-only compact controls (`Attach`, `Search`, `Plan`, `Harness`, `Approval Mode`, `+`) + Model/Assistant selector.
  - `Providers`, `Specialization`, raw DAG IDs, context-window inspector, and runtime diagnostics remain tucked away inside Settings / Advanced drawers.
- **Advanced Mode (`AppSettings::advanced_mode = true`):**
  - Expands `Workspace` section by default (including `Specialization` and `Providers` link in System).
  - Unlocks full 9-section Assistant Editor details, tool permission matrix, schema inspector, context observability breakdown, DAG inspector, and evaluation metrics.

---

## 4. Key Interaction & Syntax Decisions

### 4.1 Model & Assistant Selection in Chat
- Move primary selector into the **composer top/context bar** (single clean pill showing avatar/icon + active Assistant or Base Model + runtime status dot).
- Searchable popover groups: **Assistants (presets)**, **Recent**, **Loaded / Installed**, and **Downloadable** (clearly tagged — selecting a downloadable model offers install/load rather than silently failing).
- Chat header stays minimal: Conversation Title (inline editable) · active Project pill (when bound) · Contextual Panel toggle (tabs icon, right side).

### 4.2 Composer Resource Trigger Syntax (Compatibility Analysis)
- Current Kestrel code parses `@slug` for **Skills**.
- Open WebUI uses `/` (Prompts), `#` (Documents/Knowledge), `$` (Skills).
- **Proposed Kestrel standard:**
  - `@` — **Resources** (workspace files, projects, knowledge bases, generated artifacts, URLs).
  - `/` — **Prompt Templates & commands** (`/summarize`, `/new`, `/plan`, `/fork`, `/clear`).
  - `$` — **Skills** (`$rust-review`, `$xlsx-analysis`, `$pdf-extraction`).
- **Backward compatibility:** When migrating, keep a temporary parser fallback for legacy `@skill-slug` that matches an existing Skill ID when no file/knowledge resource shares that name, showing a non-blocking hint (`"Tip: use $slug for Skills"`).
- **Decision needed from user during prototype review:** Confirm switching Skills from `@` → `$` (freeing `@` for files/projects/knowledge).

### 4.3 Design System & Token System (Preserving Kestrel Identity)
- **Color Palette (Obsidian Dark default):**
  - Canvas `#121212` · Sidebar `#171717` · Elevated `#1E1E1E` · Input `#181818` · Subtle border `#2C2C2C` · Accent `#B84E34` (terracotta) · Semantic OK `#4ADE80`, Warn `#F5B95E`, Error `#F07878`, Info `#7DD3FC`.
- **Warm Neutral Light (toggleable):**
  - Canvas `#FFFFFF` · Sidebar `#F5F5F4` · Elevated `#FFFFFF` · Input `#F6F6F5` · Border `#E2E2DE` · Accent `#B0442A`.
- **Typography:** `Inter` (Regular 400, Medium 500, SemiBold 600) for UI and prose (`<= 76 ch` reading measure in Chat/Docs); `JetBrains Mono` for code blocks, diffs, keyboard shortcuts, and schema views.
- **Radii & Hierarchy:** Outer panels `0 px` (full-bleed native splits), Cards `12 px`, Inner controls/rows `8 px`, Chips `6 px`, Icon-only buttons `999 px` (`28x28 px` hit target).
- **Accessibility:** WCAG 2.2 AA contrast targets, `WidgetInfo` AccessKit labels on every icon-only control, visible `2 px` focus rings, status always combines icon + text (never color alone), respects `prefers-reduced-motion`.

---

## 5. Standard 9-State Matrix (Required for Every View & Reusable Component)

| State | Visual & Behavioral Rule |
|---|---|
| `Initial` | Skeleton rows or quiet placeholder copy; zero fabricated counts or fake progress. |
| `Empty` | Clear icon, 1-line explanation of what belongs here, and 1 primary CTA (`Create Assistant`, `Add Collection`, etc.). |
| `Loading` | Non-blocking spinner/progress bar (real fraction only when reported; indeterminate otherwise) + Cancel action when cancellable. |
| `Success` | Quiet toast notification or subtle inline confirmation matching the button verb (`Saved changes`, `Reindexed`). |
| `Error` | Inline alert stating *what failed* and *how to recover* (`Retry`, `Open Runtime`, `Edit Config`) without apologizing vaguely. |
| `Disabled` | Lower-opacity control + `on_disabled_hover_text` explaining *why* it's disabled and how to enable it. |
| `Permission Denied` | Clear lock/shield indicator naming the policy (`WorkspacePolicy` / `Ask for Approval`) without offering bypass paths. |
| `Unavailable` | Shows resource/model status (`Offline`, `Not installed`, `Missing folder`) with direct recovery action (`Start Runtime`, `Relocate Folder`). |
| `Recovery` | Preserves unsaved drafts and interrupted task checkpoints; offers `Resume` or `Discard` explicitly. |

---

## 6. Screen Inventory (14 Prototype Screens)

1. **Main Chat** — Minimal header, centered readable thread with rich markdown/code/tool activity/citations, composer with integrated Model/Assistant selector, `@` / `/` / `$` autocomplete popovers, removable chips, and compact icon-only toolbar.
2. **Chat with Contextual Side Panel** — Resizable right-hand tabbed panel showing multiple open resources (`Files`, `Preview`, `Sources`, `Knowledge`, `Artifacts`, `Activity`, `History`).
3. **Workspace Overview** — Unified hub summarizing Assistants & Models, Knowledge, Skills, Prompts, Tools, and Specialization with quick create & recent items.
4. **Assistants & Models Library** — Tabbed library distinguishing `Assistants` (presets with tags, model badge, linked skills/knowledge/tools, status) from `Base Models` (installed/loaded/downloadable).
5. **Assistant Editor** — All 9 expandable sections (`Identity`, `Model`, `Instructions`, `Knowledge`, `Skills`, `Tools`, `Behavior`, `Evaluation`, `History`) with explicit *preset vs model weights* banner and dirty-state save bar.
6. **Knowledge Library** — Collections, document counts, embedding/FTS5 indexing status, provenance, preview, reindex, and project/assistant associations.
7. **Skills Library** — Searchable `SKILL.md` library with category/scope/format filters, progressive metadata preview, enable/disable, and import/export.
8. **Prompt Library** — Searchable templates with categories, favorites, recent list, `{{variable}}` form preview, `/` invocation badge, and version history.
9. **Tools Library** — Unified catalog (`Built-in`, `MCP`, `Connector`) showing permission class, schema inspector, Skill/Assistant links, and controlled test panel.
10. **Project Overview** — Cohesive project workspace header + 7 adaptive tabs (`Overview`, `Chats`, `Files`, `Tasks`, `Knowledge`, `Artifacts`, `History`) with KPI strip, active sessions, recent artifacts, jobs, and pending approvals.
11. **Project Tasks** — Clean progressive checklist (`X of Y completed`) over the authoritative DAG `ExecutionPlan` + background jobs, with collapsible **Advanced / Inspector** drawer hiding raw DAG IDs/deps.
12. **Artifact Preview** — Format-aware read-only sandboxed preview (rendered doc/report/HTML/SVG/spreadsheet summary) with version selector, provenance, structural diff, and export controls.
13. **Code Editor with Diff Review** — File tree + syntax-highlighted editor + integrated per-file/per-hunk diff review (`Side-by-side` | `Inline` | `Original` | `Proposed`) with `Accept` / `Reject` actions inside the workspace.
14. **Command Palette (`Ctrl+K`)** — Fuzzy keyboard-first overlay searching Conversations, Projects, Assistants, Models, Knowledge, Documents, Skills, Prompts, Tools, Artifacts, Settings, and Actions.

---

## 7. Native Implementation Plan (Post-Approval Roadmap)

| Phase | Target Crates / Files | Dependencies | Exit Criteria |
|---|---|---|---|
| **A. Research & Spec** *(done)* | `docs/research/open-webui-workspace-redesign.md` | — | Pattern mapping, audit, syntax decision, 9-state matrix complete. |
| **B. HTML/CSS Prototype** *(current)* | `docs/implementation/prototypes/workspace-redesign-ui.html` | Phase A | All 14 interactive screens, Simple/Advanced toggle, Dark/Light toggle, keyboard navigation reviewed & approved by user. |
| **C. Native Foundation** | `crates/ui-egui/src/{components.rs, sidebar.rs, search_modal.rs, agent_panel.rs, icons.rs, theme.rs}` | User approval of Phase B | Reusable cards/rows/empty/error/loading states, grouped collapsible sidebar, global `Activity` view, expanded `Ctrl+K` palette, multi-tab contextual panel. |
| **D. Workspace Views** | `assistants_view.rs`, `models_view.rs`, `knowledge_view.rs`, `skills_view.rs`, `prompts_view.rs`, `tools_view.rs`, `workspace_view.rs` | Phase C | All 6 Workspace destinations backed by existing M4/M8/M9/M10/M10.6/M11 ports; 9-section Assistant Editor; clear preset vs weights distinction. |
| **E. Chat & Projects** | `chat_view.rs`, `projects_view.rs`, `plan_view.rs`, `resource_view.rs` | Phase D | Composer model/Assistant selector, `@`/`/`/`$` autocomplete with chips, streamlined message overflow menu, 7-tab Project Workspace. |
| **F. Integration & Validation** | `crates/ui-egui/tests/*`, full workspace verification | Phase E | 12 usability scenarios pass, AccessKit + keyboard nav verified, zero idle repaints, `fmt` + `clippy -D warnings` + `cargo test --workspace` green. |

### Identified Architectural Guardrails
- Zero new backend registries (`ToolRegistry`, `SkillRegistry`, `ResourceRegistry`, `VectorStore`, `PermissionManager`, `ExecutionPlan` remain single sources of truth).
- Zero UI-thread I/O, SQLite, or HTTP calls.
- No bypass of `PermissionManager`, `WorkspacePolicy`, or `Tool Execution Gate`.
- Diff Review stays permanently inside the Agent Workspace Code Editor (never back in composer).
- Zero idle repaints when settled.
