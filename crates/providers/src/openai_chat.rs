//! Shared OpenAI-compatible chat completion request DTOs and `/models` response shapes
//! reused across [`crate::LemonadeProvider`] and [`crate::OpenAiCompatibleProvider`].

use base64::Engine as _;
use kestrel_core::domain::{ChatRequest, MessageRole, ResponseFormat};
use kestrel_core::tool_reliability::{BackendToolCapabilities, ToolChoiceMode};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Serialize)]
pub(crate) struct ChatCompletionRequestDto<'a> {
    pub(crate) model: &'a str,
    pub(crate) messages: Vec<ChatMessageDto<'a>>,
    pub(crate) stream: bool,
    pub(crate) stream_options: StreamOptionsDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) min_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repeat_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) stop: Vec<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<OpenAiToolDto<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_choice: Option<ToolChoiceDto<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) response_format: Option<ResponseFormatDto<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) grammar: Option<&'a str>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum ToolChoiceDto<'a> {
    Mode(&'static str),
    Named {
        #[serde(rename = "type")]
        kind: &'static str,
        function: NamedToolChoiceFunctionDto<'a>,
    },
}

#[derive(Debug, Serialize)]
pub(crate) struct NamedToolChoiceFunctionDto<'a> {
    pub(crate) name: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ResponseFormatDto<'a> {
    JsonObject,
    JsonSchema {
        json_schema: JsonSchemaFormatDto<'a>,
    },
}

#[derive(Debug, Serialize)]
pub(crate) struct JsonSchemaFormatDto<'a> {
    pub(crate) name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<&'a str>,
    pub(crate) schema: &'a serde_json::Value,
    pub(crate) strict: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct OpenAiToolDto<'a> {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) function: OpenAiFunctionDefDto<'a>,
}

#[derive(Debug, Serialize)]
pub(crate) struct OpenAiFunctionDefDto<'a> {
    pub(crate) name: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub(crate) description: &'a str,
    pub(crate) parameters: &'a serde_json::Value,
}

#[derive(Debug, Serialize)]
pub(crate) struct OpenAiToolCallDto<'a> {
    pub(crate) id: &'a str,
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) function: OpenAiToolCallFunctionDto<'a>,
}

#[derive(Debug, Serialize)]
pub(crate) struct OpenAiToolCallFunctionDto<'a> {
    pub(crate) name: &'a str,
    pub(crate) arguments: &'a str,
}

#[derive(Debug, Serialize)]
pub(crate) struct ChatMessageDto<'a> {
    pub(crate) role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) content: Option<ChatMessageContentDto<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tool_calls: Vec<OpenAiToolCallDto<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_call_id: Option<&'a str>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum ChatMessageContentDto<'a> {
    Text(&'a str),
    Parts(Vec<ChatContentPartDto<'a>>),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ChatContentPartDto<'a> {
    Text { text: &'a str },
    ImageUrl { image_url: ImageUrlDto },
}

#[derive(Debug, Serialize)]
pub(crate) struct ImageUrlDto {
    pub(crate) url: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct StreamOptionsDto {
    pub(crate) include_usage: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OpenAiModelsListDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) data: Vec<OpenAiModelEntryDto>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OpenAiModelEntryDto {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) context_length: Option<i64>,
    #[serde(default)]
    pub(crate) max_context_length: Option<i64>,
    #[serde(default)]
    pub(crate) max_model_len: Option<i64>,
}

impl OpenAiModelEntryDto {
    pub(crate) fn effective_context_length(&self) -> Option<u32> {
        self.context_length
            .or(self.max_context_length)
            .or(self.max_model_len)
            .filter(|v| *v > 0)
            .and_then(|v| u32::try_from(v).ok())
    }
}

pub(crate) fn build_chat_request_dto_with_caps<'a>(
    request: &'a ChatRequest,
    backend_caps: BackendToolCapabilities,
) -> ChatCompletionRequestDto<'a> {
    let mut messages: Vec<ChatMessageDto<'_>> = request
        .messages
        .iter()
        .map(|msg| {
            let content = if msg.images.is_empty() {
                if msg.role == MessageRole::Assistant
                    && !msg.tool_calls.is_empty()
                    && msg.content.is_empty()
                {
                    None
                } else {
                    Some(ChatMessageContentDto::Text(msg.content.as_str()))
                }
            } else {
                let mut parts = Vec::with_capacity(msg.images.len() + 1);
                if !msg.content.is_empty() {
                    parts.push(ChatContentPartDto::Text {
                        text: msg.content.as_str(),
                    });
                }
                for img in &msg.images {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
                    parts.push(ChatContentPartDto::ImageUrl {
                        image_url: ImageUrlDto {
                            url: format!("data:{};base64,{encoded}", img.mime_type),
                        },
                    });
                }
                Some(ChatMessageContentDto::Parts(parts))
            };
            let tool_calls = msg
                .tool_calls
                .iter()
                .map(|call| OpenAiToolCallDto {
                    id: call.id.as_str(),
                    kind: "function",
                    function: OpenAiToolCallFunctionDto {
                        name: call.name.as_str(),
                        arguments: call.arguments_json.as_str(),
                    },
                })
                .collect();
            ChatMessageDto {
                role: msg.role.as_str(),
                content,
                tool_calls,
                tool_call_id: msg.tool_call_id.as_deref(),
            }
        })
        .collect();

    if let Some(prefill) = request
        .assistant_prefill
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        messages.push(ChatMessageDto {
            role: MessageRole::Assistant.as_str(),
            content: Some(ChatMessageContentDto::Text(prefill)),
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }

    let tools: Vec<OpenAiToolDto<'_>> = request
        .tools
        .iter()
        .map(|tool| OpenAiToolDto {
            kind: "function",
            function: OpenAiFunctionDefDto {
                name: tool.qualified_name.as_str(),
                description: tool.description.as_str(),
                parameters: &tool.input_schema,
            },
        })
        .collect();
    let tool_choice = if tools.is_empty() {
        None
    } else {
        match request.tool_choice.as_ref() {
            None | Some(ToolChoiceMode::Auto) => Some(ToolChoiceDto::Mode("auto")),
            Some(ToolChoiceMode::None) => Some(ToolChoiceDto::Mode("none")),
            Some(ToolChoiceMode::Required) => {
                if backend_caps.tool_choice.supports(&ToolChoiceMode::Required) {
                    Some(ToolChoiceDto::Mode("required"))
                } else {
                    Some(ToolChoiceDto::Mode("auto"))
                }
            }
            Some(mode @ ToolChoiceMode::Named { tool_name }) => {
                let is_registered = request
                    .tools
                    .iter()
                    .any(|t| t.qualified_name == *tool_name || t.name == *tool_name);
                if is_registered && backend_caps.tool_choice.supports(mode) {
                    Some(ToolChoiceDto::Named {
                        kind: "function",
                        function: NamedToolChoiceFunctionDto {
                            name: tool_name.as_str(),
                        },
                    })
                } else if backend_caps.tool_choice.supports(&ToolChoiceMode::Required) {
                    Some(ToolChoiceDto::Mode("required"))
                } else {
                    Some(ToolChoiceDto::Mode("auto"))
                }
            }
        }
    };
    let (response_format, grammar) = match request.response_format.as_ref() {
        None | Some(ResponseFormat::Text) => (None, None),
        Some(ResponseFormat::JsonObject) => (Some(ResponseFormatDto::JsonObject), None),
        Some(ResponseFormat::JsonSchema {
            name,
            description,
            schema,
            strict,
        }) => (
            Some(ResponseFormatDto::JsonSchema {
                json_schema: JsonSchemaFormatDto {
                    name: name.as_str(),
                    description: description.as_deref(),
                    schema,
                    strict: *strict,
                },
            }),
            None,
        ),
        Some(ResponseFormat::Grammar { gbnf }) => (None, Some(gbnf.as_str())),
    };

    ChatCompletionRequestDto {
        model: request.model.as_str(),
        messages,
        stream: true,
        stream_options: StreamOptionsDto {
            include_usage: true,
        },
        temperature: request.params.temperature,
        top_p: request.params.top_p,
        max_tokens: request.params.max_tokens,
        top_k: request.params.top_k,
        min_p: request.params.min_p,
        repeat_penalty: request.params.repeat_penalty,
        frequency_penalty: request.params.frequency_penalty,
        presence_penalty: request.params.presence_penalty,
        stop: request.params.stop.iter().map(String::as_str).collect(),
        tools,
        tool_choice,
        response_format,
        grammar,
    }
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Serialize)]
pub(crate) struct EmbeddingsRequestDto<'a> {
    pub(crate) model: &'a str,
    pub(crate) input: &'a [String],
}

#[derive(Debug, Deserialize)]
pub(crate) struct EmbeddingsResponseDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) data: Vec<EmbeddingItemDto>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct EmbeddingItemDto {
    #[serde(default)]
    pub(crate) index: usize,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) embedding: Vec<f32>,
}

#[derive(Debug, Serialize)]
pub(crate) struct RerankRequestDto<'a> {
    pub(crate) model: &'a str,
    pub(crate) query: &'a str,
    pub(crate) documents: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) top_n: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RerankResponseDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(crate) results: Vec<RerankResultItemDto>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RerankResultItemDto {
    pub(crate) index: usize,
    pub(crate) relevance_score: f32,
}
