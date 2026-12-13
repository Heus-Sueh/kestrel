use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use kestrel_core::domain::{
    ChatMessage, ChatRequest, ChatStreamEvent, FinishReason, McpServerConfig, McpServerId,
    MessageRole, ModelId, ProviderConfig, ProviderId, ProviderKind, SamplingParams, ToolCall,
    ToolDefinition, qualify_mcp_tool_name,
};
use kestrel_core::ports::provider::{AiProvider, McpClient};
use kestrel_providers::{LemonadeProvider, OpenAiCompatibleProvider, StdioMcpClient};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MOCK_MCP_SERVER_PY: &str = r#"
import json, os, sys

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-mcp", "version": "1.0.0"}
            }
        }
        print(json.dumps(resp), flush=True)
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "tools": [
                    {
                        "name": "echo_env",
                        "description": "Echoes input text and an env var",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"text": {"type": "string"}},
                            "required": ["text"]
                        }
                    },
                    {
                        "name": "fail_tool",
                        "description": "Returns an error payload",
                        "inputSchema": {"type": "object"}
                    }
                ]
            }
        }
        print(json.dumps(resp), flush=True)
    elif method == "tools/call":
        params = msg.get("params") or {}
        name = params.get("name")
        args = params.get("arguments") or {}
        if name == "echo_env":
            secret = os.environ.get("KESTREL_ECHO_TAG", "missing")
            resp = {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {
                    "content": [{"type": "text", "text": f"{args.get('text', '')}:{secret}"}],
                    "isError": False
                }
            }
        else:
            resp = {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {
                    "content": [{"type": "text", "text": "simulated tool failure"}],
                    "isError": True
                }
            }
        print(json.dumps(resp), flush=True)
"#;

#[tokio::test]
async fn m7c_openai_and_lemonade_serialize_tools_and_parse_streaming_tool_calls() {
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"type\":\"function\",\"function\":{\"name\":\"mcp__calc__add\",\"arguments\":\"{\\\"a\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"2,\\\"b\\\":3}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let lemonade = LemonadeProvider::new(
        ProviderConfig {
            id: ProviderId::new("lem"),
            kind: ProviderKind::Lemonade,
            display_name: "Lemonade".into(),
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 0,
            updated_at: 0,
        },
        None,
    )
    .unwrap();

    let openai = OpenAiCompatibleProvider::new(
        ProviderConfig {
            id: ProviderId::new("oai"),
            kind: ProviderKind::OpenAiCompatible,
            display_name: "OpenAI".into(),
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 0,
            updated_at: 0,
        },
        None,
    )
    .unwrap();

    let tool = ToolDefinition {
        server_id: McpServerId::new("calc"),
        server_name: "Calc".into(),
        name: "add".into(),
        qualified_name: "mcp__calc__add".into(),
        description: "Adds two numbers".into(),
        input_schema: json!({"type":"object","properties":{"a":{"type":"number"},"b":{"type":"number"}}}),
    };

    let req = ChatRequest {
        model: ModelId::new("gemma-4-tools"),
        messages: vec![
            ChatMessage::text(MessageRole::User, "Add 2 and 3"),
            ChatMessage {
                role: MessageRole::Assistant,
                content: String::new(),
                images: Vec::new(),
                tool_calls: vec![ToolCall {
                    id: "call_prev".into(),
                    name: "mcp__calc__add".into(),
                    arguments_json: "{\"a\":1,\"b\":1}".into(),
                }],
                tool_call_id: None,
            },
            ChatMessage {
                role: MessageRole::Tool,
                content: "2".into(),
                images: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: Some("call_prev".into()),
            },
        ],
        params: SamplingParams::default(),
        assistant_prefill: None,
        tools: vec![tool],
        tool_choice: None,
        response_format: None,
    };

    for provider in [&lemonade as &dyn AiProvider, &openai as &dyn AiProvider] {
        let mut stream = provider
            .chat_stream(req.clone(), CancellationToken::new())
            .await
            .expect("stream starts");
        let mut saw_id = None;
        let mut saw_name = None;
        let mut args = String::new();
        let mut finish = None;
        while let Some(item) = stream.next().await {
            match item.expect("event ok") {
                ChatStreamEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                } => {
                    assert_eq!(index, 0);
                    if let Some(i) = id {
                        saw_id = Some(i);
                    }
                    if let Some(n) = name {
                        saw_name = Some(n);
                    }
                    args.push_str(&arguments_delta);
                }
                ChatStreamEvent::Finished { finish_reason } => finish = Some(finish_reason),
                _ => {}
            }
        }
        assert_eq!(saw_id.as_deref(), Some("call_abc"));
        assert_eq!(saw_name.as_deref(), Some("mcp__calc__add"));
        assert_eq!(args, "{\"a\":2,\"b\":3}");
        assert_eq!(finish, Some(FinishReason::ToolCalls));
    }

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for req_wire in requests {
        let body: Value = serde_json::from_slice(&req_wire.body).unwrap();
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "mcp__calc__add");
        // Assistant message with tool_calls and empty text omits content and includes tool_calls.
        assert!(body["messages"][1].get("content").is_none());
        assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "call_prev");
        // Tool role message includes tool_call_id and content.
        assert_eq!(body["messages"][2]["role"], "tool");
        assert_eq!(body["messages"][2]["tool_call_id"], "call_prev");
        assert_eq!(body["messages"][2]["content"], "2");
    }
}

#[tokio::test]
async fn m7c_stdio_mcp_client_real_subprocess_initialize_list_call_and_disconnect() {
    let client = StdioMcpClient::with_timeout(Duration::from_secs(10));
    let mut env = BTreeMap::new();
    env.insert("KESTREL_ECHO_TAG".to_owned(), "ok-tag".to_owned());

    let cfg = McpServerConfig {
        id: McpServerId::new("mock-py"),
        name: "Mock Python MCP".into(),
        command: "python3".into(),
        args: vec!["-u".into(), "-c".into(), MOCK_MCP_SERVER_PY.to_owned()],
        env,
        enabled: true,
        created_at: 1,
        updated_at: 1,
    };

    let tools = client
        .connect_and_list_tools(cfg.clone(), CancellationToken::new())
        .await
        .expect("connect_and_list_tools should succeed");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "echo_env");
    assert_eq!(
        tools[0].qualified_name,
        qualify_mcp_tool_name(&cfg.id, "echo_env")
    );

    let res = client
        .call_tool(
            cfg.clone(),
            "tc-1".into(),
            "echo_env".into(),
            json!({"text": "hello"}),
            CancellationToken::new(),
        )
        .await
        .expect("call_tool echo_env should succeed");
    assert!(!res.is_error);
    assert_eq!(res.tool_call_id, "tc-1");
    assert_eq!(res.content, "hello:ok-tag");

    let err_res = client
        .call_tool(
            cfg.clone(),
            "tc-2".into(),
            "fail_tool".into(),
            json!({}),
            CancellationToken::new(),
        )
        .await
        .expect("call_tool fail_tool should return ToolExecutionResult with is_error=true");
    assert!(err_res.is_error);
    assert!(err_res.content.contains("simulated tool failure"));

    client.disconnect_all().await;
}
