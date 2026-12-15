use std::fs;

use kestrel_core::domain::{StagedEditStatus, ToolExecutionContext};
use kestrel_tools_coding::diff::{
    apply_or_reject_staged_hunk, apply_staged_edit_to_disk, parse_unified_diff_hunks,
    rollback_staged_edit_on_disk, stage_file_edit,
};
use kestrel_tools_coding::policy::{CodingToolError, WorkspacePolicy};

#[test]
fn hunk_accept_applies_immediately_and_reject_leaves_disk_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("lib.rs");
    let original = (1..=20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&file_path, &original).unwrap();

    // Two clearly separated changes -> 2 independent hunks.
    let proposed = original
        .replace("line 2", "line 2 UPDATED")
        .replace("line 19", "line 19 UPDATED");

    let policy = WorkspacePolicy::new(dir.path()).unwrap();
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: Some(dir.path().to_path_buf()),
        conversation_id: None,
    };

    let staged = stage_file_edit(&policy, &ctx, "lib.rs", proposed, "Two hunks".into()).unwrap();
    let hunks = parse_unified_diff_hunks(&staged.unified_diff);
    assert_eq!(hunks.len(), 2, "expected 2 independent diff hunks");

    // Accepting hunk 0 applies hunk 0 immediately to disk while leaving hunk 1 pending.
    let after_hunk0 = apply_or_reject_staged_hunk(&policy, &staged, 0, true).unwrap();
    assert_eq!(after_hunk0.status, StagedEditStatus::Pending);
    let disk_after_hunk0 = fs::read_to_string(&file_path).unwrap();
    assert!(disk_after_hunk0.contains("line 2 UPDATED"));
    assert!(!disk_after_hunk0.contains("line 19 UPDATED"));
    assert_eq!(parse_unified_diff_hunks(&after_hunk0.unified_diff).len(), 1);

    // Rejecting the remaining hunk leaves disk with only hunk 0 applied and resolves the edit.
    let after_reject = apply_or_reject_staged_hunk(&policy, &after_hunk0, 0, false).unwrap();
    assert_eq!(after_reject.status, StagedEditStatus::Rejected);
    let disk_final = fs::read_to_string(&file_path).unwrap();
    assert_eq!(disk_final, disk_after_hunk0);
}

#[test]
fn stale_sha256_conflict_is_detected_and_rollback_restores_previous_version() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("notes.txt");
    fs::write(&file_path, "v1\n").unwrap();

    let policy = WorkspacePolicy::new(dir.path()).unwrap();
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: Some(dir.path().to_path_buf()),
        conversation_id: None,
    };

    let staged =
        stage_file_edit(&policy, &ctx, "notes.txt", "v2\n".into(), "Update".into()).unwrap();

    // External concurrent edit triggers StaleStagedEdit on hunk or full apply.
    fs::write(&file_path, "external-edit\n").unwrap();
    assert!(matches!(
        apply_staged_edit_to_disk(&policy, &staged),
        Err(CodingToolError::StaleStagedEdit { .. })
    ));
    assert!(matches!(
        apply_or_reject_staged_hunk(&policy, &staged, 0, true),
        Err(CodingToolError::StaleStagedEdit { .. })
    ));

    // Re-stage from current disk state, apply cleanly, then rollback to restore exact baseline.
    let fresh = stage_file_edit(
        &policy,
        &ctx,
        "notes.txt",
        "v3-approved\n".into(),
        "Approved update".into(),
    )
    .unwrap();
    apply_staged_edit_to_disk(&policy, &fresh).unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "v3-approved\n");

    rollback_staged_edit_on_disk(&policy, &fresh).unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), "external-edit\n");

    // Rollback of a newly created file removes the created file cleanly.
    let new_file_edit = stage_file_edit(
        &policy,
        &ctx,
        "brand_new.txt",
        "hello\n".into(),
        "New file".into(),
    )
    .unwrap();
    apply_staged_edit_to_disk(&policy, &new_file_edit).unwrap();
    assert!(dir.path().join("brand_new.txt").exists());
    rollback_staged_edit_on_disk(&policy, &new_file_edit).unwrap();
    assert!(!dir.path().join("brand_new.txt").exists());
}
