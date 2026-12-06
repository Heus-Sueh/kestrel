//! OpenAI-compatible Server-Sent Events (SSE) stream parser with cross-chunk `<think>` splitting.

use std::collections::VecDeque;
use std::time::Duration;

use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use kestrel_core::domain::{ChatStreamEvent, FinishReason, TokenUsage};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::provider::ChatEventStream;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::http::{classify_error_message, duration_to_ms, map_transport_error};

const OPEN_THINK_TAG: &str = "<think>";
const CLOSE_THINK_TAG: &str = "</think>";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThinkState {
    Content,
    Reasoning,
}

/// Stateful splitter routing `<think>...</think>` spans to [`ChatStreamEvent::ReasoningDelta`]
/// and regular text to [`ChatStreamEvent::ContentDelta`] across arbitrary chunk boundaries.
#[derive(Debug, Clone)]
pub struct ThinkTagSplitter {
    state: ThinkState,
    pending: String,
}

impl Default for ThinkTagSplitter {
    fn default() -> Self {
        Self::new()
    }
}

impl ThinkTagSplitter {
    /// Creates a new splitter starting in normal content mode.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: ThinkState::Content,
            pending: String::new(),
        }
    }

    /// Consumes a content chunk and returns ordered reasoning/content delta events,
    /// retaining any incomplete trailing tag prefix until more bytes arrive or [`Self::finish`] runs.
    pub fn push(&mut self, input: &str) -> Vec<ChatStreamEvent> {
        if input.is_empty() && self.pending.is_empty() {
            return Vec::new();
        }

        let mut buf = std::mem::take(&mut self.pending);
        buf.push_str(input);

        let mut events = Vec::new();
        let mut rest = buf.as_str();

        loop {
            let target = match self.state {
                ThinkState::Content => OPEN_THINK_TAG,
                ThinkState::Reasoning => CLOSE_THINK_TAG,
            };

            if let Some(pos) = rest.find(target) {
                Self::push_segment(&mut events, self.state, &rest[..pos]);
                rest = &rest[pos + target.len()..];
                self.state = match self.state {
                    ThinkState::Content => ThinkState::Reasoning,
                    ThinkState::Reasoning => ThinkState::Content,
                };
                continue;
            }

            if let Some(lt_idx) = rest.rfind('<') {
                let tail = &rest[lt_idx..];
                if tail.len() < target.len() && target.starts_with(tail) {
                    Self::push_segment(&mut events, self.state, &rest[..lt_idx]);
                    self.pending = tail.to_owned();
                    break;
                }
            }

            Self::push_segment(&mut events, self.state, rest);
            break;
        }

        events
    }

    /// Flushes any trailing partial tag prefix without dropping characters.
    pub fn finish(&mut self) -> Vec<ChatStreamEvent> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let tail = std::mem::take(&mut self.pending);
        let mut events = Vec::with_capacity(1);
        Self::push_segment(&mut events, self.state, &tail);
        events
    }

    fn push_segment(events: &mut Vec<ChatStreamEvent>, state: ThinkState, text: &str) {
        if text.is_empty() {
            return;
        }
        match (state, events.last_mut()) {
            (ThinkState::Content, Some(ChatStreamEvent::ContentDelta(prev))) => {
                prev.push_str(text);
            }
            (ThinkState::Reasoning, Some(ChatStreamEvent::ReasoningDelta(prev))) => {
                prev.push_str(text);
            }
            (ThinkState::Content, _) => events.push(ChatStreamEvent::ContentDelta(text.to_owned())),
            (ThinkState::Reasoning, _) => {
                events.push(ChatStreamEvent::ReasoningDelta(text.to_owned()))
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAiStreamChunk {
    choices: Vec<OpenAiStreamChoice>,
    usage: Option<OpenAiStreamUsage>,
    timings: Option<LlamaCppTimings>,
    error: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAiStreamChoice {
    delta: OpenAiStreamDelta,
    finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAiStreamDelta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<Vec<OpenAiStreamToolCallDelta>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAiStreamToolCallDelta {
    index: usize,
    id: Option<String>,
    function: Option<OpenAiStreamFunctionDelta>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAiStreamFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct OpenAiStreamUsage {
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    total_tokens: Option<u32>,
    tokens_per_second: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LlamaCppTimings {
    predicted_per_second: Option<f64>,
}

struct SseParserState<S> {
    inner: S,
    endpoint: String,
    splitter: ThinkTagSplitter,
    pending_events: VecDeque<Result<ChatStreamEvent, ProviderError>>,
    pending_finish_reason: Option<FinishReason>,
    idle_timeout: Duration,
    cancel: CancellationToken,
    terminated: bool,
}

/// Converts a successful OpenAI-compatible SSE `reqwest::Response` into a [`ChatEventStream`].
///
/// Enforces per-chunk `idle_timeout` and immediate abort via `cancel`.
#[must_use]
pub fn parse_openai_sse_stream(
    response: reqwest::Response,
    idle_timeout: Duration,
    cancel: CancellationToken,
) -> ChatEventStream {
    let endpoint = response.url().origin().ascii_serialization();
    let byte_stream = response.bytes_stream();
    let event_stream = byte_stream.eventsource();

    let state = SseParserState {
        inner: event_stream,
        endpoint,
        splitter: ThinkTagSplitter::new(),
        pending_events: VecDeque::new(),
        pending_finish_reason: None,
        idle_timeout,
        cancel,
        terminated: false,
    };

    Box::pin(futures_util::stream::unfold(
        state,
        |mut state| async move {
            if !state.terminated && state.cancel.is_cancelled() {
                state.pending_events.clear();
                state.terminated = true;
                return Some((Err(ProviderError::Cancelled), state));
            }
            if let Some(ev) = state.pending_events.pop_front() {
                return Some((ev, state));
            }
            if state.terminated {
                return None;
            }

            loop {
                let next_frame = tokio::select! {
                    biased;
                    () = state.cancel.cancelled() => {
                        state.terminated = true;
                        return Some((Err(ProviderError::Cancelled), state));
                    }
                    timed = tokio::time::timeout(state.idle_timeout, state.inner.next()) => {
                        match timed {
                            Ok(item) => item,
                            Err(_) => {
                                state.terminated = true;
                                return Some((
                                    Err(ProviderError::Timeout {
                                        elapsed_ms: duration_to_ms(state.idle_timeout),
                                    }),
                                    state,
                                ));
                            }
                        }
                    }
                };

                match next_frame {
                    Some(Ok(sse_event)) => {
                        let data = sse_event.data.trim();
                        if data == "[DONE]" {
                            flush_splitter(&mut state.splitter, &mut state.pending_events);
                            let finish_reason = state
                                .pending_finish_reason
                                .take()
                                .unwrap_or(FinishReason::Stop);
                            state
                                .pending_events
                                .push_back(Ok(ChatStreamEvent::Finished { finish_reason }));
                            state.terminated = true;
                            return state.pending_events.pop_front().map(|first| (first, state));
                        }

                        if data.is_empty() || sse_event.event == "ping" {
                            continue;
                        }

                        if let Err(err) = process_sse_payload(&mut state, data) {
                            state.terminated = true;
                            return Some((Err(err), state));
                        }

                        if let Some(first) = state.pending_events.pop_front() {
                            return Some((first, state));
                        }
                    }
                    Some(Err(err)) => {
                        state.terminated = true;
                        let mapped =
                            map_event_stream_error(&state.endpoint, err, state.idle_timeout);
                        return Some((Err(mapped), state));
                    }
                    None => {
                        flush_splitter(&mut state.splitter, &mut state.pending_events);
                        if let Some(finish_reason) = state.pending_finish_reason.take() {
                            state
                                .pending_events
                                .push_back(Ok(ChatStreamEvent::Finished { finish_reason }));
                        } else {
                            state
                                .pending_events
                                .push_back(Err(ProviderError::ProtocolError {
                                status: None,
                                message:
                                    "SSE stream closed before completion ([DONE] or finish_reason)"
                                        .to_owned(),
                            }));
                        }
                        state.terminated = true;
                        return state.pending_events.pop_front().map(|first| (first, state));
                    }
                }
            }
        },
    ))
}

fn process_sse_payload<S>(state: &mut SseParserState<S>, data: &str) -> Result<(), ProviderError> {
    let chunk: OpenAiStreamChunk =
        serde_json::from_str(data).map_err(|err| ProviderError::ProtocolError {
            status: None,
            message: format!("malformed SSE JSON chunk: {err}"),
        })?;

    if let Some(err_value) = chunk.error {
        let serialized = serde_json::json!({ "error": err_value }).to_string();
        return Err(classify_error_message(None, &serialized));
    }

    if let Some(choice) = chunk.choices.into_iter().next() {
        if let Some(reasoning) = choice
            .delta
            .reasoning_content
            .filter(|text| !text.is_empty())
            .or_else(|| choice.delta.reasoning.filter(|text| !text.is_empty()))
        {
            state
                .pending_events
                .push_back(Ok(ChatStreamEvent::ReasoningDelta(reasoning)));
        }

        if let Some(content) = choice.delta.content
            && !content.is_empty()
        {
            for ev in state.splitter.push(&content) {
                state.pending_events.push_back(Ok(ev));
            }
        }

        if let Some(tool_calls) = choice.delta.tool_calls {
            for tc in tool_calls {
                let (name, arguments_delta) = match tc.function {
                    Some(func) => (
                        func.name.filter(|s| !s.is_empty()),
                        func.arguments.unwrap_or_default(),
                    ),
                    None => (None, String::new()),
                };
                let id = tc.id.filter(|s| !s.is_empty());
                if id.is_some() || name.is_some() || !arguments_delta.is_empty() {
                    state
                        .pending_events
                        .push_back(Ok(ChatStreamEvent::ToolCallDelta {
                            index: tc.index,
                            id,
                            name,
                            arguments_delta,
                        }));
                }
            }
        }

        if let Some(reason) = choice.finish_reason {
            state.pending_finish_reason = Some(map_finish_reason(&reason));
        }
    }

    if let Some(usage) = extract_usage(chunk.usage, chunk.timings) {
        state
            .pending_events
            .push_back(Ok(ChatStreamEvent::Usage(usage)));
    }

    Ok(())
}

fn flush_splitter(
    splitter: &mut ThinkTagSplitter,
    pending_events: &mut VecDeque<Result<ChatStreamEvent, ProviderError>>,
) {
    for ev in splitter.finish() {
        pending_events.push_back(Ok(ev));
    }
}

fn extract_usage(
    usage: Option<OpenAiStreamUsage>,
    timings: Option<LlamaCppTimings>,
) -> Option<TokenUsage> {
    let predicted_tps = timings.and_then(|t| t.predicted_per_second);
    let usage = usage.unwrap_or_default();
    let token_usage = TokenUsage {
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
        tokens_per_second: usage.tokens_per_second.or(predicted_tps),
    };

    if token_usage.prompt_tokens.is_some()
        || token_usage.completion_tokens.is_some()
        || token_usage.total_tokens.is_some()
        || token_usage.tokens_per_second.is_some()
    {
        Some(token_usage)
    } else {
        None
    }
}

fn map_finish_reason(raw: &str) -> FinishReason {
    match raw {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "tool_calls" | "function_call" => FinishReason::ToolCalls,
        other => FinishReason::Other(other.to_owned()),
    }
}

fn map_event_stream_error(
    endpoint: &str,
    err: EventStreamError<reqwest::Error>,
    idle_timeout: Duration,
) -> ProviderError {
    match err {
        EventStreamError::Transport(req_err) => {
            map_transport_error(endpoint, req_err, idle_timeout)
        }
        EventStreamError::Utf8(utf8_err) => ProviderError::ProtocolError {
            status: None,
            message: format!("invalid UTF-8 in SSE stream: {utf8_err}"),
        },
        EventStreamError::Parser(nom_err) => ProviderError::ProtocolError {
            status: None,
            message: format!("invalid SSE framing: {nom_err}"),
        },
    }
}
