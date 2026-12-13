# M10.5 Simple Mode & Workspace UX Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add assistant and skill use to Simple Mode, discover `~/.agents/skills`, simplify project workspace setup, improve tool approvals and live agent activity, and refine staged diff review.

**Architecture:** Keep skill discovery in storage and chat interaction in UI state/views. Use the existing asynchronous folder picker port and project commands. Surface agent lifecycle through ordered core control events and UI view state. Keep staged edits behind the existing core approval and SHA-256 verification path.

**Tech Stack:** Rust 2024, egui/eframe, Tokio, existing `LocalSkillStore`, `WorkspacePolicy`, and headless UI tests.

**Spec:** `docs/superpowers/specs/2026-12-08-m10-5-simple-mode-workspaces-design.md`

## Global Constraints

- `kestrel-ui` performs no filesystem, database, or provider I/O.
- Background filesystem and native dialog operations stay off the UI thread.
- Preserve AccessKit labels, event-driven repaints, and WCAG 2.2 AA themes.
- Preserve workspace confinement, sensitive-path blocking, staged review, and SHA-256 stale-write checks.
- Do not discard or overwrite pre-existing uncommitted work.

## Review Focus

- A missing `~/.agents/skills` directory must not prevent startup or project skills from loading; cover in Task 1.
- Duplicate skill slugs across user, Kestrel-global, and project sources must resolve deterministically; cover in Task 1.
- `@` completion must handle empty queries, Unicode text before the cursor, and no matches without corrupting the prompt; cover in Task 2.
- A canceled or failed native folder dialog must leave the project draft intact; cover in Task 3.
- Large/empty diffs and small windows must keep file actions reachable and accessible; cover in Task 4.
- A tool approval must not be granted accidentally, and its target/arguments remain inspectable; cover in Task 5.
- Agent activity must preserve ordering around tool approval, results, and terminal completion; cover in Task 5.
- A non-Git folder must still enforce path confinement and sensitive-file denial while allowing safe staged creates; cover in Task 7.

---

### Task 1: Discover home-directory Agent Skills

**Files:**
- Modify: `crates/storage/src/skills_fs.rs`
- Modify: `apps/desktop/src/main.rs`
- Modify: `apps/cli/src/runtime.rs`
- Test: `crates/storage/tests/m9_skills_storage.rs`

**Interfaces:**
- Keep `LocalSkillStore::new(global_skills_dir: PathBuf)` compatible for tests and callers.
- Add an explicit optional discovery root or derive the standard `~/.agents/skills` path in the composition roots; do not make tests depend on the real home directory.
- Resolve slug collisions in documented order: user home skills, Kestrel global skills, then active-project skills, so the narrower/current scope wins.

- [x] Add a failing storage test using an isolated temporary home skill root, asserting discovery returns its `SKILL.md` and preserves `source_dir`.
- [x] Run `cargo test -p kestrel-storage --test m9_skills_storage home_agent_skills_are_discovered` and verify it fails because the external root is not scanned.
- [x] Implement optional home skill discovery and deterministic collision precedence; keep absent directories non-fatal.
- [x] Run the focused storage test and the full `m9_skills_storage` test target.

### Task 2: Simple-mode assistant selection and `@skill` autocomplete

**Files:**
- Modify: `crates/ui-egui/src/chat_view.rs`
- Modify: `crates/ui-egui/src/state.rs`
- Test: `crates/ui-egui/tests/m10_5_zero_config_ux_ui.rs`

**Interfaces:**
- Keep assistant selection on the existing conversation-assistant command path.
- Add a pure composer completion helper that returns enabled, in-scope skills matching the current `@` token; accept a cursor position so text replacement is limited to that token.
- Keep skill and assistant authoring navigation behind Advanced Mode.

- [x] Add failing UI tests proving Simple Mode exposes assistant selection and `@` completion for enabled skills, while not exposing authoring navigation.
- [x] Run the focused UI tests and verify the expected AccessKit labels/actions are missing.
- [x] Implement keyboard/popup completion with stable egui IDs; selecting a skill replaces only the active mention token and does not alter text after the cursor.
- [x] Run focused tests and existing M9/M10.5 UI test targets.

### Task 3: Native folder selection and short project creation

**Files:**
- Modify: `apps/desktop/src/file_picker.rs`
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/ports/storage.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/ui-egui/src/projects_view.rs`
- Modify: `crates/ui-egui/src/state.rs`
- Test: `crates/ui-egui/tests/m8_projects_tabs_ui.rs`
- Test: `crates/ui-egui/tests/shell_behavior.rs`

**Interfaces:**
- Use the existing `FilePicker::pick_folder` port and `OpenProjectFolderPicker`/`ProjectFolderPicked` messages already present in the worktree.
- Keep project persistence on existing `CreateProject`/`UpdateProject` commands.

- [x] Add UI tests for folder-picker dispatch, selected-path draft update/name suggestion, and creating a project with only a folder and inferred name. (The requested implementation was already in the pre-existing worktree changes; see ledger ruling.)
- [x] Verify the existing creation flow's behavior instead of removing pre-existing implementation to force a synthetic RED; see ledger ruling.
- [x] Preserve the existing name/folder-first modal with collapsed advanced fields and no draft changes when the native chooser returns no selection.
- [x] Run project UI tests. Check the native folder dialog adapter compiles for supported targets.

### Task 4: Staged diff review dialog

**Files:**
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/state.rs` (only if file selection needs view state)
- Test: `crates/ui-egui/tests/m10_staged_diffs_ui.rs`

**Interfaces:**
- Continue dispatching `ApplyStagedEdit` and `RejectStagedEdit` through existing commands.
- Keep `StagedEdit::unified_diff` as the rendered patch source.

- [x] Add failing UI assertions for file navigation, selected-file diff content, status, and accessible apply/reject controls in the redesigned dialog.
- [x] Run the focused staged-diff UI test and verify it fails on the current single-column modal.
- [x] Implement a responsive wide layout with a file list and a scrollable diff pane; keep actions visible and preserve modal dismissal behavior.
- [x] Run staged-diff UI tests at normal and compact viewport sizes.

### Task 5: Clearer tool approval dialogs

**Files:**
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/state.rs` only if approval presentation requires view state
- Test: `crates/ui-egui/tests/m7c_mcp_tools_ui.rs`

**Interfaces:**
- Keep `PendingToolApproval` and `RespondToolApproval` as the approval contract.
- Dismissing a dialog continues to leave the approval unresolved; explicit Deny remains a user action.

- [x] Add failing UI assertions for the action/target summary, readable arguments, clear explicit choices, and explicit denial on Escape.
- [x] Run the focused MCP/tools UI test and verify the current dialog lacks the intended hierarchy/usability.
- [x] Implement the approval presentation in Kestrel's own visual system, keeping the user's decision explicit and non-destructive by default.
- [x] Run the focused approval UI tests and the existing MCP end-to-end UI target.

### Task 6: Live agent activity in the conversation

**Files:**
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/chat_view.rs`
- Test: `crates/core/tests/m7c_mcp_tools.rs`
- Test: `crates/ui-egui/tests/m7c_mcp_tools_ui.rs`

**Interfaces:**
- Add a typed activity event keyed by conversation and tool-call ID, with phases for requested, awaiting approval, running, completed, denied, and failed.
- Emit activity as reliable control events; preserve ordered delivery before terminal generation control events.
- Render activity summaries inline with the assistant turn and keep full tool arguments behind an explicit disclosure affordance.

- [x] Add failing core tests asserting one activity sequence per tool call and that approval/result precede generation completion.
- [x] Run the focused core test and verify no activity events currently exist.
- [x] Emit activity at the existing tool-call, approval, execution-result, and error points without moving I/O into the UI.
- [x] Add failing UI assertions for a live activity row and final status, then implement a compact inline activity timeline.
- [x] Run core and UI focused targets and verify no idle repaint loop is introduced.

### Task 7: Non-Git folder and user documentation

**Files:**
- Inspect/modify: `crates/tools-coding/src/policy.rs`
- Inspect/modify: `crates/tools-coding/src/diff.rs`
- Inspect/modify: `crates/tools-coding/src/lib.rs`
- Test: `crates/tools-coding/tests/coding_tools_integration.rs`
- Create: `docs/implementation/m10.5-user-experience.md`
- Modify: `docs/implementation/roadmap.md`

**Interfaces:**
- Keep `WorkspacePolicy::new(root: &Path)` as the confined workspace boundary.
- File creation remains staged and requires explicit approval and apply.

- [x] Add a test through the real registered Coding tool with a plain folder as its workspace, asserting a staged file can be created and the filesystem remains untouched before apply.
- [x] Run the focused test and confirm the registered tool has no Git requirement; existing `WorkspacePolicy` accepts temporary directories.
- [x] Verify non-Git file proposal and apply retain confinement, sensitive path checks, atomic apply, and stale-hash checks. No Git-specific blocker remained in the registered tool path, so no code change was needed there.
- [x] Run coding tool tests, then document Simple Mode assistant/skill use, `~/.agents/skills`, folder-based projects, approval dialogs, live activity, and diff review.
- [x] Update M10.5 acceptance criteria only for verified behavior; leave the milestone active until all acceptance criteria and live requirements are satisfied.
- [x] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`; localhost mock tests require network-enabled execution.
