use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kestrel_core::domain::{
    McpServerConfig, McpServerId, McpServerStatus, MessageRole, ModelId, ModelListFilter,
    ProviderConfig, ProviderId, ProviderKind, ToolApprovalDecision, qualify_mcp_tool_name,
};
use kestrel_core::error::ProviderError;
use kestrel_core::events::{AppCommand, ControlEvent, RepaintSignal};
use kestrel_core::ports::provider::{AiProvider, ProviderFactory};
use kestrel_core::ports::storage::{ConversationRepository, ProviderRepository};
use kestrel_core::runtime::{AppCore, CoreDependencies, CoreHandle};
use kestrel_providers::{LemonadeProvider, StdioMcpClient};
use kestrel_storage::{SqliteStore, StrictSecretStore, TomlSettingsStore};
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const MOCK_MCP_MATH_PY: &str = r#"
import json, sys

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "e2e-math", "version": "1.0"}
            }
        }), flush=True)
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "tools": [{
                    "name": "multiply",
                    "description": "Multiplies two integers",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "a": {"type": "integer"},
                            "b": {"type": "integer"}
                        },
                        "required": ["a", "b"]
                    }
                }]
            }
        }), flush=True)
    elif method == "tools/call":
        args = (msg.get("params") or {}).get("arguments") or {}
        ans = int(args.get("a", 0)) * int(args.get("b", 0))
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "content": [{"type": "text", "text": str(ans)}],
                "isError": False
            }
        }), flush=True)
"#;

struct NoopRepaint;
impl RepaintSignal for NoopRepaint {
    fn request_repaint(&self) {}
}

struct LemonadeOnlyFactory;
impl ProviderFactory for LemonadeOnlyFactory {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Ok(Arc::new(LemonadeProvider::new(config.clone(), secret)?))
    }
}

struct TwoRoundToolResponder {
    qualified_name: String,
    round: AtomicUsize,
}

impl Respond for TwoRoundToolResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let turn = self.round.fetch_add(1, Ordering::SeqCst);
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        if turn == 0 {
            assert!(
                body["tools"].as_array().is_some_and(
                    |arr| arr.len() == 1 && arr[0]["function"]["name"] == self.qualified_name
                ),
                "round 0 request must advertise the connected MCP tool"
            );
            let chunk = json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_e2e",
                            "type": "function",
                            "function": {
                                "name": self.qualified_name,
                                "arguments": "{\"a\":7,\"b\":9}"
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse)
        } else {
            let msgs = body["messages"].as_array().expect("messages array");
            let saw_tool_63 = msgs.iter().any(|m| {
                m["role"] == "tool" && m["tool_call_id"] == "call_e2e" && m["content"] == "63"
            });
            assert!(
                saw_tool_63,
                "round 1 request must include persisted MCP tool result '63'"
            );
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"7 * 9 = 63.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse)
        }
    }
}

async fn recv_until<F>(handle: &mut CoreHandle, mut pred: F) -> ControlEvent
where
    F: FnMut(&ControlEvent) -> bool,
{
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ev = handle
                .recv_control()
                .await
                .expect("control event channel open");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("timed out waiting for control event")
}

#[tokio::test]
async fn m7c_full_stack_e2e_stdio_mcp_approval_persisted_tool_roundtrip_and_shutdown() {
    let dir = tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(dir.path().join("kestrel.db")).unwrap());
    let settings_store = Arc::new(TomlSettingsStore::new(dir.path().join("settings.toml")));
    let secret_store = Arc::new(StrictSecretStore::new("kestrel-e2e-test"));
    let mcp_client = Arc::new(StdioMcpClient::with_timeout(Duration::from_secs(10)));

    let server = MockServer::start().await;
    let pid = ProviderId::new("lemonade-local");
    let mid = ModelId::new("gemma-4-tools");
    let srv_id = McpServerId::new("math-e2e");
    let qualified = qualify_mcp_tool_name(&srv_id, "multiply");

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "gemma-4-tools" }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "gemma-4-tools",
                "downloaded": true,
                "labels": ["tools"],
                "recipe": "llamacpp"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(TwoRoundToolResponder {
            qualified_name: qualified,
            round: AtomicUsize::new(0),
        })
        .mount(&server)
        .await;

    sqlite
        .upsert_provider(ProviderConfig {
            id: pid.clone(),
            kind: ProviderKind::Lemonade,
            display_name: "Lemonade E2E".into(),
            base_url: server.uri(),
            api_prefix: "/v1".into(),
            enabled: true,
            api_key_ref: None,
            allow_insecure_http: false,
            custom_headers: BTreeMap::new(),
            custom_models: Vec::new(),
            request_timeout_secs: None,
            created_at: 1,
            updated_at: 1,
        })
        .await
        .unwrap();

    let deps = CoreDependencies::new(settings_store, sqlite.clone(), sqlite.clone(), secret_store)
        .with_model_settings(sqlite.clone())
        .with_assistants(sqlite.clone())
        .with_mcp_servers(sqlite.clone())
        .with_mcp_client(mcp_client)
        .with_provider_factory(Arc::new(LemonadeOnlyFactory));

    let (mut handle, join) = AppCore::spawn(deps, Arc::new(NoopRepaint));

    handle.send_command(AppCommand::LoadInitialState).unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::InitialStateLoaded { .. })
    })
    .await;

    handle
        .send_command(AppCommand::RefreshModels {
            provider_id: pid.clone(),
            filter: ModelListFilter::AllCatalog,
        })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ModelsListed { .. })
    })
    .await;

    // Persist and connect real python3 stdio MCP server.
    handle
        .send_command(AppCommand::UpsertMcpServer(McpServerConfig {
            id: srv_id.clone(),
            name: "Math Stdio".into(),
            command: "python3".into(),
            args: vec!["-u".into(), "-c".into(), MOCK_MCP_MATH_PY.to_owned()],
            env: BTreeMap::new(),
            enabled: true,
            created_at: 10,
            updated_at: 10,
        }))
        .unwrap();
    recv_until(
        &mut handle,
        |e| matches!(e, ControlEvent::McpServersUpdated(list) if list.len() == 1),
    )
    .await;

    handle
        .send_command(AppCommand::ConnectMcpServer { server_id: srv_id })
        .unwrap();
    recv_until(&mut handle, |e| {
        matches!(
            e,
            ControlEvent::McpServerStatusUpdated {
                status: McpServerStatus::Connected { tools },
                ..
            } if tools.len() == 1 && tools[0].name == "multiply"
        )
    })
    .await;

    // Send user prompt (lazily creates conversation).
    handle
        .send_command(AppCommand::SendMessage {
            conversation_id: None,
            content: "Multiply 7 by 9".into(),
            provider_id: pid,
            model_id: mid,
        })
        .unwrap();

    // Receive explicit approval request -> approve -> real stdio MCP executes -> final answer!
    let approval = match recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::ToolApprovalRequested(_))
    })
    .await
    {
        ControlEvent::ToolApprovalRequested(req) => req,
        _ => unreachable!(),
    };
    let conv_id = approval.conversation_id.clone();
    assert_eq!(approval.tool_name, "multiply");

    handle
        .send_command(AppCommand::RespondToolApproval {
            approval_id: approval.approval_id,
            decision: ToolApprovalDecision::Approve,
        })
        .unwrap();

    recv_until(&mut handle, |e| {
        matches!(e, ControlEvent::GenerationCompleted { .. })
    })
    .await;

    let persisted = sqlite.list_active_branch(&conv_id).await.unwrap();
    assert!(
        persisted
            .iter()
            .any(|m| m.role == MessageRole::Tool && m.content == "63"),
        "persisted branch must contain tool output '63'"
    );
    assert_eq!(
        persisted.last().map(|m| m.content.as_str()),
        Some("7 * 9 = 63.")
    );

    handle.send_command(AppCommand::Shutdown).unwrap();
    recv_until(&mut handle, |e| matches!(e, ControlEvent::ShutdownComplete)).await;
    join.await.unwrap();
    sqlite.shutdown().await.unwrap();
}
