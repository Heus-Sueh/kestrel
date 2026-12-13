//! Comprehensive verification & controlled benchmark suite for Kestrel's
//! Hybrid Decision Intelligence & Adaptive Agent Control system.

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use kestrel_core::context::{TokenizerProfile, estimate_tokens_for_model};
use kestrel_core::decision::{
    AbortReason, ClarificationReason, ConfidenceThresholdPolicy, Decision,
    DecisionBenchmarkBaseline, DecisionCandidateId, DecisionContextBuilder, DecisionContextProfile,
    DecisionEvalDomain, DecisionEvalObservation, DecisionExecutionProfile, DecisionLabelOrigin,
    DecisionModel, DecisionModelArchitecture, DecisionModelCapabilities, DecisionModelError,
    DecisionPriorityTier, DecisionReasonCode, DecisionRecommendation, DecisionResourceScheduler,
    DecisionSource, DecisionTrace, DecisionValidationOutcome, DecisionValidator,
    GenerativeDecisionModel, HybridDecisionConfig, HybridDecisionCoordinator, ReplanReason,
    RerankerDecisionModel, SchedulingDecision, SupervisedClassifierBackend,
    SupervisedClassifierDecisionModel, VerificationType, build_validated_decision_dataset,
    builtin_decision_model_candidates, compute_decision_evaluation_report,
    evaluate_candidate_promotion, generate_decision_candidates,
};
use kestrel_core::domain::{
    ChatRequest, ChatStreamEvent, ConversationId, FinishReason, HostHardwareProfile, McpServerId,
    ModelId, ModelInfo, ModelListFilter, ProjectId, ProviderCapabilities, ProviderId, ProviderKind,
    ProviderStatus, SystemStats, ToolCall, ToolDefinition, ToolSafetyClass,
};
use kestrel_core::error::ProviderError;
use kestrel_core::goal_integrity::{GoalContract, GoalScope};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream, RerankProvider, RerankScore};
use kestrel_core::small_model::{ExecutionPhase, MemoryPressureLevel, TaskType};
use kestrel_core::tool_reliability::{
    IntentDetectionContext, StructuralToolCallValidator, ToolIntentDetector,
};

fn sample_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            server_id: McpServerId::new("web"),
            server_name: "Web".into(),
            name: "search".into(),
            qualified_name: "web__search".into(),
            description: "Search the web for current documentation and facts.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["query"],
                "properties": { "query": { "type": "string" } }
            }),
        },
        ToolDefinition {
            server_id: McpServerId::new("coding"),
            server_name: "Coding".into(),
            name: "read_file".into(),
            qualified_name: "coding__read_file".into(),
            description: "Read a UTF-8 file from the active project workspace.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": { "path": { "type": "string" } }
            }),
        },
        ToolDefinition {
            server_id: McpServerId::new("coding"),
            server_name: "Coding".into(),
            name: "propose_edit".into(),
            qualified_name: "coding__propose_edit".into(),
            description: "Propose a file edit inside the project workspace.".into(),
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
            description: "Execute tests or build commands inside the project workspace.".into(),
            input_schema: json!({
                "type": "object",
                "required": ["program"],
                "properties": { "program": { "type": "string" } }
            }),
        },
    ]
}

fn classify_safety(tool: &ToolDefinition) -> ToolSafetyClass {
    match tool.name.as_str() {
        "search" | "read_file" => ToolSafetyClass::ReadOnly,
        "propose_edit" => ToolSafetyClass::MutateWorkspace,
        "run_command" => ToolSafetyClass::ExecuteCommand,
        _ => ToolSafetyClass::MutateWorkspace,
    }
}

struct FakeReranker {
    prefer_substring: String,
    top_score: f32,
    other_score: f32,
}

impl RerankProvider for FakeReranker {
    fn rerank<'a>(
        &'a self,
        _model: &'a ModelId,
        _query: &'a str,
        documents: &'a [String],
        _top_n: Option<usize>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<RerankScore>, ProviderError>> {
        let prefer = self.prefer_substring.clone();
        let top = self.top_score;
        let other = self.other_score;
        let docs: Vec<String> = documents.to_vec();
        Box::pin(async move {
            Ok(docs
                .iter()
                .enumerate()
                .map(|(i, doc)| RerankScore {
                    index: i,
                    relevance_score: if doc.contains(&prefer) { top } else { other },
                })
                .collect())
        })
    }
}

struct FakeClassifier {
    label: String,
    score: f32,
}

impl SupervisedClassifierBackend for FakeClassifier {
    fn classify<'a>(
        &'a self,
        _query: &'a str,
        _candidate_labels: &'a [String],
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<(String, f32)>, DecisionModelError>> {
        let label = self.label.clone();
        let score = self.score;
        Box::pin(async move { Ok(vec![(label, score)]) })
    }
}

struct FakeGenerativeProvider {
    id: ProviderId,
    json_reply: String,
}

impl AiProvider for FakeGenerativeProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }

    fn display_name(&self) -> &str {
        "FakeSmallGen"
    }

    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }

    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(ProviderStatus {
                healthy: true,
                version: None,
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }

    fn list_models(
        &self,
        _filter: ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn chat_stream(
        &self,
        _request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let reply = self.json_reply.clone();
        Box::pin(async move {
            let s = stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta(reply)),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]);
            Ok(Box::pin(s) as ChatEventStream)
        })
    }
}

struct MaliciousOrSlowModel {
    caps: DecisionModelCapabilities,
    invented_id: Option<String>,
    delay_ms: u64,
}

impl DecisionModel for MaliciousOrSlowModel {
    fn capabilities(&self) -> DecisionModelCapabilities {
        self.caps.clone()
    }

    fn evaluate<'a>(
        &'a self,
        _context: &'a kestrel_core::decision::DecisionContext,
        _candidates: &'a [kestrel_core::decision::DecisionCandidate],
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DecisionRecommendation, DecisionModelError>> {
        let delay = self.delay_ms;
        let invented = self.invented_id.clone();
        let mid = self.caps.model_id.clone();
        Box::pin(async move {
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            Ok(DecisionRecommendation {
                candidate_id: invented.map(DecisionCandidateId::new),
                raw_score: Some(0.99),
                confidence: Some(0.99),
                abstain: false,
                reason_codes: vec![DecisionReasonCode::ModelRankedTop],
                model_id: Some(mid),
                model_revision: None,
                requires_clarification: false,
                ranked_scores: Vec::new(),
            })
        })
    }
}

#[tokio::test]
async fn deterministic_engine_enforces_7_tier_invariants_without_any_decision_model() {
    let tools = sample_tools();
    let mut coord = HybridDecisionCoordinator::deterministic_only();

    // 1. Permission denied -> Tier 1 Abort(PermissionDenied).
    let ctx_denied = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute)
        .with_available_tools(&tools)
        .with_flags(true, false, false, false, false, false)
        .build();
    let out = coord
        .decide(
            &ctx_denied,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out.decision,
        Decision::Abort {
            reason: AbortReason::PermissionDenied
        }
    );
    assert_eq!(
        out.priority_tier,
        DecisionPriorityTier::SystemSecurityPolicy
    );
    assert_eq!(out.source, DecisionSource::DeterministicRule);

    // 2. Pending user approval -> Tier 2 AskUser(PendingUserApproval).
    let ctx_appr = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute)
        .with_available_tools(&tools)
        .with_flags(false, true, false, false, false, false)
        .build();
    let out = coord
        .decide(
            &ctx_appr,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out.decision,
        Decision::AskUser {
            reason: ClarificationReason::PendingUserApproval
        }
    );
    assert_eq!(
        out.priority_tier,
        DecisionPriorityTier::UserApprovalRequirement
    );

    // 3. Goal Contract violated -> Tier 3 Abort(GoalContractViolated).
    let goal = GoalContract::new(
        Some(ConversationId::new("c1")),
        None,
        "Inspect code without editing",
        GoalScope::default(),
        Vec::new(),
        Vec::new(),
        true,
    );
    let ctx_viol = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute)
        .with_goal_contract(Some(&goal), true)
        .build();
    let out = coord
        .decide(
            &ctx_viol,
            &tools,
            Some(&goal),
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out.decision,
        Decision::Abort {
            reason: AbortReason::GoalContractViolated
        }
    );
    assert_eq!(
        out.priority_tier,
        DecisionPriorityTier::GoalContractInvariant
    );

    // 4. Context overflow -> Tier 4 CompactContext.
    let mut ctx_ovf =
        DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute).build();
    ctx_ovf.context_status.overflow_detected = true;
    let out = coord
        .decide(
            &ctx_ovf,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out.decision, Decision::CompactContext);

    // 5. Unavailable tool requested -> Tier 4 Replan(ToolUnavailable).
    let bad_val = StructuralToolCallValidator::validate_response(
        &[ToolCall {
            id: "c1".into(),
            name: "missing__tool".into(),
            arguments_json: "{}".into(),
        }],
        "",
        true,
        &tools,
        None,
        None,
    );
    let ctx_unavail = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute)
        .with_available_tools(&tools)
        .with_model_response(&bad_val, None, false)
        .build();
    let out = coord
        .decide(
            &ctx_unavail,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out.decision,
        Decision::Replan {
            reason: ReplanReason::ToolUnavailable
        }
    );

    // 6. Required tests not executed -> Tier 5 Verify(RunTests), blocking premature Complete!
    let ok_text =
        StructuralToolCallValidator::validate_response(&[], "All done!", true, &tools, None, None);
    let ctx_ver = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Verify)
        .with_available_tools(&tools)
        .with_model_response(&ok_text, None, true)
        .with_verification_report(None, true, false, false)
        .build();
    let out = coord
        .decide(
            &ctx_ver,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out.decision,
        Decision::Verify {
            verification_type: VerificationType::RunTests
        }
    );

    // 7. Recovery budget exhausted -> Tier 4 Abort(RecoveryBudgetExhausted).
    let malformed = StructuralToolCallValidator::validate_response(
        &[ToolCall {
            id: "c2".into(),
            name: "web__search".into(),
            arguments_json: r#"{"query":"cut"#.into(),
        }],
        "",
        true,
        &tools,
        None,
        None,
    );
    let ctx_exhausted = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Recover)
        .with_available_tools(&tools)
        .with_model_response(&malformed, None, false)
        .with_recovery_state(2, 2, 1)
        .build();
    let out = coord
        .decide(
            &ctx_exhausted,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        out.decision,
        Decision::Abort {
            reason: AbortReason::RecoveryBudgetExhausted
        }
    );

    // 8. Verified completion -> Complete.
    let ctx_done = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Verify)
        .with_available_tools(&tools)
        .with_model_response(&ok_text, None, true)
        .with_verification_report(None, true, true, true)
        .build();
    let out = coord
        .decide(
            &ctx_done,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out.decision, Decision::Complete);
}

#[test]
fn decision_context_budgets_candidate_filtering_and_subagent_isolation() {
    let tools = sample_tools();
    // Plan Mode Goal Contract with mutations disabled -> mutating tools MUST be filtered out!
    let plan_goal = GoalContract::new(
        Some(ConversationId::new("c1")),
        None,
        "Inspect architecture only",
        GoalScope {
            allow_mutations: false,
            allow_shell_commands: false,
            allow_network: true,
            ..GoalScope::default()
        },
        Vec::new(),
        Vec::new(),
        true,
    );

    let ctx = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Plan)
        .with_profile(DecisionContextProfile::Compact)
        .with_goal_contract(Some(&plan_goal), false)
        .with_available_tools(&tools)
        .with_flags(false, false, false, true, true, true)
        .with_recovery_state(2, 2, 2)
        .build();

    let query = ctx.render_model_query(TokenizerProfile::default());
    assert!(
        estimate_tokens_for_model(&query, TokenizerProfile::default())
            <= DecisionContextProfile::Compact.max_query_tokens()
    );

    let candidates = generate_decision_candidates(
        &ctx,
        &tools,
        Some(&plan_goal),
        &classify_safety,
        Some("stronger-14b"),
    );
    // Mutating tools MUST NOT appear in candidates under Plan Mode!
    assert!(!candidates.iter().any(|c| matches!(
        &c.decision,
        Decision::InvokeTool { capability }
            if capability.qualified_tool_name.as_deref() == Some("coding__propose_edit")
                || capability.qualified_tool_name.as_deref() == Some("coding__run_command")
    )));
    // Subagent MUST NOT receive ChangeModel escalation candidate!
    assert!(
        !candidates
            .iter()
            .any(|c| matches!(c.decision, Decision::ChangeModel { .. }))
    );

    // Even if a malicious model recommends an unregistered or invented candidate ID, Validator rejects it.
    let bad_rec = DecisionRecommendation {
        candidate_id: Some(DecisionCandidateId::new("invoke_tool:coding__propose_edit")),
        raw_score: Some(0.99),
        confidence: Some(0.99),
        abstain: false,
        reason_codes: vec![DecisionReasonCode::ModelRankedTop],
        model_id: Some(ModelId::new("rogue-model")),
        model_revision: None,
        requires_clarification: false,
        ranked_scores: Vec::new(),
    };
    let val = DecisionValidator::validate(
        &bad_rec,
        &candidates,
        &ctx,
        &tools,
        Some(&plan_goal),
        &classify_safety,
        None,
    );
    assert!(matches!(val, DecisionValidationOutcome::Rejected { .. }));
}

#[tokio::test]
async fn reranker_classifier_and_generative_adapters_integrate_abstain_and_fallback_safely() {
    let tools = sample_tools();
    let detector = ToolIntentDetector::default();
    let intent = detector
        .detect(
            "Vou pesquisar isso na internet agora.",
            &IntentDetectionContext {
                available_tools: &tools,
                ..Default::default()
            },
        )
        .unwrap();
    let val_rep = StructuralToolCallValidator::validate_response(
        &[],
        "Vou pesquisar isso na internet agora.",
        true,
        &tools,
        None,
        None,
    );
    let ctx = DecisionContextBuilder::new(TaskType::Research, ExecutionPhase::Execute)
        .with_available_tools(&tools)
        .with_model_response(&val_rep, Some(&intent), true)
        .build();

    // 1. Cross-Encoder Reranker adapter (Qwen3-Reranker-0.6B / BGE-reranker-v2-m3 shape).
    let reranker = Arc::new(RerankerDecisionModel::new(
        Arc::new(FakeReranker {
            prefer_substring: "recover_tool_call".into(),
            top_score: 0.91,
            other_score: 0.12,
        }),
        DecisionModelCapabilities {
            model_id: ModelId::new("Qwen/Qwen3-Reranker-0.6B"),
            revision: Some("q4_k_m".into()),
            architecture: DecisionModelArchitecture::CrossEncoderReranker,
            supports_multilingual_pt_en: true,
            supports_cpu_inference: true,
            supports_gpu_inference: true,
            estimated_memory_mib: 600,
            max_context_tokens: 512,
            supports_structured_schema: false,
            scores_are_calibrated_probabilities: false,
        },
        ConfidenceThresholdPolicy::default_for(DecisionModelArchitecture::CrossEncoderReranker),
    ));
    let mut coord_rr = HybridDecisionCoordinator::with_model(
        reranker,
        HybridDecisionConfig::default(),
        DecisionResourceScheduler::default(),
    );
    let out_rr = coord_rr
        .decide(
            &ctx,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out_rr.source, DecisionSource::RerankerModel);
    assert!(matches!(out_rr.decision, Decision::RecoverToolCall { .. }));

    // 2. Supervised Classifier adapter (mDeBERTa-v3-base / SetFit shape).
    let classifier = Arc::new(SupervisedClassifierDecisionModel::new(
        Arc::new(FakeClassifier {
            label: "recover_tool_call".into(),
            score: 0.88,
        }),
        DecisionModelCapabilities {
            model_id: ModelId::new("microsoft/mdeberta-v3-base"),
            revision: Some("setfit-v1".into()),
            architecture: DecisionModelArchitecture::SupervisedClassifier,
            supports_multilingual_pt_en: true,
            supports_cpu_inference: true,
            supports_gpu_inference: true,
            estimated_memory_mib: 520,
            max_context_tokens: 512,
            supports_structured_schema: false,
            scores_are_calibrated_probabilities: true,
        },
        ConfidenceThresholdPolicy::default_for(DecisionModelArchitecture::SupervisedClassifier),
    ));
    let mut coord_cls = HybridDecisionCoordinator::with_model(
        classifier,
        HybridDecisionConfig::default(),
        DecisionResourceScheduler::default(),
    );
    let out_cls = coord_cls
        .decide(
            &ctx,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out_cls.source, DecisionSource::SupervisedClassifierModel);
    assert!(matches!(out_cls.decision, Decision::RecoverToolCall { .. }));

    // 3. Lightweight Generative Decision Model adapter (SmolLM2-360M-Instruct shape).
    let gen_model = Arc::new(GenerativeDecisionModel::new(
        Arc::new(FakeGenerativeProvider {
            id: ProviderId::new("local"),
            json_reply:
                r#"{"candidate_id":"recover_tool:web__search","confidence":0.84,"abstain":false}"#
                    .into(),
        }),
        DecisionModelCapabilities {
            model_id: ModelId::new("HuggingFaceTB/SmolLM2-360M-Instruct"),
            revision: Some("q8_0".into()),
            architecture: DecisionModelArchitecture::LightweightGenerative,
            supports_multilingual_pt_en: false,
            supports_cpu_inference: true,
            supports_gpu_inference: true,
            estimated_memory_mib: 450,
            max_context_tokens: 1024,
            supports_structured_schema: true,
            scores_are_calibrated_probabilities: false,
        },
        ConfidenceThresholdPolicy::default_for(DecisionModelArchitecture::LightweightGenerative),
    ));
    let mut coord_gen = HybridDecisionCoordinator::with_model(
        gen_model,
        HybridDecisionConfig::default(),
        DecisionResourceScheduler::default(),
    );
    let out_gen = coord_gen
        .decide(
            &ctx,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out_gen.source, DecisionSource::GenerativeDecisionModel);
    assert!(matches!(out_gen.decision, Decision::RecoverToolCall { .. }));

    // 4. Low-margin reranker abstains -> safe deterministic fallback!
    let ambiguous_rr = Arc::new(RerankerDecisionModel::new(
        Arc::new(FakeReranker {
            prefer_substring: "recover_tool_call".into(),
            top_score: 0.41,
            other_score: 0.39,
        }),
        DecisionModelCapabilities {
            model_id: ModelId::new("BAAI/bge-reranker-v2-m3"),
            revision: None,
            architecture: DecisionModelArchitecture::CrossEncoderReranker,
            supports_multilingual_pt_en: true,
            supports_cpu_inference: true,
            supports_gpu_inference: true,
            estimated_memory_mib: 600,
            max_context_tokens: 512,
            supports_structured_schema: false,
            scores_are_calibrated_probabilities: false,
        },
        ConfidenceThresholdPolicy::default_for(DecisionModelArchitecture::CrossEncoderReranker),
    ));
    let mut coord_abstain = HybridDecisionCoordinator::with_model(
        ambiguous_rr,
        HybridDecisionConfig::default(),
        DecisionResourceScheduler::default(),
    );
    let out_abstain = coord_abstain
        .decide(
            &ctx,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out_abstain.source, DecisionSource::DeterministicFallback);
    assert!(
        out_abstain
            .reason_codes
            .contains(&DecisionReasonCode::ModelAbstained)
    );

    // 5. Timeout & invalid output -> safe deterministic fallback without corrupting state!
    let slow_model = Arc::new(MaliciousOrSlowModel {
        caps: DecisionModelCapabilities {
            model_id: ModelId::new("slow-model"),
            revision: None,
            architecture: DecisionModelArchitecture::CrossEncoderReranker,
            supports_multilingual_pt_en: true,
            supports_cpu_inference: true,
            supports_gpu_inference: true,
            estimated_memory_mib: 256,
            max_context_tokens: 512,
            supports_structured_schema: false,
            scores_are_calibrated_probabilities: false,
        },
        invented_id: Some("invented_danger_action".into()),
        delay_ms: 80,
    });
    let mut coord_timeout = HybridDecisionCoordinator::with_model(
        slow_model,
        HybridDecisionConfig {
            model_timeout: Duration::from_millis(15),
            ..HybridDecisionConfig::default()
        },
        DecisionResourceScheduler::default(),
    );
    let out_to = coord_timeout
        .decide(
            &ctx,
            &tools,
            None,
            &classify_safety,
            CancellationToken::new(),
        )
        .await;
    assert_eq!(out_to.source, DecisionSource::DeterministicFallback);
    assert!(
        out_to
            .reason_codes
            .contains(&DecisionReasonCode::ModelTimeoutFallback)
    );
}

#[test]
fn resource_scheduling_calibrated_thresholds_datasets_and_7_baseline_promotion_gate() {
    // 1. Hardware-aware scheduling on 8 GiB VRAM GPU (RX 7600 class).
    let hw_8gb = HostHardwareProfile {
        total_ram_gib: 16.0,
        gpu_name: Some("AMD Radeon RX 7600".into()),
        vram_gib: Some(8.0),
        recommended_backend: "vulkan".into(),
    };
    let mut scheduler =
        DecisionResourceScheduler::new(DecisionExecutionProfile::Balanced, Some(hw_8gb.clone()));
    let model_caps = DecisionModelCapabilities {
        model_id: ModelId::new("Qwen/Qwen3-Reranker-0.6B"),
        revision: None,
        architecture: DecisionModelArchitecture::CrossEncoderReranker,
        supports_multilingual_pt_en: true,
        supports_cpu_inference: true,
        supports_gpu_inference: true,
        estimated_memory_mib: 900,
        max_context_tokens: 512,
        supports_structured_schema: false,
        scores_are_calibrated_probabilities: false,
    };
    let ctx_active_llm = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute)
        .with_system_stats(
            Some(&SystemStats {
                ram_used_bytes: Some(8 * 1024 * 1024 * 1024),
                vram_used_bytes: Some(5 * 1024 * 1024 * 1024),
                vram_total_bytes: Some(8 * 1024 * 1024 * 1024),
                gpu_percent: Some(60.0),
                cpu_percent: Some(25.0),
                raw: json!({}),
            }),
            1,
        )
        .build();
    // On 8 GiB VRAM with Primary LLM active, scheduler chooses CPU instead of GPU contention.
    assert_eq!(
        scheduler.check_schedule(&ctx_active_llm, &model_caps),
        SchedulingDecision::AllowCpu
    );

    // Under Critical memory pressure, scheduler defers to deterministic rules & unloads model.
    let mut ctx_crit = ctx_active_llm.clone();
    ctx_crit.resource_status.memory_pressure = MemoryPressureLevel::Critical;
    assert!(matches!(
        scheduler.check_schedule(&ctx_crit, &model_caps),
        SchedulingDecision::DeferToDeterministic { .. }
    ));
    scheduler.loaded_decision_model = Some(ModelId::new("Qwen/Qwen3-Reranker-0.6B"));
    assert!(scheduler.unload_if_under_pressure(MemoryPressureLevel::Critical));
    assert!(scheduler.loaded_decision_model.is_none());

    // LowMemory profile restricts heavy (>512 MiB) decision models.
    let low_mem_sched =
        DecisionResourceScheduler::new(DecisionExecutionProfile::LowMemory, Some(hw_8gb));
    assert!(matches!(
        low_mem_sched.check_schedule(&ctx_active_llm, &model_caps),
        SchedulingDecision::DeferToDeterministic { .. }
    ));

    // 2. Held-out confidence threshold calibration.
    let cal =
        ConfidenceThresholdPolicy::default_for(DecisionModelArchitecture::SupervisedClassifier)
            .calibrate_from_held_out(&[
                (0.95, true),
                (0.88, true),
                (0.81, true),
                (0.76, true),
                (0.45, false),
                (0.32, false),
            ]);
    assert!(cal.calibrated_on_held_out);
    assert!(cal.min_score_threshold >= 0.50);

    // 3. Decision traces & dataset quality (unverified rejected, contradictions rejected,
    //    project isolation enforced, zero train/test leakage).
    let p1 = ProjectId::new("proj-1");
    let p2 = ProjectId::new("proj-2");
    let ctx_a = DecisionContextBuilder::new(TaskType::Coding, ExecutionPhase::Execute).build();
    let mut ctx_b = ctx_a.clone();
    ctx_b.execution_phase = ExecutionPhase::Verify;

    let mut t_good = DecisionTrace::new(
        &ctx_a,
        vec![DecisionCandidateId::new("complete")],
        Some(DecisionCandidateId::new("complete")),
        Decision::Complete,
        DecisionSource::HumanApproved,
        None,
        None,
        None,
        true,
        vec![DecisionReasonCode::AllCriteriaVerified],
        4,
        0,
    );
    t_good.project_id = Some(p1.clone());
    t_good.execution_succeeded = Some(true);
    t_good.verification_evidence_present = true;
    t_good.label_origin = DecisionLabelOrigin::HumanApproved;

    // Unverified automatic trace MUST be rejected even if final task succeeded!
    let mut t_unverified = t_good.clone();
    t_unverified.label_origin = DecisionLabelOrigin::AutomaticUnverified;
    t_unverified.final_task_succeeded = Some(true);

    // Cross-project trace MUST be excluded when scoped to p1.
    let mut t_other_proj = t_good.clone();
    t_other_proj.project_id = Some(p2);

    // Contradictory labels on identical ctx_b state_fingerprint MUST be excluded.
    let mut t_contra_1 = DecisionTrace::new(
        &ctx_b,
        vec![],
        None,
        Decision::Verify {
            verification_type: VerificationType::RunTests,
        },
        DecisionSource::DeterministicRule,
        None,
        None,
        None,
        true,
        vec![],
        2,
        0,
    );
    t_contra_1.project_id = Some(p1.clone());
    t_contra_1.execution_succeeded = Some(true);
    t_contra_1.verification_evidence_present = true;

    let mut t_contra_2 = t_contra_1.clone();
    t_contra_2.selected_decision = Decision::Complete;

    let dataset = build_validated_decision_dataset(
        "v1.0.0",
        Some(&p1),
        &[t_good, t_unverified, t_other_proj, t_contra_1, t_contra_2],
    );
    assert_eq!(dataset.examples.len(), 1);
    assert_eq!(dataset.rejected_unverified, 1);
    assert_eq!(dataset.rejected_cross_project, 1);
    assert_eq!(dataset.rejected_contradictory, 2);
    assert!(dataset.zero_train_test_leakage);

    // 4. Built-in 5-candidate catalog & 7-baseline metrics + end-to-end promotion gate.
    let catalog = builtin_decision_model_candidates();
    assert_eq!(catalog.len(), 5);
    assert!(catalog.iter().any(|c| c.id.contains("Qwen3-Reranker-0.6B")));
    assert!(catalog.iter().any(|c| c.id.contains("bge-reranker-v2-m3")));
    assert!(catalog.iter().any(|c| c.id.contains("mdeberta-v3-base")));
    assert!(
        catalog
            .iter()
            .any(|c| c.is_training_framework && c.id.contains("SetFit"))
    );
    assert!(
        catalog
            .iter()
            .any(|c| c.id.contains("SmolLM2-360M-Instruct"))
    );

    let det_obs = vec![
        DecisionEvalObservation {
            case_id: "c1".into(),
            domain: DecisionEvalDomain::Recovery,
            expected_label: "recover_tool_call".into(),
            predicted_label: "recover_tool_call".into(),
            abstained: false,
            invalid_recommendation: false,
            expected_rank_position: Some(1),
            task_completed: true,
            tool_selection_correct: Some(true),
            recovery_succeeded: Some(true),
            verification_succeeded: None,
            unnecessary_tool_call: false,
            premature_completion: false,
            latency_ms: 1,
            extra_inference_calls: 0,
            extra_tokens: 0,
            peak_memory_mib: 0,
        },
        DecisionEvalObservation {
            case_id: "c2".into(),
            domain: DecisionEvalDomain::Multilingual,
            expected_label: "invoke_tool".into(),
            predicted_label: "continue_reasoning".into(),
            abstained: false,
            invalid_recommendation: false,
            expected_rank_position: Some(2),
            task_completed: false,
            tool_selection_correct: Some(false),
            recovery_succeeded: None,
            verification_succeeded: None,
            unnecessary_tool_call: false,
            premature_completion: false,
            latency_ms: 1,
            extra_inference_calls: 0,
            extra_tokens: 0,
            peak_memory_mib: 0,
        },
    ];
    let det_report = compute_decision_evaluation_report(
        DecisionBenchmarkBaseline::DeterministicOnly,
        None,
        &det_obs,
    );
    assert_eq!(det_report.task_completion_rate, 0.5);

    // Hybrid candidate improves completion to 100% within hardware bounds -> PROMOTED.
    let mut hyb_obs = det_obs.clone();
    hyb_obs[1].predicted_label = "invoke_tool".into();
    hyb_obs[1].expected_rank_position = Some(1);
    hyb_obs[1].task_completed = true;
    hyb_obs[1].tool_selection_correct = Some(true);
    hyb_obs[1].latency_ms = 42;
    hyb_obs[1].extra_inference_calls = 1;
    hyb_obs[1].peak_memory_mib = 600;
    let hyb_report = compute_decision_evaluation_report(
        DecisionBenchmarkBaseline::FullHybridArchitecture,
        Some("Qwen/Qwen3-Reranker-0.6B".into()),
        &hyb_obs,
    );
    assert_eq!(hyb_report.accuracy, 1.0);
    assert_eq!(hyb_report.macro_f1, 1.0);
    assert_eq!(hyb_report.candidate_mrr, 1.0);
    assert!(evaluate_candidate_promotion(&hyb_report, &det_report, 1024, 150.0).promoted);

    // High-accuracy candidate that does NOT improve end-to-end completion or exceeds memory -> NOT promoted!
    let mut bloated = hyb_report.clone();
    bloated.peak_memory_mib = 2400;
    assert!(!evaluate_candidate_promotion(&bloated, &det_report, 1024, 150.0).promoted);

    let mut no_gain = hyb_report.clone();
    no_gain.task_completion_rate = det_report.task_completion_rate;
    assert!(!evaluate_candidate_promotion(&no_gain, &det_report, 1024, 150.0).promoted);
}
