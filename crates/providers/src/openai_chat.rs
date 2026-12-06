//! Shared OpenAI-compatible chat completion request DTOs and `/models` response shapes
//! reused across [`crate::LemonadeProvider`] and [`crate::OpenAiCompatibleProvider`].

use base64::Engine as _;
use kestrel_core::domain::{ChatRequest, MessageRole};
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
}

#[derive(Debug, Serialize)]
pub(crate) struct ChatMessageDto<'a> {
    pub(crate) role: &'static str,
    pub(crate) content: ChatMessageContentDto<'a>,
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

pub(crate) fn build_chat_request_dto(request: &ChatRequest) -> ChatCompletionRequestDto<'_> {
    let mut messages: Vec<ChatMessageDto<'_>> = request
        .messages
        .iter()
        .map(|msg| {
            let content = if msg.images.is_empty() {
                ChatMessageContentDto::Text(msg.content.as_str())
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
                ChatMessageContentDto::Parts(parts)
            };
            ChatMessageDto {
                role: msg.role.as_str(),
                content,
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
            content: ChatMessageContentDto::Text(prefill),
        });
    }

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
    }
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
