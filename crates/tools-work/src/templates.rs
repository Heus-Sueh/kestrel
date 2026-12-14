//! Shared versioned Layout & Template Registry (`M11 §11.2`).
//!
//! Built-in and project-scoped templates share stable IDs and schema versions and can be
//! reused across compatible artifact formats without silently mutating previously rendered files.

use serde::{Deserialize, Serialize};

use crate::design::{ArtifactThemeMode, DesignTokens};
use crate::error::WorkToolError;

/// Supported artifact output formats inside Kestrel's Unified Artifact Generation Pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactOutputFormat {
    Markdown,
    Csv,
    Xlsx,
    Docx,
    Pptx,
    Pdf,
    Html,
    Css,
    Svg,
    Mermaid,
    Latex,
    Png,
}

impl ArtifactOutputFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Csv => "csv",
            Self::Xlsx => "xlsx",
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::Pdf => "pdf",
            Self::Html => "html",
            Self::Css => "css",
            Self::Svg => "svg",
            Self::Mermaid => "mermaid",
            Self::Latex => "latex",
            Self::Png => "png",
        }
    }

    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Csv => "csv",
            Self::Xlsx => "xlsx",
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::Pdf => "pdf",
            Self::Html => "html",
            Self::Css => "css",
            Self::Svg => "svg",
            Self::Mermaid => "mmd",
            Self::Latex => "tex",
            Self::Png => "png",
        }
    }

    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown",
            Self::Csv => "text/csv",
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Pptx => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            Self::Pdf => "application/pdf",
            Self::Html => "text/html",
            Self::Css => "text/css",
            Self::Svg => "image/svg+xml",
            Self::Mermaid => "text/vnd.mermaid",
            Self::Latex => "application/x-tex",
            Self::Png => "image/png",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, WorkToolError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "md" | "markdown" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            "xlsx" | "excel" | "spreadsheet" => Ok(Self::Xlsx),
            "docx" | "word" => Ok(Self::Docx),
            "pptx" | "slides" | "presentation" => Ok(Self::Pptx),
            "pdf" => Ok(Self::Pdf),
            "html" | "htm" | "web" => Ok(Self::Html),
            "css" => Ok(Self::Css),
            "svg" => Ok(Self::Svg),
            "mmd" | "mermaid" => Ok(Self::Mermaid),
            "tex" | "latex" => Ok(Self::Latex),
            "png" => Ok(Self::Png),
            other => Err(WorkToolError::UnsupportedFormat(format!(
                "unsupported artifact output format '{other}'"
            ))),
        }
    }
}

/// Versioned layout template descriptor shared across renderers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactTemplate {
    pub id: String,
    pub schema_version: String,
    pub name: String,
    pub description: String,
    pub project_scoped: bool,
    pub supported_formats: Vec<ArtifactOutputFormat>,
    pub default_theme: ArtifactThemeMode,
    pub include_header_footer: bool,
    pub include_toc: bool,
    pub max_columns_per_table: usize,
    pub tokens: DesignTokens,
}

/// Registry storing built-in and project-scoped versioned layout templates.
#[derive(Debug, Clone)]
pub struct TemplateRegistry {
    templates: Vec<ArtifactTemplate>,
}

impl Default for TemplateRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl TemplateRegistry {
    #[must_use]
    pub fn with_builtins() -> Self {
        let light = DesignTokens::kestrel_light();
        let dark = DesignTokens::kestrel_dark();
        let templates = vec![
            ArtifactTemplate {
                id: "executive-report".to_owned(),
                schema_version: "1.0.0".to_owned(),
                name: "Executive Report".to_owned(),
                description: "Clean multi-section report with executive summary, tables, charts, and citations."
                    .to_owned(),
                project_scoped: false,
                supported_formats: vec![
                    ArtifactOutputFormat::Markdown,
                    ArtifactOutputFormat::Html,
                    ArtifactOutputFormat::Docx,
                    ArtifactOutputFormat::Pdf,
                    ArtifactOutputFormat::Latex,
                    ArtifactOutputFormat::Mermaid,
                ],
                default_theme: ArtifactThemeMode::Light,
                include_header_footer: true,
                include_toc: true,
                max_columns_per_table: 12,
                tokens: light.clone(),
            },
            ArtifactTemplate {
                id: "technical-spec".to_owned(),
                schema_version: "1.0.0".to_owned(),
                name: "Technical Specification".to_owned(),
                description: "Structured engineering specification supporting code blocks, equations, diagrams, and tables."
                    .to_owned(),
                project_scoped: false,
                supported_formats: vec![
                    ArtifactOutputFormat::Markdown,
                    ArtifactOutputFormat::Html,
                    ArtifactOutputFormat::Docx,
                    ArtifactOutputFormat::Pdf,
                    ArtifactOutputFormat::Latex,
                    ArtifactOutputFormat::Mermaid,
                ],
                default_theme: ArtifactThemeMode::Light,
                include_header_footer: true,
                include_toc: true,
                max_columns_per_table: 16,
                tokens: light.clone(),
            },
            ArtifactTemplate {
                id: "financial-workbook".to_owned(),
                schema_version: "1.0.0".to_owned(),
                name: "Analytical Workbook".to_owned(),
                description: "Multi-sheet spreadsheet with summary sheet, formatted headers, and numeric columns."
                    .to_owned(),
                project_scoped: false,
                supported_formats: vec![ArtifactOutputFormat::Xlsx, ArtifactOutputFormat::Csv],
                default_theme: ArtifactThemeMode::Light,
                include_header_footer: false,
                include_toc: false,
                max_columns_per_table: 64,
                tokens: light.clone(),
            },
            ArtifactTemplate {
                id: "presentation-deck".to_owned(),
                schema_version: "1.0.0".to_owned(),
                name: "Presentation Deck".to_owned(),
                description: "Consistent slide hierarchy with titles, concise bullet layouts, tables, and speaker notes."
                    .to_owned(),
                project_scoped: false,
                supported_formats: vec![ArtifactOutputFormat::Pptx, ArtifactOutputFormat::Pdf],
                default_theme: ArtifactThemeMode::Light,
                include_header_footer: true,
                include_toc: false,
                max_columns_per_table: 8,
                tokens: light.clone(),
            },
            ArtifactTemplate {
                id: "interactive-dashboard".to_owned(),
                schema_version: "1.0.0".to_owned(),
                name: "Interactive Dashboard".to_owned(),
                description: "Responsive KPI + chart + filterable table dashboard with static fallback."
                    .to_owned(),
                project_scoped: false,
                supported_formats: vec![
                    ArtifactOutputFormat::Html,
                    ArtifactOutputFormat::Css,
                    ArtifactOutputFormat::Svg,
                ],
                default_theme: ArtifactThemeMode::Dark,
                include_header_footer: true,
                include_toc: false,
                max_columns_per_table: 20,
                tokens: dark,
            },
            ArtifactTemplate {
                id: "visual-infographic".to_owned(),
                schema_version: "1.0.0".to_owned(),
                name: "Visual Infographic".to_owned(),
                description: "Structured stat cards, charts, sections, and source attribution rendered to SVG/PNG/PDF."
                    .to_owned(),
                project_scoped: false,
                supported_formats: vec![
                    ArtifactOutputFormat::Svg,
                    ArtifactOutputFormat::Png,
                    ArtifactOutputFormat::Pdf,
                    ArtifactOutputFormat::Html,
                ],
                default_theme: ArtifactThemeMode::Light,
                include_header_footer: true,
                include_toc: false,
                max_columns_per_table: 8,
                tokens: light,
            },
        ];
        Self { templates }
    }

    pub fn register(&mut self, template: ArtifactTemplate) {
        if let Some(slot) = self.templates.iter_mut().find(|t| t.id == template.id) {
            *slot = template;
        } else {
            self.templates.push(template);
        }
    }

    #[must_use]
    pub fn list(&self) -> &[ArtifactTemplate] {
        &self.templates
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ArtifactTemplate> {
        self.templates.iter().find(|t| t.id == id)
    }

    /// Selects a validated template for `format`, automatically choosing a sensible default when
    /// `template_id` is `None` (Simple Mode automatic selection).
    pub fn resolve_for_format(
        &self,
        template_id: Option<&str>,
        format: ArtifactOutputFormat,
    ) -> Result<&ArtifactTemplate, WorkToolError> {
        if let Some(id) = template_id {
            let tpl = self.get(id).ok_or_else(|| {
                WorkToolError::SchemaValidation(format!("template '{id}' was not found"))
            })?;
            if !tpl.supported_formats.contains(&format) {
                return Err(WorkToolError::SchemaValidation(format!(
                    "template '{}' does not support output format '{}'",
                    tpl.id,
                    format.as_str()
                )));
            }
            return Ok(tpl);
        }
        let default_id = match format {
            ArtifactOutputFormat::Xlsx | ArtifactOutputFormat::Csv => "financial-workbook",
            ArtifactOutputFormat::Pptx => "presentation-deck",
            ArtifactOutputFormat::Html => "executive-report",
            ArtifactOutputFormat::Svg | ArtifactOutputFormat::Png => "visual-infographic",
            _ => "executive-report",
        };
        self.get(default_id)
            .filter(|t| t.supported_formats.contains(&format))
            .or_else(|| {
                self.templates
                    .iter()
                    .find(|t| t.supported_formats.contains(&format))
            })
            .ok_or_else(|| {
                WorkToolError::UnsupportedFormat(format!(
                    "no registered template supports format '{}'",
                    format.as_str()
                ))
            })
    }
}
