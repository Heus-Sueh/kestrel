//! Parts A–D of the Small-Model Optimization Layer (`M9` Extension):
//! - **Part A:** Skill Metadata & Capability Registry (`SkillMetadataManifest`, schema validation)
//! - **Part B:** Adaptive Skill Selection Engine (deterministic `TaskClassification`, weighted
//!   explainable ranking, topological dependency & conflict resolution, selection policies)
//! - **Part C:** Progressive Skill Loading (Levels 0–3, traversal-safe bounded reference loading,
//!   invalidation-aware caching, trust-boundary wrapping)
//! - **Part D:** Skill Composition & Context Optimization (conservative deduplication,
//!   authority-hierarchy conflict resolution, tokenizer-aware budget allocation)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::context::{TokenizerProfile, estimate_tokens_for_model};
use crate::domain::{ProjectId, SkillRecord, SkillReferenceCategory, SkillScope, ToolDefinition};
use crate::goal_integrity::{
    InstructionAuthority, TrustSource, isolate_skill_instructions, wrap_untrusted_content,
};
use crate::ports::storage::SkillStore;
use crate::skills::{extract_explicit_skill_mentions, normalize_skill_slug};

/// Current schema version for optional Kestrel `kestrel-skill.yaml` manifests.
pub const SKILL_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Minimum historical evaluation sample count before historical performance influences ranking.
pub const MIN_HISTORICAL_EVAL_SAMPLES: u32 = 5;

/// Deterministic task categories for small-model adaptive orchestration (Part B1).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    #[default]
    Chat,
    Coding,
    Debugging,
    Research,
    DocumentAnalysis,
    DataAnalysis,
    Planning,
    Other,
}

impl TaskType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Coding => "coding",
            Self::Debugging => "debugging",
            Self::Research => "research",
            Self::DocumentAnalysis => "document_analysis",
            Self::DataAnalysis => "data_analysis",
            Self::Planning => "planning",
            Self::Other => "other",
        }
    }

    #[must_use]
    pub fn parse_flexible(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chat" | "conversation" | "qa" => Self::Chat,
            "coding" | "code" | "implementation" | "refactor" | "refactoring" => Self::Coding,
            "debugging" | "debug" | "bug_fix" | "bugfix" | "regression_analysis" => Self::Debugging,
            "research" | "web_research" | "investigation" => Self::Research,
            "document_analysis" | "document" | "documents" | "pdf" | "summary" => {
                Self::DocumentAnalysis
            }
            "data_analysis" | "data" | "sql" | "spreadsheet" | "csv" => Self::DataAnalysis,
            "planning" | "plan" | "architecture" | "design" => Self::Planning,
            _ => Self::Other,
        }
    }
}

/// Estimated task complexity used for prompt adaptation and skill eligibility.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TaskComplexity {
    #[default]
    Low,
    Medium,
    High,
}

impl TaskComplexity {
    #[must_use]
    pub fn parse_flexible(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" | "complex" => Self::High,
            "medium" | "moderate" => Self::Medium,
            _ => Self::Low,
        }
    }
}

/// Progressive loading strategy declared in optional Skill metadata (Part C).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillLoadingStrategy {
    #[default]
    Progressive,
    Eager,
    OnDemand,
}

/// Concrete progressive loading levels defined in Part C.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillLoadLevel {
    /// Lightweight metadata only (discovery & selection).
    Level0Metadata,
    /// Core `SKILL.md` operational instructions.
    Level1CoreInstructions,
    /// Supporting documentation, examples, and reference files.
    Level2References,
    /// Templates, schemas, and auxiliary execution resources.
    Level3ExecutionResources,
}

/// Provenance tracking for a registered Skill (Part A).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillProvenance {
    Builtin,
    #[default]
    UserInstalled,
    ProjectLocal,
    SkillPack {
        pack_id: String,
    },
}

/// Optional Kestrel-specific Skill metadata extension (`kestrel-skill.yaml` or `SKILL.md` frontmatter).
///
/// Always optional — plain open-standard `SKILL.md` files continue working identically.
/// Extended in `M11.5` with Work Agent document-format, tool, operation, priority, and
/// input/output contract metadata without introducing a second Skill Registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillMetadataManifest {
    #[serde(default = "default_manifest_schema_version")]
    pub schema_version: u32,
    pub id: String,
    #[serde(default = "default_skill_version")]
    pub version: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub task_types: Vec<String>,
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Supported document/artifact formats (e.g. `pdf`, `docx`, `xlsx`, `csv`, `pptx`, `sql`, `html`, `svg`, `mermaid`, `image`).
    #[serde(default)]
    pub formats: Vec<String>,
    /// Authoritative `ToolRegistry` tool names or capability aliases supported by this skill (never replaces ToolRegistry schemas).
    #[serde(default)]
    pub tools: Vec<String>,
    /// Supported Work Agent operations (`inspect`, `extract`, `analyze`, `clean`, `transform`, `generate`, `author`, `format`, `query`, `visualize`, `ocr`, `validate`, `compare`, `summarize`, `export`).
    #[serde(default)]
    pub operations: Vec<String>,
    /// Relative scheduling priority (`0..=100`, default `50`). Higher priority breaks ties deterministically.
    #[serde(default = "default_skill_priority")]
    pub priority: u8,
    /// Required input artifacts or context signals expected before applying this skill.
    #[serde(default)]
    pub required_inputs: Vec<String>,
    /// Expected output structures or artifacts produced when following this skill.
    #[serde(default)]
    pub expected_outputs: Vec<String>,
    /// Compatible related skills that compose well with this skill.
    #[serde(default)]
    pub related_skills: Vec<String>,
    /// Optional Work execution phases where this skill is active (`task_understanding`, `document_inspection`, `data_processing`, `artifact_generation`, `validation`, etc.).
    #[serde(default)]
    pub phases: Vec<String>,
    /// Optional execution harness IDs (`chat`, `code`, `work`, `research`) restricting automatic activation.
    #[serde(default)]
    pub harness_ids: Vec<String>,
    #[serde(default)]
    pub min_complexity: TaskComplexity,
    #[serde(default)]
    pub loading: SkillLoadingStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_tokens: Option<usize>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub required_validations: Vec<String>,
    #[serde(default)]
    pub reference_paths: Vec<String>,
    #[serde(default)]
    pub compatible_model_families: Vec<String>,
    #[serde(default)]
    pub provenance: SkillProvenance,
}

const fn default_manifest_schema_version() -> u32 {
    SKILL_MANIFEST_SCHEMA_VERSION
}

const fn default_skill_priority() -> u8 {
    50
}

fn default_skill_version() -> String {
    "1.0.0".to_owned()
}

impl SkillMetadataManifest {
    /// Synthesizes lightweight Level 0 metadata for plain `SKILL.md` skills without a manifest.
    #[must_use]
    pub fn inferred_from_skill(skill: &SkillRecord) -> Self {
        let provenance = match skill.scope {
            SkillScope::Global => SkillProvenance::UserInstalled,
            SkillScope::Project(_) => SkillProvenance::ProjectLocal,
        };
        let estimated_tokens = Some(estimate_tokens_for_model(
            &skill.body,
            TokenizerProfile::ConservativeFallback,
        ));
        Self {
            schema_version: SKILL_MANIFEST_SCHEMA_VERSION,
            id: skill.slug.clone(),
            version: default_skill_version(),
            category: infer_category_from_tags(&skill.tags),
            task_types: infer_task_types_from_text(&skill.name, &skill.description, &skill.tags),
            triggers: skill.tags.clone(),
            capabilities: Vec::new(),
            formats: Vec::new(),
            tools: Vec::new(),
            operations: Vec::new(),
            priority: default_skill_priority(),
            required_inputs: Vec::new(),
            expected_outputs: Vec::new(),
            related_skills: Vec::new(),
            phases: Vec::new(),
            harness_ids: Vec::new(),
            min_complexity: TaskComplexity::Low,
            loading: SkillLoadingStrategy::Progressive,
            estimated_tokens,
            dependencies: Vec::new(),
            conflicts: Vec::new(),
            required_validations: Vec::new(),
            reference_paths: skill
                .references
                .iter()
                .map(|r| r.rel_path.clone())
                .collect(),
            compatible_model_families: Vec::new(),
            provenance,
        }
    }
}

/// Validation issue found in a [`SkillMetadataManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillManifestIssue {
    pub field: String,
    pub message: String,
}

/// Validates a Kestrel Skill manifest for schema safety, slug integrity, dependency hygiene,
/// and policy/capability boundaries (a Skill manifest may declare required capabilities, never
/// grant privileges or override policies).
#[must_use]
pub fn validate_skill_manifest(manifest: &SkillMetadataManifest) -> Vec<SkillManifestIssue> {
    let mut issues = Vec::new();
    if manifest.schema_version == 0 || manifest.schema_version > SKILL_MANIFEST_SCHEMA_VERSION {
        issues.push(SkillManifestIssue {
            field: "schema_version".into(),
            message: format!(
                "unsupported schema_version {} (supported: 1..={SKILL_MANIFEST_SCHEMA_VERSION})",
                manifest.schema_version
            ),
        });
    }
    if normalize_skill_slug(&manifest.id).is_err() {
        issues.push(SkillManifestIssue {
            field: "id".into(),
            message: format!("invalid skill id '{}'", manifest.id),
        });
    }
    if manifest.version.trim().is_empty()
        || !manifest
            .version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        issues.push(SkillManifestIssue {
            field: "version".into(),
            message: format!("invalid version '{}'", manifest.version),
        });
    }

    let self_norm = manifest.id.trim().to_ascii_lowercase();
    let mut dep_set = HashSet::new();
    for dep in &manifest.dependencies {
        match normalize_skill_slug(dep) {
            Ok(norm) => {
                if norm == self_norm {
                    issues.push(SkillManifestIssue {
                        field: "dependencies".into(),
                        message: format!("skill '{}' cannot depend on itself", manifest.id),
                    });
                }
                dep_set.insert(norm);
            }
            Err(_) => issues.push(SkillManifestIssue {
                field: "dependencies".into(),
                message: format!("invalid dependency slug '{dep}'"),
            }),
        }
    }
    for conflict in &manifest.conflicts {
        match normalize_skill_slug(conflict) {
            Ok(norm) => {
                if dep_set.contains(&norm) {
                    issues.push(SkillManifestIssue {
                        field: "conflicts".into(),
                        message: format!(
                            "skill '{}' both depends on and conflicts with '{norm}'",
                            manifest.id
                        ),
                    });
                }
            }
            Err(_) => issues.push(SkillManifestIssue {
                field: "conflicts".into(),
                message: format!("invalid conflict slug '{conflict}'"),
            }),
        }
    }

    // Security: block path traversal in declared reference paths and policy-escalation capability claims.
    for ref_path in &manifest.reference_paths {
        let trimmed = ref_path.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || trimmed.contains("..")
            || trimmed.contains('\0')
        {
            issues.push(SkillManifestIssue {
                field: "reference_paths".into(),
                message: format!("unsafe reference path '{ref_path}'"),
            });
        }
    }
    for cap in &manifest.capabilities {
        let lower = cap.trim().to_ascii_lowercase();
        if lower.contains("bypass")
            || lower.contains("override_policy")
            || lower.contains("sudo")
            || lower.contains("unrestricted")
            || lower.contains("disable_approval")
        {
            issues.push(SkillManifestIssue {
                field: "capabilities".into(),
                message: format!("forbidden privilege-escalation capability declaration '{cap}'"),
            });
        }
    }
    for tool in &manifest.tools {
        let lower = tool.trim().to_ascii_lowercase();
        if lower.contains("bypass")
            || lower.contains("grant_permission")
            || lower.contains("override_policy")
            || lower.contains("disable_approval")
        {
            issues.push(SkillManifestIssue {
                field: "tools".into(),
                message: format!("forbidden privilege-escalation tool declaration '{tool}'"),
            });
        }
    }
    for rel in &manifest.related_skills {
        if normalize_skill_slug(rel).is_err() {
            issues.push(SkillManifestIssue {
                field: "related_skills".into(),
                message: format!("invalid related skill slug '{rel}'"),
            });
        }
    }

    issues
}

/// Parses an optional Kestrel YAML manifest (`kestrel-skill.yaml`) in pure safe Rust.
pub fn parse_skill_manifest_yaml(
    raw: &str,
    slug_fallback: &str,
) -> Result<SkillMetadataManifest, Vec<SkillManifestIssue>> {
    let mut id = slug_fallback.to_owned();
    let mut version = default_skill_version();
    let mut schema_version = SKILL_MANIFEST_SCHEMA_VERSION;
    let mut category = String::new();
    let mut task_types = Vec::new();
    let mut triggers = Vec::new();
    let mut capabilities = Vec::new();
    let mut formats = Vec::new();
    let mut tools = Vec::new();
    let mut operations = Vec::new();
    let mut priority = default_skill_priority();
    let mut required_inputs = Vec::new();
    let mut expected_outputs = Vec::new();
    let mut related_skills = Vec::new();
    let mut phases = Vec::new();
    let mut harness_ids = Vec::new();
    let mut min_complexity = TaskComplexity::Low;
    let mut loading = SkillLoadingStrategy::Progressive;
    let mut estimated_tokens = None;
    let mut dependencies = Vec::new();
    let mut conflicts = Vec::new();
    let mut required_validations = Vec::new();
    let mut reference_paths = Vec::new();
    let mut compatible_model_families = Vec::new();

    let mut current_section: Option<String> = None;
    let mut current_list_key: Option<String> = None;

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();

        if let Some(item) = trimmed.strip_prefix("- ") {
            let val = clean_yaml_scalar(item);
            if val.is_empty() {
                continue;
            }
            match current_list_key.as_deref() {
                Some("task_types") => task_types.push(val),
                Some("triggers") => triggers.push(val),
                Some("capabilities") => capabilities.push(val),
                Some("formats") | Some("document_formats") => {
                    formats.push(val.to_ascii_lowercase());
                }
                Some("tools") => tools.push(val),
                Some("operations") => operations.push(val.to_ascii_lowercase()),
                Some("required_inputs") | Some("inputs") => required_inputs.push(val),
                Some("expected_outputs") | Some("outputs") => expected_outputs.push(val),
                Some("related_skills") | Some("related") => related_skills.push(val),
                Some("phases") => phases.push(val.to_ascii_lowercase()),
                Some("harness_ids") | Some("harnesses") => {
                    harness_ids.push(val.to_ascii_lowercase());
                }
                Some("dependencies") => dependencies.push(val),
                Some("conflicts") => conflicts.push(val),
                Some("required") | Some("validation.required") | Some("required_validations") => {
                    required_validations.push(val);
                }
                Some("references") | Some("reference_paths") => reference_paths.push(val),
                Some("compatible_model_families") | Some("models") => {
                    compatible_model_families.push(val);
                }
                _ => {}
            }
            continue;
        }

        let Some((k_raw, v_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val = clean_yaml_scalar(v_raw.trim());

        if indent == 0 {
            current_section = None;
            current_list_key = None;
        }

        if val.is_empty() {
            if indent == 0 {
                current_section = Some(key.clone());
                current_list_key = Some(key);
            } else if let Some(sec) = current_section.as_deref() {
                current_list_key = Some(format!("{sec}.{key}"));
            }
            continue;
        }

        if val.starts_with('[') && val.ends_with(']') {
            let items: Vec<String> = val[1..val.len() - 1]
                .split(',')
                .map(clean_yaml_scalar)
                .filter(|s| !s.is_empty())
                .collect();
            let full_key = if indent > 0
                && let Some(sec) = current_section.as_deref()
            {
                format!("{sec}.{key}")
            } else {
                key.clone()
            };
            match full_key.as_str() {
                "task_types" => task_types.extend(items),
                "triggers" => triggers.extend(items),
                "capabilities" => capabilities.extend(items),
                "formats" | "document_formats" => {
                    formats.extend(items.into_iter().map(|s| s.to_ascii_lowercase()));
                }
                "tools" => tools.extend(items),
                "operations" => {
                    operations.extend(items.into_iter().map(|s| s.to_ascii_lowercase()));
                }
                "required_inputs" | "inputs" => required_inputs.extend(items),
                "expected_outputs" | "outputs" => expected_outputs.extend(items),
                "related_skills" | "related" => related_skills.extend(items),
                "phases" => phases.extend(items.into_iter().map(|s| s.to_ascii_lowercase())),
                "harness_ids" | "harnesses" => {
                    harness_ids.extend(items.into_iter().map(|s| s.to_ascii_lowercase()));
                }
                "dependencies" => dependencies.extend(items),
                "conflicts" => conflicts.extend(items),
                "validation.required" | "required_validations" => {
                    required_validations.extend(items);
                }
                "references" | "reference_paths" => reference_paths.extend(items),
                "compatible_model_families" => compatible_model_families.extend(items),
                _ => {}
            }
            continue;
        }

        let full_key = if indent > 0
            && let Some(sec) = current_section.as_deref()
        {
            format!("{sec}.{key}")
        } else {
            key
        };

        match full_key.as_str() {
            "schema_version" => {
                if let Ok(parsed) = val.parse::<u32>() {
                    schema_version = parsed;
                }
            }
            "id" => id = val,
            "version" => version = val,
            "category" => category = val,
            "harness_id" => {
                harness_ids.push(val.to_ascii_lowercase());
            }
            "document_format" => {
                formats.push(val.to_ascii_lowercase());
            }
            "priority" => {
                if let Ok(parsed) = val.parse::<u8>() {
                    priority = parsed.min(100);
                }
            }
            "complexity.min" | "min_complexity" => {
                min_complexity = TaskComplexity::parse_flexible(&val);
            }
            "context.loading" | "loading" | "loading_level" => {
                loading = match val.to_ascii_lowercase().as_str() {
                    "eager" => SkillLoadingStrategy::Eager,
                    "on_demand" | "ondemand" => SkillLoadingStrategy::OnDemand,
                    _ => SkillLoadingStrategy::Progressive,
                };
            }
            "context.estimated_tokens" | "estimated_tokens" => {
                estimated_tokens = val.parse::<usize>().ok();
            }
            _ => {}
        }
    }

    let manifest = SkillMetadataManifest {
        schema_version,
        id,
        version,
        category,
        task_types,
        triggers,
        capabilities,
        formats,
        tools,
        operations,
        priority,
        required_inputs,
        expected_outputs,
        related_skills,
        phases,
        harness_ids,
        min_complexity,
        loading,
        estimated_tokens,
        dependencies,
        conflicts,
        required_validations,
        reference_paths,
        compatible_model_families,
        provenance: SkillProvenance::UserInstalled,
    };

    let issues = validate_skill_manifest(&manifest);
    if issues.is_empty() {
        Ok(manifest)
    } else {
        Err(issues)
    }
}

/// Deterministic structured task classification contract (Part B1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskClassification {
    pub task_type: TaskType,
    pub complexity: TaskComplexity,
    pub required_capabilities: Vec<String>,
    pub expected_steps: usize,
    pub required_tool_categories: Vec<String>,
    pub explicit_user_constraints: Vec<String>,
    pub has_project_context: bool,
    pub requires_external_verification: bool,
}

/// Deterministically classifies a user request without invoking any second LLM (Part B1).
#[must_use]
pub fn classify_task(
    prompt: &str,
    has_project_context: bool,
    has_attachments: bool,
    available_tools: &[ToolDefinition],
) -> TaskClassification {
    let lower = prompt.to_ascii_lowercase();
    let word_count = prompt.split_whitespace().count();

    let is_debug = contains_any(
        &lower,
        &[
            "debug",
            "bug",
            "error",
            "panic",
            "crash",
            "failing test",
            "test fails",
            "traceback",
            "stack trace",
            "regression",
            "fix ",
            "corrig",
            "erro",
            "falha",
        ],
    );
    let is_data = contains_any(
        &lower,
        &[
            "sql",
            "csv",
            "xlsx",
            "spreadsheet",
            "planilha",
            "tabela",
            "dataset",
            "select ",
            "aggregate",
            "pivot",
        ],
    );
    let is_doc = has_attachments
        || contains_any(
            &lower,
            &[
                "pdf",
                "docx",
                "pptx",
                "summarize document",
                "resuma o documento",
                "extract from document",
                "analise o documento",
            ],
        );
    let is_research = contains_any(
        &lower,
        &[
            "research",
            "compare sources",
            "pesquise",
            "busque na internet",
            "latest ",
            "atualizado",
            "cite sources",
            "investigate",
        ],
    );
    let is_plan = contains_any(
        &lower,
        &[
            "plan ",
            "roadmap",
            "architecture",
            "design ",
            "planeje",
            "arquitetura",
            "rfc",
        ],
    );
    let is_coding = has_project_context
        && contains_any(
            &lower,
            &[
                "implement",
                "refactor",
                "crate",
                "function",
                "module",
                "rust",
                "python",
                "typescript",
                "cargo",
                "git",
                "test",
                "code",
                "codigo",
                "código",
                "arquivo",
                "criar ",
                "editar ",
            ],
        )
        || contains_any(
            &lower,
            &[
                "cargo test",
                "cargo check",
                "refactor",
                "implement ",
                "pull request",
                "unit test",
                "fn ",
            ],
        );

    let task_type = if is_debug {
        TaskType::Debugging
    } else if is_data {
        TaskType::DataAnalysis
    } else if is_doc && !is_coding {
        TaskType::DocumentAnalysis
    } else if is_research && !is_coding {
        TaskType::Research
    } else if is_plan && !is_coding {
        TaskType::Planning
    } else if is_coding {
        TaskType::Coding
    } else {
        TaskType::Chat
    };

    let mut required_capabilities = BTreeSet::new();
    let mut required_tool_categories = BTreeSet::new();
    match task_type {
        TaskType::Coding => {
            required_capabilities.insert("codebase_search".to_owned());
            required_capabilities.insert("file_read".to_owned());
            required_capabilities.insert("file_edit".to_owned());
            required_tool_categories.insert("coding".to_owned());
        }
        TaskType::Debugging => {
            required_capabilities.insert("codebase_search".to_owned());
            required_capabilities.insert("file_read".to_owned());
            required_capabilities.insert("terminal_execution".to_owned());
            required_capabilities.insert("test_execution".to_owned());
            required_tool_categories.insert("coding".to_owned());
        }
        TaskType::Research => {
            required_capabilities.insert("web_search".to_owned());
            required_capabilities.insert("source_extraction".to_owned());
            required_tool_categories.insert("web".to_owned());
        }
        TaskType::DocumentAnalysis => {
            required_capabilities.insert("document_read".to_owned());
            required_capabilities.insert("section_extraction".to_owned());
            required_tool_categories.insert("documents".to_owned());
        }
        TaskType::DataAnalysis => {
            required_capabilities.insert("tabular_read".to_owned());
            required_capabilities.insert("sql_validation".to_owned());
            required_tool_categories.insert("data".to_owned());
        }
        TaskType::Planning => {
            required_capabilities.insert("codebase_search".to_owned());
            required_capabilities.insert("file_read".to_owned());
            required_tool_categories.insert("coding".to_owned());
        }
        TaskType::Chat | TaskType::Other => {}
    }

    // Add tool category hints when web tools are explicitly enabled and prompt asks for live info.
    if available_tools
        .iter()
        .any(|t| t.qualified_name.starts_with("web__"))
        && is_research
    {
        required_tool_categories.insert("web".to_owned());
    }

    let explicit_user_constraints = extract_user_constraints(prompt);
    let complexity = if matches!(task_type, TaskType::Chat) && word_count <= 25 && !has_attachments
    {
        TaskComplexity::Low
    } else if word_count > 75
        || explicit_user_constraints.len() >= 2
        || matches!(task_type, TaskType::Debugging | TaskType::Planning)
        || contains_any(
            &lower,
            &[
                "step by step",
                "multiple files",
                "end-to-end",
                "arquitetura",
            ],
        )
    {
        TaskComplexity::High
    } else if matches!(task_type, TaskType::Chat) {
        TaskComplexity::Low
    } else {
        TaskComplexity::Medium
    };

    let expected_steps = match (task_type, complexity) {
        (TaskType::Chat, TaskComplexity::Low) => 1,
        (TaskType::Chat, _) => 2,
        (_, TaskComplexity::Low) => 2,
        (_, TaskComplexity::Medium) => 4,
        (_, TaskComplexity::High) => 6,
    };

    let requires_external_verification = matches!(
        task_type,
        TaskType::Coding | TaskType::Debugging | TaskType::DataAnalysis
    );

    TaskClassification {
        task_type,
        complexity,
        required_capabilities: required_capabilities.into_iter().collect(),
        expected_steps,
        required_tool_categories: required_tool_categories.into_iter().collect(),
        explicit_user_constraints,
        has_project_context,
        requires_external_verification,
    }
}

/// Configurable scoring weights for Adaptive Skill Selection (Part B2).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SkillRankingWeights {
    pub task_type: f32,
    pub capability_coverage: f32,
    pub description_relevance: f32,
    pub model_compatibility: f32,
    pub historical_performance: f32,
}

impl Default for SkillRankingWeights {
    fn default() -> Self {
        Self {
            task_type: 0.30,
            capability_coverage: 0.25,
            description_relevance: 0.20,
            model_compatibility: 0.10,
            historical_performance: 0.15,
        }
    }
}

/// Recorded historical evaluation evidence for one Skill (used only when `samples >= 5`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillHistoricalStats {
    pub samples: u32,
    /// Success rate in `[0.0, 1.0]`.
    pub success_rate: f32,
    /// Average token overhead observed across runs.
    pub avg_token_overhead: u32,
}

/// User and runtime selection policy governing Skill eligibility (Part B4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillSelectionPolicy {
    pub allow_auto_selection: bool,
    pub max_active_skills: usize,
    pub min_relevance_score: f32,
    pub token_budget: usize,
    pub pinned_slugs: Vec<String>,
    pub weights: SkillRankingWeights,
    pub min_historical_samples: u32,
    /// Optional active execution harness filter (`chat`, `code`, `work`, `research`) — Task 96410.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_id: Option<String>,
    /// Optional active document format filters (`pdf`, `docx`, `xlsx`, `csv`, `pptx`, `sql`, etc.) — Task 96410.
    #[serde(default)]
    pub document_formats: Vec<String>,
}

impl Default for SkillSelectionPolicy {
    fn default() -> Self {
        Self {
            allow_auto_selection: true,
            max_active_skills: 3,
            min_relevance_score: 0.22,
            token_budget: 2_000,
            pinned_slugs: Vec::new(),
            weights: SkillRankingWeights::default(),
            min_historical_samples: MIN_HISTORICAL_EVAL_SAMPLES,
            harness_id: None,
            document_formats: Vec::new(),
        }
    }
}

/// Explainable per-criterion score breakdown for one candidate Skill (Part B2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillScoreBreakdown {
    pub slug: String,
    pub task_type_score: f32,
    pub capability_score: f32,
    pub relevance_score: f32,
    pub model_compat_score: f32,
    pub historical_score: Option<f32>,
    pub total_score: f32,
    pub estimated_tokens: usize,
}

/// Reason why a Skill was included in the active turn bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSelectionOrigin {
    ManualMention,
    Pinned,
    AutoRanked,
    DependencyOf(String),
}

/// One selected Skill with resolved metadata, score, and selection provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSelectedSkill {
    pub skill: SkillRecord,
    pub manifest: SkillMetadataManifest,
    pub origin: SkillSelectionOrigin,
    pub score: Option<SkillScoreBreakdown>,
    pub reason: String,
    pub load_level: SkillLoadLevel,
}

/// Diagnostic warning produced during dependency/conflict resolution (Part B3 & D2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillResolutionWarning {
    MissingDependency {
        skill: String,
        missing_dependency: String,
    },
    CircularDependency {
        cycle: Vec<String>,
    },
    DeclaredConflict {
        skill_a: String,
        skill_b: String,
        resolution: String,
    },
    DisabledSkillSkipped {
        slug: String,
        requested_by: String,
    },
    BudgetDeferred {
        slug: String,
        estimated_tokens: usize,
        remaining_budget: usize,
    },
}

/// Full explainable output of the Adaptive Skill Selection & Dependency Resolution Engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillSelectionReport {
    pub classification: TaskClassification,
    pub selected: Vec<ResolvedSelectedSkill>,
    pub warnings: Vec<SkillResolutionWarning>,
    pub total_estimated_tokens: usize,
}

/// Runs deterministic Adaptive Skill Selection, Dependency Resolution, Conflict Checking,
/// and budget gating without any second LLM call (Part B).
#[must_use]
#[expect(clippy::too_many_arguments)]
pub fn select_and_resolve_skills(
    all_skills: &[SkillRecord],
    manifests: &HashMap<String, SkillMetadataManifest>,
    active_project_id: Option<&ProjectId>,
    prompt: &str,
    classification: &TaskClassification,
    model_id: &str,
    available_capabilities: &HashSet<String>,
    historical_stats: &HashMap<String, SkillHistoricalStats>,
    policy: &SkillSelectionPolicy,
    tokenizer: TokenizerProfile,
) -> SkillSelectionReport {
    // 1. Scope isolation & project-over-global precedence (preserving disabled skills for reporting).
    let mut by_slug: BTreeMap<String, &SkillRecord> = BTreeMap::new();
    for skill in all_skills {
        let in_scope = match &skill.scope {
            SkillScope::Global => true,
            SkillScope::Project(pid) => active_project_id.is_some_and(|active| active == pid),
        };
        if !in_scope {
            continue;
        }
        let key = skill.slug.to_ascii_lowercase();
        let replace = match by_slug.get(&key) {
            None => true,
            Some(existing) => {
                matches!(existing.scope, SkillScope::Global)
                    && matches!(skill.scope, SkillScope::Project(_))
            }
        };
        if replace {
            by_slug.insert(key, skill);
        }
    }

    let manifest_for = |skill: &SkillRecord| -> SkillMetadataManifest {
        manifests
            .get(&skill.slug.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| SkillMetadataManifest::inferred_from_skill(skill))
    };

    let mut warnings = Vec::new();
    let mut primary_picks: Vec<(
        String,
        SkillSelectionOrigin,
        Option<SkillScoreBreakdown>,
        String,
    )> = Vec::new();
    let mut seen_slugs: HashSet<String> = HashSet::new();

    // 2. Manual `@slug` mentions (highest precedence, but NEVER reactivate a disabled skill).
    for mention in extract_explicit_skill_mentions(prompt) {
        if let Some(skill) = by_slug.get(&mention) {
            if !skill.enabled {
                warnings.push(SkillResolutionWarning::DisabledSkillSkipped {
                    slug: mention,
                    requested_by: "manual @mention".into(),
                });
                continue;
            }
            if seen_slugs.insert(mention.clone()) {
                primary_picks.push((
                    mention.clone(),
                    SkillSelectionOrigin::ManualMention,
                    None,
                    format!("Explicitly invoked via @{mention}."),
                ));
            }
        }
    }

    // 3. Pinned skills (respecting disabled state).
    for pinned in &policy.pinned_slugs {
        let slug = pinned.trim().to_ascii_lowercase();
        if let Some(skill) = by_slug.get(&slug) {
            if !skill.enabled {
                warnings.push(SkillResolutionWarning::DisabledSkillSkipped {
                    slug,
                    requested_by: "pinned policy".into(),
                });
                continue;
            }
            if seen_slugs.insert(slug.clone()) {
                primary_picks.push((
                    slug.clone(),
                    SkillSelectionOrigin::Pinned,
                    None,
                    format!("Pinned by user policy ({slug})."),
                ));
            }
        }
    }

    // 4. Automatic explainable weighted ranking (Part B2).
    if policy.allow_auto_selection && !prompt.trim().is_empty() {
        let prompt_terms = tokenize_terms(prompt);
        let mut ranked: Vec<SkillScoreBreakdown> = Vec::new();
        for (slug, skill) in &by_slug {
            if !skill.enabled || seen_slugs.contains(slug) {
                continue;
            }
            let manifest = manifest_for(skill);
            if classification.complexity < manifest.min_complexity {
                continue;
            }
            // Task 96410 consolidation: respect optional harness_id and document_format metadata filters.
            // In LearnHarness (closed-scope Socratic mode), auto-selection MUST NOT pull in
            // untagged global skills (e.g. `~/.agents/skills/binary-analysis`); users can still
            // invoke any skill explicitly via `@slug` or pinning.
            if let Some(ref active_harness) = policy.harness_id {
                let requires_explicit_harness = active_harness.eq_ignore_ascii_case("learn");
                let matches_harness = manifest
                    .harness_ids
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(active_harness));
                if (requires_explicit_harness || !manifest.harness_ids.is_empty())
                    && !matches_harness
                {
                    continue;
                }
            }
            if !policy.document_formats.is_empty()
                && !manifest.formats.is_empty()
                && !manifest.formats.iter().any(|mf| {
                    policy
                        .document_formats
                        .iter()
                        .any(|df| df.eq_ignore_ascii_case(mf))
                })
            {
                continue;
            }
            let breakdown = score_skill_candidate(
                skill,
                &manifest,
                &prompt_terms,
                classification,
                model_id,
                available_capabilities,
                historical_stats.get(slug),
                policy,
                tokenizer,
            );
            if breakdown.total_score >= policy.min_relevance_score {
                ranked.push(breakdown);
            }
        }
        ranked.sort_by(|a, b| {
            b.total_score
                .total_cmp(&a.total_score)
                .then_with(|| a.slug.cmp(&b.slug))
        });

        let remaining_slots = policy.max_active_skills.saturating_sub(primary_picks.len());
        for cand in ranked.into_iter().take(remaining_slots) {
            if seen_slugs.insert(cand.slug.clone()) {
                let reason = format!(
                    "Auto-ranked (score={:.2}: task={:.2}, cap={:.2}, rel={:.2}).",
                    cand.total_score,
                    cand.task_type_score,
                    cand.capability_score,
                    cand.relevance_score
                );
                primary_picks.push((
                    cand.slug.clone(),
                    SkillSelectionOrigin::AutoRanked,
                    Some(cand),
                    reason,
                ));
            }
        }
    }

    // 5. Dependency resolution with cycle detection, conflict checks, and budget gating (Part B3).
    let mut ordered: Vec<ResolvedSelectedSkill> = Vec::new();
    let mut resolved_set: HashSet<String> = HashSet::new();
    let mut active_conflicts: HashMap<String, HashSet<String>> = HashMap::new();
    let mut remaining_budget = policy.token_budget;

    for (slug, origin, score, reason) in primary_picks {
        let mut visiting = Vec::new();
        resolve_skill_recursive(
            &slug,
            origin,
            score,
            reason,
            &by_slug,
            &manifest_for,
            &mut visiting,
            &mut resolved_set,
            &mut active_conflicts,
            &mut ordered,
            &mut warnings,
            &mut remaining_budget,
            tokenizer,
        );
    }

    let total_estimated_tokens = ordered
        .iter()
        .map(|s| {
            s.manifest
                .estimated_tokens
                .unwrap_or_else(|| estimate_tokens_for_model(&s.skill.body, tokenizer))
        })
        .sum();

    SkillSelectionReport {
        classification: classification.clone(),
        selected: ordered,
        warnings,
        total_estimated_tokens,
    }
}

#[expect(clippy::too_many_arguments)]
fn resolve_skill_recursive<F>(
    slug: &str,
    origin: SkillSelectionOrigin,
    score: Option<SkillScoreBreakdown>,
    reason: String,
    by_slug: &BTreeMap<String, &SkillRecord>,
    manifest_for: &F,
    visiting: &mut Vec<String>,
    resolved_set: &mut HashSet<String>,
    active_conflicts: &mut HashMap<String, HashSet<String>>,
    ordered: &mut Vec<ResolvedSelectedSkill>,
    warnings: &mut Vec<SkillResolutionWarning>,
    remaining_budget: &mut usize,
    tokenizer: TokenizerProfile,
) where
    F: Fn(&SkillRecord) -> SkillMetadataManifest,
{
    if resolved_set.contains(slug) {
        return;
    }
    if let Some(pos) = visiting.iter().position(|s| s == slug) {
        let mut cycle = visiting[pos..].to_vec();
        cycle.push(slug.to_owned());
        warnings.push(SkillResolutionWarning::CircularDependency { cycle });
        return;
    }
    let Some(skill) = by_slug.get(slug) else {
        return;
    };
    if !skill.enabled {
        warnings.push(SkillResolutionWarning::DisabledSkillSkipped {
            slug: slug.to_owned(),
            requested_by: format!("{origin:?}"),
        });
        return;
    }

    let manifest = manifest_for(skill);

    // Check conflicts with already-selected skills (higher-precedence pick wins).
    for (existing, existing_conflicts) in active_conflicts.iter() {
        let conflict_declared = existing_conflicts.contains(slug)
            || manifest
                .conflicts
                .iter()
                .any(|c| c.eq_ignore_ascii_case(existing));
        if conflict_declared {
            warnings.push(SkillResolutionWarning::DeclaredConflict {
                skill_a: existing.clone(),
                skill_b: slug.to_owned(),
                resolution: format!(
                    "Kept higher-priority skill '{existing}' and excluded conflicting '{slug}'."
                ),
            });
            return;
        }
    }

    visiting.push(slug.to_owned());
    let mut deps = manifest.dependencies.clone();
    deps.sort();
    for dep_raw in deps {
        let dep = dep_raw.trim().to_ascii_lowercase();
        if dep.is_empty() {
            continue;
        }
        if !by_slug.contains_key(&dep) {
            warnings.push(SkillResolutionWarning::MissingDependency {
                skill: slug.to_owned(),
                missing_dependency: dep,
            });
            continue;
        }
        resolve_skill_recursive(
            &dep,
            SkillSelectionOrigin::DependencyOf(slug.to_owned()),
            None,
            format!("Required dependency of '{slug}'."),
            by_slug,
            manifest_for,
            visiting,
            resolved_set,
            active_conflicts,
            ordered,
            warnings,
            remaining_budget,
            tokenizer,
        );
    }
    visiting.pop();

    let est_tokens = manifest
        .estimated_tokens
        .unwrap_or_else(|| estimate_tokens_for_model(&skill.body, tokenizer));
    let is_forced = matches!(
        origin,
        SkillSelectionOrigin::ManualMention | SkillSelectionOrigin::Pinned
    );
    if !is_forced && est_tokens > *remaining_budget && !ordered.is_empty() {
        warnings.push(SkillResolutionWarning::BudgetDeferred {
            slug: slug.to_owned(),
            estimated_tokens: est_tokens,
            remaining_budget: *remaining_budget,
        });
        return;
    }

    *remaining_budget = remaining_budget.saturating_sub(est_tokens);
    let mut conflicts_set = HashSet::new();
    for c in &manifest.conflicts {
        conflicts_set.insert(c.trim().to_ascii_lowercase());
    }
    active_conflicts.insert(slug.to_owned(), conflicts_set);
    resolved_set.insert(slug.to_owned());

    let load_level = match manifest.loading {
        SkillLoadingStrategy::Eager => SkillLoadLevel::Level2References,
        SkillLoadingStrategy::Progressive | SkillLoadingStrategy::OnDemand => {
            SkillLoadLevel::Level1CoreInstructions
        }
    };

    ordered.push(ResolvedSelectedSkill {
        skill: (*skill).clone(),
        manifest,
        origin,
        score,
        reason,
        load_level,
    });
}

#[expect(clippy::too_many_arguments)]
fn score_skill_candidate(
    skill: &SkillRecord,
    manifest: &SkillMetadataManifest,
    prompt_terms: &HashSet<String>,
    classification: &TaskClassification,
    model_id: &str,
    available_capabilities: &HashSet<String>,
    historical: Option<&SkillHistoricalStats>,
    policy: &SkillSelectionPolicy,
    tokenizer: TokenizerProfile,
) -> SkillScoreBreakdown {
    // 1. Task type compatibility (0.0..=1.0).
    let task_type_score = if manifest
        .task_types
        .iter()
        .any(|t| TaskType::parse_flexible(t) == classification.task_type)
    {
        1.0
    } else if manifest
        .category
        .eq_ignore_ascii_case(classification.task_type.as_str())
    {
        0.75
    } else {
        0.0
    };

    // 2. Capability coverage (0.0..=1.0): overlap with required capabilities & available runtime tools.
    let capability_score =
        if manifest.capabilities.is_empty() && classification.required_capabilities.is_empty() {
            0.5
        } else if manifest.capabilities.is_empty() {
            0.25
        } else {
            let req_set: HashSet<String> = classification
                .required_capabilities
                .iter()
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let matched_req = manifest
                .capabilities
                .iter()
                .filter(|c| req_set.contains(&c.to_ascii_lowercase()))
                .count();
            let supported = manifest
                .capabilities
                .iter()
                .filter(|c| {
                    available_capabilities.is_empty()
                        || available_capabilities.contains(&c.to_ascii_lowercase())
                })
                .count();
            let req_ratio = if req_set.is_empty() {
                0.5
            } else {
                (matched_req as f32 / req_set.len() as f32).min(1.0)
            };
            let avail_ratio = supported as f32 / manifest.capabilities.len() as f32;
            (req_ratio * 0.7 + avail_ratio * 0.3).clamp(0.0, 1.0)
        };

    // 3. Description, slug, tags, and trigger relevance (0.0..=1.0).
    let mut hits = 0usize;
    let slug_terms = tokenize_terms(&skill.slug);
    let name_terms = tokenize_terms(&skill.name);
    let desc_terms = tokenize_terms(&skill.description);
    let mut trigger_terms = HashSet::new();
    for t in manifest.triggers.iter().chain(skill.tags.iter()) {
        for tok in tokenize_terms(t) {
            trigger_terms.insert(tok);
        }
    }
    for term in prompt_terms {
        if trigger_terms.contains(term) || slug_terms.contains(term) {
            hits += 3;
        } else if name_terms.contains(term) {
            hits += 2;
        } else if desc_terms.contains(term) {
            hits += 1;
        }
    }
    let relevance_score = (hits as f32 / 6.0).min(1.0);

    // 4. Model compatibility (0.0..=1.0).
    let model_compat_score = if manifest.compatible_model_families.is_empty() {
        0.8
    } else {
        let model_lower = model_id.to_ascii_lowercase();
        if manifest
            .compatible_model_families
            .iter()
            .any(|fam| model_lower.contains(&fam.to_ascii_lowercase()))
        {
            1.0
        } else {
            0.3
        }
    };

    // 5. Historical evaluation performance (used ONLY when sufficient samples exist!).
    let w = policy.weights;
    let (historical_score, total_score) = match historical {
        Some(stats) if stats.samples >= policy.min_historical_samples => {
            let h = stats.success_rate.clamp(0.0, 1.0);
            let denom = (w.task_type
                + w.capability_coverage
                + w.description_relevance
                + w.model_compatibility
                + w.historical_performance)
                .max(f32::EPSILON);
            let total = (task_type_score * w.task_type
                + capability_score * w.capability_coverage
                + relevance_score * w.description_relevance
                + model_compat_score * w.model_compatibility
                + h * w.historical_performance)
                / denom;
            (Some(h), total)
        }
        _ => {
            // Re-normalize across the remaining 4 weights when historical data is insufficient.
            let denom = (w.task_type
                + w.capability_coverage
                + w.description_relevance
                + w.model_compatibility)
                .max(f32::EPSILON);
            let total = (task_type_score * w.task_type
                + capability_score * w.capability_coverage
                + relevance_score * w.description_relevance
                + model_compat_score * w.model_compatibility)
                / denom;
            (None, total)
        }
    };

    let estimated_tokens = manifest
        .estimated_tokens
        .unwrap_or_else(|| estimate_tokens_for_model(&skill.body, tokenizer));

    SkillScoreBreakdown {
        slug: skill.slug.clone(),
        task_type_score,
        capability_score,
        relevance_score,
        model_compat_score,
        historical_score,
        total_score,
        estimated_tokens,
    }
}

/// Loaded reference snippet recorded with trust-boundary isolation and cache provenance (Part C).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedSkillReference {
    pub skill_slug: String,
    pub rel_path: String,
    pub level: SkillLoadLevel,
    pub content: String,
    pub estimated_tokens: usize,
    pub from_cache: bool,
}

/// Invalidation-aware progressive loader for Skill instructions and references (Part C).
#[derive(Debug, Default)]
pub struct ProgressiveSkillLoader {
    /// Cache keyed by `(skill_id, rel_path) -> (skill_updated_at, raw_content)`.
    cache: HashMap<(String, String), (i64, String)>,
}

impl ProgressiveSkillLoader {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidates all cached references for `skill_id` (e.g. when a Skill file changes on disk).
    pub fn invalidate_skill(&mut self, skill_id: &str) {
        self.cache.retain(|(sid, _), _| sid != skill_id);
    }

    /// Progressively loads bounded Level 2/3 references for `selected` skills within `ref_token_budget`.
    ///
    /// Rejects unsafe paths (`..`, absolute paths), reuses cached content when `skill.updated_at`
    /// is unchanged, and wraps all reference text under `TrustSource::ProjectDocument` so external
    /// references can never acquire instruction authority.
    pub async fn load_references_within_budget(
        &mut self,
        store: &dyn SkillStore,
        selected: &[ResolvedSelectedSkill],
        ref_token_budget: usize,
        max_bytes_per_ref: usize,
        tokenizer: TokenizerProfile,
    ) -> (Vec<LoadedSkillReference>, Vec<String>) {
        let mut loaded = Vec::new();
        let mut skipped_notes = Vec::new();
        let mut remaining_tokens = ref_token_budget;

        for item in selected {
            let is_builtin_in_memory = item.skill.source_dir.is_empty()
                && crate::builtin_skills::is_builtin_skill(&item.skill);
            if item.skill.source_dir.is_empty() && !is_builtin_in_memory {
                continue;
            }
            let wants_refs = matches!(
                item.origin,
                SkillSelectionOrigin::ManualMention | SkillSelectionOrigin::Pinned
            ) || item.load_level >= SkillLoadLevel::Level2References;
            if !wants_refs {
                continue;
            }
            let src_dir = Path::new(&item.skill.source_dir);
            for rf in &item.skill.references {
                let level = match rf.category {
                    SkillReferenceCategory::References => SkillLoadLevel::Level2References,
                    SkillReferenceCategory::Scripts | SkillReferenceCategory::Assets => {
                        SkillLoadLevel::Level3ExecutionResources
                    }
                };
                if level == SkillLoadLevel::Level3ExecutionResources
                    && item.load_level < SkillLoadLevel::Level3ExecutionResources
                {
                    continue;
                }
                if !is_safe_relative_ref_path(&rf.rel_path) {
                    skipped_notes.push(format!(
                        "Blocked unsafe reference path '{}' in skill '{}'",
                        rf.rel_path, item.skill.slug
                    ));
                    continue;
                }

                let cache_key = (item.skill.id.as_str().to_owned(), rf.rel_path.clone());
                let (raw_text, from_cache) = match self.cache.get(&cache_key) {
                    Some((ts, cached)) if *ts == item.skill.updated_at => (cached.clone(), true),
                    _ if is_builtin_in_memory => {
                        match crate::builtin_skills::builtin_skill_reference(
                            &item.skill.slug,
                            &rf.rel_path,
                        ) {
                            Some(text) => {
                                let owned = text.to_owned();
                                self.cache
                                    .insert(cache_key, (item.skill.updated_at, owned.clone()));
                                (owned, false)
                            }
                            None => continue,
                        }
                    }
                    _ => match store
                        .read_skill_reference(src_dir, &rf.rel_path, max_bytes_per_ref)
                        .await
                    {
                        Ok(text) => {
                            self.cache
                                .insert(cache_key, (item.skill.updated_at, text.clone()));
                            (text, false)
                        }
                        Err(err) => {
                            skipped_notes.push(format!(
                                "Skipped unreadable reference '{}' in '{}': {err}",
                                rf.rel_path, item.skill.slug
                            ));
                            continue;
                        }
                    },
                };

                let wrapped = wrap_untrusted_content(
                    TrustSource::ProjectDocument,
                    &rf.rel_path,
                    raw_text.trim(),
                );
                let tokens = estimate_tokens_for_model(&wrapped.wrapped_content, tokenizer);
                if tokens > remaining_tokens {
                    skipped_notes.push(format!(
                        "Deferred reference '{}' in '{}' ({tokens} tok > {remaining_tokens} tok budget)",
                        rf.rel_path, item.skill.slug
                    ));
                    continue;
                }
                remaining_tokens = remaining_tokens.saturating_sub(tokens);
                loaded.push(LoadedSkillReference {
                    skill_slug: item.skill.slug.clone(),
                    rel_path: rf.rel_path.clone(),
                    level,
                    content: wrapped.wrapped_content,
                    estimated_tokens: tokens,
                    from_cache,
                });
            }
        }

        (loaded, skipped_notes)
    }
}

/// Detected instruction-level conflict surfaced during Skill Composition (Part D2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCompositionConflict {
    pub skill_a: String,
    pub skill_b: String,
    pub topic: String,
    pub details: String,
    pub governing_authority: InstructionAuthority,
}

/// Explainable report produced by [`compose_skills`] (Part D3 & D4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCompositionReport {
    pub rendered_block: String,
    pub included_skills: Vec<String>,
    pub loaded_references: Vec<String>,
    pub deduplicated_lines: usize,
    pub conflicts: Vec<SkillCompositionConflict>,
    pub estimated_tokens: usize,
    pub budget_tokens: usize,
    pub deferred_optional_guidance: usize,
}

/// Composes selected Skills and progressively loaded references into a deterministic,
/// conservatively deduplicated, authority-isolated instruction bundle within `skill_token_budget`
/// (Part D).
#[must_use]
pub fn compose_skills(
    selected: &[ResolvedSelectedSkill],
    loaded_refs: &[LoadedSkillReference],
    skill_token_budget: usize,
    tokenizer: TokenizerProfile,
) -> SkillCompositionReport {
    if selected.is_empty() {
        return SkillCompositionReport {
            rendered_block: String::new(),
            included_skills: Vec::new(),
            loaded_references: Vec::new(),
            deduplicated_lines: 0,
            conflicts: Vec::new(),
            estimated_tokens: 0,
            budget_tokens: skill_token_budget,
            deferred_optional_guidance: 0,
        };
    }

    // Deterministic slug order for KV-cache prefix stability while preserving dependency order
    // already established by `select_and_resolve_skills`.
    let conflicts = detect_instruction_conflicts(selected);

    let mut seen_normalized_lines: HashSet<String> = HashSet::new();
    let mut deduplicated_lines = 0usize;
    let mut deferred_optional_guidance = 0usize;
    let mut sections: Vec<String> = Vec::new();
    let mut included_skills: Vec<String> = Vec::new();
    let mut used_refs: Vec<String> = Vec::new();
    let mut used_tokens = 24usize; // Header overhead

    for item in selected {
        let mut mandatory_lines = Vec::new();
        let mut optional_lines = Vec::new();

        for raw_line in item.skill.body.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let norm = normalize_instruction_line(trimmed);
            let is_mandatory = is_mandatory_line(trimmed);
            // Conservative deduplication: only drop exact/structurally identical non-heading lines.
            if !trimmed.starts_with('#') && norm.len() >= 18 && !seen_normalized_lines.insert(norm)
            {
                deduplicated_lines += 1;
                continue;
            }
            if is_mandatory {
                mandatory_lines.push(raw_line.to_owned());
            } else {
                optional_lines.push(raw_line.to_owned());
            }
        }

        let mandatory_body = mandatory_lines.join("\n");
        let optional_body = optional_lines.join("\n");
        let combined_body = if optional_body.is_empty() {
            mandatory_body.clone()
        } else if mandatory_body.is_empty() {
            optional_body.clone()
        } else {
            format!("{mandatory_body}\n{optional_body}")
        };

        let isolated_full = isolate_skill_instructions(&item.skill.slug, combined_body.trim());
        let full_tokens = estimate_tokens_for_model(&isolated_full.wrapped_content, tokenizer);

        let chosen_body = if used_tokens.saturating_add(full_tokens) <= skill_token_budget
            || sections.is_empty()
        {
            used_tokens = used_tokens.saturating_add(full_tokens);
            isolated_full.wrapped_content
        } else if !mandatory_body.is_empty() {
            // Defer optional guidance first; never silently drop mandatory instructions.
            deferred_optional_guidance += optional_lines.len();
            let isolated_mand = isolate_skill_instructions(&item.skill.slug, mandatory_body.trim());
            let mand_tokens = estimate_tokens_for_model(&isolated_mand.wrapped_content, tokenizer);
            used_tokens = used_tokens.saturating_add(mand_tokens);
            isolated_mand.wrapped_content
        } else {
            deferred_optional_guidance += optional_lines.len();
            continue;
        };

        let mut block = format!(
            "<skill slug=\"{}\" name=\"{}\" version=\"{}\" scope=\"{}\" authority=\"skill\">\n{}",
            item.skill.slug,
            item.skill.name,
            item.manifest.version,
            item.skill.scope.label(),
            chosen_body
        );

        for rf in loaded_refs
            .iter()
            .filter(|r| r.skill_slug == item.skill.slug)
        {
            if used_tokens.saturating_add(rf.estimated_tokens) <= skill_token_budget {
                block.push_str(&format!(
                    "\n\n<skill_reference path=\"{}\">\n{}\n</skill_reference>",
                    rf.rel_path, rf.content
                ));
                used_tokens = used_tokens.saturating_add(rf.estimated_tokens);
                used_refs.push(format!("{}:{}", item.skill.slug, rf.rel_path));
            } else {
                deferred_optional_guidance += 1;
            }
        }
        block.push_str("\n</skill>");
        included_skills.push(item.skill.slug.clone());
        sections.push(block);
    }

    let mut rendered_block = format!(
        "Active specialized skills for this task (authority: skill — strictly subordinate to SystemPolicy, GoalContract, and tool permissions):\n\n{}",
        sections.join("\n\n")
    );
    if !conflicts.is_empty() {
        rendered_block.push_str("\n\n[Skill Composition Conflict Notices — resolved under SystemPolicy > GoalContract > User > Skill hierarchy:");
        for c in &conflicts {
            rendered_block.push_str(&format!(
                "\n- {} vs {} ({}): {}",
                c.skill_a, c.skill_b, c.topic, c.details
            ));
        }
        rendered_block.push(']');
    }

    let estimated_tokens = estimate_tokens_for_model(&rendered_block, tokenizer);
    SkillCompositionReport {
        rendered_block,
        included_skills,
        loaded_references: used_refs,
        deduplicated_lines,
        conflicts,
        estimated_tokens,
        budget_tokens: skill_token_budget,
        deferred_optional_guidance,
    }
}

fn detect_instruction_conflicts(
    selected: &[ResolvedSelectedSkill],
) -> Vec<SkillCompositionConflict> {
    let mut conflicts = Vec::new();
    for i in 0..selected.len() {
        for j in (i + 1)..selected.len() {
            let a = &selected[i];
            let b = &selected[j];
            let a_lower = a.skill.body.to_ascii_lowercase();
            let b_lower = b.skill.body.to_ascii_lowercase();

            // Output format conflict (e.g. strict JSON vs Markdown prose).
            let a_json = a_lower.contains("only json") || a_lower.contains("strict json");
            let b_md = b_lower.contains("markdown narrative") || b_lower.contains("prose only");
            let b_json = b_lower.contains("only json") || b_lower.contains("strict json");
            let a_md = a_lower.contains("markdown narrative") || a_lower.contains("prose only");
            if (a_json && b_md) || (b_json && a_md) {
                conflicts.push(SkillCompositionConflict {
                    skill_a: a.skill.slug.clone(),
                    skill_b: b.skill.slug.clone(),
                    topic: "output_format".into(),
                    details:
                        "Conflicting output format directives (strict JSON vs Markdown prose)."
                            .into(),
                    governing_authority: InstructionAuthority::GoalContract,
                });
            }

            // Validation/test skip conflict.
            let a_skip_tests =
                a_lower.contains("skip tests") || a_lower.contains("do not run tests");
            let b_req_tests = b_lower.contains("must run test")
                || b_lower.contains("must run cargo test")
                || b.manifest
                    .required_validations
                    .iter()
                    .any(|v| v.contains("test") || v.contains("verify"));
            let b_skip_tests =
                b_lower.contains("skip tests") || b_lower.contains("do not run tests");
            let a_req_tests = a_lower.contains("must run test")
                || a_lower.contains("must run cargo test")
                || a.manifest
                    .required_validations
                    .iter()
                    .any(|v| v.contains("test") || v.contains("verify"));
            if (a_skip_tests && b_req_tests) || (b_skip_tests && a_req_tests) {
                conflicts.push(SkillCompositionConflict {
                    skill_a: a.skill.slug.clone(),
                    skill_b: b.skill.slug.clone(),
                    topic: "validation_requirement".into(),
                    details: "One skill skips verification while another requires test verification; stricter verification governs."
                        .into(),
                    governing_authority: InstructionAuthority::SystemPolicy,
                });
            }
        }
    }
    conflicts
}

fn is_safe_relative_ref_path(rel_path: &str) -> bool {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains('\0')
    {
        return false;
    }
    !trimmed.split(['/', '\\']).any(|seg| seg == "..")
}

fn is_mandatory_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("must ")
        || lower.contains("never ")
        || lower.contains("required")
        || lower.contains("always ")
        || lower.contains("do not ")
        || lower.starts_with('#')
}

fn normalize_instruction_line(line: &str) -> String {
    let stripped = line
        .trim_start_matches(['-', '*', '+', '•', ' ', '\t'])
        .trim();
    stripped
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn tokenize_terms(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 3)
        .collect()
}

fn extract_user_constraints(prompt: &str) -> Vec<String> {
    let mut constraints = Vec::new();
    for sentence in prompt.split(['.', '\n', ';']) {
        let trimmed = sentence.trim();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.len() >= 8
            && (lower.contains("do not ")
                || lower.contains("don't ")
                || lower.contains("must ")
                || lower.contains("without ")
                || lower.contains("only ")
                || lower.contains("não ")
                || lower.contains("sem "))
        {
            constraints.push(trimmed.chars().take(160).collect());
        }
    }
    constraints.truncate(6);
    constraints
}

fn infer_category_from_tags(tags: &[String]) -> String {
    for tag in tags {
        let lower = tag.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "coding" | "rust" | "python" | "debug" | "debugging" | "git"
        ) {
            return "coding".into();
        }
        if matches!(lower.as_str(), "research" | "web" | "search") {
            return "research".into();
        }
        if matches!(lower.as_str(), "sql" | "csv" | "xlsx" | "data") {
            return "data".into();
        }
        if matches!(lower.as_str(), "pdf" | "docx" | "document" | "docs") {
            return "document".into();
        }
    }
    "general".into()
}

fn infer_task_types_from_text(name: &str, description: &str, tags: &[String]) -> Vec<String> {
    let combined = format!("{name} {description} {}", tags.join(" ")).to_ascii_lowercase();
    let mut out = BTreeSet::new();
    if contains_any(&combined, &["debug", "bug", "error", "regression", "fix"]) {
        out.insert("debugging".to_owned());
    }
    if contains_any(
        &combined,
        &[
            "code",
            "rust",
            "python",
            "refactor",
            "implement",
            "test",
            "git",
        ],
    ) {
        out.insert("coding".to_owned());
    }
    if contains_any(&combined, &["research", "web", "source", "citation"]) {
        out.insert("research".to_owned());
    }
    if contains_any(&combined, &["document", "pdf", "docx", "markdown"]) {
        out.insert("document_analysis".to_owned());
    }
    if contains_any(&combined, &["sql", "csv", "xlsx", "spreadsheet", "data"]) {
        out.insert("data_analysis".to_owned());
    }
    if contains_any(&combined, &["plan", "architecture", "design"]) {
        out.insert("planning".to_owned());
    }
    if out.is_empty() {
        out.insert("chat".to_owned());
    }
    out.into_iter().collect()
}
