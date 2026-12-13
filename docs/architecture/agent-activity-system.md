# Real-Time Agent Activity & Feedback System Architecture

**Status:** Implemented (`kestrel-core::activity`, SQLite `v6`, `kestrel-ui::activity_view`)  
**Design Direction:** `Observe → Understand → Review → Control`

---

## 1. Goals & Architectural Invariants

The Real-Time Agent Activity & Feedback System gives users immediate, truthful visibility into what Kestrel's agents are doing while a task is running — without leaking provider-specific streaming details into the UI, blocking inference/tool execution, fabricating progress percentages, or introducing a parallel duplicate event bus.

Core invariants preserved:
- **Zero business logic or I/O in `kestrel-ui`:** the UI passively renders deterministic `AgentTaskProjection` snapshots folded from `ControlEvent::AgentEvent` and `ControlEvent::AgentActivityLoaded`.
- **Provider-independent:** `kestrel-providers` normalizes OpenAI-compatible, Lemonade, and `llama.cpp` streams into `ChatStreamEvent`; `kestrel-core` owns all `AgentEvent` generation and orchestration.
- **No fabricated progress:** `ProgressIndicator` only reports a percentage when real determinate (`current / total`) or step-based (`completed / total`) progress exists; unmeasurable work remains `Indeterminate`.
- **Reliable critical events vs. coalescible deltas:** critical lifecycle events travel over Kestrel's bounded `ControlEvent` channel with async backpressure (`emit_control_event`); high-frequency `TextDelta` fragments route exclusively through `StreamDeltaCoalescer` (<=60 Hz / 16 ms repaint window) and are never persisted token-by-token to SQLite.
- **Zero idle repaints:** animated spinners and indeterminate bars render strictly while `ActivityState::Running`; all settled, waiting, approval-gated, failed, and recovered states settle to **0 idle repaints**.
- **Secret hygiene:** `AgentEventPayload::sanitized()` redacts bearer tokens, API key prefixes (`sk-*`, `ghp_*`, `AKIA*`, etc.), `key=value` secret assignments, and `keyring:*` references before UI delivery or SQLite persistence.

---

## 2. Crate Ownership & Data Flow

```mermaid
flowchart LR
    P["kestrel-providers<br/>(SSE / ToolCall normalization)"] --> R["kestrel-core::runtime & agent<br/>(Planner, Executor, ToolRegistry, JobRunner)"]
    R --> D["kestrel-core::activity<br/>AgentEventDispatcher"]
    D -->|TextDelta| C["StreamDeltaCoalescer<br/>(<=60 Hz, ordered)"]
    D -->|Critical Lifecycle| CE["Bounded ControlEvent Channel<br/>(async backpressure)"]
    D -->|Broadcast Fanout| SUB["Subscribers (CLI / Tests)"]
    D -->|Sanitized Lifecycle Only| DB["kestrel-storage<br/>SQLite v6 (agent_activity_events)"]
    C --> UI["kestrel-ui::state & activity_view<br/>(AgentTaskProjection -> egui)"]
    CE --> UI
    DB -->|LoadConversation + Recovery| CE
```

### Module Map
| Crate | Module | Responsibility |
|---|---|---|
| `kestrel-core` | `src/activity.rs` | Typed 18-event `AgentEvent` contract, `ActivityState`, `ProgressIndicator`, `PartialResultRef`, secret sanitizer, deterministic status generator, `ToolProgressReporter`, `AgentEventDispatcher`, pure `AgentTaskProjection` reducer. |
| `kestrel-core` | `src/agent.rs`, `src/structured.rs`, `src/tools.rs`, `src/runtime.rs` | Emits lifecycle, plan, step, parallel tool (`parallel_group_id`), real tool progress, approval/waiting/resume, validation retry, artifact (`StagedEdit`), and `JobRunner` events. |
| `kestrel-core` | `src/ports/storage.rs` | `AgentEventRepository` port trait. |
| `kestrel-storage` | `src/migrations.rs`, `src/sqlite.rs` | SQLite schema `v6` (`agent_activity_events` with `UNIQUE(task_id, sequence)`), automatic per-session retention pruning (`MAX_PERSISTED_EVENTS_PER_SESSION = 500`), and startup recovery marking orphaned active tasks as `agent_cancelled` (`interrupted_by_restart = true`). |
| `kestrel-ui` | `src/state.rs`, `src/activity_view.rs`, `src/chat_view.rs`, `src/agent_panel.rs` | Folds `ControlEvent::AgentEvent` and `ControlEvent::AgentActivityLoaded` into `UiViewState::agent_tasks`; renders reusable Compact Activity View, Expanded Activity Timeline, parallel tool groups, partial results, and Stop/Review actions consistently in chat and `Agent workspace → Activity`. |
| `apps/desktop`, `apps/cli` | `src/main.rs`, `src/runtime.rs` | Wires `SqliteStore` as `AgentEventRepository` into `CoreDependencies`. |

---

## 3. Unified Event Contract (`AgentEvent`)

Every event carries `event_id` (ULID), `task_id` (ULID), optional `session_id` (`ConversationId`), strictly monotonic `sequence` per task, `timestamp` (Unix ms), `event_type`, and typed `payload`:

- **Task Lifecycle:** `AgentStarted`, `StatusUpdated`, `AgentWaiting`, `AgentResumed`, `AgentCompleted`, `AgentFailed`, `AgentCancelled`.
- **Plan & Steps:** `PlanCreated`, `StepStarted`, `StepCompleted`, `StepFailed`.
- **Tools & Progress:** `ToolStarted` (with optional `parallel_group_id`), `ToolProgress`, `ToolCompleted` (with `duration_ms` and optional `PartialResultRef`), `ToolFailed`.
- **Streaming, Artifacts & Approvals:** `TextDelta`, `ArtifactCreated`, `ApprovalRequired`.

---

## 4. Persistence & Restart Recovery (SQLite `v6`)

- **Table:** `agent_activity_events(event_id PRIMARY KEY, task_id, session_id FK ON DELETE CASCADE, sequence, timestamp, event_type, payload_json, UNIQUE(task_id, sequence))`.
- **High-volume safeguards:** `TextDelta` is never persisted; `ToolProgress` is throttled in-memory (50 ms default) and skipped from SQLite persistence; completed sessions are pruned to the newest `500` events.
- **Startup recovery:** `recover_orphaned_streams()` detects any `task_id` lacking a terminal event (`agent_completed`, `agent_failed`, `agent_cancelled`) and appends a synthetic `agent_cancelled` record (`interrupted_by_restart = true`, `"Interrupted by previous shutdown"`). `AgentTaskProjection::mark_recovered_if_active()` provides defense-in-depth so recovered tasks can never appear actively running after a restart.

---

## 5. Verification & Performance Measurements

Validated on local dev build (`cargo test --offline --locked`):
- **High-frequency token stream (`agent_activity_system`):** 10,000 `TextDelta` chunks coalesced into 1 ordered `StreamDelta` with 0 SQLite writes and 0 `ControlEvent` pressure in **13.20 ms** (~757k deltas/s).
- **Concurrent multi-task delivery (`agent_activity_system`):** 1,000 critical lifecycle events across 4 concurrent tasks delivered with strict per-task monotonic sequencing and 0 dropped events in **5.89 ms** (~170k events/s).
- **SQLite `v6` persistence & crash recovery (`agent_activity_storage`):** verified raw-file zero-secret redaction, `TextDelta` exclusion, post-restart interruption recovery, retention pruning, and conversation cascade delete.
- **UI & steady-state responsiveness (`agent_activity_ui`):** verified Compact View, Expanded Timeline, concurrent tool grouping, partial results tagging, approval callout, post-restart recovery rendering, **29.43 ms** steady-state unoptimized debug frame for a 24-tool expanded timeline, and **0 idle repaints** once settled.

Design review artifact (strictly non-runtime): [`docs/implementation/prototypes/agent-activity-ui.html`](../implementation/prototypes/agent-activity-ui.html).
