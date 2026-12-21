//! Multi-stage Artifact Validation, Deterministic Goal Contract Scope Enforcement, and
//! Structural Version Comparison / Diff (`M11 §18, §19, §24`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kestrel_core::goal_integrity::GoalContract;
use kestrel_core::resources::{
    ArtifactLifecycleStage, ArtifactValidationStatus, validate_safe_relative_path,
};
use serde::{Deserialize, Serialize};

use crate::artifacts::StructuredArtifactSpec;
use crate::diagrams::validate_mermaid_source;
use crate::document::{DocumentFormat, detect_document_format, parse_document_bytes};
use crate::error::WorkToolError;
use crate::rendering::{RenderedArtifact, sha256_hex};
use crate::templates::ArtifactOutputFormat;
use crate::web_artifacts::{sanitize_html_for_preview, sanitize_svg, validate_safe_css};

/// Outcome of multi-stage post-render artifact validation (`M11 §18`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactValidationReport {
    pub status: ArtifactValidationStatus,
    pub lifecycle_stage: ArtifactLifecycleStage,
    pub format_verified: bool,
    pub readback_verified: bool,
    pub security_verified: bool,
    pub checks_passed: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

/// Validates a [`RenderedArtifact`] through format integrity, read-back parsing, content
/// consistency, and security checks — never marking valid solely because bytes were written.
#[must_use]
pub fn validate_rendered_artifact(
    rendered: &RenderedArtifact,
    spec: Option<&StructuredArtifactSpec>,
) -> ArtifactValidationReport {
    let mut checks_passed = Vec::new();
    let mut warnings = rendered.warnings.clone();
    let mut errors = Vec::new();
    let mut format_verified = false;
    let mut readback_verified = false;
    let mut security_verified = true;

    if rendered.bytes.is_empty() {
        errors.push("rendered artifact is empty (0 bytes)".to_owned());
        return ArtifactValidationReport {
            status: ArtifactValidationStatus::Failed,
            lifecycle_stage: ArtifactLifecycleStage::Rendered,
            format_verified,
            readback_verified,
            security_verified,
            checks_passed,
            warnings,
            errors,
        };
    }
    checks_passed.push(format!(
        "non-empty payload ({} bytes)",
        rendered.bytes.len()
    ));

    let probe_name = format!("artifact.{}", rendered.suggested_extension);
    match rendered.format {
        ArtifactOutputFormat::Png => {
            if rendered
                .bytes
                .starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
            {
                format_verified = true;
                readback_verified = true;
                checks_passed.push("PNG signature verified".to_owned());
            } else {
                errors.push("rendered PNG is missing valid PNG magic signature".to_owned());
            }
        }
        ArtifactOutputFormat::Css => match std::str::from_utf8(&rendered.bytes) {
            Ok(css) => {
                format_verified = true;
                readback_verified = true;
                if let Err(err) = validate_safe_css(css) {
                    security_verified = false;
                    errors.push(err.to_string());
                } else {
                    checks_passed.push("CSS safety and UTF-8 integrity verified".to_owned());
                }
            }
            Err(_) => errors.push("rendered CSS is not valid UTF-8".to_owned()),
        },
        ArtifactOutputFormat::Mermaid => match std::str::from_utf8(&rendered.bytes) {
            Ok(src) => match validate_mermaid_source(src) {
                Ok(_) => {
                    format_verified = true;
                    readback_verified = true;
                    checks_passed.push("Mermaid syntax and directive sandbox verified".to_owned());
                }
                Err(err) => {
                    security_verified = false;
                    errors.push(err.to_string());
                }
            },
            Err(_) => errors.push("rendered Mermaid source is not valid UTF-8".to_owned()),
        },
        ArtifactOutputFormat::Svg => match std::str::from_utf8(&rendered.bytes) {
            Ok(svg) => {
                format_verified =
                    detect_document_format(&probe_name, &rendered.bytes) == DocumentFormat::Svg;
                match sanitize_svg(svg) {
                    Ok(clean) => {
                        readback_verified = true;
                        if !clean.stripped_items.is_empty() {
                            security_verified = false;
                            errors.push(format!(
                                "rendered SVG still contained unsafe constructs: {}",
                                clean.stripped_items.join(", ")
                            ));
                        } else {
                            checks_passed
                                .push("SVG structure and security audit passed".to_owned());
                        }
                    }
                    Err(err) => {
                        security_verified = false;
                        errors.push(err.to_string());
                    }
                }
            }
            Err(_) => errors.push("rendered SVG is not valid UTF-8".to_owned()),
        },
        ArtifactOutputFormat::Html => match std::str::from_utf8(&rendered.bytes) {
            Ok(html) => {
                format_verified =
                    detect_document_format(&probe_name, &rendered.bytes) == DocumentFormat::Html;
                match sanitize_html_for_preview(html) {
                    Ok(preview) => {
                        readback_verified = true;
                        if !html.contains("Content-Security-Policy") {
                            warnings.push("HTML artifact lacks embedded CSP meta tag".to_owned());
                        }
                        if preview.plain_text_fallback.is_empty() {
                            warnings.push("HTML static fallback text is empty".to_owned());
                        }
                        checks_passed.push("HTML read-back and CSP boundary verified".to_owned());
                    }
                    Err(err) => {
                        security_verified = false;
                        errors.push(err.to_string());
                    }
                }
            }
            Err(_) => errors.push("rendered HTML is not valid UTF-8".to_owned()),
        },
        _ => match parse_document_bytes(&probe_name, &rendered.bytes) {
            Ok(parsed) => {
                format_verified = true;
                readback_verified = true;
                checks_passed.push(format!(
                    "read-back parsed cleanly as {} ({} sections, {} tables)",
                    parsed.format.as_str(),
                    parsed.sections.len(),
                    parsed.tables.len()
                ));
                if let Some(s) = spec {
                    if matches!(rendered.format, ArtifactOutputFormat::Pptx)
                        && parsed.sections.len() < s.sections.len()
                    {
                        errors.push(format!(
                            "PPTX slide count mismatch: expected {}, parsed {}",
                            s.sections.len(),
                            parsed.sections.len()
                        ));
                    }
                    if matches!(rendered.format, ArtifactOutputFormat::Pdf) && parsed.needs_ocr {
                        errors.push(
                            "rendered PDF failed text-accessibility read-back check".to_owned(),
                        );
                    }
                }
            }
            Err(err) => {
                errors.push(format!("read-back parse failed: {err}"));
            }
        },
    }

    let (status, lifecycle_stage) = if !errors.is_empty() {
        (
            ArtifactValidationStatus::Failed,
            ArtifactLifecycleStage::Rendered,
        )
    } else if !warnings.is_empty() {
        (
            ArtifactValidationStatus::PassedWithWarnings,
            ArtifactLifecycleStage::Validated,
        )
    } else {
        (
            ArtifactValidationStatus::Passed,
            ArtifactLifecycleStage::Validated,
        )
    };

    ArtifactValidationReport {
        status,
        lifecycle_stage,
        format_verified,
        readback_verified,
        security_verified,
        checks_passed,
        warnings,
        errors,
    }
}

// ---------------------------------------------------------------------------
// Artifact Scope Validation (`M11 §19, §20`) — Deterministic Goal Contract Gate
// ---------------------------------------------------------------------------

/// Decision returned by deterministic Artifact Scope Validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeValidationDecision {
    pub allowed: bool,
    pub requires_explicit_approval: bool,
    pub normalized_rel_path: String,
    pub overwrites_existing_file: bool,
    pub reasons: Vec<String>,
}

/// Validates a target artifact path deterministically against the active workspace root,
/// existing files (preventing silent source overwrites), and optional M10.6a [`GoalContract`].
pub fn validate_artifact_scope(
    workspace_root: &Path,
    raw_rel_path: &str,
    goal_contract: Option<&GoalContract>,
    explicit_overwrite_approved: bool,
) -> Result<ScopeValidationDecision, WorkToolError> {
    let normalized =
        validate_safe_relative_path(raw_rel_path).map_err(WorkToolError::PathViolation)?;

    let canonical_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let candidate = canonical_root.join(&normalized);
    // Reject symlink escape if parent exists.
    if let Some(parent) = candidate.parent()
        && parent.exists()
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
        && !canon_parent.starts_with(&canonical_root)
    {
        return Err(WorkToolError::PathViolation(format!(
            "destination '{normalized}' resolves outside the authorized workspace root"
        )));
    }

    let mut reasons = Vec::new();
    let mut requires_explicit_approval = false;

    if let Some(contract) = goal_contract {
        if !contract.scope.allow_mutations {
            return Err(WorkToolError::ScopeViolation(format!(
                "Goal Contract '{}' is read-only; artifact mutation to '{normalized}' is forbidden",
                contract.id
            )));
        }
        for forbidden in &contract.scope.denied_path_prefixes {
            let f = forbidden.trim_matches('/');
            if !f.is_empty() && (normalized == f || normalized.starts_with(&format!("{f}/"))) {
                return Err(WorkToolError::ScopeViolation(format!(
                    "destination '{normalized}' matches forbidden path '{f}' in Goal Contract '{}'",
                    contract.id
                )));
            }
        }
        if !contract.scope.allowed_path_prefixes.is_empty() {
            let in_allowed = contract.scope.allowed_path_prefixes.iter().any(|allowed| {
                let a = allowed.trim_matches('/');
                a == "."
                    || a.is_empty()
                    || normalized == a
                    || normalized.starts_with(&format!("{a}/"))
            });
            if !in_allowed {
                return Err(WorkToolError::ScopeViolation(format!(
                    "destination '{normalized}' is outside Goal Contract '{}' allowed_path_prefixes",
                    contract.id
                )));
            }
        }
        reasons.push(format!("Verified against Goal Contract '{}'", contract.id));
    }

    let overwrites_existing_file = candidate.exists();
    if overwrites_existing_file && !explicit_overwrite_approved {
        requires_explicit_approval = true;
        reasons.push(format!(
            "Target '{normalized}' already exists; explicit user approval or staging is required before replacing existing files."
        ));
    }

    Ok(ScopeValidationDecision {
        allowed: true,
        requires_explicit_approval,
        normalized_rel_path: normalized,
        overwrites_existing_file,
        reasons,
    })
}

/// Resolves a safe workspace-relative path cleanly inside `workspace_root`.
pub fn resolve_workspace_path(
    workspace_root: &Path,
    raw_rel_path: &str,
) -> Result<(String, PathBuf), WorkToolError> {
    let normalized =
        validate_safe_relative_path(raw_rel_path).map_err(WorkToolError::PathViolation)?;
    let canon_root = std::fs::canonicalize(workspace_root)
        .map_err(|e| WorkToolError::Io(format!("cannot canonicalize workspace root: {e}")))?;
    let target = canon_root.join(&normalized);
    if target.exists() {
        let canon_target = std::fs::canonicalize(&target).map_err(|e| {
            WorkToolError::Io(format!("cannot resolve '{}': {e}", target.display()))
        })?;
        if !canon_target.starts_with(&canon_root) {
            return Err(WorkToolError::PathViolation(format!(
                "path '{normalized}' escapes the active workspace root via symlink"
            )));
        }
        return Ok((normalized, canon_target));
    }
    Ok((normalized, target))
}

// ---------------------------------------------------------------------------
// Structural Version Comparison & Diff (`M11 §24`)
// ---------------------------------------------------------------------------

/// Structured diff report comparing two versions of an artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactDiffReport {
    pub base_label: String,
    pub target_label: String,
    pub format: String,
    pub comparison_mode: String,
    pub summary: String,
    pub changes: Vec<String>,
    pub unified_diff: String,
    pub base_sha256: String,
    pub target_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation_note: Option<String>,
}

/// Compares two artifact versions structurally (spreadsheets, presentations, documents, text,
/// HTML/CSS/SVG/Mermaid/LaTeX) or falls back to metadata comparison with an explicit limitation
/// notice for opaque binaries (`M11 §24`).
#[must_use]
pub fn compare_artifact_bytes(
    base_label: &str,
    base_filename: &str,
    base_bytes: &[u8],
    target_label: &str,
    target_filename: &str,
    target_bytes: &[u8],
) -> ArtifactDiffReport {
    let base_sha = sha256_hex(base_bytes);
    let target_sha = sha256_hex(target_bytes);
    let fmt = detect_document_format(target_filename, target_bytes);

    match fmt {
        DocumentFormat::Xlsx | DocumentFormat::Csv => {
            if let (Ok(base_doc), Ok(target_doc)) = (
                parse_document_bytes(base_filename, base_bytes),
                parse_document_bytes(target_filename, target_bytes),
            ) {
                return diff_spreadsheets(
                    base_label,
                    &base_doc,
                    &base_sha,
                    target_label,
                    &target_doc,
                    &target_sha,
                    fmt.as_str(),
                );
            }
        }
        DocumentFormat::Pptx => {
            if let (Ok(base_doc), Ok(target_doc)) = (
                parse_document_bytes(base_filename, base_bytes),
                parse_document_bytes(target_filename, target_bytes),
            ) {
                return diff_presentations(
                    base_label,
                    &base_doc,
                    &base_sha,
                    target_label,
                    &target_doc,
                    &target_sha,
                );
            }
        }
        DocumentFormat::Docx | DocumentFormat::Pdf => {
            if let (Ok(base_doc), Ok(target_doc)) = (
                parse_document_bytes(base_filename, base_bytes),
                parse_document_bytes(target_filename, target_bytes),
            ) {
                let b_text = base_doc.combined_text(256 * 1024);
                let t_text = target_doc.combined_text(256 * 1024);
                return diff_text_versions(
                    base_label,
                    &b_text,
                    &base_sha,
                    target_label,
                    &t_text,
                    &target_sha,
                    fmt.as_str(),
                    "extracted_document_text",
                );
            }
        }
        DocumentFormat::Markdown
        | DocumentFormat::PlainText
        | DocumentFormat::Html
        | DocumentFormat::Css
        | DocumentFormat::Svg
        | DocumentFormat::Mermaid
        | DocumentFormat::Latex => {
            let b_text = String::from_utf8_lossy(base_bytes);
            let t_text = String::from_utf8_lossy(target_bytes);
            return diff_text_versions(
                base_label,
                &b_text,
                &base_sha,
                target_label,
                &t_text,
                &target_sha,
                fmt.as_str(),
                "text_structural",
            );
        }
        _ => {}
    }

    let size_diff = (target_bytes.len() as i64) - (base_bytes.len() as i64);
    let summary = format!(
        "Binary metadata comparison ({}): {} B -> {} B (delta {:+} B; SHA-256 {})",
        fmt.as_str(),
        base_bytes.len(),
        target_bytes.len(),
        size_diff,
        if base_sha == target_sha {
            "identical"
        } else {
            "changed"
        }
    );
    ArtifactDiffReport {
        base_label: base_label.to_owned(),
        target_label: target_label.to_owned(),
        format: fmt.as_str().to_owned(),
        comparison_mode: "binary_metadata".to_owned(),
        summary: summary.clone(),
        changes: vec![summary],
        unified_diff: format!(
            "--- {base_label}\n+++ {target_label}\n@@ -1,2 +1,2 @@\n-bytes: {}\n-sha256: {base_sha}\n+bytes: {}\n+sha256: {target_sha}\n",
            base_bytes.len(),
            target_bytes.len()
        ),
        base_sha256: base_sha,
        target_sha256: target_sha,
        limitation_note: Some(
            "Structural comparison is unavailable for this binary format; only byte-level metadata is shown (hash equality does not guarantee semantic equivalence across re-encoded formats)."
                .to_owned(),
        ),
    }
}

fn diff_spreadsheets(
    base_label: &str,
    base_doc: &crate::document::ParsedDocument,
    base_sha: &str,
    target_label: &str,
    target_doc: &crate::document::ParsedDocument,
    target_sha: &str,
    format: &str,
) -> ArtifactDiffReport {
    let base_map: BTreeMap<&str, &crate::document::ExtractedTable> = base_doc
        .tables
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();
    let target_map: BTreeMap<&str, &crate::document::ExtractedTable> = target_doc
        .tables
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();
    let all_sheets: BTreeSet<&str> = base_map.keys().chain(target_map.keys()).copied().collect();

    let mut changes = Vec::new();
    let mut diff_lines = vec![format!("--- {base_label}"), format!("+++ {target_label}")];

    for sheet in all_sheets {
        match (base_map.get(sheet), target_map.get(sheet)) {
            (None, Some(t)) => {
                let msg = format!(
                    "Added worksheet '{sheet}' ({} columns, {} rows)",
                    t.headers.len(),
                    t.rows.len()
                );
                changes.push(msg.clone());
                diff_lines.push(format!("+ {msg}"));
            }
            (Some(b), None) => {
                let msg = format!(
                    "Removed worksheet '{sheet}' ({} columns, {} rows)",
                    b.headers.len(),
                    b.rows.len()
                );
                changes.push(msg.clone());
                diff_lines.push(format!("- {msg}"));
            }
            (Some(b), Some(t)) => {
                if b.headers != t.headers {
                    let msg = format!(
                        "Worksheet '{sheet}' headers changed: [{}] -> [{}]",
                        b.headers.join(", "),
                        t.headers.join(", ")
                    );
                    changes.push(msg.clone());
                    diff_lines.push(format!("- {sheet} headers: {}", b.headers.join(", ")));
                    diff_lines.push(format!("+ {sheet} headers: {}", t.headers.join(", ")));
                }
                if b.rows.len() != t.rows.len() {
                    let msg = format!(
                        "Worksheet '{sheet}' row count changed: {} -> {}",
                        b.rows.len(),
                        t.rows.len()
                    );
                    changes.push(msg);
                }
                let max_r = b.rows.len().max(t.rows.len());
                let mut cell_diffs = 0usize;
                for r in 0..max_r {
                    let br = b.rows.get(r);
                    let tr = t.rows.get(r);
                    if br != tr {
                        let max_c = br.map_or(0, Vec::len).max(tr.map_or(0, Vec::len));
                        for c in 0..max_c {
                            let bv = br.and_then(|x| x.get(c)).map(String::as_str).unwrap_or("");
                            let tv = tr.and_then(|x| x.get(c)).map(String::as_str).unwrap_or("");
                            if bv != tv {
                                cell_diffs += 1;
                                if cell_diffs <= 50 {
                                    let coord = crate::document::excel_cell_coord(r + 1, c);
                                    diff_lines.push(format!("- {sheet}!{coord}: {bv}"));
                                    diff_lines.push(format!("+ {sheet}!{coord}: {tv}"));
                                }
                            }
                        }
                    }
                }
                if cell_diffs > 0 {
                    changes.push(format!(
                        "Worksheet '{sheet}': {cell_diffs} cell value(s) changed"
                    ));
                }
            }
            (None, None) => {}
        }
    }

    let summary = if changes.is_empty() {
        "No spreadsheet structural or cell differences detected.".to_owned()
    } else {
        changes.join("; ")
    };

    ArtifactDiffReport {
        base_label: base_label.to_owned(),
        target_label: target_label.to_owned(),
        format: format.to_owned(),
        comparison_mode: "spreadsheet_structural".to_owned(),
        summary,
        changes,
        unified_diff: diff_lines.join("\n"),
        base_sha256: base_sha.to_owned(),
        target_sha256: target_sha.to_owned(),
        limitation_note: None,
    }
}

fn diff_presentations(
    base_label: &str,
    base_doc: &crate::document::ParsedDocument,
    base_sha: &str,
    target_label: &str,
    target_doc: &crate::document::ParsedDocument,
    target_sha: &str,
) -> ArtifactDiffReport {
    let mut changes = Vec::new();
    let mut diff_lines = vec![format!("--- {base_label}"), format!("+++ {target_label}")];
    let max_slides = base_doc.sections.len().max(target_doc.sections.len());

    for idx in 0..max_slides {
        let slide_num = idx + 1;
        match (base_doc.sections.get(idx), target_doc.sections.get(idx)) {
            (None, Some(t)) => {
                let msg = format!("Added Slide {slide_num}: '{}'", t.title);
                changes.push(msg.clone());
                diff_lines.push(format!("+ Slide {slide_num}: {}", t.title));
            }
            (Some(b), None) => {
                let msg = format!("Removed Slide {slide_num}: '{}'", b.title);
                changes.push(msg.clone());
                diff_lines.push(format!("- Slide {slide_num}: {}", b.title));
            }
            (Some(b), Some(t)) => {
                if b.title != t.title || b.content != t.content {
                    changes.push(format!(
                        "Modified Slide {slide_num}: '{}' -> '{}'",
                        b.title, t.title
                    ));
                    diff_lines.push(format!("- Slide {slide_num} [{}]: {}", b.title, b.content));
                    diff_lines.push(format!("+ Slide {slide_num} [{}]: {}", t.title, t.content));
                }
            }
            (None, None) => {}
        }
    }

    let summary = if changes.is_empty() {
        format!(
            "No slide differences across {} slides.",
            target_doc.sections.len()
        )
    } else {
        changes.join("; ")
    };

    ArtifactDiffReport {
        base_label: base_label.to_owned(),
        target_label: target_label.to_owned(),
        format: "pptx".to_owned(),
        comparison_mode: "presentation_slides".to_owned(),
        summary,
        changes,
        unified_diff: diff_lines.join("\n"),
        base_sha256: base_sha.to_owned(),
        target_sha256: target_sha.to_owned(),
        limitation_note: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_text_versions(
    base_label: &str,
    base_text: &str,
    base_sha: &str,
    target_label: &str,
    target_text: &str,
    target_sha: &str,
    format: &str,
    mode: &str,
) -> ArtifactDiffReport {
    let base_lines: Vec<&str> = base_text.lines().collect();
    let target_lines: Vec<&str> = target_text.lines().collect();

    let mut added = 0usize;
    let mut removed = 0usize;
    let mut out = vec![
        format!("--- {base_label}"),
        format!("+++ {target_label}"),
        format!("@@ -1,{} +1,{} @@", base_lines.len(), target_lines.len()),
    ];

    let max_len = base_lines.len().max(target_lines.len());
    for i in 0..max_len {
        let b = base_lines.get(i).copied();
        let t = target_lines.get(i).copied();
        if b == t {
            if let Some(line) = b {
                out.push(format!(" {line}"));
            }
        } else {
            if let Some(bl) = b {
                removed += 1;
                out.push(format!("-{bl}"));
            }
            if let Some(tl) = t {
                added += 1;
                out.push(format!("+{tl}"));
            }
        }
    }

    let summary = if added == 0 && removed == 0 {
        "No textual changes detected.".to_owned()
    } else {
        format!("+{added} line(s), -{removed} line(s) changed ({mode})")
    };

    ArtifactDiffReport {
        base_label: base_label.to_owned(),
        target_label: target_label.to_owned(),
        format: format.to_owned(),
        comparison_mode: mode.to_owned(),
        summary: summary.clone(),
        changes: vec![summary],
        unified_diff: out.join("\n"),
        base_sha256: base_sha.to_owned(),
        target_sha256: target_sha.to_owned(),
        limitation_note: None,
    }
}

/// Returns `true` when `bytes` is a valid DOCX archive containing basic styling,
/// font defaults, page margins, and table borders in OOXML.
#[must_use]
pub fn has_styled_docx_ooxml(bytes: &[u8]) -> bool {
    let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
        return false;
    };
    let mut styles = String::new();
    let mut doc = String::new();
    if let Ok(mut f) = archive.by_name("word/styles.xml") {
        let _ = std::io::Read::read_to_string(&mut f, &mut styles);
    }
    if let Ok(mut f) = archive.by_name("word/document.xml") {
        let _ = std::io::Read::read_to_string(&mut f, &mut doc);
    }
    styles.contains("<w:docDefaults>")
        && styles.contains("<w:rFonts")
        && doc.contains("<w:pgMar")
        && doc.contains("<w:tblBorders>")
}
