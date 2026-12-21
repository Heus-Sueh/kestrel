# Audit Findings

Findings are separated into **`Confirmed`**, **`Needs validation`**, and **`Opportunity`**. No source files were modified.

---

## [F-01] Deep Research export buttons write relative to process CWD

- Severity: **High**
- Category: **Interaction Design / UX**
- Location: `crates/ui-egui/src/chat_view.rs:556`
- Status: **Confirmed**

### Observation
Clicking `Export MD`, `Export JSON`, or `Export PDF` on the inline Deep Research card dispatches `AppCommand::ExportResearchReport` with `destination_path: std::path::PathBuf::from(filename)` (a bare filename with no directory).

### Evidence
- `crates/ui-egui/src/chat_view.rs:556`: `destination_path: std::path::PathBuf::from(filename)`.
- Two untracked files appeared directly in the repository root during live testing: `research-01MACZW5ZGES7V15X49GH5H1D8.md` and `research-01MACZW5ZGES7V15X49GH5H1D8.pdf`.

### Impact
Users launching Kestrel from a desktop launcher or terminal end up with exported files scattered in whatever working directory the process inherited (potentially read-only `/` or repo root) instead of a predictable `exports` / `Downloads` folder or user-selected path.

### Recommendation
Route Deep Research exports through `exports_dir` (already passed into `chat_view.rs`) or a native save-file dialog port in `kestrel-core` / `apps/desktop`.

### Validation
Click `Export PDF` from a desktop app launched with `cwd=/tmp` and verify the file lands in the chosen directory (or `exports_dir`) and the notice displays the full absolute path.

---

## [F-02] Mixed English and Portuguese UI copy across primary flows

- Severity: **High**
- Category: **UX / Design System**
- Location: `crates/ui-egui/src/learn_home.rs`, `crates/ui-egui/src/learn_workspace.rs`, `crates/ui-egui/src/state.rs` vs. all other views
- Status: **Confirmed**

### Observation
The majority of Kestrel (`Sidebar`, `Chat`, `Models`, `Projects`, `Settings`, `Memory`, `Skills`, `Prompts`, `Tools`, `Deep Research`) uses English copy, while `Learn Mode` (`learn_home.rs` — 14 matches, `learn_workspace.rs` — 25 matches) mixes Portuguese labels (`Voltar para Learn`, `Gerar Material`, `Estudar esta lição`, `Marcar concluída`, `Trilha concluída!`) right alongside English chrome (`New Chat`, `Projects`, `Models`, `Settings`, `Allow action?`, `Allow once`, `Deny`).

### Evidence
- `rg` count across `crates/ui-egui/src/`: 14 PT strings in `learn_home.rs`, 25 in `learn_workspace.rs`, 2 in `state.rs`.
- Session screenshot of `Learn Workspace` shows `Voltar para Learn` and `Gerar Material` under English sidebar items and inside an English `Allow action?` modal.

### Impact
Jarring bilingual transitions reduce product coherence and make terminology harder to scan (`Learn` vs `Estudos`, `Sources` vs `Fontes`).

### Recommendation
Standardize on one UI language per build/locale (or add a lightweight localization layer only if multi-language UI is a product requirement), keeping user-content output language (`LearnLanguage`) independent from chrome language.

### Validation
Walk through `New Chat → Learn → Approval Modal → Settings` and confirm chrome copy follows one consistent language.

---

## [F-03] Functional redundancy: duplicate `Tools` views and legacy `learn_panel.rs`

- Severity: **High**
- Category: **Frontend Architecture / UX**
- Location: `crates/ui-egui/src/workspace_view.rs:323`, `crates/ui-egui/src/tools_view.rs:14`, `crates/ui-egui/src/app.rs:986,1018`, `crates/ui-egui/src/agent_panel.rs:70`, `crates/ui-egui/src/learn_panel.rs` (374 LOC)
- Status: **Confirmed**

### Observation
1. Users in `Advanced Mode` see **both** `Library → Tools` (`ActiveView::Tools` → `workspace_view::render_tools_view`) and `Settings → Tools` (`SettingsTab::Tools` → `tools_view::render_settings_tools`).
2. `crates/ui-egui/src/learn_panel.rs` (374 LOC) is still compiled and mounted inside `agent_panel.rs:70` even after `ActiveView::Learn` / `learn_workspace.rs` became the primary Learn surface.

### Evidence
- `app.rs:986,1018` mounts `render_settings_tools`; `workspace_view.rs:323` renders `render_tools_view`.
- `agent_panel.rs:70` invokes `crate::learn_panel::render_learn_panel`.

### Impact
Users must guess which `Tools` screen holds MCP configuration vs. tool docs, and maintainers carry two Learn UIs with diverging features (note: `Prompts` duplication was already fixed in `b61397f`).

### Recommendation
Consolidate `Tools` into one destination (keep the link in the other slot redirecting if needed) and retire `learn_panel.rs` once any remaining `agent_panel.rs` Learn entry points route straight to `ActiveView::Learn`.

### Validation
Verify only one authoritative `Tools` screen exists and `agent_panel.rs` no longer embeds a parallel Learn UI.

---

## [F-04] Missing confirmation on destructive deletes in Memory, Skills, and Prompts

- Severity: **High**
- Category: **Interaction Design / UX**
- Location: `crates/ui-egui/src/memory_view.rs:419,674`, `crates/ui-egui/src/skills_view.rs:380,656`, `crates/ui-egui/src/chat_view.rs:2560`
- Status: **Confirmed**

### Observation
Deleting a `Conversation`, `Message`, `Model`, `Provider`, `Assistant`, `McpServer`, or `Project` opens `PendingConfirmation` (`state.rs:990`). However, deleting a `Memory`, `Decision`, `Skill`, or `Prompt Template` executes immediately on a single click without confirmation or undo.

### Evidence
- `memory_view.rs:419` → immediate `AppCommand::DeleteMemory`.
- `memory_view.rs:674` → immediate `AppCommand::DeleteDecision`.
- `skills_view.rs:380` → immediate `AppCommand::DeleteSkill`.
- `skills_view.rs:656` → immediate `AppCommand::DeletePromptTemplate`.
- `chat_view.rs:2560` → immediate `AppCommand::DeleteMemory`.

### Impact
Easy accidental permanent data loss (especially on dense card rows where `Delete` sits next to `Edit` / `Pin`).

### Recommendation
Route these four destructive actions through the existing `PendingConfirmation` modal (matching every other entity in Kestrel) or offer an explicit undo toast.

### Validation
Click `Delete` on a memory, decision, skill, and template; confirm nothing is deleted until confirmed in the modal.

---

## [F-05] `Background Jobs (N)` footer pill stays visible with zero active jobs

- Severity: **Medium**
- Category: **UX / Visual Hierarchy**
- Location: `crates/ui-egui/src/sidebar.rs:759-785`, `crates/ui-egui/src/app.rs:465`
- Status: **Confirmed**

### Observation
Whenever `state.background_jobs` contains historical completed/failed jobs, the sidebar footer permanently shows `Background Jobs (1)` even when `active_jobs == 0`.

### Evidence
- `sidebar.rs:762`: `if total_jobs > 0 { ... }` renders the button unconditionally.
- Confirmed in session screenshot of `New Chat`: `Background Jobs (1)` sits at bottom-left after the research job has already finished.

### Impact
Gives the false impression that work is still running in the background and adds persistent chrome noise to `Simple Mode`.

### Recommendation
Show the footer pill only when `active_jobs > 0` (or keep historical jobs exclusively inside `Activity`), with a clear dismiss/clear action inside the jobs modal.

### Validation
Complete a background job and verify the sidebar footer returns to clean rest state while the history remains accessible in `Activity`.

---

## [F-06] No reduced-motion preference handling in `crates/ui-egui`

- Severity: **Medium**
- Category: **Accessibility**
- Location: `crates/ui-egui/src/` (workspace-wide)
- Status: **Confirmed**

### Observation
Zero matches for `reduced_motion` or `prefers_reduced` exist anywhere in `crates/ui-egui/src/`.

### Evidence
- `rg -n "reduced_motion|prefers_reduced" crates/ui-egui/src/` returned 0 matches.
- Note: Kestrel already maintains `0 idle repaints` and avoids continuous animations, which significantly lowers baseline motion risk.

### Impact
Low-to-moderate today due to event-driven design, but any future transitions/spinners or `egui` smooth-scroll behavior lack a central reduced-motion gate.

### Recommendation
Confirm `fastframe-scroll` / `egui` animation durations honor OS reduced-motion settings or expose a subtle guard when transitions are introduced.

### Validation
Document OS reduced-motion behavior on Wayland/Hyprland and verify no continuous animations play.

---

## [F-07] 16 translucent `Color32::from_rgba_unmultiplied` calls outside `theme.rs`

- Severity: **Medium**
- Category: **Design System**
- Location: `chat_view.rs:767,788,2954,2962,3035,3041`, `learn_workspace.rs:307,349,838,1281,1290`, `components.rs:56,57,83,185`, `plan_view.rs:1094`
- Status: **Confirmed**

### Observation
While `theme.rs` centralizes `accent_tint`, `ok_tint`, and `error_tint`, 16 call sites across 4 other modules still compute ad-hoc translucent RGBA colors inline.

### Evidence
- `rg -n "Color32::from_rgba|Color32::from_rgb" crates/ui-egui/src/ --glob '!theme.rs'` returned 16 hits.

### Impact
Drifts tint alpha values across Dark and Light themes and makes contrast auditing harder.

### Recommendation
Replace those 16 inline expressions with semantic `ThemeTokens` helpers (`accent_tint`, `ok_tint`, `warn_tint`, `error_tint`, `border_tint`).

### Validation
Re-run the `rg` check outside `theme.rs` expecting 0 hits; verify Dark/Light parity tests pass.

---

## [F-08] Mixed button primitives (`egui::Button::new` vs `fastframe_ui::Button`)

- Severity: **Medium**
- Category: **Design System / Visual Design**
- Location: 22 files in `crates/ui-egui/src/` (notably `chat_view.rs`: 45, `projects_view.rs`: 17, `models_view.rs`: 16, `app.rs`: 16, `sidebar.rs`: 11, `skills_view.rs`: 10)
- Status: **Confirmed**

### Observation
All 36 raw `ui.small_button` calls were already removed (good), but 22 modules still mix raw `egui::Button::new(...)` with `fastframe_ui::Button`.

### Evidence
- `rg -n "Button::new\(" -c crates/ui-egui/src/` confirms 22 files still construct raw `egui::Button::new` widgets directly. *(Some are custom icon/card containers intentionally; others are standard text buttons.)*

### Impact
Slight inconsistencies in padding, hover states, focus rings, and corner radii across screens.

### Recommendation
Keep custom clickable row/card containers where intentional, and migrate remaining standard text buttons to `fastframe_ui::Button` incrementally.

### Validation
Spot-check hover, active, disabled, and keyboard-focus visuals across `Chat`, `Models`, `Projects`, `Skills`, and `Settings`.

---

## [F-09] Three oversized UI modules hamper maintainability

- Severity: **Medium**
- Category: **Frontend Architecture**
- Location: `crates/ui-egui/src/state.rs` (6,544 LOC), `chat_view.rs` (4,609 LOC), `app.rs` (3,188 LOC)
- Status: **Confirmed**

### Observation
Three files account for 14,341 LOC (**41%** of `crates/ui-egui/src/`).

### Evidence
- `wc -l crates/ui-egui/src/*.rs`: `state.rs` 6,544, `chat_view.rs` 4,609, `app.rs` 3,188 (total 34,837).

### Impact
Increases review overhead, merge conflict probability, and accidental state leakage (e.g., forgetting to wire a new `ControlEvent` or duplicating logic between empty and active chat layouts).

### Recommendation
Split strictly by feature ownership only when modifying those files (e.g., `research_card.rs` out of `chat_view.rs`, `settings_view.rs` out of `app.rs`). Avoid speculative big-bang refactoring.

### Validation
Verify no behavior change via existing headless UI test suite.

---

## [F-10] Unused `SkillsViewTab` leftover after Prompts deduplication

- Severity: **Medium**
- Category: **Frontend Architecture**
- Location: `crates/ui-egui/src/state.rs:151,1453,1753,5643`, `sidebar.rs:341`, `search_modal.rs:604,622`, `workspace_view.rs:151`
- Status: **Confirmed**

### Observation
Commit `b61397f` removed the duplicate `Prompt Templates` tab from `skills_view.rs`, but `SkillsViewTab` enum and assignments remain across 4 files with zero readers left in `skills_view.rs`.

### Evidence
- `rg -n "SkillsViewTab" crates/ui-egui/` shows writes/imports only; `skills_view.rs` no longer references it.

### Impact
Dead state misleads contributors into thinking `Skills` still owns a `Templates` sub-tab.

### Recommendation
Remove `SkillsViewTab` and its unused assignments in a tiny cleanup commit (checking `crates/ui-egui/src/lib.rs:45` public re-export).

### Validation
`cargo clippy --workspace --all-targets -- -D warnings` and `m9_skills_templates_ui` pass.

---

## [F-11] Widespread midpoint `·` metadata strings

- Severity: **Low**
- Category: **Visual Design / Product Identity**
- Location: `resource_view.rs`, `plan_view.rs`, `app.rs:2236,2340,2461,2500,2513`, `memory_view.rs:395,454`, `learn_home.rs:479`, `sidebar.rs:755`, `chat_view.rs:720,763,796,1522,2823`
- Status: **Confirmed**

### Observation
Metadata strings concatenated with `·` (`A · B · C`) remain frequent across secondary and header badges despite `Task 97440` targeting template tells.

### Evidence
- `rg -n "·" crates/ui-egui/src/` returned 30+ matches across 8 files.

### Impact
Creates subtle visual noise and hurts scannability on narrow viewports where chained strings wrap awkwardly.

### Recommendation
Separate independent facts with calm spacing, muted labels, or compact key-value rows (starting with user-facing `chat_view.rs`, `learn_home.rs`, and `sidebar.rs`).

### Validation
Visually check headers and cards at both `1280x860` and narrow `640px` widths.

---

## [F-12] Technical jargon exposed on Library overview and Tool descriptions

- Severity: **Low**
- Category: **UX / Human Communication**
- Location: `crates/ui-egui/src/workspace_view.rs:341,368`, `crates/ui-egui/src/app.rs:2513`
- Status: **Confirmed**

### Observation
`workspace_view.rs:368` exposes `"5 atomic DAG mutations (\`add\`, \`complete\`, ...)"` and `workspace_view.rs:341` mentions `"WorkspacePolicy, and Goal Contract"`. (By contrast, `app.rs:2513` is correctly behind `Advanced Mode` Context Inspector, and `learn_workspace.rs:1053` gates DAG IDs behind `advanced_mode` — good!)

### Evidence
- `workspace_view.rs:368`: literal `"5 atomic DAG mutations"`.

### Impact
Small comprehension barrier for non-technical users opening `Library → Tools`.

### Recommendation
Translate user-facing descriptions in `workspace_view.rs` into plain outcomes (e.g., `"Task planning and completion tracking"`).

### Validation
Review all `Simple Mode` and `Library` descriptions for plain language.

---

## [F-13] No UI configuration for Web Search provider or API key

- Severity: **Medium**
- Category: **UX / Discoverability / Poor Defaults**
- Location: `crates/ui-egui/src/workspace_view.rs:362`, `crates/providers/src/web.rs:484-546`
- Status: **Confirmed**

### Observation
Kestrel displays Web Tools and ships `/research`, yet users can only change search backend/API key (`EXA_API_KEY`, `TAVILY_API_KEY`, `KESTREL_SEARXNG_URL`) via terminal environment variables.

### Evidence
- No `Web Search` section exists in `SettingsTab` (`app.rs:981-996`).
- Live test hit Exa's free MCP `429` rate limit with no in-app path to supply a key or switch to local SearXNG.

### Impact
Desktop users launching from an app menu cannot configure search recovery without dropping to a shell.

### Recommendation
Add a compact `Web search` subsection in `Settings → General` (or `Settings → Tools`) supporting backend choice (`Exa`, `Tavily`, `SearXNG`), endpoint URL, and OS-keyring API key ref (never plaintext on disk).

### Validation
Configure a SearXNG URL or keyring-backed key in Settings and verify `/research` uses it after restart without env vars.

---

## [F-14] Deep Research report preview renders raw Markdown syntax

- Severity: **Low**
- Category: **Visual Design / Reusability**
- Location: `crates/ui-egui/src/chat_view.rs:586`
- Status: **Confirmed**

### Observation
Clicking `Open report` in the inline Deep Research card renders `rec.report_markdown` via a plain `ui.label(RichText::new(...))` instead of reusing Kestrel's incremental `markdown.rs` renderer.

### Evidence
- `chat_view.rs:586-594`: `ui.label(RichText::new(&rec.report_markdown).small().color(tokens.text_primary))`.

### Impact
Raw `#`, `**`, `| --- |`, and `>` characters degrade readability compared to normal chat messages.

### Recommendation
Reuse `markdown.rs` block rendering inside the report preview (or display the report as a read-only resource inside the existing Workspace Preview panel).

### Validation
Open a completed report and verify headings, tables, blockquotes, and `[S#]` references render cleanly.

---

## [F-15] Live screen-reader and full keyboard traversal require manual verification

- Severity: **Medium**
- Category: **Accessibility**
- Location: `crates/ui-egui/src/` (all views)
- Status: **Needs validation**

### Observation
AccessKit labels (`widget_info`) are widely present across 20 files (e.g., `chat_view.rs`: 65, `app.rs`: 41, `models_view.rs`: 36, `providers_view.rs`: 32, `skills_view.rs`: 29, `projects_view.rs`: 27, `sidebar.rs`: 20), and message action strips reveal on **both** hover and focus (`chat_view.rs:1932`). However, `widget_info` counts are lower in `memory_view.rs` (9), `learn_home.rs` (9), `learn_workspace.rs` (10), `agent_panel.rs` (10), `activity_view.rs` (7), and `resource_view.rs` (6).

### Evidence
- `rg -n "widget_info" -c crates/ui-egui/src/`.
- No automated Orca / AT-SPI session has been recorded for M13/M14/M17.

### Impact
Controls rendered via `fastframe_ui::Button` inherit labels automatically, but custom `selectable_label` / icon / card interactions may lack accessible names or clear tab order.

### Recommendation
Perform one manual keyboard-only + Orca pass across `Chat`, `Projects`, `Learn`, `Memory`, and `Deep Research`, adding explicit `widget_info` where any custom widget reads unlabelled.

### Validation
Complete core tasks using only `Tab`, `Shift+Tab`, `Enter`, `Space`, `Esc`, and `Ctrl+K` with Orca enabled.

---

## [F-16] Custom accent hex & extreme scaling validation

- Severity: **Low**
- Category: **Visual Design / Responsiveness**
- Location: `crates/ui-egui/src/theme.rs:103-114`, `app.rs` (`render_settings_appearance`)
- Status: **Needs validation** / **Opportunity**

### Observation
`ThemeTokens::for_settings` guarantees `accent_text` contrast via `resolve_accent_pair`, and `shell_behavior.rs` covers `320x240` and `font_scale` settling with `0 idle repaints`. Custom accent hex edge cases (e.g., very pale yellows on Paper Light or very dark blues on Graphite Dark used as **text/icon** accent, not button fill) are not verified across all secondary views.

### Evidence
- `theme.rs:109-112` sets `tokens.accent_primary = accent` and `tokens.border_focus = accent` directly.

### Impact
A user-chosen low-contrast custom hex could make inline accent links or badges harder to read against `bg_canvas`.

### Recommendation
Test custom low-luminance / high-luminance hex inputs on both Dark and Light backgrounds and clamp or warn if link contrast falls below `4.5:1`.

### Validation
Add a property/unit test in `theme.rs` checking contrast of `accent_primary` text on `bg_canvas` for preset + extreme hex inputs.
