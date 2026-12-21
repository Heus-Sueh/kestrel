//! Built-in local Work Agent & Unified Artifact Generation System (`kestrel-tools-work`).
//!
//! Enforces `unsafe_code = "forbid"` via workspace lints, keeps all domain/rendering/security
//! logic strictly UI-independent, and registers focused Work Agent tools into Kestrel's
//! unified [`kestrel_core::tools::ToolRegistry`] under namespace `"work"`.

pub mod artifacts;
pub mod design;
pub mod diagrams;
pub mod document;
pub mod error;
pub mod export;
pub mod latex;
pub mod ocr;
pub mod rendering;
pub mod retrieval;
pub mod spreadsheet;
pub mod sql;
pub mod templates;
pub mod validation;
pub mod visualization;
pub mod web_artifacts;
pub mod workflow;

use std::path::Path;
use std::sync::Arc;

use kestrel_core::activity::ToolProgressReporter;
use kestrel_core::domain::{
    McpServerId, ToolDefinition, ToolExecutionContext, ToolExecutionResult, ToolSafetyClass,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::resources::{ArtifactValidationStatus, ResourceId};
use kestrel_core::tools::{NativeToolCallResult, NativeToolProvider};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::artifacts::{
    ArtifactEditOp, StructuredArtifactSpec, apply_artifact_edits, validate_artifact_spec_json,
};
use crate::design::ArtifactThemeMode;
use crate::diagrams::{DiagramSpec, render_mermaid_to_svg, render_structured_diagram};
use crate::document::{DocumentFormat, parse_document_file};
use crate::error::WorkToolError;
use crate::export::export_artifact_file;
use crate::rendering::render_artifact;
use crate::retrieval::recursive_retrieve;
use crate::spreadsheet::TabularDataset;
use crate::sql::{SqlExecutionLimits, TempSqlWorkspace};
use crate::templates::{ArtifactOutputFormat, TemplateRegistry};
use crate::validation::{
    compare_artifact_bytes, resolve_workspace_path, validate_artifact_scope,
    validate_rendered_artifact,
};
use crate::visualization::{ChartSpec, InfographicSpec, render_chart, render_infographic};
use crate::web_artifacts::{
    DashboardSpec, render_dashboard, sanitize_html_for_preview, sanitize_svg,
};
use crate::workflow::{BatchWorkflowCheckpoint, run_document_batch};

/// Native Work Agent tool provider implementing [`NativeToolProvider`] under namespace `"work"`.
#[derive(Debug, Default, Clone)]
pub struct WorkToolProvider {
    templates: TemplateRegistry,
}

impl WorkToolProvider {
    #[must_use]
    pub fn new() -> Self {
        Self {
            templates: TemplateRegistry::with_builtins(),
        }
    }

    #[must_use]
    pub fn template_registry(&self) -> &TemplateRegistry {
        &self.templates
    }
}

impl NativeToolProvider for WorkToolProvider {
    fn namespace(&self) -> &str {
        "work"
    }

    fn list_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        if ctx.project_root.is_none() {
            return Vec::new();
        }
        let server_id = McpServerId::new("native-work");
        let server_name = "Work Agent".to_owned();
        let specs: Vec<(&str, &str, Value)> = vec![
            (
                "inspect_document",
                "Inspect a project document (PDF, DOCX, XLSX, CSV, PPTX, MD, TXT, HTML, SVG, Mermaid, LaTeX, Image) returning format, metadata, section outline, and table schemas without dumping raw file bytes.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": { "path": { "type": "string" } }
                }),
            ),
            (
                "extract_document_content",
                "Extract bounded structured content and source references from a project document.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" },
                        "max_chars": { "type": "integer", "minimum": 500, "maximum": 32768 }
                    }
                }),
            ),
            (
                "search_document",
                "Run summary-first recursive contextual retrieval across one or more project documents with page/sheet/slide provenance.",
                json!({
                    "type": "object",
                    "required": ["query", "paths"],
                    "properties": {
                        "query": { "type": "string" },
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "budget_tokens": { "type": "integer", "minimum": 256, "maximum": 16384 },
                        "max_chunks": { "type": "integer", "minimum": 1, "maximum": 24 }
                    }
                }),
            ),
            (
                "compare_documents",
                "Compare two project documents or artifact versions structurally (text, DOCX, PPTX, XLSX, CSV, HTML, SVG).",
                json!({
                    "type": "object",
                    "required": ["base_path", "target_path"],
                    "properties": {
                        "base_path": { "type": "string" },
                        "target_path": { "type": "string" }
                    }
                }),
            ),
            (
                "inspect_spreadsheet",
                "Inspect an XLSX or CSV dataset returning normalized table/column schemas, inferred types, formulas, and bounded sample rows.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" },
                        "sample_rows": { "type": "integer", "minimum": 1, "maximum": 50 }
                    }
                }),
            ),
            (
                "execute_readonly_sql",
                "Validate and run a safe read-only SELECT SQL query over a project CSV or XLSX dataset inside an isolated temporary SQLite database.",
                json!({
                    "type": "object",
                    "required": ["path", "sql"],
                    "properties": {
                        "path": { "type": "string" },
                        "sql": { "type": "string" },
                        "max_rows": { "type": "integer", "minimum": 1, "maximum": 500 }
                    }
                }),
            ),
            (
                "create_chart",
                "Validate dataset columns and deterministically render an accessible SVG chart (bar, horizontal_bar, line, area, pie, donut, scatter, histogram, stacked_bar, comparison) without fabricating data.",
                json!({
                    "type": "object",
                    "required": ["dataset_path", "output_path", "chart"],
                    "properties": {
                        "dataset_path": { "type": "string" },
                        "output_path": { "type": "string" },
                        "chart": { "type": "object" },
                        "allow_overwrite": { "type": "boolean" }
                    }
                }),
            ),
            (
                "create_infographic",
                "Deterministically render a structured infographic (stat cards, narrative sections, sources) into sanitized SVG (and optional PNG).",
                json!({
                    "type": "object",
                    "required": ["output_path", "infographic"],
                    "properties": {
                        "output_path": { "type": "string" },
                        "infographic": { "type": "object" },
                        "allow_overwrite": { "type": "boolean" }
                    }
                }),
            ),
            (
                "create_diagram",
                "Validate and render a structured diagram or safe Mermaid source into deterministic sanitized SVG (and optional .mmd source).",
                json!({
                    "type": "object",
                    "required": ["output_path"],
                    "properties": {
                        "output_path": { "type": "string" },
                        "diagram": { "type": "object" },
                        "mermaid_source": { "type": "string" },
                        "title": { "type": "string" },
                        "allow_overwrite": { "type": "boolean" }
                    }
                }),
            ),
            (
                "create_web_artifact",
                "Generate a validated, CSP-sandboxed HTML/CSS web page or interactive dashboard with static fallback from a structured specification.",
                json!({
                    "type": "object",
                    "required": ["output_path"],
                    "properties": {
                        "output_path": { "type": "string" },
                        "dashboard": { "type": "object" },
                        "spec": { "type": "object" },
                        "allow_overwrite": { "type": "boolean" }
                    }
                }),
            ),
            (
                "create_artifact",
                "Create or revise a formatted document or artifact (DOCX, PDF, PPTX, XLSX, CSV, HTML, SVG, LaTeX, Markdown) inside the active workspace. Always use this tool (never coding__propose_edit) for .docx, .pdf, .pptx, and .xlsx files. Pass output_path, title, and markdown_content (do NOT also pass spec). For .xlsx/.csv spreadsheets, write a GFM pipe table with raw dot decimals in data rows (e.g. 45.00, 0.40 — NEVER 'R$', '$', '€', '%', or '45,00'), Excel formulas ONLY in the Total row (e.g. =SUM(B2:B3)), and a '# Premissas' section.",
                json!({
                    "type": "object",
                    "required": ["output_path", "title", "markdown_content"],
                    "properties": {
                        "output_path": { "type": "string", "description": "Workspace-relative output file path (e.g. 'vendas.xlsx', 'relatorio.docx')." },
                        "title": { "type": "string", "description": "Document title." },
                        "format": { "type": "string", "description": "Optional format (docx, pdf, pptx, xlsx, csv, html, markdown, latex, svg). Inferred from output_path extension when omitted." },
                        "markdown_content": { "type": "string", "description": "Markdown body deterministically converted to the target format using the ACTUAL data from the prompt/source (never copy placeholder tokens). For .xlsx/.csv, put raw dot decimals in data rows, formulas ONLY in the Total row (e.g. =SUM(B2:B5)), and a '# Premissas' section. For .docx/.pptx, NEVER include Excel formulas." },
                        "allow_overwrite": { "type": "boolean", "description": "Set true only when explicitly authorized to replace an existing file." }
                    }
                }),
            ),
            (
                "edit_artifact",
                "Apply non-destructive structured edits to an existing artifact spec JSON, preserving unrelated sections and rendering a validated new version.",
                json!({
                    "type": "object",
                    "required": ["output_path", "base_spec", "edits"],
                    "properties": {
                        "output_path": { "type": "string" },
                        "base_spec": { "type": "object" },
                        "edits": { "type": "array" },
                        "allow_overwrite": { "type": "boolean" }
                    }
                }),
            ),
            (
                "validate_artifact",
                "Run format integrity, read-back parsing, and security validation on an existing workspace artifact.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": { "path": { "type": "string" } }
                }),
            ),
            (
                "compare_artifact_versions",
                "Compare two artifact version files inside the project and produce a structural/textual diff summary.",
                json!({
                    "type": "object",
                    "required": ["base_path", "target_path"],
                    "properties": {
                        "base_path": { "type": "string" },
                        "target_path": { "type": "string" },
                        "base_version_id": { "type": "string" },
                        "target_version_id": { "type": "string" }
                    }
                }),
            ),
            (
                "export_artifact",
                "Export and read-back validate a workspace artifact into a supported target format (pdf, docx, xlsx, csv, pptx, markdown, html, svg, png, latex).",
                json!({
                    "type": "object",
                    "required": ["source_path", "target_path", "format"],
                    "properties": {
                        "source_path": { "type": "string" },
                        "target_path": { "type": "string" },
                        "format": { "type": "string" },
                        "allow_overwrite": { "type": "boolean" }
                    }
                }),
            ),
            (
                "process_document_batch",
                "Process multiple project documents asynchronously with bounded concurrency, per-file progress, partial failure isolation, and checkpoint recovery.",
                json!({
                    "type": "object",
                    "required": ["paths"],
                    "properties": {
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "max_concurrency": { "type": "integer", "minimum": 1, "maximum": 8 },
                        "checkpoint": { "type": "object" }
                    }
                }),
            ),
        ];

        specs
            .into_iter()
            .map(|(name, description, input_schema)| ToolDefinition {
                qualified_name: format!("work__{name}"),
                name: name.to_owned(),
                server_id: server_id.clone(),
                server_name: server_name.clone(),
                description: description.to_owned(),
                input_schema,
            })
            .collect()
    }

    fn safety_class(&self, tool_name: &str) -> ToolSafetyClass {
        let short = tool_name.strip_prefix("work__").unwrap_or(tool_name);
        match short {
            "inspect_document"
            | "extract_document_content"
            | "search_document"
            | "compare_documents"
            | "inspect_spreadsheet"
            | "execute_readonly_sql"
            | "validate_artifact"
            | "compare_artifact_versions"
            | "preview_document"
            | "process_document_batch" => ToolSafetyClass::ReadOnly,
            "create_chart"
            | "create_infographic"
            | "create_diagram"
            | "create_web_artifact"
            | "create_artifact"
            | "edit_artifact"
            | "export_artifact" => ToolSafetyClass::ProposeEdit,
            _ => ToolSafetyClass::MutateWorkspace,
        }
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        self.call_tool_with_progress(ctx, tool_call_id, tool_name, arguments, None, cancel)
    }

    fn call_tool_with_progress<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        progress: Option<Arc<dyn ToolProgressReporter>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        let templates = self.templates.clone();
        let short = tool_name
            .strip_prefix("work__")
            .unwrap_or(tool_name)
            .to_owned();
        Box::pin(async move {
            let Some(ref root) = ctx.project_root else {
                return Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content: "Work Agent requires an active project workspace folder."
                            .to_owned(),
                        is_error: true,
                    },
                    staged_edit: None,
                });
            };
            let outcome =
                dispatch_work_tool(root, &templates, &short, arguments, progress, cancel).await;

            let (content, is_error) = match outcome {
                Ok(val) => (
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
                    false,
                ),
                Err(err) => (err.to_string(), true),
            };

            Ok(NativeToolCallResult {
                result: ToolExecutionResult {
                    tool_call_id,
                    content,
                    is_error,
                },
                staged_edit: None,
            })
        })
    }
}

async fn dispatch_work_tool(
    root: &Path,
    templates: &TemplateRegistry,
    short: &str,
    args: Value,
    progress: Option<Arc<dyn ToolProgressReporter>>,
    cancel: CancellationToken,
) -> Result<Value, WorkToolError> {
    if cancel.is_cancelled() {
        return Err(WorkToolError::Cancelled);
    }
    match short {
        "inspect_document" => {
            let path = req_str(&args, "path")?;
            let (norm, abs) = resolve_workspace_path(root, &path)?;
            let doc = parse_document_file(&abs)?;
            let sections_outline: Vec<Value> = doc
                .sections
                .iter()
                .map(|s| {
                    json!({
                        "title": s.title,
                        "level": s.level,
                        "chars": s.content.len(),
                        "location": s.location,
                    })
                })
                .collect();
            let tables_outline: Vec<Value> = doc
                .tables
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "headers": t.headers,
                        "rows": t.rows.len(),
                        "location": t.location,
                    })
                })
                .collect();
            Ok(json!({
                "path": norm,
                "format": doc.format.as_str(),
                "title": doc.title,
                "metadata": doc.metadata,
                "sections": sections_outline,
                "tables": tables_outline,
                "links_count": doc.links.len(),
                "equations_count": doc.equations.len(),
                "needs_ocr": doc.needs_ocr,
                "total_chars": doc.total_chars,
                "warnings": doc.warnings,
            }))
        }
        "preview_document" => {
            let path = req_str(&args, "path")?;
            let (norm, abs) = resolve_workspace_path(root, &path)?;
            let bytes = std::fs::read(&abs)
                .map_err(|e| WorkToolError::Io(format!("failed reading '{norm}': {e}")))?;
            let filename = abs
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("document");
            let fmt = crate::document::detect_document_format(filename, &bytes);
            if fmt == DocumentFormat::Html {
                let raw = String::from_utf8_lossy(&bytes);
                let sanitized = sanitize_html_for_preview(&raw)?;
                return Ok(json!({
                    "path": norm,
                    "format": "html",
                    "preview_text": sanitized.plain_text_fallback,
                    "sanitized_html": sanitized.sanitized_html,
                    "sandbox_policy": sanitized.policy,
                    "stripped_items": sanitized.stripped_items,
                }));
            }
            if fmt == DocumentFormat::Svg {
                let raw = String::from_utf8_lossy(&bytes);
                let sanitized = sanitize_svg(&raw)?;
                return Ok(json!({
                    "path": norm,
                    "format": "svg",
                    "preview_text": sanitized.sanitized_svg,
                    "stripped_items": sanitized.stripped_items,
                }));
            }
            let doc = crate::document::parse_document_bytes(filename, &bytes)?;
            let pages_or_slides: Vec<Value> = doc
                .sections
                .iter()
                .map(|s| {
                    json!({
                        "title": s.title,
                        "content": s.content,
                        "location": s.location,
                    })
                })
                .collect();
            let sheets: Vec<Value> = doc
                .tables
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "headers": t.headers,
                        "rows": t.rows.iter().take(100).cloned().collect::<Vec<_>>(),
                        "total_rows": t.rows.len(),
                        "warnings": t.warnings,
                    })
                })
                .collect();
            Ok(json!({
                "path": norm,
                "format": doc.format.as_str(),
                "title": doc.title,
                "metadata": doc.metadata,
                "preview_text": doc.combined_text(64 * 1024),
                "sections": pages_or_slides,
                "sheets": sheets,
                "needs_ocr": doc.needs_ocr,
                "warnings": doc.warnings,
            }))
        }
        "extract_document_content" => {
            let path = req_str(&args, "path")?;
            let max_chars = args
                .get("max_chars")
                .and_then(Value::as_u64)
                .map_or(12_000, |v| (v as usize).clamp(500, 32_768));
            let (norm, abs) = resolve_workspace_path(root, &path)?;
            let doc = parse_document_file(&abs)?;
            Ok(json!({
                "path": norm,
                "format": doc.format.as_str(),
                "title": doc.title,
                "content": doc.combined_text(max_chars),
                "tables": doc.tables.iter().map(|t| json!({
                    "name": t.name,
                    "headers": t.headers,
                    "sample_rows": t.rows.iter().take(20).collect::<Vec<_>>(),
                    "total_rows": t.rows.len(),
                })).collect::<Vec<_>>(),
                "needs_ocr": doc.needs_ocr,
                "warnings": doc.warnings,
            }))
        }
        "search_document" => {
            let query = req_str(&args, "query")?;
            let paths = req_str_array(&args, "paths")?;
            let budget_tokens = args
                .get("budget_tokens")
                .and_then(Value::as_u64)
                .map_or(3_000, |v| (v as usize).clamp(256, 16_384));
            let max_chunks = args
                .get("max_chunks")
                .and_then(Value::as_u64)
                .map_or(8, |v| (v as usize).clamp(1, 24));
            let mut docs = Vec::new();
            for p in &paths {
                let (norm, abs) = resolve_workspace_path(root, p)?;
                let doc = parse_document_file(&abs)?;
                docs.push((ResourceId::new(norm), doc));
            }
            let res = recursive_retrieve(&query, &docs, budget_tokens, max_chunks, None).await;
            serde_json::to_value(res).map_err(|e| WorkToolError::DocumentParse(e.to_string()))
        }
        "compare_documents" | "compare_artifact_versions" => {
            let base_path = req_str(&args, "base_path")?;
            let target_path = req_str(&args, "target_path")?;
            let (b_norm, b_abs) = resolve_workspace_path(root, &base_path)?;
            let (t_norm, t_abs) = resolve_workspace_path(root, &target_path)?;
            let b_bytes = std::fs::read(&b_abs)
                .map_err(|e| WorkToolError::Io(format!("failed reading '{b_norm}': {e}")))?;
            let t_bytes = std::fs::read(&t_abs)
                .map_err(|e| WorkToolError::Io(format!("failed reading '{t_norm}': {e}")))?;
            let b_label = args
                .get("base_version_id")
                .and_then(Value::as_str)
                .unwrap_or(&b_norm);
            let t_label = args
                .get("target_version_id")
                .and_then(Value::as_str)
                .unwrap_or(&t_norm);
            let report =
                compare_artifact_bytes(b_label, &b_norm, &b_bytes, t_label, &t_norm, &t_bytes);
            serde_json::to_value(report).map_err(|e| WorkToolError::DocumentParse(e.to_string()))
        }
        "inspect_spreadsheet" => {
            let path = req_str(&args, "path")?;
            let sample = args
                .get("sample_rows")
                .and_then(Value::as_u64)
                .map_or(10, |v| (v as usize).clamp(1, 50));
            let (_norm, abs) = resolve_workspace_path(root, &path)?;
            let doc = parse_document_file(&abs)?;
            let ds = TabularDataset::from_parsed_document(&doc)?;
            serde_json::to_value(ds.schema_summary(sample))
                .map_err(|e| WorkToolError::DocumentParse(e.to_string()))
        }
        "execute_readonly_sql" => {
            let path = req_str(&args, "path")?;
            let sql = req_str(&args, "sql")?;
            let max_rows = args
                .get("max_rows")
                .and_then(Value::as_u64)
                .map_or(200, |v| (v as usize).clamp(1, 500));
            let (_norm, abs) = resolve_workspace_path(root, &path)?;
            let doc = parse_document_file(&abs)?;
            let ds = TabularDataset::from_parsed_document(&doc)?;
            let mut ws = TempSqlWorkspace::from_dataset(&ds, false)?;
            let limits = SqlExecutionLimits {
                max_rows,
                ..SqlExecutionLimits::default()
            };
            let res = ws.execute_readonly(&sql, limits, &cancel)?;
            serde_json::to_value(res).map_err(|e| WorkToolError::SqlExecution(e.to_string()))
        }
        "create_chart" => {
            let ds_path = req_str(&args, "dataset_path")?;
            let out_path = req_str(&args, "output_path")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let chart_val = args.get("chart").ok_or_else(|| {
                WorkToolError::InvalidArgument("missing 'chart' object".to_owned())
            })?;
            let spec: ChartSpec = serde_json::from_value(chart_val.clone())
                .map_err(|e| WorkToolError::SchemaValidation(e.to_string()))?;
            let (_n, ds_abs) = resolve_workspace_path(root, &ds_path)?;
            let doc = parse_document_file(&ds_abs)?;
            let ds = TabularDataset::from_parsed_document(&doc)?;
            let chart = render_chart(&spec, &ds)?;
            let written = write_validated_output(
                root,
                &out_path,
                chart.svg.as_bytes(),
                ArtifactOutputFormat::Svg,
                allow_overwrite,
            )?;
            Ok(json!({
                "output_path": written.0,
                "sha256": written.1,
                "data_origin": chart.data_origin,
                "alt_description": chart.alt_description,
                "warnings": chart.warnings,
            }))
        }
        "create_infographic" => {
            let out_path = req_str(&args, "output_path")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let spec_val = args.get("infographic").ok_or_else(|| {
                WorkToolError::InvalidArgument("missing 'infographic' object".to_owned())
            })?;
            let spec: InfographicSpec = serde_json::from_value(spec_val.clone())
                .map_err(|e| WorkToolError::SchemaValidation(e.to_string()))?;
            let is_png = out_path.to_ascii_lowercase().ends_with(".png");
            let rendered = render_infographic(&spec, is_png)?;
            let (bytes, fmt) = if is_png {
                (
                    rendered.png_bytes.unwrap_or_default(),
                    ArtifactOutputFormat::Png,
                )
            } else {
                (rendered.svg.into_bytes(), ArtifactOutputFormat::Svg)
            };
            let written = write_validated_output(root, &out_path, &bytes, fmt, allow_overwrite)?;
            Ok(json!({
                "output_path": written.0,
                "sha256": written.1,
                "warnings": rendered.warnings,
            }))
        }
        "create_diagram" => {
            let out_path = req_str(&args, "output_path")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let rendered = if let Some(diag_val) = args.get("diagram") {
                let spec: DiagramSpec = serde_json::from_value(diag_val.clone())
                    .map_err(|e| WorkToolError::SchemaValidation(e.to_string()))?;
                render_structured_diagram(&spec)?
            } else {
                let src = req_str(&args, "mermaid_source")?;
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Diagram");
                render_mermaid_to_svg(title, &src, ArtifactThemeMode::Light)?
            };
            let is_mmd = out_path.to_ascii_lowercase().ends_with(".mmd");
            let (bytes, fmt) = if is_mmd {
                (
                    rendered.mermaid_source.as_bytes().to_vec(),
                    ArtifactOutputFormat::Mermaid,
                )
            } else {
                (rendered.svg.as_bytes().to_vec(), ArtifactOutputFormat::Svg)
            };
            let written = write_validated_output(root, &out_path, &bytes, fmt, allow_overwrite)?;
            Ok(json!({
                "output_path": written.0,
                "sha256": written.1,
                "mermaid_source": rendered.mermaid_source,
                "node_count": rendered.node_count,
                "edge_count": rendered.edge_count,
            }))
        }
        "create_web_artifact" => {
            let out_path = req_str(&args, "output_path")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(dash_val) = args.get("dashboard") {
                let dash_spec: DashboardSpec = serde_json::from_value(dash_val.clone())
                    .map_err(|e| WorkToolError::SchemaValidation(e.to_string()))?;
                let rendered = render_dashboard(&dash_spec)?;
                let written = write_validated_output(
                    root,
                    &out_path,
                    rendered.html.as_bytes(),
                    ArtifactOutputFormat::Html,
                    allow_overwrite,
                )?;
                return Ok(json!({
                    "output_path": written.0,
                    "sha256": written.1,
                    "sandbox_policy": rendered.policy,
                    "has_static_fallback": !rendered.static_fallback_html.is_empty(),
                }));
            }
            let spec_val = args.get("spec").ok_or_else(|| {
                WorkToolError::InvalidArgument(
                    "provide either 'dashboard' or 'spec' for create_web_artifact".to_owned(),
                )
            })?;
            let mut spec = validate_artifact_spec_json(spec_val)?;
            spec.target_format = ArtifactOutputFormat::Html;
            let strict_guardrails = args
                .get("strict_guardrails")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if strict_guardrails {
                let guardrail_errors = crate::artifacts::validate_strict_work_guardrails(&spec);
                if !guardrail_errors.is_empty() {
                    return Err(WorkToolError::SchemaValidation(format!(
                        "Strict Work guardrail violation(s): {}",
                        guardrail_errors.join("; ")
                    )));
                }
            }
            let rendered = render_artifact(&spec, templates)?;
            let validation = validate_rendered_artifact(&rendered, Some(&spec));
            if validation.status == ArtifactValidationStatus::Failed {
                return Err(WorkToolError::ArtifactValidation(
                    validation.errors.join("; "),
                ));
            }
            let written = write_validated_output(
                root,
                &out_path,
                &rendered.bytes,
                ArtifactOutputFormat::Html,
                allow_overwrite,
            )?;
            Ok(json!({
                "output_path": written.0,
                "sha256": written.1,
                "validation": validation,
            }))
        }
        "create_artifact" => {
            let out_path = req_str(&args, "output_path")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let spec = if let Some(spec_val) = args.get("spec") {
                validate_artifact_spec_json(spec_val)?
            } else if let Some(md) = args
                .get("markdown_content")
                .or_else(|| args.get("content"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let fmt = if let Some(f) = args.get("format").and_then(Value::as_str) {
                    ArtifactOutputFormat::parse(f)?
                } else {
                    let ext = Path::new(&out_path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("md");
                    ArtifactOutputFormat::parse(ext)?
                };
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        Path::new(&out_path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Document")
                            .to_owned()
                    });
                if fmt == ArtifactOutputFormat::Html && looks_like_raw_html_document(md) {
                    let sanitized = crate::web_artifacts::sanitize_html_document_artifact(md)?;
                    let written = write_validated_output(
                        root,
                        &out_path,
                        sanitized.as_bytes(),
                        ArtifactOutputFormat::Html,
                        allow_overwrite,
                    )?;
                    return Ok(json!({
                        "output_path": written.0,
                        "format": "html",
                        "template_id": "sanitized-html-document",
                        "sha256": written.1,
                    }));
                }
                markdown_to_artifact_spec(&title, md, fmt)?
            } else {
                return Err(WorkToolError::InvalidArgument(
                    "provide either 'markdown_content' (simplest) or a structured 'spec' object"
                        .to_owned(),
                ));
            };
            let strict_guardrails = args
                .get("strict_guardrails")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if strict_guardrails {
                let guardrail_errors = crate::artifacts::validate_strict_work_guardrails(&spec);
                if !guardrail_errors.is_empty() {
                    return Err(WorkToolError::SchemaValidation(format!(
                        "Strict Work guardrail violation(s): {}",
                        guardrail_errors.join("; ")
                    )));
                }
            }
            let rendered = render_artifact(&spec, templates)?;
            let validation = validate_rendered_artifact(&rendered, Some(&spec));
            if validation.status == ArtifactValidationStatus::Failed {
                return Err(WorkToolError::ArtifactValidation(
                    validation.errors.join("; "),
                ));
            }
            let written = write_validated_output(
                root,
                &out_path,
                &rendered.bytes,
                spec.target_format,
                allow_overwrite,
            )?;
            Ok(json!({
                "output_path": written.0,
                "format": spec.target_format.as_str(),
                "template_id": rendered.template_id,
                "sha256": written.1,
                "validation": validation,
            }))
        }
        "edit_artifact" => {
            let out_path = req_str(&args, "output_path")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let base_val = args.get("base_spec").ok_or_else(|| {
                WorkToolError::InvalidArgument("missing 'base_spec' object".to_owned())
            })?;
            let base: StructuredArtifactSpec = validate_artifact_spec_json(base_val)?;
            let edits_val = args.get("edits").ok_or_else(|| {
                WorkToolError::InvalidArgument("missing 'edits' array".to_owned())
            })?;
            let edits: Vec<ArtifactEditOp> = serde_json::from_value(edits_val.clone())
                .map_err(|e| WorkToolError::SchemaValidation(e.to_string()))?;
            let (updated, notes) = apply_artifact_edits(&base, &edits)?;
            let rendered = render_artifact(&updated, templates)?;
            let validation = validate_rendered_artifact(&rendered, Some(&updated));
            if validation.status == ArtifactValidationStatus::Failed {
                return Err(WorkToolError::ArtifactValidation(
                    validation.errors.join("; "),
                ));
            }
            let written = write_validated_output(
                root,
                &out_path,
                &rendered.bytes,
                updated.target_format,
                allow_overwrite,
            )?;
            Ok(json!({
                "output_path": written.0,
                "sha256": written.1,
                "change_notes": notes,
                "validation": validation,
            }))
        }
        "validate_artifact" => {
            let path = req_str(&args, "path")?;
            let (norm, abs) = resolve_workspace_path(root, &path)?;
            let bytes = std::fs::read(&abs)
                .map_err(|e| WorkToolError::Io(format!("failed reading '{norm}': {e}")))?;
            let fmt_doc = crate::document::detect_document_format(&norm, &bytes);
            let out_fmt = match fmt_doc {
                DocumentFormat::Pdf => ArtifactOutputFormat::Pdf,
                DocumentFormat::Docx => ArtifactOutputFormat::Docx,
                DocumentFormat::Xlsx => ArtifactOutputFormat::Xlsx,
                DocumentFormat::Csv => ArtifactOutputFormat::Csv,
                DocumentFormat::Pptx => ArtifactOutputFormat::Pptx,
                DocumentFormat::Markdown => ArtifactOutputFormat::Markdown,
                DocumentFormat::Html => ArtifactOutputFormat::Html,
                DocumentFormat::Css => ArtifactOutputFormat::Css,
                DocumentFormat::Svg => ArtifactOutputFormat::Svg,
                DocumentFormat::Mermaid => ArtifactOutputFormat::Mermaid,
                DocumentFormat::Latex => ArtifactOutputFormat::Latex,
                DocumentFormat::Image => ArtifactOutputFormat::Png,
                _ => ArtifactOutputFormat::Markdown,
            };
            let rendered = crate::rendering::RenderedArtifact {
                format: out_fmt,
                mime_type: out_fmt.mime_type().to_owned(),
                suggested_extension: out_fmt.extension().to_owned(),
                template_id: "existing-file".to_owned(),
                template_version: "1.0.0".to_owned(),
                sha256: crate::rendering::sha256_hex(&bytes),
                bytes,
                lifecycle_stage: kestrel_core::resources::ArtifactLifecycleStage::Rendered,
                warnings: Vec::new(),
            };
            let report = validate_rendered_artifact(&rendered, None);
            serde_json::to_value(report)
                .map_err(|e| WorkToolError::ArtifactValidation(e.to_string()))
        }
        "export_artifact" => {
            let src = req_str(&args, "source_path")?;
            let dst = req_str(&args, "target_path")?;
            let fmt_str = req_str(&args, "format")?;
            let allow_overwrite = args
                .get("allow_overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let fmt = ArtifactOutputFormat::parse(&fmt_str)?;
            let res = export_artifact_file(root, &src, &dst, fmt, None, allow_overwrite)?;
            serde_json::to_value(res).map_err(|e| WorkToolError::Rendering(e.to_string()))
        }
        "process_document_batch" => {
            let paths = req_str_array(&args, "paths")?;
            let max_conc = args
                .get("max_concurrency")
                .and_then(Value::as_u64)
                .map_or(4, |v| (v as usize).clamp(1, 8));
            let prior: Option<BatchWorkflowCheckpoint> = args
                .get("checkpoint")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let (result, _docs) =
                run_document_batch(root, &paths, max_conc, prior.as_ref(), progress, cancel)
                    .await?;
            serde_json::to_value(result).map_err(|e| WorkToolError::DocumentParse(e.to_string()))
        }
        other => Err(WorkToolError::InvalidArgument(format!(
            "unknown Work Agent tool '{other}'"
        ))),
    }
}

fn write_validated_output(
    workspace_root: &Path,
    raw_rel_path: &str,
    bytes: &[u8],
    format: ArtifactOutputFormat,
    allow_overwrite: bool,
) -> Result<(String, String), WorkToolError> {
    let scope = validate_artifact_scope(workspace_root, raw_rel_path, None, allow_overwrite)?;
    if scope.requires_explicit_approval {
        return Err(WorkToolError::ScopeViolation(format!(
            "destination '{}' already exists; non-destructive policy requires a new version filename or explicit overwrite approval",
            scope.normalized_rel_path
        )));
    }
    let abs = workspace_root.join(&scope.normalized_rel_path);
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| WorkToolError::Io(format!("failed creating output directory: {e}")))?;
    }
    std::fs::write(&abs, bytes).map_err(|e| {
        WorkToolError::Io(format!("failed writing {} artifact: {e}", format.as_str()))
    })?;
    Ok((
        scope.normalized_rel_path,
        crate::rendering::sha256_hex(bytes),
    ))
}

fn req_str(args: &Value, key: &str) -> Result<String, WorkToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| WorkToolError::InvalidArgument(format!("missing required string '{key}'")))
}

fn req_str_array(args: &Value, key: &str) -> Result<Vec<String>, WorkToolError> {
    let arr = args
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| WorkToolError::InvalidArgument(format!("missing required array '{key}'")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                WorkToolError::InvalidArgument(format!("'{key}' must contain non-empty strings"))
            })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn looks_like_raw_html_document(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("<!doctype html")
        || low.contains("<html")
        || (low.contains("<style")
            && (low.contains("<div") || low.contains("<svg") || low.contains("<table")))
        || (low.contains("<svg") && low.contains("<table"))
}

fn is_summary_row_label(cell: &str) -> bool {
    let label = cell.trim().to_ascii_lowercase();
    [
        "total", "subtotal", "soma", "sum", "média", "media", "average",
    ]
    .iter()
    .any(|kw| label == *kw || label.starts_with(&format!("{kw} ")))
}

/// Inserts a blank line before a GFM pipe-table header+separator that immediately follows
/// a non-blank text line so `pulldown_cmark` splits prose notes and tables cleanly.
fn normalize_markdown_table_breaks(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len() + 4);
    for idx in 0..lines.len() {
        let cur = lines[idx].trim();
        let next = lines.get(idx + 1).map(|l| l.trim()).unwrap_or("");
        let starts_table = cur.contains('|') && is_gfm_table_separator(next);
        if starts_table
            && let Some(prev) = out.last()
            && !prev.trim().is_empty()
            && !prev.trim().starts_with('#')
            && !prev.trim().contains('|')
        {
            out.push("");
        }
        out.push(lines[idx]);
    }
    out.join("\n")
}

fn is_gfm_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return false;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cols: Vec<&str> = inner.split('|').collect();
    if cols.is_empty() {
        return false;
    }
    cols.iter().all(|cell| {
        let c = cell.trim();
        let c = c.strip_prefix(':').unwrap_or(c);
        let c = c.strip_suffix(':').unwrap_or(c);
        c.len() >= 3 && c.bytes().all(|b| b == b'-')
    })
}

/// Deterministically converts standard Markdown (`#`/`##` headings, GFM pipe tables, bullet/ordered
/// lists, fenced code blocks, paragraphs) into a validated [`StructuredArtifactSpec`] so small
/// models can cleanly generate valid DOCX, PDF, PPTX, XLSX, CSV, HTML, or LaTeX artifacts.
pub fn markdown_to_artifact_spec(
    title: &str,
    markdown: &str,
    target_format: ArtifactOutputFormat,
) -> Result<StructuredArtifactSpec, WorkToolError> {
    use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

    let normalized = normalize_markdown_table_breaks(markdown);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);

    let mut sections: Vec<crate::artifacts::ArtifactSection> = Vec::new();
    let mut cur_heading = title.to_owned();
    let mut cur_level: u8 = 1;
    let mut cur_blocks: Vec<crate::artifacts::ContentBlock> = Vec::new();

    let mut in_heading: Option<u8> = None;
    let mut heading_buf = String::new();
    let mut in_paragraph = false;
    let mut para_buf = String::new();
    let mut in_list_ordered: Option<bool> = None;
    let mut list_items: Vec<String> = Vec::new();
    let mut item_buf = String::new();
    let mut in_item = false;
    let mut in_code: Option<Option<String>> = None;
    let mut code_buf = String::new();
    let mut in_table = false;
    let mut in_table_head = false;
    let mut table_headers: Vec<String> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut table_cur_row: Vec<String> = Vec::new();
    let mut in_table_cell = false;
    let mut cell_buf = String::new();

    let flush_section = |heading: &str,
                         level: u8,
                         blocks: &mut Vec<crate::artifacts::ContentBlock>,
                         out: &mut Vec<crate::artifacts::ArtifactSection>| {
        if !blocks.is_empty() {
            out.push(crate::artifacts::ArtifactSection {
                id: format!("sec_{}", out.len() + 1),
                heading: heading.to_owned(),
                level: level.clamp(1, 6),
                blocks: std::mem::take(blocks),
                speaker_notes: None,
            });
        }
    };

    for event in Parser::new_ext(&normalized, opts) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
                heading_buf.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(lvl) = in_heading.take() {
                    flush_section(&cur_heading, cur_level, &mut cur_blocks, &mut sections);
                    let h = heading_buf.trim();
                    cur_heading = if h.is_empty() {
                        title.to_owned()
                    } else {
                        h.to_owned()
                    };
                    cur_level = lvl;
                }
            }
            Event::Start(Tag::Table(_)) => {
                in_table = true;
                table_headers.clear();
                table_rows.clear();
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                if !table_headers.is_empty() || !table_rows.is_empty() {
                    let headers = std::mem::take(&mut table_headers);
                    let mut rows = std::mem::take(&mut table_rows);
                    let merge_candidate: Option<Vec<String>> = if rows.is_empty()
                        && headers.first().is_some_and(|c| is_summary_row_label(c))
                    {
                        Some(headers.clone())
                    } else if rows.len() == 1
                        && rows[0].first().is_some_and(|c| is_summary_row_label(c))
                    {
                        Some(rows[0].clone())
                    } else {
                        None
                    };
                    let merged = if let (
                        Some(summary_row),
                        Some(crate::artifacts::ContentBlock::Table {
                            headers: prev_headers,
                            rows: prev_rows,
                            ..
                        }),
                    ) = (merge_candidate, cur_blocks.last_mut())
                        && prev_headers.len() == summary_row.len()
                    {
                        prev_rows.push(summary_row);
                        true
                    } else {
                        false
                    };
                    if !merged {
                        cur_blocks.push(crate::artifacts::ContentBlock::Table {
                            title: None,
                            headers,
                            rows: std::mem::take(&mut rows),
                            formulas: Vec::new(),
                            column_types: Vec::new(),
                        });
                    }
                }
            }
            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                table_cur_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                in_table_head = false;
                table_headers = std::mem::take(&mut table_cur_row);
            }
            Event::Start(Tag::TableRow) => {
                table_cur_row.clear();
            }
            Event::End(TagEnd::TableRow) => {
                if in_table && !in_table_head {
                    table_rows.push(std::mem::take(&mut table_cur_row));
                }
            }
            Event::Start(Tag::TableCell) => {
                in_table_cell = true;
                cell_buf.clear();
            }
            Event::End(TagEnd::TableCell) => {
                in_table_cell = false;
                table_cur_row.push(cell_buf.trim().to_owned());
            }
            Event::Start(Tag::List(first)) => {
                in_list_ordered = Some(first.is_some());
                list_items.clear();
            }
            Event::End(TagEnd::List(_)) => {
                if let Some(ordered) = in_list_ordered.take()
                    && !list_items.is_empty()
                {
                    cur_blocks.push(crate::artifacts::ContentBlock::List {
                        ordered,
                        items: std::mem::take(&mut list_items),
                    });
                }
            }
            Event::Start(Tag::Item) => {
                in_item = true;
                item_buf.clear();
            }
            Event::End(TagEnd::Item) => {
                in_item = false;
                let item = item_buf.trim();
                if !item.is_empty() {
                    list_items.push(item.to_owned());
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(l) if !l.trim().is_empty() => Some(l.trim().to_owned()),
                    _ => None,
                };
                in_code = Some(lang);
                code_buf.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(language) = in_code.take() {
                    cur_blocks.push(crate::artifacts::ContentBlock::CodeBlock {
                        language,
                        code: std::mem::take(&mut code_buf),
                    });
                }
            }
            Event::Start(Tag::Paragraph) if !in_item && !in_table_cell => {
                in_paragraph = true;
                para_buf.clear();
            }
            Event::End(TagEnd::Paragraph) if in_paragraph => {
                in_paragraph = false;
                let p = para_buf.trim();
                if !p.is_empty() {
                    cur_blocks
                        .push(crate::artifacts::ContentBlock::Paragraph { text: p.to_owned() });
                }
            }
            Event::Text(t) | Event::Code(t) => {
                if in_heading.is_some() {
                    heading_buf.push_str(&t);
                } else if in_table_cell {
                    cell_buf.push_str(&t);
                } else if in_code.is_some() {
                    code_buf.push_str(&t);
                } else if in_item {
                    item_buf.push_str(&t);
                } else if in_paragraph {
                    para_buf.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if in_table_cell {
                    cell_buf.push(' ');
                } else if in_item {
                    item_buf.push(' ');
                } else if in_paragraph {
                    para_buf.push(' ');
                } else if in_code.is_some() {
                    code_buf.push('\n');
                }
            }
            _ => {}
        }
    }

    flush_section(&cur_heading, cur_level, &mut cur_blocks, &mut sections);

    if sections.is_empty() {
        sections.push(crate::artifacts::ArtifactSection {
            id: "sec_1".to_owned(),
            heading: title.to_owned(),
            level: 1,
            blocks: vec![crate::artifacts::ContentBlock::Paragraph {
                text: markdown.trim().to_owned(),
            }],
            speaker_notes: None,
        });
    }

    let spec = StructuredArtifactSpec {
        schema_version: crate::artifacts::CURRENT_ARTIFACT_SCHEMA_VERSION,
        title: title.to_owned(),
        subtitle: None,
        author: None,
        summary: None,
        template_id: None,
        theme: ArtifactThemeMode::Light,
        target_format,
        metadata: std::collections::BTreeMap::new(),
        sections,
        sources: Vec::new(),
    };
    crate::artifacts::validate_artifact_spec(&spec)?;
    Ok(spec)
}

/// Adapter implementing [`kestrel_core::ports::provider::ResearchPdfExporter`] via
/// `kestrel-tools-work`'s deterministic Markdown → PDF 1.4 renderer (`M14`).
#[derive(Debug, Default, Clone)]
pub struct WorkResearchPdfExporter {
    templates: TemplateRegistry,
}

impl WorkResearchPdfExporter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            templates: TemplateRegistry::with_builtins(),
        }
    }
}

impl kestrel_core::ports::provider::ResearchPdfExporter for WorkResearchPdfExporter {
    fn render_pdf<'a>(
        &'a self,
        report: &'a kestrel_core::research::ResearchReport,
    ) -> BoxFuture<'a, Result<Vec<u8>, kestrel_core::error::StorageError>> {
        let title = format!("Research Report: {}", report.session.topic);
        let markdown = if report.markdown.is_empty() {
            kestrel_core::research::render_research_markdown(report)
        } else {
            report.markdown.clone()
        };
        let templates = self.templates.clone();
        Box::pin(async move {
            let spec = markdown_to_artifact_spec(&title, &markdown, ArtifactOutputFormat::Pdf)
                .map_err(|e| kestrel_core::error::StorageError::Io(e.to_string()))?;
            let rendered = render_artifact(&spec, &templates)
                .map_err(|e| kestrel_core::error::StorageError::Io(e.to_string()))?;
            Ok(rendered.bytes)
        })
    }
}
