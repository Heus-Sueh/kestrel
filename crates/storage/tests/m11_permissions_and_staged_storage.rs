use kestrel_core::domain::{ProjectId, StagedEdit, StagedEditId, StagedEditStatus};
use kestrel_core::permissions::{
    ApprovalMode, ApprovalSource, OperationCategory, PermissionAuditEvent, RiskLevel,
};
use kestrel_core::ports::storage::{PermissionAuditRepository, StagedEditRepository};
use kestrel_storage::SqliteStore;

#[tokio::test]
async fn sqlite_v11_persists_permission_audits_and_staged_edits_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("kestrel.db");

    let proj_a = ProjectId::new("proj-a");
    let proj_b = ProjectId::new("proj-b");
    let edit_id = StagedEditId::new("staged-restart-1");

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();

        let evt_a = PermissionAuditEvent::new(
            Some(proj_a.clone()),
            None,
            ApprovalMode::ApproveForMe,
            OperationCategory::Read,
            "coding__read_file",
            Some("src/main.rs".into()),
            "allow",
            ApprovalSource::AutomaticPolicy,
            RiskLevel::Low,
            "sha-a",
            "Auto-approved safe read",
        );
        let evt_b = PermissionAuditEvent::new(
            Some(proj_b.clone()),
            None,
            ApprovalMode::FullAccess,
            OperationCategory::Delete,
            "coding__run_command",
            Some("rm -rf tmp".into()),
            "deny",
            ApprovalSource::DeniedByUser,
            RiskLevel::Critical,
            "sha-b",
            "User denied destructive command",
        );
        store.record_permission_audit(evt_a).await.unwrap();
        store.record_permission_audit(evt_b).await.unwrap();

        let edit = StagedEdit {
            id: edit_id.clone(),
            project_id: Some(proj_a.clone()),
            conversation_id: None,
            rel_path: "src/app.rs".into(),
            description: "Persist pending edit across restart".into(),
            original_sha256: Some("abc123".into()),
            original_content: "fn old() {}\n".into(),
            proposed_content: "fn new() {}\n".into(),
            unified_diff:
                "--- a/src/app.rs\n+++ b/src/app.rs\n@@ -1,1 +1,1 @@\n-fn old() {}\n+fn new() {}\n"
                    .into(),
            status: StagedEditStatus::Pending,
            created_at: 1_700_000_000,
            backup_version_id: None,
            structural_diff_summary: None,
        };
        store.upsert_staged_edit(edit).await.unwrap();
        store.shutdown().await.unwrap();
    }

    // Reopen database to verify durability across restart.
    let reopened = SqliteStore::open(db_path).unwrap();
    let all_audits = reopened.list_permission_audits(None, 20).await.unwrap();
    assert_eq!(all_audits.len(), 2);

    let proj_a_audits = reopened
        .list_permission_audits(Some(&proj_a), 20)
        .await
        .unwrap();
    assert_eq!(proj_a_audits.len(), 1);
    assert_eq!(proj_a_audits[0].tool_name, "coding__read_file");
    assert_eq!(proj_a_audits[0].source, ApprovalSource::AutomaticPolicy);

    let persisted_edits = reopened.list_staged_edits().await.unwrap();
    assert_eq!(persisted_edits.len(), 1);
    assert_eq!(persisted_edits[0].id, edit_id);
    assert_eq!(persisted_edits[0].status, StagedEditStatus::Pending);

    // Update status and verify persistence.
    let mut applied = persisted_edits[0].clone();
    applied.status = StagedEditStatus::Applied;
    reopened.upsert_staged_edit(applied).await.unwrap();
    let updated = reopened.list_staged_edits().await.unwrap();
    assert_eq!(updated[0].status, StagedEditStatus::Applied);

    reopened.shutdown().await.unwrap();
}
