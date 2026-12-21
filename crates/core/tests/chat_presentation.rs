//! Unit tests for `kestrel_core::presentation` (Tasks 1 & 2 of Chat Presentation Layer plan).

use std::collections::HashMap;

use kestrel_core::activity::{
    ActivityApprovalView, ActivityArtifactView, ActivityState, ActivityStepView, AgentKind,
    AgentTaskId, AgentTaskProjection, ArtifactKind, PartialResultKind, PartialResultRef,
    ProgressIndicator, StatusSource, ToolActivityView,
};
use kestrel_core::domain::{
    ConversationId, Message, MessageId, MessageRole, MessageStatus, ModelId, ProviderId, TokenUsage,
};
use kestrel_core::presentation::{
    ConversationPresentationCache, ConversationTurnInput, PresentationBlock, VisibilityMode,
    format_duration_ms, project_task_group, should_auto_expand_group, translate_execution_error,
};
use serde_json::json;

fn make_message(
    id: &str,
    conv_id: &str,
    role: MessageRole,
    content: &str,
    status: MessageStatus,
) -> Message {
    Message {
        id: MessageId::new(id),
        conversation_id: ConversationId::new(conv_id),
        parent_id: None,
        role,
        content: content.to_owned(),
        reasoning: None,
        status,
        provider_id: Some(ProviderId::new("lemonade")),
        model_id: Some(ModelId::new("LFM3-Omni-2B-Q4_K_M")),
        error_code: None,
        error_message: None,
        usage: None,
        metadata: json!({}),
        created_at: 100,
        completed_at: Some(105),
    }
}

fn make_task(task_id: &str, conv_id: &str, msg_id: Option<&str>) -> AgentTaskProjection {
    AgentTaskProjection {
        task_id: AgentTaskId::new(task_id),
        session_id: Some(ConversationId::new(conv_id)),
        message_id: msg_id.map(MessageId::new),
        agent_kind: AgentKind::Chat,
        title: "Search and read docs".to_owned(),
        goal_summary: None,
        state: ActivityState::Completed,
        status_text: "Completed".to_owned(),
        status_source: StatusSource::Runtime,
        progress: ProgressIndicator::Indeterminate,
        steps: Vec::new(),
        tools: Vec::new(),
        partial_results: Vec::new(),
        artifacts: Vec::new(),
        approvals: Vec::new(),
        waiting_reason: None,
        error_message: None,
        cancel_reason: None,
        interrupted_by_restart: false,
        started_at: 100,
        updated_at: 105,
        duration_ms: Some(4800),
        last_sequence: 3,
        timeline_event_count: 3,
    }
}

#[test]
fn error_translation_covers_real_chat_service_codes_and_recoverable_flag() {
    let cases = [
        ("unreachable", false, true),
        ("auth", false, true),
        ("insecure_endpoint", false, true),
        ("invalid_endpoint", false, true),
        ("timeout", true, false),
        ("model_not_found", false, true),
        ("context_limit", true, true),
        ("out_of_memory", false, true),
        ("rate_limited", true, false),
        ("cancelled", true, false),
        ("unsupported", false, true),
        ("protocol_error", true, false),
    ];

    for (code, expected_continue, expected_user_action) in cases {
        let simple = translate_execution_error(
            Some(code),
            "raw stack detail",
            false,
            VisibilityMode::Simple,
        );
        assert!(!simple.headline.is_empty(), "headline missing for {code}");
        assert!(
            !simple.what_happened.is_empty(),
            "explanation missing for {code}"
        );
        assert_eq!(
            simple.can_continue, expected_continue,
            "can_continue mismatch for {code}"
        );
        assert_eq!(
            simple.requires_user_action, expected_user_action,
            "requires_user_action mismatch for {code}"
        );
        assert!(
            simple.technical_details.is_none(),
            "Simple Mode must hide technical_details for {code}"
        );

        let adv = translate_execution_error(
            Some(code),
            "raw stack detail",
            false,
            VisibilityMode::Advanced,
        );
        assert!(
            adv.technical_details
                .as_deref()
                .is_some_and(|d| d.contains(code) && d.contains("raw stack detail")),
            "Advanced Mode must expose code + raw error for {code}: {:?}",
            adv.technical_details
        );
    }

    // ToolFailed without explicit error_code respects `recoverable`.
    let tool_err =
        translate_execution_error(None, "connection dropped", true, VisibilityMode::Simple);
    assert!(tool_err.can_continue);
    let crit_err =
        translate_execution_error(None, "permission denied", false, VisibilityMode::Simple);
    assert!(!crit_err.can_continue);
}

#[test]
fn project_task_group_handles_partial_success_and_auto_expand_invariants() {
    let mut task = make_task("t-1", "c-1", Some("m-2"));
    task.state = ActivityState::Completed;
    task.tools = vec![
        ToolActivityView {
            tool_call_id: "call-1".into(),
            step_id: None,
            tool_name: "web__search".into(),
            server_name: "web".into(),
            description: "Searched web".into(),
            state: ActivityState::Completed,
            started_at: 100,
            duration_ms: Some(1200),
            progress_message: None,
            progress: None,
            result_summary: Some("Found 5 pages".into()),
            error: None,
            recoverable: true,
            parallel_group_id: Some("pg-1".into()),
        },
        ToolActivityView {
            tool_call_id: "call-2".into(),
            step_id: None,
            tool_name: "coding__read_file".into(),
            server_name: "coding".into(),
            description: "Read README.md".into(),
            state: ActivityState::Completed,
            started_at: 101,
            duration_ms: Some(300),
            progress_message: None,
            progress: None,
            result_summary: Some("Read 120 lines".into()),
            error: None,
            recoverable: true,
            parallel_group_id: Some("pg-1".into()),
        },
        ToolActivityView {
            tool_call_id: "call-3".into(),
            step_id: None,
            tool_name: "coding__run_command".into(),
            server_name: "coding".into(),
            description: "Ran cargo test".into(),
            state: ActivityState::Failed,
            started_at: 102,
            duration_ms: Some(3300),
            progress_message: None,
            progress: None,
            result_summary: None,
            error: Some("exit code 101".into()),
            recoverable: false,
            parallel_group_id: None,
        },
    ];
    let mut raw_args = HashMap::new();
    raw_args.insert("call-1".into(), "{\"query\":\"rust\"}".into());

    let simple = project_task_group(&task, &raw_args, VisibilityMode::Simple);
    assert!(simple.partial_success);
    assert!(
        simple.auto_expand,
        "non-recoverable failure must auto-expand"
    );
    assert_eq!(simple.summary_label, "1 failed · 2 completed");
    assert_eq!(simple.duration_label.as_deref(), Some("4.8s"));
    assert_eq!(simple.items[0].parallel_group_id.as_deref(), Some("pg-1"));
    assert!(simple.items[0].raw_tool_name.is_none());
    assert!(simple.items[0].raw_args_json.is_none());
    assert!(simple.items[0].tool_call_id.is_none());
    assert!(simple.items[2].error.is_some());

    let adv = project_task_group(&task, &raw_args, VisibilityMode::Advanced);
    assert_eq!(adv.items[0].raw_tool_name.as_deref(), Some("web__search"));
    assert_eq!(adv.items[0].tool_call_id.as_deref(), Some("call-1"));
    assert_eq!(
        adv.items[0].raw_args_json.as_deref(),
        Some("{\"query\":\"rust\"}")
    );
    assert_eq!(format_duration_ms(450), "0.5s");
    assert_eq!(format_duration_ms(65_000), "1m 5s");
}

#[test]
fn project_task_group_auto_expands_unresolved_approval_and_preserves_artifacts_steps_stop() {
    let mut task = make_task("t-2", "c-1", Some("m-2"));
    task.state = ActivityState::RequiresApproval;
    task.interrupted_by_restart = true;
    task.steps = vec![ActivityStepView {
        step_id: "s-1".into(),
        title: "Inspect repo".into(),
        tool_name: Some("coding__list_dir".into()),
        state: ActivityState::Completed,
        result_summary: Some("4 files".into()),
        error: None,
        retry_count: 0,
        duration_ms: Some(120),
    }];
    task.partial_results = vec![PartialResultRef {
        kind: PartialResultKind::SearchResults,
        title: "Hits".into(),
        summary: "3 matches".into(),
        path: None,
        is_final: false,
    }];
    task.artifacts = vec![ActivityArtifactView {
        artifact_id: "a-1".into(),
        artifact_kind: ArtifactKind::StagedEdit,
        title: "Patch main.rs".into(),
        path: Some("src/main.rs".into()),
        summary: "+4 -1".into(),
        is_partial: false,
    }];
    task.approvals = vec![ActivityApprovalView {
        approval_id: "ap-1".into(),
        tool_call_id: Some("call-x".into()),
        title: "Allow file edit?".into(),
        description: "Modify src/main.rs".into(),
        resolved: false,
    }];

    let group = project_task_group(&task, &HashMap::new(), VisibilityMode::Simple);
    assert!(group.auto_expand);
    assert!(group.can_stop);
    assert!(group.interrupted_by_restart);
    assert_eq!(group.steps.len(), 1);
    assert_eq!(group.partial_results.len(), 1);
    assert_eq!(group.artifacts.len(), 1);
    assert_eq!(group.approval_history.len(), 1);
    assert!(should_auto_expand_group(&group, false));
}

#[test]
fn tool_messages_and_empty_tool_call_assistant_rows_always_merge_into_owning_turn() {
    let conv_id = ConversationId::new("c-merge");
    let user = make_message(
        "m-u",
        "c-merge",
        MessageRole::User,
        "Find GTA mods",
        MessageStatus::Completed,
    );
    let mut intermediate = make_message(
        "m-a1",
        "c-merge",
        MessageRole::Assistant,
        "",
        MessageStatus::Completed,
    );
    intermediate.metadata = json!({
        "tool_calls": [{
            "id": "call-1",
            "function": { "name": "web__search", "arguments": "{\"q\":\"gta sa mods\"}" }
        }]
    });
    let mut tool_msg = make_message(
        "m-t1",
        "c-merge",
        MessageRole::Tool,
        "{\"results\":[\"gtainside\"]}",
        MessageStatus::Completed,
    );
    tool_msg.metadata = json!({ "tool_call_id": "call-1", "tool_name": "web__search" });
    let mut final_msg = make_message(
        "m-a2",
        "c-merge",
        MessageRole::Assistant,
        "Aqui estão os melhores sites.",
        MessageStatus::Completed,
    );
    final_msg.usage = Some(TokenUsage {
        prompt_tokens: Some(3178),
        completion_tokens: Some(31),
        total_tokens: Some(3209),
        tokens_per_second: Some(142.9),
    });

    let mut task = make_task("t-merge", "c-merge", Some("m-a1"));
    task.tools = vec![ToolActivityView {
        tool_call_id: "call-1".into(),
        step_id: None,
        tool_name: "web__search".into(),
        server_name: "web".into(),
        description: "Search web".into(),
        state: ActivityState::Completed,
        started_at: 100,
        duration_ms: Some(9200),
        progress_message: None,
        progress: None,
        result_summary: Some("Found 5 sites".into()),
        error: None,
        recoverable: true,
        parallel_group_id: None,
    }];

    let turns = [
        ConversationTurnInput {
            message: &user,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &intermediate,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &tool_msg,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &final_msg,
            content_revision: 1,
        },
    ];

    // Simple Mode: merged into exactly 2 blocks, zero metrics/dev_trace/raw_args.
    let mut cache_simple = ConversationPresentationCache::new();
    let simple_blocks = cache_simple.project_conversation(
        Some(&conv_id),
        &turns,
        &[task.clone()],
        VisibilityMode::Simple,
        false,
    );
    assert_eq!(simple_blocks.len(), 2);
    match &simple_blocks[1] {
        PresentationBlock::AssistantTurn {
            tool_group,
            metrics,
            dev_trace,
            content,
            ..
        } => {
            assert_eq!(content, "Aqui estão os melhores sites.");
            assert!(metrics.is_none());
            assert!(dev_trace.is_none());
            let g = tool_group.as_ref().expect("merged tool group");
            assert_eq!(g.summary_label, "Completed (1 action)");
            assert!(g.items[0].raw_args_json.is_none());
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }

    // Advanced Mode: STILL strictly 2 blocks (no duplicate standalone Tool card), with metrics & dev_trace!
    let mut cache_adv = ConversationPresentationCache::new();
    let adv_blocks = cache_adv.project_conversation(
        Some(&conv_id),
        &turns,
        &[task],
        VisibilityMode::Advanced,
        false,
    );
    assert_eq!(adv_blocks.len(), 2);
    match &adv_blocks[1] {
        PresentationBlock::AssistantTurn {
            tool_group,
            metrics,
            dev_trace,
            ..
        } => {
            let m = metrics.as_ref().expect("metrics in Advanced");
            assert_eq!(m.prompt_tokens, Some(3178));
            assert_eq!(m.completion_tokens, Some(31));
            assert_eq!(m.tokens_per_second, Some(142.9));
            assert!(m.ttft_ms.is_none());
            assert!(m.context_utilization.is_none());
            let dt = dev_trace.as_ref().expect("dev_trace in Advanced");
            assert_eq!(dt.last_sequence, 3);
            assert!(dt.recovery_attempts.is_none());
            let g = tool_group.as_ref().expect("merged tool group");
            assert!(
                g.items[0]
                    .raw_args_json
                    .as_deref()
                    .is_some_and(|s| s.contains("gta sa mods"))
            );
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }
}

#[test]
fn legacy_tool_messages_without_agent_task_merge_by_call_id_or_preceding_turn() {
    let conv_id = ConversationId::new("c-legacy");
    let user = make_message(
        "m-u",
        "c-legacy",
        MessageRole::User,
        "Hello",
        MessageStatus::Completed,
    );
    let mut assistant = make_message(
        "m-a",
        "c-legacy",
        MessageRole::Assistant,
        "Done searching.",
        MessageStatus::Completed,
    );
    assistant.metadata = json!({
        "tool_calls": [{ "id": "legacy-1", "function": { "name": "web__search", "arguments": "{\"q\":\"hi\"}" } }]
    });
    let mut tool = make_message(
        "m-t",
        "c-legacy",
        MessageRole::Tool,
        "ok",
        MessageStatus::Completed,
    );
    tool.metadata = json!({ "tool_call_id": "legacy-1", "tool_name": "web__search" });

    let turns = [
        ConversationTurnInput {
            message: &user,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &assistant,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &tool,
            content_revision: 1,
        },
    ];
    let mut cache = ConversationPresentationCache::new();
    let blocks =
        cache.project_conversation(Some(&conv_id), &turns, &[], VisibilityMode::Simple, false);
    assert_eq!(blocks.len(), 2);
    match &blocks[1] {
        PresentationBlock::AssistantTurn { tool_group, .. } => {
            let g = tool_group.as_ref().expect("legacy tool merged");
            assert_eq!(g.items.len(), 1);
            assert_eq!(g.summary_label, "Completed (1 action)");
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }
}

#[test]
fn incremental_cache_freezes_completed_turns_during_streaming_deltas() {
    let conv_id = ConversationId::new("c-inc");
    let u1 = make_message(
        "u1",
        "c-inc",
        MessageRole::User,
        "First",
        MessageStatus::Completed,
    );
    let a1 = make_message(
        "a1",
        "c-inc",
        MessageRole::Assistant,
        "Reply 1",
        MessageStatus::Completed,
    );
    let u2 = make_message(
        "u2",
        "c-inc",
        MessageRole::User,
        "Second",
        MessageStatus::Completed,
    );
    let mut a2 = make_message(
        "a2",
        "c-inc",
        MessageRole::Assistant,
        "He",
        MessageStatus::Streaming,
    );

    let mut cache = ConversationPresentationCache::new();
    let turns1 = [
        ConversationTurnInput {
            message: &u1,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &a1,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &u2,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &a2,
            content_revision: 1,
        },
    ];
    let _ = cache.project_conversation(Some(&conv_id), &turns1, &[], VisibilityMode::Simple, true);
    let after_initial = cache.rebuild_count();
    assert_eq!(after_initial, 4);

    a2.content = "Hello".to_owned();
    let turns2 = [
        ConversationTurnInput {
            message: &u1,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &a1,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &u2,
            content_revision: 1,
        },
        ConversationTurnInput {
            message: &a2,
            content_revision: 2,
        },
    ];
    let _ = cache.project_conversation(Some(&conv_id), &turns2, &[], VisibilityMode::Simple, true);
    assert_eq!(
        cache.rebuild_count(),
        after_initial + 1,
        "only active leaf turn should rebuild"
    );
}
