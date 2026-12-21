# Chat Presentation Layer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement a pure read-only `kestrel-core::presentation` layer and migrate `chat_view.rs`, `activity_view.rs`, `agent_panel.rs`, and `activity_page.rs` to render clean, adaptive execution visibility (`Simple` vs `Advanced`) with merged `MessageRole::Tool` groups and zero-layout-shift hover actions.

**Architecture:** `crates/core/src/presentation.rs` folds existing runtime types (`AgentTaskProjection`, `Message`, `TokenUsage`, `BackgroundJobRecord`, pending approval summary) into typed presentation models (`PresentationBlock`, `ToolActivityGroupView`, `ExecutionErrorView`, `ApprovalRequestView`, `InferenceMetricsView`, `DeveloperTraceView`) with an incremental `ConversationPresentationCache`. `crates/ui-egui` replaces raw event rendering and duplicate `MessageRole::Tool` cards with unified reusable renderers while keeping the existing blocking approval modal (`app.rs:522`) as the sole interactive Approve/Deny surface and the live `HarnessId` pill strictly in the composer toolbar.

**Tech Stack:** Rust 2024 edition (`MSRV 1.98.0`), `egui`/`eframe 0.38.0`, `fastframe v0.19.0`, `serde_json`, `cargo test` / `cargo clippy --workspace --all-targets -- -D warnings`.

**Spec:** [`docs/superpowers/specs/2026-12-20-chat-presentation-layer-design.md`](file:///home/heus/Work/kestrel/docs/superpowers/specs/2026-12-20-chat-presentation-layer-design.md)

## Global Constraints

- **Strictly read-only v1:** Zero SQLite schema changes, zero changes to `AgentEventPayload` or `TokenUsage`, zero duplicate event buses or metrics collectors, zero third mode flag alongside `AppSettings::advanced_mode`.
- **Workspace-wide `unsafe_code = "forbid"`** and Ports & Adapters (`kestrel-core::presentation` must not depend on `egui`, `rusqlite`, `reqwest`, or `kestrel-providers`).
- **Event-driven repaint only:** Strictly **0 idle repaints** when settled across both `Simple` and `Advanced` modes.
- **Zero layout shift hover actions (Option A):** Fixed reserved strip (`~26 px`) below every message, rendered at `alpha = 0.0` outside hover/keyboard focus; `Copy`, `Edit`, `Regenerate` direct (1 click); `Fork`, `Delete`, and `Copy Diagnostics` inside `⋯` menu.
- **Single tooltip per control:** Never combine `fastframe_ui::Button::tooltip(...)` with `.on_hover_text(...)`.
- **No duplicate `HarnessId` pill:** Live harness pill stays exclusively in the composer toolbar (`chat_view.rs:2814`).
- **Existing approval modal preserved:** `app.rs:522` remains the sole interactive Approve/Deny surface; inline `ApprovalRequest` cards in chat are non-collapsed read-only status callouts.

## Review Focus

1. **Multi-round tool loop where an earlier `Assistant` message is empty + `tool_calls`, followed by `Tool` rows, followed by a final prose `Assistant` message:** All tool items must fold into the final prose `AssistantTurn::tool_group` without leaving an orphaned empty turn or duplicate card.
2. **Legacy persisted conversation with `MessageRole::Tool` rows but no `AgentTaskProjection` in memory:** Must still merge cleanly into the owning `AssistantTurn::tool_group` (matching by `tool_call_id` first, then preceding `Assistant` turn) and never render a standalone `> Use search [Done]` card.
3. **User collapses a group, then a `RequiresApproval` or non-recoverable `ToolFailed` event arrives:** `auto_expand = true` must force visibility while unresolved, without erasing the user's prior manual preference for unrelated groups.
4. **Long JSON/tool output summaries (> 400 chars) in `Simple` vs `Advanced`:** `Simple` hides raw JSON arguments and internal IDs; `Advanced` truncates display at ~400 chars with a `"Show full"` toggle so card heights stay bounded.
5. **Keyboard-focusing a button inside the hidden `alpha = 0.0` hover action strip:** Must raise strip visibility to `alpha = 1.0` with focus ring so keyboard navigation remains accessible and causes zero vertical shift of surrounding text.

---

### Task 1: Core Presentation Models & Error Translation (`kestrel-core::presentation`)

**Files:**
- Create: `crates/core/src/presentation.rs`
- Modify: `crates/core/src/lib.rs:1-32` (add `pub mod presentation;`)
- Test: `crates/core/tests/chat_presentation.rs`

**Interfaces:**
- Consumes: `crate::activity::{ActivityApprovalView, ActivityArtifactView, ActivityState, ActivityStepView, AgentTaskId, AgentTaskProjection, PartialResultRef, StatusSource, ToolActivityView}`, `crate::domain::{ConversationId, Message, MessageId, MessageRole, MessageStatus, ProviderId, ModelId, TokenUsage}`.
- Produces:
  - `pub enum VisibilityMode { Simple, Advanced }` with `pub const fn from_advanced_mode(advanced: bool) -> Self`.
  - `pub struct ExecutionErrorView { pub headline: String, pub what_happened: String, pub can_continue: bool, pub requires_user_action: bool, pub recovery_label: Option<String>, pub technical_details: Option<String> }`
  - `pub fn translate_execution_error(error_code: Option<&str>, raw_error: &str, recoverable: bool, mode: VisibilityMode) -> ExecutionErrorView`
  - `pub struct ApprovalRequestView { pub approval_id: String, pub title: String, pub description: String, pub tool_call_id: Option<String> }`
  - `pub struct InferenceMetricsView { pub provider_id: Option<ProviderId>, pub model_id: Option<ModelId>, pub prompt_tokens: Option<u32>, pub completion_tokens: Option<u32>, pub tokens_per_second: Option<f64>, pub total_duration_ms: Option<u64>, pub ttft_ms: Option<u64>, pub context_utilization: Option<f32> }`
  - `pub struct DeveloperTraceView { pub task_id: AgentTaskId, pub last_sequence: u64, pub timeline_event_count: usize, pub status_source: StatusSource, pub raw_error_code: Option<String>, pub recovery_attempts: Option<u32> }`
  - `pub struct ToolActivityItemView { pub tool_call_id: Option<String>, pub title: String, pub description: String, pub state: ActivityState, pub duration_label: Option<String>, pub parallel_group_id: Option<String>, pub output_summary: Option<String>, pub error: Option<ExecutionErrorView>, pub raw_tool_name: Option<String>, pub raw_args_json: Option<String> }`
  - `pub struct ToolActivityGroupView { pub group_key: String, pub task_id: Option<AgentTaskId>, pub state: ActivityState, pub can_stop: bool, pub summary_label: String, pub duration_label: Option<String>, pub steps: Vec<ActivityStepView>, pub items: Vec<ToolActivityItemView>, pub partial_results: Vec<PartialResultRef>, pub artifacts: Vec<ActivityArtifactView>, pub interrupted_by_restart: bool, pub auto_expand: bool, pub partial_success: bool, pub related_resources: Vec<String>, pub approval_history: Vec<ActivityApprovalView> }`
  - `pub fn project_task_group(task: &AgentTaskProjection, raw_args_by_call_id: &HashMap<String, String>, mode: VisibilityMode) -> ToolActivityGroupView`
  - `pub fn format_duration_ms(ms: u64) -> String`

- [ ] **Step 1: Write failing unit tests in `crates/core/tests/chat_presentation.rs`**
  - `error_translation_covers_real_chat_service_codes_and_recoverable_flag`: assert all 12 `chat_service.rs:386` codes (`unreachable`, `auth`, `insecure_endpoint`, `invalid_endpoint`, `timeout`, `model_not_found`, `context_limit`, `out_of_memory`, `rate_limited`, `cancelled`, `unsupported`, `protocol_error`) produce plain-language `headline`, accurate `can_continue`/`requires_user_action`, and hide `technical_details` in `Simple` while preserving it in `Advanced`.
  - `project_task_group_handles_partial_success_and_auto_expand_invariants`: task with 2 `Completed` tools + 1 non-recoverable `Failed` tool sets `partial_success == true`, `auto_expand == true`, single non-redundant `summary_label` (`"1 failed · 2 completed"`), hides `raw_tool_name`/`raw_args_json`/`tool_call_id` in `Simple`, exposes them in `Advanced`.
  - `project_task_group_auto_expands_unresolved_approval_and_preserves_artifacts_steps_stop`: unresolved approval sets `auto_expand == true`, `can_stop == true` when active, preserves `steps`, `partial_results`, `artifacts`, `parallel_group_id`, `interrupted_by_restart`.

- [ ] **Step 2: Run test to verify failure**
  Run: `cargo test -p kestrel-core --test chat_presentation --offline --locked`
  Expected: FAIL (`unresolved import kestrel_core::presentation`).

- [ ] **Step 3: Implement `crates/core/src/presentation.rs` and export in `crates/core/src/lib.rs`**
  Keep pure Rust (no UI, no I/O). Use exact `chat_service.rs:386` error codes and non-redundant summaries (`Running N actions…`, `Completed (N actions)`, `F failed · C completed`, `Requires approval`, `Cancelled`). Populate `raw_tool_name`, `tool_call_id`, `raw_args_json`, and `technical_details` **only** when `mode == VisibilityMode::Advanced`.

- [ ] **Step 4: Run test to verify pass**
  Run: `cargo test -p kestrel-core --test chat_presentation --offline --locked`
  Expected: PASS (3/3).

---

### Task 2: Conversation Folding & Incremental Cache (`kestrel-core::presentation`)

**Files:**
- Modify: `crates/core/src/presentation.rs`
- Test: `crates/core/tests/chat_presentation.rs`

**Interfaces:**
- Consumes: Task 1 types + `&[Message]`, `&[AgentTaskProjection]`, `Option<ConversationId>`.
- Produces:
  - `pub struct GenerationIndicatorView { pub label: String }`
  - `pub enum PresentationBlock { UserMessage { message_id: MessageId, content: String, content_revision: u64 }, AssistantTurn { message_id: MessageId, content: String, content_revision: u64, reasoning: Option<String>, status: MessageStatus, generation_indicator: Option<GenerationIndicatorView>, tool_group: Option<ToolActivityGroupView>, approval_cards: Vec<ApprovalRequestView>, error: Option<ExecutionErrorView>, metrics: Option<InferenceMetricsView>, dev_trace: Option<DeveloperTraceView> } }`
  - `pub struct ConversationTurnInput<'a> { pub message: &'a Message, pub content_revision: u64 }`
  - `pub struct ConversationPresentationCache { ... }` with:
    - `pub fn new() -> Self`
    - `pub fn project_conversation(&mut self, conv_id: Option<&ConversationId>, turns: &[ConversationTurnInput<'_>], tasks: &[AgentTaskProjection], mode: VisibilityMode, is_leaf_streaming: bool) -> &[PresentationBlock]`
    - `pub fn rebuild_count(&self) -> u64` (for proving incremental freezing in tests)
    - `pub fn clear(&mut self)`
  - `pub fn should_auto_expand_group(group: &ToolActivityGroupView, user_expanded: bool) -> bool`

- [ ] **Step 1: Write failing tests in `crates/core/tests/chat_presentation.rs`**
  - `tool_messages_and_empty_tool_call_assistant_rows_always_merge_into_owning_turn`: test both `Simple` and `Advanced` on a multi-round sequence (`User` -> empty `Assistant(tool_calls)` -> `Tool(search)` -> final prose `Assistant`) and assert strictly 2 blocks emitted (`UserMessage`, `AssistantTurn`), with the tool item merged into `AssistantTurn::tool_group` and `raw_args_json` visible only in `Advanced`.
  - `legacy_tool_messages_without_agent_task_merge_by_call_id_or_preceding_turn`: verify no standalone `MessageRole::Tool` block is ever emitted when `tasks` is empty.
  - `simple_mode_hides_metrics_and_dev_trace_while_advanced_exposes_them`: verify `metrics.is_none()` and `dev_trace.is_none()` in `Simple`, populated (with `ttft_ms: None`, `context_utilization: None`, `recovery_attempts: None`) in `Advanced`.
  - `incremental_cache_freezes_completed_turns_during_streaming_deltas`: push streaming updates to the active leaf turn across 3 calls and assert frozen historical turn blocks are not recomputed (`rebuild_count` increments only for the active leaf turn).
  - `approval_and_critical_failure_override_manual_collapse`: assert `should_auto_expand_group` returns `true` when `auto_expand` is `true` even if `user_expanded == false`, and `false` once resolved.

- [ ] **Step 2: Run test to verify failure**
  Run: `cargo test -p kestrel-core --test chat_presentation --offline --locked`
  Expected: FAIL (`ConversationPresentationCache` / `PresentationBlock` not found).

- [ ] **Step 3: Implement folding & `ConversationPresentationCache` in `crates/core/src/presentation.rs`**
  Key frozen entries on `(message_id, content_revision, mode, task_last_sequence)`. Collect `raw_args` from `Message::metadata["tool_calls"]` (`id` -> pretty JSON `arguments`) for `Advanced` mode only. Match `MessageRole::Tool` rows by `tool_call_id` first, then fall back to the preceding `Assistant` turn. Fold empty intermediate `Assistant` turns (no content, no reasoning, no error, carrying only `tool_calls`) into the following prose `AssistantTurn`.

- [ ] **Step 4: Run test to verify pass**
  Run: `cargo test -p kestrel-core --test chat_presentation --offline --locked`
  Expected: PASS (8/8).

---

### Task 3: Unified `ToolActivityGroup` & `activity_view.rs` Migration

**Files:**
- Modify: `crates/ui-egui/src/activity_view.rs`
- Modify: `crates/ui-egui/src/agent_panel.rs:360-405`
- Modify: `crates/ui-egui/src/activity_page.rs:75-110`

**Interfaces:**
- Consumes: `kestrel_core::presentation::{ApprovalRequestView, DeveloperTraceView, ExecutionErrorView, InferenceMetricsView, ToolActivityGroupView, ToolActivityItemView, VisibilityMode, should_auto_expand_group}`.
- Produces in `crates/ui-egui/src/activity_view.rs`:
  - `pub fn render_tool_activity_group(ui: &mut Ui, group: &ToolActivityGroupView, user_expanded: bool, mode: VisibilityMode, tokens: &ThemeTokens, font_scale: f32, is_rail: bool, actions: &mut ActivityCardActions)`
  - `pub fn render_approval_status_card(ui: &mut Ui, approval: &ApprovalRequestView, mode: VisibilityMode, tokens: &ThemeTokens, font_scale: f32)`
  - `pub fn render_execution_error_card(ui: &mut Ui, error: &ExecutionErrorView, mode: VisibilityMode, tokens: &ThemeTokens, font_scale: f32, on_retry: impl FnOnce(), on_copy_diag: impl FnOnce())`
  - `pub fn render_inference_metrics_panel(ui: &mut Ui, metrics: &InferenceMetricsView, tokens: &ThemeTokens)`
  - `pub fn render_developer_trace_panel(ui: &mut Ui, trace: &DeveloperTraceView, tokens: &ThemeTokens)`
  - Keep `pub fn render_activity_card` as a thin compatibility wrapper (or migrate all 3 callers directly to `render_tool_activity_group` so there is zero duplicated rendering logic).
  - Preserve `ActivityCardActions::{toggle_expand, cancel_task, open_staged_diffs}` and all AccessKit labels used by `agent_activity_ui.rs`.
  - Truncate long tool output summaries to `400` chars with a local `"Show full"` toggle in `VisibilityMode::Advanced`.

- [ ] **Step 1: Refactor `crates/ui-egui/src/activity_view.rs` around `ToolActivityGroupView`**
  Eliminate redundant status header duplication (no `Completed (1 tool action)` + `[Completed]` + `Assistant · 1 tool`). Single clean header: state icon + `group.summary_label` + optional `group.duration_label` + `Stop` (when `can_stop`) + `>` chevron. Render `steps`, `items`, `partial_results`, `artifacts` (`Review diff`), `parallel_group_id` badge, and `interrupted_by_restart` cleanly inside expanded details. Always render unresolved `ApprovalRequestView` cards non-collapsed outside the collapse box.

- [ ] **Step 2: Migrate `agent_panel.rs:360-405` and `activity_page.rs:75-110` to `project_task_group` + `render_tool_activity_group`**
  Compute `mode = VisibilityMode::from_advanced_mode(state.settings.advanced_mode)` and call `render_tool_activity_group` identically in both surfaces.

- [ ] **Step 3: Run existing activity UI tests**
  Run: `cargo test -p kestrel-ui --test agent_activity_ui --test m10_5_agent_panel_ui --offline --locked`
  Expected: PASS with zero idle repaints.

---

### Task 4: `chat_view.rs` Migration & Zero-Layout-Shift Hover Action Strip

**Files:**
- Modify: `crates/ui-egui/src/chat_view.rs` (remove `Assistant · <model>` header in Simple Mode, remove duplicate `MessageRole::Tool` `> Use search [Done]` block and legacy inline tool block, render `AssistantTurn` via presentation layer, implement Option A fixed `26 px` `alpha = 0.0` hover strip + `⋯` menu, render `InferenceMetricsPanel` & `DeveloperTracePanel` strictly in `Advanced Mode`).
- Modify: `crates/ui-egui/src/state.rs` (add `pub expanded_full_outputs: HashSet<String>` if needed for `"Show full"` and ensure `expanded_activity_tasks` stays preserved across updates).

**Interfaces:**
- Consumes: Task 2 `ConversationPresentationCache` & `PresentationBlock`; Task 3 renderers.
- Produces: Clean chat stream with:
  - No `Assistant · <model_id>` header in `Simple` Mode.
  - No `tok/s · prompt / completion` footer in `Simple` Mode (`InferenceMetricsPanel` + `DeveloperTracePanel` shown only when `state.settings.advanced_mode == true`).
  - Zero standalone `MessageRole::Tool` cards in either mode.
  - Fixed-height `26.0` px `MessageActionMenu` strip below every message: invisible (`alpha = 0.0`) outside hover/keyboard focus, `Copy`, `Edit`, `Regenerate` direct (1 click), `Fork`, `Delete`, `Copy Diagnostics` inside `⋯` popup menu.
  - Existing live `HarnessId` pill in composer toolbar untouched.

- [ ] **Step 1: Update `chat_view.rs` message loop to render from `PresentationBlock`s**
  Replace raw `MessageRole::Tool` rendering (`chat_view.rs:1274`) and legacy `tool_calls` block (`chat_view.rs:1509`) with `ToolActivityGroupView` via `render_tool_activity_group`. Keep `MarkdownBlockCache::render_message` (including clickable `http://`/`https://` links!) untouched for prose rendering.

- [ ] **Step 2: Replace per-message header/footer with Option A zero-layout-shift `MessageActionMenu`**
  Allocate a fixed `26.0` px row below every message; paint controls at `alpha = 0.0` when `!row_hovered && !strip_has_focus`, and `alpha = 1.0` on hover or keyboard focus. Keep `Copy`, `Edit`, `Regenerate` direct in 1 click; move `Fork`, `Delete`, and `Copy Diagnostics` into `⋯` popup menu. In `Advanced Mode`, render `InferenceMetricsPanel` + `DeveloperTracePanel` in a quiet secondary row/disclosure.

- [ ] **Step 3: Run existing chat UI tests (update only assertions that explicitly expected raw `tok/s` or `Assistant · <model>` in Simple Mode)**
  Run: `cargo test -p kestrel-ui --test chat_ui --test shell_behavior --test consolidation_96410_ui --test plan_mode_and_resources_ui --offline --locked`
  Expected: PASS (check any test asserting `tok/s` in Simple Mode and set `state.settings.advanced_mode = true` where testing Advanced telemetry).

---

### Task 5: Dedicated UI Integration Tests & Full Workspace Verification

**Files:**
- Create: `crates/ui-egui/tests/chat_presentation_ui.rs`

- [ ] **Step 1: Write `crates/ui-egui/tests/chat_presentation_ui.rs` covering all 4 high-risk visual scenarios + both visibility modes**
  - `simple_mode_merges_tool_rows_hides_model_and_telemetry_zero_idle_repaints`: assert zero `> Use search [Done]` duplicate card, single non-redundant `Completed (1 action)` header, no `LFM3-Omni` or `tok/s` painted in `Simple` Mode, and `!ctx.has_requested_repaint()`.
  - `friendly_error_card_shows_recovery_and_hides_raw_code_in_simple_mode`: assert plain-language error + `Retry` button, technical details revealed only in `Advanced` Mode.
  - `unresolved_approval_card_renders_non_collapsed_in_simple_mode`: assert `ApprovalRequest` status card stays visible even when the parent group was manually collapsed.
  - `hover_action_strip_has_zero_layout_shift_and_direct_plus_overflow_actions`: compare exact `Rect` of message 2 before and during pointer hover over message 1 (`top()` identical to `0.0 px`!), verify `Copy`/`Edit`/`Regenerate` appear on hover, and verify `Fork`/`Delete` live inside `⋯`.
  - `advanced_mode_reveals_metrics_and_dev_trace_panels`: toggle `state.settings.advanced_mode = true` and verify `InferenceMetricsPanel` (`tok/s`, prompt/completion tokens) and `DeveloperTracePanel` (`seq=`) appear with zero idle repaints.

- [ ] **Step 2: Run full workspace verification**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --offline --locked -- -D warnings`
  - `cargo test --workspace --offline --locked`
  - `cargo build --release -p kestrel-desktop --offline --locked`
  Expected: 0 formatting diffs, 0 Clippy warnings, all workspace tests passing (2 ignored live `lemond` tests), release build OK.
