# Improvement Roadmap

*Audit deliverable only — do not implement without separate approval.*

## P0 — Critical
No P0 blockers currently open in `crates/ui-egui` (the UTF-8 Learn crash, `learn` permission loop, Learn `session_id` wipe, and persistent orphan Research card were fixed prior to this audit at `b61397f`..`2b789a6`).

## P1 — High Impact

1. **Fix Deep Research export destination (`F-01`)**
   - Benefit: prevents writing exported `.md`/`.json`/`.pdf` files into arbitrary process CWD.
   - Affected: `chat_view.rs`, `app.rs` / `desktop` save dialog or `exports_dir`.
   - Validation: export from `cwd=/tmp` and assert file lands in target directory.
2. **Add `PendingConfirmation` to Memory, Decision, Skill, and Prompt Template deletes (`F-04`)**
   - Benefit: eliminates accidental permanent data loss; matches existing destructive-action pattern.
   - Affected: `state.rs`, `app.rs`, `memory_view.rs`, `skills_view.rs`, `chat_view.rs`.
   - Validation: headless UI tests confirm modal opens before emitting delete commands.
3. **Add in-app Web Search configuration (`F-13`)**
   - Benefit: lets users configure Exa / Tavily / SearXNG URL + OS-keyring key without terminal env vars.
   - Affected: `app.rs` (`Settings`), `domain.rs` (`AppSettings`), `providers/src/web.rs`.
   - Trade-off: small new settings section; keep API keys strictly in OS keyring / `env:VAR`.
   - Validation: round-trip save & live `/research` using configured backend.
4. **Consolidate dual `Tools` views and retire legacy `learn_panel.rs` (`F-03`, `F-10`)**
   - Benefit: single authoritative destination for Tools and Learn; removes dead `SkillsViewTab` state.
   - Affected: `app.rs`, `workspace_view.rs`, `tools_view.rs`, `agent_panel.rs`, `learn_panel.rs`, `state.rs`.
   - Validation: `clippy -D warnings`, `m9_skills_templates_ui`, `m17_learn_routes_ui`, `m7c_mcp_tools_ui`.
5. **Unify UI chrome language (`F-02`)**
   - Benefit: removes jarring EN/PT mixing inside `Learn Mode`.
   - Affected: `learn_home.rs`, `learn_workspace.rs`, `state.rs`.
   - Trade-off: choose whether Kestrel chrome standardizes on English (matching 90% of views) or adds a locale table; keep `LearnLanguage` content output independent.

## P2 — Quality Improvements

6. **Hide sidebar `Background Jobs` pill when `active_jobs == 0` (`F-05`)** — keep history inside `Activity`.
7. **Replace 16 inline `from_rgba_unmultiplied` calls with `ThemeTokens` tint helpers (`F-07`)**.
8. **Run manual keyboard + Orca/AT-SPI pass across secondary views (`F-15`)** and add missing `widget_info` labels.
9. **Add reduced-motion awareness check (`F-06`)** and **custom accent contrast guard (`F-16`)**.
10. **Render Deep Research `Open report` with `markdown.rs` (`F-14`)**.

## P3 — Optional Refinements

11. **Incrementally migrate standard `egui::Button::new` calls to `fastframe_ui::Button` (`F-08`)**.
12. **Clean remaining midpoint `·` metadata strings (`F-11`)** and **simplify `workspace_view.rs:368` jargon (`F-12`)**.
13. **Split oversized modules opportunistically (`F-09`)** (`research_card.rs`, `settings_view.rs`) only when editing those areas.
