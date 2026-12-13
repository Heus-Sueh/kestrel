//! SQLite v6 persistence, secret redaction, retention pruning, and post-restart recovery tests
//! for the Real-Time Agent Activity & Feedback System.

use kestrel_core::activity::{
    ActivityState, AgentEvent, AgentEventPayload, AgentKind, AgentTaskId, StatusSource,
    WaitingReason, project_agent_tasks,
};
use kestrel_core::domain::{ConversationId, ConversationRecord, SamplingParams};
use kestrel_core::ports::storage::{AgentEventRepository, ConversationRepository};
use kestrel_storage::SqliteStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use tempfile::tempdir;

fn sample_conversation(id: &str) -> ConversationRecord {
    ConversationRecord {
        id: ConversationId::new(id),
        title: "Activity Persistence".to_owned(),
        project_id: None,
        provider_id: None,
        model_id: None,
        assistant_id: None,
        active_leaf_message_id: None,
        system_prompt: String::new(),
        params: SamplingParams::default(),
        archived: false,
        created_at: 100,
        updated_at: 100,
    }
}

#[tokio::test]
async fn sqlite_v6_persists_sanitized_events_recovers_interrupted_tasks_and_prunes_retention() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("activity_v6.db");
    let store = SqliteStore::open(db_path.clone()).expect("open sqlite v6");

    let conv_id = ConversationId::new("conv-activity-v6");
    store
        .create_conversation(sample_conversation(conv_id.as_str()))
        .await
        .unwrap();

    // Task 1: completed cleanly (with secret in summary that MUST be redacted before hitting disk).
    let task_done = AgentTaskId::new("task-done");
    store
        .append_agent_event(AgentEvent::new(
            task_done.clone(),
            Some(conv_id.clone()),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Coding,
                title: "Audit repo with Bearer sk-1234567890abcdefghijklmnop".to_owned(),
                message_id: None,
                goal_summary: Some("Check api_key=supersecret123".to_owned()),
            },
        ))
        .await
        .unwrap();
    // TextDelta MUST be ignored by storage (never stored token-by-token).
    store
        .append_agent_event(AgentEvent::new(
            task_done.clone(),
            Some(conv_id.clone()),
            2,
            AgentEventPayload::TextDelta {
                message_id: None,
                delta: "token".to_owned(),
                is_reasoning: false,
            },
        ))
        .await
        .unwrap();
    store
        .append_agent_event(AgentEvent::new(
            task_done.clone(),
            Some(conv_id.clone()),
            3,
            AgentEventPayload::AgentCompleted {
                summary: "Done".to_owned(),
                duration_ms: Some(45),
            },
        ))
        .await
        .unwrap();

    // Task 2: still Running / Waiting when application shuts down (simulates crash/restart!).
    let task_interrupted = AgentTaskId::new("task-interrupted");
    store
        .append_agent_event(AgentEvent::new(
            task_interrupted.clone(),
            Some(conv_id.clone()),
            1,
            AgentEventPayload::AgentStarted {
                agent_kind: AgentKind::Research,
                title: "Deep search".to_owned(),
                message_id: None,
                goal_summary: None,
            },
        ))
        .await
        .unwrap();
    store
        .append_agent_event(AgentEvent::new(
            task_interrupted.clone(),
            Some(conv_id.clone()),
            2,
            AgentEventPayload::AgentWaiting {
                reason: WaitingReason::ExternalTool,
                message: "Fetching documents...".to_owned(),
            },
        ))
        .await
        .unwrap();

    store.shutdown().await.unwrap();

    // Verify raw SQLite bytes contain ZERO secrets and schema version is >= 6.
    let raw_bytes = std::fs::read(&db_path).unwrap();
    let raw_lossy = String::from_utf8_lossy(&raw_bytes);
    assert!(!raw_lossy.contains("sk-1234567890"));
    assert!(!raw_lossy.contains("supersecret123"));

    // Reopen database -> simulates application restart!
    let reopened = SqliteStore::open(db_path.clone()).expect("reopen sqlite v6");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let max_ver: u32 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(max_ver, CURRENT_DB_SCHEMA_VERSION);
        assert!(max_ver >= 6);
    }

    let restored = reopened
        .list_session_agent_events(&conv_id, 100)
        .await
        .unwrap();
    // No TextDelta stored.
    assert!(
        restored
            .iter()
            .all(|e| e.event_type != kestrel_core::activity::AgentEventType::TextDelta)
    );

    let projections = project_agent_tasks(&restored, true);
    assert_eq!(projections.len(), 2);

    let p_done = projections
        .iter()
        .find(|p| p.task_id == task_done)
        .expect("completed task restored");
    assert_eq!(p_done.state, ActivityState::Completed);
    assert!(!p_done.interrupted_by_restart);
    assert!(p_done.title.contains("[REDACTED]"));

    let p_interrupted = projections
        .iter()
        .find(|p| p.task_id == task_interrupted)
        .expect("interrupted task restored");
    // Recovered task MUST NEVER be presented as actively running!
    assert_eq!(p_interrupted.state, ActivityState::Cancelled);
    assert!(p_interrupted.interrupted_by_restart);
    assert_eq!(
        p_interrupted.status_text,
        "Interrupted by previous shutdown"
    );

    // Retention pruning keeps only the newest `max_events` rows.
    let task_bulk = AgentTaskId::new("task-bulk");
    for seq in 1..=20 {
        reopened
            .append_agent_event(AgentEvent::new(
                task_bulk.clone(),
                Some(conv_id.clone()),
                seq,
                AgentEventPayload::StatusUpdated {
                    status_text: format!("Step {seq}"),
                    state: ActivityState::Running,
                    source: StatusSource::Runtime,
                },
            ))
            .await
            .unwrap();
    }
    let deleted = reopened
        .prune_session_agent_events(&conv_id, 10)
        .await
        .unwrap();
    assert!(deleted >= 10);
    let remaining = reopened
        .list_session_agent_events(&conv_id, 100)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 10);

    // Cascade delete conversation wipes associated activity events cleanly.
    reopened.delete_conversation(&conv_id).await.unwrap();
    let after_delete = reopened
        .list_session_agent_events(&conv_id, 100)
        .await
        .unwrap();
    assert!(after_delete.is_empty());

    reopened.shutdown().await.unwrap();
}
