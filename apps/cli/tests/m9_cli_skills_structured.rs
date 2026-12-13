//! M9 Headless CLI end-to-end tests:
//! - `kestrel skills install` + `kestrel skills list --json`
//! - `kestrel templates list --json`
//! - `kestrel chat --schema <path> --json` proving wire `response_format` + automatic targeted repair

use std::ffi::OsString;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use kestrel_cli::args::parse_args;
use kestrel_cli::runtime::{CliIo, run_cli};
use kestrel_core::domain::{ProviderConfig, ProviderId, ProviderKind};
use kestrel_core::ports::storage::ProviderRepository;
use kestrel_storage::SqliteStore;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn run_args(argv: &[&str]) -> Vec<OsString> {
    argv.iter().map(OsString::from).collect()
}

struct RepairSequenceResponder(AtomicUsize);

impl Respond for RepairSequenceResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let idx = self.0.fetch_add(1, Ordering::SeqCst);
        let content = if idx == 0 {
            // Attempt 1: missing required `score` field.
            r#"{"verdict":"pass"}"#
        } else {
            // Attempt 2: repaired valid JSON.
            r#"{"verdict":"pass","score":95}"#
        };
        let chunk = json!({
            "choices": [{
                "index": 0,
                "delta": { "content": content },
                "finish_reason": "stop"
            }]
        });
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    }
}

#[tokio::test]
async fn m9_cli_skills_install_templates_list_and_structured_chat_repair() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(RepairSequenceResponder(AtomicUsize::new(0)))
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let data_dir_str = data_dir.to_string_lossy().into_owned();
    fs::create_dir_all(&data_dir).unwrap();

    // Seed provider pointing at wiremock.
    let sqlite = SqliteStore::open(data_dir.join("kestrel.db")).unwrap();
    sqlite
        .upsert_provider(ProviderConfig {
            id: ProviderId::new("mock-cli"),
            kind: ProviderKind::OpenAiCompatible,
            display_name: "Mock CLI".into(),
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
        })
        .await
        .unwrap();
    sqlite.shutdown().await.unwrap();

    // 1. Install external skill package via CLI.
    let ext_skill = tmp.path().join("cli-demo-skill");
    fs::create_dir_all(ext_skill.join("references")).unwrap();
    fs::write(
        ext_skill.join("SKILL.md"),
        "---\nname: CLI Demo Skill\ndescription: Demo skill\n---\nFollow CLI checklist.\n",
    )
    .unwrap();
    fs::write(ext_skill.join("references/ref.md"), "Ref content").unwrap();

    let ext_str = ext_skill.to_string_lossy().into_owned();
    let parsed_install = parse_args(run_args(&[
        "--data-dir",
        &data_dir_str,
        "--json",
        "skills",
        "install",
        &ext_str,
    ]))
    .unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    {
        let mut io = CliIo {
            stdout: &mut out,
            stderr: &mut err,
            stdin_prompt: None,
            cancel: CancellationToken::new(),
            prompt_tool_approval: Box::new(|_| false),
        };
        run_cli(parsed_install, &mut io).await.unwrap();
    }
    let installed_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(installed_json["slug"], "cli-demo-skill");

    // 2. List skills and templates via CLI.
    let parsed_list = parse_args(run_args(&[
        "--data-dir",
        &data_dir_str,
        "--json",
        "skills",
        "list",
    ]))
    .unwrap();
    out.clear();
    {
        let mut io = CliIo {
            stdout: &mut out,
            stderr: &mut err,
            stdin_prompt: None,
            cancel: CancellationToken::new(),
            prompt_tool_approval: Box::new(|_| false),
        };
        run_cli(parsed_list, &mut io).await.unwrap();
    }
    let skills_json: Value = serde_json::from_slice(&out).unwrap();
    assert!(
        skills_json
            .as_array()
            .unwrap()
            .iter()
            .any(|skill| skill["slug"] == "cli-demo-skill"),
        "the installed project-data skill should be listed alongside any user skills"
    );

    let parsed_tpls = parse_args(run_args(&[
        "--data-dir",
        &data_dir_str,
        "--json",
        "templates",
        "list",
    ]))
    .unwrap();
    out.clear();
    {
        let mut io = CliIo {
            stdout: &mut out,
            stderr: &mut err,
            stdin_prompt: None,
            cancel: CancellationToken::new(),
            prompt_tool_approval: Box::new(|_| false),
        };
        run_cli(parsed_tpls, &mut io).await.unwrap();
    }
    let tpls_json: Value = serde_json::from_slice(&out).unwrap();
    assert!(
        tpls_json.as_array().unwrap().len() >= 3,
        "expected default starter prompt templates"
    );

    // 3. Structured output chat via `--schema` with automatic targeted repair.
    let schema_file = tmp.path().join("verdict.schema.json");
    fs::write(
        &schema_file,
        serde_json::to_string_pretty(&json!({
            "type": "object",
            "required": ["verdict", "score"],
            "properties": {
                "verdict": { "type": "string", "enum": ["pass", "fail"] },
                "score": { "type": "integer", "minimum": 0, "maximum": 100 }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let schema_str = schema_file.to_string_lossy().into_owned();
    let parsed_chat = parse_args(run_args(&[
        "--data-dir",
        &data_dir_str,
        "--json",
        "chat",
        "--provider",
        "mock-cli",
        "--model",
        "small-model",
        "--schema",
        &schema_str,
        "Score this patch",
    ]))
    .unwrap();
    out.clear();
    {
        let mut io = CliIo {
            stdout: &mut out,
            stderr: &mut err,
            stdin_prompt: None,
            cancel: CancellationToken::new(),
            prompt_tool_approval: Box::new(|_| false),
        };
        run_cli(parsed_chat, &mut io).await.unwrap();
    }
    let chat_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(chat_json["attempts"], 2);
    assert_eq!(chat_json["value"]["verdict"], "pass");
    assert_eq!(chat_json["value"]["score"], 95);
}
