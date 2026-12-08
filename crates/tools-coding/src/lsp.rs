//! Pure-Rust async stdio JSON-RPC 2.0 Language Server Protocol (LSP) client.
//!
//! Uses standard `Content-Length: N\r\n\r\n` framing over a child process's stdin/stdout
//! (`kill_on_drop(true)`), supporting `initialize`, `initialized`, `textDocument/didOpen`,
//! `textDocument/documentSymbol`, `textDocument/definition`, `textDocument/references`,
//! and clean `shutdown` / `exit`.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

use crate::policy::CodingToolError;
use crate::search::path_to_file_uri;

const DEFAULT_LSP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LSP_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Flattened symbol info returned by [`LspClient::document_symbols`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspSymbolInfo {
    pub name: String,
    pub kind: u64,
    pub line: u64,
}

/// Source location returned by `textDocument/definition` or `textDocument/references`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspLocation {
    pub uri: String,
    pub start_line: u64,
    pub start_character: u64,
}

/// Active stdio LSP client session bound to a single language server process.
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl LspClient {
    /// Spawns a language server binary (`command` + `args`) and runs the LSP `initialize` +
    /// `initialized` handshake against `workspace_root`.
    pub async fn spawn_and_initialize(
        command: &str,
        args: &[String],
        workspace_root: &Path,
        cancel: CancellationToken,
    ) -> Result<Self, CodingToolError> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            CodingToolError::Lsp(format!("failed to spawn LSP server '{command}': {err}"))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodingToolError::Lsp("LSP child stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodingToolError::Lsp("LSP child stdout unavailable".to_owned()))?;

        let mut client = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };

        let root_uri = path_to_file_uri(workspace_root);
        let init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "definition": {},
                    "references": {}
                }
            }
        });
        let _init_res = client.request("initialize", init_params, &cancel).await?;
        client.notify("initialized", json!({})).await?;
        Ok(client)
    }

    /// Sends `textDocument/didOpen` so the server indexes a file's contents.
    pub async fn did_open(
        &mut self,
        file_path: &Path,
        language_id: &str,
        text: &str,
    ) -> Result<(), CodingToolError> {
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": path_to_file_uri(file_path),
                    "languageId": language_id,
                    "version": 1,
                    "text": text
                }
            }),
        )
        .await
    }

    /// Requests `textDocument/documentSymbol` and normalizes hierarchical or flat responses.
    pub async fn document_symbols(
        &mut self,
        file_path: &Path,
        cancel: CancellationToken,
    ) -> Result<Vec<LspSymbolInfo>, CodingToolError> {
        let res = self
            .request(
                "textDocument/documentSymbol",
                json!({
                    "textDocument": { "uri": path_to_file_uri(file_path) }
                }),
                &cancel,
            )
            .await?;
        let mut out = Vec::new();
        if let Some(arr) = res.as_array() {
            collect_lsp_symbols(arr, &mut out);
        }
        Ok(out)
    }

    /// Requests `textDocument/definition` at 0-based `(line, character)`.
    pub async fn goto_definition(
        &mut self,
        file_path: &Path,
        line: u64,
        character: u64,
        cancel: CancellationToken,
    ) -> Result<Vec<LspLocation>, CodingToolError> {
        let res = self
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": path_to_file_uri(file_path) },
                    "position": { "line": line, "character": character }
                }),
                &cancel,
            )
            .await?;
        Ok(parse_lsp_locations(&res))
    }

    /// Requests `textDocument/references` at 0-based `(line, character)`.
    pub async fn find_references(
        &mut self,
        file_path: &Path,
        line: u64,
        character: u64,
        cancel: CancellationToken,
    ) -> Result<Vec<LspLocation>, CodingToolError> {
        let res = self
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": path_to_file_uri(file_path) },
                    "position": { "line": line, "character": character },
                    "context": { "includeDeclaration": true }
                }),
                &cancel,
            )
            .await?;
        Ok(parse_lsp_locations(&res))
    }

    /// Sends graceful `shutdown` + `exit` and reaps the child process cleanly.
    pub async fn shutdown(mut self) -> Result<(), CodingToolError> {
        let cancel = CancellationToken::new();
        let _ = self.request("shutdown", Value::Null, &cancel).await;
        let _ = self.notify("exit", Value::Null).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
        Ok(())
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), CodingToolError> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        write_lsp_frame(&mut self.stdin, &msg).await
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, CodingToolError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        write_lsp_frame(&mut self.stdin, &req).await?;

        let read_fut = async {
            loop {
                let msg = read_lsp_frame(&mut self.stdout).await?;
                if msg.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(err) = msg.get("error") {
                        return Err(CodingToolError::Lsp(format!(
                            "LSP error for '{method}': {err}"
                        )));
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                // Skip interleaved server notifications (e.g., publishDiagnostics / logMessage).
            }
        };

        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(CodingToolError::Cancelled),
            res = tokio::time::timeout(DEFAULT_LSP_TIMEOUT, read_fut) => {
                res.map_err(|_| CodingToolError::Lsp(format!("LSP request '{method}' timed out")))?
            }
        }
    }
}

async fn write_lsp_frame(stdin: &mut ChildStdin, payload: &Value) -> Result<(), CodingToolError> {
    let body = serde_json::to_vec(payload)
        .map_err(|err| CodingToolError::Lsp(format!("encode JSON-RPC: {err}")))?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    stdin
        .write_all(header.as_bytes())
        .await
        .map_err(|err| CodingToolError::Lsp(format!("write LSP header: {err}")))?;
    stdin
        .write_all(&body)
        .await
        .map_err(|err| CodingToolError::Lsp(format!("write LSP body: {err}")))?;
    stdin
        .flush()
        .await
        .map_err(|err| CodingToolError::Lsp(format!("flush LSP stdin: {err}")))?;
    Ok(())
}

async fn read_lsp_frame(stdout: &mut BufReader<ChildStdout>) -> Result<Value, CodingToolError> {
    let mut content_len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = stdout
            .read_line(&mut line)
            .await
            .map_err(|err| CodingToolError::Lsp(format!("read LSP header: {err}")))?;
        if n == 0 {
            return Err(CodingToolError::Lsp("LSP server closed stdout".to_owned()));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
            && let Ok(len) = v.trim().parse::<usize>()
        {
            content_len = Some(len);
        }
    }
    let len = content_len
        .ok_or_else(|| CodingToolError::Lsp("missing Content-Length header".to_owned()))?;
    if len > MAX_LSP_MESSAGE_BYTES {
        return Err(CodingToolError::Lsp(format!(
            "LSP message size {len} exceeds {MAX_LSP_MESSAGE_BYTES} byte cap"
        )));
    }
    let mut buf = vec![0u8; len];
    stdout
        .read_exact(&mut buf)
        .await
        .map_err(|err| CodingToolError::Lsp(format!("read LSP body: {err}")))?;
    serde_json::from_slice(&buf)
        .map_err(|err| CodingToolError::Lsp(format!("decode LSP JSON: {err}")))
}

fn collect_lsp_symbols(arr: &[Value], out: &mut Vec<LspSymbolInfo>) {
    for item in arr {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let kind = item.get("kind").and_then(Value::as_u64).unwrap_or(0);
        let line = item
            .pointer("/selectionRange/start/line")
            .or_else(|| item.pointer("/range/start/line"))
            .or_else(|| item.pointer("/location/range/start/line"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if !name.is_empty() {
            out.push(LspSymbolInfo { name, kind, line });
        }
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            collect_lsp_symbols(children, out);
        }
    }
}

fn parse_lsp_locations(val: &Value) -> Vec<LspLocation> {
    let mut out = Vec::new();
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(loc) = parse_single_location(item) {
                    out.push(loc);
                }
            }
        }
        Value::Object(_) => {
            if let Some(loc) = parse_single_location(val) {
                out.push(loc);
            }
        }
        _ => {}
    }
    out
}

fn parse_single_location(obj: &Value) -> Option<LspLocation> {
    let uri = obj
        .get("uri")
        .or_else(|| obj.get("targetUri"))
        .and_then(Value::as_str)?
        .to_owned();
    let start_line = obj
        .pointer("/range/start/line")
        .or_else(|| obj.pointer("/targetSelectionRange/start/line"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let start_character = obj
        .pointer("/range/start/character")
        .or_else(|| obj.pointer("/targetSelectionRange/start/character"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(LspLocation {
        uri,
        start_line,
        start_character,
    })
}
