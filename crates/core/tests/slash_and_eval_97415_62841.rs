use kestrel_core::activity::{AgentEvent, AgentEventPayload, AgentKind, AgentTaskId};
use kestrel_core::context::ContextAssemblyReport;
use kestrel_core::domain::ConversationId;
use kestrel_core::evaluation::{OutcomeValidator, TraceCollector};
use kestrel_core::harness::HarnessId;
use kestrel_core::learn::{
    AudioOverviewResult, SourceRef, SourceScope, synthesize_cpu_tts_audio_overview,
};
use kestrel_core::plan_mode::{PlanCompletionSummary, PlanId};
use kestrel_core::slash_commands::{
    SLASH_COMMAND_SPECS, SlashCommand, parse_slash_command, slash_command_suggestions,
};
use std::path::PathBuf;

#[test]
fn slash_commands_parse_all_nine_and_ignore_plain_paths_or_unknown() {
    assert_eq!(SLASH_COMMAND_SPECS.len(), 11);
    for (raw, expected_cmd, expected_args) in [
        ("/plan build auth", SlashCommand::Plan, "build auth"),
        ("/status", SlashCommand::Status, ""),
        ("/compact", SlashCommand::Compact, ""),
        ("/diff", SlashCommand::Diff, ""),
        ("/code fix test", SlashCommand::Code, "fix test"),
        ("/doc summarize pdf", SlashCommand::Doc, "summarize pdf"),
        ("/sql top 5 rows", SlashCommand::Sql, "top 5 rows"),
        ("/study", SlashCommand::Study, ""),
        ("/research Rust async", SlashCommand::Research, "Rust async"),
        ("/trace", SlashCommand::Trace, ""),
        ("/remember use rustls", SlashCommand::Remember, "use rustls"),
    ] {
        let parsed = parse_slash_command(raw).expect("command must parse");
        assert_eq!(parsed.command, expected_cmd);
        assert_eq!(parsed.args, expected_args);
    }
    assert_eq!(
        parse_slash_command("/doc x")
            .unwrap()
            .command
            .spec()
            .target_harness,
        Some(HarnessId::Work)
    );
    assert_eq!(parse_slash_command("/unknown foo"), None);
    assert_eq!(parse_slash_command("/home/user/file.txt"), None);
    assert_eq!(parse_slash_command("hello world"), None);

    let sugg = slash_command_suggestions("/s");
    let triggers: Vec<_> = sugg.iter().map(|s| s.trigger).collect();
    assert_eq!(triggers, vec!["/status", "/sql", "/study"]);
    assert!(slash_command_suggestions("/code hello").is_empty());
}

#[test]
fn trace_collector_and_outcome_validator_enforce_deterministic_pass_fail() {
    let tid = AgentTaskId::new("task-eval-1");
    let cid = Some(ConversationId::new("conv-eval-1"));
    let mut collector = TraceCollector::new(tid.clone());
    collector.observe_event(&AgentEvent::new(
        tid.clone(),
        cid.clone(),
        1,
        AgentEventPayload::AgentStarted {
            agent_kind: AgentKind::Coding,
            title: "Run check".to_owned(),
            message_id: None,
            goal_summary: None,
        },
    ));
    collector.observe_event(&AgentEvent::new(
        tid.clone(),
        cid.clone(),
        2,
        AgentEventPayload::ToolCompleted {
            tool_call_id: "tc-1".to_owned(),
            tool_name: "coding__read_file".to_owned(),
            result_summary: "ok".to_owned(),
            duration_ms: Some(12),
            partial_result: None,
        },
    ));
    collector.observe_event(&AgentEvent::new(
        tid.clone(),
        cid,
        3,
        AgentEventPayload::AgentCompleted {
            summary: "Done".to_owned(),
            duration_ms: Some(40),
        },
    ));
    let report = ContextAssemblyReport {
        estimated_prompt_tokens: 900,
        budget_tokens: 2048,
        ..ContextAssemblyReport::default()
    };
    collector.observe_context_report(&report);

    let ok_summary = PlanCompletionSummary {
        completed_steps: vec!["s1".to_owned()],
        incomplete_steps: Vec::new(),
        files_created: Vec::new(),
        files_modified: Vec::new(),
        files_deleted: Vec::new(),
        commands_executed: Vec::new(),
        verification_passed: true,
        verification_notes: Vec::new(),
        errors_and_warnings: Vec::new(),
        deviations: Vec::new(),
        suggested_next_actions: Vec::new(),
    };
    let trace = collector.finish();
    let pass = OutcomeValidator::validate(&trace, Some(&ok_summary), true);
    assert!(pass.passed, "expected pass: {pass:?}");
    assert!(pass.budget_compliant);
    assert_eq!(pass.evidence_count, 1);

    let mut bad_trace = trace;
    bad_trace.estimated_prompt_tokens = Some(3000);
    let mut bad_summary = ok_summary;
    bad_summary.incomplete_steps.push("s2".to_owned());
    bad_summary.verification_passed = false;
    let fail = OutcomeValidator::validate(&bad_trace, Some(&bad_summary), true);
    assert!(!fail.passed);
    assert!(!fail.budget_compliant);
    assert!(fail.reasons.len() >= 3);
}

#[test]
fn synthesize_cpu_tts_falls_back_honestly_without_fake_wav_path() {
    let scope = SourceScope::new(
        PlanId::new("learn-tts-test"),
        true,
        vec![SourceRef {
            id: "src-01".to_owned(),
            path: PathBuf::from("notes.md"),
            content_hash: "abc".to_owned(),
            label: "notes.md".to_owned(),
        }],
    );
    let tmp_dir =
        std::env::temp_dir().join(format!("kestrel-learn-tts-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let res = synthesize_cpu_tts_audio_overview("Rust Ownership", &scope, &tmp_dir);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    match res {
        AudioOverviewResult::MarkdownFallback {
            reason,
            script_markdown,
        } => {
            assert!(!reason.is_empty());
            assert!(script_markdown.contains("Rust Ownership"));
        }
        AudioOverviewResult::AudioFile { output_path, .. } => {
            assert!(
                output_path.is_file(),
                "AudioFile must only be emitted when a real WAV exists on disk"
            );
        }
    }
}
