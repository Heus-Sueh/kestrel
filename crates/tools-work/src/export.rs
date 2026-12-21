//! Validated Artifact Export & Format Conversion Pipeline (`M11 §25`).
//!
//! Exports generated or ingested artifacts into supported target formats inside authorized
//! workspace boundaries, validates exported outputs via read-back verification, and rejects
//! unsupported conversions explicitly.

use std::path::Path;

use kestrel_core::goal_integrity::GoalContract;
use kestrel_core::resources::ArtifactValidationStatus;
use serde::{Deserialize, Serialize};

use crate::artifacts::{ArtifactSection, ContentBlock, StructuredArtifactSpec};
use crate::design::ArtifactThemeMode;
use crate::document::{DocumentFormat, parse_document_bytes};
use crate::error::WorkToolError;
use crate::rendering::{rasterize_svg_to_png, render_artifact, sha256_hex};
use crate::templates::{ArtifactOutputFormat, TemplateRegistry};
use crate::validation::{
    ArtifactValidationReport, resolve_workspace_path, validate_artifact_scope,
    validate_rendered_artifact,
};
use crate::web_artifacts::sanitize_svg;

/// Structured result returned after exporting and validating an artifact on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactExportResult {
    pub source_rel_path: String,
    pub target_rel_path: String,
    pub target_format: ArtifactOutputFormat,
    pub mime_type: String,
    pub bytes_written: usize,
    pub sha256: String,
    pub validation: ArtifactValidationReport,
}

/// Converts and exports `source_rel_path` to `target_rel_path` in `target_format` inside
/// `workspace_root`, enforcing Goal Contract scope validation and post-render read-back checks.
pub fn export_artifact_file(
    workspace_root: &Path,
    source_rel_path: &str,
    target_rel_path: &str,
    target_format: ArtifactOutputFormat,
    goal_contract: Option<&GoalContract>,
    allow_overwrite: bool,
) -> Result<ArtifactExportResult, WorkToolError> {
    let (norm_src, src_abs) = resolve_workspace_path(workspace_root, source_rel_path)?;
    if !src_abs.is_file() {
        return Err(WorkToolError::InvalidArgument(format!(
            "source artifact '{norm_src}' does not exist"
        )));
    }
    let scope = validate_artifact_scope(
        workspace_root,
        target_rel_path,
        goal_contract,
        allow_overwrite,
    )?;
    if scope.requires_explicit_approval {
        return Err(WorkToolError::ScopeViolation(format!(
            "export target '{}' already exists; pass allow_overwrite=true after explicit user approval",
            scope.normalized_rel_path
        )));
    }

    let src_bytes = std::fs::read(&src_abs)
        .map_err(|e| WorkToolError::Io(format!("failed reading '{norm_src}': {e}")))?;
    let src_name = src_abs
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let src_fmt = crate::document::detect_document_format(src_name, &src_bytes);

    let (rendered_bytes, validation) =
        if src_fmt == DocumentFormat::Svg && target_format == ArtifactOutputFormat::Png {
            let svg_text = String::from_utf8_lossy(&src_bytes);
            let sanitized = sanitize_svg(&svg_text)?;
            let png = rasterize_svg_to_png(&sanitized.sanitized_svg)?;
            let rendered = crate::rendering::RenderedArtifact {
                format: ArtifactOutputFormat::Png,
                mime_type: "image/png".to_owned(),
                suggested_extension: "png".to_owned(),
                template_id: "direct-svg-raster".to_owned(),
                template_version: "1.0.0".to_owned(),
                sha256: sha256_hex(&png),
                bytes: png.clone(),
                lifecycle_stage: kestrel_core::resources::ArtifactLifecycleStage::Rendered,
                warnings: Vec::new(),
            };
            let report = validate_rendered_artifact(&rendered, None);
            (png, report)
        } else if matches!(
            (src_fmt, target_format),
            (DocumentFormat::Markdown, ArtifactOutputFormat::Markdown)
                | (DocumentFormat::Csv, ArtifactOutputFormat::Csv)
                | (DocumentFormat::Html, ArtifactOutputFormat::Html)
                | (DocumentFormat::Css, ArtifactOutputFormat::Css)
                | (DocumentFormat::Svg, ArtifactOutputFormat::Svg)
                | (DocumentFormat::Mermaid, ArtifactOutputFormat::Mermaid)
                | (DocumentFormat::Latex, ArtifactOutputFormat::Latex)
        ) {
            let rendered = crate::rendering::RenderedArtifact {
                format: target_format,
                mime_type: target_format.mime_type().to_owned(),
                suggested_extension: target_format.extension().to_owned(),
                template_id: "direct-copy".to_owned(),
                template_version: "1.0.0".to_owned(),
                sha256: sha256_hex(&src_bytes),
                bytes: src_bytes.clone(),
                lifecycle_stage: kestrel_core::resources::ArtifactLifecycleStage::Rendered,
                warnings: Vec::new(),
            };
            let report = validate_rendered_artifact(&rendered, None);
            (src_bytes, report)
        } else {
            // Parse source into structured sections/tables and render deterministically into target format.
            let parsed = parse_document_bytes(src_name, &src_bytes)?;
            let spec = parsed_document_to_spec(&parsed, target_format);
            let registry = TemplateRegistry::with_builtins();
            let rendered = render_artifact(&spec, &registry)?;
            let report = validate_rendered_artifact(&rendered, Some(&spec));
            (rendered.bytes, report)
        };

    if validation.status == ArtifactValidationStatus::Failed {
        return Err(WorkToolError::ArtifactValidation(format!(
            "exported artifact failed validation: {}",
            validation.errors.join("; ")
        )));
    }

    let target_abs = workspace_root.join(&scope.normalized_rel_path);
    if let Some(parent) = target_abs.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| WorkToolError::Io(format!("failed creating export parent dir: {e}")))?;
    }
    std::fs::write(&target_abs, &rendered_bytes)
        .map_err(|e| WorkToolError::Io(format!("failed writing exported artifact: {e}")))?;

    Ok(ArtifactExportResult {
        source_rel_path: norm_src,
        target_rel_path: scope.normalized_rel_path,
        target_format,
        mime_type: target_format.mime_type().to_owned(),
        bytes_written: rendered_bytes.len(),
        sha256: sha256_hex(&rendered_bytes),
        validation,
    })
}

fn parsed_document_to_spec(
    parsed: &crate::document::ParsedDocument,
    target_format: ArtifactOutputFormat,
) -> StructuredArtifactSpec {
    let mut sections = Vec::new();
    for (idx, sec) in parsed.sections.iter().enumerate() {
        let mut blocks = Vec::new();
        if !sec.content.trim().is_empty() {
            for para in sec.content.split("\n\n") {
                let p = para.trim();
                if !p.is_empty() {
                    blocks.push(ContentBlock::Paragraph { text: p.to_owned() });
                }
            }
        }
        sections.push(ArtifactSection {
            id: format!("sec_{}", idx + 1),
            heading: sec.title.clone(),
            level: sec.level.clamp(1, 6),
            blocks,
            speaker_notes: None,
        });
    }
    for (idx, tbl) in parsed.tables.iter().enumerate() {
        let block = ContentBlock::Table {
            title: Some(tbl.name.clone()),
            headers: tbl.headers.clone(),
            rows: tbl.rows.clone(),
            formulas: tbl.formulas.clone(),
            column_types: Vec::new(),
        };
        if let Some(first) = sections.get_mut(idx) {
            first.blocks.push(block);
        } else {
            sections.push(ArtifactSection {
                id: format!("table_sec_{}", idx + 1),
                heading: tbl.name.clone(),
                level: 1,
                blocks: vec![block],
                speaker_notes: None,
            });
        }
    }
    if sections.is_empty() {
        sections.push(ArtifactSection {
            id: "sec_1".to_owned(),
            heading: parsed.filename.clone(),
            level: 1,
            blocks: vec![ContentBlock::Paragraph {
                text: parsed.combined_text(32_768),
            }],
            speaker_notes: None,
        });
    }

    StructuredArtifactSpec {
        schema_version: crate::artifacts::CURRENT_ARTIFACT_SCHEMA_VERSION,
        title: parsed
            .title
            .clone()
            .unwrap_or_else(|| parsed.filename.clone()),
        subtitle: None,
        author: parsed.metadata.get("author").cloned(),
        summary: None,
        template_id: None,
        theme: ArtifactThemeMode::Light,
        target_format,
        metadata: parsed.metadata.clone(),
        sections,
        sources: Vec::new(),
    }
}
