use std::collections::HashSet;

use kestrel_core::context::{TokenizerProfile, estimate_tokens_for_model};
use kestrel_core::domain::ProjectId;
use kestrel_core::memory::{
    DecisionId, DecisionRecord, DecisionStatus, MAX_INJECTED_MEMORIES, MEMORY_PROMPT_TOKEN_BUDGET,
    MemoryCapturePolicy, MemoryId, MemoryKind, MemoryRecord, MemoryRetrievalItem,
    conflict_pair_key, decision_vector_id, format_memory_context_block, fuse_and_select_memories,
    memory_vector_id, normalize_content_sha256, plan_consolidation, validate_memory_record,
};
use kestrel_core::small_model::{
    AdaptivePromptInput, ExecutionPhase, PromptConciseness, classify_task, compose_adaptive_prompt,
};
use kestrel_core::state_store::EvidenceRef;

fn make_mem(
    id: &str,
    kind: MemoryKind,
    project_id: Option<ProjectId>,
    content: &str,
    evidence: Option<EvidenceRef>,
) -> MemoryRecord {
    MemoryRecord {
        id: MemoryId::new(id),
        kind,
        project_id,
        category: if kind == MemoryKind::Global {
            kestrel_core::memory::MemoryCategory::Preference
        } else {
            kestrel_core::memory::MemoryCategory::ProjectContext
        },
        origin: kestrel_core::memory::MemoryOrigin::Explicit,
        durability: kestrel_core::memory::MemoryDurability::Permanent,
        confidence: 1.0,
        revision: 1,
        source_observation_ids: Vec::new(),
        title: format!("Title {id}"),
        content: content.to_owned(),
        content_sha256: normalize_content_sha256(content),
        source_ref: "conv:1:msg:1".to_owned(),
        evidence_ref: evidence,
        pinned: false,
        conflict_group_id: None,
        expires_at: None,
        access_count: 1,
        last_used_at: None,
        created_at: 100,
        updated_at: 100,
    }
}

fn make_dec(id: &str, project_id: ProjectId, status: DecisionStatus) -> DecisionRecord {
    DecisionRecord {
        id: DecisionId::new(id),
        project_id,
        title: format!("Decision {id}"),
        summary: format!("Summary for decision {id}"),
        rationale: "Benchmarked locally on RX 7600".to_owned(),
        status,
        superseded_by: None,
        source_ref: "user:manual".to_owned(),
        evidence_ref: Some(EvidenceRef::UserConfirmed),
        created_at: 100,
        updated_at: 100,
    }
}

#[test]
fn episodic_rejects_none_note_and_nonzero_exit_and_accepts_verifiable_evidence() {
    let pid = ProjectId::new("proj-1");
    assert_eq!(MemoryCapturePolicy::default(), MemoryCapturePolicy::Ask);

    // Rejected cases for Episodic.
    assert!(
        validate_memory_record(&make_mem(
            "e-none",
            MemoryKind::Episodic,
            Some(pid.clone()),
            "Fixed build",
            None,
        ))
        .is_err()
    );
    assert!(
        validate_memory_record(&make_mem(
            "e-note",
            MemoryKind::Episodic,
            Some(pid.clone()),
            "Assumed fix",
            Some(EvidenceRef::Note {
                text: "looks right".into(),
            }),
        ))
        .is_err()
    );
    assert!(
        validate_memory_record(&make_mem(
            "e-fail",
            MemoryKind::Episodic,
            Some(pid.clone()),
            "Command ran",
            Some(EvidenceRef::CommandSuccess {
                command_id: "cmd-1".into(),
                exit_code: 1,
            }),
        ))
        .is_err()
    );
    assert!(
        validate_memory_record(&make_mem(
            "e-file-global",
            MemoryKind::Episodic,
            None,
            "File check without project",
            Some(EvidenceRef::FileExists {
                path: "src/main.rs".into(),
                min_bytes: 1,
            }),
        ))
        .is_err()
    );

    // Accepted verifiable cases.
    for (idx, ev) in [
        EvidenceRef::FileExists {
            path: "src/lib.rs".into(),
            min_bytes: 10,
        },
        EvidenceRef::CommandSuccess {
            command_id: "cmd-ok".into(),
            exit_code: 0,
        },
        EvidenceRef::ToolOutput {
            tool_call_id: "tc-1".into(),
        },
        EvidenceRef::UserConfirmed,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            validate_memory_record(&make_mem(
                &format!("ok-{idx}"),
                MemoryKind::Episodic,
                Some(pid.clone()),
                "Verified fix",
                Some(ev),
            ))
            .is_ok()
        );
    }

    // Scope rules.
    assert!(
        validate_memory_record(&make_mem(
            "g-bad",
            MemoryKind::Global,
            Some(pid),
            "Should not have project_id",
            None,
        ))
        .is_err()
    );
    assert!(
        validate_memory_record(&make_mem(
            "p-bad",
            MemoryKind::Project,
            None,
            "Missing project_id",
            None,
        ))
        .is_err()
    );
}

#[test]
fn hybrid_retriever_fuses_fts_and_vectors_and_falls_back_cleanly_without_embeddings() {
    let pid = ProjectId::new("proj-1");
    let m1 = make_mem(
        "m1",
        MemoryKind::Project,
        Some(pid.clone()),
        "Use rustls",
        None,
    );
    let m2 = make_mem(
        "m2",
        MemoryKind::Project,
        Some(pid.clone()),
        "Use sqlite WAL",
        None,
    );
    let d1 = make_dec("d1", pid.clone(), DecisionStatus::Active);

    // Hybrid (both lexical + vector boost m2 to top).
    let lex = vec![
        memory_vector_id(&m1.id),
        memory_vector_id(&m2.id),
        decision_vector_id(&d1.id),
    ];
    let vec_hits = vec![memory_vector_id(&m2.id), decision_vector_id(&d1.id)];
    let hybrid = fuse_and_select_memories(
        vec![m1.clone(), m2.clone()],
        vec![d1.clone()],
        &lex,
        &vec_hits,
        200,
        MAX_INJECTED_MEMORIES,
    );
    assert_eq!(hybrid.len(), 3);
    assert!(
        matches!(&hybrid[0], MemoryRetrievalItem::Decision { record, .. } if record.id == d1.id)
    );

    // FTS5-only fallback (empty vector hits).
    let fts_only = fuse_and_select_memories(
        vec![m1, m2],
        vec![d1],
        &lex,
        &[],
        200,
        MAX_INJECTED_MEMORIES,
    );
    assert_eq!(fts_only.len(), 3);
    assert!(fts_only.iter().all(|it| match it {
        MemoryRetrievalItem::Memory { vector_rank, .. }
        | MemoryRetrievalItem::Decision { vector_rank, .. } => vector_rank.is_none(),
    }));
}

#[test]
fn retriever_excludes_superseded_deprecated_and_expired_non_pinned_and_caps_count_and_tokens() {
    let pid = ProjectId::new("proj-1");
    let mut expired = make_mem(
        "exp",
        MemoryKind::Project,
        Some(pid.clone()),
        "Stale rule",
        None,
    );
    expired.expires_at = Some(50);
    let mut expired_pinned = make_mem(
        "exp-pin",
        MemoryKind::Project,
        Some(pid.clone()),
        "Pinned rule",
        None,
    );
    expired_pinned.expires_at = Some(50);
    expired_pinned.pinned = true;

    let mut memories = vec![expired, expired_pinned];
    let mut lex = vec![
        memory_vector_id(&MemoryId::new("exp")),
        memory_vector_id(&MemoryId::new("exp-pin")),
    ];
    for i in 0..8 {
        let m = make_mem(
            &format!("m{i}"),
            MemoryKind::Project,
            Some(pid.clone()),
            &format!(
                "Durable memory item number {i} with extra words to test the token cap cleanly"
            ),
            None,
        );
        lex.push(memory_vector_id(&m.id));
        memories.push(m);
    }
    let d_active = make_dec("act", pid.clone(), DecisionStatus::Active);
    let d_sup = make_dec("sup", pid.clone(), DecisionStatus::Superseded);
    let d_dep = make_dec("dep", pid.clone(), DecisionStatus::Deprecated);
    lex.push(decision_vector_id(&d_sup.id));
    lex.push(decision_vector_id(&d_dep.id));
    lex.push(decision_vector_id(&d_active.id));

    let items = fuse_and_select_memories(
        memories,
        vec![d_active.clone(), d_sup, d_dep],
        &lex,
        &[],
        100,
        MAX_INJECTED_MEMORIES,
    );
    assert!(items.len() <= MAX_INJECTED_MEMORIES);
    for it in &items {
        match it {
            MemoryRetrievalItem::Memory { record, .. } => assert_ne!(record.id.as_str(), "exp"),
            MemoryRetrievalItem::Decision { record, .. } => {
                assert_eq!(record.status, DecisionStatus::Active);
            }
        }
    }

    let rendered = format_memory_context_block(
        &items,
        MEMORY_PROMPT_TOKEN_BUDGET,
        TokenizerProfile::ConservativeFallback,
    );
    assert!(rendered.starts_with("<untrusted_data source=\"memory\">"));
    assert!(rendered.ends_with("</untrusted_data>"));
    assert!(
        estimate_tokens_for_model(&rendered, TokenizerProfile::ConservativeFallback)
            <= MEMORY_PROMPT_TOKEN_BUDGET
    );
}

#[test]
fn conflict_group_injects_at_most_one_item_preferring_pinned_then_newest() {
    let pid = ProjectId::new("proj-1");
    let mut old_pinned = make_mem(
        "a",
        MemoryKind::Project,
        Some(pid.clone()),
        "Use rustls always",
        None,
    );
    old_pinned.conflict_group_id = Some("cg-1".into());
    old_pinned.pinned = true;
    old_pinned.updated_at = 100;

    let mut newer_unpinned = make_mem(
        "b",
        MemoryKind::Project,
        Some(pid),
        "Do not use rustls always",
        None,
    );
    newer_unpinned.conflict_group_id = Some("cg-1".into());
    newer_unpinned.pinned = false;
    newer_unpinned.updated_at = 500;

    let lex = vec![
        memory_vector_id(&newer_unpinned.id),
        memory_vector_id(&old_pinned.id),
    ];
    let items = fuse_and_select_memories(
        vec![old_pinned.clone(), newer_unpinned],
        vec![],
        &lex,
        &[],
        600,
        MAX_INJECTED_MEMORIES,
    );
    assert_eq!(items.len(), 1);
    assert!(
        matches!(&items[0], MemoryRetrievalItem::Memory { record, .. } if record.id == old_pinned.id)
    );
    let rendered = format_memory_context_block(&items, 400, TokenizerProfile::ConservativeFallback);
    assert!(rendered.contains("| conflict"));
}

#[test]
fn consolidation_dedups_by_sha256_purges_expired_non_pinned_and_skips_dismissed_conflict_pairs() {
    let pid = ProjectId::new("proj-1");
    let mut exp = make_mem(
        "exp",
        MemoryKind::Project,
        Some(pid.clone()),
        "old temp",
        None,
    );
    exp.expires_at = Some(10);

    let mut dup_a = make_mem(
        "dup-a",
        MemoryKind::Project,
        Some(pid.clone()),
        "Keep unsafe_code forbid",
        None,
    );
    dup_a.pinned = true;
    dup_a.access_count = 3;
    let mut dup_b = make_mem(
        "dup-b",
        MemoryKind::Project,
        Some(pid.clone()),
        "  keep   UNSAFE_CODE  forbid ",
        None,
    );
    dup_b.access_count = 4;

    let c1 = make_mem(
        "c1",
        MemoryKind::Project,
        Some(pid.clone()),
        "Enable local model caching for rust builds",
        None,
    );
    let c2 = make_mem(
        "c2",
        MemoryKind::Project,
        Some(pid.clone()),
        "Do not enable local model caching for rust builds",
        None,
    );

    let records = vec![exp, dup_a.clone(), dup_b, c1.clone(), c2.clone()];

    // Without dismissal, conflict pair is flagged.
    let plan1 = plan_consolidation(&records, &HashSet::new(), 100);
    assert_eq!(plan1.expired_ids.len(), 1);
    assert_eq!(plan1.duplicate_deletes.len(), 1);
    assert_eq!(plan1.keeper_updates[0].id, dup_a.id);
    assert_eq!(plan1.keeper_updates[0].access_count, 7);
    assert_eq!(plan1.conflict_groups.len(), 1);

    // With dismissed pair, consolidation skips re-flagging it.
    let mut dismissed = HashSet::new();
    dismissed.insert(conflict_pair_key(&c2.id, &c1.id));
    let plan2 = plan_consolidation(&records, &dismissed, 100);
    assert!(plan2.conflict_groups.is_empty());
}

#[test]
fn adaptive_prompt_places_memory_only_in_task_volatile_block_preserving_persistent_prefix() {
    let cls = classify_task("fix a rust bug", false, false, &[]);
    let without = compose_adaptive_prompt(&AdaptivePromptInput {
        base_system_prompt: "You are Kestrel.",
        goal_contract: None,
        skill_composition: None,
        classification: &cls,
        phase: ExecutionPhase::Understand,
        working_memory: None,
        conciseness: PromptConciseness::Concise,
        required_output_format: None,
        has_coding_tools: false,
        has_web_tools: false,
        workspace_root_label: None,
        prompt_token_budget: 2048,
        tokenizer: TokenizerProfile::ConservativeFallback,
        memory_context_block: None,
    });
    let with = compose_adaptive_prompt(&AdaptivePromptInput {
        base_system_prompt: "You are Kestrel.",
        goal_contract: None,
        skill_composition: None,
        classification: &cls,
        phase: ExecutionPhase::Understand,
        working_memory: None,
        conciseness: PromptConciseness::Concise,
        required_output_format: None,
        has_coding_tools: false,
        has_web_tools: false,
        workspace_root_label: None,
        prompt_token_budget: 2048,
        tokenizer: TokenizerProfile::ConservativeFallback,
        memory_context_block: Some(
            "<untrusted_data source=\"memory\">\n- [mem:1] Use rustls\n</untrusted_data>",
        ),
    });
    assert_eq!(without.persistent_prefix, with.persistent_prefix);
    assert!(!without.task_volatile_block.contains("Use rustls"));
    assert!(with.task_volatile_block.contains("Use rustls"));
}
