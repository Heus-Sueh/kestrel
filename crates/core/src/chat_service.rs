//! Pure headless chat domain logic: auto-titling, capability/sampling resolution,
//! verbatim active-branch prompt assembly, and verifiable streaming checkpoint tracking.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::domain::{
    CapabilitySupport, ChatMessage, DocumentPart, ImagePart, Message, MessageId, MessageRole,
    MessageStatus, ModelCapabilities, ModelCapabilityOverrides, SamplingParams, ToolCall,
};
use crate::error::ProviderError;

/// Default title assigned to newly created empty conversations.
pub const DEFAULT_CONVERSATION_TITLE: &str = "New Chat";

/// Maximum Unicode scalar length for deterministically truncated auto-titles.
pub const MAX_AUTO_TITLE_CHARS: usize = 60;

/// Default time interval threshold for SQLite streaming checkpoints (2 seconds).
pub const DEFAULT_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(2);

/// Default newly buffered byte threshold for SQLite streaming checkpoints (2 KiB).
pub const DEFAULT_CHECKPOINT_BYTES: usize = 2048;

/// Returns current Unix timestamp in seconds (clamped safely to `i64`).
#[must_use]
pub fn unix_timestamp_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    i64::try_from(secs).unwrap_or(i64::MAX)
}

/// Deterministically derives a clean single-line title (<= 60 Unicode scalar values)
/// from the first user prompt without making any extra LLM calls.
#[must_use]
pub fn auto_title_from_prompt(prompt: &str) -> String {
    let mut normalized = String::new();
    for word in prompt.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }

    if normalized.is_empty() {
        return DEFAULT_CONVERSATION_TITLE.to_owned();
    }

    let char_count = normalized.chars().count();
    if char_count <= MAX_AUTO_TITLE_CHARS {
        return normalized;
    }

    let keep = MAX_AUTO_TITLE_CHARS.saturating_sub(1);
    let mut truncated: String = normalized.chars().take(keep).collect();
    while truncated.ends_with(' ') {
        truncated.pop();
    }
    truncated.push('…');
    truncated
}

/// Resolves effective per-model capabilities by layering durable user overrides on top of
/// provider-reported base capabilities.
#[must_use]
pub fn resolve_model_capabilities(
    base: ModelCapabilities,
    overrides: Option<&ModelCapabilityOverrides>,
    context_override: Option<u32>,
) -> ModelCapabilities {
    let mut effective = base;
    if let Some(ov) = overrides {
        if let Some(prefill) = ov.supports_assistant_prefill {
            effective.supports_assistant_prefill = prefill;
        }
        if let Some(reasoning) = ov.supports_reasoning {
            effective.supports_reasoning = reasoning;
        }
        if let Some(extended) = ov.supports_extended_samplers {
            effective.supports_extended_samplers = extended;
        }
        if let Some(vision) = ov.supports_vision {
            effective.supports_vision = vision;
        }
        if let Some(tools) = ov.supports_tools {
            effective.supports_tools = tools;
        }
        if let Some(structured) = ov.supports_structured_output {
            effective.supports_structured_output = structured;
        }
    }
    if let Some(ctx_len) = context_override {
        effective.context_length = Some(ctx_len);
    }
    effective
}

/// Resolves effective sampling parameters via dynamic precedence:
/// `Conversation > Assistant > Per-model > App Default`, then filters non-standard samplers
/// (`top_k`, `min_p`, `repeat_penalty`) unless `capabilities.supports_extended_samplers == Supported`.
#[must_use]
pub fn resolve_sampling_params(
    conversation: &SamplingParams,
    assistant: Option<&SamplingParams>,
    per_model: Option<&SamplingParams>,
    app_default: &SamplingParams,
    capabilities: ModelCapabilities,
) -> SamplingParams {
    let pick_opt_f32 = |f: fn(&SamplingParams) -> Option<f32>| {
        f(conversation)
            .or_else(|| assistant.and_then(f))
            .or_else(|| per_model.and_then(f))
            .or_else(|| f(app_default))
    };
    let pick_opt_u32 = |f: fn(&SamplingParams) -> Option<u32>| {
        f(conversation)
            .or_else(|| assistant.and_then(f))
            .or_else(|| per_model.and_then(f))
            .or_else(|| f(app_default))
    };

    let stop = if !conversation.stop.is_empty() {
        conversation.stop.clone()
    } else if let Some(list) = assistant.map(|a| &a.stop).filter(|s| !s.is_empty()) {
        list.clone()
    } else if let Some(list) = per_model.map(|m| &m.stop).filter(|s| !s.is_empty()) {
        list.clone()
    } else {
        app_default.stop.clone()
    };

    let allow_extended = capabilities.supports_extended_samplers == CapabilitySupport::Supported;

    SamplingParams {
        temperature: pick_opt_f32(|p| p.temperature),
        top_p: pick_opt_f32(|p| p.top_p),
        max_tokens: pick_opt_u32(|p| p.max_tokens),
        top_k: if allow_extended {
            pick_opt_u32(|p| p.top_k)
        } else {
            None
        },
        min_p: if allow_extended {
            pick_opt_f32(|p| p.min_p)
        } else {
            None
        },
        repeat_penalty: if allow_extended {
            pick_opt_f32(|p| p.repeat_penalty)
        } else {
            None
        },
        frequency_penalty: pick_opt_f32(|p| p.frequency_penalty),
        presence_penalty: pick_opt_f32(|p| p.presence_penalty),
        stop,
    }
}

/// Builds the verbatim outgoing provider `ChatMessage` sequence from an optional system prompt
/// and the active conversation branch (zero silent history truncation).
#[must_use]
pub fn build_chat_messages(system_prompt: &str, branch: &[Message]) -> Vec<ChatMessage> {
    build_chat_messages_with_images(system_prompt, branch, &HashMap::new())
}

/// Builds the verbatim outgoing provider `ChatMessage` sequence, hydrating any attached
/// [`ImagePart`]s onto their corresponding messages in the active branch.
#[must_use]
pub fn build_chat_messages_with_images(
    system_prompt: &str,
    branch: &[Message],
    images_by_message: &HashMap<MessageId, Vec<ImagePart>>,
) -> Vec<ChatMessage> {
    build_chat_messages_with_attachments(system_prompt, branch, images_by_message, &HashMap::new())
}

/// Consolidates all `system` messages into a single `MessageRole::System` message at index `0`,
/// preserving their original relative order and content verbatim while keeping all non-system
/// messages (`user`, `assistant`, `tool`), tool calls, tool call IDs, and attachments in exact
/// relative order.
///
/// Guarantees compatibility with strict chat templates such as Qwen3 (`System message must be at
/// the beginning.`) across all providers without rewriting or truncating any prompt content.
#[must_use]
pub fn normalize_system_messages(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut system_count = 0usize;
    let mut first_system_idx: Option<usize> = None;
    for (idx, msg) in messages.iter().enumerate() {
        if msg.role == MessageRole::System {
            system_count += 1;
            if first_system_idx.is_none() {
                first_system_idx = Some(idx);
            }
        }
    }

    // Fast path: already normalized (no system messages, or exactly one already at index 0).
    if system_count == 0 || (system_count == 1 && first_system_idx == Some(0)) {
        return messages;
    }

    let mut system_parts: Vec<String> = Vec::with_capacity(system_count);
    let mut system_images: Vec<ImagePart> = Vec::new();
    let mut non_system: Vec<ChatMessage> = Vec::with_capacity(messages.len() - system_count);

    for msg in messages {
        if msg.role == MessageRole::System {
            if !msg.content.is_empty() {
                system_parts.push(msg.content);
            }
            if !msg.images.is_empty() {
                system_images.extend(msg.images);
            }
        } else {
            non_system.push(msg);
        }
    }

    let mut normalized = Vec::with_capacity(non_system.len() + 1);
    if !system_parts.is_empty() || !system_images.is_empty() {
        normalized.push(ChatMessage {
            role: MessageRole::System,
            content: system_parts.join("\n\n"),
            images: system_images,
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }
    normalized.extend(non_system);
    normalized
}

/// Builds the verbatim outgoing provider `ChatMessage` sequence, hydrating both raster
/// [`ImagePart`]s and extracted [`DocumentPart`] text blocks onto their messages.
#[must_use]
pub fn build_chat_messages_with_attachments(
    system_prompt: &str,
    branch: &[Message],
    images_by_message: &HashMap<MessageId, Vec<ImagePart>>,
    docs_by_message: &HashMap<MessageId, Vec<DocumentPart>>,
) -> Vec<ChatMessage> {
    let mut messages = Vec::with_capacity(branch.len() + 1);
    let trimmed_system = system_prompt.trim();
    if !trimmed_system.is_empty() {
        messages.push(ChatMessage::text(
            MessageRole::System,
            trimmed_system.to_owned(),
        ));
    }

    for msg in branch {
        let images = images_by_message.get(&msg.id).cloned().unwrap_or_default();
        let docs = docs_by_message.get(&msg.id);
        let has_docs = docs.is_some_and(|d| !d.is_empty());
        let tool_calls: Vec<ToolCall> = if msg.role == MessageRole::Assistant {
            msg.metadata
                .get("tool_calls")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let tool_call_id = if msg.role == MessageRole::Tool {
            msg.metadata
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        } else {
            None
        };
        // Skip empty streaming/pending placeholders (e.g., the assistant row being generated).
        if matches!(
            msg.status,
            MessageStatus::Streaming | MessageStatus::Pending
        ) && msg.content.is_empty()
            && images.is_empty()
            && !has_docs
            && tool_calls.is_empty()
        {
            continue;
        }
        // Skip failed assistant turns with no usable text so retries send clean context.
        if msg.role == MessageRole::Assistant
            && msg.status == MessageStatus::Error
            && msg.content.is_empty()
            && images.is_empty()
            && !has_docs
            && tool_calls.is_empty()
        {
            continue;
        }

        let content = if let Some(docs) = docs
            && !docs.is_empty()
        {
            let mut combined = String::new();
            for doc in docs {
                combined.push_str("<attachment filename=\"");
                combined.push_str(&doc.filename.replace('"', "'"));
                combined.push_str("\" mime=\"");
                combined.push_str(&doc.mime_type);
                combined.push_str("\">\n");
                combined.push_str(&doc.text);
                if !doc.text.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str("</attachment>\n\n");
            }
            if !msg.content.is_empty() {
                combined.push_str(&msg.content);
            }
            combined
        } else {
            msg.content.clone()
        };

        messages.push(ChatMessage {
            role: msg.role,
            content,
            images,
            tool_calls,
            tool_call_id,
        });
    }

    normalize_system_messages(messages)
}

/// Configurable cadence policy for SQLite partial-stream checkpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointPolicy {
    pub interval: Duration,
    pub min_bytes: usize,
}

impl Default for CheckpointPolicy {
    fn default() -> Self {
        Self {
            interval: DEFAULT_CHECKPOINT_INTERVAL,
            min_bytes: DEFAULT_CHECKPOINT_BYTES,
        }
    }
}

/// Tracks newly buffered stream bytes and elapsed wall-clock time since the last SQLite checkpoint.
#[derive(Debug, Clone)]
pub struct StreamCheckpointTracker {
    policy: CheckpointPolicy,
    last_checkpoint_at: Instant,
    bytes_since_checkpoint: usize,
}

impl StreamCheckpointTracker {
    /// Initializes a tracker at stream start (`started_at`).
    #[must_use]
    pub fn new(policy: CheckpointPolicy, started_at: Instant) -> Self {
        Self {
            policy,
            last_checkpoint_at: started_at,
            bytes_since_checkpoint: 0,
        }
    }

    /// Records `added_bytes` of newly streamed UTF-8 content/reasoning and returns `true`
    /// when a SQLite checkpoint should be written immediately.
    pub fn record_bytes(&mut self, added_bytes: usize, now: Instant) -> bool {
        self.bytes_since_checkpoint = self.bytes_since_checkpoint.saturating_add(added_bytes);
        if self.bytes_since_checkpoint == 0 {
            return false;
        }
        self.bytes_since_checkpoint >= self.policy.min_bytes
            || now.saturating_duration_since(self.last_checkpoint_at) >= self.policy.interval
    }

    /// Resets buffered byte counter and updates timestamp after a checkpoint commit succeeds.
    pub fn mark_checkpointed(&mut self, now: Instant) {
        self.last_checkpoint_at = now;
        self.bytes_since_checkpoint = 0;
    }
}

/// Maps typed [`ProviderError`] variants to stable structured error codes stored in SQLite.
#[must_use]
pub const fn error_code_for_provider_error(err: &ProviderError) -> &'static str {
    match err {
        ProviderError::Unreachable { .. } => "unreachable",
        ProviderError::Unauthorized { .. } => "auth",
        ProviderError::InsecureEndpointBlocked { .. } => "insecure_endpoint",
        ProviderError::InvalidEndpoint { .. } => "invalid_endpoint",
        ProviderError::Timeout { .. } => "timeout",
        ProviderError::ModelNotFound { .. } => "model_not_found",
        ProviderError::ContextLimitExceeded { .. } => "context_limit",
        ProviderError::OutOfMemory { .. } => "out_of_memory",
        ProviderError::RateLimited { .. } => "rate_limited",
        ProviderError::Cancelled => "cancelled",
        ProviderError::Unsupported { .. } => "unsupported",
        ProviderError::ProtocolError { .. } => "protocol_error",
    }
}
