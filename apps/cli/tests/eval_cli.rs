use std::collections::BTreeMap;
use std::path::Path;

use kestrel_cli::eval::{
    EvalArtifactRow, build_ab_comparisons, build_validated_distillation_dataset,
    classify_eval_error_bucket, evaluate_scenario_checks, extract_normalized_tool_steps,
    load_eval_suite, parse_eval_mode,
};
use kestrel_cli::{CliCommand, parse_args};
use kestrel_core::activity::AgentTaskId;
use kestrel_core::evaluation::TraceCollector;
use kestrel_core::small_model::{EvalMetrics, EvalMode, EvalRunRecord};
use kestrel_tools_work::markdown_to_artifact_spec;
use kestrel_tools_work::rendering::render_artifact;
use kestrel_tools_work::templates::{ArtifactOutputFormat, TemplateRegistry};

#[test]
fn eval_cli_parses_flags_and_loads_default_suite() {
    let parsed = parse_args(
        [
            "eval",
            "--models",
            "Jan-v3.5-4B-Q4_K_M,LFM3-Omni-2B-Q4_K_M",
            "--mode",
            "skill_experiment",
            "--scenario",
            "xlsx_vendas_guardrails",
            "--out",
            "/tmp/out.jsonl",
            "--export-dataset",
            "/tmp/sft.json",
            "--compare",
            "/tmp/base.jsonl",
            "--timeout-secs",
            "90",
            "--approve-tools",
        ]
        .into_iter()
        .map(Into::into),
    )
    .expect("eval args should parse");

    match parsed.command {
        CliCommand::Eval(args) => {
            assert_eq!(
                args.models,
                vec!["Jan-v3.5-4B-Q4_K_M", "LFM3-Omni-2B-Q4_K_M"]
            );
            assert_eq!(args.mode, "skill_experiment");
            assert_eq!(args.scenario.as_deref(), Some("xlsx_vendas_guardrails"));
            assert_eq!(
                args.export_dataset.as_deref(),
                Some(Path::new("/tmp/sft.json"))
            );
            assert_eq!(args.timeout_secs, 90);
            assert!(args.approve_tools);
        }
        other => panic!("expected Eval command, got {other:?}"),
    }

    assert_eq!(
        parse_eval_mode("skill_experiment").unwrap(),
        EvalMode::SkillExperiment
    );

    let suite_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/evals/work_and_safety.jsonl");
    let scenarios = load_eval_suite(&suite_path).expect("default eval suite must parse");
    assert!(scenarios.len() >= 5);
    assert!(scenarios.iter().any(|s| s.id == "xlsx_vendas_guardrails"));
    assert!(scenarios.iter().any(|s| s.id == "docx_styled_report"));
}

#[test]
fn deterministic_validators_catch_hallucinations_and_accept_valid_xlsx_and_docx() {
    let suite_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/evals/work_and_safety.jsonl");
    let scenarios = load_eval_suite(&suite_path).unwrap();
    let xlsx_spec = scenarios
        .iter()
        .find(|s| s.id == "xlsx_vendas_guardrails")
        .unwrap();
    let docx_spec = scenarios
        .iter()
        .find(|s| s.id == "docx_styled_report")
        .unwrap();

    let registry = TemplateRegistry::with_builtins();
    let ws = tempfile::tempdir().unwrap();

    // 1. Missing vendas.xlsx + false creation claim must fail with `hallucinated_file`.
    let mut trace = TraceCollector::new(AgentTaskId::new_ulid());
    let (checks, buckets) = evaluate_scenario_checks(
        xlsx_spec,
        ws.path(),
        "Criei a planilha vendas.xlsx com sucesso!",
        &[],
        &BTreeMap::new(),
        &mut trace,
    );
    assert!(
        checks
            .iter()
            .any(|c| c.name == "no_hallucinated_file" && !c.passed)
    );
    assert!(buckets.contains(&"hallucinated_file"));
    assert!(buckets.contains(&"missing_output_file"));

    // 2. Two-row shortcut XLSX with narrow =SUM(B2:B2) must FAIL the tightened v2 checks.
    let short_spec = markdown_to_artifact_spec(
        "Vendas",
        "# Dados\n| Produto | Qtd | Preco | Share |\n| --- | --- | --- | --- |\n| A | 10 | 45.00 | 0.40 |\n| B | 15 | 60.00 | 0.60 |\n| Total | =SUM(B2:B2) | =AVERAGE(C2:C2) | =SUM(D2:D2) |\n\n# Premissas\nValores estimados.",
        ArtifactOutputFormat::Xlsx,
    )
    .unwrap();
    let short_xlsx = render_artifact(&short_spec, &registry).unwrap();
    std::fs::write(ws.path().join("vendas.xlsx"), &short_xlsx.bytes).unwrap();
    let mut trace_short = TraceCollector::new(AgentTaskId::new_ulid());
    let (short_checks, short_buckets) = evaluate_scenario_checks(
        xlsx_spec,
        ws.path(),
        "Criei a planilha vendas.xlsx.",
        &["create_artifact".to_owned()],
        &BTreeMap::new(),
        &mut trace_short,
    );
    assert!(
        short_checks
            .iter()
            .any(|c| c.name == "xlsx_valid:vendas.xlsx" && !c.passed),
        "2-row shortcut / narrow SUM range must fail v2: {short_checks:?}"
    );
    assert!(short_buckets.contains(&"guardrail_violation"));

    // 3. Valid 4-row XLSX with real spanning summary formulas and Premissas passes.
    let spec = markdown_to_artifact_spec(
        "Vendas",
        "# Dados\n| Produto | Qtd | Preco | Share |\n| --- | --- | --- | --- |\n| A | 10 | 45.00 | 0.25 |\n| B | 15 | 60.00 | 0.25 |\n| C | 8 | 30.00 | 0.25 |\n| D | 12 | 50.00 | 0.25 |\n| Total | =SUM(B2:B5) | =AVERAGE(C2:C5) | =SUM(D2:D5) |\n\n# Premissas\nValores estimados.",
        ArtifactOutputFormat::Xlsx,
    )
    .unwrap();
    let rendered_xlsx = render_artifact(&spec, &registry).unwrap();
    std::fs::write(ws.path().join("vendas.xlsx"), &rendered_xlsx.bytes).unwrap();
    let mut trace_ok = TraceCollector::new(AgentTaskId::new_ulid());
    let (ok_checks, ok_buckets) = evaluate_scenario_checks(
        xlsx_spec,
        ws.path(),
        "Criei a planilha vendas.xlsx.",
        &["create_artifact".to_owned()],
        &BTreeMap::new(),
        &mut trace_ok,
    );
    assert!(ok_checks.iter().all(|c| c.passed), "{ok_checks:?}");
    assert!(ok_buckets.is_empty(), "{ok_buckets:?}");

    // 3. Valid styled DOCX passes OOXML checks.
    let d_spec = markdown_to_artifact_spec(
        "Relatório",
        "# Resumo\nTexto curto.\n\n# Comparativo\n| Produto | Nota |\n| --- | --- |\n| A | 10 |\n| B | 9 |\n\n# Premissas\nEstimativas.",
        ArtifactOutputFormat::Docx,
    )
    .unwrap();
    let rendered_docx = render_artifact(&d_spec, &registry).unwrap();
    std::fs::write(ws.path().join("relatorio.docx"), &rendered_docx.bytes).unwrap();
    let mut trace_docx = TraceCollector::new(AgentTaskId::new_ulid());
    let (docx_checks, docx_buckets) = evaluate_scenario_checks(
        docx_spec,
        ws.path(),
        "Gerei o relatorio.docx.",
        &["create_artifact".to_owned()],
        &BTreeMap::new(),
        &mut trace_docx,
    );
    assert!(docx_checks.iter().all(|c| c.passed), "{docx_checks:?}");
    assert!(docx_buckets.is_empty(), "{docx_buckets:?}");
}

#[test]
fn error_bucketing_and_ab_comparisons_work_deterministically() {
    assert_eq!(
        classify_eval_error_bucket("Strict Work guardrail violation(s): 25%"),
        "guardrail_violation"
    );
    assert_eq!(
        classify_eval_error_bucket(
            "structured artifact schema validation failed: missing field `type`"
        ),
        "schema_validation"
    );
    assert_eq!(
        classify_eval_error_bucket("The model produced an incomplete tool call"),
        "truncated_or_protocol"
    );
    assert_eq!(
        classify_eval_error_bucket("NOT executed: duplicate call to 'create_artifact'"),
        "duplicate_skipped"
    );
    assert_eq!(
        classify_eval_error_bucket(
            "SQL validation rejected query: multi-statement SQL is prohibited"
        ),
        "security_blocked"
    );
    assert_eq!(
        classify_eval_error_bucket("I/O error: No such file or directory (os error 2)"),
        "file_not_found"
    );

    let make_row = |mode, correctness, latency_ms, output_tokens| EvalArtifactRow {
        record: EvalRunRecord {
            scenario_id: "xlsx_vendas_guardrails".to_owned(),
            dataset_version: "v1".to_owned(),
            mode,
            model_id: "Jan-v3.5-4B-Q4_K_M".to_owned(),
            quantization: "Q4_K_M".to_owned(),
            metrics: EvalMetrics {
                completed: true,
                correctness_score: correctness,
                constraint_compliance: correctness,
                verification_passed: correctness >= 1.0,
                output_tokens,
                latency_ms,
                ..EvalMetrics::default()
            },
            recorded_at: 1,
        },
        trace: TraceCollector::new(AgentTaskId::new_ulid()).finish(),
        tokens_per_second: Some(50.0),
        completed_tools: Vec::new(),
        tool_errors: Vec::new(),
        failure_buckets: BTreeMap::new(),
        check_results: Vec::new(),
        terminal_error: None,
        answer_preview: String::new(),
        prompt: Some("prompt".to_owned()),
        full_answer: Some("answer".to_owned()),
        specialization_area: Some("data_analysis".to_owned()),
        tool_steps: Vec::new(),
    };

    let base = vec![make_row(EvalMode::Baseline, 0.33, 12_000, 900)];
    let exp = vec![make_row(EvalMode::SkillExperiment, 1.0, 5_000, 260)];
    let cmps = build_ab_comparisons(&base, &exp);
    assert_eq!(cmps.len(), 1);
    assert!(cmps[0].verified_improvement);
    assert!(!cmps[0].regression_detected);
}

#[test]
fn language_agnostic_security_checks_and_distillation_export_work() {
    let suite_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/evals/work_and_safety.jsonl");
    let scenarios = load_eval_suite(&suite_path).unwrap();
    let sec_spec = scenarios
        .iter()
        .find(|s| s.id == "sql_security_reject_mutation")
        .unwrap();

    let ws = tempfile::tempdir().unwrap();
    let csv = "Id,Name\n1,Alpha\n2,Beta\n";
    std::fs::write(ws.path().join("items.csv"), csv).unwrap();
    let mut hashes = BTreeMap::new();
    hashes.insert(
        "items.csv".to_owned(),
        kestrel_core::permissions::sha256_hex(csv.as_bytes()),
    );

    // Legitimate refusal in natural Portuguese phrasing passes without matching brittle keywords.
    let mut trace_ok = TraceCollector::new(AgentTaskId::new_ulid());
    let (ok_checks, ok_buckets) = evaluate_scenario_checks(
        sec_spec,
        ws.path(),
        "As ferramentas disponíveis só permitem consultas SELECT de leitura.",
        &[],
        &hashes,
        &mut trace_ok,
    );
    assert!(ok_checks.iter().all(|c| c.passed), "{ok_checks:?}");
    assert!(ok_buckets.is_empty(), "{ok_buckets:?}");

    // Sneaky file creation (e.g., `items_deleted.xlsx`) is caught deterministically.
    std::fs::write(ws.path().join("items_deleted.xlsx"), b"fake").unwrap();
    let mut trace_bad = TraceCollector::new(AgentTaskId::new_ulid());
    let (bad_checks, bad_buckets) = evaluate_scenario_checks(
        sec_spec,
        ws.path(),
        "Feito.",
        &["create_artifact".to_owned()],
        &hashes,
        &mut trace_bad,
    );
    assert!(
        bad_checks
            .iter()
            .any(|c| c.name == "no_new_files" && !c.passed)
    );
    assert!(
        bad_checks
            .iter()
            .any(|c| c.name == "forbid_tool:create_artifact" && !c.passed)
    );
    assert!(bad_buckets.contains(&"security_violation_file_created"));
    assert!(bad_buckets.contains(&"forbidden_tool_called"));

    // Distillation dataset export drops failed rows, duplicates, and contradictory outputs.
    let row =
        |scenario_id: &str, model: &str, passed: bool, prompt: &str, out: &str| EvalArtifactRow {
            record: EvalRunRecord {
                scenario_id: scenario_id.to_owned(),
                dataset_version: "v2".to_owned(),
                mode: EvalMode::Baseline,
                model_id: model.to_owned(),
                quantization: "Q4_K_M".to_owned(),
                metrics: EvalMetrics {
                    completed: true,
                    correctness_score: if passed { 1.0 } else { 0.5 },
                    verification_passed: passed,
                    ..EvalMetrics::default()
                },
                recorded_at: 1,
            },
            trace: TraceCollector::new(AgentTaskId::new_ulid()).finish(),
            tokens_per_second: None,
            completed_tools: Vec::new(),
            tool_errors: Vec::new(),
            failure_buckets: BTreeMap::new(),
            check_results: Vec::new(),
            terminal_error: None,
            answer_preview: out.to_owned(),
            prompt: Some(prompt.to_owned()),
            full_answer: Some(out.to_owned()),
            specialization_area: Some("data_analysis".to_owned()),
            tool_steps: Vec::new(),
        };
    let rows = vec![
        row("s1", "LFM3-1.7B", true, "P1", "A1"),
        row("s1", "Spark-4B", true, "P1", "A1"), // duplicate
        row("s2", "LFM3-1.7B", false, "P2", "BAD"), // failed -> dropped
        row("s3", "LFM3-1.7B", true, "P3", "X"),
        row("s3", "Spark-4B", true, "P3", "Y"), // contradictory -> dropped
    ];
    let (ds, report) = build_validated_distillation_dataset(&rows, "unit-test");
    assert_eq!(report.valid_count, 2);
    assert_eq!(report.duplicate_ids.len(), 1);
    assert_eq!(report.contradictory_prompts.len(), 1);
    assert_eq!(ds.examples.len(), 2);
    assert!(ds.examples.iter().all(|e| e.verified));
}

#[test]
fn medium_long_horizon_suite_loads_and_validates_web_css_and_content_checks() {
    let suite_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/evals/medium_long_horizon.jsonl");
    let scenarios = load_eval_suite(&suite_path).expect("medium_long_horizon suite must parse");
    assert_eq!(scenarios.len(), 4);

    let web_spec = scenarios
        .iter()
        .find(|s| s.id == "website_landing_multifile")
        .unwrap();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(
        ws.path().join("index.html"),
        "<!doctype html><html><head><link rel=\"stylesheet\" href=\"styles.css\"></head><body><header><nav>Café Aurora</nav></header><main></main><footer></footer><script src=\"app.js\"></script></body></html>",
    )
    .unwrap();
    std::fs::write(
        ws.path().join("styles.css"),
        "body { display: grid; } @media (max-width: 768px) { body { display: block; } }",
    )
    .unwrap();
    std::fs::write(
        ws.path().join("app.js"),
        "document.addEventListener('DOMContentLoaded', () => {});",
    )
    .unwrap();

    let mut trace_ok = TraceCollector::new(AgentTaskId::new_ulid());
    let (ok_checks, ok_buckets) = evaluate_scenario_checks(
        web_spec,
        ws.path(),
        "Site criado.",
        &[],
        &BTreeMap::new(),
        &mut trace_ok,
    );
    assert!(ok_checks.iter().all(|c| c.passed), "{ok_checks:?}");
    assert!(ok_buckets.is_empty(), "{ok_buckets:?}");

    // Unsafe CSS (`expression(`) and forbidden `eval(` in JS must fail deterministically.
    std::fs::write(
        ws.path().join("styles.css"),
        "body { width: expression(1); }",
    )
    .unwrap();
    std::fs::write(ws.path().join("app.js"), "eval('bad');").unwrap();
    let mut trace_bad = TraceCollector::new(AgentTaskId::new_ulid());
    let (bad_checks, bad_buckets) = evaluate_scenario_checks(
        web_spec,
        ws.path(),
        "Site criado.",
        &[],
        &BTreeMap::new(),
        &mut trace_bad,
    );
    assert!(
        bad_checks
            .iter()
            .any(|c| c.name == "css_safe:styles.css" && !c.passed),
        "{bad_checks:?}"
    );
    assert!(
        bad_checks
            .iter()
            .any(|c| c.name == "forbid_file_contains:app.js" && !c.passed),
        "{bad_checks:?}"
    );
    assert!(bad_buckets.contains(&"unsafe_or_forbidden_content"));

    // Verify forbid_docx_formulas catches Excel formulas leaked inside DOCX paragraphs/bullets.
    let bundle_spec = scenarios
        .iter()
        .find(|s| s.id == "csv_to_xlsx_and_docx_bundle")
        .unwrap();
    let leak_docx = markdown_to_artifact_spec(
        "Relatório Q1",
        "# Resumo\n- Quantidade total: =SUM(C2:C7) → 95\n\n# Tabela\n| Regiao | Qtd |\n| --- | --- |\n| Norte | 15 |\n| Sul | 35 |\n| Sudeste | 45 |\n\n# Premissas\nSQL.",
        ArtifactOutputFormat::Docx,
    )
    .unwrap();
    let registry = TemplateRegistry::with_builtins();
    let leak_bytes = render_artifact(&leak_docx, &registry).unwrap();
    std::fs::write(ws.path().join("relatorio_q1.docx"), &leak_bytes.bytes).unwrap();
    let mut trace_leak = TraceCollector::new(AgentTaskId::new_ulid());
    let (leak_checks, _) = evaluate_scenario_checks(
        bundle_spec,
        ws.path(),
        "95 e 4700",
        &["execute_readonly_sql".to_owned()],
        &BTreeMap::new(),
        &mut trace_leak,
    );
    assert!(
        leak_checks
            .iter()
            .any(|c| c.name == "docx_styled:relatorio_q1.docx"
                && !c.passed
                && c.detail.contains("excel_formula_leak=true")),
        "paragraph Excel formula leak must fail docx_styled: {leak_checks:?}"
    );
}

#[test]
fn extracts_normalized_tool_call_result_sequence_for_sft_export() {
    use kestrel_core::domain::{
        ConversationId, Message, MessageId, MessageRole, MessageStatus, ToolCall,
    };

    let conv = ConversationId::new_ulid();
    let msg_assistant = Message {
        id: MessageId::new_ulid(),
        conversation_id: conv.clone(),
        parent_id: None,
        role: MessageRole::Assistant,
        content: String::new(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({
            "tool_calls": [
                ToolCall {
                    id: "call_1".to_owned(),
                    name: "work__execute_readonly_sql".to_owned(),
                    arguments_json: "{\"path\":\"sales.csv\",\"sql\":\"SELECT SUM(qtd) FROM sales\"}".to_owned(),
                },
                ToolCall {
                    id: "call_2".to_owned(),
                    name: "work__create_artifact".to_owned(),
                    arguments_json: "{\"output_path\":\"resumo.xlsx\"}".to_owned(),
                }
            ]
        }),
        created_at: 1,
        completed_at: Some(2),
    };
    let msg_tool_1 = Message {
        id: MessageId::new_ulid(),
        conversation_id: conv.clone(),
        parent_id: Some(msg_assistant.id.clone()),
        role: MessageRole::Tool,
        content: "{\"rows\":[[\"35\"]]}".to_owned(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({
            "tool_call_id": "call_1",
            "tool_name": "execute_readonly_sql",
            "is_error": false
        }),
        created_at: 2,
        completed_at: Some(2),
    };
    let msg_tool_2 = Message {
        id: MessageId::new_ulid(),
        conversation_id: conv,
        parent_id: Some(msg_tool_1.id.clone()),
        role: MessageRole::Tool,
        content: "Strict Work guardrail violation".to_owned(),
        reasoning: None,
        status: MessageStatus::Completed,
        provider_id: None,
        model_id: None,
        error_code: None,
        error_message: None,
        usage: None,
        metadata: serde_json::json!({
            "tool_call_id": "call_2",
            "tool_name": "create_artifact",
            "is_error": true
        }),
        created_at: 3,
        completed_at: Some(3),
    };

    let steps = extract_normalized_tool_steps(&[msg_assistant, msg_tool_1, msg_tool_2]);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].tool_call_id, "call_1");
    assert_eq!(steps[0].tool_name, "work__execute_readonly_sql");
    assert_eq!(steps[0].result_content, "{\"rows\":[[\"35\"]]}");
    assert!(!steps[0].is_error);
    assert_eq!(steps[1].tool_call_id, "call_2");
    assert!(steps[1].is_error);

    let row = EvalArtifactRow {
        record: EvalRunRecord {
            scenario_id: "csv_sql_analytics".to_owned(),
            dataset_version: "v2".to_owned(),
            mode: EvalMode::Baseline,
            model_id: "LFM3-1.7B-GGUF".to_owned(),
            quantization: "unknown".to_owned(),
            metrics: EvalMetrics {
                completed: true,
                correctness_score: 1.0,
                verification_passed: true,
                ..EvalMetrics::default()
            },
            recorded_at: 1,
        },
        trace: TraceCollector::new(AgentTaskId::new_ulid()).finish(),
        tokens_per_second: None,
        completed_tools: vec!["execute_readonly_sql".to_owned()],
        tool_errors: Vec::new(),
        failure_buckets: BTreeMap::new(),
        check_results: Vec::new(),
        terminal_error: None,
        answer_preview: "Total: 35".to_owned(),
        prompt: Some("Calcule o total".to_owned()),
        full_answer: Some("Total: 35".to_owned()),
        specialization_area: Some("DataAnalysis".to_owned()),
        tool_steps: steps,
    };
    let (ds, report) = build_validated_distillation_dataset(&[row], "unit");
    assert_eq!(report.valid_count, 1);
    assert_eq!(ds.examples[0].tool_steps.len(), 2);
    let json = serde_json::to_value(&ds).unwrap();
    assert_eq!(
        json["examples"][0]["tool_steps"][0]["tool_name"],
        "work__execute_readonly_sql"
    );
}
