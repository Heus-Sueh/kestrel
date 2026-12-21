//! Small-model-friendly Context Engine for `kestrel-core` (`M8` + `M10.6b`):
//! Tokenizer-Aware Token Counting, Upfront Output Token Reservation, Prompt Cache-Aware Prefix
//! Stability, Context-Aware Tool Output Limits, Adaptive Attachment Ingestion, Context Overflow
//! Detection & Recovery, Adaptive Context Management, Context Observability, and Quality Metrics.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::{ChatMessage, MessageRole, ProjectChunkHit, ToolDefinition};

/// Model-family tokenizer profile used for accurate token accounting with conservative fallback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenizerProfile {
    /// Gemma / SentencePiece 256k vocab (~3.7 chars/token English, adjusted for code/CJK).
    GemmaSentencePiece,
    /// Llama 3 / Tiktoken 128k BPE (~3.8 chars/token English).
    LlamaBpe,
    /// Qwen / DeepSeek 152k BPE (~3.6 chars/token English, tighter CJK packing).
    QwenBpe,
    /// OpenAI cl100k / o200k BPE (~4.0 chars/token English).
    OpenAiCl100k,
    /// Conservative fallback (~3.5 chars/token) when model tokenizer family is unknown.
    #[default]
    ConservativeFallback,
}

impl TokenizerProfile {
    /// Selects a tokenizer profile from the active model identifier, falling back conservatively.
    #[must_use]
    pub fn for_model_id(model_id: &str) -> Self {
        let lower = model_id.to_ascii_lowercase();
        if lower.contains("gemma") || lower.contains("mistral") || lower.contains("mixtral") {
            Self::GemmaSentencePiece
        } else if lower.contains("llama-3")
            || lower.contains("llama3")
            || lower.contains("llama-4")
            || lower.contains("llama4")
        {
            Self::LlamaBpe
        } else if lower.contains("qwen") || lower.contains("deepseek") {
            Self::QwenBpe
        } else if lower.contains("gpt-4")
            || lower.contains("gpt-5")
            || lower.contains("o1")
            || lower.contains("o3")
            || lower.contains("o4")
        {
            Self::OpenAiCl100k
        } else {
            Self::ConservativeFallback
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::GemmaSentencePiece => "Gemma / SentencePiece",
            Self::LlamaBpe => "Llama BPE",
            Self::QwenBpe => "Qwen / DeepSeek BPE",
            Self::OpenAiCl100k => "OpenAI BPE",
            Self::ConservativeFallback => "Conservative fallback",
        }
    }
}

/// Strategy selected automatically by [`ingest_document_adaptively`] based on attachment size
/// and remaining context budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentIngestionStrategy {
    /// Small attachment fits comfortably verbatim inside the prompt.
    DirectInclusion,
    /// Medium attachment normalized and included cleanly within budget.
    ExtractedText,
    /// Large attachment chunked and filtered by lexical relevance to the active query.
    ChunkedSelectiveRetrieval,
    /// Budget-constrained fallback retaining leading summary and size metadata.
    SummaryOnly,
}

impl AttachmentIngestionStrategy {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DirectInclusion => "Direct inclusion",
            Self::ExtractedText => "Extracted text",
            Self::ChunkedSelectiveRetrieval => "Chunked selective retrieval",
            Self::SummaryOnly => "Summary only",
        }
    }
}

/// Output produced by [`ingest_document_adaptively`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdaptiveDocumentResult {
    pub strategy: AttachmentIngestionStrategy,
    pub content: String,
    pub estimated_tokens: usize,
    pub selected_chunks: usize,
    pub total_chunks: usize,
}

/// Deterministic context quality metrics captured for observability and A/B regression evals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextQualityMetrics {
    /// Percentage (`0..=100`) of critical goal/constraint keywords preserved after compaction.
    pub goal_facts_preserved_pct: u8,
    /// Whether all pinned Goal Contract / system constraints remained intact.
    pub pinned_constraints_preserved: bool,
    /// Output prompt tokens as a percentage (`0..=100`) of raw pre-compaction tokens.
    pub compression_ratio_pct: u8,
    /// True when volatile per-turn RAG/summary blocks were kept out of the stable system prefix.
    pub prefix_cache_stable: bool,
    /// Stable 64-bit FNV-1a fingerprint of `(stable_system_prefix, sorted_tool_names)`.
    pub prefix_fingerprint: u64,
    /// Output generation headroom tokens guaranteed upfront.
    pub output_headroom_tokens: usize,
    /// Number of overflow-recovery compaction retries applied on this turn.
    pub overflow_recovery_attempts: u8,
}

/// Adaptive task profile inferred from the active turn's tools, project RAG candidates,
/// conversation length, and whether the query depends on prior history.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextTaskProfile {
    #[default]
    QuickChat,
    ToolHeavy,
    RagFocused,
    LongThread,
}

impl ContextTaskProfile {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::QuickChat => "Quick Chat",
            Self::ToolHeavy => "Tool-Heavy",
            Self::RagFocused => "RAG-Focused",
            Self::LongThread => "Long Thread",
        }
    }
}

/// Token accounting broken down by semantic context category for observability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCategoryTokens {
    pub system_and_project: usize,
    pub tools_schema: usize,
    pub rag_context: usize,
    pub recent_history: usize,
    pub retrieved_history: usize,
    pub compressed_summary: usize,
    pub output_reserve: usize,
}

impl ContextCategoryTokens {
    /// Total prompt tokens accounted for across all non-output categories.
    #[must_use]
    pub const fn total_prompt_tokens(&self) -> usize {
        self.system_and_project
            + self.tools_schema
            + self.rag_context
            + self.recent_history
            + self.retrieved_history
            + self.compressed_summary
    }
}

/// Disposition recorded for each item evaluated during context assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextItemDisposition {
    Included,
    Pruned,
    Compressed,
    Deduplicated,
}

impl ContextItemDisposition {
    /// Short human-readable badge label for observability UI and logs.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Included => "Included",
            Self::Pruned => "Pruned",
            Self::Compressed => "Compressed",
            Self::Deduplicated => "Deduplicated",
        }
    }
}

/// Structured observability trace entry explaining what entered or left the context and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextTraceEntry {
    pub category: String,
    pub label: String,
    pub tokens: usize,
    pub disposition: ContextItemDisposition,
    pub reason: String,
}

/// Configuration governing how outgoing prompts fit within an active model's context window.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextBudgetConfig {
    /// Total context window of the active model in tokens.
    pub max_context_tokens: usize,
    /// Minimum tokens reserved for model completion output.
    pub output_reserve_tokens: usize,
    /// Ratio of available input budget above which older turns are compressed/pruned.
    pub compression_trigger_ratio: f32,
    /// Maximum characters retained verbatim for historical `MessageRole::Tool` outputs.
    pub max_tool_output_chars_historical: usize,
    /// Number of trailing conversation messages preserved verbatim before selective retrieval.
    pub recent_verbatim_messages: usize,
    /// Maximum fraction of available input budget allocated to injected project RAG chunks.
    pub max_rag_budget_ratio: f32,
    /// Tokenizer family profile used for model-aware token counting.
    pub tokenizer_profile: TokenizerProfile,
}

impl ContextBudgetConfig {
    /// Derives a safe dynamic context budget from the resolved model context window with upfront
    /// Output Token Reservation so generation headroom is never starved.
    #[must_use]
    pub fn for_context_length(context_length: Option<u32>, max_output_tokens: Option<u32>) -> Self {
        let max_context_tokens = context_length
            .map(|c| c as usize)
            .filter(|c| *c >= 512)
            .unwrap_or(8192);
        let default_reserve = (max_context_tokens / 4).clamp(512, 4096);
        let output_reserve_tokens = max_output_tokens
            .map(|m| (m as usize).min(max_context_tokens / 2))
            .unwrap_or(default_reserve)
            .max(256.min(max_context_tokens / 2));
        Self {
            max_context_tokens,
            output_reserve_tokens,
            compression_trigger_ratio: 0.75,
            max_tool_output_chars_historical: 600,
            recent_verbatim_messages: 6,
            max_rag_budget_ratio: 0.25,
            tokenizer_profile: TokenizerProfile::ConservativeFallback,
        }
    }

    /// Attaches a model-aware [`TokenizerProfile`] derived from `model_id`.
    #[must_use]
    pub fn with_model_id(mut self, model_id: &str) -> Self {
        self.tokenizer_profile = TokenizerProfile::for_model_id(model_id);
        self
    }

    /// Produces a progressively tighter budget for automatic **Context Overflow Recovery**
    /// (`attempt = 1` or `2`), shrinking history/tool/RAG budgets while preserving the anchored
    /// system/Goal Contract prefix and latest user request.
    #[must_use]
    pub fn compacted_for_recovery(&self, attempt: u8) -> Self {
        let mut cfg = self.clone();
        let shift = usize::from(attempt.clamp(1, 3));
        cfg.max_context_tokens = (self.max_context_tokens * (100 - shift * 15) / 100).max(512);
        cfg.output_reserve_tokens = self
            .output_reserve_tokens
            .min(cfg.max_context_tokens / 3)
            .max(128);
        cfg.compression_trigger_ratio = if attempt <= 1 { 0.55 } else { 0.40 };
        cfg.recent_verbatim_messages = if attempt <= 1 { 3 } else { 2 };
        cfg.max_tool_output_chars_historical = if attempt <= 1 { 260 } else { 140 };
        cfg.max_rag_budget_ratio = if attempt <= 1 { 0.14 } else { 0.08 };
        cfg
    }

    /// Adapts budget allocations for the detected [`ContextTaskProfile`] and query history dependence.
    #[must_use]
    pub fn adapted_for(
        &self,
        profile: ContextTaskProfile,
        query_needs_history: bool,
    ) -> (Self, String) {
        let mut cfg = self.clone();
        let reason = match profile {
            ContextTaskProfile::ToolHeavy => {
                // Reserve extra headroom for tool calls & tool outputs; tighten historical tail.
                cfg.output_reserve_tokens = (cfg.output_reserve_tokens.saturating_mul(5) / 4)
                    .min(cfg.max_context_tokens / 2);
                cfg.recent_verbatim_messages = if query_needs_history { 5 } else { 4 };
                cfg.max_tool_output_chars_historical = 420;
                cfg.max_rag_budget_ratio = 0.20;
                "Active tools detected: expanded output/tool headroom and tightened historical tool pruning."
                    .to_owned()
            }
            ContextTaskProfile::RagFocused => {
                if !query_needs_history {
                    cfg.recent_verbatim_messages = 3;
                    cfg.max_rag_budget_ratio = 0.38;
                    "Standalone project query with RAG matches: prioritized project excerpts and reduced unrelated history."
                        .to_owned()
                } else {
                    cfg.max_rag_budget_ratio = 0.30;
                    "Project RAG matches with history reference: balanced project excerpts and conversation context."
                        .to_owned()
                }
            }
            ContextTaskProfile::LongThread => {
                cfg.compression_trigger_ratio = 0.70;
                cfg.recent_verbatim_messages = if query_needs_history { 6 } else { 4 };
                "Long conversation thread: lowered compression threshold to keep relevant turns sharp."
                    .to_owned()
            }
            ContextTaskProfile::QuickChat => {
                if !query_needs_history && cfg.recent_verbatim_messages > 4 {
                    cfg.recent_verbatim_messages = 4;
                    "Quick standalone chat: trimmed verbatim history tail while keeping critical instructions."
                        .to_owned()
                } else {
                    "Standard balanced context allocation.".to_owned()
                }
            }
        };
        (cfg, reason)
    }

    /// Available input token budget after subtracting the completion output reserve.
    #[must_use]
    pub fn input_budget_tokens(&self) -> usize {
        self.max_context_tokens
            .saturating_sub(self.output_reserve_tokens)
            .max(256)
    }
}

/// Observable structured report returned by [`assemble_context_adaptive`] for UI inspection,
/// structured logging, and A/B regression evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextAssemblyReport {
    pub turn_index: u32,
    pub created_at: i64,
    pub profile: ContextTaskProfile,
    pub profile_reason: String,
    pub max_context_tokens: usize,
    pub budget_tokens: usize,
    pub remaining_budget_tokens: usize,
    pub estimated_prompt_tokens: usize,
    pub category_tokens: ContextCategoryTokens,
    pub pruned_tool_messages: usize,
    pub compressed_messages: usize,
    pub retrieved_historical_messages: usize,
    pub injected_rag_chunks: usize,
    pub deduplicated_chunks: usize,
    #[serde(default)]
    pub tokenizer_profile: TokenizerProfile,
    #[serde(default)]
    pub quality: ContextQualityMetrics,
    pub trace: Vec<ContextTraceEntry>,
}

/// Infers whether the user query references prior turns rather than being a standalone question.
#[must_use]
pub fn query_depends_on_history(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "earlier",
        "previous",
        "above",
        "before",
        "remind me",
        "we decided",
        "we chose",
        "you said",
        "that one",
        "continue",
        "anterior",
        "acima",
        "antes",
        "lembra",
        "decidimos",
        "escolhemos",
        "disse",
        "nisso",
        "disso",
        "continua",
    ];
    CUES.iter().any(|cue| lower.contains(cue))
}

/// Infers the adaptive [`ContextTaskProfile`] for the current turn.
#[must_use]
pub fn detect_task_profile(
    turn_count: usize,
    tool_count: usize,
    rag_candidate_count: usize,
) -> ContextTaskProfile {
    if tool_count > 0 {
        ContextTaskProfile::ToolHeavy
    } else if rag_candidate_count > 0 {
        ContextTaskProfile::RagFocused
    } else if turn_count > 10 {
        ContextTaskProfile::LongThread
    } else {
        ContextTaskProfile::QuickChat
    }
}

/// Conservative token count estimator (~3.5 UTF-8 chars per token + per-message framing).
#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    estimate_tokens_for_model(text, TokenizerProfile::ConservativeFallback)
}

/// Tokenizer-aware token estimator adjusting for model vocabulary family, code symbol density,
/// and non-ASCII/CJK characters, with conservative fallback when the tokenizer is unknown.
#[must_use]
pub fn estimate_tokens_for_model(text: &str, profile: TokenizerProfile) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_word_chars = 0usize;
    let mut code_punct_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if !ch.is_ascii() {
            non_ascii_chars += 1;
        } else if ch.is_ascii_alphanumeric() || ch.is_ascii_whitespace() {
            ascii_word_chars += 1;
        } else {
            code_punct_chars += 1;
        }
    }
    let (num, den) = match profile {
        TokenizerProfile::OpenAiCl100k => (10, 40), // ~4.0 chars/tok
        TokenizerProfile::LlamaBpe => (10, 38),     // ~3.8 chars/tok
        TokenizerProfile::GemmaSentencePiece => (10, 37), // ~3.7 chars/tok
        TokenizerProfile::QwenBpe => (10, 36),      // ~3.6 chars/tok
        TokenizerProfile::ConservativeFallback => (2, 7), // ~3.5 chars/tok
    };
    let word_tokens = ascii_word_chars.saturating_mul(num).div_ceil(den);
    // Punctuation/JSON/code delimiters pack tighter (~2.0 chars/token).
    let code_tokens = code_punct_chars.div_ceil(2);
    // CJK/accented non-ASCII chars pack ~1.4 chars/token on Qwen/Gemma and ~1.1 conservatively.
    let non_ascii_tokens = match profile {
        TokenizerProfile::QwenBpe | TokenizerProfile::GemmaSentencePiece => {
            non_ascii_chars.saturating_mul(7).div_ceil(10)
        }
        _ => non_ascii_chars.saturating_mul(9).div_ceil(10),
    };
    word_tokens
        .saturating_add(code_tokens)
        .saturating_add(non_ascii_tokens)
        .max(1)
}

/// Model-aware token estimate for a single [`ChatMessage`].
#[must_use]
pub fn estimate_message_tokens_for_model(msg: &ChatMessage, profile: TokenizerProfile) -> usize {
    let mut tokens = 6 + estimate_tokens_for_model(&msg.content, profile);
    for tc in &msg.tool_calls {
        tokens += 6
            + estimate_tokens_for_model(&tc.name, profile)
            + estimate_tokens_for_model(&tc.arguments_json, profile);
    }
    // Vision images consume roughly ~256 tokens each as a conservative heuristic.
    tokens += msg.images.len().saturating_mul(256);
    tokens
}

/// Conservative token estimate for a single [`ChatMessage`].
#[must_use]
pub fn estimate_message_tokens(msg: &ChatMessage) -> usize {
    estimate_message_tokens_for_model(msg, TokenizerProfile::ConservativeFallback)
}

/// Model-aware token estimate for advertised tool schemas sent alongside the prompt.
#[must_use]
pub fn estimate_tools_tokens_for_model(
    tools: &[ToolDefinition],
    profile: TokenizerProfile,
) -> usize {
    tools
        .iter()
        .map(|t| {
            16 + estimate_tokens_for_model(&t.qualified_name, profile)
                + estimate_tokens_for_model(&t.description, profile)
                + estimate_tokens_for_model(&t.input_schema.to_string(), profile)
        })
        .sum()
}

/// Conservative token estimate for advertised tool schemas sent alongside the prompt.
#[must_use]
pub fn estimate_tools_tokens(tools: &[ToolDefinition]) -> usize {
    estimate_tools_tokens_for_model(tools, TokenizerProfile::ConservativeFallback)
}

/// Sorts tool definitions deterministically by `qualified_name` so the prompt KV-cache prefix
/// remains stable across turns (`M10.6b` Prompt Cache-Aware Context Management).
pub fn sort_tools_deterministically(tools: &mut [ToolDefinition]) {
    tools.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
}

/// Detects provider/runtime context-window overflow errors (Lemonade, `llama.cpp`, OpenAI,
/// Anthropic, vLLM) so the runtime can compact and retry automatically.
#[must_use]
pub fn is_context_overflow_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context_length_exceeded")
        || lower.contains("exceeds the available context size")
        || lower.contains("maximum context length")
        || lower.contains("exceeds maximum context")
        || lower.contains("prompt is too long")
        || lower.contains("too many tokens")
        || lower.contains("context window")
        || lower.contains("exceed_context_size_error")
        || (lower.contains("n_ctx") && lower.contains("exceed"))
}

/// Dynamically bounds a single tool result according to `remaining_budget_tokens` while
/// preserving both the head (65%) and tail (35%) along safe UTF-8 boundaries so headers and
/// trailing error lines remain intact.
#[must_use]
pub fn bound_tool_output_for_budget(
    raw: &str,
    remaining_budget_tokens: usize,
    profile: TokenizerProfile,
) -> (String, bool) {
    let max_tokens = (remaining_budget_tokens / 4).clamp(256, 3072);
    let current_tokens = estimate_tokens_for_model(raw, profile);
    if current_tokens <= max_tokens {
        return (raw.to_owned(), false);
    }
    let max_chars = max_tokens.saturating_mul(3).max(512);
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= max_chars {
        return (raw.to_owned(), false);
    }
    let head_len = max_chars * 65 / 100;
    let tail_len = max_chars.saturating_sub(head_len);
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len().saturating_sub(tail_len)..]
        .iter()
        .collect();
    let omitted_bytes = raw.len().saturating_sub(head.len() + tail.len());
    (
        format!(
            "{head}\n\n... [truncated {omitted_bytes} bytes to stay within context budget] ...\n\n{tail}"
        ),
        true,
    )
}

/// Automatically selects between direct inclusion, extracted text, chunked selective retrieval,
/// or summary-only ingestion for an attached document based on size and remaining context budget.
#[must_use]
pub fn ingest_document_adaptively(
    filename: &str,
    raw_text: &str,
    query: &str,
    remaining_budget_tokens: usize,
    profile: TokenizerProfile,
) -> AdaptiveDocumentResult {
    let trimmed = raw_text.trim();
    let total_tokens = estimate_tokens_for_model(trimmed, profile);
    let direct_cap = (remaining_budget_tokens / 5).clamp(256, 1200);
    let extracted_cap = (remaining_budget_tokens * 2 / 5).clamp(512, 2800);

    if total_tokens <= direct_cap {
        return AdaptiveDocumentResult {
            strategy: AttachmentIngestionStrategy::DirectInclusion,
            content: trimmed.to_owned(),
            estimated_tokens: total_tokens,
            selected_chunks: 1,
            total_chunks: 1,
        };
    }

    if total_tokens <= extracted_cap {
        let normalized: String = trimmed
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        let norm_tokens = estimate_tokens_for_model(&normalized, profile);
        return AdaptiveDocumentResult {
            strategy: AttachmentIngestionStrategy::ExtractedText,
            content: normalized,
            estimated_tokens: norm_tokens,
            selected_chunks: 1,
            total_chunks: 1,
        };
    }

    let chunks = chunk_document_text(trimmed, 1200, 180);
    let total_chunks = chunks.len().max(1);
    let query_terms = tokenize_for_retrieval(query);
    let chunk_budget = (remaining_budget_tokens * 3 / 10).clamp(384, 2400);

    if !query_terms.is_empty() && remaining_budget_tokens >= 384 && chunks.len() > 1 {
        let mut scored: Vec<(usize, usize)> = chunks
            .iter()
            .enumerate()
            .map(|(i, c)| (i, lexical_overlap_score(&query_terms, c)))
            .filter(|(_, score)| *score > 0)
            .collect();
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut picked: Vec<usize> = Vec::new();
        let mut used = 0usize;
        for (idx, _) in scored {
            let tok = estimate_tokens_for_model(&chunks[idx], profile);
            if used + tok <= chunk_budget || picked.is_empty() {
                picked.push(idx);
                used += tok;
            }
        }
        if !picked.is_empty() {
            picked.sort_unstable();
            let body = picked
                .iter()
                .map(|&idx| {
                    format!(
                        "[{filename} · excerpt {}/{}]\n{}",
                        idx + 1,
                        total_chunks,
                        chunks[idx]
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            let est = estimate_tokens_for_model(&body, profile);
            return AdaptiveDocumentResult {
                strategy: AttachmentIngestionStrategy::ChunkedSelectiveRetrieval,
                content: body,
                estimated_tokens: est,
                selected_chunks: picked.len(),
                total_chunks,
            };
        }
    }

    // Tight budget or zero lexical overlap -> compact leading summary with metadata.
    let preview_chars = (remaining_budget_tokens.min(384) * 3).max(240);
    let preview = truncate_chars(trimmed, preview_chars);
    let summary = format!(
        "[Document summary for '{filename}' ({total_tokens} est. tokens, {total_chunks} chunks):]\n{preview}"
    );
    let est = estimate_tokens_for_model(&summary, profile);
    AdaptiveDocumentResult {
        strategy: AttachmentIngestionStrategy::SummaryOnly,
        content: summary,
        estimated_tokens: est,
        selected_chunks: 1,
        total_chunks,
    }
}

/// Evaluates how much critical goal/constraint information survived context compaction.
#[must_use]
pub fn evaluate_context_quality(
    assembled_messages: &[ChatMessage],
    critical_facts: &[String],
    raw_input_tokens: usize,
    final_prompt_tokens: usize,
    prefix_cache_stable: bool,
    prefix_fingerprint: u64,
    output_headroom_tokens: usize,
) -> ContextQualityMetrics {
    let combined = assembled_messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();

    let (goal_facts_preserved_pct, pinned_constraints_preserved) = if critical_facts.is_empty() {
        (100, true)
    } else {
        let mut preserved = 0usize;
        for fact in critical_facts {
            let terms = tokenize_for_retrieval(fact);
            if terms.is_empty() {
                preserved += 1;
                continue;
            }
            let matched = terms
                .keys()
                .filter(|t| combined.contains(t.as_str()))
                .count();
            if matched * 2 >= terms.len() {
                preserved += 1;
            }
        }
        let pct = ((preserved * 100) / critical_facts.len()).min(100) as u8;
        (pct, preserved == critical_facts.len())
    };

    let compression_ratio_pct = final_prompt_tokens
        .saturating_mul(100)
        .checked_div(raw_input_tokens)
        .map_or(100, |v| v.min(100)) as u8;

    ContextQualityMetrics {
        goal_facts_preserved_pct,
        pinned_constraints_preserved,
        compression_ratio_pct,
        prefix_cache_stable,
        prefix_fingerprint,
        output_headroom_tokens,
        overflow_recovery_attempts: 0,
    }
}

/// Splits UTF-8 text into overlapping chunks along safe UTF-8 char and line boundaries
/// for lexical/hybrid RAG indexing in SQLite FTS5.
#[must_use]
pub fn chunk_document_text(text: &str, max_chars: usize, overlap_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let max_chars = max_chars.max(128);
    let overlap_chars = overlap_chars.min(max_chars / 2);

    let char_indices: Vec<usize> = trimmed.char_indices().map(|(idx, _)| idx).collect();
    let total_chars = char_indices.len();
    if total_chars <= max_chars {
        return vec![trimmed.to_owned()];
    }

    let mut chunks = Vec::new();
    let mut start_char = 0usize;
    while start_char < total_chars {
        let hard_end_char = (start_char + max_chars).min(total_chars);
        let start_byte = char_indices[start_char];
        let hard_end_byte = if hard_end_char == total_chars {
            trimmed.len()
        } else {
            char_indices[hard_end_char]
        };

        let slice = &trimmed[start_byte..hard_end_byte];
        let cut_byte = if hard_end_char < total_chars {
            let min_rel = slice.len() * 65 / 100;
            slice
                .rfind("\n\n")
                .filter(|pos| *pos >= min_rel)
                .or_else(|| slice.rfind('\n').filter(|pos| *pos >= min_rel))
                .or_else(|| slice.rfind(' ').filter(|pos| *pos >= min_rel))
                .unwrap_or(slice.len())
        } else {
            slice.len()
        };

        let chunk = slice[..cut_byte].trim();
        if !chunk.is_empty() {
            chunks.push(chunk.to_owned());
        }

        let consumed_chars = slice[..cut_byte].chars().count().max(1);
        if start_char + consumed_chars >= total_chars {
            break;
        }
        let step = consumed_chars.saturating_sub(overlap_chars).max(1);
        start_char += step;
    }

    chunks
}

/// Backward-compatible entry point assembling context with no active tools.
#[must_use]
pub fn assemble_context(
    messages: Vec<ChatMessage>,
    rag_chunks: &[ProjectChunkHit],
    current_query: &str,
    config: &ContextBudgetConfig,
) -> (Vec<ChatMessage>, ContextAssemblyReport) {
    assemble_context_adaptive(messages, rag_chunks, &[], current_query, config)
}

/// Applies Adaptive Context Management, Dynamic Context Budget, Prompt Deduplication,
/// Context Pruning, Selective History Retrieval, and Context Compression, returning
/// both the final messages and a full [`ContextAssemblyReport`] observability trace.
#[must_use]
pub fn assemble_context_adaptive(
    messages: Vec<ChatMessage>,
    rag_chunks: &[ProjectChunkHit],
    tools: &[ToolDefinition],
    current_query: &str,
    base_config: &ContextBudgetConfig,
) -> (Vec<ChatMessage>, ContextAssemblyReport) {
    let mut system_messages: Vec<ChatMessage> = Vec::new();
    let mut turns: Vec<ChatMessage> = Vec::new();
    for msg in messages {
        if msg.role == MessageRole::System {
            system_messages.push(msg);
        } else {
            turns.push(msg);
        }
    }

    let profile = detect_task_profile(turns.len(), tools.len(), rag_chunks.len());
    let needs_history = query_depends_on_history(current_query);
    let (config, profile_reason) = base_config.adapted_for(profile, needs_history);
    let tok_profile = config.tokenizer_profile;

    let raw_input_tokens: usize = system_messages
        .iter()
        .chain(turns.iter())
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum::<usize>()
        .saturating_add(estimate_tools_tokens_for_model(tools, tok_profile));

    // Compute a deterministic KV-cache fingerprint over the immutable system prefix + sorted tool names.
    let prefix_fingerprint = compute_prefix_fingerprint(&system_messages, tools);

    let tools_schema_tokens = estimate_tools_tokens_for_model(tools, tok_profile);
    let budget = config
        .input_budget_tokens()
        .saturating_sub(tools_schema_tokens)
        .max(128);

    let mut report = ContextAssemblyReport {
        profile,
        profile_reason,
        max_context_tokens: config.max_context_tokens,
        budget_tokens: config.input_budget_tokens(),
        tokenizer_profile: tok_profile,
        category_tokens: ContextCategoryTokens {
            tools_schema: tools_schema_tokens,
            output_reserve: config.output_reserve_tokens,
            ..Default::default()
        },
        ..Default::default()
    };

    if !tools.is_empty() {
        report.trace.push(ContextTraceEntry {
            category: "tools".to_owned(),
            label: format!("{} active tool definition(s)", tools.len()),
            tokens: tools_schema_tokens,
            disposition: ContextItemDisposition::Included,
            reason: "Model supports tool calling; reserved deterministic sorted tool schema tokens before history."
                .to_owned(),
        });
    }

    let base_system_tokens: usize = system_messages
        .iter()
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum();
    report.category_tokens.system_and_project = base_system_tokens;
    if base_system_tokens > 0 {
        report.trace.push(ContextTraceEntry {
            category: "system".to_owned(),
            label: "Stable System, Goal & Project Prefix".to_owned(),
            tokens: base_system_tokens,
            disposition: ContextItemDisposition::Included,
            reason: "Pinned immutable prefix kept untouched for KV-cache prefix reuse.".to_owned(),
        });
    }

    // 1. Prompt Deduplication + Budgeted RAG injection from shared project files.
    let rag_budget = ((budget as f32) * config.max_rag_budget_ratio) as usize;
    let mut seen_chunk_keys: HashSet<(String, u32)> = HashSet::new();
    let mut seen_chunk_bodies: HashSet<String> = HashSet::new();
    for msg in turns.iter().rev().take(config.recent_verbatim_messages) {
        if !msg.content.trim().is_empty() {
            seen_chunk_bodies.insert(normalize_dedup_key(&msg.content));
        }
    }

    let mut rag_sections: Vec<String> = Vec::new();
    let mut rag_tokens_used = 0usize;
    for chunk in rag_chunks {
        let key = (chunk.sha256.clone(), chunk.chunk_index);
        let body_key = normalize_dedup_key(&chunk.content);
        if !seen_chunk_keys.insert(key) || !seen_chunk_bodies.insert(body_key) {
            report.deduplicated_chunks += 1;
            report.trace.push(ContextTraceEntry {
                category: "rag".to_owned(),
                label: format!("{}#chunk-{}", chunk.filename, chunk.chunk_index),
                tokens: 0,
                disposition: ContextItemDisposition::Deduplicated,
                reason: "Skipped duplicate SHA-256 chunk or text already in recent turns."
                    .to_owned(),
            });
            continue;
        }
        let formatted = format!(
            "<project_context file=\"{}\" chunk=\"{}\">\n{}\n</project_context>",
            chunk.filename, chunk.chunk_index, chunk.content
        );
        let chunk_tokens = estimate_tokens(&formatted);
        if rag_tokens_used + chunk_tokens > rag_budget && !rag_sections.is_empty() {
            break;
        }
        rag_tokens_used += chunk_tokens;
        rag_sections.push(formatted);
        report.injected_rag_chunks += 1;
        report.trace.push(ContextTraceEntry {
            category: "rag".to_owned(),
            label: format!("{}#chunk-{}", chunk.filename, chunk.chunk_index),
            tokens: chunk_tokens,
            disposition: ContextItemDisposition::Included,
            reason: "Matched project FTS5 query within adaptive RAG budget.".to_owned(),
        });
    }
    report.category_tokens.rag_context = rag_tokens_used;

    // Prompt Cache-Aware Context Management: keep volatile per-turn RAG excerpts in a separate
    // trailing system message rather than mutating `system_messages[0]`, preserving the stable
    // prefix for KV-cache hits across turns in llama.cpp / Lemonade.
    let mut volatile_rag_message = if !rag_sections.is_empty() {
        let rag_block = format!(
            "Relevant excerpts from shared project files:\n\n{}",
            rag_sections.join("\n\n")
        );
        Some(ChatMessage::text(MessageRole::System, rag_block))
    } else {
        None
    };

    // 2. Context Pruning: trim oversized historical MessageRole::Tool outputs outside the recent tail.
    let tail_start = turns.len().saturating_sub(config.recent_verbatim_messages);
    for (idx, msg) in turns.iter_mut().take(tail_start).enumerate() {
        if msg.role == MessageRole::Tool
            && msg.content.chars().count() > config.max_tool_output_chars_historical
        {
            let before_tokens = estimate_message_tokens_for_model(msg, tok_profile);
            let original_bytes = msg.content.len();
            let preview = truncate_chars(&msg.content, config.max_tool_output_chars_historical);
            msg.content =
                format!("{preview}\n[pruned historical tool output: {original_bytes} bytes total]");
            let after_tokens = estimate_message_tokens_for_model(msg, tok_profile);
            report.pruned_tool_messages += 1;
            report.trace.push(ContextTraceEntry {
                category: "tool_output".to_owned(),
                label: format!("Turn #{} tool output", idx + 1),
                tokens: before_tokens.saturating_sub(after_tokens),
                disposition: ContextItemDisposition::Pruned,
                reason: format!(
                    "Historical tool output exceeded {} chars ({original_bytes} bytes); kept preview.",
                    config.max_tool_output_chars_historical
                ),
            });
        }
    }

    let system_tokens: usize = system_messages
        .iter()
        .chain(volatile_rag_message.iter())
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum();
    let mut turns_tokens: usize = turns
        .iter()
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum();
    while turns.len() <= config.recent_verbatim_messages
        && system_tokens
            .saturating_add(turns_tokens)
            .saturating_add(tools_schema_tokens)
            > report.budget_tokens
    {
        let Some(latest_user_idx) = turns
            .iter()
            .rposition(|message| message.role == MessageRole::User)
        else {
            break;
        };
        if latest_user_idx == 0 {
            break;
        }
        let remove_count = turns
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, message)| message.role == MessageRole::User)
            .map_or(latest_user_idx, |(idx, _)| idx);
        let removed: Vec<_> = turns.drain(..remove_count).collect();
        let removed_tokens: usize = removed
            .iter()
            .map(|m| estimate_message_tokens_for_model(m, tok_profile))
            .sum();
        turns_tokens = turns_tokens.saturating_sub(removed_tokens);
        report.trace.push(ContextTraceEntry {
            category: "history".to_owned(),
            label: format!("Pruned {} earlier message(s)", removed.len()),
            tokens: removed_tokens,
            disposition: ContextItemDisposition::Pruned,
            reason: "Removed the oldest complete conversation turn to keep the latest user request within the active context budget.".to_owned(),
        });
    }
    let trigger_tokens = ((budget as f32) * config.compression_trigger_ratio) as usize;

    // Fast path: everything fits comfortably below the compression trigger.
    if system_tokens + turns_tokens <= trigger_tokens {
        let mut empty_summary: Option<ChatMessage> = None;
        let mut empty_retrieved: Vec<(usize, usize, ChatMessage)> = Vec::new();
        hard_fit_context_to_budget(
            base_system_tokens,
            tools_schema_tokens,
            report.budget_tokens,
            tok_profile,
            &mut volatile_rag_message,
            &mut empty_summary,
            &mut empty_retrieved,
            &mut turns,
            &mut report,
        );
        report.category_tokens.rag_context = volatile_rag_message
            .as_ref()
            .map_or(0, |m| estimate_message_tokens_for_model(m, tok_profile));
        report.category_tokens.recent_history = turns
            .iter()
            .map(|m| estimate_message_tokens_for_model(m, tok_profile))
            .sum();
        if !turns.is_empty() {
            report.trace.push(ContextTraceEntry {
                category: "recent_history".to_owned(),
                label: format!("{} conversation message(s)", turns.len()),
                tokens: report.category_tokens.recent_history,
                disposition: ContextItemDisposition::Included,
                reason: "Full active branch fits comfortably within trigger budget.".to_owned(),
            });
        }
        let mut out = system_messages;
        if let Some(rag_msg) = volatile_rag_message {
            out.push(rag_msg);
        }
        out.extend(turns);
        let out = crate::chat_service::normalize_system_messages(out);
        let msg_tokens: usize = out
            .iter()
            .map(|m| estimate_message_tokens_for_model(m, tok_profile))
            .sum();
        report.estimated_prompt_tokens = msg_tokens + tools_schema_tokens;
        report.remaining_budget_tokens = report
            .budget_tokens
            .saturating_sub(report.estimated_prompt_tokens);
        report.quality = evaluate_context_quality(
            &out,
            &[],
            raw_input_tokens,
            report.estimated_prompt_tokens,
            true,
            prefix_fingerprint,
            config.output_reserve_tokens,
        );
        return (out, report);
    }

    // 3. Dynamic Context Budget + Selective History Retrieval + Context Compression.
    let split_at = turns.len().saturating_sub(config.recent_verbatim_messages);
    let (older, recent_slice) = turns.split_at(split_at);
    let mut recent_vec: Vec<ChatMessage> = recent_slice.to_vec();
    let recent_tokens: usize = recent_vec
        .iter()
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum();

    let remaining_for_history = budget.saturating_sub(system_tokens + recent_tokens);

    let query_terms = tokenize_for_retrieval(current_query);
    let mut scored_indices: Vec<(usize, usize)> = older
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.content.trim().is_empty())
        .map(|(idx, m)| (idx, lexical_overlap_score(&query_terms, &m.content)))
        .filter(|(_, score)| *score > 0)
        .collect();
    scored_indices.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    let summary_reserve = (remaining_for_history / 3).min(384);
    let retrieval_budget = remaining_for_history.saturating_sub(summary_reserve);

    let mut selected_older: HashMap<usize, usize> = HashMap::new();
    let mut used_retrieval = 0usize;
    for (idx, score) in scored_indices {
        let msg_tokens = estimate_message_tokens_for_model(&older[idx], tok_profile);
        if used_retrieval + msg_tokens <= retrieval_budget {
            selected_older.insert(idx, score);
            used_retrieval += msg_tokens;
        }
    }

    let mut compressed_lines: Vec<String> = Vec::new();
    for (idx, msg) in older.iter().enumerate() {
        if selected_older.contains_key(&idx) {
            continue;
        }
        report.compressed_messages += 1;
        let snippet = truncate_chars(msg.content.trim(), 140).replace('\n', " ");
        if !snippet.is_empty() {
            compressed_lines.push(format!("- {}: {}", msg.role.as_str(), snippet));
        }
    }

    // Only emit a compressed summary when there is genuine headroom; never force a 128-token
    // summary on top of an already-overflowing prompt.
    let mut summary_msg = if !compressed_lines.is_empty() && summary_reserve >= 32 {
        let mut summary_body = String::from(
            "[Compressed earlier conversation summary (full transcript preserved in SQLite):]\n",
        );
        let max_summary_chars = summary_reserve * 3;
        for line in compressed_lines {
            if summary_body.len() + line.len() + 1 > max_summary_chars {
                summary_body.push_str("- ...");
                break;
            }
            summary_body.push_str(&line);
            summary_body.push('\n');
        }
        let msg = ChatMessage::text(MessageRole::System, summary_body);
        Some(msg)
    } else {
        None
    };

    let mut selected_sorted: Vec<(usize, usize)> = selected_older.into_iter().collect();
    selected_sorted.sort_unstable_by_key(|(idx, _)| *idx);
    let mut retrieved_entries: Vec<(usize, usize, ChatMessage)> = selected_sorted
        .into_iter()
        .map(|(idx, score)| (idx, score, older[idx].clone()))
        .collect();

    // 4. Hard-fit guardrail: deterministically drop lowest-priority optional sections, then older
    //    messages from `recent`, and finally truncate oversized non-latest-user messages (e.g. a
    //    runaway 80-item assistant reply) so the prompt fits the model window whenever physically
    //    possible.
    hard_fit_context_to_budget(
        base_system_tokens,
        tools_schema_tokens,
        report.budget_tokens,
        tok_profile,
        &mut volatile_rag_message,
        &mut summary_msg,
        &mut retrieved_entries,
        &mut recent_vec,
        &mut report,
    );

    report.category_tokens.rag_context = volatile_rag_message
        .as_ref()
        .map_or(0, |m| estimate_message_tokens_for_model(m, tok_profile));
    report.category_tokens.compressed_summary = summary_msg
        .as_ref()
        .map_or(0, |m| estimate_message_tokens_for_model(m, tok_profile));
    report.category_tokens.retrieved_history = retrieved_entries
        .iter()
        .map(|(_, _, m)| estimate_message_tokens_for_model(m, tok_profile))
        .sum();
    report.category_tokens.recent_history = recent_vec
        .iter()
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum();
    report.retrieved_historical_messages = retrieved_entries.len();

    report.trace.push(ContextTraceEntry {
        category: "recent_history".to_owned(),
        label: format!("Last {} message(s) preserved", recent_vec.len()),
        tokens: report.category_tokens.recent_history,
        disposition: ContextItemDisposition::Included,
        reason: format!("Preserved tail for {} profile.", profile.label()),
    });

    let mut out = system_messages;
    if let Some(rag_msg) = volatile_rag_message {
        out.push(rag_msg);
    }
    if let Some(s_msg) = summary_msg {
        report.trace.push(ContextTraceEntry {
            category: "summary".to_owned(),
            label: format!("Compressed {} older message(s)", report.compressed_messages),
            tokens: report.category_tokens.compressed_summary,
            disposition: ContextItemDisposition::Compressed,
            reason: "Older low-overlap turns condensed to stay within context budget.".to_owned(),
        });
        out.push(s_msg);
    }

    for (idx, score, msg) in retrieved_entries {
        let tok = estimate_message_tokens_for_model(&msg, tok_profile);
        report.trace.push(ContextTraceEntry {
            category: "retrieved_history".to_owned(),
            label: format!("Turn #{} ({})", idx + 1, msg.role.as_str()),
            tokens: tok,
            disposition: ContextItemDisposition::Included,
            reason: format!("Selective history retrieval matched query (lexical overlap={score})."),
        });
        out.push(msg);
    }
    out.extend(recent_vec);
    let out = crate::chat_service::normalize_system_messages(out);

    let msg_tokens: usize = out
        .iter()
        .map(|m| estimate_message_tokens_for_model(m, tok_profile))
        .sum();
    report.estimated_prompt_tokens = msg_tokens + tools_schema_tokens;
    report.remaining_budget_tokens = report
        .budget_tokens
        .saturating_sub(report.estimated_prompt_tokens);
    report.quality = evaluate_context_quality(
        &out,
        &[],
        raw_input_tokens,
        report.estimated_prompt_tokens,
        true,
        prefix_fingerprint,
        config.output_reserve_tokens,
    );
    (out, report)
}

fn compute_prefix_fingerprint(system_messages: &[ChatMessage], tools: &[ToolDefinition]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    };
    for msg in system_messages {
        feed(msg.content.as_bytes());
        feed(&[0xff]);
    }
    for tool in tools {
        feed(tool.qualified_name.as_bytes());
        feed(&[0xfe]);
    }
    hash
}

fn normalize_dedup_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn truncate_head_tail(s: &str, max_chars: usize) -> String {
    const MARKER: &str = "\n\n[...truncated to fit model context...]\n\n";
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_owned();
    }
    if max_chars < 64 {
        return "[omitted to fit model context]".to_owned();
    }
    let avail = max_chars.saturating_sub(MARKER.chars().count());
    let head_len = avail * 60 / 100;
    let tail_len = avail.saturating_sub(head_len);
    let head: String = s.chars().take(head_len).collect();
    let tail: String = s
        .chars()
        .rev()
        .take(tail_len)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}{MARKER}{tail}")
}

/// Deterministic hard-fit guardrail ensuring assembled context respects `budget_tokens`
/// whenever the immutable prefix (`system_messages` + `tools_schema`) and latest user message fit.
#[expect(clippy::too_many_arguments)]
fn hard_fit_context_to_budget(
    base_system_tokens: usize,
    tools_schema_tokens: usize,
    budget_tokens: usize,
    tok_profile: TokenizerProfile,
    volatile_rag: &mut Option<ChatMessage>,
    summary_msg: &mut Option<ChatMessage>,
    retrieved: &mut Vec<(usize, usize, ChatMessage)>,
    recent: &mut Vec<ChatMessage>,
    report: &mut ContextAssemblyReport,
) {
    let total_tokens = |rag: &Option<ChatMessage>,
                        sum: &Option<ChatMessage>,
                        ret: &[(usize, usize, ChatMessage)],
                        rec: &[ChatMessage]| {
        base_system_tokens
            .saturating_add(tools_schema_tokens)
            .saturating_add(
                rag.as_ref()
                    .map_or(0, |m| estimate_message_tokens_for_model(m, tok_profile)),
            )
            .saturating_add(
                sum.as_ref()
                    .map_or(0, |m| estimate_message_tokens_for_model(m, tok_profile)),
            )
            .saturating_add(
                ret.iter()
                    .map(|(_, _, m)| estimate_message_tokens_for_model(m, tok_profile))
                    .sum::<usize>(),
            )
            .saturating_add(
                rec.iter()
                    .map(|m| estimate_message_tokens_for_model(m, tok_profile))
                    .sum::<usize>(),
            )
    };

    // 1. Drop lowest-scoring retrieved older messages first.
    while total_tokens(volatile_rag, summary_msg, retrieved, recent) > budget_tokens
        && !retrieved.is_empty()
    {
        if let Some((drop_pos, _)) = retrieved
            .iter()
            .enumerate()
            .min_by_key(|(_, (idx, score, _))| (*score, *idx))
        {
            let (idx, _, msg) = retrieved.remove(drop_pos);
            let tok = estimate_message_tokens_for_model(&msg, tok_profile);
            report.trace.push(ContextTraceEntry {
                category: "retrieved_history".to_owned(),
                label: format!("Turn #{} ({})", idx + 1, msg.role.as_str()),
                tokens: tok,
                disposition: ContextItemDisposition::Pruned,
                reason: "Dropped lower-relevance retrieved history to fit context budget."
                    .to_owned(),
            });
        } else {
            break;
        }
    }

    // 2. Drop compressed summary if still over budget.
    if total_tokens(volatile_rag, summary_msg, retrieved, recent) > budget_tokens
        && let Some(msg) = summary_msg.take()
    {
        let tok = estimate_message_tokens_for_model(&msg, tok_profile);
        report.trace.push(ContextTraceEntry {
            category: "summary".to_owned(),
            label: "Compressed older summary".to_owned(),
            tokens: tok,
            disposition: ContextItemDisposition::Pruned,
            reason: "Dropped compressed history summary to keep latest turn within budget."
                .to_owned(),
        });
    }

    // 3. Drop volatile RAG excerpts if still over budget.
    if total_tokens(volatile_rag, summary_msg, retrieved, recent) > budget_tokens
        && let Some(msg) = volatile_rag.take()
    {
        let tok = estimate_message_tokens_for_model(&msg, tok_profile);
        report.injected_rag_chunks = 0;
        report.trace.push(ContextTraceEntry {
            category: "rag".to_owned(),
            label: "Shared project RAG excerpts".to_owned(),
            tokens: tok,
            disposition: ContextItemDisposition::Pruned,
            reason: "Dropped volatile RAG excerpts to keep latest turn within context budget."
                .to_owned(),
        });
    }

    // 4. Drop oldest messages from `recent` while preserving the latest User turn (and any tool
    //    messages following it).
    while total_tokens(volatile_rag, summary_msg, retrieved, recent) > budget_tokens {
        let Some(latest_user_idx) = recent.iter().rposition(|m| m.role == MessageRole::User) else {
            break;
        };
        if latest_user_idx == 0 {
            break;
        }
        let remove_count = recent
            .iter()
            .enumerate()
            .skip(1)
            .take(latest_user_idx.saturating_sub(1))
            .find(|(_, m)| m.role == MessageRole::User)
            .map_or(latest_user_idx, |(idx, _)| idx)
            .max(1);
        let removed: Vec<_> = recent.drain(..remove_count).collect();
        let tok: usize = removed
            .iter()
            .map(|m| estimate_message_tokens_for_model(m, tok_profile))
            .sum();
        report.trace.push(ContextTraceEntry {
            category: "recent_history".to_owned(),
            label: format!("Pruned {} recent message(s)", removed.len()),
            tokens: tok,
            disposition: ContextItemDisposition::Pruned,
            reason: "Removed older message(s) from the recent tail to fit active context budget."
                .to_owned(),
        });
    }

    // 5. If still over budget (e.g. a single oversized assistant/tool message right before/after
    //    the latest user prompt), head+tail truncate non-latest-user messages until it fits.
    let max_trunc_passes = recent.len().saturating_mul(6).max(6);
    for _ in 0..max_trunc_passes {
        let cur_total = total_tokens(volatile_rag, summary_msg, retrieved, recent);
        if cur_total <= budget_tokens {
            break;
        }
        let latest_user_idx = recent.iter().rposition(|m| m.role == MessageRole::User);
        let Some((target_idx, msg_tokens)) = recent
            .iter()
            .enumerate()
            .filter(|(idx, m)| Some(*idx) != latest_user_idx && !m.content.is_empty())
            .map(|(idx, m)| (idx, estimate_message_tokens_for_model(m, tok_profile)))
            .max_by_key(|(_, tok)| *tok)
        else {
            break;
        };
        if msg_tokens <= 16 {
            break;
        }
        let excess = cur_total.saturating_sub(budget_tokens);
        let target_msg_tokens = msg_tokens.saturating_sub(excess).saturating_sub(16);
        let current_chars = recent[target_idx].content.chars().count();
        let scaled_chars = current_chars.saturating_mul(target_msg_tokens) / msg_tokens;
        let max_chars = scaled_chars
            .min(current_chars.saturating_mul(85) / 100)
            .min(current_chars.saturating_sub(1));
        let truncated = truncate_head_tail(&recent[target_idx].content, max_chars);
        if truncated == recent[target_idx].content {
            break;
        }
        let before = msg_tokens;
        recent[target_idx].content = truncated;
        let after = estimate_message_tokens_for_model(&recent[target_idx], tok_profile);
        report.trace.push(ContextTraceEntry {
            category: "recent_history".to_owned(),
            label: format!(
                "Truncated oversized {} message",
                recent[target_idx].role.as_str()
            ),
            tokens: before.saturating_sub(after),
            disposition: ContextItemDisposition::Pruned,
            reason:
                "Truncated head+tail of oversized non-latest-user message to fit context budget."
                    .to_owned(),
        });
    }
}

fn tokenize_for_retrieval(text: &str) -> HashMap<String, usize> {
    let mut freq = HashMap::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3)
    {
        *freq.entry(word).or_insert(0) += 1;
    }
    freq
}

fn lexical_overlap_score(query_terms: &HashMap<String, usize>, candidate: &str) -> usize {
    if query_terms.is_empty() {
        return 0;
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut score = 0usize;
    for word in candidate
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::to_lowercase)
    {
        if let Some(weight) = query_terms.get(&word)
            && seen.insert(word)
        {
            score += *weight;
        }
    }
    score
}
