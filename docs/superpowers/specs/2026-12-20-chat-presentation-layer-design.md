# Chat Presentation Layer — Clean Conversation UX & Adaptive Execution Visibility

**Date:** 2026-12-20  
**Status:** Ready for user approval (builder check resolved)  
**Target Crates:** `crates/core` (`kestrel-core::presentation`), `crates/ui-egui` (`activity_view`, `chat_view`, `agent_panel`, `activity_page`)  
**Related Specs & Constraints:** `AGENTS.md`, `ui-ux-roadmap.md`, Task 96410 (Auto-Harness), Task 62841 (Evaluation Framework)

---

## 1. Intent & Why

Today, Kestrel's main chat view exposes internal execution noise directly inside the conversation:
- Every assistant reply shows `Assistant · <model_id>` above the message (`chat_view.rs:1330`) and `142.9 tok/s · 3178 prompt / 31 completion` below it (`chat_view.rs:3895`).
- `render_activity_card` (`activity_view.rs`) repeats status labels (`Completed (1 tool action)` + `[Completed]` badge + `Assistant · 1 tool`).
- A separate `MessageRole::Tool` row renders a **duplicate** `> Use search [Done]` card outside the activity card (`chat_view.rs:1274`).

The user wants a calm, conversation-first chat experience inspired by ChatGPT and Open WebUI:
> *Show the result by default. Reveal execution details only when relevant.*

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- Introduce a pure, read-only projection layer (`kestrel_core::presentation`) converting existing runtime state (`AgentTaskProjection` from `kestrel_core::activity`, `Message`, `Message::usage: Option<TokenUsage>`, `BackgroundJobRecord`, and active approval status) into UI-ready presentation models.
- Always **merge** `MessageRole::Tool` rows (and empty intermediate multi-round `Assistant` rows carrying only `tool_calls`) into the owning `AssistantTurn::tool_group` — never render a duplicate `> Use search [Done]` card outside the group in either Simple or Advanced Mode.
- **Unify all 3 activity surfaces** (`chat_view.rs`, `agent_panel.rs`, `activity_page.rs`) on `ToolActivityGroupView`, preserving `steps`, `partial_results`, `artifacts` (`Review diff`), `parallel_group_id`, `interrupted_by_restart`, and active-task `Stop`.
- Keep the existing blocking approval modal (`app.rs:522`) as the single interactive Approve/Deny surface (`Allow once` / `Deny`, `Esc`, preview, risk/scope, SHA-256), while rendering a lightweight **non-collapsed read-only `ApprovalRequest` status card** inline inside the chat when an approval is pending.
- Keep the existing live **`HarnessId` pill strictly in the composer toolbar** (since `HarnessId` is per-conversation, not per-message) to avoid duplicate pills or retroactively mislabeling older turns after a harness switch.
- Enforce **two global visibility modes** reusing `AppSettings::advanced_mode` (no third mode flag), plus **local per-group expansion** (`>`):
  - **Simple Mode** (`advanced_mode == false`): clean assistant response, minimal generation indicator, discrete contextual harness pill (when non-`Chat`), compact grouped tool summary (e.g. `✓ Concluído (3 ações) >`), non-collapsed approval cards, and plain-language errors. Zero raw model IDs, tool IDs, JSON payloads, prompt/completion tokens, or `tok/s`.
  - **Expanded Details** (local toggle inside any mode): human-readable title, description, tools used, status, duration, operation count, output summary, failure explanation, related resources, and approval history. Raw JSON/IDs remain hidden unless `advanced_mode == true`.
  - **Advanced / Developer Mode** (`advanced_mode == true`): model/provider info, TTFT (when available), prompt/completion tokens, `tok/s`, context utilization (when available), internal tool names/IDs/arguments, protocol validation metadata, and event sequence inside the expanded group / developer trace panels.
- **Zero layout shift hover actions (Option A — approved):** fixed reserved strip (`~26 px` tall) below every message, rendered at `alpha = 0.0` outside hover/focus, showing frequent actions directly (`Copy`, `Edit`, `Regenerate` in 1 click) and secondary actions (`Fork`, `Delete`, and contextual extras) inside `⋯`.
- Maintain **incremental state per `message_id` / `task_id`** so completed blocks remain frozen during streaming, **0 idle repaints**, and **zero extra LLM calls**.

### Non-Goals
- Replacing `AgentEventDispatcher`, `AgentEvent`, `AgentTaskProjection`, `PermissionManager`, or SQLite persistence.
- Adding a new global settings toggle or changing SQLite schema versions.
- Changing how tools execute, retry, or store raw `MessageRole::Tool` rows (kept intact in SQLite for auditing and Evaluation Framework Task 62841).
- Rewriting `kestrel-cli` in this task (though `kestrel-core::presentation` stays UI-free so `kestrel-cli` can adopt it later).

### Anti-Goals
- Creating a duplicate event bus, mirror `AgentEvent` enum, or parallel metrics collector.
- Hiding an `ApprovalRequired` prompt or critical `Failed` tool/agent item inside a collapsed group.
- Fabricating progress, hiding partial failures, or silently swallowing errors.
- Introducing any `std::process`, SQLite, HTTP, or permission logic into `crates/ui-egui`.

## 3. Architectural Constraints

- **Ports & Adapters (`AGENTS.md`):** `kestrel-core::presentation` has zero dependency on `egui`, `rusqlite`, `reqwest`, or `kestrel-providers`.
- **`unsafe_code = "forbid"`** workspace-wide.
- **Event-driven repaint only:** zero idle repaints when no task/stream is active.
- **AccessKit & WCAG 2.2 AA:** keyboard focusable hover controls (focus forces `alpha = 1.0`), semantic labels, tooltips (single tooltip — never duplicate `.tooltip()` + `.on_hover_text()`), Dark/Light token parity.

## 4. Approaches Considered

| Approach | Description | Trade-offs | Decision |
| --- | --- | --- | --- |
| **1. `kestrel-core::presentation` pure incremental projection** | New headless module in `kestrel-core` projecting `AgentTaskProjection` + `Message` + `TokenUsage` + `HarnessId` + `BackgroundJobRecord` + approval state into typed presentation models. `activity_view.rs` and `chat_view.rs` become thin renderers. | One focused new module in `kestrel-core` + localized refactor in `activity_view.rs`/`chat_view.rs`. Fully unit-testable without `egui`, strictly enforces Ports & Adapters, zero duplicate event bus. | **Selected** |
| **2. Extend `AgentTaskProjection` in `activity.rs` + filter in `egui`** | Add display helpers onto `AgentTaskProjection` and keep hiding/formatting rules in `chat_view.rs`. | Slightly less boilerplate upfront, but mixes runtime projection with UI visibility rules and couples filtering logic to `egui`. | Rejected |
| **3. Projection inside `crates/ui-egui`** | Leave `kestrel-core` untouched and place projection/error translation in `kestrel-ui`. | Zero core changes, but traps domain error translation and visibility policy inside the UI crate (not reusable by `kestrel-cli` or core unit tests). | Rejected |

## 5. Exact Existing Inputs (Verified Against Codebase)

No duplicate mirror enum is introduced. `kestrel_core::presentation` reads directly from:
- **`kestrel_core::activity::AgentTaskProjection`** (folded from the 18 `AgentEvent` / `AgentEventPayload` variants: `AgentStarted`, `StatusUpdated`, `PlanCreated`, `StepStarted`, `StepCompleted`, `StepFailed`, `ToolStarted`, `ToolProgress`, `ToolCompleted`, `ToolFailed`, `TextDelta`, `ArtifactCreated`, `ApprovalRequired`, `AgentWaiting`, `AgentResumed`, `AgentCompleted`, `AgentFailed`, `AgentCancelled`).
  - Note: `kestrel_core::activity::ToolActivityView` is distinct from `kestrel_ui::state::ToolActivityView` (legacy per-call phase map keyed by `(ConversationId, call_id)`). During consolidation, the projection reads `AgentTaskProjection::tools` as authoritative and only falls back to legacy per-call metadata when no `AgentTaskProjection` exists for that turn.
- **`kestrel_core::domain::Message` & `TokenUsage`** (`prompt_tokens`, `completion_tokens`, `total_tokens`, `tokens_per_second`, plus `error_code`, `error_message`, `metadata`, `role`, `status`, `model_id`, `provider_id`).
- **`kestrel_core::harness::HarnessId`** (routed automatically per conversation).
- **`kestrel_core::domain::BackgroundJobRecord`** (job indicator updates).

*(Builder note: `AgentEventPayload` does not carry token counts, TTFT, or harness switch events. Composing them directly from `Message::usage`, `HarnessId`, and `BackgroundJobRecord` avoids duplicating events.)*

## 6. Design Specification (`kestrel_core::presentation`)

### 6.1 Visibility Mode
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibilityMode {
    Simple,   // AppSettings::advanced_mode == false
    Advanced, // AppSettings::advanced_mode == true
}

impl VisibilityMode {
    pub const fn from_advanced_mode(advanced: bool) -> Self {
        if advanced { Self::Advanced } else { Self::Simple }
    }
}
```
Reuses `AppSettings::advanced_mode` exclusively — no third flag.

### 6.2 Core Presentation Models
- **`PresentationBlock`** (ordered turn entries produced for the chat view):
  - `UserMessage { message_id, content, rev }`
  - `AssistantTurn { message_id, content, reasoning, status, generation_indicator: Option<GenerationIndicatorView>, tool_group: Option<ToolActivityGroupView>, approval_cards: Vec<ApprovalRequestView>, error: Option<ExecutionErrorView>, metrics: Option<InferenceMetricsView>, dev_trace: Option<DeveloperTraceView> }`
  - Notice: **`MessageRole::Tool` rows and empty intermediate multi-round `Assistant` rows carrying only `tool_calls` are never emitted as standalone `PresentationBlock`s.** Their metadata/results are folded into the owning final/active `AssistantTurn::tool_group` (matching by `tool_call_id` / `task_id` / preceding turn order).
  - The live **`HarnessId` pill remains exclusively in the composer toolbar** (per-conversation state, avoiding duplicate pills or mislabeled historical turns).
- **`ToolActivityGroupView`** *(unified across `chat_view.rs`, `agent_panel.rs`, and `activity_page.rs`)*:
  - `group_key: String` (stable: `task_id` or `message_id`, never timestamp-only)
  - `task_id: Option<AgentTaskId>`
  - `state: ActivityState`
  - `can_stop: bool` (surfaces active-task `Stop` action)
  - `summary_label: String` — single non-redundant label (e.g. `Running 2 actions…`, `Completed (3 actions)`, `1 failed · 2 completed`, `Requires approval`, `Cancelled`)
  - `duration_label: Option<String>` (e.g. `4.8s`)
  - `steps: Vec<ActivityStepView>` (preserves `PlanCreated` / `Step*` timeline details inside expanded view and `agent_panel`/`activity_page`)
  - `items: Vec<ToolActivityItemView>` (human title, description, status, duration, optional `parallel_group_id`, optional output summary, optional error view, optional `raw_tool_name`/`tool_call_id`/`raw_args` sourced from `metadata["tool_calls"]` and populated **only** in `VisibilityMode::Advanced`)
  - `partial_results: Vec<PartialResultRef>`
  - `artifacts: Vec<ActivityArtifactView>` (preserves `ArtifactCreated` + `Review diff` action)
  - `interrupted_by_restart: bool`
  - `auto_expand: bool` — **true whenever any item is `ActivityState::RequiresApproval` or a critical (non-recoverable) `ActivityState::Failed`**
  - `partial_success: bool` — true when group contains both `Completed` and `Failed` items
  - `related_resources: Vec<String>`
  - `approval_history: Vec<ActivityApprovalView>`
- **`ExecutionErrorView`**:
  - Structured plain-language translation mapping **Kestrel's actual `chat_service.rs:386` error codes** explicitly (`unreachable`, `auth`, `insecure_endpoint`, `invalid_endpoint`, `timeout`, `model_not_found`, `context_limit`, `out_of_memory`, `rate_limited`, `cancelled`, `unsupported`, `protocol_error`), plus `AgentEventPayload::ToolFailed`'s `recoverable` flag without adding brittle text parsing or changing runtime events in v1.
  - Fields: `headline`, `what_happened`, `can_continue: bool`, `requires_user_action: bool`, `recovery_label: Option<String>`, `technical_details: Option<String>` (populated when expanded or in `Advanced`).
- **`ApprovalRequestView`**:
  - Lightweight, **non-collapsed read-only status callout** rendered inline in chat outside the tool collapse box when unresolved (`approval_id`, `title`, `description`, `tool_call_id` only in `Advanced`). Interactive `Allow once` / `Deny`, `Esc`, preview, risk/scope, and SHA-256 remain exclusively in the existing blocking modal (`app.rs:522`).
- **`InferenceMetricsView`** (always `None` in `VisibilityMode::Simple`; strictly read-only over existing fields in v1):
  - `provider_id`, `model_id`, `prompt_tokens`, `completion_tokens`, `tokens_per_second`, `total_duration_ms` (derived from `completed_at - created_at` when both exist), `ttft_ms: Option<u64>` (`None` in v1 unless present in memory), `context_utilization: Option<f32>` (`None` in v1 unless present).
- **`DeveloperTraceView`** (always `None` in `VisibilityMode::Simple`):
  - `task_id`, `last_sequence`, `timeline_event_count`, `status_source`, `raw_error_code` (from `Message::error_code`), `recovery_attempts: Option<u32>` (`None` in v1).

### 6.3 Event-to-Presentation Mapping
| Existing Source Event / Field | Presentation Result |
| --- | --- |
| `AgentStarted` | Creates/anchors `ToolActivityGroupView` for `(message_id / task_id)` |
| `StatusUpdated` | Updates group header status without overwriting terminal runtime state |
| `TextDelta` (or streaming `Message`) | Incremental `AssistantTurn` content (frozen completed blocks untouched) |
| `ToolStarted` / `ToolProgress` | Pending/Running item inside parent `ToolActivityGroupView` |
| `ToolCompleted` | Completed item (collapsed summary when group is closed) |
| `ToolFailed` | `ExecutionErrorView` on item; sets `auto_expand = true` if `!recoverable` |
| `ApprovalRequired` | Non-collapsed `ApprovalRequestView` + `auto_expand = true` |
| `AgentWaiting` / `AgentResumed` | Updates `GenerationIndicatorView` / group state |
| `AgentCompleted` / `AgentFailed` / `AgentCancelled` | Finalizes group state, duration, and summary/error banner |
| `Message::usage` | `None` in `Simple`; `InferenceMetricsView` in `Advanced` |
| `HarnessId` (non-`Chat`) | Subtle contextual pill (`Analisando código`, `Analisando documento`, `Pesquisando fontes`, `Modo Socrático`) |
| `BackgroundJobRecord` | Compact activity notification / status indicator (existing `Activity` view) |

Out-of-order, duplicated, delayed, and missing events are handled gracefully by delegating task folding to `AgentTaskProjection` (which tracks monotonic `last_sequence`), deduplicating `tool_call_id`s in place, and falling back to safe default labels when start/end pairs are missing.

### 6.4 Incremental State (`ConversationPresentationCache`)
- Stores frozen `PresentationBlock`s keyed by `(message_id, content_revision, visibility_mode)` plus the active turn's `task_id` + `last_sequence`.
- Completed turns are **never rebuilt** when streaming deltas or `ToolProgress` events arrive on the active leaf turn.
- Preserves per-group `expanded_groups: HashSet<String>` across in-place updates; `auto_expand` forces visibility while unresolved even if the user had previously collapsed the group.

### 6.5 UI Components (`crates/ui-egui`)
Replace direct raw event interpretation in `activity_view.rs`, `chat_view.rs`, `agent_panel.rs`, and `activity_page.rs` with focused reusable renderers:
- `AssistantResponse` (clean Markdown via `MarkdownBlockCache`, no model header in Simple Mode, no appended telemetry)
- `GenerationIndicator` (subtle spinner/label when streaming or loading model)
- `ToolActivityGroup` & `ToolActivityDetails` (single non-redundant header: icon + summary + duration + `>`; expands locally to human-readable rows; raw IDs/JSON only in `Advanced`)
- `ExecutionError` (plain-language card with recovery action button + expandable technical details)
- `ApprovalRequest` (explicit non-collapsed card)
- `MessageActionMenu` — **Option A (approved):**
  - Fixed-height reserved strip (`26 px`) below every message.
  - Hidden at `alpha = 0.0` when not hovered or keyboard-focused (zero vertical layout shift!).
  - Direct 1-click buttons: `Copy`, `Edit`, `Regenerate` (when applicable).
  - Secondary actions in `⋯` popup menu: `Fork`, `Delete`, and `Copy Diagnostics` (errors).
  - Touch/keyboard-accessible: focusing any button inside the strip reveals it at `alpha = 1.0`.
- `InferenceMetricsPanel` & `DeveloperTracePanel` (rendered strictly when `advanced_mode == true`).

## 7. Settled Engineering Calls (From Builder Check)
- **Strictly read-only v1:** no changes to SQLite schema, `AgentEventPayload`, or `TokenUsage`. Missing Advanced Mode fields (`ttft_ms`, `context_utilization`, `recovery_attempts`) stay `None`/omitted in v1; `raw_args` are read from `Message::metadata["tool_calls"]` when present.
- **Real error codes:** `ExecutionErrorView` maps `chat_service.rs:386`'s exact codes plus `ToolFailed.recoverable` without brittle string matching.
- **Virtualization granularity:** `VirtualMessageListCache` continues indexing one block per rendered turn (`PresentationBlock` slice matching visible user/assistant turns, never standalone `MessageRole::Tool` or empty tool-call rows).
- **Output summary truncation:** `ToolActivityDetails` truncates very long output summaries to ~400 chars with a `"Show full"` toggle in `Advanced Mode`.
- **Legacy matching:** `MessageRole::Tool` merging matches by `tool_call_id` first and falls back to the preceding `Assistant` turn cleanly.
- **Copy language:** keep copy concise and consistent with the surrounding Kestrel UI labels.

## 8. Verification Plan

1. **Unit tests (`crates/core/tests/chat_presentation.rs`):**
   - Full mapping across all 18 `AgentEvent` categories + `Message::usage` + `HarnessId`.
   - Stable grouping by `message_id`/`task_id` (no timestamp-only merging).
   - Duplicate/out-of-order/delayed/missing events.
   - `MessageRole::Tool` always merged (never standalone) in both `Simple` and `Advanced`.
   - Partial success (`Completed` + `Failed` siblings both preserved).
   - Auto-expand invariant for `RequiresApproval` and non-recoverable `Failed`.
   - Plain-language error translation across all 8 error categories.
   - Visibility filtering (`Simple` strips IDs/tokens/`tok/s`/raw args; `Advanced` preserves them).
   - Incremental cache does not recompute frozen completed turns on active-turn delta.
2. **UI integration tests (`crates/ui-egui/tests/chat_presentation_ui.rs`):**
   - 4 high-risk visual scenarios: (1) streaming response with grouped tools & zero duplicate `> Use search [Done]`, (2) friendly error + recovery action, (3) non-collapsed approval card in Simple Mode, (4) **zero layout shift** hover action strip (`Copy`, `Edit`, `Regenerate`, `⋯`) verified by exact `Rect` equality before and during hover.
   - Simple Mode hides model ID & `tok/s`; Advanced Mode reveals `InferenceMetricsPanel` & `DeveloperTracePanel`.
   - **0 idle repaints** when settled across both modes.
3. **Workspace verification:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --offline --locked -- -D warnings`
   - `cargo test --workspace --offline --locked`
