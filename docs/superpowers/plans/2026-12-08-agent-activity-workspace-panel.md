# Agent Activity and Workspace Panel Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Add a collapsible chat side panel for live agent actions and project file previews, plus a safe approval preference.

**Architecture:** Route project browsing through existing Coding Agent native read-only tools from `kestrel-core`, keeping filesystem work off the UI thread and confined by `WorkspacePolicy`. Extend reliable control events with user-facing activity summaries. Keep approval policy in versioned app settings; only safe native reads may skip approval.

**Tech Stack:** Rust 2024, Tokio, `ToolRegistry`, egui/eframe, fastframe UI, existing Markdown cache and `WorkspacePolicy`.

**Spec:** `docs/superpowers/specs/2026-12-08-agent-activity-workspace-panel-design.md`

## Global Constraints

- `kestrel-ui` renders state and dispatches commands; it does no filesystem, database, or provider I/O.
- All workspace paths remain relative to an active project root and pass `WorkspacePolicy` validation.
- Directory/file reads run asynchronously through the existing native Coding Agent tool boundary.
- `Ask for every action` is the default. Automatic approval is limited to read-only native Coding Agent tools.
- MCP calls, commands, Git commits, and staged-edit Apply retain explicit user confirmation.
- Keep AccessKit semantics, compact-width behavior, and event-driven repaints.
- Do not introduce a new crate or dependency.

## Review Focus

- No active project: Files shows a clear empty state and does not dispatch a filesystem command; cover in Task 3.
- Traversal, sensitive, ignored, binary, missing, and oversized files: reject or explain safely; cover in Tasks 1 and 3.
- Changing approval mode: only safe native reads become automatic; cover in Task 4.
- New conversation: activity from another conversation must not appear; cover in Task 2.
- Small window and screen reader: panel controls and file actions remain reachable; cover in Task 3.

### Task 1: Core workspace browsing contracts

**Files:**
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/core/src/tools.rs` only if a narrow helper is needed
- Test: `crates/core/tests/m10_5_workspace_panel.rs`

**Interfaces:**
- Add `AppCommand::BrowseWorkspace { project_id, relative_path }` and `AppCommand::ReadWorkspaceFile { project_id, relative_path }`.
- Add `ControlEvent::WorkspaceEntriesLoaded { project_id, relative_path, entries }` and `ControlEvent::WorkspaceFileLoaded { project_id, relative_path, content: Result<String, String> }`.
- Entries are relative-path strings returned by `coding__list_dir`; file content comes from `coding__read_file`.

- [x] Add runtime tests with a registered fake native provider proving commands return entries/content through control events and never call the provider on the UI thread.
- [x] Run the focused core target and observe the missing command/event behavior.
- [x] Handle the commands using the resolved project's root and `ToolRegistry::call_native`; return errors as typed control results and reject missing projects/roots.
- [x] Verify nested paths, traversal, and denied files fail through the provider's workspace policy.

### Task 2: Activity summaries and ordered UI state

**Files:**
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/chat_view.rs`
- Test: `crates/core/tests/m7c_mcp_tools.rs`
- Test: `crates/ui-egui/tests/m7c_mcp_tools_ui.rs`

**Interfaces:**
- Extend `ToolActivityUpdated` with a concise `action_summary` (e.g. `Read src/main.rs`, `Searched for "timeout"`, `Proposed edit README.md`).
- Keep activity ordered per conversation and keyed by tool-call ID; preserve the existing lifecycle phases and inline status.

- [x] Add core assertions for action summaries and phase ordering before `GenerationCompleted`.
- [x] Run the focused core target and observe that current events lack readable action summaries.
- [x] Generate summaries from a strict allowlist of tool argument fields; never include file contents or complete shell arguments.
- [x] Add UI assertions for chronological entries, current status, and conversation isolation; fold events into state without idle repaint loops.

### Task 3: On-demand Activity/Files side panel

**Files:**
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/src/chat_view.rs`
- Create: `crates/ui-egui/src/agent_panel.rs` if the module boundary stays focused
- Modify: `crates/ui-egui/src/lib.rs`
- Test: `crates/ui-egui/tests/m10_5_agent_panel_ui.rs`

**Interfaces:**
- Add `agent_panel_open`, selected tab (`Activity` or `Files`), workspace directory cache, selected relative file, and preview state to `UiViewState`.
- Add a labeled chat-header button that toggles the right panel. Preserve its last tab/file when closed.
- The Files tab dispatches Task 1 commands and displays selectable text/code or rendered Markdown; it is read-only.

- [x] Add failing UI tests for panel toggle, tab persistence, empty project state, directory navigation, selecting a file, and visible read-only preview.
- [x] Run focused UI tests and confirm the panel and commands are missing.
- [x] Implement a resizable right panel when there is room and a full-height overlay at compact widths; preserve zero idle repaints and AccessKit names.
- [x] Verify unsupported/binary/oversized/read-error states and panel closure/reopen behavior.

### Task 4: Safe approval preference

**Files:**
- Modify: `crates/core/src/domain.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Test: `crates/core/tests/m7c_mcp_tools.rs`
- Test: `crates/ui-egui/tests/shell_behavior.rs`

**Interfaces:**
- Add a serde-defaulted `ToolApprovalMode` in `AppSettings`: `AskEveryAction` (default) and `AutoApproveSafeReads`.
- Automatic approval is allowed only when the matched definition is from the built-in `native-coding` server and its safety class is `ReadOnly`.

- [x] Add failing settings round-trip/default tests and a core test that safe native reads bypass approval while MCP, write proposals, commands, and commits do not.
- [x] Run focused tests and observe every tool still asks or the setting is absent.
- [x] Persist and render the two choices in Settings → General with explanatory copy and accessible labels.
- [x] Verify switching back to Ask Every Action affects the next tool call and does not auto-approve pending calls.

### Task 5: Documentation and full verification

**Files:**
- Create: `docs/implementation/m10.5-agent-activity-panel.md`
- Modify: `docs/implementation/roadmap.md`

- [x] Document the Activity/Files panel, supported preview types, path/security limits, and approval modes.
- [x] Update M10.5 deliverables and acceptance criteria without marking the wider milestone complete.
- [x] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
- [x] Run `git diff --check` and review the final diff for workspace confinement and accidental approval paths.
