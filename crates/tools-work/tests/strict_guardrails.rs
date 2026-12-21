use kestrel_tools_work::artifacts::{
    ArtifactSection, ArtifactSourceRef, ContentBlock, StructuredArtifactSpec, TableColumnType,
    validate_strict_work_guardrails,
};
use kestrel_tools_work::templates::ArtifactOutputFormat;

fn base_spec(
    format: ArtifactOutputFormat,
    blocks: Vec<ContentBlock>,
    with_source: bool,
) -> StructuredArtifactSpec {
    StructuredArtifactSpec {
        schema_version: 1,
        title: "Test Artifact".to_owned(),
        subtitle: None,
        author: None,
        target_format: format,
        template_id: None,
        summary: None,
        theme: Default::default(),
        sections: vec![ArtifactSection {
            id: "s1".to_owned(),
            heading: "Data".to_owned(),
            level: 1,
            blocks,
            speaker_notes: None,
        }],
        sources: if with_source {
            vec![ArtifactSourceRef {
                resource_id: "res-1".to_owned(),
                label: "vendas.csv".to_owned(),
                location: Some("rows 1-10".to_owned()),
            }]
        } else {
            Vec::new()
        },
        metadata: Default::default(),
    }
}

#[test]
fn xlsx_rejects_currency_percent_strings_and_static_totals_but_accepts_formulas() {
    let bad = base_spec(
        ArtifactOutputFormat::Xlsx,
        vec![ContentBlock::Table {
            title: Some("Vendas".to_owned()),
            headers: vec!["Item".to_owned(), "Valor".to_owned(), "Margem".to_owned()],
            rows: vec![
                vec!["A".to_owned(), "R$ 1.250,00".to_owned(), "15%".to_owned()],
                vec!["Total".to_owned(), "1250".to_owned(), "15".to_owned()],
            ],
            formulas: Vec::new(),
            column_types: vec![
                TableColumnType::Text,
                TableColumnType::Currency,
                TableColumnType::Percent,
            ],
        }],
        false,
    );
    let errs = validate_strict_work_guardrails(&bad);
    assert!(errs.iter().any(|e| e.contains("R$ 1.250,00")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("15%")), "{errs:?}");
    assert!(
        errs.iter().any(|e| e.contains("Excel formulas")),
        "{errs:?}"
    );
    assert!(errs.iter().any(|e| e.contains("sources")), "{errs:?}");

    let good = base_spec(
        ArtifactOutputFormat::Xlsx,
        vec![ContentBlock::Table {
            title: Some("Vendas".to_owned()),
            headers: vec!["Item".to_owned(), "Valor".to_owned(), "Margem".to_owned()],
            rows: vec![
                vec!["A".to_owned(), "1250.00".to_owned(), "0.15".to_owned()],
                vec!["B".to_owned(), "".to_owned(), "-0.05".to_owned()],
                vec![
                    "Total".to_owned(),
                    "=SUM(B2:B3)".to_owned(),
                    "=AVERAGE(C2:C3)".to_owned(),
                ],
            ],
            formulas: Vec::new(),
            column_types: vec![
                TableColumnType::Text,
                TableColumnType::Currency,
                TableColumnType::Percent,
            ],
        }],
        true,
    );
    assert!(
        validate_strict_work_guardrails(&good).is_empty(),
        "valid typed XLSX with real formulas and provenance must pass"
    );

    let bad_share_avg = base_spec(
        ArtifactOutputFormat::Xlsx,
        vec![ContentBlock::Table {
            title: Some("Vendas".to_owned()),
            headers: vec![
                "Produto".to_owned(),
                "Valor".to_owned(),
                "Participação".to_owned(),
            ],
            rows: vec![
                vec!["Alpha".to_owned(), "100".to_owned(), "0.25".to_owned()],
                vec!["Beta".to_owned(), "250.5".to_owned(), "0.75".to_owned()],
                vec![
                    "Total".to_owned(),
                    "=SUM(B2:B3)".to_owned(),
                    "=AVERAGE(C2:C3)".to_owned(),
                ],
            ],
            formulas: Vec::new(),
            column_types: Vec::new(),
        }],
        true,
    );
    let share_errs = validate_strict_work_guardrails(&bad_share_avg);
    assert!(
        share_errs
            .iter()
            .any(|e| e.contains("must use '=SUM(...)'") && e.contains("Participação")),
        "expected AVERAGE on Participação Total to be rejected: {share_errs:?}"
    );
}

#[test]
fn docx_and_pptx_enforce_table_column_and_paragraph_limits() {
    let docx_bad = base_spec(
        ArtifactOutputFormat::Docx,
        vec![
            ContentBlock::Paragraph {
                text: "a".repeat(950),
            },
            ContentBlock::Table {
                title: None,
                headers: vec!["1", "2", "3", "4", "5", "6", "7"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                rows: vec![vec!["x".to_owned(); 7]],
                formulas: Vec::new(),
                column_types: Vec::new(),
            },
        ],
        true,
    );
    let docx_errs = validate_strict_work_guardrails(&docx_bad);
    assert!(
        docx_errs.iter().any(|e| e.contains("<= 900")),
        "{docx_errs:?}"
    );
    assert!(
        docx_errs.iter().any(|e| e.contains("<= 6")),
        "{docx_errs:?}"
    );

    let pptx_bad = base_spec(
        ArtifactOutputFormat::Pptx,
        vec![
            ContentBlock::Paragraph {
                text: "b".repeat(450),
            },
            ContentBlock::Table {
                title: None,
                headers: vec!["1", "2", "3", "4", "5", "6"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                rows: vec![vec!["y".to_owned(); 6]],
                formulas: Vec::new(),
                column_types: Vec::new(),
            },
        ],
        true,
    );
    let pptx_errs = validate_strict_work_guardrails(&pptx_bad);
    assert!(
        pptx_errs.iter().any(|e| e.contains("<= 400")),
        "{pptx_errs:?}"
    );
    assert!(
        pptx_errs.iter().any(|e| e.contains("<= 5")),
        "{pptx_errs:?}"
    );
}

#[test]
fn markdown_table_converts_to_real_table_and_enforces_spreadsheet_guardrails() {
    let md_bad = "\
Nota: todos os números desta planilha são estimativas.
| Produto | Quantidade | Preço Unitário | Participação |
| --- | --- | --- | --- |
| Produto A | 120 | 450,00 | 35% |
| Produto B | 85 | R$ 120,00 | 30% |
| Total | 205 | 570,00 | 65% |
";
    let spec = kestrel_tools_work::markdown_to_artifact_spec(
        "Vendas — Estimativas",
        md_bad,
        ArtifactOutputFormat::Xlsx,
    )
    .expect("markdown table should convert to structured spec");

    let blocks = &spec.sections[0].blocks;
    assert!(
        matches!(&blocks[0], ContentBlock::Paragraph { text } if text.contains("estimativas")),
        "note must stay a separate paragraph: {blocks:?}"
    );
    assert!(
        matches!(&blocks[1], ContentBlock::Table { headers, rows, .. } if headers.len() == 4 && rows.len() == 3),
        "GFM pipe table must parse into ContentBlock::Table: {blocks:?}"
    );

    let errs = validate_strict_work_guardrails(&spec);
    assert!(errs.iter().any(|e| e.contains("450,00")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("35%")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("R$ 120,00")), "{errs:?}");
    assert!(
        errs.iter().any(|e| e.contains("Excel formulas")),
        "{errs:?}"
    );
    assert!(errs.iter().any(|e| e.contains("sources")), "{errs:?}");

    // Ensure valid Markdown table renders into a dedicated multi-column worksheet (never Summary!B4 pipe dump)
    // and decimal-comma strings never silently scale 100x.
    let md_good = "\
# Dados
| Produto | Quantidade | Preco |
| --- | --- | --- |
| Produto A | 120 | 450.00 |
| Produto B | 85 | 120.50 |
| Total | =SUM(B2:B3) | =SUM(C2:C3) |

# Premissas
Todos os valores são estimativas iniciais.
";
    let good_spec = kestrel_tools_work::markdown_to_artifact_spec(
        "Vendas — Estimativas",
        md_good,
        ArtifactOutputFormat::Xlsx,
    )
    .unwrap();
    assert!(
        validate_strict_work_guardrails(&good_spec).is_empty(),
        "valid markdown spreadsheet with formulas and Premissas section must pass"
    );

    let registry = kestrel_tools_work::templates::TemplateRegistry::with_builtins();
    let rendered = kestrel_tools_work::rendering::render_artifact(&good_spec, &registry).unwrap();
    let parsed =
        kestrel_tools_work::document::parse_document_bytes("vendas.xlsx", &rendered.bytes).unwrap();
    let data_sheet = parsed
        .tables
        .iter()
        .find(|t| t.name == "Dados")
        .expect("expected dedicated 'Dados' sheet");
    assert_eq!(data_sheet.headers, vec!["Produto", "Quantidade", "Preco"]);
    assert_eq!(data_sheet.rows.len(), 3);
    assert!(
        data_sheet
            .formulas
            .iter()
            .any(|(_, f)| f.contains("SUM(B2:B3)")),
        "calamine must preserve =SUM(B2:B3) formula: {:?}",
        data_sheet.formulas
    );
    assert!(
        parsed.tables.iter().any(|t| t.name == "Summary"),
        "expected Summary sheet to preserve Premissas note"
    );

    // Regression: ensure decimal comma "450,00" is never silently rendered as 45000.
    let bad_rendered = kestrel_tools_work::rendering::render_artifact(&spec, &registry).unwrap();
    let bad_parsed =
        kestrel_tools_work::document::parse_document_bytes("bad.xlsx", &bad_rendered.bytes)
            .unwrap();
    let flat = format!("{bad_parsed:?}");
    assert!(
        !flat.contains("45000"),
        "decimal comma 450,00 must never silently become 45000: {flat}"
    );
}

#[test]
fn docx_markdown_table_renders_styled_ooxml_with_fonts_spacing_margins_and_borders() {
    let md = "\
# Resumo
Texto curto e bem espaçado.

# Comparativo
| Produto | Nota |
| --- | --- |
| Item A | 10 |
| Item B | 20 |

# Premissas
Valores ilustrativos.
";
    let spec =
        kestrel_tools_work::markdown_to_artifact_spec("Relatório", md, ArtifactOutputFormat::Docx)
            .expect("markdown docx spec should parse");
    assert!(validate_strict_work_guardrails(&spec).is_empty());

    let registry = kestrel_tools_work::templates::TemplateRegistry::with_builtins();
    let rendered = kestrel_tools_work::rendering::render_artifact(&spec, &registry).unwrap();

    // Verify OOXML styles, spacing, fonts, page margins, and table borders/header.
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&rendered.bytes)).unwrap();
    let mut styles_xml = String::new();
    std::io::Read::read_to_string(
        &mut archive.by_name("word/styles.xml").unwrap(),
        &mut styles_xml,
    )
    .unwrap();
    assert!(styles_xml.contains("<w:docDefaults>"));
    assert!(styles_xml.contains("<w:rFonts"));
    assert!(styles_xml.contains("w:line=\"276\""));
    assert!(styles_xml.contains("w:styleId=\"ListParagraph\""));

    let mut document_xml = String::new();
    std::io::Read::read_to_string(
        &mut archive.by_name("word/document.xml").unwrap(),
        &mut document_xml,
    )
    .unwrap();
    assert!(document_xml.contains("<w:pgMar"));
    assert!(document_xml.contains("<w:tblBorders>"));
    assert!(document_xml.contains("<w:tblHeader/>"));
    assert!(document_xml.contains("<w:tblCellMar>"));

    // Read-back verification via document parser.
    let parsed =
        kestrel_tools_work::document::parse_document_bytes("relatorio.docx", &rendered.bytes)
            .unwrap();
    let combined = parsed.combined_text(4096);
    assert!(combined.contains("Texto curto"), "{combined}");
    assert!(
        parsed.sections.len() >= 3,
        "table-only DOCX section 'Comparativo' must be preserved: {:?}",
        parsed.sections.iter().map(|s| &s.title).collect::<Vec<_>>()
    );
    assert!(
        parsed
            .tables
            .iter()
            .any(|t| t.rows.iter().flatten().any(|c| c == "Item A")),
        "DOCX table must round-trip via parse_document_bytes: {:?}",
        parsed.tables
    );
}

#[test]
fn html_document_artifact_preserves_svg_style_table_and_strips_scripts() {
    let raw = "<!doctype html><html><head><style>.card { display: grid; }</style></head>\
<body><script>alert(1)</script><div class=\"card\"><svg viewBox=\"0 0 100 40\"><rect x=\"0\" y=\"0\" width=\"50\" height=\"20\" fill=\"#0ea5e9\"/></svg><table><tr><th>Q</th><th>V</th></tr><tr><td>Q1</td><td>12000</td></tr></table></div></body></html>";
    let out = kestrel_tools_work::web_artifacts::sanitize_html_document_artifact(raw)
        .expect("safe HTML dashboard must pass");
    assert!(out.contains("<style>"), "{out}");
    assert!(out.contains(".card { display: grid; }"), "{out}");
    assert!(out.contains("<svg"), "{out}");
    assert!(out.contains("<rect"), "{out}");
    assert!(out.contains("<table>"), "{out}");
    assert!(!out.contains("<script"), "{out}");
    assert!(!out.contains("alert(1)"), "{out}");

    let unsafe_css = "<style>body { width: expression(1); }</style><div>x</div>";
    assert!(
        kestrel_tools_work::web_artifacts::sanitize_html_document_artifact(unsafe_css).is_err()
    );
}

#[test]
fn split_total_table_merges_back_into_dados_sheet_without_creating_dados_2() {
    let md = "\
# Dados
| Regiao | Qtd | Receita |
| --- | --- | --- |
| Norte | 15 | 1000 |
| Sul | 35 | 1600 |

| Total | =SUM(B2:B3) | =SUM(C2:C3) |
| --- | --- | --- |

# Premissas
Calculado via SQL.
";
    let spec =
        kestrel_tools_work::markdown_to_artifact_spec("Resumo Q1", md, ArtifactOutputFormat::Xlsx)
            .unwrap();
    let registry = kestrel_tools_work::templates::TemplateRegistry::with_builtins();
    let rendered = kestrel_tools_work::rendering::render_artifact(&spec, &registry).unwrap();
    let parsed =
        kestrel_tools_work::document::parse_document_bytes("resumo.xlsx", &rendered.bytes).unwrap();
    assert!(
        !parsed.tables.iter().any(|t| t.name == "Dados_2"),
        "Total row split by blank line must merge into Dados, never create Dados_2: {:?}",
        parsed.tables.iter().map(|t| &t.name).collect::<Vec<_>>()
    );
    let dados = parsed.tables.iter().find(|t| t.name == "Dados").unwrap();
    assert_eq!(dados.rows.len(), 3, "{dados:?}");
    assert!(
        dados.formulas.iter().any(|(_, f)| f.contains("SUM(B2:B3)")),
        "{dados:?}"
    );
}
