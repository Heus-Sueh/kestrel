//! M9 Storage integration tests:
//! - SQLite `v3 -> v4` migration (`skill_states`, `prompt_templates`)
//! - `LocalSkillStore` discovering global + project (`.kestrel/skills/` and `.agents/skills/`) packages
//! - External skill installation with `references/`, `scripts/`, `assets/`
//! - Anti-path-traversal enforcement on `read_skill_reference`

use std::fs;

use kestrel_core::domain::{
    ProjectId, PromptTemplateId, PromptTemplateRecord, SkillScope, SkillWriteRequest,
};
use kestrel_core::ports::storage::{SkillAndTemplateRepository, SkillStore};
use kestrel_storage::migrations::CURRENT_DB_SCHEMA_VERSION;
use kestrel_storage::{LocalSkillStore, SqliteStore};
use rusqlite::Connection;

#[tokio::test]
async fn sqlite_v4_persists_skill_states_and_prompt_templates() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("m9.db");
    let store = SqliteStore::open(db_path.clone()).unwrap();

    // Verify schema version bumped to 4.
    let conn = Connection::open(&db_path).unwrap();
    let max_ver: u32 = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(max_ver, CURRENT_DB_SCHEMA_VERSION);
    assert!(max_ver >= 4);
    drop(conn);

    // Skill enabled override round-trip.
    let sid = kestrel_core::domain::SkillId::new("global:rust-audit");
    store.set_skill_enabled(&sid, false).await.unwrap();
    let overrides = store.list_skill_enabled_overrides().await.unwrap();
    assert_eq!(overrides.get(&sid), Some(&false));
    store.set_skill_enabled(&sid, true).await.unwrap();
    assert_eq!(
        store
            .list_skill_enabled_overrides()
            .await
            .unwrap()
            .get(&sid),
        Some(&true)
    );

    // Prompt template CRUD round-trip.
    let tpl = PromptTemplateRecord {
        id: PromptTemplateId::new("tpl-1"),
        name: "SQL Reviewer".into(),
        description: "Audit queries".into(),
        category: "Data".into(),
        body: "Audit {{query}} against {{dialect|SQLite}}.".into(),
        variables: vec!["query".into(), "dialect".into()],
        skill_slug: Some("sql-expert".into()),
        assistant_id: None,
        created_at: 100,
        updated_at: 100,
    };
    store.upsert_prompt_template(tpl.clone()).await.unwrap();
    let listed = store.list_prompt_templates().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0], tpl);

    store.delete_prompt_template(&tpl.id).await.unwrap();
    assert!(store.list_prompt_templates().await.unwrap().is_empty());

    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn local_skill_store_discovers_global_and_project_packages_installs_and_blocks_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let global_skills = dir.path().join("global-skills");
    let project_root = dir.path().join("my-project");
    let external_pkg = dir.path().join("third-party-sql-helper");

    // Create a third-party external Agent Skill package with auxiliary references & scripts.
    fs::create_dir_all(external_pkg.join("references")).unwrap();
    fs::create_dir_all(external_pkg.join("scripts")).unwrap();
    fs::write(
        external_pkg.join("SKILL.md"),
        "---\nname: Third-Party SQL Helper\ndescription: Helps write safe SQLite queries\ntags: [sql, sqlite]\n---\nAlways use parameterized SQL queries.\n",
    )
    .unwrap();
    fs::write(
        external_pkg.join("references/rules.md"),
        "Never interpolate untrusted strings into SQL.",
    )
    .unwrap();
    fs::write(
        external_pkg.join("scripts/check.sh"),
        "#!/bin/sh\necho ok\n",
    )
    .unwrap();

    // Also place a project-scoped third-party skill in `<project_root>/.agents/skills/code-style/`.
    let agents_skill = project_root.join(".agents/skills/code-style");
    fs::create_dir_all(agents_skill.join("references")).unwrap();
    fs::write(
        agents_skill.join("SKILL.md"),
        "---\nname: Repo Code Style\ndescription: Local repo style\n---\nUse 4-space indentation.\n",
    )
    .unwrap();
    fs::write(
        agents_skill.join("references/style.md"),
        "Line length <= 100.",
    )
    .unwrap();

    let store = LocalSkillStore::new(global_skills.clone());

    // 1. Install external package into Global scope without manual conversion.
    let installed = store
        .install_skill_from_dir(&external_pkg, SkillScope::Global, None)
        .await
        .unwrap();
    assert_eq!(installed.slug, "third-party-sql-helper");
    assert_eq!(installed.name, "Third-Party SQL Helper");
    assert_eq!(installed.references.len(), 2);

    // 2. Create a skill directly inside Kestrel in project scope (`.kestrel/skills/`).
    let pid = ProjectId::new("proj-m9");
    let saved = store
        .save_skill(
            SkillWriteRequest {
                slug: "release-notes".into(),
                name: "Release Notes".into(),
                description: "Draft release changelog".into(),
                scope: SkillScope::Project(pid.clone()),
                tags: vec!["release".into()],
                body: "Group changes into Features and Fixes.".into(),
            },
            Some(&project_root),
        )
        .await
        .unwrap();
    assert_eq!(saved.scope, SkillScope::Project(pid.clone()));
    assert!(
        project_root
            .join(".kestrel/skills/release-notes/SKILL.md")
            .is_file()
    );

    // 3. Discover global + active project (`.agents/skills/` + `.kestrel/skills/`).
    let discovered = store
        .discover_skills(Some((&pid, project_root.as_path())))
        .await
        .unwrap();
    let slugs: Vec<&str> = discovered.iter().map(|s| s.slug.as_str()).collect();
    assert!(slugs.contains(&"third-party-sql-helper"));
    assert!(slugs.contains(&"code-style"));
    assert!(slugs.contains(&"release-notes"));

    // 4. Read auxiliary reference file safely and reject `..` traversal.
    let ref_text = store
        .read_skill_reference(
            std::path::Path::new(&installed.source_dir),
            "references/rules.md",
            4096,
        )
        .await
        .unwrap();
    assert!(ref_text.contains("Never interpolate"));

    let traversal_err = store
        .read_skill_reference(
            std::path::Path::new(&installed.source_dir),
            "../outside.txt",
            4096,
        )
        .await
        .unwrap_err();
    assert!(traversal_err.to_string().contains("rejected"));

    // 5. Delete global installed skill cleanly.
    store
        .delete_skill(SkillScope::Global, "third-party-sql-helper", None)
        .await
        .unwrap();
    let after_delete = store.discover_skills(None).await.unwrap();
    assert!(after_delete.is_empty());
}

#[tokio::test]
async fn home_agent_skills_are_discovered_without_being_copied() {
    let temp = tempfile::tempdir().unwrap();
    let home_skill = temp.path().join("home/.agents/skills/home-audit/SKILL.md");
    fs::create_dir_all(home_skill.parent().unwrap()).unwrap();
    fs::write(
        &home_skill,
        "---\nname: Home Audit\ndescription: Personal audit skill\n---\nCheck the work carefully.\n",
    )
    .unwrap();

    let store = LocalSkillStore::new(temp.path().join("kestrel-skills"))
        .with_user_agents_skills_dir(temp.path().join("home/.agents/skills"));
    let skills = store.discover_skills(None).await.unwrap();
    let personal = skills.iter().find(|skill| skill.slug == "home-audit");

    assert!(
        personal.is_some(),
        "~/.agents/skills must be discovered globally"
    );
    assert_eq!(
        personal.unwrap().source_dir,
        home_skill.parent().unwrap().display().to_string(),
        "discovery must read the user-owned skill in place"
    );
    assert!(
        home_skill.is_file(),
        "discovery must not move the source skill"
    );
    fs::remove_dir_all(home_skill.ancestors().nth(2).unwrap()).unwrap();
}
