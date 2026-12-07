//! Small-model-friendly Context Engine for `kestrel-core`:
//! Dynamic Context Budget, Context Pruning, Prompt Deduplication,
//! Selective History Retrieval, Context Compression, and UTF-8-safe document chunking.

use std::collections::{HashMap, HashSet};

use crate::domain::{ChatMessage, MessageRole, ProjectChunkHit};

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

    /// Available input token budget after subtracting the completion output reserve.
    #[must_use]
    pub fn input_budget_tokens(&self) -> usize {
        self.max_context_tokens
            .saturating_sub(self.output_reserve_tokens)
            .max(256)
    }
}

/// Observable telemetry returned by [`assemble_context`] for testing and diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextAssemblyReport {
    pub budget_tokens: usize,
    pub estimated_prompt_tokens: usize,
    pub pruned_tool_messages: usize,
    pub compressed_messages: usize,
    pub retrieved_historical_messages: usize,
    pub injected_rag_chunks: usize,
    pub deduplicated_chunks: usize,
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
            // Prefer breaking on a paragraph or newline within the last 35% of the window.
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

/// Applies Dynamic Context Budget, Prompt Deduplication, Context Pruning,
/// Selective History Retrieval, and Context Compression to an outgoing chat history.
#[must_use]
pub fn assemble_context(
    messages: Vec<ChatMessage>,
    rag_chunks: &[ProjectChunkHit],
    current_query: &str,
    config: &ContextBudgetConfig,
) -> (Vec<ChatMessage>, ContextAssemblyReport) {
    let budget = config.input_budget_tokens();
    let mut report = ContextAssemblyReport {
        budget_tokens: budget,
        ..Default::default()
    };

    // Separate leading system message(s) from conversational turns.
    let mut system_messages: Vec<ChatMessage> = Vec::new();
    let mut turns: Vec<ChatMessage> = Vec::new();
    for msg in messages {
        if msg.role == MessageRole::System && turns.is_empty() {
            system_messages.push(msg);
        } else {
            turns.push(msg);
        }
    }

    // 1. Prompt Deduplication + Budgeted RAG injection from shared project files.
    let rag_budget = ((budget as f32) * config.max_rag_budget_ratio) as usize;
    let mut seen_chunk_keys: HashSet<(String, u32)> = HashSet::new();
    let mut seen_chunk_bodies: HashSet<String> = HashSet::new();
    // Seed body dedup with any content already present in the recent turns so we never re-inject identical text.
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
    }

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
    for msg in turns.iter_mut().take(tail_start) {
        if msg.role == MessageRole::Tool
            && msg.content.chars().count() > config.max_tool_output_chars_historical
        {
            let original_bytes = msg.content.len();
            let preview = truncate_chars(&msg.content, config.max_tool_output_chars_historical);
            msg.content =
                format!("{preview}\n[pruned historical tool output: {original_bytes} bytes total]");
            report.pruned_tool_messages += 1;
        }
    }

    let system_tokens: usize = system_messages.iter().map(estimate_message_tokens).sum();
    let turns_tokens: usize = turns.iter().map(estimate_message_tokens).sum();
    let trigger_tokens = ((budget as f32) * config.compression_trigger_ratio) as usize;

    // Fast path: everything fits comfortably below the compression trigger.
    if system_tokens + turns_tokens <= trigger_tokens
        || turns.len() <= config.recent_verbatim_messages
    {
        let mut out = system_messages;
        out.extend(turns);
        report.estimated_prompt_tokens = out.iter().map(estimate_message_tokens).sum();
        return (out, report);
    }

    // 3. Dynamic Context Budget + Selective History Retrieval + Context Compression.
    let split_at = turns.len().saturating_sub(config.recent_verbatim_messages);
    let (older, recent) = turns.split_at(split_at);
    let recent_tokens: usize = recent.iter().map(estimate_message_tokens).sum();
    let remaining_for_history = budget.saturating_sub(system_tokens + recent_tokens);

    // Score older messages by lexical token overlap with the current user query.
    let query_terms = tokenize_for_retrieval(current_query);
    let mut scored_indices: Vec<(usize, usize)> = older
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.content.trim().is_empty())
        .map(|(idx, m)| (idx, lexical_overlap_score(&query_terms, &m.content)))
        .filter(|(_, score)| *score > 0)
        .collect();
    scored_indices.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    // Reserve ~35% of remaining history budget for a concise chronological summary of compressed turns.
    let summary_reserve = (remaining_for_history / 3).min(384);
    let retrieval_budget = remaining_for_history.saturating_sub(summary_reserve);

    let mut selected_older: HashSet<usize> = HashSet::new();
    let mut used_retrieval = 0usize;
    for (idx, _) in scored_indices {
        let msg_tokens = estimate_message_tokens(&older[idx]);
        if used_retrieval + msg_tokens <= retrieval_budget {
            selected_older.insert(idx);
            used_retrieval += msg_tokens;
        }
    }

    let mut compressed_lines: Vec<String> = Vec::new();
    for (idx, msg) in older.iter().enumerate() {
        if selected_older.contains(&idx) {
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
        out.push(ChatMessage::text(MessageRole::System, summary_body));
    }

    // Re-insert selectively retrieved older turns in original chronological order.
    let mut selected_sorted: Vec<usize> = selected_older.into_iter().collect();
    selected_sorted.sort_unstable();
    report.retrieved_historical_messages = selected_sorted.len();
    for idx in selected_sorted {
        out.push(older[idx].clone());
    }
    out.extend(recent.iter().cloned());

    report.estimated_prompt_tokens = out.iter().map(estimate_message_tokens).sum();
    (out, report)
}

fn normalize_dedup_key(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
