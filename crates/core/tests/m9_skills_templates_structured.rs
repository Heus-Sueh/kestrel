//! M9 Core unit & runtime integration tests:
//! - Third-party Agent Skills (`SKILL.md`) YAML frontmatter + Markdown parsing
//! - Global + active project scope isolation, `@skill` invocation, and auto-selection
//! - Parameterized Prompt Templates (`{{var}}` / `{{var|default}}`)
//! - Structured Output + JSON Schema Validation + Output Validation + Targeted Retry & Repair

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::stream;
use kestrel_core::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, FinishReason, MessageRole,
    ModelCapabilities, ModelId, ProjectId, ProviderKind, ResponseFormat, SamplingParams,
    SkillRecord, SkillReferenceCategory, SkillReferenceFile, SkillScope,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{AiProvider, ChatEventStream};
use kestrel_core::skills::{
    SkillTemplateError, extract_explicit_skill_mentions, extract_template_variables,
    format_skill_markdown, parse_skill_markdown, render_prompt_template,
    render_skills_system_block, select_skills_for_turn,
};
use kestrel_core::structured::{
    StructuredOutputError, StructuredOutputSpec, ValidationIssue, execute_structured_with_repair,
    validate_json_against_schema,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct ScriptedProvider {
    responses: Mutex<Vec<String>>,
    captured_requests: Mutex<Vec<ChatRequest>>,
}

impl ScriptedProvider {
    fn new(responses: Vec<&str>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().rev().map(ToOwned::to_owned).collect()),
            captured_requests: Mutex::new(Vec::new()),
        }
    }

    fn captured(&self) -> Vec<ChatRequest> {
        self.captured_requests.lock().unwrap().clone()
    }
}

impl AiProvider for ScriptedProvider {
    fn id(&self) -> &kestrel_core::domain::ProviderId {
        static ID: std::sync::OnceLock<kestrel_core::domain::ProviderId> =
            std::sync::OnceLock::new();
        ID.get_or_init(|| kestrel_core::domain::ProviderId::new("scripted"))
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }

    fn display_name(&self) -> &str {
        "Scripted Mock"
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
                version: Some("mock".into()),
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
        request: ChatRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        self.captured_requests.lock().unwrap().push(request);
        let reply = self
            .responses
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| "{}".to_owned());
        Box::pin(async move {
            let items: Vec<Result<ChatStreamEvent, ProviderError>> = vec![
                Ok(ChatStreamEvent::ContentDelta(reply)),
                Ok(ChatStreamEvent::Finished {
                    finish_reason: FinishReason::Stop,
                }),
            ];
            let s: ChatEventStream = Box::pin(stream::iter(items));
            Ok(s)
        })
    }
}

#[test]
fn parses_third_party_skill_md_frontmatter_and_roundtrips_formatting() {
    let raw = r#"---
name: "Rust Safety Auditor"
description: >-
  Audits Rust crates for unsafe blocks,
  panic paths, and clippy hygiene.
tags:
  - rust
  - clippy
  - security
allowed-tools: [read_file, grep]
version: 1.2.0
---

# Rust Safety Auditor

1. Check `#![forbid(unsafe_code)]`.
2. Verify error handling uses `thiserror`.
"#;
    let parsed = parse_skill_markdown("fallback-slug", raw);
    assert_eq!(parsed.name, "Rust Safety Auditor");
    assert_eq!(
        parsed.description,
        "Audits Rust crates for unsafe blocks, panic paths, and clippy hygiene."
    );
    assert_eq!(parsed.tags, vec!["rust", "clippy", "security"]);
    assert_eq!(
        parsed.extra_metadata.get("version").map(String::as_str),
        Some("1.2.0")
    );
    assert!(parsed.body.contains("Check `#![forbid(unsafe_code)]`."));

    let formatted = format_skill_markdown(
        &parsed.name,
        &parsed.description,
        &parsed.tags,
        &parsed.body,
    );
    let reparsed = parse_skill_markdown("rust-safety", &formatted);
    assert_eq!(reparsed.name, parsed.name);
    assert_eq!(reparsed.description, parsed.description);
    assert_eq!(reparsed.tags, parsed.tags);
    assert_eq!(reparsed.body, parsed.body);
}

#[test]
fn explicit_skill_mentions_and_scope_isolation_with_project_override() {
    let mentions = extract_explicit_skill_mentions(
        "Email dev@example.com then run @rust-audit and @SQL_Helper on schema.",
    );
    assert_eq!(mentions, vec!["rust-audit", "sql_helper"]);

    let p1 = ProjectId::new("proj-1");
    let p2 = ProjectId::new("proj-2");
    let skills = vec![
        SkillRecord {
            id: SkillRecord::scoped_id(&SkillScope::Global, "rust-audit"),
            slug: "rust-audit".into(),
            name: "Global Rust Audit".into(),
            description: "General Rust audit rules".into(),
            scope: SkillScope::Global,
            source_dir: String::new(),
            body: "Global audit body".into(),
            tags: vec!["rust".into(), "audit".into()],
            references: Vec::new(),
            enabled: true,
            updated_at: 1,
        },
        SkillRecord {
            id: SkillRecord::scoped_id(&SkillScope::Project(p1.clone()), "rust-audit"),
            slug: "rust-audit".into(),
            name: "Project 1 Rust Audit".into(),
            description: "Project-specific Rust audit".into(),
            scope: SkillScope::Project(p1.clone()),
            source_dir: String::new(),
            body: "Project 1 custom audit body".into(),
            tags: vec!["rust".into(), "audit".into()],
            references: vec![SkillReferenceFile {
                rel_path: "references/checklist.md".into(),
                category: SkillReferenceCategory::References,
                size_bytes: 42,
            }],
            enabled: true,
            updated_at: 2,
        },
        SkillRecord {
            id: SkillRecord::scoped_id(&SkillScope::Project(p2.clone()), "secret-p2"),
            slug: "secret-p2".into(),
            name: "Project 2 Only".into(),
            description: "Should never leak into project 1".into(),
            scope: SkillScope::Project(p2),
            source_dir: String::new(),
            body: "P2 secret instructions".into(),
            tags: vec!["secret".into(), "sql".into()],
            references: Vec::new(),
            enabled: true,
            updated_at: 3,
        },
        SkillRecord {
            id: SkillRecord::scoped_id(&SkillScope::Global, "disabled-skill"),
            slug: "disabled-skill".into(),
            name: "Disabled Skill".into(),
            description: "Must not be selected when disabled".into(),
            scope: SkillScope::Global,
            source_dir: String::new(),
            body: "Disabled".into(),
            tags: vec!["disabled".into()],
            references: Vec::new(),
            enabled: false,
            updated_at: 4,
        },
    ];

    // Inside proj-1: project skill overrides global 'rust-audit'; proj-2 skill & disabled skill excluded.
    let picked = select_skills_for_turn(
        &skills,
        Some(&p1),
        "Please @rust-audit @secret-p2 @disabled-skill this module.",
        2,
    );
    assert_eq!(picked.len(), 1);
    assert!(picked[0].explicit);
    assert_eq!(picked[0].skill.name, "Project 1 Rust Audit");

    let mut snippets = HashMap::new();
    snippets.insert(
        (
            picked[0].skill.id.as_str().to_owned(),
            "references/checklist.md".to_owned(),
        ),
        "Always check unwrap() calls.".to_owned(),
    );
    let rendered = render_skills_system_block(&picked, &snippets);
    assert!(rendered.contains("Project 1 custom audit body"));
    assert!(rendered.contains("Always check unwrap() calls."));
    assert!(!rendered.contains("P2 secret instructions"));

    // Outside proj-1 (no active project): falls back to global 'rust-audit' via auto-selection.
    let auto_picked =
        select_skills_for_turn(&skills, None, "Run a thorough rust audit on this crate", 2);
    assert_eq!(auto_picked.len(), 1);
    assert!(!auto_picked[0].explicit);
    assert_eq!(auto_picked[0].skill.name, "Global Rust Audit");
}

#[test]
fn prompt_template_extracts_variables_applies_defaults_and_reports_missing() {
    let body =
        "Analyze {{target}} using {{language|Rust}} and check {{focus|safety}} for {{target}}.";
    let specs = extract_template_variables(body);
    assert_eq!(specs.len(), 3);
    assert_eq!(specs[0].name, "target");
    assert_eq!(specs[0].default_value, None);
    assert_eq!(specs[1].name, "language");
    assert_eq!(specs[1].default_value.as_deref(), Some("Rust"));
    assert_eq!(specs[2].name, "focus");
    assert_eq!(specs[2].default_value.as_deref(), Some("safety"));

    // Missing required `target` returns typed error.
    let err = render_prompt_template(body, &HashMap::new()).unwrap_err();
    assert_eq!(
        err,
        SkillTemplateError::MissingTemplateVariables(vec!["target".to_owned()])
    );

    // Providing `target` uses defaults for `language` and `focus`.
    let mut vals = HashMap::new();
    vals.insert("target".to_owned(), "context.rs".to_owned());
    let rendered = render_prompt_template(body, &vals).unwrap();
    assert_eq!(
        rendered,
        "Analyze context.rs using Rust and check safety for context.rs."
    );
}

#[tokio::test]
async fn structured_output_rejects_invalid_and_repairs_to_valid_schema_compliant_json() {
    let schema = json!({
        "type": "object",
        "required": ["action", "confidence", "tags"],
        "additionalProperties": false,
        "properties": {
            "action": { "type": "string", "enum": ["approve", "reject", "defer"] },
            "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
            "tags": {
                "type": "array",
                "minItems": 1,
                "items": { "type": "string", "minLength": 2 }
            }
        }
    });

    // Attempt 1: invalid enum + missing required `tags` + extra field.
    // Attempt 2: valid JSON matching schema + custom domain rule.
    let provider = Arc::new(ScriptedProvider::new(vec![
        r#"{"action": "maybe", "confidence": 1.5, "extra": true}"#,
        r#"{"action": "approve", "confidence": 0.92, "tags": ["verified"]}"#,
    ]));

    let base_req = ChatRequest {
        model: ModelId::new("gemma-4-e4b"),
        messages: vec![ChatMessage::text(
            MessageRole::User,
            "Classify this change.",
        )],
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

    let domain_rule = |val: &Value| -> Vec<ValidationIssue> {
        if val.get("action").and_then(Value::as_str) == Some("approve")
            && val.get("confidence").and_then(Value::as_f64).unwrap_or(0.0) < 0.5
        {
            vec![ValidationIssue::new(
                "$.confidence",
                "approval requires confidence >= 0.5",
            )]
        } else {
            Vec::new()
        }
    };

    let outcome = execute_structured_with_repair(
        provider.as_ref(),
        base_req,
        caps,
        StructuredOutputSpec {
            name: "classification",
            schema: &schema,
            max_repair_attempts: 2,
        },
        Some(&domain_rule),
        CancellationToken::new(),
    )
    .await
    .expect("targeted repair must recover valid JSON");

    assert_eq!(outcome.attempts, 2);
    assert!(outcome.used_grammar_constraint);
    assert_eq!(outcome.repair_history.len(), 1);
    assert_eq!(outcome.value["action"], "approve");
    assert_eq!(outcome.value["confidence"], 0.92);
    assert!(validate_json_against_schema(&outcome.value, &schema).is_empty());

    let captured = provider.captured();
    assert_eq!(captured.len(), 2);
    assert!(matches!(
        captured[0].response_format,
        Some(ResponseFormat::JsonSchema { strict: true, .. })
    ));
    // Repair turn sends ONLY the targeted validation errors back.
    let repair_msg = captured[1].messages.last().unwrap().content.as_str();
    assert!(repair_msg.contains("$.action"));
    assert!(repair_msg.contains("$.tags"));
    assert!(repair_msg.contains("$.extra"));
}

#[tokio::test]
async fn structured_output_falls_back_when_grammar_unsupported_and_exhausts_bounded_retries() {
    let schema = json!({
        "type": "object",
        "required": ["ok"],
        "properties": { "ok": { "type": "boolean" } }
    });
    let provider = ScriptedProvider::new(vec!["not json", r#"{"ok": "wrong-type"}"#]);
    let base_req = ChatRequest {
        model: ModelId::new("legacy-model"),
        messages: vec![ChatMessage::text(MessageRole::User, "Check health.")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };
    let caps = ModelCapabilities {
        supports_structured_output: CapabilitySupport::Unsupported,
        ..Default::default()
    };
    let no_rule: Option<&fn(&Value) -> Vec<ValidationIssue>> = None;

    let err = execute_structured_with_repair(
        &provider,
        base_req,
        caps,
        StructuredOutputSpec {
            name: "health_check",
            schema: &schema,
            max_repair_attempts: 1,
        },
        no_rule,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();

    match err {
        StructuredOutputError::ValidationExhausted {
            attempts,
            last_issues,
            repair_history,
            ..
        } => {
            assert_eq!(attempts, 2);
            assert_eq!(repair_history.len(), 2);
            assert!(last_issues.iter().any(|i| i.path == "$.ok"));
        }
        other => panic!("expected ValidationExhausted, got {other:?}"),
    }

    let captured = provider.captured();
    assert!(
        captured[0].response_format.is_none(),
        "must omit response_format when model reports Unsupported"
    );
    assert!(
        captured[0].messages[0]
            .content
            .contains("Respond ONLY with valid JSON"),
        "fallback prompt instruction must be injected when grammar constraint is unsupported"
    );
}
