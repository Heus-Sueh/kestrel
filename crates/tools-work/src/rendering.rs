//! Shared Deterministic Rust Artifact Renderers (`M11 §11.3, §12`).
//!
//! Renders validated [`StructuredArtifactSpec`] documents deterministically into Markdown,
//! CSV, XLSX (`rust_xlsxwriter`), DOCX (OOXML), PPTX (OOXML), PDF 1.4, HTML, and LaTeX
//! without executing arbitrary model-generated code.

use std::fmt::Write as _;
use std::io::{Cursor, Write as IoWrite};

use kestrel_core::resources::ArtifactLifecycleStage;
use rust_xlsxwriter::{Format, Workbook};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::artifacts::{ContentBlock, StructuredArtifactSpec, validate_artifact_spec};
use crate::design::DesignTokens;
use crate::error::WorkToolError;
use crate::latex::render_latex_source;
use crate::templates::{ArtifactOutputFormat, ArtifactTemplate, TemplateRegistry};
use crate::web_artifacts::{render_structured_html_page, sanitize_svg};

/// Output produced by the deterministic rendering layer (before read-back validation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedArtifact {
    pub format: ArtifactOutputFormat,
    pub mime_type: String,
    pub suggested_extension: String,
    pub template_id: String,
    pub template_version: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub lifecycle_stage: ArtifactLifecycleStage,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Deterministic unified rendering entry point (`M11 §11.3`).
pub fn render_artifact(
    spec: &StructuredArtifactSpec,
    registry: &TemplateRegistry,
) -> Result<RenderedArtifact, WorkToolError> {
    validate_artifact_spec(spec)?;
    let template = registry.resolve_for_format(spec.template_id.as_deref(), spec.target_format)?;
    let tokens = DesignTokens::for_mode(spec.theme);
    let mut warnings = Vec::new();

    let bytes = match spec.target_format {
        ArtifactOutputFormat::Markdown => render_markdown(spec).into_bytes(),
        ArtifactOutputFormat::Csv => render_csv(spec, &mut warnings)?.into_bytes(),
        ArtifactOutputFormat::Xlsx => render_xlsx(spec, template, &mut warnings)?,
        ArtifactOutputFormat::Docx => render_docx(spec, template)?,
        ArtifactOutputFormat::Pptx => render_pptx(spec, template)?,
        ArtifactOutputFormat::Pdf => render_pdf(spec, template)?,
        ArtifactOutputFormat::Html => render_structured_html_page(spec, &tokens).into_bytes(),
        ArtifactOutputFormat::Css => tokens.to_css_variables().into_bytes(),
        ArtifactOutputFormat::Latex => render_latex_source(spec).into_bytes(),
        ArtifactOutputFormat::Svg => {
            let svg = render_spec_summary_svg(spec, &tokens);
            let sanitized = sanitize_svg(&svg)?;
            sanitized.sanitized_svg.into_bytes()
        }
        ArtifactOutputFormat::Mermaid => extract_first_mermaid(spec)?.into_bytes(),
        ArtifactOutputFormat::Png => {
            let svg = render_spec_summary_svg(spec, &tokens);
            let sanitized = sanitize_svg(&svg)?;
            rasterize_svg_to_png(&sanitized.sanitized_svg)?
        }
    };

    let sha256 = sha256_hex(&bytes);
    Ok(RenderedArtifact {
        format: spec.target_format,
        mime_type: spec.target_format.mime_type().to_owned(),
        suggested_extension: spec.target_format.extension().to_owned(),
        template_id: template.id.clone(),
        template_version: template.schema_version.clone(),
        bytes,
        sha256,
        lifecycle_stage: ArtifactLifecycleStage::Rendered,
        warnings,
    })
}

/// Rasterizes a sanitized SVG string deterministically into PNG bytes via `usvg` + `resvg` + `tiny-skia`.
pub fn rasterize_svg_to_png(svg: &str) -> Result<Vec<u8>, WorkToolError> {
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_str(svg, &opt).map_err(|e| {
        WorkToolError::Rendering(format!("failed parsing SVG for PNG rasterization: {e}"))
    })?;
    let size = tree.size().to_int_size();
    let w = size.width().clamp(1, 4096);
    let h = size.height().clamp(1, 4096);
    let mut pixmap = tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| WorkToolError::Rendering("failed allocating PNG pixmap".to_owned()))?;
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
    pixmap
        .encode_png()
        .map_err(|e| WorkToolError::Rendering(format!("PNG encoding failed: {e}")))
}

// ---------------------------------------------------------------------------
// 1. Markdown Renderer
// ---------------------------------------------------------------------------

#[must_use]
pub fn render_markdown(spec: &StructuredArtifactSpec) -> String {
    let mut out = String::new();
    let _ = writeln!(&mut out, "# {}\n", spec.title.trim());
    if let Some(ref sub) = spec.subtitle {
        let _ = writeln!(&mut out, "*{}*\n", sub.trim());
    }
    if let Some(ref summary) = spec.summary {
        let _ = writeln!(&mut out, "> **Summary:** {}\n", summary.trim());
    }

    for sec in &spec.sections {
        let hashes = "#".repeat(usize::from(sec.level.clamp(1, 6)) + 1);
        let hashes = &hashes[..hashes.len().min(6)];
        let _ = writeln!(&mut out, "{hashes} {}\n", sec.heading.trim());
        for block in &sec.blocks {
            match block {
                ContentBlock::Heading { level, text } => {
                    let h = "#".repeat(usize::from((*level).clamp(1, 6)));
                    let _ = writeln!(&mut out, "{h} {text}\n");
                }
                ContentBlock::Paragraph { text } => {
                    let _ = writeln!(&mut out, "{text}\n");
                }
                ContentBlock::List { ordered, items } => {
                    for (idx, item) in items.iter().enumerate() {
                        if *ordered {
                            let _ = writeln!(&mut out, "{}. {item}", idx + 1);
                        } else {
                            let _ = writeln!(&mut out, "- {item}");
                        }
                    }
                    out.push('\n');
                }
                ContentBlock::Table {
                    title,
                    headers,
                    rows,
                    ..
                } => {
                    if let Some(t) = title {
                        let _ = writeln!(&mut out, "**{t}**\n");
                    }
                    let _ = writeln!(&mut out, "| {} |", headers.join(" | "));
                    let sep = vec!["---"; headers.len()].join(" | ");
                    let _ = writeln!(&mut out, "| {sep} |");
                    for row in rows {
                        let escaped: Vec<String> =
                            row.iter().map(|c| c.replace('|', "\\|")).collect();
                        let _ = writeln!(&mut out, "| {} |", escaped.join(" | "));
                    }
                    out.push('\n');
                }
                ContentBlock::CodeBlock { language, code } => {
                    let lang = language.as_deref().unwrap_or("");
                    let _ = writeln!(&mut out, "```{lang}\n{code}\n```\n");
                }
                ContentBlock::Equation { latex, display } => {
                    if *display {
                        let _ = writeln!(&mut out, "$$\n{}\n$$\n", latex.trim());
                    } else {
                        let _ = writeln!(&mut out, "${}$\n", latex.trim());
                    }
                }
                ContentBlock::Citation { key, text, .. } => {
                    let _ = writeln!(&mut out, "[^{key}]: {text}\n");
                }
                ContentBlock::Callout { kind, title, body } => {
                    let _ = writeln!(
                        &mut out,
                        "> [!{}]\n> **{}** — {}\n",
                        kind.to_uppercase(),
                        title,
                        body
                    );
                }
                ContentBlock::Link { label, url } => {
                    let _ = writeln!(&mut out, "[{label}]({url})\n");
                }
                ContentBlock::ImageRef {
                    resource_id,
                    alt,
                    caption,
                } => {
                    let _ = writeln!(&mut out, "![{alt}](resource://{resource_id})");
                    if let Some(cap) = caption {
                        let _ = writeln!(&mut out, "*{cap}*");
                    }
                    out.push('\n');
                }
                ContentBlock::ChartRef {
                    chart_id, title, ..
                } => {
                    let _ = writeln!(&mut out, "*[Chart: {title} (`{chart_id}`)]*\n");
                }
                ContentBlock::DiagramRef {
                    diagram_id,
                    title,
                    mermaid_source,
                    ..
                } => {
                    let _ = writeln!(&mut out, "**{title}** (`{diagram_id}`)\n");
                    if let Some(src) = mermaid_source {
                        let _ = writeln!(&mut out, "```mermaid\n{src}\n```\n");
                    }
                }
                ContentBlock::EmbeddedArtifactRef { resource_id, label } => {
                    let _ = writeln!(&mut out, "[Artifact: {label} (`{resource_id}`)]\n");
                }
            }
        }
    }

    if !spec.sources.is_empty() {
        out.push_str("## Sources\n\n");
        for src in &spec.sources {
            if let Some(ref loc) = src.location {
                let _ = writeln!(
                    &mut out,
                    "- **{}** ({loc}) — `{}`",
                    src.label, src.resource_id
                );
            } else {
                let _ = writeln!(&mut out, "- **{}** — `{}`", src.label, src.resource_id);
            }
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// 2. CSV Renderer (RFC-4180 compliant quoting & stable column ordering)
// ---------------------------------------------------------------------------

fn render_csv(
    spec: &StructuredArtifactSpec,
    warnings: &mut Vec<String>,
) -> Result<String, WorkToolError> {
    let mut tables: Vec<(&[String], &[Vec<String>])> = Vec::new();
    for sec in &spec.sections {
        for block in &sec.blocks {
            if let ContentBlock::Table { headers, rows, .. } = block {
                tables.push((headers.as_slice(), rows.as_slice()));
            }
        }
    }
    if tables.is_empty() {
        // Fallback: serialize sections as a clean 2-column CSV (section, content).
        warnings
            .push("No explicit table block found; serialized sections into tabular CSV".to_owned());
        let mut out = String::from("section,content\n");
        for sec in &spec.sections {
            let text = section_plain_text(sec);
            let _ = writeln!(
                &mut out,
                "{},{}",
                csv_escape(&sec.heading),
                csv_escape(&text)
            );
        }
        return Ok(out);
    }
    if tables.len() > 1 {
        warnings.push(format!(
            "CSV supports a single table; exported first table out of {}",
            tables.len()
        ));
    }
    let (headers, rows) = tables[0];
    let mut out = String::new();
    let hdr_line: Vec<String> = headers.iter().map(|h| csv_escape(h)).collect();
    let _ = writeln!(&mut out, "{}", hdr_line.join(","));
    for row in rows {
        let cells: Vec<String> = row.iter().map(|c| csv_escape(c)).collect();
        let _ = writeln!(&mut out, "{}", cells.join(","));
    }
    Ok(out)
}

#[must_use]
pub fn csv_escape(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

// ---------------------------------------------------------------------------
// 3. XLSX Renderer (`rust_xlsxwriter` — multi-sheet, formatting, formulas, summary)
// ---------------------------------------------------------------------------

fn render_xlsx(
    spec: &StructuredArtifactSpec,
    _template: &ArtifactTemplate,
    warnings: &mut Vec<String>,
) -> Result<Vec<u8>, WorkToolError> {
    let mut workbook = Workbook::new();
    let header_fmt = Format::new().set_bold();
    let title_fmt = Format::new().set_bold().set_font_size(14);
    let num_fmt = Format::new().set_num_format("#,##0.##");

    type XlsxTableRef<'a> = (
        String,
        &'a [String],
        &'a [Vec<String>],
        &'a [(String, String)],
    );
    let mut table_sheets: Vec<XlsxTableRef<'_>> = Vec::new();
    for sec in &spec.sections {
        for block in &sec.blocks {
            if let ContentBlock::Table {
                title,
                headers,
                rows,
                formulas,
            } = block
            {
                let raw_name = title.as_deref().unwrap_or(&sec.heading);
                table_sheets.push((
                    raw_name.to_owned(),
                    headers.as_slice(),
                    rows.as_slice(),
                    formulas.as_slice(),
                ));
            }
        }
    }

    // Add Summary sheet when multiple tables or an executive summary exist.
    if spec.summary.is_some() || table_sheets.len() > 1 || table_sheets.is_empty() {
        let summary_ws = workbook.add_worksheet();
        summary_ws
            .set_name("Summary")
            .map_err(|e| WorkToolError::Rendering(format!("xlsx sheet name error: {e}")))?;
        summary_ws
            .write_string_with_format(0, 0, &spec.title, &title_fmt)
            .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
        let mut row_idx = 2u32;
        if let Some(ref s) = spec.summary {
            summary_ws
                .write_string_with_format(row_idx, 0, "Executive Summary", &header_fmt)
                .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
            summary_ws
                .write_string(row_idx, 1, s)
                .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
            row_idx += 2;
        }
        summary_ws
            .write_string_with_format(row_idx, 0, "Section / Sheet", &header_fmt)
            .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
        summary_ws
            .write_string_with_format(row_idx, 1, "Details", &header_fmt)
            .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
        row_idx += 1;
        for sec in &spec.sections {
            summary_ws
                .write_string(row_idx, 0, &sec.heading)
                .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
            summary_ws
                .write_string(row_idx, 1, section_plain_text(sec))
                .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
            row_idx += 1;
        }
        let _ = summary_ws.set_column_width(0, 28);
        let _ = summary_ws.set_column_width(1, 64);
    }

    let mut used_names = std::collections::BTreeSet::from(["summary".to_owned()]);
    for (idx, (raw_name, headers, rows, formulas)) in table_sheets.into_iter().enumerate() {
        let sheet_name = sanitize_excel_sheet_name(&raw_name, idx + 1, &mut used_names);
        let ws = workbook.add_worksheet();
        ws.set_name(&sheet_name)
            .map_err(|e| WorkToolError::Rendering(format!("xlsx sheet name error: {e}")))?;

        let mut col_widths = vec![10usize; headers.len()];
        for (c_idx, h) in headers.iter().enumerate() {
            col_widths[c_idx] = col_widths[c_idx].max(h.len() + 4).min(48);
            ws.write_string_with_format(0, c_idx as u16, h, &header_fmt)
                .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
        }

        for (r_idx, row) in rows.iter().enumerate() {
            let excel_r = (r_idx + 1) as u32;
            for (c_idx, val) in row.iter().enumerate() {
                if c_idx >= headers.len() {
                    break;
                }
                col_widths[c_idx] = col_widths[c_idx].max(val.len() + 2).min(48);
                let trimmed = val.trim();
                if let Some(formula) = trimmed.strip_prefix('=') {
                    ws.write_formula(excel_r, c_idx as u16, formula)
                        .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
                } else if let Ok(num) = trimmed.replace(',', "").parse::<f64>()
                    && num.is_finite()
                {
                    ws.write_number_with_format(excel_r, c_idx as u16, num, &num_fmt)
                        .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
                } else {
                    ws.write_string(excel_r, c_idx as u16, val)
                        .map_err(|e| WorkToolError::Rendering(e.to_string()))?;
                }
            }
        }

        for (coord, formula_str) in formulas {
            if let Some((r, c)) = parse_excel_coord(coord) {
                let expr = formula_str.strip_prefix('=').unwrap_or(formula_str);
                if let Err(err) = ws.write_formula(r, c, expr) {
                    warnings.push(format!("skipped invalid formula at {coord}: {err}"));
                }
            }
        }

        for (c_idx, width) in col_widths.into_iter().enumerate() {
            let _ = ws.set_column_width(c_idx as u16, width as f64);
        }
    }

    workbook
        .save_to_buffer()
        .map_err(|e| WorkToolError::Rendering(format!("rust_xlsxwriter save failed: {e}")))
}

fn sanitize_excel_sheet_name(
    raw: &str,
    index: usize,
    used: &mut std::collections::BTreeSet<String>,
) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | '?' | '*' | '[' | ']' | ':'))
        .collect::<String>()
        .trim()
        .chars()
        .take(28)
        .collect();
    let base = if cleaned.is_empty() {
        format!("Sheet{index}")
    } else {
        cleaned
    };
    if used.insert(base.to_ascii_lowercase()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let cand = format!("{}_{suffix}", &base[..base.len().min(24)]);
        if used.insert(cand.to_ascii_lowercase()) {
            return cand;
        }
        suffix += 1;
    }
}

fn parse_excel_coord(coord: &str) -> Option<(u32, u16)> {
    let up = coord.trim().to_ascii_uppercase();
    let split_pos = up.find(|c: char| c.is_ascii_digit())?;
    let col_part = &up[..split_pos];
    let row_part = &up[split_pos..];
    if col_part.is_empty() {
        return None;
    }
    let mut col: u32 = 0;
    for b in col_part.bytes() {
        if !b.is_ascii_uppercase() {
            return None;
        }
        col = col * 26 + u32::from(b - b'A' + 1);
    }
    let row: u32 = row_part.parse().ok()?;
    if row == 0 || col == 0 {
        return None;
    }
    Some((row - 1, u16::try_from(col - 1).ok()?))
}

// ---------------------------------------------------------------------------
// 4. DOCX Renderer (deterministic valid OOXML ZIP package)
// ---------------------------------------------------------------------------

fn render_docx(
    spec: &StructuredArtifactSpec,
    template: &ArtifactTemplate,
) -> Result<Vec<u8>, WorkToolError> {
    let mut buf = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut buf);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
</Types>"#;

    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
</Relationships>"#;

    let word_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;

    let core_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>{}</dc:title>
  <dc:creator>{}</dc:creator>
  <dc:description>Generated deterministically by Kestrel Work Agent ({})</dc:description>
</cp:coreProperties>"#,
        xml_escape(&spec.title),
        xml_escape(spec.author.as_deref().unwrap_or("Kestrel Work Agent")),
        xml_escape(&template.id),
    );

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:rPr><w:b/><w:sz w:val="40"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:rPr><w:b/><w:sz w:val="26"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:rPr><w:b/><w:sz w:val="22"/></w:rPr></w:style>
</w:styles>"#;

    let mut body = String::new();
    body.push_str(&docx_paragraph(&spec.title, Some("Title")));
    if let Some(ref sub) = spec.subtitle {
        body.push_str(&docx_paragraph(sub, None));
    }
    if let Some(ref summary) = spec.summary {
        body.push_str(&docx_paragraph(&format!("Summary: {summary}"), None));
    }

    for sec in &spec.sections {
        let style = format!("Heading{}", sec.level.clamp(1, 3));
        body.push_str(&docx_paragraph(&sec.heading, Some(&style)));
        for block in &sec.blocks {
            match block {
                ContentBlock::Heading { level, text } => {
                    let s = format!("Heading{}", (*level).clamp(1, 3));
                    body.push_str(&docx_paragraph(text, Some(&s)));
                }
                ContentBlock::Paragraph { text } => {
                    body.push_str(&docx_paragraph(text, None));
                }
                ContentBlock::List { ordered, items } => {
                    for (idx, item) in items.iter().enumerate() {
                        let prefix = if *ordered {
                            format!("{}. ", idx + 1)
                        } else {
                            "• ".to_owned()
                        };
                        body.push_str(&docx_paragraph(&format!("{prefix}{item}"), None));
                    }
                }
                ContentBlock::Table {
                    title,
                    headers,
                    rows,
                    ..
                } => {
                    if let Some(t) = title {
                        body.push_str(&docx_paragraph(t, Some("Heading3")));
                    }
                    body.push_str(&docx_table(headers, rows));
                }
                ContentBlock::CodeBlock { code, .. } => {
                    body.push_str(&docx_paragraph(code, None));
                }
                ContentBlock::Equation { latex, .. } => {
                    body.push_str(&docx_paragraph(&format!("Equation: {latex}"), None));
                }
                ContentBlock::Citation { key, text, .. } => {
                    body.push_str(&docx_paragraph(&format!("[{key}] {text}"), None));
                }
                ContentBlock::Callout { title, body: b, .. } => {
                    body.push_str(&docx_paragraph(&format!("{title}: {b}"), None));
                }
                ContentBlock::Link { label, url } => {
                    body.push_str(&docx_paragraph(&format!("{label} ({url})"), None));
                }
                ContentBlock::ImageRef { alt, caption, .. } => {
                    let text = caption
                        .as_deref()
                        .map(|c| format!("[Image: {alt} — {c}]"))
                        .unwrap_or_else(|| format!("[Image: {alt}]"));
                    body.push_str(&docx_paragraph(&text, None));
                }
                ContentBlock::ChartRef { title, .. }
                | ContentBlock::DiagramRef { title, .. }
                | ContentBlock::EmbeddedArtifactRef { label: title, .. } => {
                    body.push_str(&docx_paragraph(
                        &format!("[Embedded visual: {title}]"),
                        None,
                    ));
                }
            }
        }
    }

    if !spec.sources.is_empty() {
        body.push_str(&docx_paragraph("Sources", Some("Heading1")));
        for src in &spec.sources {
            let line = match &src.location {
                Some(loc) => format!("• {} ({loc}) [{}]", src.label, src.resource_id),
                None => format!("• {} [{}]", src.label, src.resource_id),
            };
            body.push_str(&docx_paragraph(&line, None));
        }
    }

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {body}
    <w:sectPr/>
  </w:body>
</w:document>"#
    );

    write_zip_entry(
        &mut zip,
        opts,
        "[Content_Types].xml",
        content_types.as_bytes(),
    )?;
    write_zip_entry(&mut zip, opts, "_rels/.rels", rels.as_bytes())?;
    write_zip_entry(
        &mut zip,
        opts,
        "word/_rels/document.xml.rels",
        word_rels.as_bytes(),
    )?;
    write_zip_entry(&mut zip, opts, "docProps/core.xml", core_xml.as_bytes())?;
    write_zip_entry(&mut zip, opts, "word/styles.xml", styles_xml.as_bytes())?;
    write_zip_entry(&mut zip, opts, "word/document.xml", document_xml.as_bytes())?;
    zip.finish()
        .map_err(|e| WorkToolError::Rendering(format!("DOCX zip finish failed: {e}")))?;
    Ok(buf.into_inner())
}

fn docx_paragraph(text: &str, style: Option<&str>) -> String {
    let ppr = style
        .map(|s| format!("<w:pPr><w:pStyle w:val=\"{s}\"/></w:pPr>"))
        .unwrap_or_default();
    format!(
        "<w:p>{ppr}<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        xml_escape(text)
    )
}

fn docx_table(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut xml = String::from("<w:tbl>");
    xml.push_str("<w:tr>");
    for h in headers {
        xml.push_str(&format!(
            "<w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
            xml_escape(h)
        ));
    }
    xml.push_str("</w:tr>");
    for row in rows {
        xml.push_str("<w:tr>");
        for cell in row {
            xml.push_str(&format!(
                "<w:tc><w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                xml_escape(cell)
            ));
        }
        xml.push_str("</w:tr>");
    }
    xml.push_str("</w:tbl>");
    xml
}

// ---------------------------------------------------------------------------
// 5. PPTX Renderer (deterministic valid OOXML presentation with slides + notes)
// ---------------------------------------------------------------------------

fn render_pptx(
    spec: &StructuredArtifactSpec,
    template: &ArtifactTemplate,
) -> Result<Vec<u8>, WorkToolError> {
    let mut buf = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut buf);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let slide_count = spec.sections.len().max(1);
    let mut ct_overrides = String::new();
    let mut sld_id_lst = String::new();
    let mut pres_rels = String::new();

    for i in 1..=slide_count {
        let _ = writeln!(
            &mut ct_overrides,
            "  <Override PartName=\"/ppt/slides/slide{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"
        );
        let _ = writeln!(
            &mut ct_overrides,
            "  <Override PartName=\"/ppt/notesSlides/notesSlide{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml\"/>"
        );
        let _ = writeln!(
            &mut sld_id_lst,
            "    <p:sldId id=\"{}\" r:id=\"rId{i}\"/>",
            255 + i
        );
        let _ = writeln!(
            &mut pres_rels,
            "  <Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{i}.xml\"/>"
        );
    }

    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
{ct_overrides}</Types>"#
    );

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
</Relationships>"#;

    let presentation_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:sldIdLst>
{sld_id_lst}  </p:sldIdLst>
  <p:sldSz cx="9144000" cy="6858000"/>
</p:presentation>"#
    );

    let presentation_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
{pres_rels}</Relationships>"#
    );

    let core_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>{}</dc:title>
  <dc:creator>{}</dc:creator>
  <dc:description>Theme: {}</dc:description>
</cp:coreProperties>"#,
        xml_escape(&spec.title),
        xml_escape(spec.author.as_deref().unwrap_or("Kestrel Work Agent")),
        xml_escape(&template.id),
    );

    write_zip_entry(
        &mut zip,
        opts,
        "[Content_Types].xml",
        content_types.as_bytes(),
    )?;
    write_zip_entry(&mut zip, opts, "_rels/.rels", root_rels.as_bytes())?;
    write_zip_entry(&mut zip, opts, "docProps/core.xml", core_xml.as_bytes())?;
    write_zip_entry(
        &mut zip,
        opts,
        "ppt/presentation.xml",
        presentation_xml.as_bytes(),
    )?;
    write_zip_entry(
        &mut zip,
        opts,
        "ppt/_rels/presentation.xml.rels",
        presentation_rels.as_bytes(),
    )?;

    for (idx, sec) in spec.sections.iter().enumerate() {
        let slide_num = idx + 1;
        let mut body_paras = String::new();
        let mut tables_xml = String::new();

        for block in &sec.blocks {
            match block {
                ContentBlock::Paragraph { text } | ContentBlock::Heading { text, .. } => {
                    body_paras.push_str(&pptx_paragraph(text));
                }
                ContentBlock::List { items, .. } => {
                    for item in items {
                        body_paras.push_str(&pptx_paragraph(&format!("• {item}")));
                    }
                }
                ContentBlock::Table { headers, rows, .. } => {
                    tables_xml.push_str(&pptx_table(headers, rows));
                }
                ContentBlock::Callout { title, body, .. } => {
                    body_paras.push_str(&pptx_paragraph(&format!("{title}: {body}")));
                }
                ContentBlock::Citation { key, text, .. } => {
                    body_paras.push_str(&pptx_paragraph(&format!("[{key}] {text}")));
                }
                ContentBlock::Equation { latex, .. } => {
                    body_paras.push_str(&pptx_paragraph(latex));
                }
                ContentBlock::CodeBlock { code, .. } => {
                    body_paras.push_str(&pptx_paragraph(code));
                }
                ContentBlock::Link { label, url } => {
                    body_paras.push_str(&pptx_paragraph(&format!("{label} ({url})")));
                }
                ContentBlock::ImageRef { alt, .. }
                | ContentBlock::ChartRef { title: alt, .. }
                | ContentBlock::DiagramRef { title: alt, .. }
                | ContentBlock::EmbeddedArtifactRef { label: alt, .. } => {
                    body_paras.push_str(&pptx_paragraph(&format!("[Visual: {alt}]")));
                }
            }
        }

        let slide_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:txBody><a:bodyPr/><a:lstStyle/>{}</p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="3" name="Content"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:txBody><a:bodyPr/><a:lstStyle/>{body_paras}</p:txBody>
      </p:sp>
      {tables_xml}
    </p:spTree>
  </p:cSld>
</p:sld>"#,
            pptx_paragraph(&sec.heading),
        );

        let notes_text = sec.speaker_notes.as_deref().unwrap_or("");
        let notes_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Notes"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:txBody><a:bodyPr/><a:lstStyle/>{}</p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
</p:notes>"#,
            pptx_paragraph(notes_text),
        );

        write_zip_entry(
            &mut zip,
            opts,
            &format!("ppt/slides/slide{slide_num}.xml"),
            slide_xml.as_bytes(),
        )?;
        write_zip_entry(
            &mut zip,
            opts,
            &format!("ppt/notesSlides/notesSlide{slide_num}.xml"),
            notes_xml.as_bytes(),
        )?;
    }

    zip.finish()
        .map_err(|e| WorkToolError::Rendering(format!("PPTX zip finish failed: {e}")))?;
    Ok(buf.into_inner())
}

fn pptx_paragraph(text: &str) -> String {
    format!("<a:p><a:r><a:t>{}</a:t></a:r></a:p>", xml_escape(text))
}

fn pptx_table(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut xml = String::from("<p:graphicFrame><a:graphic><a:graphicData><a:tbl>");
    xml.push_str("<a:tr>");
    for h in headers {
        xml.push_str(&format!(
            "<a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>{}</a:t></a:r></a:p></a:txBody></a:tc>",
            xml_escape(h)
        ));
    }
    xml.push_str("</a:tr>");
    for row in rows {
        xml.push_str("<a:tr>");
        for c in row {
            xml.push_str(&format!(
                "<a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:t>{}</a:t></a:r></a:p></a:txBody></a:tc>",
                xml_escape(c)
            ));
        }
        xml.push_str("</a:tr>");
    }
    xml.push_str("</a:tbl></a:graphicData></a:graphic></p:graphicFrame>");
    xml
}

// ---------------------------------------------------------------------------
// 6. PDF 1.4 Deterministic Multi-Page Renderer (with read-back text accessibility)
// ---------------------------------------------------------------------------

struct PdfLine {
    text: String,
    font_size: u16,
    bold: bool,
    leading: u16,
}

fn render_pdf(
    spec: &StructuredArtifactSpec,
    template: &ArtifactTemplate,
) -> Result<Vec<u8>, WorkToolError> {
    let mut lines: Vec<PdfLine> = Vec::new();
    for wrapped in wrap_text(&spec.title, 62) {
        lines.push(PdfLine {
            text: wrapped,
            font_size: 18,
            bold: true,
            leading: 24,
        });
    }
    if let Some(ref sub) = spec.subtitle {
        for wrapped in wrap_text(sub, 82) {
            lines.push(PdfLine {
                text: wrapped,
                font_size: 11,
                bold: false,
                leading: 16,
            });
        }
    }
    if let Some(ref summary) = spec.summary {
        lines.push(PdfLine {
            text: String::new(),
            font_size: 10,
            bold: false,
            leading: 10,
        });
        for wrapped in wrap_text(&format!("Summary: {summary}"), 84) {
            lines.push(PdfLine {
                text: wrapped,
                font_size: 10,
                bold: false,
                leading: 14,
            });
        }
    }

    for sec in &spec.sections {
        lines.push(PdfLine {
            text: String::new(),
            font_size: 10,
            bold: false,
            leading: 12,
        });
        let h_size = match sec.level {
            1 => 14,
            2 => 12,
            _ => 11,
        };
        for wrapped in wrap_text(&sec.heading, 72) {
            lines.push(PdfLine {
                text: wrapped,
                font_size: h_size,
                bold: true,
                leading: h_size + 6,
            });
        }
        for block in &sec.blocks {
            match block {
                ContentBlock::Heading { text, .. } => {
                    for wrapped in wrap_text(text, 76) {
                        lines.push(PdfLine {
                            text: wrapped,
                            font_size: 12,
                            bold: true,
                            leading: 16,
                        });
                    }
                }
                ContentBlock::Paragraph { text } => {
                    for wrapped in wrap_text(text, 86) {
                        lines.push(PdfLine {
                            text: wrapped,
                            font_size: 10,
                            bold: false,
                            leading: 14,
                        });
                    }
                }
                ContentBlock::List { ordered, items } => {
                    for (idx, item) in items.iter().enumerate() {
                        let prefix = if *ordered {
                            format!("{}. ", idx + 1)
                        } else {
                            "- ".to_owned()
                        };
                        for wrapped in wrap_text(&format!("{prefix}{item}"), 84) {
                            lines.push(PdfLine {
                                text: wrapped,
                                font_size: 10,
                                bold: false,
                                leading: 14,
                            });
                        }
                    }
                }
                ContentBlock::Table {
                    title,
                    headers,
                    rows,
                    ..
                } => {
                    if let Some(t) = title {
                        lines.push(PdfLine {
                            text: t.clone(),
                            font_size: 11,
                            bold: true,
                            leading: 15,
                        });
                    }
                    lines.push(PdfLine {
                        text: headers.join(" | "),
                        font_size: 9,
                        bold: true,
                        leading: 13,
                    });
                    for row in rows {
                        lines.push(PdfLine {
                            text: row.join(" | "),
                            font_size: 9,
                            bold: false,
                            leading: 13,
                        });
                    }
                }
                ContentBlock::Equation { latex, .. } => {
                    lines.push(PdfLine {
                        text: format!("Equation: {latex}"),
                        font_size: 10,
                        bold: false,
                        leading: 14,
                    });
                }
                ContentBlock::Citation { key, text, .. } => {
                    for wrapped in wrap_text(&format!("[{key}] {text}"), 84) {
                        lines.push(PdfLine {
                            text: wrapped,
                            font_size: 9,
                            bold: false,
                            leading: 13,
                        });
                    }
                }
                ContentBlock::Callout { title, body, .. } => {
                    for wrapped in wrap_text(&format!("{title}: {body}"), 84) {
                        lines.push(PdfLine {
                            text: wrapped,
                            font_size: 10,
                            bold: false,
                            leading: 14,
                        });
                    }
                }
                ContentBlock::CodeBlock { code, .. } => {
                    for line in code.lines() {
                        lines.push(PdfLine {
                            text: line.chars().take(88).collect(),
                            font_size: 9,
                            bold: false,
                            leading: 12,
                        });
                    }
                }
                ContentBlock::Link { label, url } => {
                    lines.push(PdfLine {
                        text: format!("{label} ({url})"),
                        font_size: 10,
                        bold: false,
                        leading: 14,
                    });
                }
                ContentBlock::ImageRef { alt, .. }
                | ContentBlock::ChartRef { title: alt, .. }
                | ContentBlock::DiagramRef { title: alt, .. }
                | ContentBlock::EmbeddedArtifactRef { label: alt, .. } => {
                    lines.push(PdfLine {
                        text: format!("[Visual: {alt}]"),
                        font_size: 10,
                        bold: false,
                        leading: 14,
                    });
                }
            }
        }
    }

    if !spec.sources.is_empty() {
        lines.push(PdfLine {
            text: "Sources".to_owned(),
            font_size: 13,
            bold: true,
            leading: 18,
        });
        for src in &spec.sources {
            let entry = match &src.location {
                Some(loc) => format!("- {} ({loc}) [{}]", src.label, src.resource_id),
                None => format!("- {} [{}]", src.label, src.resource_id),
            };
            for wrapped in wrap_text(&entry, 84) {
                lines.push(PdfLine {
                    text: wrapped,
                    font_size: 9,
                    bold: false,
                    leading: 13,
                });
            }
        }
    }

    // Paginate cleanly across US Letter pages (612 x 792 pt, margins 54 pt top/bottom).
    let mut pages: Vec<Vec<PdfLine>> = Vec::new();
    let mut current_page: Vec<PdfLine> = Vec::new();
    let mut y_cursor: i32 = 738;
    for line in lines {
        if y_cursor - i32::from(line.leading) < 64 && !current_page.is_empty() {
            pages.push(std::mem::take(&mut current_page));
            y_cursor = 738;
        }
        y_cursor -= i32::from(line.leading);
        current_page.push(line);
    }
    if !current_page.is_empty() || pages.is_empty() {
        pages.push(current_page);
    }

    let total_pages = pages.len();
    let mut objects: Vec<Vec<u8>> = Vec::new();
    // Object 1: Catalog
    // Object 2: Pages
    // Object 3: Font Helvetica
    // Object 4: Font Helvetica-Bold
    // Object 5: Info
    // Objects 6..(6 + 2*N): alternating Page and Content Stream
    let page_obj_ids: Vec<usize> = (0..total_pages).map(|i| 6 + i * 2).collect();
    let kids_str: String = page_obj_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");

    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects
        .push(format!("<< /Type /Pages /Kids [{kids_str}] /Count {total_pages} >>").into_bytes());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_vec());
    objects.push(
        format!(
            "<< /Title ({}) /Author ({}) /Creator (Kestrel Work Agent {}) >>",
            escape_pdf_string(&spec.title),
            escape_pdf_string(spec.author.as_deref().unwrap_or("Kestrel Work Agent")),
            escape_pdf_string(&template.id),
        )
        .into_bytes(),
    );

    for (page_idx, page_lines) in pages.iter().enumerate() {
        let content_obj_id = 6 + page_idx * 2 + 1;
        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {content_obj_id} 0 R >>"
        );
        objects.push(page_dict.into_bytes());

        let mut stream = String::new();
        stream.push_str("BT\n");
        if template.include_header_footer {
            let header_text = escape_pdf_string(&spec.title);
            let _ = writeln!(&mut stream, "/F1 8 Tf 54 764 Td ({header_text}) Tj");
            stream.push_str("ET\nBT\n");
        }
        let mut y = 738i32;
        for line in page_lines {
            y -= i32::from(line.leading);
            if !line.text.is_empty() {
                let font = if line.bold { "/F2" } else { "/F1" };
                let escaped = escape_pdf_string(&line.text);
                let _ = writeln!(
                    &mut stream,
                    "1 0 0 1 54 {y} Tm {font} {} Tf ({escaped}) Tj",
                    line.font_size
                );
            }
        }
        if template.include_header_footer {
            let footer = format!("Page {} of {total_pages}", page_idx + 1);
            let _ = writeln!(
                &mut stream,
                "1 0 0 1 275 30 Tm /F1 8 Tf ({}) Tj",
                escape_pdf_string(&footer)
            );
        }
        stream.push_str("ET\n");
        let stream_bytes = stream.into_bytes();
        let mut obj = format!("<< /Length {} >>\nstream\n", stream_bytes.len()).into_bytes();
        obj.extend_from_slice(&stream_bytes);
        obj.extend_from_slice(b"endstream");
        objects.push(obj);
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0usize];
    for (idx, obj_body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        let header = format!("{} 0 obj\n", idx + 1);
        pdf.extend_from_slice(header.as_bytes());
        pdf.extend_from_slice(obj_body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = pdf.len();
    let xref_header = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    pdf.extend_from_slice(xref_header.as_bytes());
    for offset in offsets.iter().skip(1) {
        let entry = format!("{offset:010} 00000 n \n");
        pdf.extend_from_slice(entry.as_bytes());
    }
    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        objects.len() + 1
    );
    pdf.extend_from_slice(trailer.as_bytes());
    Ok(pdf)
}

fn render_spec_summary_svg(spec: &StructuredArtifactSpec, tokens: &DesignTokens) -> String {
    let height = (140 + spec.sections.len() * 68).clamp(240, 1200);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 800 {height}\" width=\"800\" height=\"{height}\" role=\"img\" aria-label=\"{}\">\n",
        xml_escape(&spec.title)
    );
    let _ = writeln!(
        &mut svg,
        "  <rect width=\"800\" height=\"{height}\" rx=\"12\" fill=\"{}\"/>",
        tokens.bg_page
    );
    let _ = writeln!(
        &mut svg,
        "  <text x=\"32\" y=\"48\" font-family=\"sans-serif\" font-size=\"22\" font-weight=\"bold\" fill=\"{}\">{}</text>",
        tokens.text_primary,
        xml_escape(&spec.title)
    );
    for (idx, sec) in spec.sections.iter().enumerate() {
        let y = 92 + idx * 64;
        let _ = writeln!(
            &mut svg,
            "  <rect x=\"32\" y=\"{y}\" width=\"736\" height=\"52\" rx=\"8\" fill=\"{}\" stroke=\"{}\"/>",
            tokens.bg_surface, tokens.border_subtle
        );
        let _ = writeln!(
            &mut svg,
            "  <text x=\"48\" y=\"{}\" font-family=\"sans-serif\" font-size=\"14\" font-weight=\"bold\" fill=\"{}\">{}</text>",
            y + 22,
            tokens.text_primary,
            xml_escape(&sec.heading)
        );
        let excerpt: String = section_plain_text(sec).chars().take(90).collect();
        let _ = writeln!(
            &mut svg,
            "  <text x=\"48\" y=\"{}\" font-family=\"sans-serif\" font-size=\"11\" fill=\"{}\">{}</text>",
            y + 40,
            tokens.text_secondary,
            xml_escape(&excerpt)
        );
    }
    svg.push_str("</svg>\n");
    svg
}

fn extract_first_mermaid(spec: &StructuredArtifactSpec) -> Result<String, WorkToolError> {
    for sec in &spec.sections {
        for block in &sec.blocks {
            if let ContentBlock::DiagramRef {
                mermaid_source: Some(src),
                ..
            } = block
            {
                return Ok(src.clone());
            }
            if let ContentBlock::CodeBlock {
                language: Some(lang),
                code,
            } = block
                && lang.eq_ignore_ascii_case("mermaid")
            {
                return Ok(code.clone());
            }
        }
    }
    Err(WorkToolError::Rendering(
        "no Mermaid diagram block found in artifact specification".to_owned(),
    ))
}

fn section_plain_text(sec: &crate::artifacts::ArtifactSection) -> String {
    let mut parts = Vec::new();
    for block in &sec.blocks {
        match block {
            ContentBlock::Paragraph { text } | ContentBlock::Heading { text, .. } => {
                parts.push(text.clone())
            }
            ContentBlock::List { items, .. } => parts.push(items.join("; ")),
            ContentBlock::Table { headers, rows, .. } => parts.push(format!(
                "Table ({} cols, {} rows)",
                headers.len(),
                rows.len()
            )),
            ContentBlock::Callout { title, body, .. } => parts.push(format!("{title}: {body}")),
            ContentBlock::Equation { latex, .. } => parts.push(latex.clone()),
            ContentBlock::Citation { text, .. } => parts.push(text.clone()),
            ContentBlock::CodeBlock { code, .. } => parts.push(code.clone()),
            ContentBlock::Link { label, .. } => parts.push(label.clone()),
            ContentBlock::ImageRef { alt, .. }
            | ContentBlock::ChartRef { title: alt, .. }
            | ContentBlock::DiagramRef { title: alt, .. }
            | ContentBlock::EmbeddedArtifactRef { label: alt, .. } => parts.push(alt.clone()),
        }
    }
    parts.join(" ")
}

fn write_zip_entry(
    zip: &mut ZipWriter<&mut Cursor<Vec<u8>>>,
    opts: SimpleFileOptions,
    name: &str,
    data: &[u8],
) -> Result<(), WorkToolError> {
    zip.start_file(name, opts)
        .map_err(|e| WorkToolError::Rendering(format!("zip start_file '{name}' failed: {e}")))?;
    zip.write_all(data)
        .map_err(|e| WorkToolError::Rendering(format!("zip write '{name}' failed: {e}")))?;
    Ok(())
}

fn wrap_text(text: &str, max_cols: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let mut current = String::new();
        for word in raw_line.split_whitespace() {
            if current.is_empty() {
                current.push_str(word);
            } else if current.len() + 1 + word.len() <= max_cols {
                current.push(' ');
                current.push_str(word);
            } else {
                out.push(std::mem::take(&mut current));
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn escape_pdf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            '—' | '–' => out.push('-'),
            '•' => out.push('*'),
            '“' | '”' => out.push('"'),
            '‘' | '’' => out.push('\''),
            _ => out.push(' '),
        }
    }
    out
}

pub(crate) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Computes lowercase hex SHA-256 of arbitrary artifact bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
