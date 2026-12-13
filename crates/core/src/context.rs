//! Small-model-friendly Context Engine for `kestrel-core`:
//! Dynamic & Adaptive Context Management, Context Observability, Context Pruning,
//! Prompt Deduplication, Selective History Retrieval, Context Compression, and UTF-8 chunking.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::{ChatMessage, MessageRole, ProjectChunkHit, ToolDefinition};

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
}

impl ContextBudgetConfig {
    /// Derives a safe dynamic context budget from the resolved model context window.
    #[must_use]
    pub fn for_context_length(context_length: Option<u32>, max_output_tokens: Option<u32>) -> Self {
        let max_context_tokens = context_length
            .map(|c| c as usize)
            .filter(|c| *c >= 512)
            .unwrap_or(8192);
        let default_reserve = (max_context_tokens / 4).clamp(256, 1536);
        let output_reserve_tokens = max_output_tokens
            .map(|m| (m as usize).min(max_context_tokens / 2))
            .unwrap_or(default_reserve)
            .max(128);
        Self {
            max_context_tokens,
            output_reserve_tokens,
            compression_trigger_ratio: 0.75,
            max_tool_output_chars_historical: 600,
            recent_verbatim_messages: 6,
            max_rag_budget_ratio: 0.25,
        }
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
    if text.is_empty() {
        return 0;
    }
    let chars = text.chars().count();
    chars.saturating_mul(2).div_ceil(7).max(1)
}

/// Conservative token estimate for a single [`ChatMessage`].
#[must_use]
pub fn estimate_message_tokens(msg: &ChatMessage) -> usize {
    let mut tokens = 6 + estimate_tokens(&msg.content);
    for tc in &msg.tool_calls {
        tokens += 6 + estimate_tokens(&tc.name) + estimate_tokens(&tc.arguments_json);
    }
    // Vision images consume roughly ~256 tokens each as a conservative heuristic.
    tokens += msg.images.len().saturating_mul(256);
    tokens
}

/// Conservative token estimate for advertised tool schemas sent alongside the prompt.
#[must_use]
pub fn estimate_tools_tokens(tools: &[ToolDefinition]) -> usize {
    tools
        .iter()
        .map(|t| {
            16 + estimate_tokens(&t.qualified_name)
                + estimate_tokens(&t.description)
                + estimate_tokens(&t.input_schema.to_string())
        })
        .sum()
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
        if msg.role == MessageRole::System && turns.is_empty() {
            system_messages.push(msg);
        } else {
            turns.push(msg);
        }
    }

    let profile = detect_task_profile(turns.len(), tools.len(), rag_chunks.len());
    let needs_history = query_depends_on_history(current_query);
    let (config, profile_reason) = base_config.adapted_for(profile, needs_history);

    let tools_schema_tokens = estimate_tools_tokens(tools);
    let budget = config
        .input_budget_tokens()
        .saturating_sub(tools_schema_tokens)
        .max(128);

    let mut report = ContextAssemblyReport {
        profile,
        profile_reason,
        max_context_tokens: config.max_context_tokens,
        budget_tokens: config.input_budget_tokens(),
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
            reason: "Model supports tool calling; reserved schema tokens before history."
                .to_owned(),
        });
    }

    let base_system_tokens: usize = system_messages.iter().map(estimate_message_tokens).sum();
    report.category_tokens.system_and_project = base_system_tokens;
    if base_system_tokens > 0 {
        report.trace.push(ContextTraceEntry {
            category: "system".to_owned(),
            label: "System & Project Instructions".to_owned(),
            tokens: base_system_tokens,
            disposition: ContextItemDisposition::Included,
            reason: "Critical instructions always prioritized first.".to_owned(),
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

    if !rag_sections.is_empty() {
        let rag_block = format!(
            "Relevant excerpts from shared project files:\n\n{}",
            rag_sections.join("\n\n")
        );
        if let Some(sys) = system_messages.first_mut() {
            if !sys.content.is_empty() {
                sys.content.push_str("\n\n");
            }
            sys.content.push_str(&rag_block);
        } else {
            system_messages.push(ChatMessage::text(MessageRole::System, rag_block));
        }
    }

    // 2. Context Pruning: trim oversized historical MessageRole::Tool outputs outside the recent tail.
    let tail_start = turns.len().saturating_sub(config.recent_verbatim_messages);
    for (idx, msg) in turns.iter_mut().take(tail_start).enumerate() {
        if msg.role == MessageRole::Tool
            && msg.content.chars().count() > config.max_tool_output_chars_historical
        {
            let before_tokens = estimate_message_tokens(msg);
            let original_bytes = msg.content.len();
            let preview = truncate_chars(&msg.content, config.max_tool_output_chars_historical);
            msg.content =
                format!("{preview}\n[pruned historical tool output: {original_bytes} bytes total]");
            let after_tokens = estimate_message_tokens(msg);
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

    let system_tokens: usize = system_messages.iter().map(estimate_message_tokens).sum();
    let mut turns_tokens: usize = turns.iter().map(estimate_message_tokens).sum();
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
        let removed_tokens: usize = removed.iter().map(estimate_message_tokens).sum();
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
        report.category_tokens.recent_history = turns_tokens;
        if !turns.is_empty() {
            report.trace.push(ContextTraceEntry {
                category: "recent_history".to_owned(),
                label: format!("{} conversation message(s)", turns.len()),
                tokens: turns_tokens,
                disposition: ContextItemDisposition::Included,
                reason: "Full active branch fits comfortably within trigger budget.".to_owned(),
            });
        }
        let mut out = system_messages;
        out.extend(turns);
        let msg_tokens: usize = out.iter().map(estimate_message_tokens).sum();
        report.estimated_prompt_tokens = msg_tokens + tools_schema_tokens;
        report.remaining_budget_tokens = report
            .budget_tokens
            .saturating_sub(report.estimated_prompt_tokens);
        return (out, report);
    }

    // 3. Dynamic Context Budget + Selective History Retrieval + Context Compression.
    let split_at = turns.len().saturating_sub(config.recent_verbatim_messages);
    let (older, recent) = turns.split_at(split_at);
    let recent_tokens: usize = recent.iter().map(estimate_message_tokens).sum();
    report.category_tokens.recent_history = recent_tokens;
    report.trace.push(ContextTraceEntry {
        category: "recent_history".to_owned(),
        label: format!("Last {} message(s) verbatim", recent.len()),
        tokens: recent_tokens,
        disposition: ContextItemDisposition::Included,
        reason: format!("Preserved verbatim tail for {} profile.", profile.label()),
    });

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
        let msg_tokens = estimate_message_tokens(&older[idx]);
        if used_retrieval + msg_tokens <= retrieval_budget {
            selected_older.insert(idx, score);
            used_retrieval += msg_tokens;
        }
    }
    report.category_tokens.retrieved_history = used_retrieval;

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

    let mut out = system_messages;
    if !compressed_lines.is_empty() {
        let mut summary_body = String::from(
            "[Compressed earlier conversation summary (full transcript preserved in SQLite):]\n",
        );
        let max_summary_chars = (summary_reserve.max(128)) * 3;
        for line in compressed_lines {
            if summary_body.len() + line.len() + 1 > max_summary_chars {
                summary_body.push_str("- ...");
                break;
            }
            summary_body.push_str(&line);
            summary_body.push('\n');
        }
        let summary_msg = ChatMessage::text(MessageRole::System, summary_body);
        let summary_tokens = estimate_message_tokens(&summary_msg);
        report.category_tokens.compressed_summary = summary_tokens;
        report.trace.push(ContextTraceEntry {
            category: "summary".to_owned(),
            label: format!("Compressed {} older message(s)", report.compressed_messages),
            tokens: summary_tokens,
            disposition: ContextItemDisposition::Compressed,
            reason: "Older low-overlap turns condensed to stay within context budget.".to_owned(),
        });
        out.push(summary_msg);
    }

    let mut selected_sorted: Vec<(usize, usize)> = selected_older.into_iter().collect();
    selected_sorted.sort_unstable_by_key(|(idx, _)| *idx);
    report.retrieved_historical_messages = selected_sorted.len();
    for (idx, score) in selected_sorted {
        let msg = older[idx].clone();
        let tok = estimate_message_tokens(&msg);
        report.trace.push(ContextTraceEntry {
            category: "retrieved_history".to_owned(),
            label: format!("Turn #{} ({})", idx + 1, msg.role.as_str()),
            tokens: tok,
            disposition: ContextItemDisposition::Included,
            reason: format!("Selective history retrieval matched query (lexical overlap={score})."),
        });
        out.push(msg);
    }
    out.extend(recent.iter().cloned());

    let msg_tokens: usize = out.iter().map(estimate_message_tokens).sum();
    report.estimated_prompt_tokens = msg_tokens + tools_schema_tokens;
    report.remaining_budget_tokens = report
        .budget_tokens
        .saturating_sub(report.estimated_prompt_tokens);
    (out, report)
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
