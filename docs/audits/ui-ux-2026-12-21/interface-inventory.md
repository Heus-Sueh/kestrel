# Interface Inventory

**Inspected crate:** `crates/ui-egui` (30 source files, 34,837 LOC; 25 test files)  
**UI framework:** `egui`/`eframe 0.38.0` + `fastframe v0.19.0` (`fastframe-fonts`, `fastframe-icons`, `fastframe-text`, `fastframe-emoji`, `fastframe-scroll`, `fastframe-ui`, `fastframe-ui-diff`, `fastframe-ui-editor`)  
**Rendering contract:** strictly event-driven (`0 idle repaints`), zero direct I/O, AccessKit enabled.

## Entry Points & Navigation Structure

- **Shell host:** `crates/ui-egui/src/app.rs` (3,188 LOC) — `render_shell_with_cache`, modals (`PendingConfirmation`, `ToolApprovalRequested`, `BackgroundJobs`), and `Settings` tabs.
- **Global state:** `crates/ui-egui/src/state.rs` (6,544 LOC) — `UiViewState`, `ActiveView` (14 variants), `SettingsTab` (6 variants).
- **Navigation rail:** `crates/ui-egui/src/sidebar.rs` (932 LOC) — primary actions (`New Chat`, `Temporary Chat`, `Search`, `Projects`, `Learn`, `Activity`), collapsible `Library` group, `Models`, `Settings`, `Chats`, and footer (`Lemonade` status + `Background Jobs`).
- **Quick Search & actions:** `crates/ui-egui/src/search_modal.rs` (635 LOC) — `Ctrl+K` FTS5 modal & quick actions.

## Screen & Component Coverage

| Area | Purpose | Main components (`crates/ui-egui/src/`) | Inspection status |
|---|---|---|---|
| Main Chat & Deep Research | Streaming chat, branching, attachments, `/research` inline card, Plan Mode trigger | `chat_view.rs` (4,609), `markdown.rs` (1,309), `virtual_list.rs` (298) | Inspected (code + session screenshots) |
| Navigation & Chrome | Sidebar rail, Library toggle, active project indicator, footer status | `sidebar.rs` (932), `search_modal.rs` (635), `app.rs` (3,188) | Inspected (code + session screenshots) |
| Projects & Workbench | Project CRUD, sessions, Artifacts/History/Sources workbench | `projects_view.rs` (1,196), `resource_view.rs` (1,169), `diff_editor.rs` (728) | Inspected (code) |
| Learn Mode | Notebooks, source staging, Socratic tutor, `Guia`/`Flashcards`/`Quiz` | `learn_home.rs` (547), `learn_workspace.rs` (1,567), legacy `learn_panel.rs` (374) | Inspected (code + session screenshots) |
| Agent Activity & Plan Mode | Live activity feed, execution trace, DAG plan review | `agent_panel.rs` (1,790), `activity_view.rs` (1,411), `activity_page.rs` (161), `plan_view.rs` (1,147) | Inspected (code) |
| Models & Hardware | Catalog, download/load/unload, per-model options, live telemetry | `models_view.rs` (1,641), `hardware_view.rs` (458), `providers_view.rs` (1,187) | Inspected (code) |
| Library Resources | Overview, Assistants, Knowledge, Memory, Skills, Prompts, Tools | `workspace_view.rs` (406), `assistants_view.rs` (513), `memory_view.rs` (799), `skills_view.rs` (683), `tools_view.rs` (436) | Inspected (code + session screenshots) |
| Settings | `General`, `Appearance`, `Inference` (Adv), `Tools` (Adv), `Hardware`, `Shortcuts` | `app.rs` (`render_settings_*`), `hardware_view.rs`, `tools_view.rs` | Inspected (code) |
| Design System & Primitives | Tokens, typography, icons, badges, headers, repaint bridge | `theme.rs` (737), `components.rs` (212), `icons.rs` (76), `repaint.rs` (36) | Inspected (code) |
| Assistive Tech (Live) | Orca/AT-SPI screen reader, Wayland IME, fractional scaling | Live runtime on Hyprland/Wayland | Needs manual validation |

## Automated UI Test Suites (`crates/ui-egui/tests/`)

25 test files covering shell behavior (`shell_behavior.rs`), WCAG contrast, `0 idle repaints`, AccessKit labels, compact `320x240` layouts, streaming virtualization (`m6_ux_virtualization_ui.rs`), Work Agent (`m11_work_agent_ui.rs`), Learn Mode (`m12_learn_ui.rs`, `m17_learn_routes_ui.rs`), Memory (`m13_memory_ui.rs`), Deep Research (`m14_research_ui.rs`), Skills/Templates (`m9_skills_templates_ui.rs`), Permissions/Diff (`unified_permissions_diff_ui.rs`), and Workspace redesign (`workspace_redesign_ui.rs`).
