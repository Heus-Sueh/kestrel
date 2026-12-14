//! M11 §32, §33, §34, §36 Tests: Structured Generation & Repair, Non-Destructive Editing,
//! Visualization & Infographic Validation, Diagrams & Mermaid Sandbox, Web Artifacts & Security,
//! Goal Contract Scope Enforcement, and Structural Version Diffs.

use kestrel_core::goal_integrity::{GoalContract, GoalScope};
use kestrel_tools_work::artifacts::{
    ArtifactEditOp, ArtifactSection, ContentBlock, apply_artifact_edits,
    validate_artifact_spec_json, validate_artifact_with_bounded_repair,
};
use kestrel_tools_work::design::ArtifactThemeMode;
use kestrel_tools_work::diagrams::{
    DiagramEdge, DiagramKind, DiagramNode, DiagramSpec, render_mermaid_to_svg,
    render_structured_diagram, validate_mermaid_source,
};
use kestrel_tools_work::rendering::render_artifact;
use kestrel_tools_work::spreadsheet::TabularDataset;
use kestrel_tools_work::templates::{ArtifactOutputFormat, TemplateRegistry};
use kestrel_tools_work::validation::{compare_artifact_bytes, validate_artifact_scope};
use kestrel_tools_work::visualization::{
    ChartKind, ChartSeriesSpec, ChartSpec, DataOrigin, InfographicSection, InfographicSpec,
    InfographicStatCard, render_chart, render_infographic,
};
use kestrel_tools_work::web_artifacts::{
    DashboardChartPanel, DashboardKpiCard, DashboardSpec, DashboardTablePanel, render_dashboard,
    sanitize_html_for_preview, sanitize_svg, validate_safe_css,
};
use serde_json::json;

#[test]
fn structured_generation_schema_migration_repair_and_non_destructive_edit() {
    // 1. v0 -> v1 schema migration works cleanly.
    let v0 = json!({
        "schema_version": 0,
        "title": "Legacy Spec",
        "target_format": "markdown",
        "content": "Migrated body content."
    });
    let migrated = validate_artifact_spec_json(&v0).unwrap();
    assert_eq!(migrated.schema_version, 1);
    assert_eq!(migrated.sections.len(), 1);

    // 2. Bounded targeted repair recovers missing sections array.
    let invalid = json!({
        "schema_version": 1,
        "title": "Incomplete Report",
        "target_format": "markdown"
    });
    let (repaired, log) = validate_artifact_with_bounded_repair(invalid, 2, |prev, err| {
        assert!(err.contains("sections"));
        let mut next = prev.clone();
        next["sections"] = json!([{
            "id": "s1",
            "heading": "Introduction",
            "level": 1,
            "blocks": [{ "type": "paragraph", "text": "Recovered section body." }]
        }]);
        Some(next)
    })
    .unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(repaired.sections[0].id, "s1");

    // 3. Non-destructive editing preserves unrelated sections.
    let (v2, notes) = apply_artifact_edits(
        &repaired,
        &[
            ArtifactEditOp::AppendSection {
                section: ArtifactSection {
                    id: "s2".to_owned(),
                    heading: "Findings".to_owned(),
                    level: 1,
                    blocks: vec![ContentBlock::Paragraph {
                        text: "New validated finding.".to_owned(),
                    }],
                    speaker_notes: None,
                },
            },
            ArtifactEditOp::UpdateTitle {
                title: "Updated Report".to_owned(),
            },
        ],
    )
    .unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(
        repaired.sections.len(),
        1,
        "original spec must remain untouched"
    );
    assert_eq!(v2.sections.len(), 2);
    assert_eq!(
        v2.sections[0], repaired.sections[0],
        "unrelated section must be preserved verbatim"
    );

    // 4. Deterministic rendering yields identical bytes & hash for identical inputs.
    let reg = TemplateRegistry::with_builtins();
    let r1 = render_artifact(&v2, &reg).unwrap();
    let r2 = render_artifact(&v2, &reg).unwrap();
    assert_eq!(r1.sha256, r2.sha256);
    assert_eq!(r1.bytes, r2.bytes);

    // 5. Template incompatibility is rejected explicitly.
    let mut bad_tpl = v2.clone();
    bad_tpl.template_id = Some("financial-workbook".to_owned());
    bad_tpl.target_format = ArtifactOutputFormat::Pptx;
    assert!(render_artifact(&bad_tpl, &reg).is_err());
}

#[test]
fn visualization_validates_dataset_never_fabricates_missing_data_and_renders_all_kinds() {
    let csv = b"month,sales,cost,label\nJan,120,80,alpha\nFeb,,90,beta\nMar,180,100,gamma\n";
    let ds = TabularDataset::from_bytes("metrics.csv", csv).unwrap();

    // Missing column rejected
    let missing_col = ChartSpec {
        title: "Bad".to_owned(),
        subtitle: None,
        kind: ChartKind::Bar,
        table_name: "metrics".to_owned(),
        category_column: "month".to_owned(),
        series: vec![ChartSeriesSpec {
            label: "Ghost".to_owned(),
            value_column: "nonexistent".to_owned(),
            unit: None,
        }],
        x_axis_label: None,
        y_axis_label: None,
        data_origin: DataOrigin::Measured,
        theme: ArtifactThemeMode::Light,
        width: 640,
        height: 360,
    };
    assert!(render_chart(&missing_col, &ds).is_err());

    // Non-numeric series column rejected
    let wrong_type = ChartSpec {
        series: vec![ChartSeriesSpec {
            label: "Text".to_owned(),
            value_column: "label".to_owned(),
            unit: None,
        }],
        ..missing_col.clone()
    };
    assert!(render_chart(&wrong_type, &ds).is_err());

    // Valid chart skips missing Feb sales WITHOUT fabricating 0 or interpolating!
    for kind in [
        ChartKind::Bar,
        ChartKind::HorizontalBar,
        ChartKind::Line,
        ChartKind::Area,
        ChartKind::Pie,
        ChartKind::Donut,
        ChartKind::Histogram,
        ChartKind::StackedBar,
        ChartKind::Comparison,
    ] {
        let spec = ChartSpec {
            title: format!("Sales {kind:?}"),
            subtitle: None,
            kind,
            table_name: "metrics".to_owned(),
            category_column: "month".to_owned(),
            series: vec![
                ChartSeriesSpec {
                    label: "Sales".to_owned(),
                    value_column: "sales".to_owned(),
                    unit: Some("USD".to_owned()),
                },
                ChartSeriesSpec {
                    label: "Cost".to_owned(),
                    value_column: "cost".to_owned(),
                    unit: Some("USD".to_owned()),
                },
            ],
            x_axis_label: Some("Month".to_owned()),
            y_axis_label: Some("USD".to_owned()),
            data_origin: DataOrigin::Measured,
            theme: ArtifactThemeMode::Dark,
            width: 720,
            height: 400,
        };
        let chart = render_chart(&spec, &ds).unwrap();
        assert_eq!(chart.series[0].values, vec![Some(120.0), None, Some(180.0)]);
        assert_eq!(chart.series[0].missing_count, 1);
        assert!(
            chart
                .warnings
                .iter()
                .any(|w| w.contains("without fabricating"))
        );
        assert!(chart.svg.contains("<svg") && !chart.svg.contains("<script"));
    }

    // Infographic SVG + PNG rasterization
    let info = render_infographic(
        &InfographicSpec {
            title: "Q1 Snapshot".to_owned(),
            subtitle: Some("Verified KPIs".to_owned()),
            stats: vec![InfographicStatCard {
                label: "Revenue".to_owned(),
                value: "$420K".to_owned(),
                delta: Some("+18% YoY".to_owned()),
                data_origin: DataOrigin::Measured,
            }],
            sections: vec![InfographicSection {
                heading: "Key Takeaway".to_owned(),
                body: "Deterministic SVG infographics keep numbers exact.".to_owned(),
            }],
            sources: vec!["metrics.csv".to_owned()],
            theme: ArtifactThemeMode::Light,
        },
        true,
    )
    .unwrap();
    assert!(info.svg.contains("Q1 Snapshot"));
    assert!(
        info.png_bytes
            .unwrap()
            .starts_with(&[0x89, b'P', b'N', b'G'])
    );
}

#[test]
fn diagram_mermaid_validation_blocks_unsafe_directives_and_renders_deterministic_svg() {
    for unsafe_mmd in [
        "flowchart TD\n  A --> B\n  click A \"javascript:alert(1)\"",
        "%%{init: {'theme': 'dark'}}%%\nflowchart TD\n  A --> B",
        "flowchart TD\n  A[file:///etc/passwd] --> B",
    ] {
        assert!(
            validate_mermaid_source(unsafe_mmd).is_err(),
            "must block unsafe Mermaid directive: {unsafe_mmd}"
        );
    }

    let diag = render_structured_diagram(&DiagramSpec {
        title: "Work Agent Pipeline".to_owned(),
        kind: DiagramKind::Architecture,
        nodes: vec![
            DiagramNode {
                id: "ingest".to_owned(),
                label: "Document Parser".to_owned(),
                group: None,
                shape: None,
            },
            DiagramNode {
                id: "render".to_owned(),
                label: "Deterministic Renderer".to_owned(),
                group: None,
                shape: None,
            },
            DiagramNode {
                id: "validate".to_owned(),
                label: "Read-back Validator".to_owned(),
                group: None,
                shape: None,
            },
        ],
        edges: vec![
            DiagramEdge {
                from: "ingest".to_owned(),
                to: "render".to_owned(),
                label: Some("spec".to_owned()),
            },
            DiagramEdge {
                from: "render".to_owned(),
                to: "validate".to_owned(),
                label: Some("bytes".to_owned()),
            },
        ],
        theme: ArtifactThemeMode::Dark,
    })
    .unwrap();
    assert_eq!(diag.node_count, 3);
    assert_eq!(diag.edge_count, 2);
    assert!(diag.mermaid_source.contains("flowchart TD"));
    assert!(diag.svg.contains("Document Parser"));

    let parsed_mmd = render_mermaid_to_svg(
        "Auth Flow",
        "sequenceDiagram\n  User->>API: login",
        ArtifactThemeMode::Light,
    )
    .unwrap();
    assert_eq!(parsed_mmd.edge_count, 1);
}

#[test]
fn web_artifacts_dashboard_sanitization_and_goal_contract_scope_security() {
    // 1. SVG sanitizer removes script, foreignObject, onload, external hrefs.
    let malicious_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><script>steal()</script><foreignObject><iframe></iframe></foreignObject><a href="javascript:pwn()"><rect width="10" height="10"/></a><image href="https://evil.example/track.png"/></svg>"#;
    let clean_svg = sanitize_svg(malicious_svg).unwrap();
    assert!(!clean_svg.sanitized_svg.contains("<script"));
    assert!(!clean_svg.sanitized_svg.contains("onload"));
    assert!(!clean_svg.sanitized_svg.contains("javascript:"));
    assert!(!clean_svg.sanitized_svg.contains("https://evil.example"));
    assert!(clean_svg.stripped_items.len() >= 4);

    // 2. HTML preview sanitizer enforces strict CSP and strips scripts/iframes/external src.
    let malicious_html = r#"<html><head></head><body><h1>Safe Title</h1><script>fetch('https://evil.com')</script><iframe src="https://evil.com"></iframe><img src="file:///etc/passwd" onerror="alert(1)"></body></html>"#;
    let preview = sanitize_html_for_preview(malicious_html).unwrap();
    assert!(!preview.sanitized_html.contains("<script"));
    assert!(!preview.sanitized_html.contains("<iframe"));
    assert!(!preview.sanitized_html.contains("onerror"));
    assert!(preview.sanitized_html.contains("Content-Security-Policy"));
    assert!(!preview.policy.allow_scripts);
    assert!(!preview.policy.allow_network);
    assert!(!preview.policy.allow_filesystem);
    assert!(preview.plain_text_fallback.contains("Safe Title"));

    assert!(validate_safe_css("@import url('https://evil.com/x.css');").is_err());

    // 3. Dashboard composition produces sandboxed interactive HTML AND static fallback.
    let dash = render_dashboard(&DashboardSpec {
        title: "Operations Dashboard".to_owned(),
        summary: Some("Live project metrics".to_owned()),
        kpis: vec![DashboardKpiCard {
            label: "Uptime".to_owned(),
            value: "99.95%".to_owned(),
            change: Some("+0.1%".to_owned()),
            data_origin: DataOrigin::Measured,
        }],
        charts: vec![DashboardChartPanel {
            id: "c1".to_owned(),
            title: "Trend".to_owned(),
            svg: "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"50\"><rect width=\"100\" height=\"50\"/></svg>".to_owned(),
            data_origin: DataOrigin::Calculated,
        }],
        tables: vec![DashboardTablePanel {
            id: "t1".to_owned(),
            title: "Services".to_owned(),
            headers: vec!["Service".to_owned(), "Status".to_owned()],
            rows: vec![vec!["API".to_owned(), "OK".to_owned()]],
            filterable: true,
        }],
        enable_declarative_controls: true,
        data_sources: vec!["ops.csv".to_owned()],
        theme: ArtifactThemeMode::Dark,
    })
    .unwrap();
    assert!(dash.static_fallback_html.contains("script-src 'none'"));
    assert!(!dash.static_fallback_html.contains("<script>"));
    assert!(dash.html.contains("Content-Security-Policy"));
    assert!(dash.html.contains("kestrel-table-filter"));

    // 4. Goal Contract Scope Validation blocks read-only, forbidden paths, out-of-scope paths, and silent overwrites.
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("existing.md"), "source doc").unwrap();

    let mut read_only_goal = GoalContract::new(
        None,
        None,
        "Review docs only",
        GoalScope::read_only(),
        Vec::new(),
        Vec::new(),
        false,
    );
    assert!(
        validate_artifact_scope(ws.path(), "reports/out.md", Some(&read_only_goal), false).is_err()
    );

    read_only_goal.scope.allow_mutations = true;
    read_only_goal.scope.allowed_path_prefixes = vec!["reports".to_owned()];
    read_only_goal.scope.denied_path_prefixes = vec!["reports/secret".to_owned()];
    assert!(
        validate_artifact_scope(ws.path(), "reports/q1.md", Some(&read_only_goal), false).is_ok()
    );
    assert!(
        validate_artifact_scope(ws.path(), "src/main.rs", Some(&read_only_goal), false).is_err()
    );
    assert!(
        validate_artifact_scope(
            ws.path(),
            "reports/secret/leak.md",
            Some(&read_only_goal),
            false
        )
        .is_err()
    );
    assert!(validate_artifact_scope(ws.path(), "../escape.md", None, false).is_err());

    let overwrite_decision =
        validate_artifact_scope(ws.path(), "existing.md", None, false).unwrap();
    assert!(overwrite_decision.overwrites_existing_file);
    assert!(overwrite_decision.requires_explicit_approval);

    // 5. Structural version diff across CSV spreadsheet & opaque binary metadata.
    let csv_v1 = b"Region,Rev\nNA,100\nEMEA,80\n";
    let csv_v2 = b"Region,Rev\nNA,120\nEMEA,80\nAPAC,50\n";
    let csv_diff = compare_artifact_bytes("v1", "sales.csv", csv_v1, "v2", "sales.csv", csv_v2);
    assert_eq!(csv_diff.comparison_mode, "spreadsheet_structural");
    assert!(csv_diff.summary.contains("row count changed: 2 -> 3"));
    assert!(csv_diff.unified_diff.contains("100") && csv_diff.unified_diff.contains("120"));

    let bin_diff = compare_artifact_bytes(
        "v1",
        "blob.bin",
        &[1, 2, 3],
        "v2",
        "blob.bin",
        &[1, 2, 3, 4],
    );
    assert_eq!(bin_diff.comparison_mode, "binary_metadata");
    assert!(bin_diff.limitation_note.is_some());
}
