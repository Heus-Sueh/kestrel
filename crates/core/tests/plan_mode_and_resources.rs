//! Plan Mode domain, Resource Reference system, Security boundary, and Runtime Integration tests
//! (Sections 21, 22, 23, and 24).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kestrel_core::domain::{
    AppSettings, ConversationId, ConversationRecord, Message, MessageId, MessageRole,
    MessageStatus, ProjectId, ProviderConfig, ProviderId, SecretRef, StoredBlob,
};
use kestrel_core::error::StorageError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::goal_integrity::{GoalContract, GoalScope, SuccessCriterion};
use kestrel_core::plan_mode::{
    ClarificationQuestion, ExecutionPlan, PlanCompletionSummary, PlanFileImpact, PlanId,
    PlanItemStatus, PlanLifecycleState, PlanManager, PlanOperationClass, PlanStepItem,
    PlanValidator, PlannedFileAction,
};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::{
    BlobStore, ConversationRepository, GoalContractRepository, PlanRepository, ProviderRepository,
    ResourceRepository, SecretStore, SettingsStore,
};
use kestrel_core::resources::{
    FilePresentation, MessageBlock, MessageResourceLink, PreviewKind, Resource, ResourceId,
    ResourceLifecycleState, ResourceOrigin, ResourceType, attach_message_blocks,
    extract_message_blocks, extract_resource_links, parse_tabular_preview, select_preview_kind,
    validate_resource_access, validate_safe_relative_path,
};
use kestrel_core::runtime::{AppCore, CoreDependencies};
use serde_json::json;

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct InMemorySettings(Mutex<AppSettings>);
impl SettingsStore for InMemorySettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async { Ok(self.0.lock().unwrap().clone()) })
    }
    fn save(&self, settings: &AppSettings) -> BoxFuture<'_, Result<(), StorageError>> {
        let s = settings.clone();
        Box::pin(async move {
            *self.0.lock().unwrap() = s;
            Ok(())
        })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async {
            let def = AppSettings::default();
            *self.0.lock().unwrap() = def.clone();
            Ok(def)
        })
    }
}

struct InMemorySecrets;
impl SecretStore for InMemorySecrets {
    fn resolve<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _secret_ref: &'a SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _key: &'a str,
        _secret: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
        _secret: String,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _provider_id: &'a ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct InMemoryProviders;
impl ProviderRepository for InMemoryProviders {
    fn list_providers(&self) -> BoxFuture<'_, Result<Vec<ProviderConfig>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn upsert_provider(&self, _p: ProviderConfig) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        _id: &'a kestrel_core::domain::ProviderId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct InMemoryConversations(Mutex<HashMap<ConversationId, ConversationRecord>>);
impl ConversationRepository for InMemoryConversations {
    fn list_conversations(
        &self,
    ) -> BoxFuture<'_, Result<Vec<kestrel_core::domain::ConversationSummary>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn get_conversation<'a>(
        &'a self,
        id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ConversationRecord>, StorageError>> {
        let id = id.clone();
        Box::pin(async move { Ok(self.0.lock().unwrap().get(&id).cloned()) })
    }
    fn create_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(conv.id.clone(), conv);
            Ok(())
        })
    }
    fn update_conversation(
        &self,
        conv: ConversationRecord,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(conv.id.clone(), conv);
            Ok(())
        })
    }
    fn delete_conversation<'a>(
        &'a self,
        _id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn append_message(&self, _msg: Message) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn checkpoint_message<'a>(
        &'a self,
        _message_id: &'a MessageId,
        _content: &'a str,
        _reasoning: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn finalize_message(
        &self,
        _f: kestrel_core::domain::MessageFinalize,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Message, StorageError>> {
        Box::pin(async { Err(StorageError::Database("not used".to_owned())) })
    }
    fn list_active_branch<'a>(
        &'a self,
        _id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        _conversation_id: &'a ConversationId,
        _message_id: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<Message>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _cid: &'a ConversationId,
        _mid: &'a MessageId,
    ) -> BoxFuture<'a, Result<Option<MessageId>, StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _q: &'a str,
        _l: usize,
    ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::SearchHit>, StorageError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct InMemoryGoals(Mutex<HashMap<ConversationId, GoalContract>>);
impl GoalContractRepository for InMemoryGoals {
    fn get_goal_for_conversation<'a>(
        &'a self,
        cid: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<GoalContract>, StorageError>> {
        let cid = cid.clone();
        Box::pin(async move { Ok(self.0.lock().unwrap().get(&cid).cloned()) })
    }
    fn list_goal_contracts<'a>(
        &'a self,
        _pid: Option<&'a ProjectId>,
    ) -> BoxFuture<'a, Result<Vec<GoalContract>, StorageError>> {
        Box::pin(async { Ok(self.0.lock().unwrap().values().cloned().collect()) })
    }
    fn upsert_goal_contract(&self, c: GoalContract) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            if let Some(cid) = c.conversation_id.clone() {
                self.0.lock().unwrap().insert(cid, c);
            }
            Ok(())
        })
    }
    fn delete_goal_contract<'a>(
        &'a self,
        _gid: &'a kestrel_core::goal_integrity::GoalContractId,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct InMemoryPlans(Mutex<HashMap<PlanId, ExecutionPlan>>);
impl PlanRepository for InMemoryPlans {
    fn upsert_plan(&self, plan: ExecutionPlan) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.0.lock().unwrap().insert(plan.id.clone(), plan);
            Ok(())
        })
    }
    fn get_plan<'a>(
        &'a self,
        id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>> {
        let id = id.clone();
        Box::pin(async move { Ok(self.0.lock().unwrap().get(&id).cloned()) })
    }
    fn get_active_plan_for_session<'a>(
        &'a self,
        sid: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, StorageError>> {
        let sid = sid.clone();
        Box::pin(async move {
            Ok(self
                .0
                .lock()
                .unwrap()
                .values()
                .find(|p| p.session_id.as_ref() == Some(&sid))
                .cloned())
        })
    }
    fn list_plan_revisions<'a>(
        &'a self,
        id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPlan>, StorageError>> {
        let id = id.clone();
        Box::pin(async move {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .into_iter()
                .collect())
        })
    }
}

struct InMemoryResources {
    resources: Mutex<HashMap<ResourceId, Resource>>,
    links: Mutex<Vec<MessageResourceLink>>,
}
impl ResourceRepository for InMemoryResources {
    fn upsert_resource(&self, resource: Resource) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.resources
                .lock()
                .unwrap()
                .insert(resource.id.clone(), resource);
            Ok(())
        })
    }
    fn get_resource<'a>(
        &'a self,
        id: &'a ResourceId,
    ) -> BoxFuture<'a, Result<Option<Resource>, StorageError>> {
        let id = id.clone();
        Box::pin(async move { Ok(self.resources.lock().unwrap().get(&id).cloned()) })
    }
    fn list_session_resources<'a>(
        &'a self,
        sid: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>> {
        let sid = sid.clone();
        Box::pin(async move {
            Ok(self
                .resources
                .lock()
                .unwrap()
                .values()
                .filter(|r| r.session_id.as_ref() == Some(&sid))
                .cloned()
                .collect())
        })
    }
    fn list_project_resources<'a>(
        &'a self,
        pid: &'a ProjectId,
    ) -> BoxFuture<'a, Result<Vec<Resource>, StorageError>> {
        let pid = pid.clone();
        Box::pin(async move {
            Ok(self
                .resources
                .lock()
                .unwrap()
                .values()
                .filter(|r| r.project_id.as_ref() == Some(&pid))
                .cloned()
                .collect())
        })
    }
    fn link_message_resources(
        &self,
        links: Vec<MessageResourceLink>,
    ) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            self.links.lock().unwrap().extend(links);
            Ok(())
        })
    }
    fn list_message_resources<'a>(
        &'a self,
        mid: &'a MessageId,
    ) -> BoxFuture<'a, Result<Vec<MessageResourceLink>, StorageError>> {
        let mid = mid.clone();
        Box::pin(async move {
            Ok(self
                .links
                .lock()
                .unwrap()
                .iter()
                .filter(|l| l.message_id == mid)
                .cloned()
                .collect())
        })
    }
}

struct InMemoryBlobs(Mutex<HashMap<String, Vec<u8>>>);
impl BlobStore for InMemoryBlobs {
    fn store_image_bytes(&self, _b: Vec<u8>) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        Box::pin(async { Err(StorageError::Database("not used".to_owned())) })
    }
    fn read_blob<'a>(&'a self, rel_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        let key = rel_path.to_owned();
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .ok_or_else(|| StorageError::Database("blob not found".to_owned()))
        })
    }
    fn read_file_bounded<'a>(
        &'a self,
        _p: &'a std::path::Path,
        _m: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        Box::pin(async { Err(StorageError::Database("not used".to_owned())) })
    }
}

fn sample_step(id: &str, title: &str, op: PlanOperationClass, deps: &[&str]) -> PlanStepItem {
    PlanStepItem {
        id: id.to_owned(),
        order: 0,
        title: title.to_owned(),
        short_description: format!("Short desc for {id}"),
        detailed_description: format!("Detailed desc for {id}"),
        expected_actions: vec![format!("Execute {id}")],
        operation_class: op,
        depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
        expected_files: Vec::new(),
        risks: Vec::new(),
        completion_criteria: vec![format!("{id} verified")],
        status: PlanItemStatus::Pending,
        actual_summary: None,
        non_idempotent: false,
        evidence: Vec::new(),
        blocked_reason: None,
    }
}

#[test]
fn plan_mode_domain_lifecycle_validation_clarification_and_verification_gate() {
    let conv_id = ConversationId::new("conv-plan-1");
    let mut plan = PlanManager::create_plan(
        Some(ProjectId::new("proj-1")),
        Some(conv_id),
        None,
        "Auth Refactor".to_owned(),
        "Add bounded JWT clock skew".to_owned(),
        "Update auth_service.rs and add regression tests".to_owned(),
        vec!["Preserve verify_token signature".to_owned()],
        vec![
            sample_step(
                "s1",
                "Inspect auth files",
                PlanOperationClass::ReadOnly,
                &[],
            ),
            sample_step(
                "s2",
                "Edit auth_service.rs",
                PlanOperationClass::FileModification,
                &["s1"],
            ),
            sample_step(
                "s3",
                "Run auth tests",
                PlanOperationClass::CommandExecution,
                &["s2"],
            ),
        ],
        vec![ClarificationQuestion {
            id: "q1".to_owned(),
            prompt: "Fixed 30s constant or configurable?".to_owned(),
            options: vec!["Fixed 30s".to_owned(), "Configurable".to_owned()],
            allow_free_text: true,
            required: true,
            answer: None,
        }],
        vec!["Avoid widening leeway beyond 30s".to_owned()],
        vec!["cargo test passes".to_owned()],
    );

    // Starts in Clarifying because q1 is required and unanswered; protected mutations forbidden.
    assert_eq!(plan.state, PlanLifecycleState::Clarifying);
    assert!(!plan.state.allows_protected_mutations());
    assert!(PlanManager::approve_revision(&mut plan, 1).is_err());

    // Answering clarification moves plan into Review and unlocks validation.
    PlanManager::answer_clarification(&mut plan, "q1", "Fixed 30s".to_owned()).unwrap();
    assert_eq!(plan.state, PlanLifecycleState::Review);
    assert!(PlanValidator::validate(&plan).is_empty());

    // Unapproved plan cannot start execution.
    assert!(PlanManager::begin_execution(&mut plan).is_err());

    // Adding a requirement bumps revision (1 -> 2) and preserves existing steps.
    PlanManager::add_requirement(&mut plan, "No DB migration".to_owned()).unwrap();
    assert_eq!(plan.revision, 2);
    assert_eq!(plan.steps.len(), 3);

    // Approving stale revision 1 fails; approving current revision 2 succeeds.
    assert!(PlanManager::approve_revision(&mut plan, 1).is_err());
    PlanManager::approve_revision(&mut plan, 2).unwrap();
    PlanManager::begin_execution(&mut plan).unwrap();
    assert!(plan.state.allows_protected_mutations());

    // Step s2 cannot execute before prerequisite s1 completes.
    assert!(PlanManager::ensure_step_ready(&plan, "s2").is_err());
    plan.steps[0].status = PlanItemStatus::Completed;
    assert!(PlanManager::ensure_step_ready(&plan, "s2").is_ok());

    // Completion MUST NOT claim Completed if verification failed!
    PlanManager::finalize_with_verification(
        &mut plan,
        PlanCompletionSummary {
            completed_steps: vec!["s1".to_owned()],
            incomplete_steps: vec!["s2".to_owned(), "s3".to_owned()],
            verification_passed: false,
            ..Default::default()
        },
    );
    assert_eq!(plan.state, PlanLifecycleState::Failed);
}

#[test]
fn security_blocks_traversal_sensitive_files_cross_project_and_non_idempotent_recovery() {
    // 1. Path traversal, absolute paths, and sensitive credential files are rejected.
    for bad in [
        "../secret.txt",
        "/etc/passwd",
        "~/.ssh/id_rsa",
        "C:/Windows/win.ini",
        ".env",
        "deploy/.env.production",
        "keys/server.pem",
        "keys/private.key",
        "foo\0bar.rs",
    ] {
        assert!(
            validate_safe_relative_path(bad).is_err(),
            "expected unsafe path '{bad}' to be rejected"
        );
    }

    // 2. PlanValidator rejects plans with unsafe expected file paths.
    let mut bad_step = sample_step("s1", "Leak env", PlanOperationClass::ReadOnly, &[]);
    bad_step.expected_files.push(PlanFileImpact {
        path: "../.env".to_owned(),
        action: PlannedFileAction::Inspect,
        resource_id: None,
        lifecycle: ResourceLifecycleState::Existing,
        actual_performed: false,
    });
    let bad_plan = PlanManager::create_plan(
        None,
        None,
        None,
        "Bad".to_owned(),
        "Obj".to_owned(),
        "Sum".to_owned(),
        vec![],
        vec![bad_step],
        vec![],
        vec![],
        vec![],
    );
    assert!(!PlanValidator::validate(&bad_plan).is_empty());

    // 3. Cross-project & session-scoped isolation in validate_resource_access.
    let project_res = Resource::new_workspace_file(
        Some(ProjectId::new("proj-a")),
        Some(ConversationId::new("conv-a")),
        "src/lib.rs",
        ResourceOrigin::ProjectExisting,
        ResourceLifecycleState::Existing,
    )
    .unwrap();
    assert!(
        validate_resource_access(
            &project_res,
            Some(&ProjectId::new("proj-b")),
            Some(&ConversationId::new("conv-a"))
        )
        .is_err()
    );
    // Standalone chat (active_project_id = None) MUST NOT access a project's files.
    assert!(
        validate_resource_access(
            &project_res,
            None,
            Some(&ConversationId::new("conv-standalone"))
        )
        .is_err()
    );
    assert!(
        validate_resource_access(
            &project_res,
            Some(&ProjectId::new("proj-a")),
            Some(&ConversationId::new("conv-b"))
        )
        .is_ok()
    );

    let session_only_res = Resource::new_workspace_file(
        None,
        Some(ConversationId::new("conv-a")),
        "notes.md",
        ResourceOrigin::AgentGenerated,
        ResourceLifecycleState::Created,
    )
    .unwrap();
    assert!(
        validate_resource_access(
            &session_only_res,
            None,
            Some(&ConversationId::new("conv-b"))
        )
        .is_err()
    );
    assert!(
        validate_resource_access(
            &session_only_res,
            None,
            Some(&ConversationId::new("conv-a"))
        )
        .is_ok()
    );

    // 4. Recovery never blindly repeats interrupted non-idempotent steps (e.g. CommandExecution).
    let mut plan = PlanManager::create_plan(
        None,
        None,
        None,
        "Deploy".to_owned(),
        "Run migration".to_owned(),
        "Summary".to_owned(),
        vec![],
        vec![
            sample_step("s1", "Inspect", PlanOperationClass::ReadOnly, &[]),
            sample_step(
                "s2",
                "Run script",
                PlanOperationClass::CommandExecution,
                &["s1"],
            ),
        ],
        vec![],
        vec![],
        vec![],
    );
    PlanManager::approve_revision(&mut plan, 1).unwrap();
    PlanManager::begin_execution(&mut plan).unwrap();
    plan.steps[0].status = PlanItemStatus::Completed;
    plan.steps[1].status = PlanItemStatus::Running;
    assert!(plan.steps[1].non_idempotent);

    PlanManager::mark_recovered_interrupted(&mut plan);
    assert_eq!(plan.state, PlanLifecycleState::Interrupted);
    assert_eq!(plan.steps[1].status, PlanItemStatus::Blocked);

    let skipped = PlanManager::resume_from_checkpoint(&mut plan).unwrap();
    assert_eq!(skipped, vec!["s1".to_owned()]);
    assert_eq!(plan.steps[1].status, PlanItemStatus::Blocked);
}

#[test]
fn structured_message_blocks_backward_compat_and_preview_selection() {
    // Legacy plain-text message without metadata["blocks"] gracefully yields one Text block.
    let legacy = Message {
        id: MessageId::new("m-legacy"),
        conversation_id: ConversationId::new("c1"),
        parent_id: None,
        role: MessageRole::Assistant,
        content: "Plain historical message".to_owned(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: json!({}),
        created_at: 100,
        completed_at: Some(100),
    };
    assert_eq!(
        extract_message_blocks(&legacy),
        vec![MessageBlock::Text {
            content: "Plain historical message".to_owned()
        }]
    );

    // Structured message preserves mixed block ordering and extracts stable resource links.
    let res_id = ResourceId::new("res-auth-01");
    let blocks = vec![
        MessageBlock::Text {
            content: "Inspected ".to_owned(),
        },
        MessageBlock::FileReference {
            resource_id: res_id.clone(),
            presentation: FilePresentation::InlineChip,
        },
        MessageBlock::FileReference {
            resource_id: res_id.clone(),
            presentation: FilePresentation::ModifiedFileCard,
        },
    ];
    let mut meta = json!({ "tool_calls": [] });
    attach_message_blocks(&mut meta, &blocks);
    let mut rich = legacy.clone();
    rich.metadata = meta;
    let decoded = extract_message_blocks(&rich);
    assert_eq!(decoded, blocks);
    assert!(rich.metadata.get("tool_calls").is_some());

    let links = extract_resource_links(&rich.id, &decoded);
    assert_eq!(links.len(), 2);
    assert_eq!(links[0].resource_id, res_id);
    assert_eq!(links[1].presentation, FilePresentation::ModifiedFileCard);

    // Preview kind selection & CSV tabular parsing.
    let csv_res = Resource::new_workspace_file(
        None,
        None,
        "data/metrics.csv",
        ResourceOrigin::UserProvided,
        ResourceLifecycleState::Existing,
    )
    .unwrap();
    assert_eq!(select_preview_kind(&csv_res), PreviewKind::Tabular);
    let rows = parse_tabular_preview("a,b\n1,2\n3,4\n", ',');
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], vec!["a", "b"]);
}

#[tokio::test]
async fn app_core_integrates_plan_approval_goal_sync_and_resource_preview() {
    let conv_id = ConversationId::new("conv-rt-int");
    let goals = Arc::new(InMemoryGoals(Mutex::new(HashMap::new())));
    let contract = GoalContract::new(
        Some(conv_id.clone()),
        None,
        "Fix auth".to_owned(),
        GoalScope::default(),
        vec!["Preserve public API".to_owned()],
        vec![SuccessCriterion {
            id: "c1".to_owned(),
            description: "Tests pass".to_owned(),
            mandatory: true,
            satisfied: false,
            evidence: None,
        }],
        true,
    );
    goals.upsert_goal_contract(contract).await.unwrap();

    let plans = Arc::new(InMemoryPlans(Mutex::new(HashMap::new())));
    let resources = Arc::new(InMemoryResources {
        resources: Mutex::new(HashMap::new()),
        links: Mutex::new(Vec::new()),
    });
    let blobs = Arc::new(InMemoryBlobs(Mutex::new(HashMap::from([(
        "blobs/cases".to_owned(),
        b"case,expected\nvalid,ok\nexpired,err\n".to_vec(),
    )]))));

    let csv_res = Resource {
        id: ResourceId::new("res-csv-rt"),
        project_id: None,
        session_id: Some(conv_id.clone()),
        name: "cases.csv".to_owned(),
        rel_path: None,
        storage_key: Some("blobs/cases".to_owned()),
        mime_type: Some("text/csv".to_owned()),
        size_bytes: Some(33),
        resource_type: ResourceType::Attachment,
        origin: ResourceOrigin::UserProvided,
        lifecycle: ResourceLifecycleState::Existing,
        staged_edit_id: None,
        task_id: None,
        version: 1,
        created_at: 100,
        updated_at: 100,
    };
    resources.upsert_resource(csv_res).await.unwrap();

    let deps = CoreDependencies::new(
        Arc::new(InMemorySettings(Mutex::new(AppSettings::default()))),
        Arc::new(InMemoryConversations(Mutex::new(HashMap::new()))),
        Arc::new(InMemoryProviders),
        Arc::new(InMemorySecrets),
    )
    .with_goal_contracts(goals.clone())
    .with_plans(plans.clone())
    .with_resources(resources.clone())
    .with_blobs(blobs);

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    // 1. Open registered CSV attachment -> returns Tabular ResourcePreviewPayload.
    handle
        .send_command(AppCommand::OpenResourcePreview {
            resource_id: ResourceId::new("res-csv-rt"),
            source_message_id: Some(MessageId::new("m1")),
        })
        .unwrap();

    let mut preview_ok = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        for ev in handle.poll_frame_updates().1 {
            if let ControlEvent::ResourcePreviewLoaded(payload) = ev
                && payload.resource.id.as_str() == "res-csv-rt"
            {
                assert_eq!(payload.preview_kind, PreviewKind::Tabular);
                assert_eq!(payload.tabular_rows.as_ref().map(Vec::len), Some(3));
                preview_ok = true;
            }
        }
        if preview_ok {
            break;
        }
    }
    assert!(preview_ok, "expected ResourcePreviewLoaded for res-csv-rt");

    // 2. Opening unknown resource returns safe Unavailable payload without crashing.
    handle
        .send_command(AppCommand::OpenResourcePreview {
            resource_id: ResourceId::new("res-missing-xyz"),
            source_message_id: None,
        })
        .unwrap();
    let mut missing_ok = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        for ev in handle.poll_frame_updates().1 {
            if let ControlEvent::ResourcePreviewLoaded(payload) = ev
                && payload.resource.id.as_str() == "res-missing-xyz"
            {
                assert!(matches!(
                    payload.preview_kind,
                    PreviewKind::Unavailable { .. }
                ));
                missing_ok = true;
            }
        }
        if missing_ok {
            break;
        }
    }
    assert!(missing_ok, "expected safe Unavailable preview payload");

    // 3. Upsert plan -> Edit step -> Stale rev approval rejected -> Current rev approval syncs GoalContract.
    let plan = PlanManager::create_plan(
        None,
        Some(conv_id.clone()),
        None,
        "JWT Fix".to_owned(),
        "Apply 30s leeway".to_owned(),
        "Edit auth_service.rs".to_owned(),
        vec![],
        vec![sample_step(
            "s1",
            "Edit auth",
            PlanOperationClass::FileModification,
            &[],
        )],
        vec![],
        vec![],
        vec![],
    );
    let plan_id = plan.id.clone();
    handle
        .send_command(AppCommand::UpsertExecutionPlan { plan })
        .unwrap();
    handle
        .send_command(AppCommand::EditPlanStep {
            plan_id: plan_id.clone(),
            step_id: "s1".to_owned(),
            title: "Edit auth_service.rs safely".to_owned(),
            short_description: "Apply bounded leeway".to_owned(),
            operation_class: None,
        })
        .unwrap();
    // Stale revision 1 must be rejected
    handle
        .send_command(AppCommand::ApproveExecutionPlan {
            plan_id: plan_id.clone(),
            expected_revision: 1,
        })
        .unwrap();
    // Current revision 2 succeeds
    handle
        .send_command(AppCommand::ApproveExecutionPlan {
            plan_id: plan_id.clone(),
            expected_revision: 2,
        })
        .unwrap();

    let mut approved_executing = false;
    let mut saw_stale_error = false;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        for ev in handle.poll_frame_updates().1 {
            match ev {
                ControlEvent::ErrorBanner(msg) if msg.contains("stale revision 1") => {
                    saw_stale_error = true;
                }
                ControlEvent::ExecutionPlanUpdated { plan: Some(p), .. }
                    if p.id == plan_id && p.state == PlanLifecycleState::Executing =>
                {
                    approved_executing = true;
                }
                _ => {}
            }
        }
        if approved_executing && saw_stale_error {
            break;
        }
    }
    assert!(saw_stale_error, "expected stale revision rejection banner");
    assert!(
        approved_executing,
        "expected plan to transition to Executing on rev 2"
    );

    let synced_goal = goals
        .get_goal_for_conversation(&conv_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        synced_goal
            .pending_plan
            .as_ref()
            .is_some_and(|p| p.approved),
        "GoalContract must reflect approved plan"
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    join.await.unwrap();
}
