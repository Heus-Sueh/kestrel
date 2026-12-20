use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kestrel_core::context::TokenizerProfile;
use kestrel_core::domain::{
    ConversationId, McpServerId, ProjectId, SkillId, SkillRecord, SkillScope, ToolCall,
    ToolDefinition, ToolExecutionContext,
};
use kestrel_core::events::{AgentEventBroadcastBus, LifecycleHookEvent};
use kestrel_core::harness::{
    HarnessId, HarnessProfile, filter_tools_for_harness, select_harness_deterministic,
};
use kestrel_core::plan_mode::{ExecutionPlan, PlanItemStatus, PlanLifecycleState, PlanManager};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::PlanRepository;
use kestrel_core::protocol::{
    ModelCompatibilityProfileRegistry, ToolWireFormat, normalize_assistant_output,
};
use kestrel_core::small_model::{
    SkillMetadataManifest, SkillSelectionPolicy, TaskClassification, TaskComplexity, TaskType,
    parse_skill_manifest_yaml, select_and_resolve_skills,
};
use kestrel_core::state_store::{
    EvidenceRef, ExecutionStateEngine, ExecutionStateToolProvider, ReplanTrigger,
    SessionEvidenceLedger, StateStoreError,
};
use kestrel_core::tools::ToolRegistry;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct InMemoryPlanRepo {
    plans: Mutex<HashMap<String, ExecutionPlan>>,
}

impl PlanRepository for InMemoryPlanRepo {
    fn upsert_plan(
        &self,
        plan: ExecutionPlan,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        self.plans
            .lock()
            .unwrap()
            .insert(plan.id.as_str().to_owned(), plan);
        Box::pin(async { Ok(()) })
    }

    fn get_plan<'a>(
        &'a self,
        plan_id: &'a kestrel_core::plan_mode::PlanId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, kestrel_core::error::StorageError>> {
        let found = self.plans.lock().unwrap().get(plan_id.as_str()).cloned();
        Box::pin(async move { Ok(found) })
    }

    fn get_active_plan_for_session<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, kestrel_core::error::StorageError>> {
        let found = self
            .plans
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.session_id.as_ref() == Some(session_id))
            .max_by_key(|p| p.revision)
            .cloned();
        Box::pin(async move { Ok(found) })
    }

    fn list_plan_revisions<'a>(
        &'a self,
        plan_id: &'a kestrel_core::plan_mode::PlanId,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPlan>, kestrel_core::error::StorageError>> {
        let found = self
            .plans
            .lock()
            .unwrap()
            .get(plan_id.as_str())
            .cloned()
            .into_iter()
            .collect();
        Box::pin(async move { Ok(found) })
    }
}

#[tokio::test]
async fn phase1_fifteen_step_dag_resumes_validates_evidence_and_enforces_dfs_cycles() {
    let dir_path =
        std::env::temp_dir().join(format!("kestrel-96410-dag-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir_path);
    std::fs::create_dir_all(&dir_path).unwrap();
    let artifact_path = dir_path.join("report.md");
    std::fs::write(&artifact_path, "# Verified report contents\n").unwrap();

    let repo = Arc::new(InMemoryPlanRepo::default());
    let ledger = Arc::new(SessionEvidenceLedger::new());
    ledger.record_command_result("cmd-tests", 0);
    ledger.record_command_result("cmd-fail", 1);
    ledger.record_tool_output("tc-ok", true);
    ledger.record_tool_output("tc-err", false);

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ExecutionStateToolProvider::new(
        repo.clone(),
        ledger.clone(),
    )));

    let conv_id = ConversationId::new("conv-15-steps");
    let ctx = ToolExecutionContext {
        project_id: Some(ProjectId::new("proj-1")),
        project_root: Some(dir_path.clone()),
        conversation_id: Some(conv_id.clone()),
    };

    // Exactly 5 atomic mutation tools — NO `task.get_state`.
    let listed = registry.list_native_tools(&ctx);
    let names: HashSet<String> = listed.iter().map(|t| t.qualified_name.clone()).collect();
    assert_eq!(names.len(), 5);
    for expected in [
        "task__add",
        "task__complete",
        "task__fail_or_block",
        "task__modify",
        "task__remove",
    ] {
        assert!(names.contains(expected), "missing {expected}");
    }
    assert!(!names.contains("task__get_state"));

    // Build a 15-step chained DAG using `task__add`.
    let mut prev_id: Option<String> = None;
    let mut all_ids = Vec::new();
    for i in 1..=15 {
        let deps = prev_id.clone().into_iter().collect::<Vec<_>>();
        let res = registry
            .call_native(
                &ctx,
                format!("add-{i}"),
                "task__add",
                json!({ "title": format!("Step {i}"), "dependencies": deps }),
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!res.result.is_error, "{}", res.result.content);
        let id = format!("t{i}");
        all_ids.push(id.clone());
        prev_id = Some(id);
    }

    // Complete first 5 steps with verified evidence.
    for (i, id) in all_ids.iter().take(5).enumerate() {
        let ev = match i {
            0 => json!([{ "kind": "file_exists", "path": "report.md", "min_bytes": 10 }]),
            1 => json!([{ "kind": "command_success", "command_id": "cmd-tests", "exit_code": 0 }]),
            2 => json!([{ "kind": "tool_output", "tool_call_id": "tc-ok" }]),
            _ => serde_json::to_value(vec![EvidenceRef::Note {
                text: "Verified step outcome".into(),
            }])
            .unwrap(),
        };
        let res = registry
            .call_native(
                &ctx,
                format!("done-{i}"),
                "task__complete",
                json!({ "task_id": id, "evidence": ev }),
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(
            !res.result.is_error,
            "step {id} failed: {}",
            res.result.content
        );
    }

    // Simulate restart / compaction reload from SQLite repo.
    let mut reloaded = repo
        .get_active_plan_for_session(&conv_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ExecutionStateEngine::progress_counts(&reloaded), (5, 15));
    assert!(ExecutionStateEngine::is_ready(&reloaded, "t6"));
    assert!(!ExecutionStateEngine::is_ready(&reloaded, "t7"));

    // Reject missing FileExists evidence.
    let err_missing_file = ExecutionStateEngine::complete_task(
        &mut reloaded,
        "t6",
        vec![EvidenceRef::FileExists {
            path: "does_not_exist.txt".into(),
            min_bytes: 1,
        }],
        Some(dir_path.as_path()),
        Some(ledger.as_ref()),
    );
    assert!(matches!(
        err_missing_file,
        Err(StateStoreError::EvidenceVerificationFailed(_))
    ));

    // Reject non-zero or forged CommandSuccess evidence.
    let err_bad_cmd = ExecutionStateEngine::complete_task(
        &mut reloaded,
        "t6",
        vec![EvidenceRef::CommandSuccess {
            command_id: "cmd-fail".into(),
            exit_code: 0,
        }],
        Some(dir_path.as_path()),
        Some(ledger.as_ref()),
    );
    assert!(matches!(
        err_bad_cmd,
        Err(StateStoreError::EvidenceVerificationFailed(_))
    ));

    // Reject cycle creation via DFS validation (`t6` cannot depend on `t15`).
    assert!(matches!(
        ExecutionStateEngine::modify_task(
            &mut reloaded,
            "t6",
            None,
            Some(vec!["t15".into()]),
            false
        ),
        Err(StateStoreError::CycleDetected(_))
    ));
    // Reject removing a task with dependents.
    assert!(matches!(
        ExecutionStateEngine::remove_task(&mut reloaded, "t6"),
        Err(StateStoreError::DependencyInUse { .. })
    ));

    // Localized replan preserves completed nodes (t1..t5) and invalidates approval on scope change.
    reloaded.approved_revision = Some(reloaded.revision);
    let outcome = ExecutionStateEngine::apply_localized_replan(
        &mut reloaded,
        &ReplanTrigger::UserScopeChange {
            summary: "Focus only on final export".into(),
        },
        vec![("Export verified bundle".into(), vec!["t5".into()])],
    )
    .unwrap();
    assert_eq!(outcome.preserved_completed_count, 5);
    assert_eq!(outcome.added_count, 1);
    assert!(reloaded.approved_revision.is_none());

    // Compact prompt summary stays tiny and omits task.get_state.
    let summary = ExecutionStateEngine::render_plan_prompt_summary(
        &reloaded,
        240,
        TokenizerProfile::ConservativeFallback,
    );
    assert!(summary.contains("5/6 completed"));
    assert!(summary.contains("Export verified bundle"));
    let _ = std::fs::remove_dir_all(&dir_path);
}

#[test]
fn phase2_protocol_normalization_toml_profiles_and_deterministic_harnesses() {
    let registry = ModelCompatibilityProfileRegistry::with_builtin_profiles();
    assert_eq!(registry.list().len(), 5);

    let qwen = registry.resolve("Qwen2.5-Coder-7B-Instruct-GGUF");
    assert_eq!(qwen.family, "qwen");
    assert_eq!(qwen.tool_format, ToolWireFormat::OpenAiNative);
    assert!(qwen.recommended_max_tools <= 8);

    let gemma = registry.resolve("Gemma-4-E4B-it-GGUF");
    assert_eq!(gemma.family, "gemma");
    assert_eq!(gemma.tool_format, ToolWireFormat::XmlTags);
    assert!(gemma.recommended_max_tools <= 6);

    let smollm = registry.resolve("SmolLM2-1.7B-Instruct");
    assert_eq!(smollm.family, "smollm");
    assert_eq!(smollm.tool_format, ToolWireFormat::PromptJson);

    // Strip leaked control markers + parse XML tool call.
    let xml_raw = "Let me check.<end_of_turn>\n<tool_call>{\"name\":\"coding__read_file\",\"arguments\":{\"path\":\"Cargo.toml\"}}</tool_call>";
    let norm_xml = normalize_assistant_output(xml_raw, Vec::new(), &gemma);
    assert!(!norm_xml.content.contains("<end_of_turn>"));
    assert_eq!(norm_xml.stripped_markers, vec!["<end_of_turn>"]);
    assert_eq!(norm_xml.extracted_from, Some(ToolWireFormat::XmlTags));
    assert_eq!(norm_xml.tool_calls.len(), 1);
    assert_eq!(norm_xml.tool_calls[0].name, "coding__read_file");

    // Parse PromptJson fenced block.
    let json_raw = "```json\n{\"name\":\"work__inspect_spreadsheet\",\"arguments\":{\"path\":\"budget.xlsx\"}}\n```";
    let norm_json = normalize_assistant_output(json_raw, Vec::new(), &smollm);
    assert_eq!(norm_json.extracted_from, Some(ToolWireFormat::PromptJson));
    assert_eq!(norm_json.tool_calls[0].name, "work__inspect_spreadsheet");

    // Deterministic OpenAI native pass-through preserves call IDs untouched.
    let native_call = ToolCall {
        id: "call_abc".into(),
        name: "coding__list_dir".into(),
        arguments_json: "{}".into(),
    };
    let norm_native = normalize_assistant_output("Checking.<|im_end|>", vec![native_call], &qwen);
    assert_eq!(norm_native.tool_calls[0].id, "call_abc");
    assert!(!norm_native.content.contains("<|im_end|>"));

    // Deterministic harness routing (zero LLM calls).
    assert_eq!(
        select_harness_deterministic(None, "summarize this", true, &["xlsx".into()], false),
        HarnessId::Work
    );
    assert_eq!(
        select_harness_deterministic(None, "analyze quarterly.pdf", true, &[], false),
        HarnessId::Work
    );
    assert_eq!(
        select_harness_deterministic(None, "fix failing rust test", true, &[], false),
        HarnessId::Code
    );
    assert_eq!(
        select_harness_deterministic(None, "pesquise novidades sobre Rust", false, &[], true),
        HarnessId::Research
    );
    assert_eq!(
        select_harness_deterministic(None, "oi tudo bem", false, &[], false),
        HarnessId::Chat
    );
    // Explicit UI toggle overrides heuristics.
    assert_eq!(
        select_harness_deterministic(
            Some(HarnessId::Code),
            "open budget.xlsx",
            true,
            &["xlsx".into()],
            false
        ),
        HarnessId::Code
    );

    // Harness tool cap strictly <= 8 even when ToolRegistry has 20+ tools.
    let mut big_catalog = Vec::new();
    for name in [
        "coding__read_file",
        "coding__list_dir",
        "coding__search_code",
        "coding__propose_edit",
        "coding__run_command",
        "coding__git_status",
        "coding__git_diff",
        "coding__git_log",
        "coding__git_commit",
        "coding__ast_outline",
        "work__inspect_document",
        "work__extract_document_content",
        "work__search_document",
        "work__inspect_spreadsheet",
        "work__analyze_dataset",
        "work__execute_readonly_sql",
        "work__create_artifact",
        "work__create_chart",
        "work__create_diagram",
        "work__validate_artifact",
        "task__add",
        "task__complete",
        "task__fail_or_block",
        "task__modify",
        "task__remove",
    ] {
        big_catalog.push(ToolDefinition {
            server_id: McpServerId::new("test"),
            server_name: "Test".into(),
            name: name.to_owned(),
            qualified_name: name.to_owned(),
            description: "desc".into(),
            input_schema: json!({ "type": "object" }),
        });
    }

    for hid in [
        HarnessId::Code,
        HarnessId::Work,
        HarnessId::Research,
        HarnessId::Chat,
    ] {
        let profile = HarnessProfile::for_id(hid);
        let filtered = filter_tools_for_harness(&big_catalog, &profile, 8, true);
        assert!(
            filtered.len() <= 8,
            "harness {hid:?} exceeded 8 tool cap: {}",
            filtered.len()
        );
    }
}

#[test]
fn phase3_unified_skill_registry_filters_broadcast_bus_and_overhead_under_15ms() {
    // 1. Unified SkillRegistry supports optional `harness_ids` and `document_format` filters.
    let xlsx_skill = SkillRecord {
        id: SkillId::new("s-xlsx"),
        slug: "xlsx-analysis".into(),
        name: "XLSX Analysis".into(),
        description: "Inspect and analyze Excel spreadsheets".into(),
        tags: vec!["xlsx".into(), "spreadsheet".into()],
        body: "Always inspect workbook sheets before querying.".into(),
        scope: SkillScope::Global,
        enabled: true,
        source_dir: "builtin://xlsx".into(),
        references: Vec::new(),
        updated_at: 0,
    };
    let rust_skill = SkillRecord {
        id: SkillId::new("s-rust"),
        slug: "rust-refactor".into(),
        name: "Rust Refactor".into(),
        description: "Safe Rust refactoring".into(),
        tags: vec!["rust".into(), "coding".into()],
        body: "Run cargo test after edits.".into(),
        scope: SkillScope::Global,
        enabled: true,
        source_dir: "builtin://rust".into(),
        references: Vec::new(),
        updated_at: 0,
    };
    let mut manifests: HashMap<String, SkillMetadataManifest> = HashMap::new();
    manifests.insert(
        "xlsx-analysis".into(),
        parse_skill_manifest_yaml(
            "id: xlsx-analysis\nversion: 1.0.0\ncategory: work\ntask_types: [data_analysis]\nformats: [xlsx, csv]\nharness_ids: [work]\n",
            "xlsx-analysis",
        )
        .unwrap(),
    );
    manifests.insert(
        "rust-refactor".into(),
        parse_skill_manifest_yaml(
            "id: rust-refactor\nversion: 1.0.0\ncategory: coding\ntask_types: [coding]\nharness_ids: [code]\n",
            "rust-refactor",
        )
        .unwrap(),
    );
    let cls = TaskClassification {
        task_type: TaskType::DataAnalysis,
        complexity: TaskComplexity::Medium,
        required_capabilities: Vec::new(),
        expected_steps: 3,
        required_tool_categories: Vec::new(),
        explicit_user_constraints: Vec::new(),
        has_project_context: true,
        requires_external_verification: true,
    };
    let work_policy = SkillSelectionPolicy {
        harness_id: Some("work".into()),
        document_formats: vec!["xlsx".into()],
        ..SkillSelectionPolicy::default()
    };
    let selected = select_and_resolve_skills(
        &[xlsx_skill, rust_skill],
        &manifests,
        None,
        "analyze spreadsheet sales.xlsx",
        &cls,
        "qwen2.5-7b",
        &HashSet::new(),
        &HashMap::new(),
        &work_policy,
        TokenizerProfile::ConservativeFallback,
    );
    let slugs: Vec<&str> = selected
        .selected
        .iter()
        .map(|s| s.skill.slug.as_str())
        .collect();
    assert_eq!(slugs, vec!["xlsx-analysis"]);

    // 2. Typed lifecycle hooks broadcast over in-memory tokio::sync::broadcast.
    let bus = AgentEventBroadcastBus::new(32);
    let mut rx = bus.subscribe();
    let cid = ConversationId::new("conv-bus");
    bus.publish(LifecycleHookEvent::AfterToolExecution {
        conversation_id: cid.clone(),
        tool_call_id: "tc-1".into(),
        tool_name: "coding__read_file".into(),
        succeeded: true,
        elapsed_ms: 4,
    });
    assert!(matches!(
        rx.try_recv().unwrap(),
        LifecycleHookEvent::AfterToolExecution {
            succeeded: true,
            ..
        }
    ));

    // 3. Measure deterministic orchestration overhead (target: <= 15 ms).
    let mut plan = PlanManager::create_plan(
        None,
        Some(cid),
        None,
        "Bench Plan".into(),
        "Measure runtime overhead".into(),
        "Fast orchestration".into(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    plan.state = PlanLifecycleState::Executing;
    for i in 1..=10 {
        ExecutionStateEngine::add_task(&mut plan, format!("Task {i}"), Vec::new()).unwrap();
    }
    plan.steps[0].status = PlanItemStatus::Completed;

    let profile_reg = ModelCompatibilityProfileRegistry::with_builtin_profiles();
    let start = Instant::now();
    let compat = profile_reg.resolve("qwen2.5-7b");
    let _norm = normalize_assistant_output("ok", Vec::new(), &compat);
    let _hid = select_harness_deterministic(None, "update module src/lib.rs", true, &[], false);
    let _sum = ExecutionStateEngine::render_plan_prompt_summary(
        &plan,
        320,
        TokenizerProfile::ConservativeFallback,
    );
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert!(
        elapsed_ms <= 15.0,
        "orchestration overhead exceeded 15ms budget: {elapsed_ms:.3}ms"
    );
}
