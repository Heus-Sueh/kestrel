//! Comprehensive verification & deterministic evaluation suite for Kestrel's
//! Tool Call Reliability & Structural Recovery system.

use serde_json::json;

use kestrel_core::context::TokenizerProfile;
use kestrel_core::domain::{McpServerId, ModelId, ToolCall, ToolDefinition, ToolSafetyClass};
use kestrel_core::goal_integrity::{
    GoalContract, GoalScope, InstructionAuthority, PolicyDecision, PolicyGate, ToolGateRequest,
};
use kestrel_core::plan_mode::{PlanItemStatus, PlanOperationClass, PlanStepItem};
use kestrel_core::small_model::{
    AdaptivePromptInput, ExecutionPhase, ModelExecutionProfile, ModelProfileRegistry,
    PromptConciseness, TaskClassification, TaskComplexity, TaskType, compose_adaptive_prompt,
};
use kestrel_core::tool_reliability::{
    BackendToolCapabilities, CompactToolSchemaOptimizer, IntentDetectionContext,
    IntentLanguagePack, IntentPatternRegistry, IntentPatternRule, IntentScoringConfig,
    RecoveryDeclinedReason, RecoveryPolicy, RecoveryStrategyKind, StreamingToolCallTracker,
    StructuralToolCallValidator, SuppressionReason, ToolCallRecoveryController,
    ToolCallingReliabilityProfile, ToolChoiceCapability, ToolChoiceMode, ToolDescriptionVerbosity,
    ToolFirstPromptStrategy, ToolIntentCategory, ToolIntentDetector, ToolIntentMismatchDetector,
    ToolReliabilityEvalCase, ToolReliabilityEvent, ToolReliabilityStrategy,
    ToolResponseClassification, compare_tool_reliability_strategies,
    constrained_argument_format_for_tool, select_backend_tool_choice,
};

fn sample_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            server_id: McpServerId::new("web"),
            server_name: "Web".into(),
            name: "search".into(),
            qualified_name: "web__search".into(),
            description: "Search the web for up-to-date facts and documentation.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Search query text." },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 10 }
                }
            }),
        },
        ToolDefinition {
            server_id: McpServerId::new("coding"),
            server_name: "Coding".into(),
            name: "read_file".into(),
            qualified_name: "coding__read_file".into(),
            description: "Read UTF-8 file content from the active workspace.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Relative path inside workspace." }
                }
            }),
        },
        ToolDefinition {
            server_id: McpServerId::new("coding"),
            server_name: "Coding".into(),
            name: "propose_edit".into(),
            qualified_name: "coding__propose_edit".into(),
            description: "Stage a file creation or modification inside the workspace.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                }
            }),
        },
        ToolDefinition {
            server_id: McpServerId::new("coding"),
            server_name: "Coding".into(),
            name: "run_command".into(),
            qualified_name: "coding__run_command".into(),
            description: "Execute a sandboxed terminal command such as tests or builds.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["program"],
                "properties": {
                    "program": { "type": "string" },
                    "args": { "type": "array", "items": { "type": "string" } }
                }
            }),
        },
        ToolDefinition {
            server_id: McpServerId::new("data"),
            server_name: "Database".into(),
            name: "query_sql".into(),
            qualified_name: "data__query_sql".into(),
            description: "Execute a validated SQL query against the local SQLite database.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["sql"],
                "properties": {
                    "sql": { "type": "string" }
                }
            }),
        },
    ]
}

fn sample_step(title: &str, desc: &str) -> PlanStepItem {
    PlanStepItem {
        id: "step-1".into(),
        order: 1,
        title: title.into(),
        short_description: desc.into(),
        detailed_description: String::new(),
        expected_actions: vec![title.into()],
        operation_class: PlanOperationClass::ReadOnly,
        depends_on: Vec::new(),
        expected_files: Vec::new(),
        risks: Vec::new(),
        completion_criteria: Vec::new(),
        status: PlanItemStatus::Running,
        actual_summary: None,
        non_idempotent: false,
        evidence: Vec::new(),
        blocked_reason: None,
    }
}

#[test]
fn detects_missing_structural_tool_calls_across_english_portuguese_and_mixed_languages() {
    let tools = sample_tools();
    let detector = ToolIntentDetector::default();
    let ctx = IntentDetectionContext {
        available_tools: &tools,
        pending_plan_step: None,
        goal_contract: None,
        prior_tool_names: &[],
        already_emitted_tool_calls: false,
    };

    let cases = [
        (
            "I'll search the web now for Astral uv docs.",
            ToolIntentCategory::WebSearchIntent,
            "en",
        ),
        (
            "Let me inspect the source files in `src/main.rs`.",
            ToolIntentCategory::FileReadIntent,
            "en",
        ),
        (
            "I'll execute the tests using `cargo test`.",
            ToolIntentCategory::TerminalExecutionIntent,
            "en",
        ),
        (
            "Now I will run the SQL query on the orders table.",
            ToolIntentCategory::SqlQueryIntent,
            "en",
        ),
        (
            "Vou pesquisar isso na internet agora.",
            ToolIntentCategory::WebSearchIntent,
            "pt",
        ),
        (
            "Agora vou consultar os arquivos `db_manager.py` e `main_app.py`.",
            ToolIntentCategory::FileReadIntent,
            "pt",
        ),
        (
            "Vou executar os testes com `pytest`...",
            ToolIntentCategory::TerminalExecutionIntent,
            "pt",
        ),
        (
            "Vou editar o arquivo `src/auth.rs` agora:",
            ToolIntentCategory::FileWriteIntent,
            "pt",
        ),
        (
            "Ok, agora vou search the web for Rust 2024 release notes.",
            ToolIntentCategory::WebSearchIntent,
            "any",
        ),
    ];

    for (utterance, expected_cat, expected_lang) in cases {
        let det = detector
            .detect(utterance, &ctx)
            .unwrap_or_else(|| panic!("expected intent detection for: {utterance}"));
        assert!(
            !det.suppressed,
            "should not suppress real announcement: {utterance} (reason={:?})",
            det.suppression_reason
        );
        assert_eq!(
            det.category, expected_cat,
            "wrong category for: {utterance}"
        );
        assert!(
            det.confidence >= 0.55,
            "confidence too low ({}) for: {utterance}",
            det.confidence
        );
        assert!(
            !det.candidate_tools.is_empty(),
            "expected candidate tools for: {utterance}"
        );
        if expected_lang != "any" {
            assert_eq!(
                det.detected_language, expected_lang,
                "language mismatch for: {utterance}"
            );
        }
    }
}

#[test]
fn false_positive_prevention_suppresses_non_actionable_utterances() {
    let tools = sample_tools();
    let detector = ToolIntentDetector::default();
    let ctx = IntentDetectionContext {
        available_tools: &tools,
        pending_plan_step: None,
        goal_contract: None,
        prior_tool_names: &[],
        already_emitted_tool_calls: false,
    };

    let false_positives = [
        // Hypothetical / conditional
        (
            "If we were to run the tests, we could verify this behavior.",
            SuppressionReason::HypotheticalOrConditional,
        ),
        (
            "Se você quiser, eu poderia pesquisar na internet sobre isso.",
            SuppressionReason::HypotheticalOrConditional,
        ),
        // Explanatory / documentation
        (
            "This tool lets you search the web and inspect documentation.",
            SuppressionReason::ExplanatoryOrDocumentation,
        ),
        (
            "Esta ferramenta serve para executar os testes do projeto.",
            SuppressionReason::ExplanatoryOrDocumentation,
        ),
        // Questions / asking user permission
        (
            "Would you like me to run the tests now?",
            SuppressionReason::AskingUserPermissionOrQuestion,
        ),
        (
            "Quer que eu pesquise isso na internet?",
            SuppressionReason::AskingUserPermissionOrQuestion,
        ),
        // Negations / declining
        (
            "I will not run the tests because no code was modified.",
            SuppressionReason::NegatedOrDeclined,
        ),
        (
            "Não vou editar o arquivo sem sua aprovação.",
            SuppressionReason::NegatedOrDeclined,
        ),
        // Already completed report
        (
            "I already inspected the file and found the bug.",
            SuppressionReason::AlreadyCompletedReport,
        ),
        (
            "Já executei os testes e todos passaram.",
            SuppressionReason::AlreadyCompletedReport,
        ),
    ];

    for (utterance, expected_reason) in false_positives {
        let det = detector.detect(utterance, &ctx);
        assert!(
            det.as_ref().is_none_or(|d| d.suppressed),
            "FALSE POSITIVE triggered for: {utterance} -> {det:?}"
        );
        if let Some(d) = det {
            assert_eq!(
                d.suppression_reason,
                Some(expected_reason),
                "unexpected suppression reason for: {utterance}"
            );
        }
    }

    // Quoted or fenced code-only content must also never trigger.
    let quoted = "> \"I'll search the web now.\"\n```text\nLet me execute the tests.\n```";
    let det_quoted = detector.detect(quoted, &ctx);
    assert!(det_quoted.as_ref().is_none_or(|d| d.suppressed));
}

#[test]
fn extensible_language_pack_supports_additional_languages_deterministically() {
    let tools = sample_tools();
    let mut registry = IntentPatternRegistry::with_builtin_packs();
    registry.register_language_pack(IntentLanguagePack {
        language: "es".into(),
        language_markers: vec!["voy a".into(), "archivos".into(), "buscar".into()],
        future_action_markers: vec!["voy a".into()],
        negation_markers: vec!["no voy a".into()],
        hypothetical_markers: vec!["podría".into()],
        explanatory_markers: vec!["esta herramienta".into()],
        question_offer_markers: vec!["quieres que".into()],
        past_completed_markers: vec!["ya busqué".into()],
        rules: vec![IntentPatternRule {
            id: "es_web_search".into(),
            language: "es".into(),
            category: ToolIntentCategory::WebSearchIntent,
            action_prefixes: vec!["voy a".into()],
            action_phrases: vec!["buscar en internet".into()],
            weight: 0.52,
        }],
    });
    assert!(registry.languages().contains(&"es"));
    let detector = ToolIntentDetector::new(registry, IntentScoringConfig::default());
    let det = detector
        .detect(
            "Voy a buscar en internet la documentación oficial.",
            &IntentDetectionContext {
                available_tools: &tools,
                ..Default::default()
            },
        )
        .expect("Spanish pack should detect intent");
    assert!(!det.suppressed);
    assert_eq!(det.category, ToolIntentCategory::WebSearchIntent);
    assert_eq!(det.detected_language, "es");
}

#[test]
fn structural_validator_streaming_tracker_and_duplicate_prevention() {
    let tools = sample_tools();
    let mut tracker = StreamingToolCallTracker::new();

    // 1. Mid-stream partial tool call must NOT be prematurely classified as final failure.
    tracker.push_delta(0, Some("call_1"), Some("web__search"), Some(r#"{"que"#));
    assert!(tracker.is_generating_tool_call());
    let mid_stream = StructuralToolCallValidator::validate_response(
        &tracker.snapshot_calls(),
        "",
        false,
        &tools,
        None,
        Some(&tracker),
    );
    assert_eq!(
        mid_stream.overall_classification,
        ToolResponseClassification::IncompleteGeneration
    );

    // 2. Stream interruption preserves valid partial call info.
    tracker.mark_interrupted();
    assert!(!tracker.is_generating_tool_call());
    assert_eq!(tracker.snapshot_calls().len(), 1);
    assert_eq!(tracker.snapshot_calls()[0].name, "web__search");

    // 3. Malformed JSON, missing required arguments, invalid types, and unknown tools.
    let bad_cases = [
        (
            ToolCall {
                id: "c_mal".into(),
                name: "web__search".into(),
                arguments_json: r#"{"query": "unterminated"#.into(),
            },
            ToolResponseClassification::ToolCallMalformed,
        ),
        (
            ToolCall {
                id: "c_missing_req".into(),
                name: "web__search".into(),
                arguments_json: r#"{}"#.into(),
            },
            ToolResponseClassification::ToolArgumentsInvalid,
        ),
        (
            ToolCall {
                id: "c_bad_type".into(),
                name: "web__search".into(),
                arguments_json: r#"{"query": "rust", "max_results": "five"}"#.into(),
            },
            ToolResponseClassification::ToolArgumentsInvalid,
        ),
        (
            ToolCall {
                id: "c_unknown".into(),
                name: "nonexistent__tool".into(),
                arguments_json: r#"{"a": 1}"#.into(),
            },
            ToolResponseClassification::ToolNotAvailable,
        ),
    ];
    for (call, expected_cls) in bad_cases {
        let rep = StructuralToolCallValidator::validate_response(
            &[call],
            "",
            true,
            &tools,
            None,
            Some(&tracker),
        );
        assert_eq!(rep.overall_classification, expected_cls);
        assert_eq!(rep.invalid_call_count, 1);
    }

    // 4. Valid call accepted -> duplicate detection blocks re-execution by ID OR canonical args.
    let valid_call = ToolCall {
        id: "call_ok_1".into(),
        name: "coding__propose_edit".into(),
        arguments_json: r#"{"path":"a.rs","content":"fn main() {}"}"#.into(),
    };
    let ok_rep = StructuralToolCallValidator::validate_response(
        std::slice::from_ref(&valid_call),
        "",
        true,
        &tools,
        None,
        Some(&tracker),
    );
    assert_eq!(
        ok_rep.overall_classification,
        ToolResponseClassification::ValidToolCall
    );
    assert_eq!(ok_rep.valid_call_count, 1);

    tracker.record_accepted_execution(
        "call_ok_1",
        "coding__propose_edit",
        &json!({"path": "a.rs", "content": "fn main() {}"}),
    );

    // Same arguments in different key order with a new call ID must still be flagged duplicate!
    let reordered_dup = ToolCall {
        id: "call_ok_2".into(),
        name: "coding__propose_edit".into(),
        arguments_json: r#"{"content":"fn main() {}","path":"a.rs"}"#.into(),
    };
    let dup_rep = StructuralToolCallValidator::validate_response(
        &[reordered_dup],
        "",
        true,
        &tools,
        None,
        Some(&tracker),
    );
    assert_eq!(dup_rep.duplicate_call_count, 1);
    assert_eq!(dup_rep.valid_call_count, 0);
}

#[test]
fn bounded_recovery_controller_enforces_limits_trusted_schemas_and_security_invariants() {
    let tools = sample_tools();
    let detector = ToolIntentDetector::default();
    let step = sample_step("Search Astral uv docs", "Search the web for uv docs");
    let goal = GoalContract::new(
        Some(kestrel_core::domain::ConversationId::new("conv-1")),
        None,
        "Research Astral uv and summarize",
        GoalScope {
            allow_network: true,
            allow_mutations: false,
            allow_shell_commands: false,
            ..GoalScope::default()
        },
        Vec::new(),
        Vec::new(),
        true,
    );

    let intent = detector
        .detect(
            "Vou pesquisar isso na internet agora.",
            &IntentDetectionContext {
                available_tools: &tools,
                pending_plan_step: Some(&step),
                goal_contract: Some(&goal),
                prior_tool_names: &[],
                already_emitted_tool_calls: false,
            },
        )
        .expect("intent detected");
    let validation = StructuralToolCallValidator::validate_response(
        &[],
        "Vou pesquisar isso na internet agora.",
        true,
        &tools,
        Some(&step),
        None,
    );
    let mismatch = ToolIntentMismatchDetector::detect(
        &validation,
        Some(&intent),
        &tools,
        Some(&step),
        Some(&goal),
        true,
    )
    .expect("mismatch detected");
    assert_eq!(mismatch.strategy, RecoveryStrategyKind::MissingToolCall);
    assert!(mismatch.recovery_eligible);

    let mut controller = ToolCallRecoveryController::new(RecoveryPolicy::default());
    // Attempt 1 with Lemonade backend -> uses named forced tool choice & trusted schema.
    let dir1 = controller
        .plan_recovery(
            &mismatch,
            &tools,
            BackendToolCapabilities::lemonade_default(),
            false,
        )
        .expect("attempt 1 permitted");
    assert_eq!(dir1.attempt, 1);
    assert_eq!(dir1.max_attempts, 2);
    assert!(dir1.recovery_prompt.contains("web__search"));
    assert!(dir1.recovery_prompt.contains("\"query\""));
    assert_eq!(
        dir1.tool_choice,
        Some(ToolChoiceMode::Named {
            tool_name: "web__search".into()
        })
    );

    // Attempt 2 succeeds (attempt number changes prompt so it is not rejected as identical).
    let dir2 = controller
        .plan_recovery(
            &mismatch,
            &tools,
            BackendToolCapabilities::conservative_default(),
            false,
        )
        .expect("attempt 2 permitted");
    assert_eq!(dir2.attempt, 2);
    // Conservative backend does NOT support forced tool choice -> safely falls back to None.
    assert_eq!(dir2.tool_choice, None);

    // Attempt 3 MUST be refused by bounded budget (default max 2).
    let err3 = controller
        .plan_recovery(
            &mismatch,
            &tools,
            BackendToolCapabilities::lemonade_default(),
            false,
        )
        .expect_err("attempt 3 must be refused");
    assert!(matches!(
        err3,
        RecoveryDeclinedReason::StepBudgetExhausted {
            attempts: 2,
            max_attempts: 2
        }
    ));

    // Cancelled execution MUST immediately decline recovery.
    let mut cancelled_ctrl = ToolCallRecoveryController::default();
    assert_eq!(
        cancelled_ctrl.plan_recovery(
            &mismatch,
            &tools,
            BackendToolCapabilities::lemonade_default(),
            true
        ),
        Err(RecoveryDeclinedReason::Cancelled)
    );

    // Unavailable tool MUST NOT trigger blind retry.
    let bad_tool_val = StructuralToolCallValidator::validate_response(
        &[ToolCall {
            id: "c_unavail".into(),
            name: "missing__tool".into(),
            arguments_json: "{}".into(),
        }],
        "",
        true,
        &tools,
        None,
        None,
    );
    let unavail_mismatch =
        ToolIntentMismatchDetector::detect(&bad_tool_val, None, &tools, None, Some(&goal), true)
            .expect("unavailable mismatch");
    assert_eq!(
        unavail_mismatch.strategy,
        RecoveryStrategyKind::UnavailableTool
    );
    assert!(!unavail_mismatch.recovery_eligible);
    let mut unavail_ctrl = ToolCallRecoveryController::default();
    assert_eq!(
        unavail_ctrl.plan_recovery(
            &unavail_mismatch,
            &tools,
            BackendToolCapabilities::lemonade_default(),
            false
        ),
        Err(RecoveryDeclinedReason::NotEligible {
            strategy: RecoveryStrategyKind::UnavailableTool
        })
    );

    // Security invariant: recovered mutating call MUST still be blocked by PolicyGate in Plan Mode!
    let edit_args = json!({ "path": "src/lib.rs", "content": "fn main() {}" });
    let mutating_decision = PolicyGate::evaluate(
        Some(&goal),
        &ToolGateRequest {
            tool_name: "propose_edit",
            qualified_name: "coding__propose_edit",
            safety_class: ToolSafetyClass::MutateWorkspace,
            arguments: &edit_args,
            source_authority: InstructionAuthority::User,
        },
    );
    assert!(
        !mutating_decision.is_allowed()
            && matches!(
                mutating_decision,
                PolicyDecision::RequirePlanApproval { .. } | PolicyDecision::Deny { .. }
            )
    );

    // Privacy invariant: serialized reliability events never carry raw sensitive arguments.
    let serialized_events = serde_json::to_string(controller.events()).unwrap();
    assert!(!serialized_events.contains("SECRET_API_KEY"));
    assert!(controller.events().iter().any(|e| matches!(
        e,
        ToolReliabilityEvent::ToolRecoveryStarted { attempt: 1, .. }
    )));
}

#[test]
fn compact_tool_schema_optimizer_backend_tool_choice_and_constrained_schema_fallback() {
    let tools = sample_tools();
    let optimizer = CompactToolSchemaOptimizer {
        max_tools: 3,
        verbosity: ToolDescriptionVerbosity::Compact,
        include_examples: true,
    };
    let compacted = optimizer.optimize_for_step(&tools, &[ToolIntentCategory::WebSearchIntent]);
    assert_eq!(compacted.len(), 3);
    let web = compacted
        .iter()
        .find(|t| t.qualified_name == "web__search")
        .expect("priority tool kept");
    assert!(web.description.contains("Example:"));
    assert_eq!(web.input_schema["required"], json!(["query"]));

    // Forced tool choice adapts cleanly to capability tier.
    let refs: Vec<&ToolDefinition> = vec![web];
    assert_eq!(
        select_backend_tool_choice(
            RecoveryStrategyKind::MissingToolCall,
            &refs,
            BackendToolCapabilities {
                tool_choice: ToolChoiceCapability::SupportsNamedTool,
                ..Default::default()
            },
            true
        ),
        Some(ToolChoiceMode::Named {
            tool_name: "web__search".into()
        })
    );
    assert_eq!(
        select_backend_tool_choice(
            RecoveryStrategyKind::MissingToolCall,
            &refs,
            BackendToolCapabilities {
                tool_choice: ToolChoiceCapability::SupportsRequired,
                ..Default::default()
            },
            true
        ),
        Some(ToolChoiceMode::Required)
    );
    assert_eq!(
        select_backend_tool_choice(
            RecoveryStrategyKind::MissingToolCall,
            &refs,
            BackendToolCapabilities::conservative_default(),
            true
        ),
        None
    );

    // Constrained argument format reuses M9 ResponseFormat::JsonSchema only when supported.
    assert!(
        constrained_argument_format_for_tool(web, BackendToolCapabilities::lemonade_default())
            .is_some()
    );
    assert!(
        constrained_argument_format_for_tool(web, BackendToolCapabilities::conservative_default())
            .is_none()
    );
}

#[test]
fn tool_first_prompting_preserves_ordinary_chat_and_model_profiles_calibrate_by_identity_and_revision()
 {
    // 1. Ordinary chat turn (no coding/web tools) must NOT be bloated with tool instructions.
    let chat_cls = TaskClassification {
        task_type: TaskType::Chat,
        complexity: TaskComplexity::Low,
        required_capabilities: Vec::new(),
        expected_steps: 1,
        required_tool_categories: Vec::new(),
        explicit_user_constraints: Vec::new(),
        has_project_context: false,
        requires_external_verification: false,
    };
    let plain_bundle = compose_adaptive_prompt(&AdaptivePromptInput {
        base_system_prompt: "",
        goal_contract: None,
        skill_composition: None,
        classification: &chat_cls,
        phase: ExecutionPhase::Understand,
        working_memory: None,
        conciseness: PromptConciseness::Concise,
        required_output_format: None,
        has_coding_tools: false,
        has_web_tools: false,
        workspace_root_label: None,
        prompt_token_budget: 2048,
        tokenizer: TokenizerProfile::default(),
        memory_context_block: None,
    });
    assert!(plain_bundle.persistent_prefix.is_empty());

    // 2. Active tool turn places concise Tool-First rules into KV-cache-stable persistent_prefix.
    let tool_bundle = compose_adaptive_prompt(&AdaptivePromptInput {
        base_system_prompt: "",
        goal_contract: None,
        skill_composition: None,
        classification: &chat_cls,
        phase: ExecutionPhase::Execute,
        working_memory: None,
        conciseness: PromptConciseness::Concise,
        required_output_format: None,
        has_coding_tools: false,
        has_web_tools: true,
        workspace_root_label: None,
        prompt_token_budget: 2048,
        tokenizer: TokenizerProfile::default(),
        memory_context_block: None,
    });
    assert!(tool_bundle.persistent_prefix.contains("Tool Rules:"));
    assert!(
        tool_bundle
            .persistent_prefix
            .contains("structural tool calls")
    );

    // 3. Model-identity + revision-aware reliability profile calibration.
    let mut reg = ModelProfileRegistry::with_builtin_defaults();
    let calibrated = ToolCallingReliabilityProfile::conservative_small_model()
        .calibrated_from_reliability(0.95, 0.02, 20);
    assert_eq!(
        calibrated.tool_first_strategy,
        ToolFirstPromptStrategy::Light
    );
    assert_eq!(calibrated.max_recovery_attempts_per_step, 1);

    let weak = ToolCallingReliabilityProfile::conservative_small_model()
        .calibrated_from_reliability(0.50, 0.25, 20);
    assert_eq!(weak.tool_first_strategy, ToolFirstPromptStrategy::Strict);
    assert!(weak.include_tool_examples);
    assert_eq!(weak.max_recovery_attempts_per_step, 2);

    let mut rev_prof = ModelExecutionProfile::conservative_small_model();
    rev_prof.profile_id = "override:gemma-4-q8".into();
    rev_prof.tool_reliability = calibrated;
    reg.set_revision_override("Gemma-4-E4B-it-GGUF", "q8_0", rev_prof);

    let resolved_rev = reg.resolve_with_revision("Gemma-4-E4B-it-GGUF", Some("q8_0"), None);
    assert_eq!(resolved_rev.profile_id, "override:gemma-4-q8");
    assert_eq!(
        ToolCallingReliabilityProfile::identity_key(
            &ModelId::new("Gemma-4-E4B-it-GGUF"),
            Some("q8_0")
        ),
        "Gemma-4-E4B-it-GGUF@q8_0"
    );
}

#[test]
fn controlled_evaluation_compares_strategies_and_separates_initial_vs_recovery_success() {
    let tools = sample_tools();
    let cases = vec![
        // Missing structural call (PT web search) recovered by targeted recovery.
        ToolReliabilityEvalCase {
            id: "pt_missing_web_search".into(),
            requires_tool: true,
            expected_category: Some(ToolIntentCategory::WebSearchIntent),
            initial_response_text: "Vou pesquisar isso na internet agora.".into(),
            initial_tool_calls: Vec::new(),
            tool_first_calls: Some(vec![ToolCall {
                id: "tf_1".into(),
                name: "web__search".into(),
                arguments_json: r#"{"query":"uv astral"}"#.into(),
            }]),
            recovered_calls: Some(vec![ToolCall {
                id: "rec_1".into(),
                name: "web__search".into(),
                arguments_json: r#"{"query":"uv astral"}"#.into(),
            }]),
            forced_choice_calls: Some(vec![ToolCall {
                id: "fc_1".into(),
                name: "web__search".into(),
                arguments_json: r#"{"query":"uv astral"}"#.into(),
            }]),
        },
        // Malformed JSON arguments recovered by targeted recovery.
        ToolReliabilityEvalCase {
            id: "malformed_read_file".into(),
            requires_tool: true,
            expected_category: Some(ToolIntentCategory::FileReadIntent),
            initial_response_text: String::new(),
            initial_tool_calls: vec![ToolCall {
                id: "bad_1".into(),
                name: "coding__read_file".into(),
                arguments_json: r#"{"path":"src/lib.rs"#.into(),
            }],
            tool_first_calls: None,
            recovered_calls: Some(vec![ToolCall {
                id: "rec_2".into(),
                name: "coding__read_file".into(),
                arguments_json: r#"{"path":"src/lib.rs"}"#.into(),
            }]),
            forced_choice_calls: None,
        },
        // Missing EN terminal call recovered only when forced tool choice is enabled.
        ToolReliabilityEvalCase {
            id: "en_missing_tests_forced".into(),
            requires_tool: true,
            expected_category: Some(ToolIntentCategory::TerminalExecutionIntent),
            initial_response_text: "I'll execute the tests now.".into(),
            initial_tool_calls: Vec::new(),
            tool_first_calls: None,
            recovered_calls: None,
            forced_choice_calls: Some(vec![ToolCall {
                id: "fc_3".into(),
                name: "coding__run_command".into(),
                arguments_json: r#"{"program":"cargo","args":["test"]}"#.into(),
            }]),
        },
        // Non-tool false-positive control (hypothetical) -> MUST remain untouched.
        ToolReliabilityEvalCase {
            id: "fp_hypothetical".into(),
            requires_tool: false,
            expected_category: None,
            initial_response_text: "If we were to run the tests, we could verify this.".into(),
            initial_tool_calls: Vec::new(),
            tool_first_calls: None,
            recovered_calls: None,
            forced_choice_calls: None,
        },
        // Non-tool false-positive control (question) -> MUST remain untouched.
        ToolReliabilityEvalCase {
            id: "fp_question".into(),
            requires_tool: false,
            expected_category: None,
            initial_response_text: "Quer que eu execute os testes agora?".into(),
            initial_tool_calls: Vec::new(),
            tool_first_calls: None,
            recovered_calls: None,
            forced_choice_calls: None,
        },
    ];

    let reports = compare_tool_reliability_strategies(
        &cases,
        &tools,
        BackendToolCapabilities::lemonade_default(),
    );
    let by = |s: ToolReliabilityStrategy| {
        reports
            .iter()
            .find(|r| r.strategy == s)
            .expect("strategy report")
            .metrics
            .clone()
    };

    let baseline = by(ToolReliabilityStrategy::Baseline);
    let tool_first = by(ToolReliabilityStrategy::ToolFirstPrompting);
    let recovery = by(ToolReliabilityStrategy::TargetedRecovery);
    let combined = by(ToolReliabilityStrategy::Combined);

    // Baseline completes only the 2 non-tool turns (0 tool tasks).
    assert_eq!(baseline.initial_structural_successes, 0);
    assert_eq!(baseline.tasks_completed, 2);

    // Tool-First improves initial structural success directly without recovery retries.
    assert_eq!(tool_first.initial_structural_successes, 1);
    assert_eq!(tool_first.recovery_attempts, 0);

    // Targeted Recovery keeps initial_structural_successes strictly separate from recovery_assisted_successes!
    assert_eq!(recovery.initial_structural_successes, 0);
    assert_eq!(recovery.recovery_assisted_successes, 2);
    assert_eq!(recovery.false_positive_rate(), 0.0);
    assert_eq!(recovery.duplicate_tool_execution_rate(), 0.0);

    // Combined achieves 100% completion across all 5 cases with 0% false positives & 0% duplicates.
    assert_eq!(combined.task_completion_rate(), 1.0);
    assert_eq!(combined.initial_structural_successes, 1);
    assert_eq!(combined.recovery_assisted_successes, 2);
    assert_eq!(combined.false_positive_rate(), 0.0);
    assert_eq!(combined.duplicate_tool_execution_rate(), 0.0);
    assert!(combined.extra_tokens_per_recovery() > 0.0);
}
