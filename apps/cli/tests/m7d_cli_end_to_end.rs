use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicUsize, Ordering};

use kestrel_cli::{CliCommand, CliIo, CliParseError, ToolApprovalPolicy, parse_args, run_cli};
use kestrel_core::domain::{
    ExportFormat, McpServerConfig, McpServerId, ProviderConfig, ProviderId, ProviderKind,
    qualify_mcp_tool_name,
};
use kestrel_core::ports::storage::{
    ConversationRepository, McpServerRepository, ProviderRepository,
};
use kestrel_storage::SqliteStore;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const MOCK_CLI_MCP_PY: &str = r#"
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
                "serverInfo": {"name": "cli-mcp", "version": "1.0"}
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
                    "name": "double",
                    "description": "Doubles an integer",
                    "inputSchema": {
                        "type": "object",
                        "properties": {"n": {"type": "integer"}},
                        "required": ["n"]
                    }
                }]
            }
        }), flush=True)
    elif method == "tools/call":
        args = (msg.get("params") or {}).get("arguments") or {}
        val = int(args.get("n", 0)) * 2
        print(json.dumps({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "content": [{"type": "text", "text": str(val)}],
                "isError": False
            }
        }), flush=True)
"#;

fn os_args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

async fn exec_cli(args: &[&str], stdin_prompt: Option<&str>) -> (String, String) {
    let parsed = parse_args(os_args(args)).expect("args parse");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    {
        let mut io = CliIo {
            stdout: &mut stdout,
            stderr: &mut stderr,
            stdin_prompt: stdin_prompt.map(str::to_owned),
            cancel: CancellationToken::new(),
            prompt_tool_approval: Box::new(|_| false),
        };
        run_cli(parsed, &mut io).await.expect("cli command ok");
    }
    (
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

#[test]
fn m7d_cli_argument_parser_covers_subcommands_flags_and_errors() {
    let parsed = parse_args(os_args(&[
        "--data-dir",
        "/tmp/kestrel-cli",
        "--json",
        "chat",
        "--model=gemma-4",
        "--mcp",
        "--yes-approve-tools",
        "hello",
        "world",
    ]))
    .unwrap();
    assert!(parsed.global.json);
    assert_eq!(
        parsed.global.data_dir.as_deref(),
        Some(std::path::Path::new("/tmp/kestrel-cli"))
    );
    match parsed.command {
        CliCommand::Chat(args) => {
            assert_eq!(args.model.as_deref(), Some("gemma-4"));
            assert!(args.enable_mcp);
            assert_eq!(args.tool_policy, ToolApprovalPolicy::Approve);
            assert_eq!(args.prompt.as_deref(), Some("hello world"));
        }
        other => panic!("expected Chat, got {other:?}"),
    }

    let exp = parse_args(os_args(&[
        "conversations",
        "export",
        "conv-1",
        "--format",
        "json",
        "--output=/tmp/out.json",
    ]))
    .unwrap();
    assert_eq!(
        exp.command,
        CliCommand::ConversationsExport {
            conversation_id: "conv-1".into(),
            format: ExportFormat::Json,
            output: Some(std::path::PathBuf::from("/tmp/out.json")),
        }
    );

    // Default chat tool policy is Deny (never auto-approve).
    let default_chat = parse_args(os_args(&["chat", "hi"])).unwrap();
    match default_chat.command {
        CliCommand::Chat(args) => assert_eq!(args.tool_policy, ToolApprovalPolicy::Deny),
        other => panic!("expected Chat, got {other:?}"),
    }

    // Conflicting --ephemeral + --conversation rejected.
    assert!(matches!(
        parse_args(os_args(&[
            "chat",
            "--ephemeral",
            "--conversation",
            "c1",
            "hi"
        ])),
        Err(CliParseError::ConflictingFlags(_))
    ));

    // Invalid tool policy rejected.
    assert!(matches!(
        parse_args(os_args(&["chat", "--tool-policy", "auto", "hi"])),
        Err(CliParseError::InvalidValue { .. })
    ));
}

#[tokio::test]
async fn m7d_cli_chat_persisted_search_export_and_ephemeral_zero_sqlite() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().to_string_lossy().into_owned();
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "version": "2026.42.1",
            "all_models_loaded": [{ "model_name": "gemma-4-cli" }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{
                "id": "gemma-4-cli",
                "downloaded": true,
                "labels": ["reasoning"],
                "recipe": "llamacpp"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(concat!(
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Quantum telemetry confirmed.\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                )),
        )
        .mount(&server)
        .await;

    // Seed provider pointing to wiremock server.
    {
        let store = SqliteStore::open(dir.path().join("kestrel.db")).unwrap();
        store
            .upsert_provider(ProviderConfig {
                id: ProviderId::new("lemonade-local"),
                kind: ProviderKind::Lemonade,
                display_name: "Lemonade Mock".into(),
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
        store.shutdown().await.unwrap();
    }

    // 1. providers list & probe + models list + assistants list
    let (prov_json, _) = exec_cli(
        &["--data-dir", &data_dir, "--json", "providers", "list"],
        None,
    )
    .await;
    let provs: Value = serde_json::from_str(&prov_json).unwrap();
    assert_eq!(provs.as_array().unwrap().len(), 1);
    assert_eq!(provs[0]["id"], "lemonade-local");

    let (probe_json, _) = exec_cli(
        &["--data-dir", &data_dir, "--json", "providers", "probe"],
        None,
    )
    .await;
    let probes: Value = serde_json::from_str(&probe_json).unwrap();
    assert_eq!(probes[0]["healthy"], true);

    let (models_out, _) =
        exec_cli(&["--data-dir", &data_dir, "models", "list", "--all"], None).await;
    assert!(models_out.contains("gemma-4-cli"));

    let (asst_json, _) = exec_cli(
        &["--data-dir", &data_dir, "--json", "assistants", "list"],
        None,
    )
    .await;
    let assts: Value = serde_json::from_str(&asst_json).unwrap();
    assert!(!assts.as_array().unwrap().is_empty());

    // 2. Ephemeral chat via stdin leaves ZERO conversations in SQLite.
    let (eph_out, eph_err) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "chat",
            "--ephemeral",
            "--show-reasoning",
            "-",
        ],
        Some("Secret ephemeral prompt"),
    )
    .await;
    assert!(eph_out.contains("Quantum telemetry confirmed."));
    assert!(eph_err.contains("plan"));
    {
        let store = SqliteStore::open(dir.path().join("kestrel.db")).unwrap();
        assert!(store.list_conversations().await.unwrap().is_empty());
        store.shutdown().await.unwrap();
    }

    // 3. Persisted chat -> list -> show -> FTS5 search -> export md & json file.
    let (chat_json, _) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "--json",
            "chat",
            "Check quantum telemetry status",
        ],
        None,
    )
    .await;
    let chat_val: Value = serde_json::from_str(&chat_json).unwrap();
    let conv_id = chat_val["conversation_id"].as_str().unwrap().to_owned();
    assert_eq!(chat_val["content"], "Quantum telemetry confirmed.");

    let (list_out, _) = exec_cli(&["--data-dir", &data_dir, "conversations", "list"], None).await;
    assert!(list_out.contains(&conv_id));

    let (show_out, _) = exec_cli(
        &["--data-dir", &data_dir, "conversations", "show", &conv_id],
        None,
    )
    .await;
    assert!(show_out.contains("Quantum telemetry confirmed."));

    let (search_json, _) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "--json",
            "conversations",
            "search",
            "Quantum",
        ],
        None,
    )
    .await;
    let hits: Value = serde_json::from_str(&search_json).unwrap();
    let hits_arr = hits.as_array().unwrap();
    assert!(!hits_arr.is_empty());
    assert!(hits_arr.iter().all(|h| h["conversation_id"] == conv_id));

    let export_path = dir.path().join("exported.json");
    let export_path_str = export_path.to_string_lossy().into_owned();
    let _ = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "conversations",
            "export",
            &conv_id,
            "--format",
            "json",
            "--output",
            &export_path_str,
        ],
        None,
    )
    .await;
    let exported_raw = std::fs::read_to_string(&export_path).unwrap();
    assert!(exported_raw.contains("Quantum telemetry confirmed."));

    // 4. M8 CLI projects create/list & jobs list.
    let (created_json, _) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "--json",
            "projects",
            "create",
            "CLI Workspace",
            "--goal",
            "Verify M8 CLI",
            "--instructions",
            "Be crisp.",
        ],
        None,
    )
    .await;
    let created_proj: Value = serde_json::from_str(&created_json).unwrap();
    assert_eq!(created_proj["name"], "CLI Workspace");

    let (proj_list_json, _) = exec_cli(
        &["--data-dir", &data_dir, "--json", "projects", "list"],
        None,
    )
    .await;
    let proj_list: Value = serde_json::from_str(&proj_list_json).unwrap();
    assert_eq!(proj_list.as_array().unwrap().len(), 1);

    let (jobs_json, _) = exec_cli(&["--data-dir", &data_dir, "--json", "jobs", "list"], None).await;
    let jobs_list: Value = serde_json::from_str(&jobs_json).unwrap();
    assert!(jobs_list.is_array());
}

struct CliMcpResponder {
    qualified_name: String,
    calls: AtomicUsize,
}

impl Respond for CliMcpResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let turn = self.calls.fetch_add(1, Ordering::SeqCst);
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        let last_tool = msgs.iter().rev().find(|m| m["role"] == "tool");
        if let Some(tool_msg) = last_tool {
            let text = tool_msg["content"].as_str().unwrap_or("");
            let reply = if text == "42" {
                "Doubled result is 42."
            } else {
                "Tool was denied."
            };
            let chunk = json!({
                "choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]
            });
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        } else {
            let call_id = format!("call_cli_{turn}");
            let chunk = json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": call_id,
                            "type": "function",
                            "function": {
                                "name": self.qualified_name,
                                "arguments": "{\"n\":21}"
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            });
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }
    }
}

#[tokio::test]
async fn m7d_cli_mcp_probe_default_deny_and_explicit_approve_roundtrip() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().to_string_lossy().into_owned();
    let server = MockServer::start().await;
    let srv_id = McpServerId::new("cli-doubler");
    let qualified = qualify_mcp_tool_name(&srv_id, "double");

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
        .respond_with(CliMcpResponder {
            qualified_name: qualified,
            calls: AtomicUsize::new(0),
        })
        .mount(&server)
        .await;

    {
        let store = SqliteStore::open(dir.path().join("kestrel.db")).unwrap();
        store
            .upsert_provider(ProviderConfig {
                id: ProviderId::new("lemonade-local"),
                kind: ProviderKind::Lemonade,
                display_name: "Lemonade Mock".into(),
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
        store
            .upsert_mcp_server(McpServerConfig {
                id: srv_id.clone(),
                name: "CLI Doubler".into(),
                command: "python3".into(),
                args: vec!["-u".into(), "-c".into(), MOCK_CLI_MCP_PY.to_owned()],
                env: BTreeMap::new(),
                enabled: true,
                created_at: 1,
                updated_at: 1,
            })
            .await
            .unwrap();
        store.shutdown().await.unwrap();
    }

    // 1. mcp list & mcp probe
    let (mcp_list, _) = exec_cli(&["--data-dir", &data_dir, "mcp", "list"], None).await;
    assert!(mcp_list.contains("cli-doubler"));

    let (probe_json, _) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "--json",
            "mcp",
            "probe",
            "cli-doubler",
        ],
        None,
    )
    .await;
    let probe: Value = serde_json::from_str(&probe_json).unwrap();
    assert_eq!(probe["connected"], true);
    assert_eq!(probe["tools"][0]["name"], "double");

    // 2. Default policy denies tool safely.
    let (denied_json, _) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "--json",
            "chat",
            "--mcp",
            "Double 21",
        ],
        None,
    )
    .await;
    let denied: Value = serde_json::from_str(&denied_json).unwrap();
    assert_eq!(denied["content"], "Tool was denied.");
    assert_eq!(denied["tool_approvals"][0]["approved"], false);

    // 3. Explicit --yes-approve-tools executes real stdio MCP subprocess -> 42.
    let (ok_json, _) = exec_cli(
        &[
            "--data-dir",
            &data_dir,
            "--json",
            "chat",
            "--mcp",
            "--yes-approve-tools",
            "Double 21",
        ],
        None,
    )
    .await;
    let ok: Value = serde_json::from_str(&ok_json).unwrap();
    assert_eq!(ok["content"], "Doubled result is 42.");
    assert_eq!(ok["tool_approvals"][0]["approved"], true);
}
