# Agent Activity and Workspace Panel

**Date:** 2026-12-08  
**Status:** Implemented and verified

## Goal

Make agent work legible while a chat is running and let users inspect project code and documents without leaving the conversation.

## Chosen layout

Use a right-side panel that opens on demand from the chat header. It has two tabs: **Activity** and **Files**. The chat stays the primary surface, and the panel closes without discarding its selected tab or file. On narrow windows, the panel uses a full-height overlay so the conversation does not become unusably narrow.

## Activity

Show ordered, human-readable entries for agent tool actions such as reading a file, searching, proposing an edit, running a command, or calling an MCP tool. Each entry has a concise action and target, a live state (waiting for approval, running, completed, denied, or failed), and an optional detail disclosure. Sensitive command arguments and full file contents are not copied into the activity summary.

Keep the current approval dialog as the decision point. Settings may choose **Ask for every action** (default) or **Auto-approve safe project reads**. Automatic approval applies only to read-only native Coding Agent tools confined to the selected workspace. MCP tools, commands, Git commits, and edits remain explicit; applying a staged edit remains a separate user action. There is no unrestricted filesystem or internet access mode in this change because command execution is not sandboxed at the operating-system level.

## Files

List files under the active project's `root_dir`, using the existing workspace confinement and ignore rules. Selecting a text file loads it asynchronously and displays a read-only preview. Markdown uses the existing renderer; source and plain text use a selectable monospaced view. Binary or oversized files show a clear unsupported/too-large message. Opening or previewing a file never writes to it.

The UI only sends commands and renders returned view state. Workspace enumeration and reads run through the core/tool boundary off the UI thread. Paths remain relative to the project root; traversal and sensitive-file rules continue to apply.

## Visual direction

Continue Kestrel's Cool Slate and Cyan-Teal tokens and fastframe controls. The activity feed should read as a quiet chronological log with clear state labels, not a stack of identical cards. The file preview should give content the width and hierarchy of a lightweight editor, with a compact path header and an explicit read-only indicator. Keep AccessKit labels and keyboard navigation.

## Acceptance criteria

1. The chat header opens and closes the right panel; the selected Activity/Files tab is accessible and survives close/reopen.
2. Activity entries show useful action summaries and ordered live states without continuous idle repainting.
3. A user can browse files in the active project and preview supported text, code, and Markdown without UI-thread I/O or workspace escape.
4. Oversized, binary, missing, ignored, and sensitive files produce safe and understandable behavior.
5. Ask-every-action is the default. Auto-approve applies only to safe, read-only native workspace tools; mutating, command, commit, and MCP calls still require approval.
6. Existing staged-diff review and Apply integrity checks remain unchanged.
