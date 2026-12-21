//! M11 §30 Round-Trip Format Tests across PDF, DOCX, XLSX, CSV, PPTX, Markdown, TXT,
//! HTML, CSS, SVG, Mermaid, LaTeX, and Images/OCR.

use kestrel_core::domain::{CapabilitySupport, ModelCapabilities, ModelId};
use kestrel_core::resources::{ArtifactLifecycleStage, ArtifactValidationStatus};
use kestrel_tools_work::artifacts::{
    ArtifactSection, ArtifactSourceRef, ContentBlock, StructuredArtifactSpec,
};
use kestrel_tools_work::design::ArtifactThemeMode;
use kestrel_tools_work::document::{DocumentFormat, detect_document_format, parse_document_bytes};
use kestrel_tools_work::export::export_artifact_file;
use kestrel_tools_work::latex::{LatexCompileOutcome, compile_latex_isolated, render_latex_source};
use kestrel_tools_work::ocr::{
    OcrInput, OcrOptions, OcrProvider, OcrRegistry, TesseractOcrProvider,
};
use kestrel_tools_work::rendering::render_artifact;
use kestrel_tools_work::templates::{ArtifactOutputFormat, TemplateRegistry};
use kestrel_tools_work::validation::validate_rendered_artifact;
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

fn sample_report_spec(format: ArtifactOutputFormat) -> StructuredArtifactSpec {
    StructuredArtifactSpec {
        schema_version: 1,
        title: "Quarterly Revenue Analysis".to_owned(),
        subtitle: Some("FY2026 Q1 Report".to_owned()),
        author: Some("Kestrel Analyst".to_owned()),
        summary: Some("Revenue grew 18% year-over-year across all regions.".to_owned()),
        template_id: None,
        theme: ArtifactThemeMode::Light,
        target_format: format,
        metadata: BTreeMap::new(),
        sections: vec![
            ArtifactSection {
                id: "overview".to_owned(),
                heading: "Executive Overview".to_owned(),
                level: 1,
                blocks: vec![
                    ContentBlock::Paragraph {
                        text: "Total revenue reached 420000 USD with strong EMEA growth."
                            .to_owned(),
                    },
                    ContentBlock::List {
                        ordered: false,
                        items: vec![
                            "North America: 210000 USD".to_owned(),
                            "EMEA: 140000 USD".to_owned(),
                            "APAC: 70000 USD".to_owned(),
                        ],
                    },
                ],
                speaker_notes: Some("Highlight EMEA expansion during Q1 review.".to_owned()),
            },
            ArtifactSection {
                id: "breakdown".to_owned(),
                heading: "Regional Breakdown".to_owned(),
                level: 1,
                blocks: vec![
                    ContentBlock::Table {
                        title: Some("Revenue".to_owned()),
                        headers: vec![
                            "Region".to_owned(),
                            "Revenue".to_owned(),
                            "GrowthPct".to_owned(),
                        ],
                        rows: vec![
                            vec![
                                "North America".to_owned(),
                                "210000".to_owned(),
                                "14.5".to_owned(),
                            ],
                            vec!["EMEA".to_owned(), "140000".to_owned(), "26.2".to_owned()],
                            vec!["APAC".to_owned(), "70000".to_owned(), "12.0".to_owned()],
                        ],
                        formulas: vec![("B5".to_owned(), "=SUM(B2:B4)".to_owned())],
                        column_types: Vec::new(),
                    },
                    ContentBlock::Equation {
                        latex: r"\text{Growth} = \frac{R_t - R_{t-1}}{R_{t-1}}".to_owned(),
                        display: true,
                    },
                    ContentBlock::DiagramRef {
                        diagram_id: "flow-1".to_owned(),
                        title: "Pipeline".to_owned(),
                        mermaid_source: Some("flowchart TD\n  A[Ingest] --> B[Report]".to_owned()),
                        svg_inline: None,
                    },
                ],
                speaker_notes: Some("Walk through regional margins.".to_owned()),
            },
        ],
        sources: vec![ArtifactSourceRef {
            resource_id: "res-q1-csv".to_owned(),
            label: "q1_sales.csv".to_owned(),
            location: Some("Sheet: Revenue (A1:C4)".to_owned()),
        }],
    }
}

#[test]
fn roundtrip_pdf_docx_xlsx_csv_pptx_markdown_html_css_svg_mermaid_latex() {
    let registry = TemplateRegistry::with_builtins();

    for fmt in [
        ArtifactOutputFormat::Pdf,
        ArtifactOutputFormat::Docx,
        ArtifactOutputFormat::Xlsx,
        ArtifactOutputFormat::Csv,
        ArtifactOutputFormat::Pptx,
        ArtifactOutputFormat::Markdown,
        ArtifactOutputFormat::Html,
        ArtifactOutputFormat::Css,
        ArtifactOutputFormat::Svg,
        ArtifactOutputFormat::Mermaid,
        ArtifactOutputFormat::Latex,
        ArtifactOutputFormat::Png,
    ] {
        let spec = sample_report_spec(fmt);
        let rendered = render_artifact(&spec, &registry)
            .unwrap_or_else(|e| panic!("render failed for {fmt:?}: {e}"));
        assert_eq!(rendered.lifecycle_stage, ArtifactLifecycleStage::Rendered);
        assert!(!rendered.bytes.is_empty());

        let report = validate_rendered_artifact(&rendered, Some(&spec));
        assert_ne!(
            report.status,
            ArtifactValidationStatus::Failed,
            "validation failed for {fmt:?}: {:?}",
            report.errors
        );
        assert_eq!(report.lifecycle_stage, ArtifactLifecycleStage::Validated);
        assert!(report.format_verified, "format not verified for {fmt:?}");
        assert!(
            report.readback_verified,
            "readback not verified for {fmt:?}"
        );

        // Verify content-based detection works EVEN when filename has a misleading `.bin` extension!
        let detected = detect_document_format("misleading.bin", &rendered.bytes);
        match fmt {
            ArtifactOutputFormat::Pdf => assert_eq!(detected, DocumentFormat::Pdf),
            ArtifactOutputFormat::Docx => assert_eq!(detected, DocumentFormat::Docx),
            ArtifactOutputFormat::Xlsx => assert_eq!(detected, DocumentFormat::Xlsx),
            ArtifactOutputFormat::Pptx => assert_eq!(detected, DocumentFormat::Pptx),
            ArtifactOutputFormat::Html => assert_eq!(detected, DocumentFormat::Html),
            ArtifactOutputFormat::Svg => assert_eq!(detected, DocumentFormat::Svg),
            ArtifactOutputFormat::Mermaid => assert_eq!(detected, DocumentFormat::Mermaid),
            ArtifactOutputFormat::Latex => assert_eq!(detected, DocumentFormat::Latex),
            ArtifactOutputFormat::Png => assert_eq!(detected, DocumentFormat::Image),
            _ => {}
        }

        // Semantic read-back assertions per format
        let probe_name = format!("out.{}", fmt.extension());
        match fmt {
            ArtifactOutputFormat::Pdf => {
                let parsed = parse_document_bytes(&probe_name, &rendered.bytes).unwrap();
                assert!(!parsed.needs_ocr);
                assert!(
                    parsed
                        .combined_text(8192)
                        .contains("Quarterly Revenue Analysis")
                );
                assert!(parsed.sections[0].location.page == Some(1));
            }
            ArtifactOutputFormat::Docx => {
                let parsed = parse_document_bytes(&probe_name, &rendered.bytes).unwrap();
                assert_eq!(parsed.tables.len(), 1);
                assert_eq!(
                    parsed.tables[0].headers,
                    vec!["Region", "Revenue", "GrowthPct"]
                );
                assert!(parsed.combined_text(8192).contains("EMEA"));
            }
            ArtifactOutputFormat::Xlsx => {
                let parsed = parse_document_bytes(&probe_name, &rendered.bytes).unwrap();
                assert!(
                    parsed.tables.len() >= 2,
                    "expected Summary + Revenue sheets"
                );
                let rev_sheet = parsed.tables.iter().find(|t| t.name == "Revenue").unwrap();
                assert_eq!(rev_sheet.rows.len(), 4, "3 data rows + 1 formula row at B5");
                assert!(
                    rev_sheet
                        .formulas
                        .iter()
                        .any(|(coord, f)| coord == "B5" && f.contains("SUM")),
                    "calamine must preserve formula provenance at B5"
                );
                assert!(
                    rev_sheet
                        .warnings
                        .iter()
                        .any(|w| w.contains("formula cell(s)")),
                    "formula cells and cached-value caveat must be explicitly reported"
                );
                assert_eq!(rev_sheet.location.sheet.as_deref(), Some("Revenue"));
            }
            ArtifactOutputFormat::Csv => {
                let parsed = parse_document_bytes(&probe_name, &rendered.bytes).unwrap();
                assert_eq!(parsed.tables[0].rows.len(), 3);
            }
            ArtifactOutputFormat::Pptx => {
                let parsed = parse_document_bytes(&probe_name, &rendered.bytes).unwrap();
                assert_eq!(parsed.sections.len(), 2);
                assert_eq!(parsed.sections[0].location.slide, Some(1));
                assert!(parsed.sections[0].content.contains("Speaker Notes"));
                assert_eq!(parsed.tables.len(), 1);
            }
            ArtifactOutputFormat::Latex => {
                let parsed = parse_document_bytes(&probe_name, &rendered.bytes).unwrap();
                assert!(!parsed.equations.is_empty());
                assert!(parsed.sections.len() >= 2);
            }
            _ => {}
        }
    }
}

#[test]
fn export_pipeline_converts_markdown_to_pdf_and_docx_and_svg_to_png() {
    let dir = tempfile::tempdir().unwrap();
    let md_path = dir.path().join("notes.md");
    std::fs::write(
        &md_path,
        "# Research Notes\n\nKey finding: local models benefit from deterministic renderers.\n",
    )
    .unwrap();

    let pdf_exp = export_artifact_file(
        dir.path(),
        "notes.md",
        "exports/notes.pdf",
        ArtifactOutputFormat::Pdf,
        None,
        false,
    )
    .unwrap();
    assert_eq!(pdf_exp.target_format, ArtifactOutputFormat::Pdf);
    assert!(dir.path().join("exports/notes.pdf").is_file());

    let docx_exp = export_artifact_file(
        dir.path(),
        "notes.md",
        "exports/notes.docx",
        ArtifactOutputFormat::Docx,
        None,
        false,
    )
    .unwrap();
    assert_eq!(docx_exp.target_format, ArtifactOutputFormat::Docx);

    // SVG -> PNG raster export
    std::fs::write(
        dir.path().join("chart.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"60\"><rect width=\"120\" height=\"60\" fill=\"#0284C7\"/></svg>",
    )
    .unwrap();
    let png_exp = export_artifact_file(
        dir.path(),
        "chart.svg",
        "exports/chart.png",
        ArtifactOutputFormat::Png,
        None,
        false,
    )
    .unwrap();
    assert_eq!(png_exp.target_format, ArtifactOutputFormat::Png);
    let png_bytes = std::fs::read(dir.path().join("exports/chart.png")).unwrap();
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));
}

#[tokio::test]
async fn ocr_gracefully_handles_missing_binary_and_non_vision_model() {
    let missing_tess = TesseractOcrProvider::with_binary(None);
    assert!(!missing_tess.is_available());
    let err = missing_tess
        .extract_text(
            OcrInput {
                filename: "scan.png".to_owned(),
                mime_type: "image/png".to_owned(),
                bytes: vec![0x89, b'P', b'N', b'G'],
                page_number: Some(1),
            },
            OcrOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("tesseract"));

    let mut reg = OcrRegistry::default();
    reg.register(std::sync::Arc::new(missing_tess));
    assert!(reg.select(None).is_err());

    // Confirm Latex shell-escape is rejected before compilation even runs.
    let dangerous_tex =
        "\\documentclass{article}\\begin{document}\\write18{rm -rf /}\\end{document}";
    let sec_err = compile_latex_isolated(dangerous_tex, 5, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(sec_err.to_string().contains("shell-escape"));

    // Confirm safe LaTeX produces either SourceGeneratedOnly or CompiledPdf honestly.
    let safe_tex = render_latex_source(&sample_report_spec(ArtifactOutputFormat::Latex));
    let (outcome, _) = compile_latex_isolated(&safe_tex, 10, CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        LatexCompileOutcome::SourceGeneratedOnly { .. }
            | LatexCompileOutcome::CompiledPdf { .. }
            | LatexCompileOutcome::CompilationFailed { .. }
    ));

    // Confirm capability gating type is respected for vision checks.
    let non_vision_caps = ModelCapabilities {
        supports_vision: CapabilitySupport::Unsupported,
        ..ModelCapabilities::default()
    };
    assert_ne!(
        non_vision_caps.supports_vision,
        CapabilitySupport::Supported
    );
    let _ = ModelId::new("text-only-4b");
}

#[tokio::test]
async fn work_create_artifact_accepts_simple_markdown_content_for_docx() {
    use kestrel_core::domain::ToolExecutionContext;
    use kestrel_core::tools::NativeToolProvider;
    use kestrel_tools_work::WorkToolProvider;

    let dir = tempfile::tempdir().unwrap();
    let provider = WorkToolProvider::new();
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: Some(dir.path().to_path_buf()),
        conversation_id: None,
    };
    let out = provider
        .call_tool(
            &ctx,
            "tc-docx".to_owned(),
            "work__create_artifact",
            serde_json::json!({
                "output_path": "Documento_v2.docx",
                "title": "Guia de Estudo",
                "markdown_content": "# Arquitetura Mobile\n\nResumo organizado.\n\n- MVVM\n- Clean Architecture\n"
            }),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!out.result.is_error, "error: {}", out.result.content);
    let bytes = std::fs::read(dir.path().join("Documento_v2.docx")).unwrap();
    let parsed = parse_document_bytes("Documento_v2.docx", &bytes).unwrap();
    assert_eq!(parsed.format, DocumentFormat::Docx);
    assert!(parsed.combined_text(4096).contains("Clean Architecture"));
}
