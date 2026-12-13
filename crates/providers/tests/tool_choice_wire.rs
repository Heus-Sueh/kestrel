//! Wire contract tests verifying backend-aware `tool_choice` serialization & safe fallback
//! (Section 6).

use std::collections::BTreeMap;

use futures_util::StreamExt;
use kestrel_core::domain::{
    ChatMessage, ChatRequest, McpServerId, MessageRole, ModelId, ProviderConfig, ProviderId,
    ProviderKind, SamplingParams, ToolDefinition,
};
use kestrel_core::ports::provider::AiProvider;
use kestrel_core::tool_reliability::{ToolChoiceCapability, ToolChoiceMode};
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sse_ok() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )
}

fn web_search_tool() -> ToolDefinition {
    ToolDefinition {
        server_id: McpServerId::new("web"),
        server_name: "Web".into(),
        name: "search".into(),
        qualified_name: "web__search".into(),
        description: "Search the web".into(),
        input_schema: json!({
            "type": "object",
            "required": ["query"],
            "properties": { "query": { "type": "string" } }
        }),
    }
}

#[tokio::test]
async fn lemonade_serializes_named_and_required_tool_choice_and_guards_unregistered_names() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_ok())
        .mount(&server)
        .await;

    let cfg = ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade".into(),
        base_url: server.uri(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: true,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };
    let provider = LemonadeProvider::new(cfg, None).unwrap();
    let model = ModelId::new("Gemma-4-E4B-it-GGUF");
    assert_eq!(
        provider.tool_calling_capabilities(&model).tool_choice,
        ToolChoiceCapability::SupportsNamedTool
    );

    // 1. Named registered tool -> serialized as OpenAI function object.
    let req_named = ChatRequest {
        model: model.clone(),
        messages: vec![ChatMessage::text(MessageRole::User, "Search uv")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: vec![web_search_tool()],
        tool_choice: Some(ToolChoiceMode::Named {
            tool_name: "web__search".into(),
        }),
        response_format: None,
    };
    let mut s1 = provider
        .chat_stream(req_named, CancellationToken::new())
        .await
        .unwrap();
    while s1.next().await.is_some() {}

    // 2. Unregistered named tool -> MUST NOT force unknown tool; falls back to "required".
    let req_unreg = ChatRequest {
        model: model.clone(),
        messages: vec![ChatMessage::text(MessageRole::User, "Search uv")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: vec![web_search_tool()],
        tool_choice: Some(ToolChoiceMode::Named {
            tool_name: "fake__unregistered".into(),
        }),
        response_format: None,
    };
    let mut s2 = provider
        .chat_stream(req_unreg, CancellationToken::new())
        .await
        .unwrap();
    while s2.next().await.is_some() {}

    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    let b1: Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(
        b1["tool_choice"],
        json!({ "type": "function", "function": { "name": "web__search" } })
    );
    let b2: Value = serde_json::from_slice(&received[1].body).unwrap();
    assert_eq!(b2["tool_choice"], json!("required"));
}

#[tokio::test]
async fn openai_compatible_falls_back_safely_when_named_tool_choice_is_unsupported() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_ok())
        .mount(&server)
        .await;

    // Loopback mock server maps to SupportsRequired (not SupportsNamedTool), so Named falls back to "required".
    let cfg = ProviderConfig {
        id: ProviderId::new("local-compat"),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "Local Compat".into(),
        base_url: server.uri(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: true,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };
    let provider = OpenAiCompatibleProvider::new(cfg, None).unwrap();
    let model = ModelId::new("local-model");
    assert_eq!(
        provider.tool_calling_capabilities(&model).tool_choice,
        ToolChoiceCapability::SupportsRequired
    );

    let req = ChatRequest {
        model,
        messages: vec![ChatMessage::text(MessageRole::User, "Search")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: vec![web_search_tool()],
        tool_choice: Some(ToolChoiceMode::Named {
            tool_name: "web__search".into(),
        }),
        response_format: None,
    };
    let mut s = provider
        .chat_stream(req, CancellationToken::new())
        .await
        .unwrap();
    while s.next().await.is_some() {}

    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let body: Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(body["tool_choice"], json!("required"));
}
