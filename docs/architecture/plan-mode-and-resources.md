# Plan Mode UX, Unified Message Resource References & Integrated File Preview System

**Status:** Implemented on `feat/m10-6a-goal-integrity` (SQLite schema `v7`).  
**Design prototype (review reference only, zero runtime dependency):** [plan-mode-and-resources-ui.html](../implementation/prototypes/plan-mode-and-resources-ui.html).

---

## 1. Crate Boundaries & Component Responsibilities

| Layer | Module | Responsibility |
|---|---|---|
| `kestrel-core` | `crates/core/src/resources.rs` | `ResourceId` (ULID), `Resource`, `ResourceType`, `ResourceOrigin`, `ResourceLifecycleState`, `MessageBlock`, `MessageResourceLink`, `PreviewKind`, `ResourcePreviewPayload`, workspace path & scope security validation (`validate_safe_relative_path`, `validate_resource_access`), CSV tabular parser. |
| `kestrel-core` | `crates/core/src/plan_mode.rs` | `PlanId`, `ExecutionPlan`, `PlanLifecycleState`, `PlanOperationClass`, `PlanFileImpact`, `ClarificationQuestion`, `PlanRevisionEntry`, `PlanCompletionSummary`, `PlanValidator` (DAG acyclicity, reorder guard, path & clarification validation), `PlanManager` (audited edits, revision-specific approval, checkpoint pause/resume, non-idempotent recovery guard). |
| `kestrel-core` | `crates/core/src/ports/storage.rs` & `runtime.rs` | `ResourceRepository` & `PlanRepository` ports, automatic resource registration on user attachments and `propose_edit` staged edits, `OpenResourcePreview` read-only resolution, Plan Mode command handlers synced with `GoalContract`. |
| `kestrel-storage` | `crates/storage/src/migrations.rs` & `sqlite.rs` | SQLite `v7` migration (`resources`, `message_resources`, `execution_plans`, `plan_revisions`), startup orphan recovery marking interrupted `planning`/`executing` plans as `interrupted` without re-running non-idempotent steps. |
| `kestrel-ui` | `crates/ui-egui/src/plan_view.rs`, `resource_view.rs`, `chat_view.rs`, `agent_panel.rs` | Pure presentation components: collapsible Plan Mode card (collapsed steps by default), inline file reference chips, attachment/artifact/modified cards, prototype-aligned Chat Header with Plan Mode badge, scrollable separated `@skill` picker, and deduplicated read-only Resource Preview tabs inside Agent Workspace. |
| `apps/desktop` & `apps/cli` | `main.rs`, `runtime.rs` | Composition wiring `.with_resources(sqlite.clone()).with_plans(sqlite.clone())`. |

---

## 2. Key Architectural & Security Decisions

1. **Stable `ResourceId` (ULID) instead of raw paths:** Message blocks reference resources solely by `ResourceId`. Physical storage keys remain internal to storage; display paths are strictly normalized project-relative POSIX paths.
2. **Defense-in-depth access control:** `validate_safe_relative_path` rejects absolute paths, `~`, Windows drive qualifiers, `..` traversal, NUL bytes, and sensitive credential patterns (`.env*`, `.ssh/*`, `.aws/*`, `*.pem`, `*.key`). `validate_resource_access` enforces project and session boundaries before opening previews.
3. **Read-only previews by default:** Previews never execute untrusted content or mutate files on disk. File edits remain strictly gated through Kestrel's staged diff (`Accept & Apply` / `Reject`) workflow.
4. **Revision-specific Plan approval:** `ExecutionPlan::approved_revision` binds user approval to a specific validated revision. Material edits (`edit_step`, `add_step`, `remove_step`, `add_requirement`) bump `revision`, clear `approved_revision`, and require renewed approval before execution.
5. **Safe crash/restart recovery:** On startup, `recover_orphaned_streams()` transitions any persisted `planning` or `executing` plan to `interrupted` and marks any in-flight `non_idempotent` step (`CommandExecution`, `FileDeletion`, `ExternalIntegration`) as `blocked` so recovery never blindly repeats side-effecting operations.
6. **Goal Integrity remains authoritative:** Approving or rejecting an `ExecutionPlan` synchronizes with the session's anchored `GoalContract` (`PolicyGate` remains enforced independently on every tool execution).

---

## 3. Approved UX Review Outcomes

Validated via [plan-mode-and-resources-ui.html](../implementation/prototypes/plan-mode-and-resources-ui.html):
- Clicking any file reference chip or card opens **Agent Workspace → Files/Preview** automatically with deduplicated tabs, preserving Chat scroll position.
- Plan Review steps stay **collapsed by default** and expand on demand via `Details`.
- Chat Header adopts the prototype's clean `1px` bottom border, `SemiBold` title, Project pill, and Plan Mode status pill.
- `@skill` autocomplete uses a bounded `ScrollArea` (`max_height: 240px`) with distinct bordered rows separated clearly between items.

---

## 4. Known Limitations & Deferred Work

- **Binary image rendering inside `PreviewKind::Image`:** Currently displays image metadata and attachment preview summary in `resource_view.rs`; full decoded texture preview inside Workspace Panel will integrate with `egui_extras` / `fastframe` image loaders in `M11`.
- **Automatic LLM Plan Generation Loop:** The domain model, SQLite `v7` persistence, runtime command handlers, Goal Contract sync, and full `egui` Plan Mode UX are complete; automatic multi-turn LLM structured plan synthesis will connect directly to `AppCommand::UpsertExecutionPlan` as part of the `M10.6b`/`M11` agent loop upgrades.
