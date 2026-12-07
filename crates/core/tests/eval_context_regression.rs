//! Deterministic Evaluation & Regression Suite for the Context Engine & Project RAG (M8).
//!
//! Compares concrete configurations head-to-head on small-model context windows (1024–2048 tokens)
//! so regressions in token budgeting, fact recall, RAG deduplication, adaptive profiles, or
//! observability tracing fail CI deterministically without relying on non-deterministic LLM output:
//!
//! - **Baseline (No Optimizations):** naive tail-keep truncation, no tool pruning, no compression, no RAG.
//! - **Context Engine:** dynamic budget + tool output pruning + selective history retrieval + compression.
//! - **Context Engine + Project RAG:** adds deduplicated project knowledge chunks + adaptive profile tuning.

use kestrel_core::context::{
    ContextBudgetConfig, ContextItemDisposition, ContextTaskProfile, assemble_context,
    assemble_context_adaptive, estimate_message_tokens,
};
use kestrel_core::domain::{
    ChatMessage, McpServerId, MessageRole, ProjectChunkHit, ProjectFileId, ToolDefinition,
};

/// Naive baseline representing "no context engine": keeps system message and drops oldest turns
/// until estimated prompt tokens fit within `budget_tokens`, with no pruning, retrieval, or RAG.
fn naive_baseline_truncate(messages: &[ChatMessage], budget_tokens: usize) -> Vec<ChatMessage> {
    let mut system = Vec::new();
    let mut rest = Vec::new();
    for m in messages {
        if m.role == MessageRole::System && rest.is_empty() {
            system.push(m.clone());
        } else {
            rest.push(m.clone());
        }
    }
    let sys_tokens: usize = system.iter().map(estimate_message_tokens).sum();
    let mut kept_rev = Vec::new();
    let mut used = sys_tokens;
    for msg in rest.into_iter().rev() {
        let cost = estimate_message_tokens(&msg);
        if used + cost <= budget_tokens || kept_rev.is_empty() {
            used += cost;
            kept_rev.push(msg);
        } else {
            break;
        }
    }
    kept_rev.reverse();
    system.extend(kept_rev);
    system
}

fn contains_fact(messages: &[ChatMessage], needle: &str) -> bool {
    messages.iter().any(|m| m.content.contains(needle))
}

fn sample_tool(name: &str, desc: &str) -> ToolDefinition {
    ToolDefinition {
        server_id: McpServerId::new("mcp-local"),
        server_name: "local".into(),
        name: name.into(),
        qualified_name: format!("local__{name}"),
        description: desc.into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace relative path" },
                "pattern": { "type": "string", "description": "Regex or symbol filter" }
            },
            "required": ["path"]
        }),
    }
}

#[test]
fn eval_ab_long_thread_fact_recall_and_tool_pruning_beats_naive_baseline() {
    let mut messages = vec![ChatMessage::text(
        MessageRole::System,
        "You are a precise systems architect assisting on a small local model.",
    )];
    // Early critical facts that naive truncation drops once the thread grows.
    messages.push(ChatMessage::text(
        MessageRole::User,
        "Record our production security invariants: encryption_key_rotation_days=14 and target_port=9443.",
    ));
    messages.push(ChatMessage::text(
        MessageRole::Assistant,
        "Recorded invariants: encryption_key_rotation_days=14, target_port=9443.",
    ));
    // Giant historical tool dump that bloats naive windows.
    messages.push(ChatMessage::text(
        MessageRole::Tool,
        format!(
            "verbose_debug_trace:\n{}",
            "noise_line_without_signal_0123456789 ".repeat(110)
        ),
    ));
    // 14 intermediate chatter turns pushing early facts out of a naive 1024-token budget.
    for i in 0..14 {
        messages.push(ChatMessage::text(
            MessageRole::User,
            format!(
                "Chatter turn {i}: reviewing minor UI spacing, hover states, and button padding details."
            ),
        ));
        messages.push(ChatMessage::text(
            MessageRole::Assistant,
            format!(
                "Noted turn {i}: UI spacing tokens adjusted cleanly without touching backend ports."
            ),
        ));
    }
    let query =
        "Remind me what we decided earlier for encryption_key_rotation_days and target_port?";
    messages.push(ChatMessage::text(MessageRole::User, query));

    let cfg = ContextBudgetConfig::for_context_length(Some(1024), Some(256));
    let baseline = naive_baseline_truncate(&messages, cfg.input_budget_tokens());
    let (optimized, report) = assemble_context(messages.clone(), &[], query, &cfg);

    let baseline_recall = usize::from(contains_fact(&baseline, "encryption_key_rotation_days=14"))
        + usize::from(contains_fact(&baseline, "target_port=9443"));
    let optimized_recall =
        usize::from(contains_fact(&optimized, "encryption_key_rotation_days=14"))
            + usize::from(contains_fact(&optimized, "target_port=9443"));

    assert_eq!(
        baseline_recall, 0,
        "naive baseline should lose early invariants on a 1024-token window"
    );
    assert_eq!(
        optimized_recall, 2,
        "Context Engine must recover both critical facts via selective history retrieval"
    );
    assert!(
        report.pruned_tool_messages >= 1,
        "oversized historical tool output must be pruned"
    );
    assert!(
        report.compressed_messages > 0,
        "intermediate turns should be compressed into a concise summary"
    );
    assert!(
        report.estimated_prompt_tokens <= report.budget_tokens,
        "assembled prompt ({}) must respect budget ({})",
        report.estimated_prompt_tokens,
        report.budget_tokens
    );
}

#[test]
fn eval_ab_project_rag_and_deduplication_improves_domain_recall() {
    let query = "What is the exact WAL checkpoint interval and cache policy in our architecture?";
    let messages = vec![
        ChatMessage::text(MessageRole::System, "Answer strictly from project docs."),
        ChatMessage::text(MessageRole::User, query),
    ];
    let rag_chunks = vec![
        ProjectChunkHit {
            file_id: ProjectFileId::new("f-arch"),
            filename: "architecture.md".into(),
            chunk_index: 0,
            content: "Storage uses SQLite WAL mode with wal_checkpoint_interval_secs=30 and cache_policy=lru_256mb.".into(),
            sha256: "sha-arch-1".into(),
        },
        // Intentional near-duplicate (extra whitespace / different casing) to verify prompt deduplication.
        ProjectChunkHit {
            file_id: ProjectFileId::new("f-arch-copy"),
            filename: "architecture-copy.md".into(),
            chunk_index: 0,
            content: "Storage uses SQLite WAL mode with   wal_checkpoint_interval_secs=30 and CACHE_POLICY=lru_256mb.".into(),
            sha256: "sha-arch-2".into(),
        },
    ];

    let cfg = ContextBudgetConfig::for_context_length(Some(2048), Some(512));
    let (without_rag, _) = assemble_context(messages.clone(), &[], query, &cfg);
    let (with_rag, report) = assemble_context(messages, &rag_chunks, query, &cfg);

    assert!(!contains_fact(
        &without_rag,
        "wal_checkpoint_interval_secs=30"
    ));
    assert!(contains_fact(&with_rag, "wal_checkpoint_interval_secs=30"));
    assert!(contains_fact(&with_rag, "cache_policy=lru_256mb"));
    assert_eq!(report.injected_rag_chunks, 1);
    assert_eq!(report.deduplicated_chunks, 1);
    assert_eq!(report.profile, ContextTaskProfile::RagFocused);
    assert!(
        report
            .trace
            .iter()
            .any(|t| t.disposition == ContextItemDisposition::Included && t.category == "rag"),
        "included RAG chunk must appear in observability trace"
    );
    assert!(
        report
            .trace
            .iter()
            .any(|t| t.disposition == ContextItemDisposition::Deduplicated),
        "deduplicated RAG chunk must appear in observability trace"
    );
}

#[test]
fn eval_adaptive_context_management_profiles_and_observability_accounting() {
    let base_cfg = ContextBudgetConfig::for_context_length(Some(2048), Some(256));
    let tools = vec![
        sample_tool("read_file", "Read a UTF-8 file from workspace"),
        sample_tool("grep_search", "Search source files by regex"),
        sample_tool("run_tests", "Execute targeted cargo test suite"),
    ];
    let rag_chunks = vec![ProjectChunkHit {
        file_id: ProjectFileId::new("f-spec"),
        filename: "spec.md".into(),
        chunk_index: 0,
        content: "All tool invocations require explicit approval before side effects.".into(),
        sha256: "sha-spec-1".into(),
    }];

    // Scenario A: ToolHeavy reserves tool-schema budget & raises output reserve.
    // Place the 520-char historical tool output outside the recent verbatim tail (4) so it triggers
    // ToolHeavy's tightened 420-char pruning threshold (whereas default 600-char would keep it verbatim).
    let tool_messages = vec![
        ChatMessage::text(MessageRole::System, "You are a coding assistant."),
        ChatMessage::text(MessageRole::Tool, "x".repeat(520)),
        ChatMessage::text(MessageRole::User, "Check crate layout."),
        ChatMessage::text(MessageRole::Assistant, "Crate layout verified."),
        ChatMessage::text(MessageRole::User, "Check feature flags."),
        ChatMessage::text(MessageRole::Assistant, "Feature flags clean."),
        ChatMessage::text(MessageRole::User, "Inspect Cargo.toml and run unit tests."),
    ];
    let (_, tool_report) = assemble_context_adaptive(
        tool_messages,
        &rag_chunks,
        &tools,
        "Inspect Cargo.toml and run unit tests.",
        &base_cfg,
    );
    assert_eq!(tool_report.profile, ContextTaskProfile::ToolHeavy);
    assert!(
        tool_report.category_tokens.tools_schema > 0,
        "ToolHeavy must explicitly account for advertised tool schema tokens"
    );
    assert!(
        tool_report.category_tokens.output_reserve >= 320,
        "ToolHeavy must expand output reserve for structured tool calls (got {})",
        tool_report.category_tokens.output_reserve
    );
    assert_eq!(
        tool_report.pruned_tool_messages, 1,
        "ToolHeavy tightens pruning threshold to 420 chars"
    );
    assert_eq!(
        tool_report.remaining_budget_tokens,
        tool_report
            .budget_tokens
            .saturating_sub(tool_report.estimated_prompt_tokens)
    );

    // Scenario B: RagFocused standalone query (no history dependency cue) trims verbatim tail
    // and grants larger RAG share.
    let mut rag_messages = vec![ChatMessage::text(MessageRole::System, "Be concise.")];
    for i in 0..8 {
        rag_messages.push(ChatMessage::text(
            MessageRole::User,
            format!("Unrelated earlier topic {i}: color palette contrast check."),
        ));
        rag_messages.push(ChatMessage::text(
            MessageRole::Assistant,
            format!("Earlier response {i}: contrast ratio passed."),
        ));
    }
    let standalone_q = "Summarize the approval requirement in spec.md.";
    rag_messages.push(ChatMessage::text(MessageRole::User, standalone_q));

    let (_, rag_report) =
        assemble_context_adaptive(rag_messages, &rag_chunks, &[], standalone_q, &base_cfg);
    assert_eq!(rag_report.profile, ContextTaskProfile::RagFocused);
    assert!(
        rag_report
            .profile_reason
            .contains("reduced unrelated history"),
        "profile reason should explain adaptive history reduction: {}",
        rag_report.profile_reason
    );
    assert!(rag_report.category_tokens.rag_context > 0);
    assert!(rag_report.category_tokens.total_prompt_tokens() > 0);

    // Observability report must serialize cleanly for CLI `--json` and persistence/diagnostics.
    let json = serde_json::to_string(&rag_report).expect("serialize ContextAssemblyReport");
    let decoded: kestrel_core::context::ContextAssemblyReport =
        serde_json::from_str(&json).expect("deserialize ContextAssemblyReport");
    assert_eq!(decoded, rag_report);
}
