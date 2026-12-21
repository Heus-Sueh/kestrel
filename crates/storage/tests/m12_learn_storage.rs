use std::path::PathBuf;

use kestrel_core::learn::{
    MasteryState, ReviewQuality, SourceRef, SourceScope, generate_study_pack, schedule_next_review,
};
use kestrel_core::plan_mode::PlanId;
use kestrel_core::ports::storage::LearnRepository;
use kestrel_storage::SqliteStore;
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use tempfile::tempdir;

#[tokio::test]
async fn m12_sqlite_v12_persists_source_scope_progress_and_flashcards_across_reopen() {
    const { assert!(CURRENT_DB_SCHEMA_VERSION >= 12) };
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("learn_v12.db");

    let plan_id = PlanId::new("learn-persist-1");
    let scope = SourceScope::new(
        plan_id.clone(),
        true,
        vec![SourceRef {
            id: "src-01".into(),
            path: PathBuf::from("notes/algebra.pdf"),
            content_hash: "cafe1234".into(),
            label: "algebra.pdf".into(),
        }],
    );
    let mut pack = generate_study_pack("Linear Algebra", &scope, 10_000);
    pack.node_meta[0].attempts = 2;
    pack.node_meta[0].hints_used = 1;
    pack.node_meta[0].mastery_state = MasteryState::Mastered;
    pack.node_meta[0].last_verified_at = Some(10_050);
    schedule_next_review(&mut pack.flashcards[0], ReviewQuality::Good, 10_000);

    {
        let store = SqliteStore::open(db_path.clone()).unwrap();
        store.save_source_scope(scope.clone()).await.unwrap();
        store
            .upsert_learn_progress(pack.node_meta.clone())
            .await
            .unwrap();
        store
            .upsert_learn_flashcards(pack.flashcards.clone())
            .await
            .unwrap();
    }

    // Reopen fresh SQLite connection and verify exact persistence.
    let reopened = SqliteStore::open(db_path).unwrap();
    let loaded_scope = reopened.get_source_scope(&plan_id).await.unwrap().unwrap();
    assert_eq!(loaded_scope, scope);

    let all_scopes = reopened.list_source_scopes().await.unwrap();
    assert_eq!(all_scopes, vec![scope]);

    let loaded_progress = reopened.list_learn_progress(&plan_id).await.unwrap();
    assert_eq!(loaded_progress.len(), pack.node_meta.len());
    let first = loaded_progress
        .iter()
        .find(|m| m.task_id == "learn-1")
        .unwrap();
    assert_eq!(first.attempts, 2);
    assert_eq!(first.hints_used, 1);
    assert_eq!(first.mastery_state, MasteryState::Mastered);

    let loaded_cards = reopened.list_learn_flashcards(&plan_id).await.unwrap();
    assert_eq!(loaded_cards.len(), 5);
    assert!(loaded_cards.iter().any(|c| c.repetitions == 1));

    // Deletion atomically clears source scope, progress, and flashcards.
    reopened.delete_source_scope(&plan_id).await.unwrap();
    assert!(reopened.get_source_scope(&plan_id).await.unwrap().is_none());
    assert!(reopened.list_source_scopes().await.unwrap().is_empty());
    assert!(
        reopened
            .list_learn_progress(&plan_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        reopened
            .list_learn_flashcards(&plan_id)
            .await
            .unwrap()
            .is_empty()
    );
}
