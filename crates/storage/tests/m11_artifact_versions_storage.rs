//! M11 SQLite v10 `project_file_versions` persistence, migration, and restart recovery tests.

use kestrel_core::activity::AgentTaskId;
use kestrel_core::domain::{
    ConversationId, ConversationRecord, ProjectId, ProjectRecord, SamplingParams,
};
use kestrel_core::ports::storage::{
    ArtifactVersionRepository, ConversationRepository, ProjectRepository,
};
use kestrel_core::resources::{
    ArtifactAcceptanceStatus, ArtifactCategory, ArtifactLifecycleStage, ArtifactValidationStatus,
    ArtifactVersionId, ArtifactVersionRecord, ResourceId,
};
use kestrel_storage::SqliteStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use serde_json::json;

#[tokio::test]
async fn sqlite_v10_persists_artifact_versions_across_restarts_and_filters_by_project_resource_session()
 {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 10) };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("kestrel_m11.db");

    let proj_id = ProjectId::new("proj-m11-1");
    let sess_id = ConversationId::new("conv-m11-1");
    let res_id = ResourceId::new("res-report-1");
    let v1_id = ArtifactVersionId::new("ver-1");
    let v2_id = ArtifactVersionId::new("ver-2");

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();
        store
            .upsert_project(ProjectRecord {
                id: proj_id.clone(),
                name: "Q1 Analysis".to_owned(),
                goal: "Produce quarterly report".to_owned(),
                instructions: String::new(),
                root_dir: Some(dir.path().display().to_string()),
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
                id: sess_id.clone(),
                title: "Report chat".to_owned(),
                provider_id: None,
                model_id: None,
                assistant_id: None,
                project_id: Some(proj_id.clone()),
                active_leaf_message_id: None,
                system_prompt: String::new(),
                params: SamplingParams::default(),
                archived: false,
                created_at: 101,
                updated_at: 101,
            })
            .await
            .unwrap();

        store
            .upsert_artifact_version(ArtifactVersionRecord {
                version_id: v1_id.clone(),
                resource_id: res_id.clone(),
                project_id: proj_id.clone(),
                session_id: Some(sess_id.clone()),
                original_filename: "q1_report.pdf".to_owned(),
                stored_path: "reports/q1_report_v1.pdf".to_owned(),
                mime_type: Some("application/pdf".to_owned()),
                category: ArtifactCategory::Report,
                version_number: 1,
                originating_task_id: Some(AgentTaskId::new("task-1")),
                parent_version_id: None,
                change_description: "Initial draft".to_owned(),
                validation_status: ArtifactValidationStatus::Passed,
                acceptance_status: ArtifactAcceptanceStatus::Pending,
                lifecycle_stage: ArtifactLifecycleStage::Validated,
                content_sha256: "aaaa".to_owned(),
                provenance: json!({ "template_id": "executive-report" }),
                created_at: 200,
            })
            .await
            .unwrap();

        store
            .upsert_artifact_version(ArtifactVersionRecord {
                version_id: v2_id.clone(),
                resource_id: res_id.clone(),
                project_id: proj_id.clone(),
                session_id: Some(sess_id.clone()),
                original_filename: "q1_report.pdf".to_owned(),
                stored_path: "reports/q1_report_v2.pdf".to_owned(),
                mime_type: Some("application/pdf".to_owned()),
                category: ArtifactCategory::Report,
                version_number: 2,
                originating_task_id: Some(AgentTaskId::new("task-2")),
                parent_version_id: Some(v1_id.clone()),
                change_description: "Added regional table".to_owned(),
                validation_status: ArtifactValidationStatus::Passed,
                acceptance_status: ArtifactAcceptanceStatus::Pending,
                lifecycle_stage: ArtifactLifecycleStage::Validated,
                content_sha256: "bbbb".to_owned(),
                provenance: json!({ "template_id": "executive-report", "edited": true }),
                created_at: 210,
            })
            .await
            .unwrap();

        let updated = store
            .update_artifact_version_status(
                &v2_id,
                None,
                Some(ArtifactAcceptanceStatus::Accepted),
                Some(ArtifactLifecycleStage::Accepted),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.acceptance_status,
            ArtifactAcceptanceStatus::Accepted
        );
        assert_eq!(updated.lifecycle_stage, ArtifactLifecycleStage::Accepted);

        store.shutdown().await.unwrap();
    }

    // Reopen database after simulated restart and verify full persistence & lineage.
    let reopened = SqliteStore::open(db_path).unwrap();
    let proj_versions = reopened
        .list_project_artifact_versions(&proj_id)
        .await
        .unwrap();
    assert_eq!(proj_versions.len(), 2);
    assert_eq!(proj_versions[0].version_id, v2_id);
    assert_eq!(proj_versions[0].parent_version_id.as_ref(), Some(&v1_id));
    assert_eq!(
        proj_versions[0].acceptance_status,
        ArtifactAcceptanceStatus::Accepted
    );

    let res_versions = reopened
        .list_resource_artifact_versions(&res_id)
        .await
        .unwrap();
    assert_eq!(res_versions.len(), 2);
    assert_eq!(res_versions[0].version_number, 2);
    assert_eq!(res_versions[1].version_number, 1);

    let sess_versions = reopened
        .list_session_artifact_versions(&sess_id)
        .await
        .unwrap();
    assert_eq!(sess_versions.len(), 2);

    reopened.shutdown().await.unwrap();
}
