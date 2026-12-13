//! Integration tests for `kestrel-tools-coding`:
//! - `WorkspacePolicy` root confinement, sensitive-path denylist, and `.gitignore` filtering
//! - AST symbol outlines & hierarchical repo summary
//! - Unified diff engine + staged edits (disk untouched until apply + stale SHA-256 rejection)
//! - Hybrid Search (lexical + semantic RRF) + Reranking
//! - Real Git repository operations (`status`, `diff`, `log`, `commit`) & test-runner output parsing
//! - Real stdio JSON-RPC 2.0 `LspClient` round-trip

use std::fs;
use std::process::Command;

use kestrel_core::domain::ToolExecutionContext;
use kestrel_core::ports::provider::RerankScore;
use kestrel_core::tools::ToolRegistry;
use kestrel_tools_coding::CodingToolProvider;
use kestrel_tools_coding::ast::{parse_source_symbols, summarize_file_hierarchy};
use kestrel_tools_coding::diff::{
    apply_staged_edit_to_disk, compute_unified_diff, stage_file_edit,
};
use kestrel_tools_coding::exec::{
    git_commit, git_diff, git_log, git_status, parse_test_runner_output, run_command_bounded,
};
use kestrel_tools_coding::lsp::LspClient;
use kestrel_tools_coding::policy::{CodingToolError, WorkspacePolicy};
use kestrel_tools_coding::search::{
    apply_rerank_scores, index_repository_files, lexical_rank_documents, reciprocal_rank_fusion,
    search_code, semantic_rank_documents,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn registered_propose_edit_creates_file_in_plain_folder_without_git_metadata() {
    let workspace = tempfile::tempdir().unwrap();
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: Some(workspace.path().to_path_buf()),
        conversation_id: None,
    };
    let mut registry = ToolRegistry::new();
    registry.register(std::sync::Arc::new(CodingToolProvider::new()));

    let tools = registry.list_native_tools(&ctx);
    assert!(tools.iter().any(|tool| tool.name == "propose_edit"));
    assert!(
        !tools.iter().any(|tool| tool.name.starts_with("git_")),
        "plain non-Git folder must not expose git_* tools to the model: {:?}",
        tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );
    assert!(!workspace.path().join(".git").exists());

    // ToolRegistry refuses git_commit in a non-Git folder, and calling the provider directly
    // explains that Git is not needed to save files.
    let via_registry = registry
        .call_native(
            &ctx,
            "bad-git-reg".into(),
            "coding__git_commit",
            json!({ "message": "save file" }),
            CancellationToken::new(),
        )
        .await;
    assert!(
        via_registry.is_none(),
        "ToolRegistry must not expose coding__git_commit in a plain non-Git folder"
    );
    let git_call = kestrel_core::tools::NativeToolProvider::call_tool(
        &CodingToolProvider::new(),
        &ctx,
        "bad-git".into(),
        "coding__git_commit",
        json!({ "message": "save file" }),
        CancellationToken::new(),
    )
    .await
    .expect("returns structured tool error");
    assert!(git_call.result.is_error);
    assert!(
        git_call.result.content.contains("Git is NOT required"),
        "non-Git error should guide model away from Git: {}",
        git_call.result.content
    );
    assert!(
        !git_call
            .result
            .content
            .contains("fatal: not a git repository")
    );

    let outcome = registry
        .call_native(
            &ctx,
            "create-note".into(),
            "coding__propose_edit",
            json!({
                "path": "notes/hello.md",
                "proposed_content": "# Hello\n",
                "description": "Create a note"
            }),
            CancellationToken::new(),
        )
        .await
        .expect("registered proposal tool should be available")
        .expect("proposal should be staged");

    assert!(!outcome.result.is_error, "{}", outcome.result.content);
    assert!(
        outcome
            .result
            .content
            .contains("no Git repository or git_commit is needed"),
        "propose_edit result should clarify no Git commit is required: {}",
        outcome.result.content
    );
    let edit = outcome.staged_edit.expect("new file should be reviewable");
    let file = workspace.path().join("notes/hello.md");
    assert!(
        !file.exists(),
        "propose_edit must not write before explicit apply"
    );

    registry.apply_staged_edit(&ctx, &edit).await.unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), "# Hello\n");
    assert!(!workspace.path().join(".git").exists());
}

#[test]
fn workspace_policy_blocks_escape_sensitive_paths_and_respects_gitignore() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    fs::create_dir_all(root.join(".ssh")).unwrap();
    fs::write(outer.path().join("outside.txt"), "top secret").unwrap();
    fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
    fs::write(root.join(".env"), "API_KEY=secret").unwrap();
    fs::write(root.join(".env.example"), "API_KEY=placeholder").unwrap();
    fs::write(root.join(".ssh/id_ed25519"), "PRIVATE KEY").unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    fs::write(root.join("target/debug/bin"), "ignored").unwrap();
    fs::write(root.join("debug.log"), "ignored").unwrap();

    let policy = WorkspacePolicy::new(&root).unwrap();

    // Outside workspace blocked (both relative traversal and absolute path).
    assert!(matches!(
        policy.resolve_read_path("../outside.txt"),
        Err(CodingToolError::OutsideWorkspace { .. })
    ));
    assert!(matches!(
        policy.resolve_read_path(&outer.path().join("outside.txt").to_string_lossy()),
        Err(CodingToolError::OutsideWorkspace { .. })
    ));

    // Sensitive paths blocked, `.env.example` allowed.
    assert!(matches!(
        policy.resolve_read_path(".env"),
        Err(CodingToolError::SensitivePathBlocked { .. })
    ));
    assert!(matches!(
        policy.resolve_read_path(".ssh/id_ed25519"),
        Err(CodingToolError::SensitivePathBlocked { .. })
    ));
    assert!(matches!(
        policy.resolve_write_path(".git/config"),
        Err(CodingToolError::SensitivePathBlocked { .. })
    ));
    assert!(policy.resolve_read_path(".env.example").is_ok());

    // `.gitignore` + sensitive paths excluded from repository index and code search.
    let files = index_repository_files(&policy, None, 100).unwrap();
    let paths: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
    assert!(paths.contains(&"src/lib.rs"));
    assert!(!paths.contains(&"target/debug/bin"));
    assert!(!paths.contains(&"debug.log"));
    assert!(!paths.contains(&".env"));

    let hits = search_code(&policy, "pub fn add", None, false, 20).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].rel_path, "src/lib.rs");
    assert_eq!(hits[0].line_number, 1);
}

#[test]
fn ast_parser_extracts_rust_and_python_symbols_and_diff_engine_protects_stale_writes() {
    let rust_src = r#"pub struct Calculator {
    base: i32,
}

impl Calculator {
    pub fn add(&self, x: i32) -> i32 {
        self.base + x
    }
}
"#;
    let symbols = parse_source_symbols("src/calc.rs", rust_src);
    let names: Vec<(&str, &str)> = symbols
        .iter()
        .map(|s| (s.kind.as_str(), s.name.as_str()))
        .collect();
    assert!(names.contains(&("struct", "Calculator")));
    assert!(names.contains(&("impl", "Calculator")));
    assert!(names.contains(&("function", "add")));

    let summary = summarize_file_hierarchy("src/calc.rs", rust_src);
    assert_eq!(summary.language, "rust");
    assert_eq!(summary.symbols.len(), symbols.len());

    let py_src = "class Worker:\n    def run(self):\n        return 1\n";
    let py_syms = parse_source_symbols("worker.py", py_src);
    assert_eq!(py_syms.len(), 2);
    assert_eq!(py_syms[0].name, "Worker");
    assert_eq!(py_syms[1].name, "run");

    // Diff + staged edit never touches disk until explicitly applied; stale disk change is rejected.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lib.rs");
    fs::write(&file, "fn one() -> i32 {\n    1\n}\n").unwrap();
    let policy = WorkspacePolicy::new(dir.path()).unwrap();
    let ctx = ToolExecutionContext {
        project_id: None,
        project_root: Some(dir.path().to_path_buf()),
        conversation_id: None,
    };

    let proposed = "fn one() -> i32 {\n    2\n}\n".to_owned();
    let diff = compute_unified_diff("lib.rs", "fn one() -> i32 {\n    1\n}\n", &proposed, 2);
    assert!(diff.contains("-    1"));
    assert!(diff.contains("+    2"));

    let staged =
        stage_file_edit(&policy, &ctx, "lib.rs", proposed.clone(), "Return 2".into()).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "fn one() -> i32 {\n    1\n}\n",
        "staging an edit must NEVER mutate disk"
    );

    // Concurrent external modification invalidates the stale staged edit.
    fs::write(&file, "fn one() -> i32 {\n    99\n}\n").unwrap();
    assert!(matches!(
        apply_staged_edit_to_disk(&policy, &staged),
        Err(CodingToolError::StaleStagedEdit { .. })
    ));

    // Re-stage against current file and apply atomically.
    let fresh =
        stage_file_edit(&policy, &ctx, "lib.rs", proposed.clone(), "Return 2".into()).unwrap();
    apply_staged_edit_to_disk(&policy, &fresh).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), proposed);

    // Guardrail rejects unified diff patches and read_file line-numbered slices pasted as content.
    let corrupted_diff = "---\n+++\n@@ -11,3 +11,7 @@\n12: ## Seção 2\n13: Texto\n+\n+### Testes\n";
    assert!(matches!(
        stage_file_edit(
            &policy,
            &ctx,
            "test.md",
            corrupted_diff.into(),
            "Bad diff paste".into(),
        ),
        Err(CodingToolError::InvalidArgument {
            field: "proposed_content",
            ..
        })
    ));

    let numbered_paste = "1: # Title\n2: \n3: Body line\n4: End\n";
    assert!(matches!(
        stage_file_edit(
            &policy,
            &ctx,
            "notes.md",
            numbered_paste.into(),
            "Bad numbered paste".into(),
        ),
        Err(CodingToolError::InvalidArgument {
            field: "proposed_content",
            ..
        })
    ));

    // Genuine .patch files, YAML frontmatter, and Markdown with fenced diff examples stay allowed.
    assert!(
        stage_file_edit(
            &policy,
            &ctx,
            "fix.patch",
            corrupted_diff.into(),
            "Real patch file".into(),
        )
        .is_ok()
    );
    let valid_md = "---\ntitle: Guide\n---\n\n# Guide\n\n```diff\n--- a/x\n+++ b/x\n@@ -1,1 +1,1 @@\n-old\n+new\n```\n";
    assert!(
        stage_file_edit(
            &policy,
            &ctx,
            "guide.md",
            valid_md.into(),
            "Valid markdown with frontmatter and diff fence".into(),
        )
        .is_ok()
    );
}

#[test]
fn hybrid_search_rrf_and_reranking_and_test_runner_parser() {
    let docs = vec![
        ("doc-a".into(), "sqlite wal checkpoint recovery".into()),
        ("doc-b".into(), "button color contrast theme".into()),
        ("doc-c".into(), "sqlite fts5 hybrid search".into()),
    ];
    let lex = lexical_rank_documents("sqlite wal", &docs);
    let sem = semantic_rank_documents(
        &[1.0, 0.0],
        &[
            ("doc-c".into(), vec![0.95, 0.05]),
            ("doc-a".into(), vec![0.90, 0.10]),
            ("doc-b".into(), vec![0.05, 0.99]),
        ],
    );
    let fused = reciprocal_rank_fusion(&lex, &sem, 60.0);
    assert_eq!(fused[0].id, "doc-a");
    assert!(fused[0].lexical_rank.is_some() && fused[0].semantic_rank.is_some());

    let reranked = apply_rerank_scores(
        &fused,
        &[
            RerankScore {
                index: 1,
                relevance_score: 0.98,
            },
            RerankScore {
                index: 0,
                relevance_score: 0.72,
            },
        ],
    );
    assert_eq!(reranked[0].id, fused[1].id);

    let cargo_out = "test math::tests::bad_add ... FAILED\ntest result: FAILED. 5 passed; 1 failed; 2 ignored; 0 measured;\n";
    let parsed = parse_test_runner_output(cargo_out).unwrap();
    assert_eq!(parsed.framework, "cargo_test");
    assert_eq!(parsed.passed, 5);
    assert_eq!(parsed.failed, 1);
    assert_eq!(parsed.ignored, 2);
    assert_eq!(parsed.failing_tests, vec!["math::tests::bad_add"]);
}

#[tokio::test]
async fn real_git_repo_status_diff_commit_log_and_bounded_command() {
    let dir = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .expect("git available");
        assert!(status.success(), "git {:?} failed", args);
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@kestrel.local"]);
    run_git(&["config", "user.name", "Kestrel Test"]);
    fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-q", "-m", "initial commit"]);

    let policy = WorkspacePolicy::new(dir.path()).unwrap();
    let cancel = CancellationToken::new();

    let mut registry = ToolRegistry::new();
    registry.register(std::sync::Arc::new(CodingToolProvider::new()));
    let git_tools = registry.list_native_tools(&ToolExecutionContext {
        project_id: None,
        project_root: Some(dir.path().to_path_buf()),
        conversation_id: None,
    });
    for expected in ["git_status", "git_diff", "git_log", "git_commit"] {
        assert!(
            git_tools.iter().any(|t| t.name == expected),
            "Git repository should expose {expected}"
        );
    }

    fs::write(dir.path().join("README.md"), "hello world\n").unwrap();
    let st = git_status(&policy, cancel.clone()).await.unwrap();
    assert!(st.stdout.contains("README.md"));

    let df = git_diff(&policy, Some("README.md"), false, cancel.clone())
        .await
        .unwrap();
    assert!(df.stdout.contains("+hello world"));

    let cm = git_commit(
        &policy,
        "update readme",
        &["README.md".to_owned()],
        cancel.clone(),
    )
    .await
    .unwrap();
    assert_eq!(cm.exit_code, 0);

    let log = git_log(&policy, 5, cancel.clone()).await.unwrap();
    assert!(log.stdout.contains("update readme"));

    let echo = run_command_bounded(
        &policy,
        "sh",
        &["-c".to_owned(), "echo kestrel_ok".to_owned()],
        Some(10),
        cancel,
    )
    .await
    .unwrap();
    assert_eq!(echo.exit_code, 0);
    assert_eq!(echo.stdout.trim(), "kestrel_ok");
}

#[tokio::test]
async fn lsp_stdio_client_roundtrips_initialize_symbols_definition_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let src_file = dir.path().join("main.rs");
    fs::write(&src_file, "fn main() {}\n").unwrap();

    // Minimal deterministic JSON-RPC 2.0 LSP responder in Python stdlib.
    let lsp_script = r#"
import sys, json
def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode('utf-8').strip()
        if not s:
            break
        k, v = s.split(':', 1)
        headers[k.strip().lower()] = v.strip()
    n = int(headers.get('content-length', '0'))
    body = sys.stdin.buffer.read(n)
    return json.loads(body.decode('utf-8'))

def write_msg(obj):
    data = json.dumps(obj).encode('utf-8')
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode('ascii') + data)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get('method')
    req_id = msg.get('id')
    if method == 'initialize':
        write_msg({'jsonrpc':'2.0','id':req_id,'result':{'capabilities':{'documentSymbolProvider':True,'definitionProvider':True}}})
    elif method == 'textDocument/documentSymbol':
        write_msg({'jsonrpc':'2.0','id':req_id,'result':[{'name':'main','kind':12,'selectionRange':{'start':{'line':0,'character':3}}}]})
    elif method == 'textDocument/definition':
        uri = msg['params']['textDocument']['uri']
        write_msg({'jsonrpc':'2.0','id':req_id,'result':{'uri':uri,'range':{'start':{'line':0,'character':0}}}})
    elif method == 'shutdown':
        write_msg({'jsonrpc':'2.0','id':req_id,'result':None})
    elif method == 'exit':
        break
"#;
    let script_path = dir.path().join("mock_lsp.py");
    fs::write(&script_path, lsp_script).unwrap();

    let mut client = LspClient::spawn_and_initialize(
        "python3",
        &[script_path.to_string_lossy().into_owned()],
        dir.path(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    client
        .did_open(&src_file, "rust", "fn main() {}\n")
        .await
        .unwrap();
    let syms = client
        .document_symbols(&src_file, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(syms.len(), 1);
    assert_eq!(syms[0].name, "main");

    let defs = client
        .goto_definition(&src_file, 0, 3, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(defs.len(), 1);
    assert!(defs[0].uri.ends_with("main.rs"));

    client.shutdown().await.unwrap();
}
