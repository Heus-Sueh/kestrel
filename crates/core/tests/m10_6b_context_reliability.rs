//! M10.6b — Context Reliability & Prompt Cache Efficiency verification suite:
//! - Tokenizer-Aware Token Counting & Upfront Output Token Reservation
//! - Prompt Cache-Aware Prefix Stability (deterministic tool ordering + immutable system prefix)
//! - Context-Aware Tool Output Limits (head + tail UTF-8 preservation)
//! - Adaptive Attachment Ingestion (Direct, Extracted, Chunked Selective Retrieval, Summary)
//! - Context Overflow Detection & Automatic Recovery (including Goal Contract preservation)
//! - Deterministic Context Quality Metrics & A/B evaluation

use kestrel_core::context::{
    AttachmentIngestionStrategy, ContextBudgetConfig, TokenizerProfile, assemble_context_adaptive,
    bound_tool_output_for_budget, estimate_tokens_for_model, evaluate_context_quality,
    ingest_document_adaptively, is_context_overflow_error, sort_tools_deterministically,
};
use kestrel_core::domain::{
    ChatMessage, McpServerId, MessageRole, ProjectChunkHit, ProjectFileId, ToolDefinition,
};
use kestrel_core::goal_integrity::{GoalContract, GoalScope, SuccessCriterion};
use serde_json::json;

fn make_tool(name: &str) -> ToolDefinition {
    ToolDefinition {
        server_id: McpServerId::new("coding"),
        server_name: "Coding Agent".to_owned(),
        name: name.to_owned(),
        qualified_name: format!("coding__{name}"),
        description: format!("Tool {name} description"),
        input_schema: json!({"type": "object", "properties": {}}),
    }
}

#[test]
fn tokenizer_aware_counting_and_upfront_output_reservation() {
    assert_eq!(
        TokenizerProfile::for_model_id("Gemma-4-E4B-it-GGUF"),
        TokenizerProfile::GemmaSentencePiece
    );
    assert_eq!(
        TokenizerProfile::for_model_id("Llama-3.3-70B-Instruct"),
        TokenizerProfile::LlamaBpe
    );
    assert_eq!(
        TokenizerProfile::for_model_id("Qwen2.5-Coder-7B"),
        TokenizerProfile::QwenBpe
    );
    assert_eq!(
        TokenizerProfile::for_model_id("gpt-4o-mini"),
        TokenizerProfile::OpenAiCl100k
    );
    assert_eq!(
        TokenizerProfile::for_model_id("custom-local-model"),
        TokenizerProfile::ConservativeFallback
    );

    // Code-heavy JSON/Rust text counts denser tokens than plain English prose of equal char length.
    let prose = "The quick brown fox jumps over the lazy dog in a peaceful meadow every morning";
    let dense_code = "{\"a\":[1,2,3],\"b\":{\"c\":true,\"d\":null},\"fn\":\"x=>x+1\",\"k\":\"v\"}";
    let prose_toks = estimate_tokens_for_model(prose, TokenizerProfile::GemmaSentencePiece);
    let code_toks = estimate_tokens_for_model(dense_code, TokenizerProfile::GemmaSentencePiece);
    assert!(
        code_toks >= prose_toks,
        "code/punctuation-dense text ({code_toks}) should not undercount vs prose ({prose_toks})"
    );

    // Upfront Output Token Reservation clamps safely to at most half the context window.
    let small_cfg = ContextBudgetConfig::for_context_length(Some(2048), None);
    assert_eq!(small_cfg.output_reserve_tokens, 512);
    assert_eq!(small_cfg.input_budget_tokens(), 1536);

    let capped_cfg = ContextBudgetConfig::for_context_length(Some(4096), Some(9999));
    assert_eq!(capped_cfg.output_reserve_tokens, 2048);
    assert_eq!(capped_cfg.input_budget_tokens(), 2048);
}

#[test]
fn prompt_cache_prefix_stays_stable_when_rag_changes_and_tools_sort_deterministically() {
    let mut tools_a = vec![
        make_tool("run_command"),
        make_tool("read_file"),
        make_tool("propose_edit"),
    ];
    let mut tools_b = vec![
        make_tool("propose_edit"),
        make_tool("run_command"),
        make_tool("read_file"),
    ];
    sort_tools_deterministically(&mut tools_a);
    sort_tools_deterministically(&mut tools_b);
    assert_eq!(tools_a, tools_b);
    assert_eq!(tools_a[0].name, "propose_edit");
    assert_eq!(tools_a[1].name, "read_file");
    assert_eq!(tools_a[2].name, "run_command");

    let system_prompt = "You are Kestrel. Never break public APIs.";
    let cfg = ContextBudgetConfig::for_context_length(Some(8192), Some(1024))
        .with_model_id("Gemma-4-E4B-it-GGUF");

    let chunk_turn_1 = vec![ProjectChunkHit {
        file_id: ProjectFileId::new("f1"),
        filename: "auth.rs".to_owned(),
        sha256: "sha1".to_owned(),
        chunk_index: 0,
        content: "pub fn verify_token() { /* turn 1 excerpt */ }".to_owned(),
    }];
    let chunk_turn_2 = vec![ProjectChunkHit {
        file_id: ProjectFileId::new("f2"),
        filename: "db.rs".to_owned(),
        sha256: "sha2".to_owned(),
        chunk_index: 0,
        content: "pub fn open_pool() { /* turn 2 different excerpt */ }".to_owned(),
    }];

    let (msgs_1, rep_1) = assemble_context_adaptive(
        vec![
            ChatMessage::text(MessageRole::System, system_prompt),
            ChatMessage::text(MessageRole::User, "Check auth"),
        ],
        &chunk_turn_1,
        &tools_a,
        "Check auth",
        &cfg,
    );
    let (msgs_2, rep_2) = assemble_context_adaptive(
        vec![
            ChatMessage::text(MessageRole::System, system_prompt),
            ChatMessage::text(MessageRole::User, "Check db"),
        ],
        &chunk_turn_2,
        &tools_b,
        "Check db",
        &cfg,
    );

    // Crucial KV-cache + Qwen3 template invariant:
    // - Exactly ONE system message at index 0 (Qwen3 rejects system messages at index >= 1).
    // - Both turns begin with the exact unmodified `system_prompt` prefix (preserving KV-cache
    //   token prefix reuse) and produce the exact same `prefix_fingerprint`.
    assert_eq!(msgs_1[0].role, MessageRole::System);
    assert_eq!(msgs_2[0].role, MessageRole::System);
    assert!(
        msgs_1[1..].iter().all(|m| m.role != MessageRole::System)
            && msgs_2[1..].iter().all(|m| m.role != MessageRole::System),
        "all system instructions must be consolidated at index 0"
    );
    assert!(msgs_1[0].content.starts_with(system_prompt));
    assert!(msgs_2[0].content.starts_with(system_prompt));
    assert!(rep_1.quality.prefix_cache_stable);
    assert!(rep_2.quality.prefix_cache_stable);
    assert_eq!(
        rep_1.quality.prefix_fingerprint,
        rep_2.quality.prefix_fingerprint
    );
    // Volatile RAG is appended after the stable prefix inside the single system message.
    assert!(msgs_1[0].content.contains("auth.rs"));
    assert!(msgs_2[0].content.contains("db.rs"));
    assert_eq!(msgs_1[1].role, MessageRole::User);
    assert_eq!(msgs_2[1].role, MessageRole::User);
}

#[test]
fn context_aware_tool_output_bounds_preserve_head_and_tail_errors() {
    let mut huge_log = String::from("HEADER: cargo test -p kestrel-core\n");
    for i in 0..400 {
        huge_log.push_str(&format!(
            "running verbose diagnostic line {i}: ok ok ok ok ok ok ok ok\n"
        ));
    }
    huge_log.push_str("TAIL_ERROR: assertion failed at src/auth.rs:42 (TokenExpired)\n");

    let (bounded, was_bounded) =
        bound_tool_output_for_budget(&huge_log, 2048, TokenizerProfile::GemmaSentencePiece);
    assert!(was_bounded);
    assert!(bounded.len() < huge_log.len());
    assert!(bounded.contains("HEADER: cargo test -p kestrel-core"));
    assert!(bounded.contains("TAIL_ERROR: assertion failed at src/auth.rs:42"));
    assert!(bounded.contains("truncated"));
}

#[test]
fn adaptive_attachment_ingestion_selects_strategy_by_size_and_budget() {
    let profile = TokenizerProfile::GemmaSentencePiece;

    // 1. Small file -> DirectInclusion
    let small =
        ingest_document_adaptively("README.md", "Short readme text.", "readme", 4096, profile);
    assert_eq!(small.strategy, AttachmentIngestionStrategy::DirectInclusion);

    // 2. Medium file -> ExtractedText
    let medium_text = "Medium line of architectural notes about Kestrel.\n".repeat(75);
    let medium = ingest_document_adaptively("notes.md", &medium_text, "notes", 4096, profile);
    assert_eq!(medium.strategy, AttachmentIngestionStrategy::ExtractedText);

    // 3. Large file with specific query -> ChunkedSelectiveRetrieval picking the matching chunk
    let mut large_doc = String::new();
    for i in 0..18 {
        large_doc.push_str(
            &format!(
                "Section {i}: Routine operational background filler repeated to exceed budget.\n"
            )
            .repeat(5),
        );
    }
    large_doc.push_str(
        "\nSection 99: JWT_CLOCK_SKEW_TOLERANCE must remain capped at 30 seconds for all tokens.\n",
    );
    let chunked = ingest_document_adaptively(
        "security_spec.md",
        &large_doc,
        "What is the JWT_CLOCK_SKEW_TOLERANCE cap?",
        4096,
        profile,
    );
    assert_eq!(
        chunked.strategy,
        AttachmentIngestionStrategy::ChunkedSelectiveRetrieval
    );
    assert!(chunked.content.contains("JWT_CLOCK_SKEW_TOLERANCE"));
    assert!(chunked.selected_chunks < chunked.total_chunks);

    // 4. Very tight budget / zero overlap -> SummaryOnly
    let summary = ingest_document_adaptively("security_spec.md", &large_doc, "", 256, profile);
    assert_eq!(summary.strategy, AttachmentIngestionStrategy::SummaryOnly);
    assert!(
        summary
            .content
            .contains("Document summary for 'security_spec.md'")
    );
}

#[test]
fn overflow_detection_and_recovery_compaction_preserves_anchored_goal_contract() {
    for err in [
        "HTTP 400: request exceeds the available context size (n_ctx = 8192)",
        "OpenAI error: context_length_exceeded: maximum context length is 16384 tokens",
        "prompt is too long: 21000 tokens > 16384 maximum",
        "exceed_context_size_error",
    ] {
        assert!(
            is_context_overflow_error(err),
            "expected overflow detection for: {err}"
        );
    }
    assert!(!is_context_overflow_error(
        "connection refused on localhost:13305"
    ));

    let goal = GoalContract::new(
        None,
        None,
        "Enforce bounded 30s JWT clock skew without changing verify_token signature".to_owned(),
        GoalScope::default(),
        vec!["Zero database schema changes".to_owned()],
        vec![SuccessCriterion {
            id: "c1".to_owned(),
            description: "cargo test passes".to_owned(),
            mandatory: true,
            satisfied: false,
            evidence: None,
        }],
        false,
    );
    let goal_anchor = goal.render_anchor_block();

    // Build an oversized 20-turn thread that triggers aggressive compaction during recovery.
    let mut raw_messages = vec![ChatMessage::text(MessageRole::System, goal_anchor)];
    for i in 0..16 {
        raw_messages.push(ChatMessage::text(
            MessageRole::User,
            format!(
                "Earlier question {i}: {}",
                "verbose context text ".repeat(35)
            ),
        ));
        raw_messages.push(ChatMessage::text(
            MessageRole::Assistant,
            format!("Earlier answer {i}: {}", "detailed explanation ".repeat(35)),
        ));
    }
    raw_messages.push(ChatMessage::text(
        MessageRole::User,
        "Proceed with the verify_token fix now.",
    ));

    let base_cfg = ContextBudgetConfig::for_context_length(Some(4096), Some(512))
        .with_model_id("Gemma-4-E4B-it-GGUF");
    let recovery_cfg = base_cfg.compacted_for_recovery(1);
    assert!(recovery_cfg.max_context_tokens < base_cfg.max_context_tokens);
    assert!(recovery_cfg.recent_verbatim_messages < base_cfg.recent_verbatim_messages);

    let (compacted, report) = assemble_context_adaptive(
        raw_messages,
        &[],
        &[],
        "Proceed with the verify_token fix now.",
        &recovery_cfg,
    );

    let critical_facts = vec![goal.objective.clone(), goal.constraints[0].clone()];
    let quality = evaluate_context_quality(
        &compacted,
        &critical_facts,
        6000,
        report.estimated_prompt_tokens,
        report.quality.prefix_cache_stable,
        report.quality.prefix_fingerprint,
        report.category_tokens.output_reserve,
    );

    assert_eq!(quality.goal_facts_preserved_pct, 100);
    assert!(quality.pinned_constraints_preserved);
    assert!(quality.compression_ratio_pct < 65);
    assert!(
        report.estimated_prompt_tokens <= report.budget_tokens,
        "recovered prompt ({}) must fit inside compacted input budget ({})",
        report.estimated_prompt_tokens,
        report.budget_tokens
    );
}
