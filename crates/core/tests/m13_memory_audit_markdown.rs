use std::collections::{HashMap, HashSet};
use std::fs;

use kestrel_core::domain::ProjectId;
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MemoryCategory, MemoryDurability, MemoryId,
    MemoryKind, MemoryOrigin, MemoryRecord, normalize_content_sha256,
};
use kestrel_core::memory_audit_markdown::{
    AuditFindingKind, DEFAULT_STALE_MEMORY_SECS, audit_memories, detect_contradiction,
    is_equivalent_paraphrase, plan_enhanced_consolidation, plan_markdown_import,
    render_markdown_projection, write_markdown_projection,
};
use kestrel_core::state_store::EvidenceRef;

fn make_mem(
    id: &str,
    kind: MemoryKind,
    project_id: Option<ProjectId>,
    category: MemoryCategory,
    origin: MemoryOrigin,
    title: &str,
    content: &str,
) -> MemoryRecord {
    MemoryRecord {
        id: MemoryId::new(id),
        kind,
        project_id,
        category,
        origin,
        durability: MemoryDurability::Permanent,
        confidence: if origin == MemoryOrigin::Explicit {
            1.0
        } else {
            0.75
        },
        revision: 1,
        source_observation_ids: Vec::new(),
        title: title.into(),
        content: content.into(),
        content_sha256: normalize_content_sha256(content),
        source_ref: "conv:test".into(),
        evidence_ref: Some(EvidenceRef::UserConfirmed),
        pinned: false,
        conflict_group_id: None,
        expires_at: None,
        access_count: 1,
        last_used_at: Some(1_000),
        created_at: 900,
        updated_at: 1_000,
    }
}

#[test]
fn paraphrase_dedup_merges_equivalents_but_preserves_related_distinct_and_explicit_authority() {
    let explicit_pt = make_mem(
        "m-exp",
        MemoryKind::Global,
        None,
        MemoryCategory::Instruction,
        MemoryOrigin::Explicit,
        "Response language",
        "Sempre responda em português.",
    );
    let mut inferred_paraphrase = make_mem(
        "m-inf",
        MemoryKind::Global,
        None,
        MemoryCategory::Instruction,
        MemoryOrigin::Inferred,
        "Language preference",
        "Responda em português brasileiro.",
    );
    inferred_paraphrase.source_observation_ids = vec!["obs-42".into()];

    assert!(is_equivalent_paraphrase(
        &explicit_pt,
        &inferred_paraphrase,
        None
    ));

    // Related-but-distinct facts MUST NOT merge (GPU vs CPU; Rust vs Python).
    let gpu = make_mem(
        "m-gpu",
        MemoryKind::Global,
        None,
        MemoryCategory::TechnicalContext,
        MemoryOrigin::Explicit,
        "GPU",
        "Uso uma placa AMD RX 7600 com 8 GB VRAM.",
    );
    let cpu = make_mem(
        "m-cpu",
        MemoryKind::Global,
        None,
        MemoryCategory::TechnicalContext,
        MemoryOrigin::Explicit,
        "CPU",
        "Uso um processador Intel i7-8700K com 16 GB RAM.",
    );
    assert!(!is_equivalent_paraphrase(&gpu, &cpu, Some(0.95)));

    let rust_pref = make_mem(
        "m-rust",
        MemoryKind::Global,
        None,
        MemoryCategory::Preference,
        MemoryOrigin::Explicit,
        "Rust",
        "Prefiro Rust para aplicações nativas.",
    );
    let python_study = make_mem(
        "m-py",
        MemoryKind::Global,
        None,
        MemoryCategory::Preference,
        MemoryOrigin::Explicit,
        "Python",
        "Também estou estudando Python para scripts.",
    );
    assert!(!is_equivalent_paraphrase(&rust_pref, &python_study, None));

    // Consolidation merges inferred paraphrase into Explicit keeper, increments revision,
    // merges observation provenance, and keeps GPU/CPU/Rust/Python intact.
    let plan = plan_enhanced_consolidation(
        &[
            inferred_paraphrase.clone(),
            explicit_pt.clone(),
            gpu,
            cpu,
            rust_pref,
            python_study,
        ],
        &HashSet::new(),
        &HashMap::new(),
        2_000,
    );
    assert_eq!(plan.duplicate_deletes.len(), 1);
    assert_eq!(plan.duplicate_deletes[0].0, inferred_paraphrase.id);
    assert_eq!(plan.keeper_updates.len(), 1);
    let keeper = &plan.keeper_updates[0];
    assert_eq!(keeper.id, explicit_pt.id);
    assert_eq!(keeper.origin, MemoryOrigin::Explicit);
    assert_eq!(keeper.revision, 2);
    assert!(keeper.source_observation_ids.contains(&"obs-42".to_owned()));
}

#[test]
fn audit_flags_duplicates_contradictions_low_evidence_generic_obsolete_and_stale_without_deleting()
{
    let mut expired = make_mem(
        "m-exp",
        MemoryKind::Global,
        None,
        MemoryCategory::Preference,
        MemoryOrigin::Explicit,
        "Old note",
        "Temporary benchmark flag for Vulkan",
    );
    expired.expires_at = Some(500);

    let mut low_ev = make_mem(
        "m-low",
        MemoryKind::Global,
        None,
        MemoryCategory::Preference,
        MemoryOrigin::Inferred,
        "Uncertain guess",
        "Maybe prefers dark UI layouts",
    );
    low_ev.confidence = 0.40;
    low_ev.evidence_ref = None;

    let generic = make_mem(
        "m-gen",
        MemoryKind::Global,
        None,
        MemoryCategory::Instruction,
        MemoryOrigin::Inferred,
        "Generic",
        "Be helpful",
    );

    let mut stale = make_mem(
        "m-stale",
        MemoryKind::Global,
        None,
        MemoryCategory::TechnicalContext,
        MemoryOrigin::Explicit,
        "Ancient fact",
        "Used Fedora 38 kernel workarounds for Vulkan",
    );
    stale.access_count = 0;
    stale.last_used_at = None;
    stale.updated_at = 100;

    let lang_en = make_mem(
        "m-en",
        MemoryKind::Global,
        None,
        MemoryCategory::Instruction,
        MemoryOrigin::Explicit,
        "English replies",
        "Always reply in English.",
    );
    let lang_no_en = make_mem(
        "m-no-en",
        MemoryKind::Global,
        None,
        MemoryCategory::Instruction,
        MemoryOrigin::Explicit,
        "No English",
        "Não responda em inglês.",
    );
    assert!(detect_contradiction(&lang_en, &lang_no_en).is_some());

    let now = 100 + DEFAULT_STALE_MEMORY_SECS + 10;
    let records = vec![expired, low_ev, generic, stale, lang_en, lang_no_en];
    let report = audit_memories(
        &records,
        &HashSet::new(),
        &HashMap::new(),
        now,
        DEFAULT_STALE_MEMORY_SECS,
    );

    assert_eq!(report.audited_count, records.len());
    assert!(report.obsolete_count >= 1);
    assert!(report.low_evidence_count >= 1);
    assert!(report.too_generic_count >= 1);
    assert!(report.stale_count >= 1);
    assert!(report.contradiction_count >= 1);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == AuditFindingKind::Contradiction)
    );
}

#[test]
fn markdown_export_edit_and_explicit_import_detects_updates_new_entries_and_revision_conflicts() {
    let dir_path = std::env::temp_dir().join(format!(
        "kestrel-md-test-{}",
        kestrel_core::domain::new_ulid()
    ));
    fs::create_dir_all(&dir_path).unwrap();
    let pid = ProjectId::new("proj-kestrel");
    let mut slugs = HashMap::new();
    slugs.insert(pid.clone(), "kestrel".to_owned());

    let global_hw = make_mem(
        "m-hw",
        MemoryKind::Global,
        None,
        MemoryCategory::TechnicalContext,
        MemoryOrigin::Explicit,
        "GPU hardware",
        "AMD RX 7600 8 GB VRAM",
    );
    let proj_arch = make_mem(
        "m-arch",
        MemoryKind::Project,
        Some(pid.clone()),
        MemoryCategory::TechnicalContext,
        MemoryOrigin::Explicit,
        "Storage engine",
        "SQLite WAL + FTS5 canonical memory store",
    );
    let dec = DecisionRecord {
        id: DecisionId::new("d-1"),
        project_id: pid.clone(),
        title: "TLS library".into(),
        summary: "Use rustls exclusively".into(),
        rationale: "No OpenSSL dependency".into(),
        status: DecisionStatus::Active,
        superseded_by: None,
        source_ref: "user:manual".into(),
        evidence_ref: Some(EvidenceRef::UserConfirmed),
        created_at: 100,
        updated_at: 100,
    };

    let files = render_markdown_projection(&[global_hw.clone(), proj_arch.clone()], &[dec], &slugs);
    let export_report = write_markdown_projection(&dir_path, &files, 2, 1).unwrap();
    assert!(export_report.files_written.len() >= 3);
    let tech_md = dir_path.join("memory/profile/technical-environment.md");
    assert!(tech_md.exists());
    assert!(
        dir_path
            .join("memory/projects/kestrel/decisions.md")
            .exists()
    );

    // 1. Unmodified import -> 2 unchanged, 0 conflicts.
    let plan0 = plan_markdown_import(
        &dir_path,
        &[global_hw.clone(), proj_arch.clone()],
        false,
        2_000,
    )
    .unwrap();
    assert_eq!(plan0.unchanged_ids.len(), 2);
    assert!(plan0.to_update.is_empty());
    assert!(plan0.conflicts.is_empty());

    // 2. Human edits the Markdown file AND adds a brand-new section.
    let edited = fs::read_to_string(&tech_md).unwrap().replace(
        "AMD RX 7600 8 GB VRAM",
        "AMD RX 7600 8 GB VRAM + Intel i7-8700K",
    ) + "\n## Linux desktop\nRuns Arch Linux on Wayland.\n";
    fs::write(&tech_md, &edited).unwrap();

    let plan1 = plan_markdown_import(
        &dir_path,
        &[global_hw.clone(), proj_arch.clone()],
        false,
        2_100,
    )
    .unwrap();
    assert_eq!(plan1.to_update.len(), 1);
    assert_eq!(plan1.to_update[0].id, global_hw.id);
    assert_eq!(plan1.to_update[0].revision, 2);
    assert_eq!(plan1.to_create.len(), 1);
    assert_eq!(plan1.to_create[0].title, "Linux desktop");
    assert!(plan1.conflicts.is_empty());

    // 3. Concurrent SQLite edit bumps canonical revision to 3 -> explicit conflict detected!
    let mut sqlite_moved = global_hw.clone();
    sqlite_moved.revision = 3;
    sqlite_moved.content = "AMD RX 7600 (gfx1102) updated in app".into();
    sqlite_moved.content_sha256 = normalize_content_sha256(&sqlite_moved.content);

    let plan_conflict = plan_markdown_import(
        &dir_path,
        &[sqlite_moved.clone(), proj_arch.clone()],
        false,
        2_200,
    )
    .unwrap();
    assert_eq!(plan_conflict.conflicts.len(), 1);
    assert_eq!(plan_conflict.conflicts[0].memory_id, global_hw.id);
    assert_eq!(plan_conflict.conflicts[0].expected_revision, 1);
    assert_eq!(plan_conflict.conflicts[0].current_revision, 3);
    assert!(plan_conflict.to_update.is_empty());

    // 4. Explicit overwrite_conflicts=true allows applying the human edit safely (revision -> 4).
    let plan_force =
        plan_markdown_import(&dir_path, &[sqlite_moved, proj_arch], true, 2_300).unwrap();
    assert!(plan_force.conflicts.is_empty());
    assert_eq!(plan_force.to_update.len(), 1);
    assert_eq!(plan_force.to_update[0].revision, 4);
}
