# Frontend Implementation Review & Anti-Pattern Matrix

## 1. Architecture & Separation of Concerns
- **Strict UI/Core boundary (Verified Strength):** `0` hits for `std::fs`, `rusqlite`, `reqwest`, `tokio::`, or `.unwrap()` across all 34,837 LOC of `crates/ui-egui/src/`.
- **Oversized modules (`F-09`):** `state.rs` (6,544 LOC), `chat_view.rs` (4,609 LOC), and `app.rs` (3,188 LOC) represent 41% of the crate.
- **Dead / duplicated code:** `SkillsViewTab` leftover (`F-10`), `learn_panel.rs` (374 LOC) still mounted in `agent_panel.rs:70` (`F-03`), dual `Tools` views (`F-03`).

## 2. Design Tokens & Components
- **Centralized tokens:** `ThemeTokens` in `theme.rs` (737 LOC) cleanly supports Dark/Light/System, accent presets + custom hex, font scale, and reading width.
- **Gaps:** 16 inline `from_rgba_unmultiplied` calls outside `theme.rs` (`F-07`) and 22 files still using raw `egui::Button::new` (`F-08`).

## 3. Responsiveness & Performance
- **Strengths:** `0 idle repaints` enforced across tests (`shell_behavior.rs`, `m14_research_ui.rs`, `m12_learn_ui.rs`, `m17_learn_routes_ui.rs`). Compact `320x240` viewport and `1.60x` font scaling covered by automated tests.
- **Gap:** `ExportResearchReport` bare relative path (`F-01`) breaks platform filesystem expectations.

## 4. Accessibility
- **Strengths:** AccessKit enabled, semantic `widget_info` across 20 files, non-color status badges + text labels, message action strip accessible on focus as well as hover (`chat_view.rs:1932`).
- **Gaps:** No reduced-motion check (`F-06`), lower `widget_info` density in secondary custom views (`F-15`), custom hex link contrast edge cases (`F-16`). Real Orca/AT-SPI testing remains unperformed.

## 5. UI States Matrix
- **Default / Hover / Focus / Selected / Loading / Empty:** Well represented across Chat, Models, Projects, Learn, and Deep Research (including honest `Failed` + `error_message` on `429`).
- **Missing / incomplete:** Destructive confirmation missing on 4 entities (`F-04`); Web Search setup UI missing (`F-13`).

## 6. Explicit Anti-Pattern Evaluation (`references/anti-patterns.md`)

| # | Anti-Pattern | Applies? | Evidence / Finding |
|---|---|---|---|
| 1 | Cockpit Syndrome | Minor | Mitigated by `Simple Mode` vs `Advanced Mode`; `Library` has 8 items when expanded. |
| 2 | Functional Redundancy | **Yes** | Dual `Tools` screens and legacy `learn_panel.rs` (`F-03`). |
| 3 | Ambiguous Iconography | Minor | Most nav/action icons pair with labels or tooltips; secondary custom widgets need Orca check (`F-15`). |
| 4 | Repetitive Manual Work | **Yes** | Exported research files require manual move from CWD (`F-01`); env-var setup for Web Search (`F-13`). |
| 5 | Misplaced Controls | **Yes** | Finished `Background Jobs (1)` sits in persistent sidebar footer (`F-05`). |
| 6 | False Minimalism | No | Advanced capabilities stay reachable via `Advanced Mode` and slash commands. |
| 7 | Technical Jargon | Minor | `5 atomic DAG mutations` in `workspace_view.rs:368` (`F-12`). |
| 8 | Inconsistent UI | **Yes** | Mixed EN/PT copy (`F-02`), mixed button primitives (`F-08`), inline RGBA (`F-07`). |
| 9 | Excessive Decoration | No | Calm Graphite/Paper surfaces with minimal chrome. |
| 10 | Aesthetic-Driven Regression | No | Recent redesign preserved workflows and accessibility tests. |
| 11 | Accessibility Neglect | Partial | Good AccessKit baseline; lacks reduced-motion hook (`F-06`) and manual Orca pass (`F-15`). |
| 12 | Excessive Interaction Steps | Minor | Improved in `36eef9a`/`484adf6` (auto-gen pack + auto-approved Learn reads). |
| 13 | Context Loss | No | Active project pill, session tabs, and Learn isolation (`2b789a6`) preserve context well. |
| 14 | Poor Defaults | **Yes** | Keyless Exa hits `429` with no in-app Web Search config (`F-13`); relative export path (`F-01`). |
| 15 | Incomplete States | **Yes** | Unconfirmed destructive deletes (`F-04`) and raw Markdown report preview (`F-14`). |
