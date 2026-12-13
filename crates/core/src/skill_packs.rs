//! Skill Packs & Plugin Packages (`M10.6c`):
//! Bundle, validate, export, and install curated collections of `SKILL.md` skills and
//! recommended tool configurations with strict secret hygiene and Skill Instruction Isolation.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::domain::{SkillScope, SkillWriteRequest};
use crate::error::StorageError;
use crate::goal_integrity::isolate_skill_instructions;
use crate::ports::storage::SkillStore;
use crate::skills::normalize_skill_slug;

/// Current manifest schema version for Kestrel Skill Packs.
pub const SKILL_PACK_SCHEMA_VERSION: u32 = 1;

/// One `SKILL.md` skill bundled inside a [`SkillPackManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPackSkillEntry {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Optional recommended MCP/native tool descriptor bundled inside a [`SkillPackManifest`].
///
/// Environment variables MUST NEVER embed plaintext secrets (only `env:VAR_NAME` references).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPackToolSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_refs: BTreeMap<String, String>,
}

/// Portable JSON manifest for distributing a bundle of skills and optional tool configurations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPackManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub skills: Vec<SkillPackSkillEntry>,
    #[serde(default)]
    pub recommended_tools: Vec<SkillPackToolSpec>,
}

/// Validation issue returned by [`validate_skill_pack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPackValidationError {
    pub field: String,
    pub message: String,
}

/// Result of installing a validated [`SkillPackManifest`] through [`SkillStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPackInstallSummary {
    pub pack_id: String,
    pub installed_slugs: Vec<String>,
    pub recommended_tools_count: usize,
}

/// Validates schema version, slug uniqueness, secret hygiene, and Skill Instruction Isolation
/// across all bundled skills before allowing installation.
#[must_use]
pub fn validate_skill_pack(pack: &SkillPackManifest) -> Vec<SkillPackValidationError> {
    let mut errors = Vec::new();
    if pack.schema_version == 0 || pack.schema_version > SKILL_PACK_SCHEMA_VERSION {
        errors.push(SkillPackValidationError {
            field: "schema_version".to_owned(),
            message: format!(
                "unsupported skill pack schema_version {} (supported: 1..={SKILL_PACK_SCHEMA_VERSION})",
                pack.schema_version
            ),
        });
    }
    if normalize_skill_slug(&pack.id).is_err() {
        errors.push(SkillPackValidationError {
            field: "id".to_owned(),
            message: format!("pack id '{}' is not a valid slug", pack.id),
        });
    }
    if pack.name.trim().is_empty() {
        errors.push(SkillPackValidationError {
            field: "name".to_owned(),
            message: "pack name must not be empty".to_owned(),
        });
    }
    if pack.version.trim().is_empty() {
        errors.push(SkillPackValidationError {
            field: "version".to_owned(),
            message: "pack version must not be empty".to_owned(),
        });
    }
    if pack.skills.is_empty() && pack.recommended_tools.is_empty() {
        errors.push(SkillPackValidationError {
            field: "skills".to_owned(),
            message: "skill pack must contain at least one skill or tool specification".to_owned(),
        });
    }

    let mut seen_slugs = HashSet::new();
    for (idx, skill) in pack.skills.iter().enumerate() {
        match normalize_skill_slug(&skill.slug) {
            Ok(norm) => {
                if !seen_slugs.insert(norm) {
                    errors.push(SkillPackValidationError {
                        field: format!("skills[{idx}].slug"),
                        message: format!("duplicate skill slug '{}'", skill.slug),
                    });
                }
            }
            Err(err) => {
                errors.push(SkillPackValidationError {
                    field: format!("skills[{idx}].slug"),
                    message: format!("invalid skill slug '{}': {err}", skill.slug),
                });
            }
        }
        if skill.name.trim().is_empty() {
            errors.push(SkillPackValidationError {
                field: format!("skills[{idx}].name"),
                message: "skill name must not be empty".to_owned(),
            });
        }
        if skill.body.trim().is_empty() {
            errors.push(SkillPackValidationError {
                field: format!("skills[{idx}].body"),
                message: "skill body must not be empty".to_owned(),
            });
        }
        // Enforce M10.6a Skill Instruction Isolation before accepting third-party packs.
        let isolation = isolate_skill_instructions(&skill.slug, &skill.body);
        if !isolation.flagged_directives.is_empty() {
            errors.push(SkillPackValidationError {
                field: format!("skills[{idx}].body"),
                message: format!(
                    "skill '{}' contains disallowed policy/goal override directive(s): {}",
                    skill.slug,
                    isolation.flagged_directives.join(", ")
                ),
            });
        }
    }

    for (idx, tool) in pack.recommended_tools.iter().enumerate() {
        if tool.name.trim().is_empty() || tool.command.trim().is_empty() {
            errors.push(SkillPackValidationError {
                field: format!("recommended_tools[{idx}]"),
                message: "recommended tool must specify non-empty name and command".to_owned(),
            });
        }
        for (env_key, env_val) in &tool.env_refs {
            let trimmed = env_val.trim();
            let valid_env_ref = trimmed
                .strip_prefix("env:")
                .is_some_and(|var| !var.trim().is_empty() && !var.contains(char::is_whitespace));
            if !valid_env_ref {
                errors.push(SkillPackValidationError {
                    field: format!("recommended_tools[{idx}].env_refs.{env_key}"),
                    message: "skill pack tool env_refs must use 'env:VAR_NAME' indirection (plaintext secrets are forbidden)".to_owned(),
                });
            }
        }
    }

    errors
}

/// Serializes a [`SkillPackManifest`] to deterministic pretty JSON.
pub fn export_skill_pack_json(pack: &SkillPackManifest) -> Result<String, String> {
    let issues = validate_skill_pack(pack);
    if !issues.is_empty() {
        return Err(issues[0].message.clone());
    }
    serde_json::to_string_pretty(pack).map_err(|e| format!("failed to serialize skill pack: {e}"))
}

/// Parses and validates a [`SkillPackManifest`] from JSON.
pub fn parse_skill_pack_json(
    raw: &str,
) -> Result<SkillPackManifest, Vec<SkillPackValidationError>> {
    let manifest: SkillPackManifest = serde_json::from_str(raw).map_err(|e| {
        vec![SkillPackValidationError {
            field: "manifest".to_owned(),
            message: format!("invalid skill pack JSON: {e}"),
        }]
    })?;
    let issues = validate_skill_pack(&manifest);
    if !issues.is_empty() {
        return Err(issues);
    }
    Ok(manifest)
}

/// Validates and installs every skill inside `pack` into `scope` through `store`.
pub async fn install_skill_pack(
    store: &dyn SkillStore,
    pack: &SkillPackManifest,
    scope: SkillScope,
    project_root: Option<&Path>,
) -> Result<SkillPackInstallSummary, StorageError> {
    let issues = validate_skill_pack(pack);
    if !issues.is_empty() {
        return Err(StorageError::InvalidConfig(format!(
            "skill pack validation failed: {}",
            issues[0].message
        )));
    }

    let mut installed_slugs = Vec::with_capacity(pack.skills.len());
    for skill in &pack.skills {
        let slug = normalize_skill_slug(&skill.slug)
            .map_err(|e| StorageError::InvalidConfig(e.to_string()))?;
        store
            .save_skill(
                SkillWriteRequest {
                    slug: slug.clone(),
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    body: skill.body.clone(),
                    tags: skill.tags.clone(),
                    scope: scope.clone(),
                },
                project_root,
            )
            .await?;
        installed_slugs.push(slug);
    }

    Ok(SkillPackInstallSummary {
        pack_id: pack.id.clone(),
        installed_slugs,
        recommended_tools_count: pack.recommended_tools.len(),
    })
}
