//! M9 Provider wire contract tests (deterministic `wiremock`):
//! Proves `response_format` (`json_schema`, `json_object`) and `grammar` (GBNF)
//! serialization across `LemonadeProvider` and `OpenAiCompatibleProvider`, plus
//! Lemonade `llamacpp` `supports_structured_output` capability resolution.

use futures_util::StreamExt;
use kestrel_core::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, MessageRole, ModelId,
    ModelListFilter, ProviderConfig, ProviderId, ProviderKind, ResponseFormat, SamplingParams,
};
use kestrel_core::ports::provider::AiProvider;
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sse_json_reply(payload: &str) -> ResponseTemplate {
    let chunk = json!({
        "choices": [{
            "index": 0,
            "delta": { "content": payload },
            "finish_reason": "stop"
        }]
    });
    let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

#[tokio::test]
async fn lemonade_serializes_json_schema_response_format_and_infers_structured_capability() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "Gemma-4-E4B-it-GGUF",
                "recipe": "llamacpp",
                "downloaded": true,
                "labels": ["tools"]
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_json_reply(r#"{"status":"ok"}"#))
        .mount(&server)
        .await;

    let cfg = ProviderConfig {
        id: ProviderId::new("lemonade-test"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade Test".into(),
        base_url: server.uri(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: true,
        custom_headers: Default::default(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };
    let provider = LemonadeProvider::new(cfg, None).unwrap();

    // 1. `llamacpp` recipe resolves `supports_structured_output == Supported`.
    let models = provider
        .list_models(ModelListFilter::InstalledOnly, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(
        models[0].capabilities.supports_structured_output,
        CapabilitySupport::Supported
    );

    // 2. `ResponseFormat::JsonSchema` serializes to OpenAI/Lemonade `response_format` wire object.
    let schema = json!({
        "type": "object",
        "required": ["status"],
        "properties": { "status": { "type": "string" } }
    });
    let req = ChatRequest {
        model: ModelId::new("Gemma-4-E4B-it-GGUF"),
        messages: vec![ChatMessage::text(MessageRole::User, "Ping")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: Some(ResponseFormat::JsonSchema {
            name: "ping_result".into(),
            description: Some("Ping status payload".into()),
            schema: schema.clone(),
            strict: true,
        }),
    };

    let mut stream = provider
        .chat_stream(req, CancellationToken::new())
        .await
        .unwrap();
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let ChatStreamEvent::ContentDelta(c) = ev.unwrap() {
            text.push_str(&c);
        }
    }
    assert_eq!(text, r#"{"status":"ok"}"#);

    let received = server.received_requests().await.unwrap();
    let post_req = received
        .iter()
        .find(|r| r.method == "POST")
        .expect("expected POST /v1/chat/completions");
    let body: Value = serde_json::from_slice(&post_req.body).unwrap();
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(
        body["response_format"]["json_schema"]["name"],
        "ping_result"
    );
    assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    assert_eq!(body["response_format"]["json_schema"]["schema"], schema);
    assert!(body.get("grammar").is_none());
}

#[tokio::test]
async fn openai_compatible_serializes_json_object_and_gbnf_grammar_wire_formats() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(sse_json_reply(r#"{"answer":42}"#))
        .mount(&server)
        .await;

    let cfg = ProviderConfig {
        id: ProviderId::new("remote-test"),
        kind: ProviderKind::OpenAiCompatible,
        display_name: "Remote Test".into(),
        base_url: server.uri(),
        api_prefix: "/v1".into(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: true,
        custom_headers: Default::default(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 1,
        updated_at: 1,
    };
    let provider = OpenAiCompatibleProvider::new(cfg, None).unwrap();

    // Request 1: `JsonObject`
    let req_obj = ChatRequest {
        model: ModelId::new("llama-3.2-3b"),
        messages: vec![ChatMessage::text(MessageRole::User, "Answer in JSON")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: Some(ResponseFormat::JsonObject),
    };
    let mut s1 = provider
        .chat_stream(req_obj, CancellationToken::new())
        .await
        .unwrap();
    while s1.next().await.is_some() {}

    // Request 2: raw GBNF `Grammar`
    let gbnf = r#"root ::= "{\"answer\":" [0-9]+ "}""#;
    let req_gbnf = ChatRequest {
        model: ModelId::new("llama-3.2-3b"),
        messages: vec![ChatMessage::text(MessageRole::User, "Answer with GBNF")],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: Vec::new(),
        tool_choice: None,
        response_format: Some(ResponseFormat::Grammar {
            gbnf: gbnf.to_owned(),
        }),
    };
    let mut s2 = provider
        .chat_stream(req_gbnf, CancellationToken::new())
        .await
        .unwrap();
    while s2.next().await.is_some() {}

    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);

    let b1: Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(b1["response_format"], json!({ "type": "json_object" }));
    assert!(b1.get("grammar").is_none());

    let b2: Value = serde_json::from_slice(&received[1].body).unwrap();
    assert!(b2.get("response_format").is_none());
    assert_eq!(b2["grammar"], gbnf);
}
