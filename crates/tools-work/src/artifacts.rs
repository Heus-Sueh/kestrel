//! Unified Structured Artifact Schemas, M9 Bounded Validation & Repair, and Non-Destructive
//! Structured Editing (`M11 §11, §17`).

use std::collections::BTreeMap;

use kestrel_core::structured::validate_json_against_schema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::design::ArtifactThemeMode;
use crate::error::WorkToolError;
use crate::templates::ArtifactOutputFormat;

/// Current schema version for [`StructuredArtifactSpec`].
pub const CURRENT_ARTIFACT_SCHEMA_VERSION: u32 = 1;

/// Provenance citation linking an artifact section or claim to a verified project resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSourceRef {
    pub resource_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// Explicit spreadsheet/table column type enforced by strict Work guardrails (`Task 97415`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableColumnType {
    Number,
    Currency,
    Percent,
    Date,
    Text,
}

/// Typed structured content block inside an artifact section (`M11 §11.1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    List {
        #[serde(default)]
        ordered: bool,
        items: Vec<String>,
    },
    Table {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        #[serde(default)]
        formulas: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        column_types: Vec<TableColumnType>,
    },
    ImageRef {
        resource_id: String,
        alt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    ChartRef {
        chart_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        svg_inline: Option<String>,
    },
    DiagramRef {
        diagram_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mermaid_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        svg_inline: Option<String>,
    },
    CodeBlock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        code: String,
    },
    Citation {
        key: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resource_id: Option<String>,
    },
    Callout {
        #[serde(default = "default_callout_kind")]
        kind: String,
        title: String,
        body: String,
    },
    Equation {
        latex: String,
        #[serde(default)]
        display: bool,
    },
    Link {
        label: String,
        url: String,
    },
    EmbeddedArtifactRef {
        resource_id: String,
        label: String,
    },
}

fn default_callout_kind() -> String {
    "note".to_owned()
}

/// One logical section or slide inside a [`StructuredArtifactSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactSection {
    pub id: String,
    pub heading: String,
    #[serde(default = "default_section_level")]
    pub level: u8,
    pub blocks: Vec<ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_notes: Option<String>,
}

const fn default_section_level() -> u8 {
    1
}

/// Versioned, renderer-independent structured artifact specification (`M11 §11.1`).
///
/// The model generates this validated JSON structure; deterministic Rust renderers convert it
/// into Markdown, CSV, XLSX, DOCX, PPTX, PDF, HTML, or LaTeX without executing model code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructuredArtifactSpec {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    #[serde(default)]
    pub theme: ArtifactThemeMode,
    pub target_format: ArtifactOutputFormat,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub sections: Vec<ArtifactSection>,
    #[serde(default)]
    pub sources: Vec<ArtifactSourceRef>,
}

const fn default_schema_version() -> u32 {
    CURRENT_ARTIFACT_SCHEMA_VERSION
}

/// JSON Schema contract used with M9 `validate_json_against_schema` for small-model reliability.
#[must_use]
pub fn structured_artifact_json_schema() -> Value {
    json!({
        "type": "object",
        "required": ["schema_version", "title", "target_format", "sections"],
        "properties": {
            "schema_version": { "type": "integer", "minimum": 1, "maximum": 1 },
            "title": { "type": "string", "minLength": 1 },
            "subtitle": { "type": "string" },
            "author": { "type": "string" },
            "summary": { "type": "string" },
            "template_id": { "type": "string" },
            "theme": { "type": "string", "enum": ["light", "dark"] },
            "target_format": {
                "type": "string",
                "enum": ["markdown", "csv", "xlsx", "docx", "pptx", "pdf", "html", "css", "svg", "mermaid", "latex", "png"]
            },
            "sections": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["id", "heading", "blocks"],
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "heading": { "type": "string" },
                        "level": { "type": "integer", "minimum": 1, "maximum": 6 },
                        "blocks": { "type": "array" },
                        "speaker_notes": { "type": "string" }
                    }
                }
            },
            "sources": { "type": "array" }
        }
    })
}

/// Migrates an older or partial JSON artifact spec into schema `v1` cleanly when possible.
pub fn migrate_artifact_spec_json(mut raw: Value) -> Result<Value, WorkToolError> {
    let Some(obj) = raw.as_object_mut() else {
        return Err(WorkToolError::SchemaValidation(
            "artifact spec must be a JSON object".to_owned(),
        ));
    };
    if !obj.contains_key("schema_version") {
        obj.insert("schema_version".to_owned(), json!(1));
    }
    let ver = obj
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if ver == 0 {
        // Legacy v0 -> v1 migration: promote flat `content` into a single section if present.
        obj.insert("schema_version".to_owned(), json!(1));
        if !obj.contains_key("sections")
            && let Some(content) = obj
                .remove("content")
                .and_then(|v| v.as_str().map(str::to_owned))
        {
            obj.insert(
                "sections".to_owned(),
                json!([{
                    "id": "sec_1",
                    "heading": obj.get("title").and_then(Value::as_str).unwrap_or("Overview"),
                    "level": 1,
                    "blocks": [{ "type": "paragraph", "text": content }]
                }]),
            );
        }
    } else if ver > u64::from(CURRENT_ARTIFACT_SCHEMA_VERSION) {
        return Err(WorkToolError::SchemaValidation(format!(
            "unsupported future artifact schema_version {ver} (max supported: {CURRENT_ARTIFACT_SCHEMA_VERSION})"
        )));
    }
    Ok(raw)
}

/// Validates raw JSON against [`structured_artifact_json_schema`] and semantic constraints.
pub fn validate_artifact_spec_json(raw: &Value) -> Result<StructuredArtifactSpec, WorkToolError> {
    let migrated = migrate_artifact_spec_json(raw.clone())?;
    let schema = structured_artifact_json_schema();
    let issues = validate_json_against_schema(&migrated, &schema);
    if !issues.is_empty() {
        let msgs: Vec<String> = issues
            .into_iter()
            .map(|i| format!("{}: {}", i.path, i.message))
            .collect();
        return Err(WorkToolError::SchemaValidation(msgs.join("; ")));
    }
    let spec: StructuredArtifactSpec = serde_json::from_value(migrated).map_err(|e| {
        WorkToolError::SchemaValidation(format!("typed deserialization failed: {e}"))
    })?;
    validate_artifact_spec(&spec)?;
    Ok(spec)
}

/// Validates domain invariants on a typed [`StructuredArtifactSpec`].
pub fn validate_artifact_spec(spec: &StructuredArtifactSpec) -> Result<(), WorkToolError> {
    if spec.schema_version != CURRENT_ARTIFACT_SCHEMA_VERSION {
        return Err(WorkToolError::SchemaValidation(format!(
            "expected schema_version {CURRENT_ARTIFACT_SCHEMA_VERSION}, got {}",
            spec.schema_version
        )));
    }
    if spec.title.trim().is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "artifact title must not be empty".to_owned(),
        ));
    }
    if spec.sections.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "artifact must contain at least one section".to_owned(),
        ));
    }
    let mut seen_ids = std::collections::BTreeSet::new();
    for sec in &spec.sections {
        if sec.id.trim().is_empty() {
            return Err(WorkToolError::SchemaValidation(
                "every section must have a non-empty id".to_owned(),
            ));
        }
        if !seen_ids.insert(sec.id.clone()) {
            return Err(WorkToolError::SchemaValidation(format!(
                "duplicate section id '{}'",
                sec.id
            )));
        }
        if !(1..=6).contains(&sec.level) {
            return Err(WorkToolError::SchemaValidation(format!(
                "section '{}' has invalid heading level {} (expected 1..=6)",
                sec.id, sec.level
            )));
        }
        for block in &sec.blocks {
            if let ContentBlock::Table { headers, rows, .. } = block {
                if headers.is_empty() {
                    return Err(WorkToolError::SchemaValidation(format!(
                        "table in section '{}' must define at least one header column",
                        sec.id
                    )));
                }
                for (r_idx, row) in rows.iter().enumerate() {
                    if row.len() != headers.len() {
                        return Err(WorkToolError::SchemaValidation(format!(
                            "table row {} in section '{}' has {} cells, expected {}",
                            r_idx + 1,
                            sec.id,
                            row.len(),
                            headers.len()
                        )));
                    }
                }
            }
            if let ContentBlock::Link { url, .. } = block {
                let lower = url.trim().to_ascii_lowercase();
                if lower.starts_with("javascript:") || lower.starts_with("data:") {
                    return Err(WorkToolError::SecurityViolation(format!(
                        "disallowed link URI scheme in section '{}'",
                        sec.id
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Strict deterministic guardrails enforcing spreadsheet typing, real formulas on summary rows,
/// DOCX/PPTX layout limits, and provenance notes (`Task 97415`, Option 2b).
#[must_use]
pub fn validate_strict_work_guardrails(spec: &StructuredArtifactSpec) -> Vec<String> {
    let mut violations = Vec::new();
    let is_spreadsheet = matches!(
        spec.target_format,
        ArtifactOutputFormat::Xlsx | ArtifactOutputFormat::Csv
    );
    let is_xlsx = spec.target_format == ArtifactOutputFormat::Xlsx;
    let is_docx = spec.target_format == ArtifactOutputFormat::Docx;
    let is_pptx = spec.target_format == ArtifactOutputFormat::Pptx;

    let mut has_data_table = false;
    let mut has_assumption_note = false;

    for sec in &spec.sections {
        let sec_lower = sec.heading.to_ascii_lowercase();
        if sec_lower.contains("premissa") || sec_lower.contains("assumption") {
            has_assumption_note = true;
        }
        for block in &sec.blocks {
            match block {
                ContentBlock::Callout { title, body, .. } => {
                    let combined = format!("{title} {body}").to_ascii_lowercase();
                    if combined.contains("premissa")
                        || combined.contains("assumption")
                        || combined.contains("sem fonte")
                    {
                        has_assumption_note = true;
                    }
                }
                ContentBlock::Paragraph { text } => {
                    let len = text.chars().count();
                    if is_docx && len > 900 {
                        violations.push(format!(
                            "section '{}': paragraph has {len} chars (DOCX limit: <= 900; split into shorter paragraphs or bullet points)",
                            sec.id
                        ));
                    } else if is_pptx && len > 400 {
                        violations.push(format!(
                            "section '{}': slide paragraph has {len} chars (PPTX limit: <= 400; use concise bullets)",
                            sec.id
                        ));
                    }
                }
                ContentBlock::Table {
                    headers,
                    rows,
                    formulas,
                    column_types,
                    ..
                } => {
                    if rows.len() >= 2 {
                        has_data_table = true;
                    }
                    if is_docx && headers.len() > 6 {
                        violations.push(format!(
                            "section '{}': DOCX table has {} columns (limit: <= 6)",
                            sec.id,
                            headers.len()
                        ));
                    }
                    if is_pptx && headers.len() > 5 {
                        violations.push(format!(
                            "section '{}': PPTX table has {} columns (limit: <= 5)",
                            sec.id,
                            headers.len()
                        ));
                    }
                    if !column_types.is_empty() && column_types.len() != headers.len() {
                        violations.push(format!(
                            "section '{}': column_types length ({}) must match headers length ({})",
                            sec.id,
                            column_types.len(),
                            headers.len()
                        ));
                    }
                    if is_spreadsheet && !column_types.is_empty() {
                        for (r_idx, row) in rows.iter().enumerate() {
                            for (c_idx, (cell, col_ty)) in
                                row.iter().zip(column_types.iter()).enumerate()
                            {
                                let trimmed = cell.trim();
                                if trimmed.is_empty() || trimmed.starts_with('=') {
                                    continue;
                                }
                                if matches!(
                                    col_ty,
                                    TableColumnType::Number
                                        | TableColumnType::Currency
                                        | TableColumnType::Percent
                                ) {
                                    let has_forbidden_symbol = trimmed.contains("R$")
                                        || trimmed.contains('$')
                                        || trimmed.contains('€')
                                        || trimmed.contains('%');
                                    let numeric_ok =
                                        !has_forbidden_symbol && trimmed.parse::<f64>().is_ok();
                                    if !numeric_ok {
                                        let col_name =
                                            headers.get(c_idx).map(String::as_str).unwrap_or("col");
                                        violations.push(format!(
                                            "section '{}' row {} col '{}' ({col_ty:?}): invalid raw numeric value '{trimmed}' (use plain number like 1250.50 or formula '=SUM(...)')",
                                            sec.id,
                                            r_idx + 1,
                                            col_name
                                        ));
                                    }
                                }
                            }
                        }
                    } else if is_spreadsheet {
                        for (r_idx, row) in rows.iter().enumerate() {
                            for (c_idx, cell) in row.iter().enumerate() {
                                let trimmed = cell.trim();
                                if trimmed.is_empty() || trimmed.starts_with('=') {
                                    continue;
                                }
                                let looks_formatted_currency_or_pct =
                                    looks_like_formatted_currency_or_percent(trimmed);
                                let looks_decimal_comma = looks_like_decimal_comma_number(trimmed);
                                if looks_formatted_currency_or_pct || looks_decimal_comma {
                                    let col_name =
                                        headers.get(c_idx).map(String::as_str).unwrap_or("col");
                                    violations.push(format!(
                                        "section '{}' row {} col '{}': formatted numeric string '{trimmed}' is forbidden in spreadsheets (use plain decimal dot number like 450.00 or 0.35 and declare column_types)",
                                        sec.id,
                                        r_idx + 1,
                                        col_name
                                    ));
                                }
                            }
                        }
                    }
                    if is_xlsx {
                        for (r_idx, row) in rows.iter().enumerate() {
                            let label = row
                                .first()
                                .map(|s| s.trim().to_ascii_lowercase())
                                .unwrap_or_default();
                            let is_summary_row = [
                                "total", "subtotal", "soma", "sum", "média", "media", "average",
                            ]
                            .iter()
                            .any(|kw| label == *kw || label.starts_with(&format!("{kw} ")));
                            if is_summary_row {
                                let row_has_formula = row.iter().any(|c| c.trim().starts_with('='));
                                if !row_has_formula && formulas.is_empty() {
                                    violations.push(format!(
                                        "section '{}' row {} ('{}'): summary/total row must use Excel formulas (e.g. '=SUM(...)', '=AVERAGE(...)') instead of hardcoded static values",
                                        sec.id,
                                        r_idx + 1,
                                        row.first().map(String::as_str).unwrap_or("")
                                    ));
                                }
                                let is_additive_total = ["total", "subtotal", "soma", "sum"]
                                    .iter()
                                    .any(|kw| label == *kw || label.starts_with(&format!("{kw} ")));
                                if is_additive_total {
                                    for (c_idx, cell) in row.iter().enumerate() {
                                        let hdr = headers
                                            .get(c_idx)
                                            .map(|h| h.to_ascii_lowercase())
                                            .unwrap_or_default();
                                        let is_share_col = hdr.contains("participa")
                                            || hdr.contains("share")
                                            || hdr.contains("percent")
                                            || hdr.contains('%');
                                        if is_share_col
                                            && cell
                                                .trim()
                                                .to_ascii_uppercase()
                                                .starts_with("=AVERAGE(")
                                        {
                                            let col_name = headers
                                                .get(c_idx)
                                                .map(String::as_str)
                                                .unwrap_or("col");
                                            violations.push(format!(
                                                "section '{}' row {} col '{}': Total row for a share/participation column must use '=SUM(...)' (to sum to 1.00), not '{}'",
                                                sec.id,
                                                r_idx + 1,
                                                col_name,
                                                cell.trim()
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if has_data_table
        && spec.sources.is_empty()
        && !has_assumption_note
        && matches!(
            spec.target_format,
            ArtifactOutputFormat::Xlsx
                | ArtifactOutputFormat::Docx
                | ArtifactOutputFormat::Pptx
                | ArtifactOutputFormat::Pdf
        )
    {
        violations.push(
            "artifact contains data table(s) with >= 2 rows but no 'sources' provenance entries or assumption note"
                .to_owned(),
        );
    }

    violations
}

fn looks_like_formatted_currency_or_percent(s: &str) -> bool {
    let has_digit = s.bytes().any(|b| b.is_ascii_digit());
    if !has_digit {
        return false;
    }
    let has_currency = s.starts_with("R$")
        || s.starts_with("US$")
        || s.starts_with('$')
        || s.starts_with('€')
        || s.starts_with('£');
    let ends_percent = s.ends_with('%')
        && s.trim_end_matches('%')
            .trim()
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b','));
    has_currency || ends_percent
}

fn looks_like_decimal_comma_number(s: &str) -> bool {
    let s = s
        .strip_prefix('-')
        .or_else(|| s.strip_prefix('+'))
        .unwrap_or(s);
    if !s.contains(',') || s.contains(' ') {
        return false;
    }
    // Portuguese/European decimal comma (e.g. `450,00`, `12,5`, `1.250,00`).
    let Some((int_part, frac_part)) = s.rsplit_once(',') else {
        return false;
    };
    !int_part.is_empty()
        && !frac_part.is_empty()
        && frac_part.len() <= 2
        && frac_part.bytes().all(|b| b.is_ascii_digit())
        && int_part.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// Validates and repairs raw artifact JSON using bounded targeted repair iterations (`M11 §11.1`).
pub fn validate_artifact_with_bounded_repair<F>(
    initial: Value,
    max_repairs: usize,
    mut repair_fn: F,
) -> Result<(StructuredArtifactSpec, Vec<String>), WorkToolError>
where
    F: FnMut(&Value, &str) -> Option<Value>,
{
    let cap = max_repairs.min(3);
    let mut current = initial;
    let mut repair_log = Vec::new();
    for attempt in 0..=cap {
        match validate_artifact_spec_json(&current) {
            Ok(spec) => return Ok((spec, repair_log)),
            Err(err) => {
                let msg = err.to_string();
                repair_log.push(format!("attempt {}: {msg}", attempt + 1));
                if attempt >= cap {
                    return Err(WorkToolError::SchemaValidation(format!(
                        "artifact schema repair exhausted after {} attempts: {msg}",
                        attempt + 1
                    )));
                }
                let Some(next) = repair_fn(&current, &msg) else {
                    return Err(WorkToolError::SchemaValidation(format!(
                        "repair callback returned no candidate: {msg}"
                    )));
                };
                if next == current {
                    return Err(WorkToolError::SchemaValidation(format!(
                        "repair callback repeated identical invalid spec: {msg}"
                    )));
                }
                current = next;
            }
        }
    }
    Err(WorkToolError::SchemaValidation(
        "artifact schema repair did not converge".to_owned(),
    ))
}

/// Targeted non-destructive edit operation applied to an existing [`StructuredArtifactSpec`]
/// while preserving all unrelated sections, metadata, and source references (`M11 §17`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ArtifactEditOp {
    UpdateTitle {
        title: String,
    },
    UpdateSummary {
        summary: String,
    },
    ReplaceSection {
        section_id: String,
        heading: Option<String>,
        blocks: Vec<ContentBlock>,
    },
    AppendSection {
        section: ArtifactSection,
    },
    RemoveSection {
        section_id: String,
    },
    AppendBlockToSection {
        section_id: String,
        block: ContentBlock,
    },
    AddSourceRef {
        source: ArtifactSourceRef,
    },
}

/// Applies non-destructive structured edits to `original`, returning a new validated version
/// without mutating `original` or discarding unrelated sections (`M11 §17`).
pub fn apply_artifact_edits(
    original: &StructuredArtifactSpec,
    edits: &[ArtifactEditOp],
) -> Result<(StructuredArtifactSpec, Vec<String>), WorkToolError> {
    if edits.is_empty() {
        return Err(WorkToolError::InvalidArgument(
            "at least one edit operation is required".to_owned(),
        ));
    }
    let mut updated = original.clone();
    let mut change_notes = Vec::new();

    for edit in edits {
        match edit {
            ArtifactEditOp::UpdateTitle { title } => {
                updated.title = title.clone();
                change_notes.push(format!("Updated title to '{title}'"));
            }
            ArtifactEditOp::UpdateSummary { summary } => {
                updated.summary = Some(summary.clone());
                change_notes.push("Updated executive summary".to_owned());
            }
            ArtifactEditOp::ReplaceSection {
                section_id,
                heading,
                blocks,
            } => {
                let sec = updated
                    .sections
                    .iter_mut()
                    .find(|s| s.id == *section_id)
                    .ok_or_else(|| {
                        WorkToolError::InvalidArgument(format!(
                            "cannot replace unknown section '{section_id}'"
                        ))
                    })?;
                if let Some(h) = heading {
                    sec.heading = h.clone();
                }
                sec.blocks = blocks.clone();
                change_notes.push(format!("Updated section '{section_id}'"));
            }
            ArtifactEditOp::AppendSection { section } => {
                let id = section.id.clone();
                updated.sections.push(section.clone());
                change_notes.push(format!("Added section '{id}'"));
            }
            ArtifactEditOp::RemoveSection { section_id } => {
                let before = updated.sections.len();
                updated.sections.retain(|s| s.id != *section_id);
                if updated.sections.len() == before {
                    return Err(WorkToolError::InvalidArgument(format!(
                        "cannot remove unknown section '{section_id}'"
                    )));
                }
                change_notes.push(format!("Removed section '{section_id}'"));
            }
            ArtifactEditOp::AppendBlockToSection { section_id, block } => {
                let sec = updated
                    .sections
                    .iter_mut()
                    .find(|s| s.id == *section_id)
                    .ok_or_else(|| {
                        WorkToolError::InvalidArgument(format!(
                            "cannot append block to unknown section '{section_id}'"
                        ))
                    })?;
                sec.blocks.push(block.clone());
                change_notes.push(format!("Appended block to section '{section_id}'"));
            }
            ArtifactEditOp::AddSourceRef { source } => {
                updated.sources.push(source.clone());
                change_notes.push(format!("Added source citation '{}'", source.label));
            }
        }
    }

    validate_artifact_spec(&updated)?;
    Ok((updated, change_notes))
}
