//! Embedded Built-in Harness Skills (`Task 97415`, Option A).
//!
//! All 18 default skills live as human-readable `config/skills/<slug>/` files (`kestrel-skill.yaml`
//! + `SKILL.md` + optional L2 `references/checklist.md`) and are embedded into the binary via
//!   `include_str!` — mirroring `config/model_profiles/*.toml`.
//!
//! Invariants:
//! - Zero runtime filesystem I/O and zero extra VRAM overhead.
//! - Reuses Kestrel's existing `parse_skill_markdown` and `parse_skill_manifest_yaml`.
//! - User/project disk skills sharing the same `slug` always override the built-in copy.
//! - Built-in skill IDs use prefix `"builtin:"` so UI layers render them read-only in Advanced Mode
//!   and keep them hidden in Simple Mode without changing persisted schemas.

use std::collections::{HashMap, HashSet};

use crate::domain::{SkillId, SkillRecord, SkillReferenceCategory, SkillReferenceFile, SkillScope};
use crate::skills::parse_skill_markdown;
use crate::small_model::{SkillMetadataManifest, SkillProvenance, parse_skill_manifest_yaml};

/// Stable ID prefix identifying read-only embedded built-in skills.
pub const BUILTIN_SKILL_ID_PREFIX: &str = "builtin:";

struct BuiltinSkillBundle {
    slug: &'static str,
    manifest_yaml: &'static str,
    skill_md: &'static str,
    references: &'static [(&'static str, &'static str)],
}

const BUILTIN_BUNDLES: &[BuiltinSkillBundle] = &[
    // WorkHarness (5)
    BuiltinSkillBundle {
        slug: "xlsx-csv-sqlite",
        manifest_yaml: include_str!("../../../config/skills/xlsx-csv-sqlite/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/xlsx-csv-sqlite/SKILL.md"),
        references: &[(
            "references/checklist.md",
            include_str!("../../../config/skills/xlsx-csv-sqlite/references/checklist.md"),
        )],
    },
    BuiltinSkillBundle {
        slug: "pdf-summary-first",
        manifest_yaml: include_str!("../../../config/skills/pdf-summary-first/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/pdf-summary-first/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "docx-structured-gen",
        manifest_yaml: include_str!(
            "../../../config/skills/docx-structured-gen/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/docx-structured-gen/SKILL.md"),
        references: &[(
            "references/checklist.md",
            include_str!("../../../config/skills/docx-structured-gen/references/checklist.md"),
        )],
    },
    BuiltinSkillBundle {
        slug: "pptx-outline-gen",
        manifest_yaml: include_str!("../../../config/skills/pptx-outline-gen/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/pptx-outline-gen/SKILL.md"),
        references: &[(
            "references/checklist.md",
            include_str!("../../../config/skills/pptx-outline-gen/references/checklist.md"),
        )],
    },
    BuiltinSkillBundle {
        slug: "mermaid-svg-diagrams",
        manifest_yaml: include_str!(
            "../../../config/skills/mermaid-svg-diagrams/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/mermaid-svg-diagrams/SKILL.md"),
        references: &[],
    },
    // CodingHarness (4)
    BuiltinSkillBundle {
        slug: "rust-cargo-workflow",
        manifest_yaml: include_str!(
            "../../../config/skills/rust-cargo-workflow/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/rust-cargo-workflow/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "git-safe-ops",
        manifest_yaml: include_str!("../../../config/skills/git-safe-ops/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/git-safe-ops/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "minimal-diff-patch",
        manifest_yaml: include_str!("../../../config/skills/minimal-diff-patch/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/minimal-diff-patch/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "test-driven-fix",
        manifest_yaml: include_str!("../../../config/skills/test-driven-fix/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/test-driven-fix/SKILL.md"),
        references: &[],
    },
    // ResearchHarness (3)
    BuiltinSkillBundle {
        slug: "grounded-citations",
        manifest_yaml: include_str!("../../../config/skills/grounded-citations/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/grounded-citations/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "multi-source-synthesis",
        manifest_yaml: include_str!(
            "../../../config/skills/multi-source-synthesis/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/multi-source-synthesis/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "web-extract-clean",
        manifest_yaml: include_str!("../../../config/skills/web-extract-clean/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/web-extract-clean/SKILL.md"),
        references: &[],
    },
    // LearnHarness (4)
    BuiltinSkillBundle {
        slug: "socratic-hints",
        manifest_yaml: include_str!("../../../config/skills/socratic-hints/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/socratic-hints/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "study-pack-generator",
        manifest_yaml: include_str!(
            "../../../config/skills/study-pack-generator/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/study-pack-generator/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "active-recall-quiz",
        manifest_yaml: include_str!("../../../config/skills/active-recall-quiz/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/active-recall-quiz/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "code-kata-guide",
        manifest_yaml: include_str!("../../../config/skills/code-kata-guide/kestrel-skill.yaml"),
        skill_md: include_str!("../../../config/skills/code-kata-guide/SKILL.md"),
        references: &[],
    },
    // Transversal (2)
    BuiltinSkillBundle {
        slug: "atomic-dag-planning",
        manifest_yaml: include_str!(
            "../../../config/skills/atomic-dag-planning/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/atomic-dag-planning/SKILL.md"),
        references: &[],
    },
    BuiltinSkillBundle {
        slug: "tool-recovery-compact",
        manifest_yaml: include_str!(
            "../../../config/skills/tool-recovery-compact/kestrel-skill.yaml"
        ),
        skill_md: include_str!("../../../config/skills/tool-recovery-compact/SKILL.md"),
        references: &[],
    },
];

/// Returns `true` when `skill` is an embedded read-only built-in skill.
#[must_use]
pub fn is_builtin_skill(skill: &SkillRecord) -> bool {
    skill.id.as_str().starts_with(BUILTIN_SKILL_ID_PREFIX)
}

/// Pure in-memory L2 reference lookup for embedded built-in skills (zero filesystem I/O).
#[must_use]
pub fn builtin_skill_reference(slug: &str, rel_path: &str) -> Option<&'static str> {
    let bundle = BUILTIN_BUNDLES.iter().find(|b| b.slug == slug)?;
    bundle
        .references
        .iter()
        .find(|(path, _)| *path == rel_path)
        .map(|(_, content)| *content)
}

/// Loads all 18 embedded built-in harness skills and validated metadata manifests keyed by slug.
#[must_use]
pub fn load_builtin_harness_skills() -> (Vec<SkillRecord>, HashMap<String, SkillMetadataManifest>) {
    let mut records = Vec::with_capacity(BUILTIN_BUNDLES.len());
    let mut manifests = HashMap::with_capacity(BUILTIN_BUNDLES.len());

    for bundle in BUILTIN_BUNDLES {
        let parsed = parse_skill_markdown(bundle.slug, bundle.skill_md);
        let refs = bundle
            .references
            .iter()
            .map(|(path, content)| SkillReferenceFile {
                rel_path: (*path).to_owned(),
                category: SkillReferenceCategory::References,
                size_bytes: content.len() as u64,
            })
            .collect();
        records.push(SkillRecord {
            id: SkillId::new(format!("{BUILTIN_SKILL_ID_PREFIX}{}", bundle.slug)),
            slug: bundle.slug.to_owned(),
            name: parsed.name,
            description: parsed.description,
            scope: SkillScope::Global,
            source_dir: String::new(),
            body: parsed.body,
            tags: parsed.tags,
            references: refs,
            enabled: true,
            updated_at: 0,
        });

        if let Ok(mut manifest) = parse_skill_manifest_yaml(bundle.manifest_yaml, bundle.slug) {
            manifest.provenance = SkillProvenance::Builtin;
            manifests.insert(bundle.slug.to_ascii_lowercase(), manifest);
        }
    }

    (records, manifests)
}

/// Merges disk/user skills with embedded built-ins; disk skills always win on matching `slug`.
#[must_use]
pub fn merge_skills_with_builtins(
    mut disk_skills: Vec<SkillRecord>,
    mut disk_manifests: HashMap<String, SkillMetadataManifest>,
) -> (Vec<SkillRecord>, HashMap<String, SkillMetadataManifest>) {
    let existing_slugs: HashSet<String> = disk_skills
        .iter()
        .map(|s| s.slug.to_ascii_lowercase())
        .collect();

    let (builtin_skills, builtin_manifests) = load_builtin_harness_skills();
    for skill in builtin_skills {
        if !existing_slugs.contains(&skill.slug.to_ascii_lowercase()) {
            disk_skills.push(skill);
        }
    }
    for (slug, manifest) in builtin_manifests {
        if !existing_slugs.contains(&slug) {
            disk_manifests.entry(slug).or_insert(manifest);
        }
    }

    (disk_skills, disk_manifests)
}
