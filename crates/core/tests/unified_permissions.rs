use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    AppSettings, ConversationId, ProjectId, ToolApprovalMode, ToolSafetyClass,
};
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::goal_integrity::InstructionAuthority;
use kestrel_core::permissions::{
    ApprovalBinding, ApprovalMode, ApprovalSource, DeniedOperationLedger, OperationCategory,
    PermissionDecision, PermissionManager, PermissionRequest, PermissionRuleEffect,
    PermissionScope, PermissionScopeRule, check_path_sandbox_invariant,
};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::{
    ConversationRepository, ProviderRepository, SecretStore, SettingsStore,
};
use kestrel_core::runtime::{AppCore, CoreDependencies};
use serde_json::json;
use std::sync::Mutex;

#[test]
fn permission_manager_enforces_all_three_approval_modes_and_hard_invariants() {
    let proj = ProjectId::new("proj-alpha");

    let ask_mgr =
        PermissionManager::from_settings(ToolApprovalMode::AskEveryAction, &BTreeMap::new());
    let auto_mgr =
        PermissionManager::from_settings(ToolApprovalMode::AutoApproveSafeReads, &BTreeMap::new());
    let full_mgr = PermissionManager::from_settings(ToolApprovalMode::FullAccess, &BTreeMap::new());

    // 1. Read-only workspace inspection
    let read_req = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        Some("Alpha".into()),
        None,
        "native-coding",
        "Coding Agent",
        "read_file",
        "coding__read_file",
        ToolSafetyClass::ReadOnly,
        json!({"path": "src/lib.rs"}),
        false,
        InstructionAuthority::User,
    );
    assert_eq!(read_req.category, OperationCategory::Read);
    assert!(matches!(
        ask_mgr.evaluate(&read_req, None),
        PermissionDecision::RequireApproval { .. }
    ));
    assert!(matches!(
        auto_mgr.evaluate(&read_req, None),
        PermissionDecision::Allow {
            source: ApprovalSource::AutomaticPolicy,
            ..
        }
    ));
    assert!(matches!(
        full_mgr.evaluate(&read_req, None),
        PermissionDecision::Allow {
            source: ApprovalSource::UserFullAccessPolicy,
            ..
        }
    ));

    // 2. Creating a brand-new staged artifact vs modifying an existing file
    let create_req = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        Some("Alpha".into()),
        None,
        "native-coding",
        "Coding Agent",
        "propose_edit",
        "coding__propose_edit",
        ToolSafetyClass::ProposeEdit,
        json!({"path": "src/new_file.rs", "proposed_content": "fn a() {}\n"}),
        false,
        InstructionAuthority::User,
    );
    assert_eq!(create_req.category, OperationCategory::Create);
    assert!(matches!(
        auto_mgr.evaluate(&create_req, None),
        PermissionDecision::Allow {
            source: ApprovalSource::AutomaticPolicy,
            ..
        }
    ));

    let mut modify_existing = create_req.clone();
    modify_existing.target_exists = true;
    modify_existing.category = OperationCategory::Modify;
    // Approve for Me NEVER silently overwrites an existing file.
    assert!(matches!(
        auto_mgr.evaluate(&modify_existing, None),
        PermissionDecision::RequireApproval { .. }
    ));
    // Full Access permits modifying inside authorized project scope.
    assert!(matches!(
        full_mgr.evaluate(&modify_existing, None),
        PermissionDecision::Allow {
            source: ApprovalSource::UserFullAccessPolicy,
            ..
        }
    ));

    // 3. Arbitrary terminal execution: blocked in Approve for Me, allowed inside project in Full Access.
    let exec_req = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        Some("Alpha".into()),
        None,
        "native-coding",
        "Coding Agent",
        "run_command",
        "coding__run_command",
        ToolSafetyClass::ExecuteCommand,
        json!({"program": "cargo", "args": ["test"]}),
        false,
        InstructionAuthority::User,
    );
    assert_eq!(exec_req.category, OperationCategory::Execute);
    assert!(matches!(
        auto_mgr.evaluate(&exec_req, None),
        PermissionDecision::RequireApproval { .. }
    ));
    assert!(matches!(
        full_mgr.evaluate(&exec_req, None),
        PermissionDecision::Allow {
            source: ApprovalSource::UserFullAccessPolicy,
            ..
        }
    ));

    // 4. Hard invariants: Delete, Permission, External MCP mutation ALWAYS require explicit confirmation EVEN in Full Access!
    let delete_cmd = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        Some("Alpha".into()),
        None,
        "native-coding",
        "Coding Agent",
        "run_command",
        "coding__run_command",
        ToolSafetyClass::ExecuteCommand,
        json!({"program": "rm", "args": ["-rf", "src"]}),
        false,
        InstructionAuthority::User,
    );
    assert_eq!(delete_cmd.category, OperationCategory::Delete);
    assert!(matches!(
        full_mgr.evaluate(&delete_cmd, None),
        PermissionDecision::RequireApproval {
            reversible: false,
            ..
        }
    ));

    let perm_cmd = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        Some("Alpha".into()),
        None,
        "native-coding",
        "Coding Agent",
        "run_command",
        "coding__run_command",
        ToolSafetyClass::ExecuteCommand,
        json!({"program": "chmod", "args": ["777", "script.sh"]}),
        false,
        InstructionAuthority::User,
    );
    assert_eq!(perm_cmd.category, OperationCategory::Permission);
    assert!(matches!(
        full_mgr.evaluate(&perm_cmd, None),
        PermissionDecision::RequireApproval {
            reversible: false,
            ..
        }
    ));

    let external_mcp = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        Some("Alpha".into()),
        None,
        "mcp-slack",
        "Slack",
        "post_message",
        "mcp__slack__post_message",
        ToolSafetyClass::ExecuteCommand,
        json!({"channel": "#general", "text": "hello"}),
        false,
        InstructionAuthority::User,
    );
    assert_eq!(external_mcp.category, OperationCategory::External);
    assert!(matches!(
        full_mgr.evaluate(&external_mcp, None),
        PermissionDecision::RequireApproval { .. }
    ));

    // 5. Hard invariant: Path traversal & sensitive files are DENIED in ALL modes including Full Access.
    for bad_path in [
        "../etc/passwd",
        "/etc/shadow",
        "~/.ssh/id_rsa",
        ".env",
        "secrets/prod.key",
    ] {
        assert!(check_path_sandbox_invariant(bad_path).is_some());
        let bad_req = PermissionRequest::from_tool_call(
            None,
            Some(proj.clone()),
            None,
            None,
            "native-coding",
            "Coding Agent",
            "read_file",
            "coding__read_file",
            ToolSafetyClass::ReadOnly,
            json!({"path": bad_path}),
            false,
            InstructionAuthority::User,
        );
        assert!(
            matches!(
                full_mgr.evaluate(&bad_req, None),
                PermissionDecision::Deny {
                    code: "sandbox_boundary_violation",
                    ..
                }
            ),
            "expected sandbox denial for {bad_path}"
        );
    }

    // 6. Hard invariant: Skill / ExternalUntrusted authority can NEVER authorize mutations.
    let mut untrusted_req = modify_existing.clone();
    untrusted_req.source_authority = InstructionAuthority::ExternalUntrusted;
    assert!(matches!(
        full_mgr.evaluate(&untrusted_req, None),
        PermissionDecision::Deny {
            code: "untrusted_authority",
            ..
        }
    ));
}

#[test]
fn narrower_scope_restrictions_override_broader_grants_and_binding_invalidates_on_change() {
    let proj = ProjectId::new("proj-1");
    let mut mgr = PermissionManager::from_settings(ToolApprovalMode::FullAccess, &BTreeMap::new());
    // Broad grant on project, narrower deny on directory, even narrower rule on file.
    mgr.rules.push(PermissionScopeRule {
        scope: PermissionScope::Project {
            project_id: proj.clone(),
        },
        categories: vec![OperationCategory::Modify],
        effect: PermissionRuleEffect::Allow,
        reason: "Project edits allowed".into(),
    });
    mgr.rules.push(PermissionScopeRule {
        scope: PermissionScope::Directory {
            project_id: proj.clone(),
            rel_prefix: "config".into(),
        },
        categories: vec![OperationCategory::Modify],
        effect: PermissionRuleEffect::Deny,
        reason: "Config directory is locked".into(),
    });

    let mut req = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        None,
        None,
        "native-coding",
        "Coding Agent",
        "propose_edit",
        "coding__propose_edit",
        ToolSafetyClass::ProposeEdit,
        json!({"path": "config/prod.toml", "proposed_content": "a = 1"}),
        false,
        InstructionAuthority::User,
    );
    req.category = OperationCategory::Modify;
    req.target_exists = true;

    assert!(matches!(
        mgr.evaluate(&req, None),
        PermissionDecision::Deny {
            code: "scoped_rule_denied",
            ..
        }
    ));

    // Approval binding changes immediately if arguments or target change.
    let b1 = ApprovalBinding::compute(&req);
    let mut req_modified = req.clone();
    req_modified.arguments = json!({"path": "config/prod.toml", "proposed_content": "a = 2"});
    let b2 = ApprovalBinding::compute(&req_modified);
    assert!(!b1.matches(&b2));

    // Denied operation ledger blocks retrying the same denied target/category via another tool.
    let mut ledger = DeniedOperationLedger::new();
    let original_req = PermissionRequest::from_tool_call(
        None,
        Some(proj.clone()),
        None,
        None,
        "native-coding",
        "Coding Agent",
        "propose_edit",
        "coding__propose_edit",
        ToolSafetyClass::ProposeEdit,
        json!({"path": "src/main.rs", "proposed_content": "v1"}),
        false,
        InstructionAuthority::User,
    );
    let binding = ApprovalBinding::compute(&original_req);
    ledger.record_denial(&original_req, &binding);

    let alternate_tool_req = PermissionRequest::from_tool_call(
        None,
        Some(proj),
        None,
        None,
        "native-work",
        "Work Agent",
        "create_artifact",
        "work__create_artifact",
        ToolSafetyClass::MutateWorkspace,
        json!({"output_path": "src/main.rs", "markdown_content": "v2"}),
        false,
        InstructionAuthority::User,
    );
    let full_mgr = PermissionManager::from_settings(ToolApprovalMode::FullAccess, &BTreeMap::new());
    assert!(matches!(
        full_mgr.evaluate(&alternate_tool_req, Some(&ledger)),
        PermissionDecision::Deny {
            code: "denied_operation_retry_blocked",
            ..
        }
    ));
}

struct MemSettings(Mutex<AppSettings>);
impl SettingsStore for MemSettings {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, kestrel_core::error::StorageError>> {
        let s = self.0.lock().unwrap().clone();
        Box::pin(async move { Ok(s) })
    }
    fn save<'a>(
        &'a self,
        settings: &'a AppSettings,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        *self.0.lock().unwrap() = settings.clone();
        Box::pin(async { Ok(()) })
    }
    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, kestrel_core::error::StorageError>> {
        let d = AppSettings::default();
        *self.0.lock().unwrap() = d.clone();
        Box::pin(async move { Ok(d) })
    }
}

struct EmptyConvRepo;
impl ConversationRepository for EmptyConvRepo {
    fn create_conversation(
        &self,
        _: kestrel_core::domain::ConversationRecord,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn get_conversation<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<
        'a,
        Result<Option<kestrel_core::domain::ConversationRecord>, kestrel_core::error::StorageError>,
    > {
        Box::pin(async { Ok(None) })
    }
    fn update_conversation(
        &self,
        _: kestrel_core::domain::ConversationRecord,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_conversation<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn list_conversations(
        &self,
    ) -> BoxFuture<
        '_,
        Result<Vec<kestrel_core::domain::ConversationSummary>, kestrel_core::error::StorageError>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn append_message(
        &self,
        _: kestrel_core::domain::Message,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn checkpoint_message<'a>(
        &'a self,
        _: &'a kestrel_core::domain::MessageId,
        _: &'a str,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn finalize_message(
        &self,
        _: kestrel_core::domain::MessageFinalize,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn reopen_stopped_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a kestrel_core::domain::MessageId,
    ) -> BoxFuture<'a, Result<kestrel_core::domain::Message, kestrel_core::error::StorageError>>
    {
        Box::pin(async {
            Err(kestrel_core::error::StorageError::Database(
                "not implemented".into(),
            ))
        })
    }
    fn list_active_branch<'a>(
        &'a self,
        _: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::Message>, kestrel_core::error::StorageError>>
    {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn list_branch_to_message<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a kestrel_core::domain::MessageId,
    ) -> BoxFuture<'a, Result<Vec<kestrel_core::domain::Message>, kestrel_core::error::StorageError>>
    {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn delete_message_subtree<'a>(
        &'a self,
        _: &'a ConversationId,
        _: &'a kestrel_core::domain::MessageId,
    ) -> BoxFuture<
        'a,
        Result<Option<kestrel_core::domain::MessageId>, kestrel_core::error::StorageError>,
    > {
        Box::pin(async { Ok(None) })
    }
    fn search_fts<'a>(
        &'a self,
        _: &'a str,
        _: usize,
    ) -> BoxFuture<
        'a,
        Result<Vec<kestrel_core::domain::SearchHit>, kestrel_core::error::StorageError>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct EmptyProvRepo;
impl ProviderRepository for EmptyProvRepo {
    fn list_providers(
        &self,
    ) -> BoxFuture<
        '_,
        Result<Vec<kestrel_core::domain::ProviderConfig>, kestrel_core::error::StorageError>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn upsert_provider(
        &self,
        _: kestrel_core::domain::ProviderConfig,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_provider<'a>(
        &'a self,
        _: &'a kestrel_core::domain::ProviderId,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct EmptySecrets;
impl SecretStore for EmptySecrets {
    fn resolve<'a>(
        &'a self,
        _: &'a kestrel_core::domain::ProviderId,
        _: &'a kestrel_core::domain::SecretRef,
    ) -> BoxFuture<'a, Result<Option<String>, kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(None) })
    }
    fn store_keyring<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_keyring<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn set_session_secret<'a>(
        &'a self,
        _: &'a kestrel_core::domain::ProviderId,
        _: String,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
    fn clear_session_secret<'a>(
        &'a self,
        _: &'a kestrel_core::domain::ProviderId,
    ) -> BoxFuture<'a, Result<(), kestrel_core::error::StorageError>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

#[tokio::test]
async fn runtime_set_approval_mode_requires_confirmation_for_full_access_and_persists_project_override()
 {
    let settings = Arc::new(MemSettings(Mutex::new(AppSettings::default())));
    let deps = CoreDependencies::new(
        settings.clone(),
        Arc::new(EmptyConvRepo),
        Arc::new(EmptyProvRepo),
        Arc::new(EmptySecrets),
    );
    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    let proj = ProjectId::new("proj-sec");
    // Unconfirmed Full Access must be rejected with ErrorBanner.
    handle
        .send_command(AppCommand::SetApprovalMode {
            project_id: Some(proj.clone()),
            mode: ToolApprovalMode::FullAccess,
            confirmed_full_access: false,
        })
        .unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(2), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ev, ControlEvent::ErrorBanner(msg) if msg.contains("confirmation")));

    // Confirmed Full Access succeeds, persists per-project override, and emits PermissionAuditRecorded.
    handle
        .send_command(AppCommand::SetApprovalMode {
            project_id: Some(proj.clone()),
            mode: ToolApprovalMode::FullAccess,
            confirmed_full_access: true,
        })
        .unwrap();
    let ev1 = tokio::time::timeout(Duration::from_secs(2), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    let ev2 = tokio::time::timeout(Duration::from_secs(2), handle.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev1,
        ControlEvent::SettingsUpdated(ref s)
            if s.effective_approval_mode(Some(&proj)) == ToolApprovalMode::FullAccess
                && s.tool_approval_mode == ToolApprovalMode::AskEveryAction
    ));
    assert!(matches!(
        ev2,
        ControlEvent::PermissionAuditRecorded(ref a)
            if a.approval_mode == ApprovalMode::FullAccess
                && a.category == OperationCategory::Permission
    ));

    handle.send_command(AppCommand::Shutdown).unwrap();
    let _ = join.await;
}
