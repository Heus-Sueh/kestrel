use std::collections::{HashMap, HashSet};

use kestrel_core::builtin_skills::{
    builtin_skill_reference, is_builtin_skill, load_builtin_harness_skills,
    merge_skills_with_builtins,
};
use kestrel_core::context::{TokenizerProfile, estimate_tokens_for_model};
use kestrel_core::domain::{SkillId, SkillRecord, SkillScope};
use kestrel_core::harness::{HarnessId, HarnessProfile};
use kestrel_core::small_model::{
    SkillMetadataManifest, SkillProvenance, SkillSelectionPolicy, classify_task,
    select_and_resolve_skills,
};

#[test]
fn all_eighteen_builtin_skills_parse_with_builtin_provenance_and_lean_token_budget() {
    let (records, manifests) = load_builtin_harness_skills();
    assert_eq!(records.len(), 18, "expected 18 built-in skills");
    assert_eq!(manifests.len(), 18, "expected 18 parsed manifests");

    for record in &records {
        assert!(
            is_builtin_skill(record),
            "missing builtin prefix on {}",
            record.slug
        );
        assert!(
            record.source_dir.is_empty(),
            "built-ins must not use disk source_dir"
        );
        assert!(
            !record.body.trim().is_empty(),
            "empty SKILL.md body for {}",
            record.slug
        );
    }
    for manifest in manifests.values() {
        assert_eq!(manifest.provenance, SkillProvenance::Builtin);
        assert!(
            manifest.estimated_tokens.unwrap_or(999) <= 260,
            "built-in skill {} exceeds L1 budget: {:?}",
            manifest.id,
            manifest.estimated_tokens
        );
    }

    assert!(builtin_skill_reference("xlsx-csv-sqlite", "references/checklist.md").is_some());
    assert!(builtin_skill_reference("docx-structured-gen", "references/checklist.md").is_some());
    assert!(builtin_skill_reference("pptx-outline-gen", "references/checklist.md").is_some());
    assert!(builtin_skill_reference("xlsx-csv-sqlite", "../secret.md").is_none());
}

#[test]
fn harness_isolation_budget_and_disk_override_precedence() {
    let (skills, manifests) = load_builtin_harness_skills();
    let empty_caps: HashSet<String> = HashSet::new();
    let empty_stats = HashMap::new();

    // Work + xlsx attachment must activate `xlsx-csv-sqlite` and never load Coding/Learn skills.
    let work_query = "Analyze this spreadsheet and build an Excel summary";
    let work_cls = classify_task(work_query, true, true, &[]);
    let work_sel = select_and_resolve_skills(
        &skills,
        &manifests,
        None,
        work_query,
        &work_cls,
        "LFM3-Omni-2B",
        &empty_caps,
        &empty_stats,
        &SkillSelectionPolicy {
            max_active_skills: 5,
            token_budget: 2_500,
            harness_id: Some("work".to_owned()),
            document_formats: vec!["xlsx".to_owned()],
            ..SkillSelectionPolicy::default()
        },
        TokenizerProfile::ConservativeFallback,
    );
    let work_slugs: Vec<&str> = work_sel
        .selected
        .iter()
        .map(|s| s.skill.slug.as_str())
        .collect();
    assert!(
        work_slugs.contains(&"xlsx-csv-sqlite"),
        "expected xlsx-csv-sqlite for Work+xlsx, got {work_slugs:?}"
    );
    assert!(!work_slugs.contains(&"rust-cargo-workflow"));
    assert!(!work_slugs.contains(&"socratic-hints"));

    // Portuguese spreadsheet creation query without attachments must still select `xlsx-csv-sqlite`.
    let pt_query = "Crie uma planilha vendas.xlsx com 4 produtos fictícios, colunas Produto, Quantidade, Preço Unitário, Participação e uma linha Total no final. Registre que os números são estimativas.";
    let pt_cls = classify_task(pt_query, true, false, &[]);
    let pt_sel = select_and_resolve_skills(
        &skills,
        &manifests,
        None,
        pt_query,
        &pt_cls,
        "Jan-v3.5-4B-Q4_K_M",
        &empty_caps,
        &empty_stats,
        &SkillSelectionPolicy {
            max_active_skills: 5,
            token_budget: 2_500,
            harness_id: Some("work".to_owned()),
            document_formats: Vec::new(),
            ..SkillSelectionPolicy::default()
        },
        TokenizerProfile::ConservativeFallback,
    );
    let pt_slugs: Vec<&str> = pt_sel
        .selected
        .iter()
        .map(|s| s.skill.slug.as_str())
        .collect();
    assert!(
        pt_slugs.contains(&"xlsx-csv-sqlite"),
        "expected xlsx-csv-sqlite for Portuguese xlsx query without attachments, got {pt_slugs:?}"
    );

    // Every harness stays strictly under 2,500 combined tokens (harness prompt + selected skills).
    for hid in HarnessId::all() {
        let profile = HarnessProfile::for_id(*hid);
        let q = "Plan and verify the task";
        let cls = classify_task(q, false, false, &[]);
        let sel = select_and_resolve_skills(
            &skills,
            &manifests,
            None,
            q,
            &cls,
            "Qwen3-4B",
            &empty_caps,
            &empty_stats,
            &SkillSelectionPolicy {
                max_active_skills: 5,
                token_budget: 2_500,
                harness_id: Some(hid.as_str().to_owned()),
                ..SkillSelectionPolicy::default()
            },
            TokenizerProfile::ConservativeFallback,
        );
        let overhead = estimate_tokens_for_model(
            &profile.prompt_template,
            TokenizerProfile::ConservativeFallback,
        ) + sel.total_estimated_tokens;
        assert!(
            overhead <= 2_500,
            "harness {:?} overhead ({overhead}) exceeded 2,500 tokens",
            hid
        );
    }

    // Code harness must never load Work or Learn skills.
    let code_sel = select_and_resolve_skills(
        &skills,
        &manifests,
        None,
        "fix failing rust cargo test",
        &classify_task("fix failing rust cargo test", true, false, &[]),
        "Qwen3-4B",
        &empty_caps,
        &empty_stats,
        &SkillSelectionPolicy {
            max_active_skills: 5,
            token_budget: 2_500,
            harness_id: Some("code".to_owned()),
            document_formats: vec!["rs".to_owned()],
            ..SkillSelectionPolicy::default()
        },
        TokenizerProfile::ConservativeFallback,
    );
    let code_slugs: Vec<&str> = code_sel
        .selected
        .iter()
        .map(|s| s.skill.slug.as_str())
        .collect();
    assert!(!code_slugs.contains(&"xlsx-csv-sqlite"));
    assert!(!code_slugs.contains(&"socratic-hints"));

    // User/project disk skill with same slug overrides built-in cleanly without duplicates.
    let custom = SkillRecord {
        id: SkillId::new("global:xlsx-csv-sqlite"),
        slug: "xlsx-csv-sqlite".to_owned(),
        name: "Custom Spreadsheet Skill".to_owned(),
        description: "Override".to_owned(),
        scope: SkillScope::Global,
        source_dir: "/tmp/custom-skill".to_owned(),
        body: "Custom instructions".to_owned(),
        tags: vec!["xlsx".to_owned()],
        references: Vec::new(),
        enabled: true,
        updated_at: 100,
    };
    let (merged, merged_manifests): (Vec<SkillRecord>, HashMap<String, SkillMetadataManifest>) =
        merge_skills_with_builtins(vec![custom], HashMap::new());
    let matching: Vec<_> = merged
        .iter()
        .filter(|s| s.slug == "xlsx-csv-sqlite")
        .collect();
    assert_eq!(matching.len(), 1, "disk override must deduplicate built-in");
    assert_eq!(matching[0].name, "Custom Spreadsheet Skill");
    assert!(
        !merged_manifests.contains_key("xlsx-csv-sqlite"),
        "overridden built-in manifest must not shadow user skill"
    );
}

#[test]
fn learn_harness_excludes_untagged_global_skills_from_auto_selection() {
    let (mut skills, manifests) = load_builtin_harness_skills();
    skills.push(SkillRecord {
        id: SkillId::new("global:binary-analysis"),
        slug: "binary-analysis".to_owned(),
        name: "Binary Analysis".to_owned(),
        description: "Analyze x86 PE binaries, functions, cdecl calling conventions.".to_owned(),
        scope: SkillScope::Global,
        source_dir: "/tmp/home-skills/binary-analysis".to_owned(),
        body: "Disassemble x86 binaries and verify cdecl/stdcall/fastcall.".to_owned(),
        tags: vec!["binary".to_owned(), "analysis".to_owned()],
        references: Vec::new(),
        enabled: true,
        updated_at: 100,
    });

    let empty_caps = HashSet::new();
    let empty_stats = HashMap::new();
    let prompt = "O que a apostila explica sobre teletransporte quântico e função afim?";
    let sel = select_and_resolve_skills(
        &skills,
        &manifests,
        None,
        prompt,
        &classify_task(prompt, false, false, &[]),
        "Jan-v3.5-4B",
        &empty_caps,
        &empty_stats,
        &SkillSelectionPolicy {
            max_active_skills: 5,
            token_budget: 2_500,
            harness_id: Some("learn".to_owned()),
            ..SkillSelectionPolicy::default()
        },
        TokenizerProfile::ConservativeFallback,
    );
    assert!(
        !sel.selected
            .iter()
            .any(|s| s.skill.slug == "binary-analysis"),
        "untagged global skills must not auto-inject into LearnHarness"
    );

    // Explicit @mention still overrides auto-selection when requested by the user.
    let explicit_prompt = "@binary-analysis analyze this function";
    let explicit_sel = select_and_resolve_skills(
        &skills,
        &manifests,
        None,
        explicit_prompt,
        &classify_task(explicit_prompt, false, false, &[]),
        "Jan-v3.5-4B",
        &empty_caps,
        &empty_stats,
        &SkillSelectionPolicy {
            max_active_skills: 5,
            token_budget: 2_500,
            harness_id: Some("learn".to_owned()),
            ..SkillSelectionPolicy::default()
        },
        TokenizerProfile::ConservativeFallback,
    );
    assert!(
        explicit_sel
            .selected
            .iter()
            .any(|s| s.skill.slug == "binary-analysis"),
        "explicit @mention must remain allowed in LearnHarness"
    );
}
