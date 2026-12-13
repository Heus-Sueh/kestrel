//! M9 Small-Model Optimization Storage Integration Tests:
//! - Optional `kestrel-skill.yaml` manifest discovery preserving plain `SKILL.md` compatibility
//! - SQLite `v9` persistence & restart recovery for Structured Working Memory, Skill Execution
//!   Stats, Verified Execution Patterns, and TTL-gated Failure Patterns

use std::fs;

use kestrel_core::domain::{
    ConversationId, ConversationRecord, ProjectId, ProjectRecord, SamplingParams,
};
use kestrel_core::ports::storage::{
    ConversationRepository, ProjectRepository, SkillStore, WorkingMemoryRepository,
};
use kestrel_core::small_model::{
    ExecutionPatternRecord, ExecutionPhase, FailureCategory, FailurePatternRecord,
    StructuredWorkingMemory, TaskComplexity, TaskType,
};
use kestrel_storage::LocalSkillStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use kestrel_storage::sqlite::SqliteStore;
use tempfile::tempdir;

#[tokio::test]
async fn optional_kestrel_skill_yaml_discovers_cleanly_alongside_plain_skill_md() {
    let dir = tempdir().unwrap();
    let skills_root = dir.path().join("skills");

    // 1. Plain open-standard SKILL.md (no kestrel-skill.yaml) must still work identically.
    let plain_dir = skills_root.join("plain-skill");
    fs::create_dir_all(&plain_dir).unwrap();
    fs::write(
        plain_dir.join("SKILL.md"),
        "---\nname: Plain Skill\ndescription: Standard skill\n---\nKeep responses direct.\n",
    )
    .unwrap();

    // 2. Skill with optional Kestrel manifest extension `kestrel-skill.yaml`.
    let meta_dir = skills_root.join("debugging-workflow");
    fs::create_dir_all(&meta_dir).unwrap();
    fs::write(
        meta_dir.join("SKILL.md"),
        "---\nname: Debugging Workflow\ndescription: Systematic debugging\n---\nReproduce before fixing.\n",
    )
    .unwrap();
    fs::write(
        meta_dir.join("kestrel-skill.yaml"),
        r#"
id: debugging-workflow
version: 1.2.0
category: coding
task_types:
  - debugging
  - bug_fix
capabilities:
  - codebase_search
  - test_execution
complexity:
  min: medium
context:
  loading: progressive
  estimated_tokens: 650
dependencies:
  - plain-skill
"#,
    )
    .unwrap();

    let store = LocalSkillStore::new(skills_root);
    let skills = store.discover_skills(None).await.unwrap();
    assert_eq!(skills.len(), 2);

    let manifests = store.discover_skill_manifests(&skills).await.unwrap();
    assert_eq!(manifests.len(), 1);
    let m = manifests.get("debugging-workflow").unwrap();
    assert_eq!(m.version, "1.2.0");
    assert_eq!(m.min_complexity, TaskComplexity::Medium);
    assert_eq!(m.estimated_tokens, Some(650));
    assert_eq!(m.dependencies, vec!["plain-skill"]);
}

#[tokio::test]
async fn sqlite_v9_persists_working_memory_skill_stats_and_patterns_across_restart() {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 9) };

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("m9_small_model_v9.db");
    let conv_id = ConversationId::new("conv-wm-1");
    let proj_id = ProjectId::new("proj-wm-1");

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();
        store
            .upsert_project(ProjectRecord {
                id: proj_id.clone(),
                name: "WM Project".into(),
                goal: String::new(),
                instructions: String::new(),
                root_dir: None,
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
                title: "Debug auth".into(),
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

        let mut wm = StructuredWorkingMemory::new(
            conv_id.clone(),
            Some(proj_id.clone()),
            None,
            "Fix authentication regression",
        );
        wm.transition_phase(ExecutionPhase::Execute).unwrap();
        wm.mark_step_completed("reproduce");
        wm.record_verified_fact("test fails at auth.rs:42", "cargo-test-1");
        store.upsert_working_memory(wm).await.unwrap();

        for i in 0..5 {
            store
                .record_skill_outcome("debugging-workflow", i != 0, 500)
                .await
                .unwrap();
        }

        store
            .upsert_execution_pattern(ExecutionPatternRecord {
                id: "pat-1".into(),
                project_id: Some(proj_id.clone()),
                task_type: TaskType::Debugging,
                trigger_summary: "Rust E0308 type mismatch".into(),
                recommended_steps: vec!["cargo check".into(), "inspect line".into()],
                skill_slugs: vec!["debugging-workflow".into()],
                model_id: "gemma-4-e4b".into(),
                verified: true,
                evidence_ref: "test-run-1".into(),
                created_at: 100,
            })
            .await
            .unwrap();

        store
            .upsert_failure_pattern(FailurePatternRecord {
                id: "fail-1".into(),
                project_id: Some(proj_id.clone()),
                category: FailureCategory::TypeError,
                signature: "cargo:E0308:src/main.rs:42".into(),
                recovery_strategy: "Convert &str to String via .to_owned()".into(),
                verified: true,
                evidence_ref: "test-run-2".into(),
                occurrences: 2,
                expires_at: 9_999_999_999,
                updated_at: 100,
            })
            .await
            .unwrap();
        store
            .upsert_failure_pattern(FailurePatternRecord {
                id: "fail-expired".into(),
                project_id: Some(proj_id.clone()),
                category: FailureCategory::SyntaxError,
                signature: "expired".into(),
                recovery_strategy: "stale".into(),
                verified: false,
                evidence_ref: "old".into(),
                occurrences: 1,
                expires_at: 50,
                updated_at: 10,
            })
            .await
            .unwrap();

        store.shutdown().await.unwrap();
    }

    // Reopen and verify all persisted records survived cleanly and expired patterns are filtered.
    let reopened = SqliteStore::open(db_path).unwrap();
    let wm = reopened
        .get_working_memory(&conv_id)
        .await
        .unwrap()
        .expect("working memory persisted");
    assert_eq!(wm.current_phase, ExecutionPhase::Execute);
    assert_eq!(wm.completed_steps, vec!["reproduce"]);
    assert_eq!(wm.verified_facts.len(), 1);

    let stats = reopened.list_skill_stats().await.unwrap();
    let dbg_stats = stats.get("debugging-workflow").unwrap();
    assert_eq!(dbg_stats.samples, 5);
    assert!((dbg_stats.success_rate - 0.8).abs() < 1e-5);
    assert_eq!(dbg_stats.avg_token_overhead, 500);

    let pats = reopened
        .list_execution_patterns(Some(&proj_id), 10)
        .await
        .unwrap();
    assert_eq!(pats.len(), 1);
    assert!(pats[0].verified);

    let fails = reopened
        .list_failure_patterns(Some(&proj_id), 1_000, 10)
        .await
        .unwrap();
    assert_eq!(fails.len(), 1);
    assert_eq!(fails[0].id, "fail-1");

    reopened.shutdown().await.unwrap();
}
