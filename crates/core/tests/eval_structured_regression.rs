//! Deterministic Evaluation & Regression Suite for M9 Structured Output Reliability.
//!
//! Compares **Baseline (unvalidated free-form small-model output)** vs.
//! **Structured Output + Schema Validation + Targeted Retry & Repair** across 4 common
//! small-model failure modes:
//! 1. Prose + markdown fence wrapping valid JSON
//! 2. Missing required fields repaired on attempt 2
//! 3. Wrong primitive type (string instead of integer) repaired on attempt 2
//! 4. Schema-valid JSON violating a domain invariant repaired on attempt 2

use std::sync::Mutex;

use futures_util::stream;
use kestrel_core::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, FinishReason, MessageRole,
    ModelCapabilities, ModelId, ProviderKind, SamplingParams,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream};
use kestrel_core::structured::{
    StructuredOutputSpec, ValidationIssue, execute_structured_with_repair,
    validate_json_against_schema,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct EvalProvider(Mutex<Vec<String>>);

impl EvalProvider {
    fn new(outputs: Vec<&str>) -> Self {
        Self(Mutex::new(
            outputs.into_iter().rev().map(ToOwned::to_owned).collect(),
        ))
    }
}

impl AiProvider for EvalProvider {
    fn id(&self) -> &kestrel_core::domain::ProviderId {
        static ID: std::sync::OnceLock<kestrel_core::domain::ProviderId> =
            std::sync::OnceLock::new();
        ID.get_or_init(|| kestrel_core::domain::ProviderId::new("eval-mock"))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }

    fn display_name(&self) -> &str {
        "Eval Mock"
    }

    fn provider_capabilities(&self) -> kestrel_core::domain::ProviderCapabilities {
        kestrel_core::domain::ProviderCapabilities::default()
    }

    fn health_check(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<kestrel_core::domain::ProviderStatus, ProviderError>> {
        Box::pin(async {
            Ok(kestrel_core::domain::ProviderStatus {
                healthy: true,
                version: None,
                loaded_models: Vec::new(),
                max_loaded_models: None,
            })
        })
    }

    fn list_models(
        &self,
        _filter: kestrel_core::domain::ModelListFilter,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<kestrel_core::domain::ModelInfo>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn chat_stream(
        &self,
        _request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        let next = self.0.lock().unwrap().pop().unwrap_or_default();
        Box::pin(async move {
            let s: ChatEventStream = Box::pin(stream::iter(vec![
                Ok(ChatStreamEvent::ContentDelta(next)),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ]));
            Ok(s)
        })
    }
}

#[tokio::test]
async fn eval_ab_structured_validation_and_repair_dramatically_beats_unvalidated_baseline() {
    let plan_schema = json!({
        "type": "object",
        "required": ["goal", "max_steps", "steps"],
        "additionalProperties": false,
        "properties": {
            "goal": { "type": "string", "minLength": 3 },
            "max_steps": { "type": "integer", "minimum": 1, "maximum": 10 },
            "steps": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["id", "action"],
                    "properties": {
                        "id": { "type": "integer", "minimum": 1 },
                        "action": { "type": "string", "minLength": 2 }
                    }
                }
            }
        }
    });

    // Domain rule: `steps.len() <= max_steps`.
    let domain_rule = |val: &Value| -> Vec<ValidationIssue> {
        let max_steps = val.get("max_steps").and_then(Value::as_u64).unwrap_or(0) as usize;
        let len = val
            .get("steps")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if len > max_steps {
            vec![ValidationIssue::new(
                "$.steps",
                format!("plan has {len} steps which exceeds max_steps={max_steps}"),
            )]
        } else {
            Vec::new()
        }
    };

    let cases: Vec<(&str, Vec<&str>)> = vec![
        (
            "prose_fenced_json",
            vec![
                "Sure! Here is the plan:\n```json\n{\"goal\":\"Fix bug\",\"max_steps\":2,\"steps\":[{\"id\":1,\"action\":\"run tests\"}]}\n```",
            ],
        ),
        (
            "missing_required_steps",
            vec![
                r#"{"goal":"Fix bug","max_steps":2}"#,
                r#"{"goal":"Fix bug","max_steps":2,"steps":[{"id":1,"action":"inspect log"}]}"#,
            ],
        ),
        (
            "wrong_type_max_steps_string",
            vec![
                r#"{"goal":"Refactor","max_steps":"three","steps":[{"id":1,"action":"edit"}]}"#,
                r#"{"goal":"Refactor","max_steps":3,"steps":[{"id":1,"action":"edit"}]}"#,
            ],
        ),
        (
            "domain_invariant_steps_exceed_max",
            vec![
                r#"{"goal":"Deploy","max_steps":1,"steps":[{"id":1,"action":"build"},{"id":2,"action":"ship"}]}"#,
                r#"{"goal":"Deploy","max_steps":2,"steps":[{"id":1,"action":"build"},{"id":2,"action":"ship"}]}"#,
            ],
        ),
    ];

    let mut baseline_valid = 0usize;
    let mut kestrel_valid = 0usize;

    for (case_name, outputs) in cases {
        // Baseline: raw first-shot string parsed directly as JSON + checked against schema & domain rule.
        let first_raw = outputs[0];
        let baseline_ok = serde_json::from_str::<Value>(first_raw)
            .ok()
            .is_some_and(|v| {
                validate_json_against_schema(&v, &plan_schema).is_empty()
                    && domain_rule(&v).is_empty()
            });
        if baseline_ok {
            baseline_valid += 1;
        }

        // Kestrel Structured Output + Schema Validation + Targeted Retry & Repair.
        let provider = EvalProvider::new(outputs);
        let req = ChatRequest {
            model: ModelId::new("small-4b"),
            messages: vec![ChatMessage::text(MessageRole::User, "Produce plan.")],
            params: SamplingParams::default(),
            assistant_prefill: None,
            tools: Vec::new(),
            tool_choice: None,
            response_format: None,
        };
        let caps = ModelCapabilities {
            supports_structured_output: CapabilitySupport::Supported,
            ..Default::default()
        };
        let outcome = execute_structured_with_repair(
            &provider,
            req,
            caps,
            StructuredOutputSpec {
                name: "agent_plan",
                schema: &plan_schema,
                max_repair_attempts: 2,
            },
            Some(&domain_rule),
            CancellationToken::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("case '{case_name}' should succeed with repair: {e}"));

        assert!(validate_json_against_schema(&outcome.value, &plan_schema).is_empty());
        assert!(domain_rule(&outcome.value).is_empty());
        kestrel_valid += 1;
    }

    assert_eq!(
        baseline_valid, 0,
        "unvalidated baseline fails all 4 small-model failure cases"
    );
    assert_eq!(
        kestrel_valid, 4,
        "Structured Output + Validation + Targeted Repair must achieve 4/4 compliance"
    );
}
