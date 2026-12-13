# M10.5 Simple Mode, Skills, Workspaces & Diff Review

**Status:** Approved by the user on 2026-12-08.

## Goal

Make Kestrel's everyday chat flow useful without Advanced Mode while preserving the current
progressive-disclosure model. Users should be able to choose an assistant, invoke a skill with
`@` completion, and work in any selected folder. Project setup should stay short; technical
project customization and skill authoring remain in Advanced Mode.

## Product decisions

- Simple Mode exposes assistant selection and `@skill` completion in the chat composer. The
  existing Assistants and Skills authoring views remain behind Advanced Mode.
- Discover user-installed skills from `~/.agents/skills` alongside Kestrel's own global skill
  directory and active-project skill directories. Files in the user's directory are discovered
  as external input and are not moved or copied as part of discovery.
- Project creation starts with a name and a native folder chooser. Additional project settings
  remain available under a collapsed “More options” section. A selected folder supplies its name
  when the name is blank. Workspaces need not contain a Git repository for file creation tools.
- Tool approval dialogs make the requested action, target, and relevant arguments easy to inspect,
  with clear allow/deny actions and no accidental approval on dismissal.
- Agent activity appears in the conversation as it happens: planning, each tool starting, approval
  needed, tool result, and completion/failure. Activity updates are reliable control events and
  must not be mixed with or dropped as streaming text deltas.
- Staged diff review uses a large responsive dialog with file navigation, readable unified diffs,
  per-file status, and explicit accept/apply and reject actions. Keep the existing SHA-256 stale
  write protection and do not write changes before approval.
- Preserve the user's current uncommitted edits; tests and implementation should build on them.

## Boundaries

Business logic remains in `kestrel-core`/`kestrel-storage`; `kestrel-ui` dispatches commands and
renders state; the desktop adapter owns native folder dialogs. No new crate is needed. Discovery
of `~/.agents/skills` must remain optional when the home directory or skill directory is absent.

## Verification

Use failing-first tests for skill discovery/source precedence, simple-mode assistant and skill
completion, project-folder selection and simplified creation, approval-dialog usability, ordered
agent activity, diff-review usability, and staged file creation in a non-Git workspace. Run the
focused tests after each change and the workspace verification commands before completion. Live
Lemonade verification is not part of these UI and workspace changes.
