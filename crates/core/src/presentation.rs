//! Read-only Chat Presentation Layer (`kestrel-core`).
//!
//! Pure, UI-independent projection converting Kestrel's existing runtime types
//! (`AgentTaskProjection`, `Message`, `TokenUsage`) into clean conversation-oriented
//! view models with adaptive execution visibility (`Simple` vs `Advanced`).
//!
//! Architectural contract:
//! - Strictly zero dependency on `egui`, SQLite, HTTP, or provider crates.
//! - Zero duplicate event bus, mirror `AgentEvent` enum, or third mode flag
//!   (`VisibilityMode` maps directly from `AppSettings::advanced_mode`).
//! - `MessageRole::Tool` rows and empty intermediate multi-round `Assistant` rows
//!   carrying only `tool_calls` are always merged into the owning `AssistantTurn::tool_group`.

use std::collections::HashMap;

use crate::activity::{
    ActivityApprovalView, ActivityArtifactView, ActivityState, ActivityStepView, AgentTaskId,
    AgentTaskProjection, PartialResultRef, StatusSource, ToolActivityView,
};
use crate::domain::{
    ConversationId, Message, MessageId, MessageRole, MessageStatus, ModelId, ProviderId,
};

/// Global visibility mode derived strictly from `AppSettings::advanced_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisibilityMode {
    /// Clean conversation view: hides raw IDs, tool arguments, tokens, and `tok/s`.
    Simple,
    /// Developer view: exposes authorized diagnostics inside expanded groups and trace panels.
    Advanced,
}

impl VisibilityMode {
    #[must_use]
    pub const fn from_advanced_mode(advanced: bool) -> Self {
        if advanced {
            Self::Advanced
        } else {
            Self::Simple
        }
    }
}

/// Plain-language error card model translated from Kestrel's real provider/tool error codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionErrorView {
    pub headline: String,
    pub what_happened: String,
    pub can_continue: bool,
    pub requires_user_action: bool,
    pub recovery_label: Option<String>,
    /// Populated strictly in [`VisibilityMode::Advanced`] (or when explicitly expanded).
    pub technical_details: Option<String>,
}

/// Lightweight, non-collapsed read-only approval callout rendered inside chat.
/// Interactive Allow/Deny, Esc, preview, and SHA-256 remain in the blocking modal (`app.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequestView {
    pub approval_id: String,
    pub title: String,
    pub description: String,
    pub tool_call_id: Option<String>,
}

/// Inference telemetry shown strictly in [`VisibilityMode::Advanced`].
#[derive(Debug, Clone, PartialEq)]
pub struct InferenceMetricsView {
    pub provider_id: Option<ProviderId>,
    pub model_id: Option<ModelId>,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub tokens_per_second: Option<f64>,
    pub total_duration_ms: Option<u64>,
    /// `None` in v1 unless held in memory; no persistence schema change required.
    pub ttft_ms: Option<u64>,
    /// `None` in v1 unless reported; no persistence schema change required.
    pub context_utilization: Option<f32>,
}

/// Developer trace summary shown strictly in [`VisibilityMode::Advanced`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeveloperTraceView {
    pub task_id: AgentTaskId,
    pub last_sequence: u64,
    pub timeline_event_count: usize,
    pub status_source: StatusSource,
    pub raw_error_code: Option<String>,
    /// `None` in v1; no runtime event schema change required.
    pub recovery_attempts: Option<u32>,
}

/// Minimal indicator shown while the assistant is generating or waiting on an external step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationIndicatorView {
    pub label: String,
}

/// One tool operation displayed inside an expanded [`ToolActivityGroupView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityItemView {
    pub tool_call_id: Option<String>,
    pub title: String,
    pub description: String,
    pub state: ActivityState,
    pub duration_label: Option<String>,
    pub parallel_group_id: Option<String>,
    pub output_summary: Option<String>,
    pub error: Option<ExecutionErrorView>,
    pub raw_tool_name: Option<String>,
    pub raw_args_json: Option<String>,
}

/// Unified activity card model shared across `chat_view.rs`, `agent_panel.rs`, and `activity_page.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityGroupView {
    pub group_key: String,
    pub task_id: Option<AgentTaskId>,
    pub state: ActivityState,
    pub can_stop: bool,
    pub summary_label: String,
    pub duration_label: Option<String>,
    pub steps: Vec<ActivityStepView>,
    pub items: Vec<ToolActivityItemView>,
    pub partial_results: Vec<PartialResultRef>,
    pub artifacts: Vec<ActivityArtifactView>,
    pub interrupted_by_restart: bool,
    pub auto_expand: bool,
    pub partial_success: bool,
    pub related_resources: Vec<String>,
    pub approval_history: Vec<ActivityApprovalView>,
}

/// Input wrapper pairing a persisted [`Message`] with its UI content revision.
#[derive(Debug, Clone, Copy)]
pub struct ConversationTurnInput<'a> {
    pub message: &'a Message,
    pub content_revision: u64,
}

/// Clean conversation-oriented block rendered by `chat_view.rs`.
///
/// `MessageRole::Tool` and empty intermediate `Assistant(tool_calls)` rows are never
/// emitted as standalone blocks; they always fold into the owning `AssistantTurn::tool_group`.
#[derive(Debug, Clone, PartialEq)]
pub enum PresentationBlock {
    UserMessage {
        message_id: MessageId,
        content: String,
        content_revision: u64,
    },
    AssistantTurn {
        message_id: MessageId,
        content: String,
        content_revision: u64,
        reasoning: Option<String>,
        status: MessageStatus,
        generation_indicator: Option<GenerationIndicatorView>,
        tool_group: Option<Box<ToolActivityGroupView>>,
        approval_cards: Vec<ApprovalRequestView>,
        error: Option<Box<ExecutionErrorView>>,
        metrics: Option<Box<InferenceMetricsView>>,
        dev_trace: Option<Box<DeveloperTraceView>>,
    },
}

impl PresentationBlock {
    #[must_use]
    pub fn message_id(&self) -> &MessageId {
        match self {
            Self::UserMessage { message_id, .. } | Self::AssistantTurn { message_id, .. } => {
                message_id
            }
        }
    }
}

/// Formats milliseconds concisely for compact UI badges (`"0.5s"`, `"4.8s"`, `"1m 5s"`).
#[must_use]
pub fn format_duration_ms(ms: u64) -> String {
    if ms < 60_000 {
        let secs = ms as f64 / 1000.0;
        format!("{secs:.1}s")
    } else {
        let total_secs = ms / 1000;
        let mins = total_secs / 60;
        let rem = total_secs % 60;
        format!("{mins}m {rem}s")
    }
}

/// Returns whether a group should render expanded, honoring the invariant that unresolved
/// approvals and critical failures can never remain silently collapsed.
#[must_use]
pub const fn should_auto_expand_group(group: &ToolActivityGroupView, user_expanded: bool) -> bool {
    group.auto_expand || user_expanded
}

/// Translates Kestrel's real provider/tool error codes (`chat_service.rs:386`) into plain language.
#[must_use]
pub fn translate_execution_error(
    error_code: Option<&str>,
    raw_error: &str,
    recoverable: bool,
    mode: VisibilityMode,
) -> ExecutionErrorView {
    let (headline, what_happened, can_continue, requires_user_action, recovery_label) =
        match error_code.map(str::trim) {
            Some("unreachable") => (
                "Couldn't reach the model service",
                "The local or remote inference server didn't respond.",
                false,
                true,
                Some("Retry".to_owned()),
            ),
            Some("auth") => (
                "Authentication failed",
                "The provider rejected the API key or credentials.",
                false,
                true,
                Some("Check Providers".to_owned()),
            ),
            Some("insecure_endpoint") => (
                "Insecure endpoint blocked",
                "Non-local endpoints require HTTPS unless explicitly allowed in Providers.",
                false,
                true,
                Some("Check Providers".to_owned()),
            ),
            Some("invalid_endpoint") => (
                "Invalid server address",
                "The configured provider URL couldn't be parsed.",
                false,
                true,
                Some("Check Providers".to_owned()),
            ),
            Some("timeout") => (
                "Request timed out",
                "The operation took too long to finish.",
                true,
                false,
                Some("Retry".to_owned()),
            ),
            Some("model_not_found") => (
                "Model not available",
                "The selected model isn't installed or loaded on the provider.",
                false,
                true,
                Some("Open Models".to_owned()),
            ),
            Some("context_limit") => (
                "Conversation too long",
                "This turn exceeded the model's context window.",
                true,
                true,
                Some("Retry".to_owned()),
            ),
            Some("out_of_memory") => (
                "Out of memory",
                "The system or GPU ran out of memory while running this model.",
                false,
                true,
                Some("Choose smaller model".to_owned()),
            ),
            Some("rate_limited") => (
                "Too many requests",
                "The provider temporarily throttled requests.",
                true,
                false,
                Some("Retry".to_owned()),
            ),
            Some("cancelled") => (
                "Operation cancelled",
                "The request was stopped before it finished.",
                true,
                false,
                Some("Retry".to_owned()),
            ),
            Some("unsupported") => (
                "Feature not supported",
                "The selected model or provider doesn't support this operation.",
                false,
                true,
                Some("Change model".to_owned()),
            ),
            Some("protocol_error") => (
                "Malformed response",
                "The model returned an unexpected or incomplete response.",
                true,
                false,
                Some("Retry".to_owned()),
            ),
            Some(other) if !other.is_empty() => (
                "Operation failed",
                "Something interrupted this step before completion.",
                recoverable,
                !recoverable,
                Some("Retry".to_owned()),
            ),
            _ => (
                "Action failed",
                if recoverable {
                    "This step failed, but the assistant can try another approach."
                } else {
                    "This step failed and stopped the operation."
                },
                recoverable,
                !recoverable,
                Some("Retry".to_owned()),
            ),
        };

    let technical_details = match mode {
        VisibilityMode::Simple => None,
        VisibilityMode::Advanced => {
            let code = error_code.unwrap_or("tool_error");
            let trimmed = raw_error.trim();
            if trimmed.is_empty() {
                Some(format!("code={code}"))
            } else {
                Some(format!("code={code}\n{trimmed}"))
            }
        }
    };

    ExecutionErrorView {
        headline: headline.to_owned(),
        what_happened: what_happened.to_owned(),
        can_continue,
        requires_user_action,
        recovery_label,
        technical_details,
    }
}

fn friendly_tool_title(tool_name: &str, description: &str) -> String {
    let trimmed_desc = description.trim();
    if !trimmed_desc.is_empty() {
        return trimmed_desc.to_owned();
    }
    let short = tool_name
        .rsplit("__")
        .next()
        .unwrap_or(tool_name)
        .replace('_', " ");
    if short.is_empty() {
        "Tool action".to_owned()
    } else {
        let mut chars = short.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => "Tool action".to_owned(),
        }
    }
}

fn build_group_summary_label(
    state: ActivityState,
    total: usize,
    completed: usize,
    failed: usize,
    awaiting_approval: usize,
    running: usize,
) -> String {
    if awaiting_approval > 0 || state == ActivityState::RequiresApproval {
        return "Requires approval".to_owned();
    }
    if state == ActivityState::Cancelled {
        return "Cancelled".to_owned();
    }
    if failed > 0 && completed > 0 {
        return format!("{failed} failed · {completed} completed");
    }
    if failed > 0 {
        return if failed == 1 {
            "Failed (1 action)".to_owned()
        } else {
            format!("Failed ({failed} actions)")
        };
    }
    if running > 0 || state == ActivityState::Running || state == ActivityState::Pending {
        let n = running.max(total);
        return if n <= 1 {
            "Running 1 action…".to_owned()
        } else {
            format!("Running {n} actions…")
        };
    }
    if total == 0 {
        return state.label().to_owned();
    }
    if total == 1 {
        "Completed (1 action)".to_owned()
    } else {
        format!("Completed ({total} actions)")
    }
}

/// Projects one [`AgentTaskProjection`] into the unified [`ToolActivityGroupView`].
#[must_use]
pub fn project_task_group(
    task: &AgentTaskProjection,
    raw_args_by_call_id: &HashMap<String, String>,
    mode: VisibilityMode,
) -> ToolActivityGroupView {
    let mut completed = 0usize;
    let mut failed = 0usize;
    let mut awaiting_approval = 0usize;
    let mut running = 0usize;
    let mut has_critical_failure = false;

    let items: Vec<ToolActivityItemView> = task
        .tools
        .iter()
        .map(|tool: &ToolActivityView| {
            match tool.state {
                ActivityState::Completed => completed += 1,
                ActivityState::Failed => {
                    failed += 1;
                    if !tool.recoverable {
                        has_critical_failure = true;
                    }
                }
                ActivityState::RequiresApproval => awaiting_approval += 1,
                ActivityState::Running | ActivityState::Pending | ActivityState::Waiting => {
                    running += 1;
                }
                ActivityState::Cancelled => {}
            }
            let error = tool
                .error
                .as_deref()
                .map(|raw| translate_execution_error(None, raw, tool.recoverable, mode));
            let is_adv = mode == VisibilityMode::Advanced;
            ToolActivityItemView {
                tool_call_id: is_adv.then(|| tool.tool_call_id.clone()),
                title: friendly_tool_title(&tool.tool_name, &tool.description),
                description: tool.progress_message.clone().unwrap_or_default(),
                state: tool.state,
                duration_label: tool.duration_ms.map(format_duration_ms),
                parallel_group_id: tool.parallel_group_id.clone(),
                output_summary: tool.result_summary.clone(),
                error,
                raw_tool_name: is_adv.then(|| tool.tool_name.clone()),
                raw_args_json: is_adv
                    .then(|| raw_args_by_call_id.get(&tool.tool_call_id).cloned())
                    .flatten(),
            }
        })
        .collect();

    let unresolved_approval = task.approvals.iter().any(|a| !a.resolved);
    if unresolved_approval {
        awaiting_approval = awaiting_approval.max(1);
    }

    let partial_success = completed > 0 && failed > 0;
    let auto_expand = unresolved_approval || awaiting_approval > 0 || has_critical_failure;
    let summary_label = build_group_summary_label(
        task.state,
        items.len(),
        completed,
        failed,
        awaiting_approval,
        running,
    );
    let related_resources: Vec<String> = task
        .artifacts
        .iter()
        .filter_map(|a| a.path.clone())
        .collect();

    ToolActivityGroupView {
        group_key: task.task_id.as_str().to_owned(),
        task_id: Some(task.task_id.clone()),
        state: task.state,
        can_stop: task.state.is_active(),
        summary_label,
        duration_label: task.duration_ms.map(format_duration_ms),
        steps: task.steps.clone(),
        items,
        partial_results: task.partial_results.clone(),
        artifacts: task.artifacts.clone(),
        interrupted_by_restart: task.interrupted_by_restart,
        auto_expand,
        partial_success,
        related_resources,
        approval_history: task.approvals.clone(),
    }
}

fn collect_raw_args_from_messages(turns: &[ConversationTurnInput<'_>]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for turn in turns {
        let Some(calls) = turn
            .message
            .metadata
            .get("tool_calls")
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        for call in calls {
            let Some(id) = call.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let args_val = call
                .get("function")
                .and_then(|f| f.get("arguments"))
                .or_else(|| call.get("arguments"));
            if let Some(val) = args_val {
                let formatted = match val {
                    serde_json::Value::String(s) => s.clone(),
                    other => serde_json::to_string_pretty(other).unwrap_or_default(),
                };
                if !formatted.is_empty() {
                    map.insert(id.to_owned(), formatted);
                }
            }
        }
    }
    map
}

fn build_legacy_group(
    group_key: &str,
    pending_tool_msgs: &[&Message],
    pending_assistant_calls: &[(String, String)],
    raw_args: &HashMap<String, String>,
    mode: VisibilityMode,
) -> Option<ToolActivityGroupView> {
    if pending_tool_msgs.is_empty() && pending_assistant_calls.is_empty() {
        return None;
    }
    let is_adv = mode == VisibilityMode::Advanced;
    let mut items = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    for tmsg in pending_tool_msgs {
        let call_id = tmsg
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        if !call_id.is_empty() {
            seen_ids.insert(call_id.clone());
        }
        let tool_name = tmsg
            .metadata
            .get("tool_name")
            .and_then(|v| v.as_str())
            .unwrap_or("tool")
            .to_owned();
        let is_err = tmsg.status == MessageStatus::Error;
        let state = if is_err {
            ActivityState::Failed
        } else {
            ActivityState::Completed
        };
        items.push(ToolActivityItemView {
            tool_call_id: (is_adv && !call_id.is_empty()).then_some(call_id.clone()),
            title: friendly_tool_title(&tool_name, ""),
            description: String::new(),
            state,
            duration_label: None,
            parallel_group_id: None,
            output_summary: (!tmsg.content.trim().is_empty()).then(|| tmsg.content.clone()),
            error: is_err.then(|| translate_execution_error(None, &tmsg.content, false, mode)),
            raw_tool_name: is_adv.then_some(tool_name),
            raw_args_json: is_adv.then(|| raw_args.get(&call_id).cloned()).flatten(),
        });
    }

    for (call_id, tool_name) in pending_assistant_calls {
        if !call_id.is_empty() && seen_ids.contains(call_id) {
            continue;
        }
        items.push(ToolActivityItemView {
            tool_call_id: (is_adv && !call_id.is_empty()).then_some(call_id.clone()),
            title: friendly_tool_title(tool_name, ""),
            description: String::new(),
            state: ActivityState::Completed,
            duration_label: None,
            parallel_group_id: None,
            output_summary: None,
            error: None,
            raw_tool_name: is_adv.then(|| tool_name.clone()),
            raw_args_json: is_adv.then(|| raw_args.get(call_id).cloned()).flatten(),
        });
    }

    if items.is_empty() {
        return None;
    }

    let completed = items
        .iter()
        .filter(|i| i.state == ActivityState::Completed)
        .count();
    let failed = items
        .iter()
        .filter(|i| i.state == ActivityState::Failed)
        .count();
    let state = if failed > 0 && completed == 0 {
        ActivityState::Failed
    } else {
        ActivityState::Completed
    };
    let summary_label = build_group_summary_label(state, items.len(), completed, failed, 0, 0);

    Some(ToolActivityGroupView {
        group_key: group_key.to_owned(),
        task_id: None,
        state,
        can_stop: false,
        summary_label,
        duration_label: None,
        steps: Vec::new(),
        items,
        partial_results: Vec::new(),
        artifacts: Vec::new(),
        interrupted_by_restart: false,
        auto_expand: failed > 0,
        partial_success: completed > 0 && failed > 0,
        related_resources: Vec::new(),
        approval_history: Vec::new(),
    })
}

fn is_empty_tool_call_assistant_msg(msg: &Message) -> bool {
    msg.role == MessageRole::Assistant
        && msg.content.trim().is_empty()
        && msg.reasoning.as_deref().is_none_or(|r| r.trim().is_empty())
        && msg.status != MessageStatus::Error
        && msg.status != MessageStatus::Streaming
        && msg
            .metadata
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrozenKey {
    message_id: MessageId,
    content_revision: u64,
    mode: VisibilityMode,
    task_id: Option<AgentTaskId>,
    task_seq: u64,
    merged_tool_count: usize,
    is_streaming: bool,
}

/// Incremental cache freezing completed [`PresentationBlock`]s across streaming deltas.
#[derive(Default)]
pub struct ConversationPresentationCache {
    conv_id: Option<ConversationId>,
    cached_keys: Vec<FrozenKey>,
    cached_blocks: Vec<PresentationBlock>,
    rebuild_count: u64,
}

impl ConversationPresentationCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn rebuild_count(&self) -> u64 {
        self.rebuild_count
    }

    pub fn clear(&mut self) {
        self.conv_id = None;
        self.cached_keys.clear();
        self.cached_blocks.clear();
    }

    /// Projects a conversation slice into clean [`PresentationBlock`]s without rebuilding
    /// completed frozen turns during streaming updates.
    pub fn project_conversation(
        &mut self,
        conv_id: Option<&ConversationId>,
        turns: &[ConversationTurnInput<'_>],
        tasks: &[AgentTaskProjection],
        mode: VisibilityMode,
        is_leaf_streaming: bool,
    ) -> &[PresentationBlock] {
        if self.conv_id.as_ref() != conv_id {
            self.conv_id = conv_id.cloned();
            self.cached_keys.clear();
            self.cached_blocks.clear();
        }

        let raw_args = if mode == VisibilityMode::Advanced {
            collect_raw_args_from_messages(turns)
        } else {
            HashMap::new()
        };

        // Group incoming raw turns into logical visible entries: fold empty intermediate
        // Assistant(tool_calls) rows and all MessageRole::Tool rows into the owning AssistantTurn.
        let mut pending_tool_msgs: Vec<&Message> = Vec::new();
        let mut pending_call_pairs: Vec<(String, String)> = Vec::new();
        let mut pending_msg_ids: Vec<MessageId> = Vec::new();

        enum PendingSlot<'a> {
            User(ConversationTurnInput<'a>),
            Assistant {
                turn: ConversationTurnInput<'a>,
                merged_tools: Vec<&'a Message>,
                merged_calls: Vec<(String, String)>,
                merged_msg_ids: Vec<MessageId>,
            },
        }

        let mut slots: Vec<PendingSlot<'_>> = Vec::new();

        for turn in turns {
            let msg = turn.message;
            if msg.role == MessageRole::Tool {
                pending_tool_msgs.push(msg);
                continue;
            }
            if is_empty_tool_call_assistant_msg(msg) {
                pending_msg_ids.push(msg.id.clone());
                if let Some(calls) = msg.metadata.get("tool_calls").and_then(|v| v.as_array()) {
                    for call in calls {
                        let id = call
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_owned();
                        let name = call
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_owned();
                        pending_call_pairs.push((id, name));
                    }
                }
                continue;
            }
            match msg.role {
                MessageRole::User => {
                    // Attach any dangling legacy tool rows to the previous Assistant turn if present.
                    if (!pending_tool_msgs.is_empty() || !pending_call_pairs.is_empty())
                        && let Some(PendingSlot::Assistant {
                            merged_tools,
                            merged_calls,
                            merged_msg_ids,
                            ..
                        }) = slots.last_mut()
                    {
                        merged_tools.append(&mut pending_tool_msgs);
                        merged_calls.append(&mut pending_call_pairs);
                        merged_msg_ids.append(&mut pending_msg_ids);
                    }
                    slots.push(PendingSlot::User(*turn));
                }
                MessageRole::Assistant => {
                    let mut own_calls = Vec::new();
                    if let Some(calls) = msg.metadata.get("tool_calls").and_then(|v| v.as_array()) {
                        for call in calls {
                            let id = call
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_owned();
                            let name = call
                                .get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_owned();
                            own_calls.push((id, name));
                        }
                    }
                    pending_call_pairs.extend(own_calls);
                    slots.push(PendingSlot::Assistant {
                        turn: *turn,
                        merged_tools: std::mem::take(&mut pending_tool_msgs),
                        merged_calls: std::mem::take(&mut pending_call_pairs),
                        merged_msg_ids: std::mem::take(&mut pending_msg_ids),
                    });
                }
                MessageRole::System | MessageRole::Tool => {}
            }
        }

        // Trailing legacy MessageRole::Tool rows fold onto the last Assistant turn.
        if (!pending_tool_msgs.is_empty() || !pending_call_pairs.is_empty())
            && let Some(PendingSlot::Assistant {
                merged_tools,
                merged_calls,
                merged_msg_ids,
                ..
            }) = slots.last_mut()
        {
            merged_tools.append(&mut pending_tool_msgs);
            merged_calls.append(&mut pending_call_pairs);
            merged_msg_ids.append(&mut pending_msg_ids);
        }

        // Build/reuse cached blocks incrementally.
        let mut next_keys = Vec::with_capacity(slots.len());
        let mut next_blocks = Vec::with_capacity(slots.len());
        let last_assistant_idx = slots
            .iter()
            .rposition(|s| matches!(s, PendingSlot::Assistant { .. }));

        for (slot_idx, slot) in slots.into_iter().enumerate() {
            match slot {
                PendingSlot::User(turn) => {
                    let key = FrozenKey {
                        message_id: turn.message.id.clone(),
                        content_revision: turn.content_revision,
                        mode,
                        task_id: None,
                        task_seq: 0,
                        merged_tool_count: 0,
                        is_streaming: false,
                    };
                    if self.cached_keys.get(slot_idx) == Some(&key) {
                        next_blocks.push(self.cached_blocks[slot_idx].clone());
                    } else {
                        self.rebuild_count += 1;
                        next_blocks.push(PresentationBlock::UserMessage {
                            message_id: turn.message.id.clone(),
                            content: turn.message.content.clone(),
                            content_revision: turn.content_revision,
                        });
                    }
                    next_keys.push(key);
                }
                PendingSlot::Assistant {
                    turn,
                    merged_tools,
                    merged_calls,
                    merged_msg_ids,
                } => {
                    let is_last_assistant = last_assistant_idx == Some(slot_idx);
                    let linked_task = conv_id.and_then(|cid| {
                        let active = tasks
                            .iter()
                            .rev()
                            .find(|t| t.session_id.as_ref() == Some(cid) && t.state.is_active());
                        if is_last_assistant && active.is_some() {
                            return active;
                        }
                        let active_id = active.map(|t| &t.task_id);
                        tasks.iter().rev().find(|t| {
                            t.session_id.as_ref() == Some(cid)
                                && active_id != Some(&t.task_id)
                                && (t.message_id.as_ref() == Some(&turn.message.id)
                                    || t.message_id
                                        .as_ref()
                                        .is_some_and(|mid| merged_msg_ids.contains(mid))
                                    || (is_last_assistant && t.message_id.is_none()))
                        })
                    });

                    let streaming_flag = turn.message.status == MessageStatus::Streaming
                        || (is_last_assistant && is_leaf_streaming);
                    let key = FrozenKey {
                        message_id: turn.message.id.clone(),
                        content_revision: turn.content_revision,
                        mode,
                        task_id: linked_task.map(|t| t.task_id.clone()),
                        task_seq: linked_task.map_or(0, |t| t.last_sequence),
                        merged_tool_count: merged_tools.len() + merged_calls.len(),
                        is_streaming: streaming_flag,
                    };

                    if self.cached_keys.get(slot_idx) == Some(&key) {
                        next_blocks.push(self.cached_blocks[slot_idx].clone());
                    } else {
                        self.rebuild_count += 1;
                        let msg = turn.message;
                        let tool_group = match linked_task {
                            Some(task) => Some(project_task_group(task, &raw_args, mode)),
                            None => build_legacy_group(
                                msg.id.as_str(),
                                &merged_tools,
                                &merged_calls,
                                &raw_args,
                                mode,
                            ),
                        };

                        let approval_cards = linked_task
                            .map(|t| {
                                t.approvals
                                    .iter()
                                    .filter(|a| !a.resolved)
                                    .map(|a| ApprovalRequestView {
                                        approval_id: a.approval_id.clone(),
                                        title: a.title.clone(),
                                        description: a.description.clone(),
                                        tool_call_id: (mode == VisibilityMode::Advanced)
                                            .then(|| a.tool_call_id.clone())
                                            .flatten(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();

                        let error = (msg.status == MessageStatus::Error).then(|| {
                            translate_execution_error(
                                msg.error_code.as_deref(),
                                msg.error_message
                                    .as_deref()
                                    .unwrap_or("Generation failed before completion."),
                                false,
                                mode,
                            )
                        });

                        let generation_indicator =
                            if msg.status == MessageStatus::Streaming && msg.content.is_empty() {
                                Some(GenerationIndicatorView {
                                    label: "Generating…".to_owned(),
                                })
                            } else {
                                None
                            };

                        let metrics = if mode == VisibilityMode::Advanced {
                            msg.usage.map(|u| InferenceMetricsView {
                                provider_id: msg.provider_id.clone(),
                                model_id: msg.model_id.clone(),
                                prompt_tokens: u.prompt_tokens,
                                completion_tokens: u.completion_tokens,
                                tokens_per_second: u.tokens_per_second,
                                total_duration_ms: msg
                                    .completed_at
                                    .and_then(|end| end.checked_sub(msg.created_at))
                                    .filter(|&d| d >= 0)
                                    .map(|secs| secs as u64 * 1000),
                                ttft_ms: None,
                                context_utilization: None,
                            })
                        } else {
                            None
                        };

                        let dev_trace = if mode == VisibilityMode::Advanced {
                            linked_task.map(|t| DeveloperTraceView {
                                task_id: t.task_id.clone(),
                                last_sequence: t.last_sequence,
                                timeline_event_count: t.timeline_event_count,
                                status_source: t.status_source,
                                raw_error_code: msg.error_code.clone(),
                                recovery_attempts: None,
                            })
                        } else {
                            None
                        };

                        next_blocks.push(PresentationBlock::AssistantTurn {
                            message_id: msg.id.clone(),
                            content: msg.content.clone(),
                            content_revision: turn.content_revision,
                            reasoning: msg.reasoning.clone(),
                            status: msg.status,
                            generation_indicator,
                            tool_group: tool_group.map(Box::new),
                            approval_cards,
                            error: error.map(Box::new),
                            metrics: metrics.map(Box::new),
                            dev_trace: dev_trace.map(Box::new),
                        });
                    }
                    next_keys.push(key);
                }
            }
        }

        self.cached_keys = next_keys;
        self.cached_blocks = next_blocks;
        &self.cached_blocks
    }
}
