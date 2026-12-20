//! SQLite v7 persistence tests for the Unified Resource Registry (`resources`,
//! `message_resources`) and persistent Plan Mode (`execution_plans`, `plan_revisions`)
//! including simulated application restart recovery.

use kestrel_core::domain::{
    ConversationId, ConversationRecord, Message, MessageId, MessageRole, MessageStatus, ProjectId,
    ProjectRecord, SamplingParams,
};
use kestrel_core::plan_mode::{
    PlanItemStatus, PlanLifecycleState, PlanManager, PlanOperationClass, PlanStepItem,
};
use kestrel_core::ports::storage::{
    ConversationRepository, PlanRepository, ProjectRepository, ResourceRepository,
};
use kestrel_core::resources::{
    FilePresentation, MessageResourceLink, Resource, ResourceLifecycleState, ResourceOrigin,
};
use kestrel_storage::SqliteStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn sqlite_v7_persists_resources_multi_message_links_plan_revisions_and_recovers_after_restart()
 {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 7) };

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("plan_resources_v7.db");

    let project_id = ProjectId::new("proj-v7");
    let conv_id = ConversationId::new("conv-v7");
    let msg1_id = MessageId::new("msg-v7-1");
    let msg2_id = MessageId::new("msg-v7-2");

    let (res_id, plan_id) = {
        let store = SqliteStore::open(db_path.clone()).expect("open sqlite v7");

        store
            .upsert_project(ProjectRecord {
                id: project_id.clone(),
                name: "Auth Service".to_owned(),
                goal: "Harden JWT".to_owned(),
                instructions: String::new(),
                root_dir: Some("/tmp/auth-service".to_owned()),
                default_provider_id: None,
                default_model_id: None,
                archived: false,
                created_at: 100,
                updated_at: 100,
            })
            .await
            .unwrap();

        store
            .create_conversation(ConversationRecord {
                id: conv_id.clone(),
                title: "Plan Mode Persistence".to_owned(),
                project_id: Some(project_id.clone()),
                provider_id: None,
                model_id: None,
                assistant_id: None,
                active_leaf_message_id: None,
                system_prompt: String::new(),
                params: SamplingParams::default(),
                archived: false,
                created_at: 100,
                updated_at: 100,
            })
            .await
            .unwrap();

        for (mid, text) in [
            (&msg1_id, "First reference"),
            (&msg2_id, "Second reference"),
        ] {
            store
                .append_message(Message {
                    id: mid.clone(),
                    conversation_id: conv_id.clone(),
                    parent_id: None,
                    role: MessageRole::Assistant,
                    content: text.to_owned(),
                    reasoning: None,
                    status: MessageStatus::Completed,
                    provider_id: None,
                    model_id: None,
                    error_code: None,
                    error_message: None,
                    usage: None,
                    metadata: json!({}),
                    created_at: 101,
                    completed_at: Some(101),
                })
                .await
                .unwrap();
        }

        // 1. Persist a Resource and link TWO separate messages to the SAME ResourceId.
        let resource = Resource::new_workspace_file(
            Some(project_id.clone()),
            Some(conv_id.clone()),
            "src/auth_service.rs",
            ResourceOrigin::ProjectExisting,
            ResourceLifecycleState::Existing,
        )
        .unwrap();
        let res_id = resource.id.clone();
        store.upsert_resource(resource).await.unwrap();
        store
            .link_message_resources(vec![
                MessageResourceLink {
                    message_id: msg1_id.clone(),
                    resource_id: res_id.clone(),
                    presentation: FilePresentation::InlineChip,
                    block_index: 0,
                },
                MessageResourceLink {
                    message_id: msg2_id.clone(),
                    resource_id: res_id.clone(),
                    presentation: FilePresentation::ModifiedFileCard,
                    block_index: 1,
                },
            ])
            .await
            .unwrap();

        // 2. Persist an ExecutionPlan across 2 revisions and leave it actively Executing to simulate crash.
        let mut plan = PlanManager::create_plan(
            Some(project_id.clone()),
            Some(conv_id.clone()),
            None,
            "JWT Leeway Plan".to_owned(),
            "Add bounded 30s clock-skew tolerance".to_owned(),
            "Inspect, edit, and test".to_owned(),
            vec!["Keep public API".to_owned()],
            vec![
                PlanStepItem {
                    id: "s1".to_owned(),
                    order: 1,
                    title: "Inspect auth_service.rs".to_owned(),
                    short_description: "Read-only check".to_owned(),
                    detailed_description: String::new(),
                    expected_actions: vec![],
                    operation_class: PlanOperationClass::ReadOnly,
                    depends_on: vec![],
                    expected_files: vec![],
                    risks: vec![],
                    completion_criteria: vec![],
                    status: PlanItemStatus::Completed,
                    actual_summary: Some("Found expiry check".to_owned()),
                    non_idempotent: false,
                    evidence: vec![],
                    blocked_reason: None,
                },
                PlanStepItem {
                    id: "s2".to_owned(),
                    order: 2,
                    title: "Run cargo test".to_owned(),
                    short_description: "Verify auth suite".to_owned(),
                    detailed_description: String::new(),
                    expected_actions: vec![],
                    operation_class: PlanOperationClass::CommandExecution,
                    depends_on: vec!["s1".to_owned()],
                    expected_files: vec![],
                    risks: vec![],
                    completion_criteria: vec![],
                    status: PlanItemStatus::Pending,
                    actual_summary: None,
                    non_idempotent: true,
                    evidence: vec![],
                    blocked_reason: None,
                },
            ],
            vec![],
            vec![],
            vec!["cargo test passes".to_owned()],
        );
        let plan_id = plan.id.clone();
        store.upsert_plan(plan.clone()).await.unwrap();

        PlanManager::add_requirement(&mut plan, "Zero schema changes".to_owned()).unwrap();
        PlanManager::approve_revision(&mut plan, 2).unwrap();
        PlanManager::begin_execution(&mut plan).unwrap();
        plan.steps[1].status = PlanItemStatus::Running;
        store.upsert_plan(plan).await.unwrap();

        store.shutdown().await.unwrap();
        (res_id, plan_id)
    };

    // 3. Reopen database (simulating app restart): resources & links survive, and Executing plan
    //    MUST recover safely as Interrupted with running non-idempotent step marked Blocked!
    let reopened = SqliteStore::open(db_path).expect("reopen sqlite v7");

    let loaded_res = reopened
        .get_resource(&res_id)
        .await
        .unwrap()
        .expect("resource survives restart");
    assert_eq!(loaded_res.rel_path.as_deref(), Some("src/auth_service.rs"));

    let session_res = reopened.list_session_resources(&conv_id).await.unwrap();
    assert_eq!(session_res.len(), 1);
    let project_res = reopened.list_project_resources(&project_id).await.unwrap();
    assert_eq!(project_res.len(), 1);

    let m1_links = reopened.list_message_resources(&msg1_id).await.unwrap();
    let m2_links = reopened.list_message_resources(&msg2_id).await.unwrap();
    assert_eq!(m1_links.len(), 1);
    assert_eq!(m2_links.len(), 1);
    assert_eq!(m1_links[0].resource_id, res_id);
    assert_eq!(m2_links[0].resource_id, res_id);
    assert_eq!(m2_links[0].presentation, FilePresentation::ModifiedFileCard);

    let recovered_plan = reopened
        .get_active_plan_for_session(&conv_id)
        .await
        .unwrap()
        .expect("plan survives restart");
    assert_eq!(recovered_plan.id, plan_id);
    assert_eq!(recovered_plan.state, PlanLifecycleState::Interrupted);
    assert_eq!(recovered_plan.steps[0].status, PlanItemStatus::Completed);
    assert_eq!(recovered_plan.steps[1].status, PlanItemStatus::Blocked);

    let revisions = reopened.list_plan_revisions(&plan_id).await.unwrap();
    assert_eq!(
        revisions.len(),
        2,
        "both rev 1 and rev 2 audit snapshots must persist"
    );

    reopened.shutdown().await.unwrap();
}
