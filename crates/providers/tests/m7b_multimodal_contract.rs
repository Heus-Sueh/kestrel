use std::collections::BTreeMap;

use base64::Engine as _;
use futures_util::StreamExt;
use kestrel_core::domain::{
    ChatMessage, ChatRequest, ChatStreamEvent, ImagePart, MessageRole, ModelId, ProviderConfig,
    ProviderId, ProviderKind, SamplingParams,
};
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SAMPLE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
];

fn sse_ok_body() -> String {
    concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    )
    .to_owned()
}

#[tokio::test]
async fn lemonade_and_openai_encode_text_only_as_string_and_multimodal_as_image_url_parts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_ok_body()),
        )
        .mount(&server)
        .await;

    let lemonade = LemonadeProvider::new(
        ProviderConfig {
            id: ProviderId::new("lemonade-local"),
            display_name: "Lemonade".into(),
            kind: ProviderKind::Lemonade,
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            api_key_ref: None,
            allow_insecure_http: true,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: Some(10),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        },
        None,
    )
    .expect("build lemonade");

    let openai = OpenAiCompatibleProvider::new(
        ProviderConfig {
            id: ProviderId::new("openai-remote"),
            display_name: "OpenAI".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            api_key_ref: None,
            allow_insecure_http: true,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: Some(10),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        },
        None,
    )
    .expect("build openai");

    let req = ChatRequest {
        model: ModelId::new("gemma-4-vision"),
        messages: vec![
            ChatMessage::text(MessageRole::System, "You are concise."),
            ChatMessage {
                role: MessageRole::User,
                content: "What is shown?".into(),
                images: vec![ImagePart {
                    mime_type: "image/png".into(),
                    bytes: SAMPLE_PNG.to_vec(),
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::User,
                content: String::new(),
                images: vec![ImagePart {
                    mime_type: "image/jpeg".into(),
                    bytes: vec![0xFF, 0xD8, 0xFF, 0xE0],
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
        ],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: None,
    };

    for provider in [&lemonade as &dyn AiProvider, &openai as &dyn AiProvider] {
        let mut stream = provider
            .chat_stream(req.clone(), CancellationToken::new())
            .await
            .expect("chat stream starts");
        let mut reply = String::new();
        while let Some(ev) = stream.next().await {
            if let ChatStreamEvent::ContentDelta(chunk) = ev.expect("ok") {
                reply.push_str(&chunk);
            }
        }
        assert_eq!(reply, "OK");
    }

    let expected_png_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(SAMPLE_PNG)
    );
    let expected_jpg_url = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode([0xFF, 0xD8, 0xFF, 0xE0])
    );

    let recorded = server.received_requests().await.expect("requests");
    assert_eq!(recorded.len(), 2);

    for req_rec in recorded {
        let body: serde_json::Value = serde_json::from_slice(&req_rec.body).expect("json body");
        let msgs = body["messages"].as_array().expect("messages array");
        assert_eq!(msgs.len(), 3);

        // Text-only system message stays a plain JSON string for 100% backward compatibility.
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], "You are concise.");

        // Text + PNG message becomes OpenAI content parts array.
        assert_eq!(msgs[1]["role"], "user");
        let parts = msgs[1]["content"].as_array().expect("multimodal parts");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "What is shown?");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], expected_png_url);

        // Image-only message omits empty text part.
        let img_only_parts = msgs[2]["content"].as_array().expect("image-only parts");
        assert_eq!(img_only_parts.len(), 1);
        assert_eq!(img_only_parts[0]["type"], "image_url");
        assert_eq!(img_only_parts[0]["image_url"]["url"], expected_jpg_url);
    }
}
