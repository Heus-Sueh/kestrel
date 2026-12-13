use kestrel_core::domain::{
    ConversationId, ConversationRecord, ProjectId, ProjectRecord, SamplingParams,
};
use kestrel_core::goal_integrity::{
    ExecutionPlanProposal, GoalContract, GoalScope, GoalState, ProposedPlanStep, SuccessCriterion,
};
use kestrel_core::ports::storage::{
    ConversationRepository, GoalContractRepository, ProjectRepository,
};
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use kestrel_storage::sqlite::SqliteStore;

#[tokio::test]
async fn sqlite_v5_persists_goal_contracts_checkpoints_and_cascades_on_conversation_delete() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("kestrel_m10_6a.db");

    let store = SqliteStore::open(db_path.clone()).expect("open sqlite v5");
    let conv_id = ConversationId::new("conv-goal-1");
    let proj_id = ProjectId::new("proj-goal-1");

    store
        .upsert_project(ProjectRecord {
            id: proj_id.clone(),
            name: "Goal Test".into(),
            goal: "Ship goal integrity".into(),
            instructions: String::new(),
            root_dir: Some("/tmp/goal-test".into()),
            default_provider_id: None,
            default_model_id: None,
            archived: false,
            created_at: 10,
            updated_at: 10,
        })
        .await
        .unwrap();

    store
        .create_conversation(ConversationRecord {
            id: conv_id.clone(),
            title: "Goal Session".into(),
            project_id: Some(proj_id.clone()),
            provider_id: None,
            model_id: None,
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: 10,
            updated_at: 10,
        })
        .await
        .unwrap();

    let mut contract = GoalContract::new(
        Some(conv_id.clone()),
        Some(proj_id.clone()),
        "Build deterministic goal policy engine",
        GoalScope {
            allowed_path_prefixes: vec!["crates/core".into()],
            denied_path_prefixes: vec!["crates/core/secrets".into()],
            allow_mutations: true,
            allow_shell_commands: false,
            allow_git_commit: false,
            allow_network: true,
            allowed_tools: Vec::new(),
            denied_tools: Vec::new(),
        },
        vec!["No unsafe code".into()],
        vec![SuccessCriterion {
            id: "c1".into(),
            description: "All unit tests pass".into(),
            mandatory: true,
            satisfied: false,
            evidence: None,
        }],
        true,
    );
    contract
        .propose_plan(ExecutionPlanProposal {
            plan_id: "plan-1".into(),
            summary: "Add goal_integrity.rs and SQLite v5".into(),
            steps: vec![ProposedPlanStep {
                id: "s1".into(),
                title: "Write goal_integrity.rs".into(),
                tool_hint: Some("propose_edit".into()),
                target_paths: vec!["crates/core/src/goal_integrity.rs".into()],
                mutating: true,
                completed: false,
            }],
            approved: false,
            approved_at: None,
        })
        .unwrap();

    store.upsert_goal_contract(contract.clone()).await.unwrap();
    store.shutdown().await.unwrap();

    // Reopen database from disk to prove durable checkpoint survival across restarts.
    let reopened = SqliteStore::open(db_path.clone()).expect("reopen sqlite v5");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let max_ver: u32 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(max_ver, CURRENT_DB_SCHEMA_VERSION);
        assert!(max_ver >= 5);
    }

    let loaded = reopened
        .get_goal_for_conversation(&conv_id)
        .await
        .unwrap()
        .expect("goal contract survives restart");
    assert_eq!(loaded.id, contract.id);
    assert_eq!(loaded.objective, "Build deterministic goal policy engine");
    assert_eq!(loaded.state, GoalState::AwaitingPlanApproval);
    assert!(loaded.plan_mode);
    assert_eq!(loaded.scope.allowed_path_prefixes, vec!["crates/core"]);
    assert!(!loaded.scope.allow_shell_commands);

    let by_proj = reopened.list_goal_contracts(Some(&proj_id)).await.unwrap();
    assert_eq!(by_proj.len(), 1);

    // Deleting the conversation cascades and cleans up its goal contract.
    reopened.delete_conversation(&conv_id).await.unwrap();
    assert!(
        reopened
            .get_goal_for_conversation(&conv_id)
            .await
            .unwrap()
            .is_none()
    );
    reopened.shutdown().await.unwrap();
}
