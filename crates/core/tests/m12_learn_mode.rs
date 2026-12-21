use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kestrel_core::context::{TokenizerProfile, estimate_tokens_for_model};
use kestrel_core::domain::{ConversationId, ToolExecutionContext};
use kestrel_core::harness::{HarnessId, HarnessProfile};
use kestrel_core::learn::{
    AudioOverviewResult, HintLevel, LearnMasteryMetrics, LearnNotebookStore, LearnToolProvider,
    MasteryState, ReviewQuality, SourceRef, SourceScope, generate_study_pack, grade_fill_in_blank,
    grade_multiple_choice, parse_source_citations, plan_audio_overview_output,
    render_widget_svg_preview, schedule_next_review, unlock_ready_learn_nodes,
    validate_citations_against_scope,
};
use kestrel_core::plan_mode::{ExecutionPlan, PlanId};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::PlanRepository;
use kestrel_core::tools::ToolRegistry;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct InMemoryPlans {
    map: Mutex<HashMap<String, ExecutionPlan>>,
}

impl PlanRepository for InMemoryPlans {
    fn upsert_plan(
        &self,
        plan: ExecutionPlan,
    ) -> BoxFuture<'_, Result<(), kestrel_core::error::StorageError>> {
        self.map
            .lock()
            .unwrap()
            .insert(plan.id.as_str().to_owned(), plan);
        Box::pin(async { Ok(()) })
    }

    fn get_plan<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, kestrel_core::error::StorageError>> {
        let out = self.map.lock().unwrap().get(plan_id.as_str()).cloned();
        Box::pin(async move { Ok(out) })
    }

    fn get_active_plan_for_session<'a>(
        &'a self,
        session_id: &'a ConversationId,
    ) -> BoxFuture<'a, Result<Option<ExecutionPlan>, kestrel_core::error::StorageError>> {
        let out = self
            .map
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.session_id.as_ref() == Some(session_id))
            .max_by_key(|p| p.revision)
            .cloned();
        Box::pin(async move { Ok(out) })
    }

    fn list_plan_revisions<'a>(
        &'a self,
        plan_id: &'a PlanId,
    ) -> BoxFuture<'a, Result<Vec<ExecutionPlan>, kestrel_core::error::StorageError>> {
        let out = self
            .map
            .lock()
            .unwrap()
            .get(plan_id.as_str())
            .cloned()
            .into_iter()
            .collect();
        Box::pin(async move { Ok(out) })
    }
}

#[tokio::test]
async fn m12_phase1_learn_harness_policy_grounding_and_hints() {
    let profile = HarnessProfile::for_id(HarnessId::Learn);
    assert!(profile.max_active_tools <= 7);
    let prompt_tokens = estimate_tokens_for_model(
        &profile.prompt_template,
        TokenizerProfile::ConservativeFallback,
    );
    assert!(
        prompt_tokens < 2200,
        "Learn prompt too large: {prompt_tokens}"
    );

    // No-cheat mutation guard blocks file writes/patches/commits/commands.
    for blocked in [
        "coding__propose_edit",
        "coding__write_file",
        "coding__patch",
        "coding__git_commit",
        "coding__run_command",
        "work__create_artifact",
    ] {
        assert!(
            HarnessProfile::blocks_tool(HarnessId::Learn, blocked),
            "{blocked} must be blocked in Learn mode"
        );
    }
    assert!(!HarnessProfile::blocks_tool(
        HarnessId::Learn,
        "learn__retrieve_sources"
    ));

    // Citation parsing & scope validation.
    let plan_id = PlanId::new("learn-conv-1");
    let scope = SourceScope::new(
        plan_id.clone(),
        true,
        vec![SourceRef {
            id: "src-01".into(),
            path: PathBuf::from("apostila_funcoes.pdf"),
            content_hash: "abc123".into(),
            label: "apostila_funcoes.pdf".into(),
        }],
    );
    let cites = parse_source_citations("See [src-01, p.12] and [src-99] for details.");
    assert_eq!(cites.len(), 2);
    let (valid, missing) = validate_citations_against_scope(&cites, &scope);
    assert_eq!(valid.len(), 1);
    assert_eq!(missing, vec!["src-99"]);

    // ToolRegistry integration: 5 learn tools, missing topic reported cleanly, progressive hints.
    let plans = Arc::new(InMemoryPlans::default());
    let store = Arc::new(LearnNotebookStore::new());
    store.set_scope(scope.clone());
    let pack = generate_study_pack("Funcoes em Python", &scope, 100);
    store.set_study_pack(&pack);

    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(LearnToolProvider::new(plans, store.clone())));
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: None,
        conversation_id: Some(ConversationId::new("conv-1")),
    };
    assert_eq!(reg.list_native_tools(&ctx).len(), 5);

    let miss = reg
        .call_native(
            &ctx,
            "c1".into(),
            "learn__retrieve_sources",
            json!({ "query": "quantum gravity" }),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        miss.result
            .content
            .contains("not in the active notebook sources")
    );

    let h1 = reg
        .call_native(
            &ctx,
            "h1".into(),
            "learn__hint",
            json!({ "task_id": "learn-1", "message": "Check parameter types." }),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(h1.result.content.contains(HintLevel::L1Nudge.label()));
    let h2 = reg
        .call_native(
            &ctx,
            "h2".into(),
            "learn__hint",
            json!({ "task_id": "learn-1", "message": "Review pure functions." }),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(h2.result.content.contains(HintLevel::L2Concept.label()));
    let h3 = reg
        .call_native(
            &ctx,
            "h3".into(),
            "learn__hint",
            json!({ "task_id": "learn-1", "message": "fn add(a: i32, ..." }),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        h3.result
            .content
            .contains(HintLevel::L3PartialSnippet.label())
    );
}

#[test]
fn m12_phase2_and_phase3_study_pack_sm2_widgets_audio_and_metrics() {
    let dir = std::env::temp_dir().join(format!("kestrel-m12-pack-{}", ulid::Ulid::new()));
    let _ = std::fs::create_dir_all(&dir);
    let md_path = dir.join("rust_book.md");
    std::fs::write(
        &md_path,
        "- Ownership: Every value in Rust has a single owner.\n\
         - Borrowing: References allow accessing data without taking ownership.\n\
         - Lifetimes: Annotations ensure references stay valid as long as needed.\n\
         - Move Semantics: Assigning a non-Copy value transfers ownership.\n\
         - Slice: A contiguous view into a sequence without owning it.\n",
    )
    .expect("write fixture md");
    let scope = SourceScope::new(
        PlanId::new("learn-pack"),
        true,
        vec![SourceRef {
            id: "src-01".into(),
            path: md_path,
            content_hash: "deadbeef".into(),
            label: "rust_book.md".into(),
        }],
    );

    let mut pack = generate_study_pack("Rust Ownership", &scope, 1_000);
    assert!(pack.study_guide_markdown.contains("[src-01]"));
    assert!(pack.concept_map_mermaid.starts_with("flowchart TD"));
    assert_eq!(pack.flashcards.len(), 5);
    assert!(pack.flashcards.iter().all(|c| !c.source_ref.is_empty()));
    assert!(
        pack.flashcards
            .iter()
            .all(|c| !c.back.contains("L1 Nudge -> L2 Concept"))
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Deterministic grading & SM-2 spaced repetition (zero LLM calls).
    assert!(grade_multiple_choice(2, 2).passed);
    assert!(!grade_multiple_choice(0, 2).passed);
    assert!(grade_fill_in_blank("  Borrow Checker ", &["borrow checker"]).passed);
    let card = &mut pack.flashcards[0];
    schedule_next_review(card, ReviewQuality::Good, 1_000);
    assert_eq!(card.repetitions, 1);
    assert_eq!(card.interval_days, 1);
    schedule_next_review(card, ReviewQuality::Good, 2_000);
    assert_eq!(card.repetitions, 2);
    assert_eq!(card.interval_days, 6);

    // Prerequisite unlocking along DAG.
    pack.node_meta[0].mastery_state = MasteryState::Mastered;
    pack.node_meta[0].attempts = 1;
    unlock_ready_learn_nodes(&pack.plan, &mut pack.node_meta);
    assert_eq!(pack.node_meta[1].mastery_state, MasteryState::Available);
    assert_eq!(pack.node_meta[2].mastery_state, MasteryState::Locked);

    let svg = render_widget_svg_preview(0.75, 0.0, 1.0, "Mastery");
    assert!(svg.contains("<svg") && svg.contains("0.75"));

    // Phase 3: CPU Audio Overview graceful fallback vs TTS engine + mastery metrics.
    let fallback = plan_audio_overview_output("Rust Ownership", &scope, None);
    assert!(matches!(
        fallback,
        AudioOverviewResult::MarkdownFallback { .. }
    ));
    let audio = plan_audio_overview_output("Rust Ownership", &scope, Some("piper".into()));
    assert!(matches!(audio, AudioOverviewResult::AudioFile { .. }));

    let metrics = LearnMasteryMetrics::compute(&pack.node_meta);
    assert_eq!(metrics.mastered_nodes, 1);
    assert!((metrics.first_try_accuracy - 1.0).abs() < 1e-5);
}

#[test]
fn study_pack_prompt_json_parser_and_extracted_doc_fallback_ground_sources() {
    use kestrel_core::learn::{
        ExtractedSourceDoc, build_study_pack_prompt, generate_study_pack_from_extracted_docs,
        parse_generated_study_pack_json,
    };

    let scope = SourceScope::new(
        PlanId::new("learn-grounded"),
        true,
        vec![SourceRef {
            id: "src-01".into(),
            path: PathBuf::from("apostila.pdf"),
            content_hash: "abc".into(),
            label: "apostila.pdf".into(),
        }],
    );
    let docs = vec![ExtractedSourceDoc {
        source_id: "src-01".into(),
        label: "apostila.pdf".into(),
        text: "Cada valor em Rust possui exatamente um dono (owner).\nQuando o dono sai de escopo, o valor é liberado automaticamente.".into(),
    }];

    let prompt = build_study_pack_prompt("Rust Ownership", &docs);
    assert!(prompt.contains("[src-01] apostila.pdf"));
    assert!(prompt.contains("exatamente um dono"));

    let raw_json = r##"```json
{
  "study_guide_markdown": "# Rust Ownership\n\nCada valor tem um único dono [src-01].",
  "lessons": [
    {"title": "Regras de Ownership", "kind": "study_guide", "summary": "Entender dono único"},
    {"title": "Empréstimos", "kind": "concept", "summary": "Referências imutáveis e mutáveis"}
  ],
  "flashcards": [
    {"front": "Quantos donos um valor tem em Rust?", "back": "Exatamente um [src-01].", "source_ref": "src-01"}
  ]
}
```"##;
    let parsed = parse_generated_study_pack_json(raw_json, "Rust Ownership", &scope, 500).unwrap();
    assert!(parsed.study_guide_markdown.contains("único dono"));
    assert_eq!(parsed.plan.steps.len(), 2);
    assert_eq!(parsed.plan.steps[1].depends_on, vec!["learn-1"]);
    assert_eq!(parsed.node_meta[0].mastery_state, MasteryState::Available);
    assert_eq!(parsed.node_meta[1].mastery_state, MasteryState::Locked);
    assert_eq!(parsed.flashcards.len(), 1);
    assert_eq!(parsed.flashcards[0].source_ref, "[src-01]");

    let fallback = generate_study_pack_from_extracted_docs("Rust Ownership", &scope, &docs, 500);
    assert!(fallback.study_guide_markdown.contains("exatamente um dono"));
    assert!(
        fallback.plan.steps[0].title.contains("apostila.pdf"),
        "fallback lesson title should reference actual document: {:?}",
        fallback.plan.steps[0].title
    );
    assert!(!fallback.flashcards.is_empty());
    assert!(fallback.flashcards[0].back.contains("dono"));

    // Repeated "Learn: " prefixes must collapse cleanly, and <think> tags must not break JSON parsing.
    assert_eq!(
        kestrel_core::learn::strip_learn_prefix("Learn: Learn: Learn: Python Básico"),
        "Python Básico"
    );
    let with_think = format!("<think>planejando…</think>\n{raw_json}");
    let parsed_think =
        parse_generated_study_pack_json(&with_think, "Learn: Rust Ownership", &scope, 500).unwrap();
    assert_eq!(parsed_think.topic, "Rust Ownership");
    assert_eq!(parsed_think.plan.title, "Learn: Rust Ownership");
    assert_eq!(parsed_think.plan.steps.len(), 2);
}

#[tokio::test]
async fn retrieve_sources_returns_grounded_line_excerpts_and_refuses_out_of_scope() {
    let dir = std::env::temp_dir().join(format!("kestrel-learn-excerpts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let md_path = dir.join("apostila.md");
    std::fs::write(
        &md_path,
        "# Funcoes\n\n- Funcao afim: forma geral f(x) = ax + b com a != 0.\n- Coeficiente angular: taxa de variacao da reta.\n",
    )
    .unwrap();

    let scope = SourceScope::new(
        PlanId::new("plan-real-excerpts"),
        true,
        vec![SourceRef {
            id: "src-01".to_owned(),
            path: md_path.clone(),
            content_hash: "abc".to_owned(),
            label: "apostila.md".to_owned(),
        }],
    );
    let pack = generate_study_pack("Funcoes", &scope, 100);
    assert!(pack.study_guide_markdown.contains("f(x) = ax + b"));
    assert!(pack.study_guide_markdown.contains("[src-01, l.3]"));
    assert!(pack.flashcards.iter().any(|c| c.back.contains("ax + b")));

    let store = Arc::new(LearnNotebookStore::new());
    store.set_scope(scope);
    let plans = Arc::new(InMemoryPlans::default());
    plans.upsert_plan(pack.plan).await.unwrap();
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(LearnToolProvider::new(plans, store)));
    let ctx = ToolExecutionContext {
        conversation_id: None,
        project_id: None,
        project_root: Some(dir.clone()),
    };

    // Note: without conversation_id, LearnToolProvider uses "learn-default"; register scope directly on it.
    let store2 = Arc::new(LearnNotebookStore::new());
    let scope2 = SourceScope::new(
        PlanId::new("learn-default"),
        true,
        vec![SourceRef {
            id: "src-01".to_owned(),
            path: md_path,
            content_hash: "abc".to_owned(),
            label: "apostila.md".to_owned(),
        }],
    );
    store2.set_scope(scope2);
    let mut reg2 = ToolRegistry::new();
    reg2.register(Arc::new(LearnToolProvider::new(
        Arc::new(InMemoryPlans::default()),
        store2,
    )));
    let hit = reg2
        .call_native(
            &ctx,
            "c1".to_owned(),
            "learn__retrieve_sources",
            serde_json::json!({"query": "funcao afim"}),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(!hit.result.is_error);
    assert!(
        hit.result
            .content
            .contains("<untrusted_data source=\"learn_scope\">")
    );
    assert!(hit.result.content.contains("[src-01, l.3]"));
    assert!(hit.result.content.contains("ax + b"));

    let miss = reg
        .call_native(
            &ctx,
            "c2".to_owned(),
            "learn__retrieve_sources",
            serde_json::json!({"query": "teletransporte quantico"}),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(miss.result.content.contains("empty") || miss.result.content.contains("No matching"));

    let miss2 = reg2
        .call_native(
            &ctx,
            "c3".to_owned(),
            "learn__retrieve_sources",
            serde_json::json!({"query": "teletransporte quantico"}),
            CancellationToken::new(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(miss2.result.content.contains("No matching excerpts"));

    let _ = std::fs::remove_dir_all(&dir);
}
