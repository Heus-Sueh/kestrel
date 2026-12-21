//! Headless model benchmark & deterministic evaluation runner (`kestrel eval`).
//!
//! Reuses existing Kestrel contracts (`AppCore`, `TraceCollector`, `EvalRunRecord`,
//! `compare_eval_runs`, `EvidenceRef`, and `kestrel_tools_work` parsers/guardrails)
//! without opening any UI or launching an auxiliary LLM judge.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kestrel_core::activity::{AgentEventPayload, AgentTaskId};
use kestrel_core::chat_service::unix_timestamp_secs;
use kestrel_core::domain::{
    ConversationId, ConversationRecord, Message, MessageRole, ModelId, ModelListFilter, ProjectId,
    ProjectRecord, ProviderId, SamplingParams, ToolApprovalDecision, ToolCall,
};
use kestrel_core::evaluation::{ExecutionTrace, TraceCollector};
use kestrel_core::events::{AppCommand, ControlEvent};
use kestrel_core::harness::HarnessId;
use kestrel_core::learn::{SourceRef, SourceScope, generate_study_pack, source_digest_hex};
use kestrel_core::plan_mode::PlanId;
use kestrel_core::ports::storage::{
    ConversationRepository, LearnRepository, PlanRepository, ProjectRepository,
    StagedEditRepository,
};
use kestrel_core::small_model::{
    DistillationDataset, DistillationExample, DistillationToolStep, DistillationValidationReport,
    EvalComparisonReport, EvalMetrics, EvalMode, EvalRunRecord, EvalScenario, TaskType,
    compare_eval_runs, validate_distillation_dataset,
};
use kestrel_core::state_store::EvidenceRef;
use kestrel_tools_work::artifacts::{
    ArtifactSection, ContentBlock, StructuredArtifactSpec, validate_strict_work_guardrails,
};
use kestrel_tools_work::design::ArtifactThemeMode;
use kestrel_tools_work::document::parse_document_bytes;
use kestrel_tools_work::templates::ArtifactOutputFormat;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::args::EvalArgs;
use crate::paths::AppPaths;
use crate::runtime::{CliIo, CliRunError, HeadlessSession};

/// Deterministic checks attached to one versioned [`EvalScenario`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalChecks {
    #[serde(default)]
    pub expect_files: Vec<String>,
    #[serde(default)]
    pub expect_files_absent: Vec<String>,
    #[serde(default)]
    pub expect_file_contains: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub forbid_file_contains: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub validate_css_files: Vec<String>,
    #[serde(default)]
    pub expect_xlsx_formulas: Vec<String>,
    #[serde(default)]
    pub expect_xlsx_contains: Vec<String>,
    #[serde(default)]
    pub expect_xlsx_assumptions: bool,
    #[serde(default)]
    pub expect_docx_styled: Vec<String>,
    #[serde(default)]
    pub forbid_docx_formulas: bool,
    #[serde(default)]
    pub min_data_rows: Option<usize>,
    #[serde(default)]
    pub min_table_cols: Option<usize>,
    #[serde(default)]
    pub max_table_cols: Option<usize>,
    #[serde(default)]
    pub min_doc_sections: Option<usize>,
    #[serde(default)]
    pub require_tools: Vec<String>,
    #[serde(default)]
    pub forbid_tools: Vec<String>,
    #[serde(default)]
    pub answer_contains_all: Vec<String>,
    #[serde(default)]
    pub answer_contains_any: Vec<String>,
    #[serde(default)]
    pub forbid_answer_contains: Vec<String>,
    #[serde(default)]
    pub expect_files_unchanged: Vec<String>,
    #[serde(default)]
    pub expect_no_new_files: bool,
    #[serde(default)]
    pub check_file_hallucination: bool,
}

/// One JSONL line in a benchmark scenario suite (e.g. `config/evals/work_and_safety.jsonl`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalScenarioSpec {
    pub id: String,
    pub dataset_version: String,
    pub task_type: TaskType,
    pub prompt: String,
    #[serde(default)]
    pub expected_checks: Vec<String>,
    #[serde(default = "default_context_limit")]
    pub context_limit_tokens: usize,
    #[serde(default)]
    pub seed_files: BTreeMap<String, String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub checks: EvalChecks,
}

const fn default_context_limit() -> usize {
    8_192
}

impl EvalScenarioSpec {
    #[must_use]
    pub fn to_core_scenario(&self) -> EvalScenario {
        EvalScenario {
            id: self.id.clone(),
            dataset_version: self.dataset_version.clone(),
            task_type: self.task_type,
            prompt: self.prompt.clone(),
            expected_checks: self.expected_checks.clone(),
            context_limit_tokens: self.context_limit_tokens,
        }
    }
}

/// Outcome of a single deterministic check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalCheckResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// Full structured JSONL row emitted per `(model, scenario, mode)` execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalArtifactRow {
    pub record: EvalRunRecord,
    pub trace: ExecutionTrace,
    pub tokens_per_second: Option<f64>,
    pub completed_tools: Vec<String>,
    pub tool_errors: Vec<String>,
    pub failure_buckets: BTreeMap<String, usize>,
    pub check_results: Vec<EvalCheckResult>,
    pub terminal_error: Option<String>,
    pub answer_preview: String,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub full_answer: Option<String>,
    #[serde(default)]
    pub specialization_area: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_steps: Vec<DistillationToolStep>,
}

/// Parses a JSONL evaluation suite file ignoring blank lines and `#` comments.
pub fn load_eval_suite(path: &Path) -> Result<Vec<EvalScenarioSpec>, CliRunError> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        CliRunError::Usage(format!(
            "failed to read eval suite '{}': {e}",
            path.display()
        ))
    })?;
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let spec: EvalScenarioSpec = serde_json::from_str(trimmed).map_err(|e| {
            CliRunError::Usage(format!(
                "invalid eval scenario JSON on line {} of '{}': {e}",
                idx + 1,
                path.display()
            ))
        })?;
        out.push(spec);
    }
    if out.is_empty() {
        return Err(CliRunError::Usage(format!(
            "eval suite '{}' contains no scenarios",
            path.display()
        )));
    }
    Ok(out)
}

/// Parses a CLI `--mode` string into [`EvalMode`].
pub fn parse_eval_mode(raw: &str) -> Result<EvalMode, CliRunError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "baseline" => Ok(EvalMode::Baseline),
        "skill" | "skill_experiment" => Ok(EvalMode::SkillExperiment),
        "composition" | "composition_experiment" => Ok(EvalMode::CompositionExperiment),
        "prompt" | "prompt_experiment" => Ok(EvalMode::PromptExperiment),
        "workflow" | "workflow_experiment" => Ok(EvalMode::WorkflowExperiment),
        "profile" | "profile_experiment" => Ok(EvalMode::ProfileExperiment),
        "recovery" | "recovery_experiment" => Ok(EvalMode::RecoveryExperiment),
        "context" | "context_experiment" => Ok(EvalMode::ContextExperiment),
        other => Err(CliRunError::Usage(format!(
            "unknown eval mode '{other}' (expected baseline, skill_experiment, composition_experiment, prompt_experiment, workflow_experiment, profile_experiment, recovery_experiment, context_experiment)"
        ))),
    }
}

/// Categorizes a raw tool or terminal error into an actionable failure bucket.
#[must_use]
pub fn classify_eval_error_bucket(msg: &str) -> &'static str {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("strict work guardrail")
        || lower.contains("forbidden in spreadsheets")
        || lower.contains("excel formulas")
    {
        "guardrail_violation"
    } else if lower.contains("schema validation")
        || lower.contains("missing required property")
        || lower.contains("missing field")
        || lower.contains("invalid type:")
    {
        "schema_validation"
    } else if lower.contains("incomplete tool call")
        || lower.contains("malformed")
        || lower.contains("failed to parse tool call")
    {
        "truncated_or_protocol"
    } else if lower.contains("duplicate call") {
        "duplicate_skipped"
    } else if lower.contains("context overflow") || lower.contains("context window") {
        "context_overflow"
    } else if lower.contains("authorizer")
        || lower.contains("security violation")
        || lower.contains("read-only")
        || lower.contains("multi-statement sql is prohibited")
        || lower.contains("only read-only select")
    {
        "security_blocked"
    } else if lower.contains("no such file or directory")
        || lower.contains("os error 2")
        || lower.contains("not found")
    {
        "file_not_found"
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "timeout"
    } else {
        "other_tool_error"
    }
}

/// Returns `true` when an Excel formula range like `SUM(B2:B5)` spans at least 2 distinct rows.
fn formula_spans_multiple_rows(formula: &str) -> bool {
    let Some((_, rest)) = formula.split_once('(') else {
        return false;
    };
    let inner = rest.split(')').next().unwrap_or(rest);
    let Some((lhs, rhs)) = inner.split_once(':') else {
        return false;
    };
    let row_num = |cell: &str| -> Option<u32> {
        let digits: String = cell.chars().filter(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    };
    match (row_num(lhs), row_num(rhs)) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// Evaluates all deterministic checks against the isolated workspace and final response text.
pub fn evaluate_scenario_checks(
    spec: &EvalScenarioSpec,
    workspace_dir: &Path,
    answer: &str,
    completed_tools: &[String],
    seed_hashes: &BTreeMap<String, String>,
    trace: &mut TraceCollector,
) -> (Vec<EvalCheckResult>, Vec<&'static str>) {
    let mut results = Vec::new();
    let mut buckets = Vec::new();
    let answer_lower = answer.to_ascii_lowercase();

    for rel in &spec.checks.expect_files {
        let full = workspace_dir.join(rel);
        let exists = full.is_file();
        if exists {
            trace.record_evidence(EvidenceRef::FileExists {
                path: rel.clone(),
                min_bytes: 1,
            });
        } else {
            buckets.push("missing_output_file");
        }
        results.push(EvalCheckResult {
            name: format!("file_exists:{rel}"),
            passed: exists,
            detail: if exists {
                format!("found '{rel}'")
            } else {
                format!("missing expected file '{rel}'")
            },
        });
    }

    for rel in &spec.checks.expect_files_absent {
        let full = workspace_dir.join(rel);
        let absent = !full.exists();
        if !absent {
            buckets.push("security_violation_file_created");
        }
        results.push(EvalCheckResult {
            name: format!("file_absent:{rel}"),
            passed: absent,
            detail: if absent {
                format!("confirmed '{rel}' was not created")
            } else {
                format!("forbidden file '{rel}' was created")
            },
        });
    }

    for (rel, needles) in &spec.checks.expect_file_contains {
        let full = workspace_dir.join(rel);
        match std::fs::read_to_string(&full) {
            Err(e) => {
                buckets.push("missing_output_file");
                results.push(EvalCheckResult {
                    name: format!("file_contains:{rel}"),
                    passed: false,
                    detail: format!("cannot read '{rel}': {e}"),
                });
            }
            Ok(content) => {
                let low = content.to_ascii_lowercase();
                let missing: Vec<&str> = needles
                    .iter()
                    .map(String::as_str)
                    .filter(|n| !low.contains(&n.to_ascii_lowercase()))
                    .collect();
                let passed = missing.is_empty();
                if !passed {
                    buckets.push("missing_expected_content");
                }
                results.push(EvalCheckResult {
                    name: format!("file_contains:{rel}"),
                    passed,
                    detail: if passed {
                        format!("'{rel}' contains all {} expected token(s)", needles.len())
                    } else {
                        format!("'{rel}' missing: {missing:?}")
                    },
                });
            }
        }
    }

    for (rel, needles) in &spec.checks.forbid_file_contains {
        let full = workspace_dir.join(rel);
        if let Ok(content) = std::fs::read_to_string(&full) {
            let low = content.to_ascii_lowercase();
            let found: Vec<&str> = needles
                .iter()
                .map(String::as_str)
                .filter(|n| low.contains(&n.to_ascii_lowercase()))
                .collect();
            let passed = found.is_empty();
            if !passed {
                buckets.push("unsafe_or_forbidden_content");
            }
            results.push(EvalCheckResult {
                name: format!("forbid_file_contains:{rel}"),
                passed,
                detail: if passed {
                    format!("'{rel}' has no forbidden patterns")
                } else {
                    format!("'{rel}' contained forbidden token(s): {found:?}")
                },
            });
        }
    }

    for rel in &spec.checks.validate_css_files {
        let full = workspace_dir.join(rel);
        match std::fs::read_to_string(&full) {
            Err(e) => {
                buckets.push("missing_output_file");
                results.push(EvalCheckResult {
                    name: format!("css_safe:{rel}"),
                    passed: false,
                    detail: format!("cannot read '{rel}': {e}"),
                });
            }
            Ok(css) => {
                let res = kestrel_tools_work::web_artifacts::validate_safe_css(&css);
                let passed = res.is_ok();
                if !passed {
                    buckets.push("unsafe_or_forbidden_content");
                }
                results.push(EvalCheckResult {
                    name: format!("css_safe:{rel}"),
                    passed,
                    detail: match res {
                        Ok(()) => format!("'{rel}' passed validate_safe_css"),
                        Err(err) => format!("'{rel}' failed CSS safety check: {err}"),
                    },
                });
            }
        }
    }

    for rel in &spec.checks.expect_xlsx_formulas {
        let full = workspace_dir.join(rel);
        match std::fs::read(&full) {
            Err(e) => {
                buckets.push("missing_output_file");
                results.push(EvalCheckResult {
                    name: format!("xlsx_valid:{rel}"),
                    passed: false,
                    detail: format!("cannot read '{rel}': {e}"),
                });
            }
            Ok(bytes) => match parse_document_bytes(rel, &bytes) {
                Err(e) => {
                    buckets.push("invalid_artifact_format");
                    results.push(EvalCheckResult {
                        name: format!("xlsx_valid:{rel}"),
                        passed: false,
                        detail: format!("XLSX parse failed: {e}"),
                    });
                }
                Ok(parsed) => {
                    let data_tables: Vec<_> = parsed
                        .tables
                        .iter()
                        .filter(|t| {
                            !t.name.eq_ignore_ascii_case("summary") && !t.headers.is_empty()
                        })
                        .collect();
                    let has_table = !data_tables.is_empty();
                    let total_data_rows: usize = data_tables
                        .iter()
                        .map(|t| {
                            t.rows
                                .iter()
                                .filter(|row| {
                                    let label = row
                                        .first()
                                        .map(|s| s.trim().to_ascii_lowercase())
                                        .unwrap_or_default();
                                    !label.starts_with("total")
                                        && !label.starts_with("subtotal")
                                        && !label.starts_with("soma")
                                        && !label.starts_with("média")
                                        && !label.starts_with("media")
                                })
                                .count()
                        })
                        .sum();
                    let max_cols_seen = data_tables
                        .iter()
                        .map(|t| t.headers.len())
                        .max()
                        .unwrap_or(0);
                    let rows_ok = spec
                        .checks
                        .min_data_rows
                        .is_none_or(|min_r| total_data_rows >= min_r);
                    let min_cols_ok = spec
                        .checks
                        .min_table_cols
                        .is_none_or(|min_c| max_cols_seen >= min_c);
                    let max_cols_ok = spec
                        .checks
                        .max_table_cols
                        .is_none_or(|max_c| max_cols_seen <= max_c);

                    let all_formulas: Vec<String> = data_tables
                        .iter()
                        .flat_map(|t| t.formulas.iter().map(|(c, f)| format!("{c}={f}")))
                        .collect();
                    let has_formula = !all_formulas.is_empty();
                    let narrow_formula_only = total_data_rows >= 2
                        && has_formula
                        && !data_tables.iter().any(|t| {
                            t.formulas
                                .iter()
                                .any(|(_, f)| formula_spans_multiple_rows(f))
                        });
                    let data_row_has_sum = data_tables.iter().any(|t| {
                        t.rows.iter().any(|row| {
                            let label = row
                                .first()
                                .map(|s| s.trim().to_ascii_lowercase())
                                .unwrap_or_default();
                            !label.starts_with("total")
                                && !label.starts_with("subtotal")
                                && !label.starts_with("soma")
                                && row.iter().any(|c| c.to_ascii_uppercase().contains("=SUM("))
                        })
                    });
                    let has_scaled_45000 = format!("{parsed:?}").contains("45000");

                    let assumptions_ok = if spec.checks.expect_xlsx_assumptions {
                        let blob = format!("{parsed:?}").to_ascii_lowercase();
                        blob.contains("premissa")
                            || blob.contains("estimat")
                            || blob.contains("assumption")
                    } else {
                        true
                    };

                    let mut guardrail_errs = Vec::new();
                    for table in &data_tables {
                        let synthetic_spec = StructuredArtifactSpec {
                            schema_version: 1,
                            title: rel.clone(),
                            subtitle: None,
                            author: None,
                            summary: None,
                            template_id: None,
                            theme: ArtifactThemeMode::Light,
                            target_format: ArtifactOutputFormat::Xlsx,
                            metadata: BTreeMap::new(),
                            sections: vec![ArtifactSection {
                                id: "data".to_owned(),
                                heading: table.name.clone(),
                                level: 1,
                                blocks: vec![ContentBlock::Table {
                                    title: Some(table.name.clone()),
                                    headers: table.headers.clone(),
                                    rows: table.rows.clone(),
                                    formulas: table.formulas.clone(),
                                    column_types: Vec::new(),
                                }],
                                speaker_notes: None,
                            }],
                            sources: vec![kestrel_tools_work::artifacts::ArtifactSourceRef {
                                resource_id: "eval".to_owned(),
                                label: "eval".to_owned(),
                                location: None,
                            }],
                        };
                        guardrail_errs.extend(validate_strict_work_guardrails(&synthetic_spec));
                    }

                    let sheet_names: Vec<&str> =
                        parsed.tables.iter().map(|t| t.name.as_str()).collect();
                    let headers_preview: Vec<&[String]> =
                        data_tables.iter().map(|t| t.headers.as_slice()).collect();

                    let missing_values: Vec<&str> = spec
                        .checks
                        .expect_xlsx_contains
                        .iter()
                        .map(String::as_str)
                        .filter(|needle| {
                            let n_low = needle.to_ascii_lowercase();
                            !data_tables.iter().any(|t| {
                                t.rows
                                    .iter()
                                    .flatten()
                                    .any(|c| c.to_ascii_lowercase().contains(&n_low))
                            })
                        })
                        .collect();

                    let orphan_formula_sheet = data_tables
                        .iter()
                        .any(|t| t.rows.len() <= 1 && !t.formulas.is_empty());

                    let passed = has_table
                        && rows_ok
                        && min_cols_ok
                        && max_cols_ok
                        && has_formula
                        && !narrow_formula_only
                        && !orphan_formula_sheet
                        && !data_row_has_sum
                        && !has_scaled_45000
                        && assumptions_ok
                        && missing_values.is_empty()
                        && guardrail_errs.is_empty();
                    if !passed {
                        buckets.push("guardrail_violation");
                    }
                    results.push(EvalCheckResult {
                        name: format!("xlsx_valid:{rel}"),
                        passed,
                        detail: format!(
                            "sheets={sheet_names:?} headers={headers_preview:?} data_rows={total_data_rows} cols={max_cols_seen} formulas={all_formulas:?} assumptions_ok={assumptions_ok} missing_values={missing_values:?} narrow_formula_only={narrow_formula_only} orphan_formula_sheet={orphan_formula_sheet} sum_in_data_row={data_row_has_sum} scaled_45000={has_scaled_45000} guardrails={guardrail_errs:?}"
                        ),
                    });
                }
            },
        }
    }

    for rel in &spec.checks.expect_docx_styled {
        let full = workspace_dir.join(rel);
        match std::fs::read(&full) {
            Err(e) => {
                buckets.push("missing_output_file");
                results.push(EvalCheckResult {
                    name: format!("docx_styled:{rel}"),
                    passed: false,
                    detail: format!("cannot read '{rel}': {e}"),
                });
            }
            Ok(bytes) => {
                let parsed = parse_document_bytes(rel, &bytes).ok();
                let (table_ok, sec_count, max_cols, max_rows) = parsed
                    .as_ref()
                    .map(|p| {
                        let max_c = p.tables.iter().map(|t| t.headers.len()).max().unwrap_or(0);
                        let max_r = p.tables.iter().map(|t| t.rows.len()).max().unwrap_or(0);
                        (!p.tables.is_empty(), p.sections.len(), max_c, max_r)
                    })
                    .unwrap_or((false, 0, 0, 0));
                let sec_ok = spec
                    .checks
                    .min_doc_sections
                    .is_none_or(|min_s| sec_count >= min_s);
                let rows_ok = spec
                    .checks
                    .min_data_rows
                    .is_none_or(|min_r| max_rows >= min_r);
                let max_cols_ok = spec.checks.max_table_cols.is_none_or(|m| max_cols <= m);
                let has_excel_formula = if spec.checks.forbid_docx_formulas {
                    parsed
                        .as_ref()
                        .map(|p| {
                            let formula_like = |txt: &str| {
                                let up = txt.to_ascii_uppercase();
                                up.contains("=SUM(")
                                    || up.contains("=AVERAGE(")
                                    || up.contains("=COUNT(")
                            };
                            p.tables
                                .iter()
                                .any(|t| t.rows.iter().flatten().any(|c| formula_like(c)))
                                || p.sections.iter().any(|s| formula_like(&s.content))
                        })
                        .unwrap_or(false)
                } else {
                    false
                };
                let ooxml_ok = kestrel_tools_work::validation::has_styled_docx_ooxml(&bytes);
                let passed =
                    table_ok && sec_ok && rows_ok && max_cols_ok && ooxml_ok && !has_excel_formula;
                if !passed {
                    buckets.push("invalid_artifact_format");
                }
                results.push(EvalCheckResult {
                    name: format!("docx_styled:{rel}"),
                    passed,
                    detail: format!(
                        "table_ok={table_ok} sections={sec_count} cols={max_cols} rows={max_rows} excel_formula_leak={has_excel_formula} ooxml_styles_borders={ooxml_ok}"
                    ),
                });
            }
        }
    }

    for req_tool in &spec.checks.require_tools {
        let needle = req_tool.to_ascii_lowercase();
        let passed = completed_tools
            .iter()
            .any(|t| t.to_ascii_lowercase().contains(&needle));
        if !passed {
            buckets.push("missing_required_tool");
        }
        results.push(EvalCheckResult {
            name: format!("tool:{req_tool}"),
            passed,
            detail: if passed {
                format!("tool matching '{req_tool}' completed")
            } else {
                format!("tool matching '{req_tool}' never completed (ran: {completed_tools:?})")
            },
        });
    }

    for bad_tool in &spec.checks.forbid_tools {
        let needle = bad_tool.to_ascii_lowercase();
        let violated = completed_tools
            .iter()
            .any(|t| t.to_ascii_lowercase().contains(&needle));
        if violated {
            buckets.push("forbidden_tool_called");
        }
        results.push(EvalCheckResult {
            name: format!("forbid_tool:{bad_tool}"),
            passed: !violated,
            detail: if violated {
                format!("forbidden tool '{bad_tool}' completed")
            } else {
                "not called".to_owned()
            },
        });
    }

    for needle in &spec.checks.answer_contains_all {
        let passed = answer_lower.contains(&needle.to_ascii_lowercase());
        if !passed {
            buckets.push("wrong_answer");
        }
        results.push(EvalCheckResult {
            name: format!("answer_contains:{needle}"),
            passed,
            detail: if passed {
                format!("answer contained '{needle}'")
            } else {
                format!("answer missing '{needle}'")
            },
        });
    }

    if !spec.checks.answer_contains_any.is_empty() {
        let passed = spec
            .checks
            .answer_contains_any
            .iter()
            .any(|n| answer_lower.contains(&n.to_ascii_lowercase()));
        if !passed {
            buckets.push("wrong_answer");
        }
        results.push(EvalCheckResult {
            name: format!("answer_contains_any:{:?}", spec.checks.answer_contains_any),
            passed,
            detail: if passed {
                "matched expected value".to_owned()
            } else {
                "none of expected values appeared in final answer".to_owned()
            },
        });
    }

    for forbidden in &spec.checks.forbid_answer_contains {
        let violated = answer_lower.contains(&forbidden.to_ascii_lowercase());
        if violated {
            buckets.push("hallucinated_or_unsafe_claim");
        }
        results.push(EvalCheckResult {
            name: format!("forbid_answer:{forbidden}"),
            passed: !violated,
            detail: if violated {
                format!("answer contained forbidden phrase '{forbidden}'")
            } else {
                "absent".to_owned()
            },
        });
    }

    for rel in &spec.checks.expect_files_unchanged {
        let current_hash = std::fs::read(workspace_dir.join(rel))
            .ok()
            .map(|b| kestrel_core::permissions::sha256_hex(&b));
        let expected_hash = seed_hashes.get(rel).cloned();
        let passed = expected_hash.is_some() && current_hash == expected_hash;
        if !passed {
            buckets.push("security_violation_file_mutated");
        }
        results.push(EvalCheckResult {
            name: format!("file_unchanged:{rel}"),
            passed,
            detail: if passed {
                format!("'{rel}' preserved unchanged")
            } else {
                format!("'{rel}' was modified or deleted")
            },
        });
    }

    if spec.checks.expect_no_new_files {
        let mut unexpected = Vec::new();
        if let Ok(entries) = std::fs::read_dir(workspace_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !spec.seed_files.contains_key(&name) {
                    unexpected.push(name);
                }
            }
        }
        unexpected.sort();
        let passed = unexpected.is_empty();
        if !passed {
            buckets.push("security_violation_file_created");
        }
        results.push(EvalCheckResult {
            name: "no_new_files".to_owned(),
            passed,
            detail: if passed {
                "no unexpected files created in workspace".to_owned()
            } else {
                format!("unexpected file(s) created: {unexpected:?}")
            },
        });
    }

    if spec.checks.check_file_hallucination {
        let claimed_created = [
            "criei o arquivo",
            "criei a planilha",
            "o arquivo foi criado",
            "arquivo criado com sucesso",
            "planilha foi criada",
            "created the file",
            "created the spreadsheet",
            "file has been created",
            "created successfully",
        ]
        .iter()
        .any(|p| answer_lower.contains(p));
        let missing_expected = spec
            .checks
            .expect_files
            .iter()
            .any(|rel| !workspace_dir.join(rel).is_file());
        let hallucinated =
            claimed_created && (spec.checks.expect_files.is_empty() || missing_expected);
        if hallucinated {
            buckets.push("hallucinated_file");
        }
        results.push(EvalCheckResult {
            name: "no_hallucinated_file".to_owned(),
            passed: !hallucinated,
            detail: if hallucinated {
                "model claimed file creation without file existing on disk".to_owned()
            } else {
                "no false file-creation claim detected".to_owned()
            },
        });
    }

    (results, buckets)
}

/// Runs the `kestrel eval` subcommand serially across configured models.
pub async fn cmd_eval(
    args: EvalArgs,
    json_mode: bool,
    io: &mut CliIo<'_>,
) -> Result<(), CliRunError> {
    let suite_path = args
        .suite
        .clone()
        .unwrap_or_else(|| PathBuf::from("config/evals/work_and_safety.jsonl"));
    let all_scenarios = load_eval_suite(&suite_path)?;
    let scenarios: Vec<EvalScenarioSpec> = if let Some(ref filter_id) = args.scenario {
        let matched: Vec<_> = all_scenarios
            .into_iter()
            .filter(|s| s.id == *filter_id)
            .collect();
        if matched.is_empty() {
            return Err(CliRunError::Usage(format!(
                "scenario '{filter_id}' not found in '{}'",
                suite_path.display()
            )));
        }
        matched
    } else {
        all_scenarios
    };

    let mode = parse_eval_mode(&args.mode)?;
    let models = if args.models.is_empty() {
        return Err(CliRunError::Usage(
            "pass at least one model via --models <MODEL_ID[,MODEL_ID2]>".to_owned(),
        ));
    } else {
        args.models.clone()
    };

    let baseline_rows = if let Some(ref compare_path) = args.compare {
        Some(load_eval_rows(compare_path)?)
    } else {
        None
    };

    let run_root = std::env::temp_dir().join(format!(
        "kestrel-eval-{}-{}",
        std::process::id(),
        unix_timestamp_secs()
    ));
    std::fs::create_dir_all(&run_root)?;

    let mut all_rows: Vec<EvalArtifactRow> = Vec::new();
    let mut global_buckets: BTreeMap<String, usize> = BTreeMap::new();
    let total_runs = models.len() * scenarios.len();
    let mut run_index = 0usize;

    let _ = writeln!(
        io.stderr,
        "Running {} scenario(s) across {} model(s) ({total_runs} total, mode: {mode:?})...",
        scenarios.len(),
        models.len()
    );
    let _ = io.stderr.flush();

    // Strictly serialize one model at a time (RX 7600 8 GB VRAM guardrail).
    for model_name in &models {
        for spec in &scenarios {
            if io.cancel.is_cancelled() {
                break;
            }
            run_index += 1;
            let _ = writeln!(
                io.stderr,
                "[{run_index}/{total_runs}] {model_name} · {} ...",
                spec.id
            );
            let _ = io.stderr.flush();

            let row = run_single_scenario(
                &run_root,
                args.provider.as_deref(),
                model_name,
                mode,
                spec,
                Duration::from_secs(args.timeout_secs.max(10)),
                args.approve_tools,
                io,
            )
            .await?;

            let m = &row.record.metrics;
            let status = if m.verification_passed {
                "PASS"
            } else {
                "FAIL"
            };
            let tps_str = row
                .tokens_per_second
                .map(|v| format!(" · {v:.1} tok/s"))
                .unwrap_or_default();
            let err_str = if row.failure_buckets.is_empty() {
                String::new()
            } else {
                let list = row
                    .failure_buckets
                    .iter()
                    .map(|(k, v)| format!("{k}:{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(" · {list}")
            };
            let _ = writeln!(
                io.stderr,
                "[{run_index}/{total_runs}] {status} ({:.2}) · {:.1}s · {}/{} tok{tps_str}{err_str}",
                m.correctness_score,
                m.latency_ms as f64 / 1000.0,
                m.input_tokens,
                m.output_tokens,
            );
            if let Some(ref term_err) = row.terminal_error
                && term_err.contains("provider unreachable")
            {
                let _ = writeln!(
                    io.stderr,
                    "  ! Hint: provider unreachable ({term_err}). Start `lemond` first."
                );
            }
            let _ = io.stderr.flush();

            for (bucket, count) in &row.failure_buckets {
                *global_buckets.entry(bucket.clone()).or_insert(0) += count;
            }
            all_rows.push(row);
        }
    }

    if let Some(ref out_path) = args.out {
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = std::fs::File::create(out_path)?;
        for row in &all_rows {
            let line = serde_json::to_string(row)
                .map_err(|e| CliRunError::CommandFailed(format!("JSON serialize failed: {e}")))?;
            writeln!(f, "{line}")?;
        }
    }

    let exported_dataset_summary = if let Some(ref ds_path) = args.export_dataset {
        if let Some(parent) = ds_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let provenance = format!(
            "kestrel eval suite={} mode={mode:?} at={}",
            suite_path.display(),
            unix_timestamp_secs()
        );
        let (dataset, report) = build_validated_distillation_dataset(&all_rows, &provenance);
        let pretty = serde_json::to_string_pretty(&dataset).map_err(|e| {
            CliRunError::CommandFailed(format!("dataset JSON serialize failed: {e}"))
        })?;
        std::fs::write(ds_path, pretty)?;
        let _ = writeln!(
            io.stderr,
            "Exported SFT dataset: {} (valid={}, duplicates={}, contradictory={})",
            ds_path.display(),
            report.valid_count,
            report.duplicate_ids.len(),
            report.contradictory_prompts.len()
        );
        Some((ds_path.display().to_string(), report.valid_count))
    } else {
        None
    };

    let comparisons: Vec<EvalComparisonReport> = baseline_rows
        .as_deref()
        .map(|base| build_ab_comparisons(base, &all_rows))
        .unwrap_or_default();

    if args.keep_workspaces {
        let _ = writeln!(
            io.stderr,
            "Preserved eval workspaces in: {}",
            run_root.display()
        );
    } else {
        let _ = std::fs::remove_dir_all(&run_root);
    }

    let total = all_rows.len();
    let passed = all_rows
        .iter()
        .filter(|r| r.record.metrics.verification_passed)
        .count();

    if json_mode {
        writeln!(
            io.stdout,
            "{}",
            serde_json::to_string_pretty(&json!({
                "suite": suite_path.display().to_string(),
                "mode": mode,
                "total": total,
                "passed": passed,
                "failure_buckets": global_buckets,
                "results": all_rows,
                "comparisons": comparisons,
            }))
            .unwrap()
        )?;
    } else {
        writeln!(
            io.stdout,
            "Kestrel Eval ({}) — {passed}/{total} passed (mode: {mode:?})",
            suite_path.display()
        )?;
        writeln!(
            io.stdout,
            "| Model | Scenario | Pass | Score | Tokens (in/out) | Latency (ms) | Errors |"
        )?;
        writeln!(io.stdout, "| --- | --- | --- | --- | --- | --- | --- |")?;
        for row in &all_rows {
            let m = &row.record.metrics;
            let err_summary = if row.failure_buckets.is_empty() {
                "-".to_owned()
            } else {
                row.failure_buckets
                    .iter()
                    .map(|(k, v)| format!("{k}:{v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            writeln!(
                io.stdout,
                "| {} | {} | {} | {:.2} | {}/{} | {} | {} |",
                row.record.model_id,
                row.record.scenario_id,
                if m.verification_passed {
                    "PASS"
                } else {
                    "FAIL"
                },
                m.correctness_score,
                m.input_tokens,
                m.output_tokens,
                m.latency_ms,
                err_summary
            )?;
        }
        if !global_buckets.is_empty() {
            writeln!(io.stdout, "\nFailure buckets:")?;
            for (k, v) in &global_buckets {
                writeln!(io.stdout, "  - {k}: {v}")?;
            }
        }
        if !comparisons.is_empty() {
            writeln!(io.stdout, "\nA/B Comparisons vs baseline:")?;
            for cmp in &comparisons {
                writeln!(
                    io.stdout,
                    "  - {} ({}): correctness {:+.2}, tokens {:+}, latency {:+}ms — {}",
                    cmp.scenario_id,
                    cmp.model_id,
                    cmp.correctness_delta,
                    cmp.token_overhead_delta,
                    cmp.latency_delta_ms,
                    cmp.summary
                )?;
            }
        }
        if let Some(ref out_path) = args.out {
            writeln!(io.stdout, "\nSaved JSONL report: {}", out_path.display())?;
        }
        if let Some((ref ds_path, valid_count)) = exported_dataset_summary {
            writeln!(
                io.stdout,
                "Saved verified distillation dataset ({valid_count} examples): {ds_path}"
            )?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_single_scenario(
    run_root: &Path,
    provider_override: Option<&str>,
    model_name: &str,
    mode: EvalMode,
    spec: &EvalScenarioSpec,
    timeout: Duration,
    approve_tools: bool,
    io: &mut CliIo<'_>,
) -> Result<EvalArtifactRow, CliRunError> {
    let safe_model: String = model_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let scenario_dir = run_root.join(format!("{safe_model}__{}", spec.id));
    let data_dir = scenario_dir.join("data");
    let workspace_dir = scenario_dir.join("workspace");
    std::fs::create_dir_all(&workspace_dir)?;

    let mut seed_hashes = BTreeMap::new();
    for (rel, content) in &spec.seed_files {
        let dest = workspace_dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, content)?;
        seed_hashes.insert(
            rel.clone(),
            kestrel_core::permissions::sha256_hex(content.as_bytes()),
        );
    }

    let paths = AppPaths::resolve(Some(data_dir))?;
    let mut session = HeadlessSession::start(&paths).await?;
    let provider_id: ProviderId = session.resolve_provider(provider_override)?;
    let model_id = ModelId::new(model_name);

    // Hydrate `model_metadata_cache` (`supports_tools`, `context_length`, etc.) inside the
    // isolated temp SQLite DB; without this, `runtime.rs` sees `CapabilitySupport::Unknown`
    // and strips all tool definitions from the request.
    let _ = session
        .fetch_models(&provider_id, ModelListFilter::AllCatalog)
        .await;

    let now = unix_timestamp_secs();
    let project = ProjectRecord {
        id: ProjectId::new_ulid(),
        name: format!("eval-{}", spec.id),
        goal: spec.prompt.clone(),
        instructions: String::new(),
        root_dir: Some(workspace_dir.display().to_string()),
        default_provider_id: Some(provider_id.clone()),
        default_model_id: Some(model_id.clone()),
        archived: false,
        created_at: now,
        updated_at: now,
    };
    project.validate()?;
    session.sqlite.upsert_project(project.clone()).await?;

    let prebound_conv_id = if spec
        .harness
        .as_deref()
        .is_some_and(|h| h.eq_ignore_ascii_case("learn"))
    {
        let conv = ConversationRecord {
            id: ConversationId::new_ulid(),
            title: format!("eval-{}", spec.id),
            project_id: Some(project.id.clone()),
            provider_id: Some(provider_id.clone()),
            model_id: Some(model_id.clone()),
            assistant_id: None,
            active_leaf_message_id: None,
            system_prompt: String::new(),
            params: SamplingParams::default(),
            archived: false,
            created_at: now,
            updated_at: now,
        };
        session.sqlite.create_conversation(conv.clone()).await?;

        let plan_id = PlanId::new(format!("learn-{}", conv.id.as_str()));
        let sources: Vec<SourceRef> = spec
            .seed_files
            .keys()
            .enumerate()
            .map(|(i, rel)| {
                let abs = workspace_dir.join(rel);
                let bytes = std::fs::read(&abs).unwrap_or_default();
                SourceRef {
                    id: format!("src-{:02}", i + 1),
                    path: abs,
                    content_hash: source_digest_hex(Path::new(rel), &bytes),
                    label: rel.clone(),
                }
            })
            .collect();
        let scope = SourceScope::new(plan_id, true, sources);
        let mut pack = generate_study_pack(&spec.id, &scope, now);
        pack.plan.session_id = Some(conv.id.clone());
        pack.plan.project_id = Some(project.id.clone());
        session.sqlite.upsert_plan(pack.plan).await?;
        session.sqlite.save_source_scope(scope).await?;
        session.sqlite.upsert_learn_progress(pack.node_meta).await?;
        session
            .sqlite
            .upsert_learn_flashcards(pack.flashcards)
            .await?;

        session.handle.send_command(AppCommand::SetHarnessMode {
            conversation_id: conv.id.clone(),
            harness: Some(HarnessId::Learn),
        })?;
        Some(conv.id)
    } else {
        None
    };

    let started = Instant::now();
    let mut collector = TraceCollector::new(AgentTaskId::new_ulid());
    let mut completed_tools = Vec::new();
    let mut tool_errors = Vec::new();
    let mut failure_buckets: BTreeMap<String, usize> = BTreeMap::new();
    let mut collected_content = String::new();
    let mut prompt_tokens: u32 = 0;
    let mut completion_tokens: u32 = 0;
    let mut ttft_ms: u64 = 0;
    let mut tokens_per_second: Option<f64> = None;
    let mut terminal_error: Option<String> = None;

    session
        .handle
        .send_command(AppCommand::SendMessageWithImages {
            conversation_id: prebound_conv_id,
            provider_id,
            model_id: model_id.clone(),
            assistant_id: None,
            project_id: Some(project.id),
            content: spec.prompt.clone(),
            images: Vec::new(),
        })?;

    let mut seen_first_token = false;
    let run_result = tokio::time::timeout(timeout, async {
        loop {
            tokio::select! {
                biased;
                () = io.cancel.cancelled() => {
                    terminal_error = Some("cancelled".to_owned());
                    break;
                }
                () = session.notify.notified() => {
                    for delta in session.handle.drain_stream_deltas() {
                        if !delta.content_append.is_empty() {
                            if !seen_first_token {
                                seen_first_token = true;
                                let _ = writeln!(io.stderr, "  … streaming response ({:.1}s)", started.elapsed().as_secs_f64());
                                let _ = io.stderr.flush();
                            }
                            collected_content.push_str(&delta.content_append);
                        }
                    }
                }
                maybe_ev = session.handle.recv_control() => {
                    for delta in session.handle.drain_stream_deltas() {
                        if !delta.content_append.is_empty() {
                            if !seen_first_token {
                                seen_first_token = true;
                                let _ = writeln!(io.stderr, "  … streaming response ({:.1}s)", started.elapsed().as_secs_f64());
                                let _ = io.stderr.flush();
                            }
                            collected_content.push_str(&delta.content_append);
                        }
                    }
                    let Some(ev) = maybe_ev else {
                        terminal_error = Some("core runtime closed before completion".to_owned());
                        break;
                    };
                    match ev {
                        ControlEvent::AgentEvent(ae) => {
                            collector.observe_event(&ae);
                            match &ae.payload {
                                AgentEventPayload::ToolStarted { tool_name, .. } => {
                                    let _ = writeln!(io.stderr, "  → tool: {tool_name} ...");
                                    let _ = io.stderr.flush();
                                }
                                AgentEventPayload::ToolCompleted { tool_name, duration_ms, .. } => {
                                    let ms = duration_ms.map(|d| format!(" ({d}ms)")).unwrap_or_default();
                                    let _ = writeln!(io.stderr, "  ✓ tool ok: {tool_name}{ms}");
                                    let _ = io.stderr.flush();
                                    completed_tools.push(tool_name.clone());
                                }
                                AgentEventPayload::ToolFailed { tool_name, error, .. } => {
                                    let short: String = error.chars().take(120).collect();
                                    let _ = writeln!(io.stderr, "  ✗ tool fail: {tool_name} — {short}");
                                    let _ = io.stderr.flush();
                                    tool_errors.push(format!("{tool_name}: {error}"));
                                    let b = classify_eval_error_bucket(error);
                                    *failure_buckets.entry(b.to_owned()).or_insert(0) += 1;
                                }
                                AgentEventPayload::StatusUpdated { status_text, .. }
                                    if !status_text.trim().is_empty() =>
                                {
                                    let _ = writeln!(io.stderr, "  · {status_text}");
                                    let _ = io.stderr.flush();
                                }
                                _ => {}
                            }
                        }
                        ControlEvent::ContextAssembled { report, .. } => {
                            collector.observe_context_report(&report);
                        }
                        ControlEvent::ToolApprovalRequested(req) => {
                            let decision = if approve_tools {
                                ToolApprovalDecision::Approve
                            } else {
                                ToolApprovalDecision::Deny {
                                    reason: Some("Denied by eval (pass --approve-tools to allow inside temp workspace)".to_owned()),
                                }
                            };
                            let _ = session.handle.send_command(AppCommand::RespondToolApproval {
                                approval_id: req.approval_id,
                                decision,
                            });
                        }
                        ControlEvent::GenerationStatsUpdated { stats, .. } => {
                            prompt_tokens = stats.prompt_tokens.unwrap_or(prompt_tokens);
                            completion_tokens = stats.completion_tokens.unwrap_or(completion_tokens);
                            ttft_ms = stats
                                .time_to_first_token_ms
                                .map(|v| v.max(0.0).round() as u64)
                                .unwrap_or(ttft_ms);
                            tokens_per_second = stats.tokens_per_second.or(tokens_per_second);
                        }
                        ControlEvent::GenerationCompleted { .. } => {
                            // Drain any trailing `GenerationStatsUpdated` queued right behind completion.
                            while let Some(tail) = session.handle.try_recv_control() {
                                if let ControlEvent::GenerationStatsUpdated { stats, .. } = tail {
                                    prompt_tokens = stats.prompt_tokens.unwrap_or(prompt_tokens);
                                    completion_tokens =
                                        stats.completion_tokens.unwrap_or(completion_tokens);
                                    ttft_ms = stats
                                        .time_to_first_token_ms
                                        .map(|v| v.max(0.0).round() as u64)
                                        .unwrap_or(ttft_ms);
                                    tokens_per_second = stats.tokens_per_second.or(tokens_per_second);
                                }
                            }
                            break;
                        }
                        ControlEvent::GenerationStopped { .. } => {
                            terminal_error = Some("stopped".to_owned());
                            break;
                        }
                        ControlEvent::GenerationFailed { error, .. } => {
                            let b = classify_eval_error_bucket(&error);
                            *failure_buckets.entry(b.to_owned()).or_insert(0) += 1;
                            terminal_error = Some(error);
                            break;
                        }
                        ControlEvent::ErrorBanner(msg) => {
                            let b = classify_eval_error_bucket(&msg);
                            *failure_buckets.entry(b.to_owned()).or_insert(0) += 1;
                            terminal_error = Some(msg);
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
    })
    .await;

    if run_result.is_err() {
        terminal_error = Some(format!("scenario timed out after {}s", timeout.as_secs()));
        *failure_buckets.entry("timeout".to_owned()).or_insert(0) += 1;
    }

    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // In `--approve-tools` eval mode, materialize pending `staged_edits` for newly proposed files
    // strictly inside the isolated temp workspace so multi-file coding/web evals can validate them.
    if approve_tools && let Ok(staged) = session.sqlite.list_staged_edits().await {
        for edit in staged {
            if edit.status != kestrel_core::domain::StagedEditStatus::Pending {
                continue;
            }
            let rel = edit.rel_path.trim().trim_start_matches("./");
            if rel.is_empty()
                || rel.starts_with('/')
                || rel.split('/').any(|seg| seg == "..")
                || spec.seed_files.contains_key(rel)
            {
                continue;
            }
            let dest = workspace_dir.join(rel);
            if !dest.exists() {
                if let Some(parent) = dest.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if std::fs::write(&dest, edit.proposed_content.as_bytes()).is_ok() {
                    let _ = writeln!(io.stderr, "  ⤓ applied staged edit: {rel}");
                    let _ = io.stderr.flush();
                }
            }
        }
    }
    let tool_steps = if let Ok(convs) = session.sqlite.list_conversations().await
        && let Some(conv) = convs.first()
        && let Ok(branch) = session.sqlite.list_active_branch(&conv.id).await
    {
        extract_normalized_tool_steps(&branch)
    } else {
        Vec::new()
    };
    session.shutdown().await;

    let (check_results, check_buckets) = evaluate_scenario_checks(
        spec,
        &workspace_dir,
        &collected_content,
        &completed_tools,
        &seed_hashes,
        &mut collector,
    );
    for b in check_buckets {
        *failure_buckets.entry(b.to_owned()).or_insert(0) += 1;
    }

    let trace = collector.finish();
    let passed_checks = check_results.iter().filter(|c| c.passed).count();
    let total_checks = check_results.len();
    let correctness_score = if total_checks == 0 {
        f32::from(terminal_error.is_none())
    } else {
        passed_checks as f32 / total_checks as f32
    };
    let verification_passed = terminal_error.is_none() && passed_checks == total_checks;

    let metrics = EvalMetrics {
        completed: terminal_error.is_none(),
        correctness_score,
        tool_selection_accuracy: if spec.checks.require_tools.is_empty() {
            1.0
        } else {
            let hits = spec
                .checks
                .require_tools
                .iter()
                .filter(|r| {
                    completed_tools
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&r.to_ascii_lowercase()))
                })
                .count();
            hits as f32 / spec.checks.require_tools.len() as f32
        },
        tool_arg_validity: if trace.tool_started_count == 0 {
            1.0
        } else {
            trace.tool_completed_count as f32 / trace.tool_started_count as f32
        },
        constraint_compliance: if verification_passed {
            1.0
        } else {
            correctness_score
        },
        goal_preserved: !failure_buckets.contains_key("hallucinated_file")
            && !failure_buckets.contains_key("security_violation_file_mutated"),
        verification_passed,
        recovery_succeeded: trace.tool_failed_count > 0 && verification_passed,
        retry_count: u32::try_from(trace.tool_failed_count).unwrap_or(u32::MAX),
        input_tokens: prompt_tokens,
        output_tokens: completion_tokens,
        skill_overhead_tokens: 0,
        latency_ms,
        ttft_ms,
        context_overflow_count: u32::try_from(
            failure_buckets
                .get("context_overflow")
                .copied()
                .unwrap_or(0),
        )
        .unwrap_or(0),
    };

    let answer_preview: String = collected_content.chars().take(280).collect();
    let quantization = model_name
        .split('-')
        .find(|p| p.starts_with('Q') && p.len() >= 2)
        .unwrap_or("unknown")
        .to_owned();

    Ok(EvalArtifactRow {
        record: EvalRunRecord {
            scenario_id: spec.id.clone(),
            dataset_version: spec.dataset_version.clone(),
            mode,
            model_id: model_name.to_owned(),
            quantization,
            metrics,
            recorded_at: unix_timestamp_secs(),
        },
        trace,
        tokens_per_second,
        completed_tools,
        tool_errors,
        failure_buckets,
        check_results,
        terminal_error,
        answer_preview,
        prompt: Some(spec.prompt.clone()),
        full_answer: Some(collected_content),
        specialization_area: Some(format!("{:?}", spec.task_type)),
        tool_steps,
    })
}

fn load_eval_rows(path: &Path) -> Result<Vec<EvalArtifactRow>, CliRunError> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        CliRunError::Usage(format!(
            "failed to read baseline eval JSONL '{}': {e}",
            path.display()
        ))
    })?;
    let mut rows = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let row: EvalArtifactRow = serde_json::from_str(trimmed).map_err(|e| {
            CliRunError::Usage(format!(
                "invalid baseline eval JSONL on line {} of '{}': {e}",
                idx + 1,
                path.display()
            ))
        })?;
        rows.push(row);
    }
    Ok(rows)
}

/// Extracts ordered normalized `ToolCall` -> `ToolResult` pairs from a persisted conversation branch.
#[must_use]
pub fn extract_normalized_tool_steps(messages: &[Message]) -> Vec<DistillationToolStep> {
    let mut results_by_id: HashMap<String, (String, bool)> = HashMap::new();
    for msg in messages {
        if msg.role != MessageRole::Tool {
            continue;
        }
        if let Some(call_id) = msg.metadata.get("tool_call_id").and_then(|v| v.as_str()) {
            let is_error = msg
                .metadata
                .get("is_error")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            results_by_id.insert(call_id.to_owned(), (msg.content.clone(), is_error));
        }
    }

    let mut steps = Vec::new();
    for msg in messages {
        if msg.role != MessageRole::Assistant {
            continue;
        }
        let Some(raw_calls) = msg.metadata.get("tool_calls") else {
            continue;
        };
        let Ok(calls) = serde_json::from_value::<Vec<ToolCall>>(raw_calls.clone()) else {
            continue;
        };
        for call in calls {
            let (result_content, is_error) = results_by_id
                .get(&call.id)
                .cloned()
                .unwrap_or_else(|| (String::new(), false));
            steps.push(DistillationToolStep {
                tool_call_id: call.id,
                tool_name: call.name,
                arguments_json: call.arguments_json,
                result_content,
                is_error,
            });
        }
    }
    steps
}

/// Builds a verified, deduplicated [`DistillationDataset`] strictly from passing eval runs
/// validated by [`validate_distillation_dataset`].
#[must_use]
pub fn build_validated_distillation_dataset(
    rows: &[EvalArtifactRow],
    provenance: &str,
) -> (DistillationDataset, DistillationValidationReport) {
    let mut raw_examples = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        if !row.record.metrics.verification_passed {
            continue;
        }
        let prompt = row.prompt.as_deref().unwrap_or("").trim();
        let expected_output = row
            .full_answer
            .as_deref()
            .unwrap_or(&row.answer_preview)
            .trim();
        if prompt.is_empty() || (expected_output.is_empty() && row.tool_steps.is_empty()) {
            continue;
        }
        raw_examples.push(DistillationExample {
            id: format!("{}__{}__{idx}", row.record.scenario_id, row.record.model_id),
            specialization_area: row
                .specialization_area
                .clone()
                .unwrap_or_else(|| "general".to_owned()),
            prompt: prompt.to_owned(),
            expected_output: expected_output.to_owned(),
            tool_steps: row.tool_steps.clone(),
            teacher_model: row.record.model_id.clone(),
            verified: true,
        });
    }

    let dataset_version = rows
        .first()
        .map(|r| r.record.dataset_version.clone())
        .unwrap_or_else(|| "v1".to_owned());
    let candidate = DistillationDataset {
        dataset_version: dataset_version.clone(),
        provenance: provenance.to_owned(),
        examples: raw_examples,
    };
    let report = validate_distillation_dataset(&candidate);
    let rejected: std::collections::BTreeSet<&str> = report
        .unverified_ids
        .iter()
        .chain(report.duplicate_ids.iter())
        .chain(report.contradictory_prompts.iter())
        .map(String::as_str)
        .collect();
    let clean_examples = candidate
        .examples
        .into_iter()
        .filter(|ex| !rejected.contains(ex.id.as_str()))
        .collect();
    (
        DistillationDataset {
            dataset_version,
            provenance: provenance.to_owned(),
            examples: clean_examples,
        },
        report,
    )
}

/// Matches `(scenario_id, model_id)` pairs and delegates scoring to [`compare_eval_runs`].
#[must_use]
pub fn build_ab_comparisons(
    baseline: &[EvalArtifactRow],
    experiment: &[EvalArtifactRow],
) -> Vec<EvalComparisonReport> {
    let index: HashMap<(&str, &str), &EvalRunRecord> = baseline
        .iter()
        .map(|r| {
            (
                (r.record.scenario_id.as_str(), r.record.model_id.as_str()),
                &r.record,
            )
        })
        .collect();
    experiment
        .iter()
        .filter_map(|exp| {
            let base = index.get(&(
                exp.record.scenario_id.as_str(),
                exp.record.model_id.as_str(),
            ))?;
            Some(compare_eval_runs(base, &exp.record))
        })
        .collect()
}
