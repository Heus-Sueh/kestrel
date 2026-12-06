//! Pure-Rust local stdio JSON-RPC 2.0 Model Context Protocol (MCP) client.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use kestrel_core::domain::{
    MAX_TOOL_OUTPUT_BYTES, McpServerConfig, McpServerId, ToolDefinition, ToolExecutionResult,
    qualify_mcp_tool_name,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::McpClient;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::http::duration_to_ms;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SKIPPED_STDOUT_LINES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionFingerprint {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl From<&McpServerConfig> for SessionFingerprint {
    fn from(cfg: &McpServerConfig) -> Self {
        Self {
            command: cfg.command.clone(),
            args: cfg.args.clone(),
            env: cfg.env.clone(),
        }
    }
}

struct SessionIo {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl SessionIo {
    fn send_json(&mut self, value: &Value) -> Result<(), ProviderError> {
        let mut line = serde_json::to_string(value).map_err(|e| ProviderError::ProtocolError {
            status: None,
            message: format!("failed to serialize MCP JSON-RPC message: {e}"),
        })?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| ProviderError::ProtocolError {
                status: None,
                message: format!("failed to write to MCP server stdin: {e}"),
            })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, ProviderError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_json(&payload)?;

        for _ in 0..MAX_SKIPPED_STDOUT_LINES {
            let mut line = String::new();
            let read =
                self.stdout
                    .read_line(&mut line)
                    .map_err(|e| ProviderError::ProtocolError {
                        status: None,
                        message: format!("failed to read from MCP server stdout: {e}"),
                    })?;
            if read == 0 {
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: format!("MCP server closed stdout while waiting for '{method}'"),
                });
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let matches_id = msg
                .get("id")
                .is_some_and(|v| v.as_u64() == Some(id) || v.as_str() == Some(&id.to_string()));
            if !matches_id {
                continue;
            }
            if let Some(err_obj) = msg.get("error") {
                let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-1);
                let message = err_obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown MCP JSON-RPC error");
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: format!("MCP '{method}' failed ({code}): {message}"),
                });
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }

        Err(ProviderError::ProtocolError {
            status: None,
            message: format!(
                "MCP server exceeded {MAX_SKIPPED_STDOUT_LINES} stdout lines without replying to '{method}'"
            ),
        })
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), ProviderError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.send_json(&payload)
    }
}

struct ManagedSession {
    fingerprint: SessionFingerprint,
    child: Arc<StdMutex<Child>>,
    io: Arc<StdMutex<SessionIo>>,
}

impl ManagedSession {
    fn is_alive(&self) -> bool {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        matches!(child.try_wait(), Ok(None))
    }

    fn kill_and_reap(&self) {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for ManagedSession {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

/// Local stdio JSON-RPC 2.0 MCP client managing pooled child server processes.
pub struct StdioMcpClient {
    sessions: Arc<AsyncMutex<HashMap<McpServerId, Arc<ManagedSession>>>>,
    rpc_timeout: Duration,
}

impl std::fmt::Debug for StdioMcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioMcpClient")
            .field("rpc_timeout", &self.rpc_timeout)
            .finish_non_exhaustive()
    }
}

impl Default for StdioMcpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl StdioMcpClient {
    /// Creates a new stdio MCP client with the default 30-second RPC timeout.
    #[must_use]
    pub fn new() -> Self {
        Self::with_timeout(DEFAULT_RPC_TIMEOUT)
    }

    /// Creates a new stdio MCP client with a custom RPC timeout.
    #[must_use]
    pub fn with_timeout(rpc_timeout: Duration) -> Self {
        Self {
            sessions: Arc::new(AsyncMutex::new(HashMap::new())),
            rpc_timeout,
        }
    }

    fn spawn_and_initialize(
        config: &McpServerConfig,
    ) -> Result<Arc<ManagedSession>, ProviderError> {
        config
            .validate()
            .map_err(|e| ProviderError::ProtocolError {
                status: None,
                message: e.to_string(),
            })?;

        let mut cmd = Command::new(config.command.trim());
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        for (key, raw_val) in &config.env {
            let resolved = if let Some(var_name) = raw_val.strip_prefix("env:") {
                let var_name = var_name.trim();
                std::env::var(var_name).map_err(|_| ProviderError::ProtocolError { status: None,
                    message: format!(
                        "environment variable '{var_name}' referenced by MCP server '{}' is not set",
                        config.name
                    ),
                })?
            } else {
                raw_val.clone()
            };
            cmd.env(key.trim(), resolved);
        }

        let mut child = cmd.spawn().map_err(|e| ProviderError::ProtocolError {
            status: None,
            message: format!(
                "failed to launch MCP server '{}' ({}): {e}",
                config.name, config.command
            ),
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ProviderError::ProtocolError {
                status: None,
                message: format!("failed to capture stdin for MCP server '{}'", config.name),
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ProviderError::ProtocolError {
                status: None,
                message: format!("failed to capture stdout for MCP server '{}'", config.name),
            })?;

        let session = Arc::new(ManagedSession {
            fingerprint: SessionFingerprint::from(config),
            child: Arc::new(StdMutex::new(child)),
            io: Arc::new(StdMutex::new(SessionIo {
                stdin,
                stdout: BufReader::new(stdout),
                next_id: 1,
            })),
        });

        Ok(session)
    }

    async fn run_blocking_with_guard<T, F>(
        &self,
        session: &Arc<ManagedSession>,
        cancel: CancellationToken,
        op: F,
    ) -> Result<T, ProviderError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<StdMutex<SessionIo>>) -> Result<T, ProviderError> + Send + 'static,
    {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let io = Arc::clone(&session.io);
        let child = Arc::clone(&session.child);
        let mut handle = tokio::task::spawn_blocking(move || op(io));
        let timeout = tokio::time::sleep(self.rpc_timeout);
        tokio::pin!(timeout);

        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = tokio::task::spawn_blocking(move || {
                    let mut c = child.lock().unwrap_or_else(PoisonError::into_inner);
                    let _ = c.kill();
                    let _ = c.wait();
                }).await;
                Err(ProviderError::Cancelled)
            }
            () = &mut timeout => {
                let _ = tokio::task::spawn_blocking(move || {
                    let mut c = child.lock().unwrap_or_else(PoisonError::into_inner);
                    let _ = c.kill();
                    let _ = c.wait();
                }).await;
                Err(ProviderError::Timeout {
                    elapsed_ms: duration_to_ms(self.rpc_timeout),
                })
            }
            joined = &mut handle => {
                joined.map_err(|e| ProviderError::ProtocolError { status: None,
                    message: format!("MCP worker task failed: {e}"),
                })?
            }
        }
    }

    async fn initialize_session(
        &self,
        session: &Arc<ManagedSession>,
        cancel: CancellationToken,
    ) -> Result<(), ProviderError> {
        self.run_blocking_with_guard(session, cancel, |io_arc| {
            let mut io = io_arc.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = io.request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "kestrel",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )?;
            io.notify("notifications/initialized", json!({}))?;
            Ok(())
        })
        .await
    }

    async fn get_or_spawn_session(
        &self,
        config: &McpServerConfig,
        force_reconnect: bool,
        cancel: CancellationToken,
    ) -> Result<Arc<ManagedSession>, ProviderError> {
        let wanted_fp = SessionFingerprint::from(config);
        if !force_reconnect {
            let existing = {
                let guard = self.sessions.lock().await;
                guard.get(&config.id).cloned()
            };
            if let Some(session) = existing
                && session.fingerprint == wanted_fp
                && session.is_alive()
            {
                return Ok(session);
            }
        }

        // Drop any previous session for this server ID before launching a replacement.
        if let Some(old) = self.sessions.lock().await.remove(&config.id) {
            let _ = tokio::task::spawn_blocking(move || old.kill_and_reap()).await;
        }

        let session = Self::spawn_and_initialize(config)?;
        if let Err(err) = self.initialize_session(&session, cancel).await {
            let to_kill = Arc::clone(&session);
            let _ = tokio::task::spawn_blocking(move || to_kill.kill_and_reap()).await;
            return Err(err);
        }

        self.sessions
            .lock()
            .await
            .insert(config.id.clone(), Arc::clone(&session));
        Ok(session)
    }
}

impl McpClient for StdioMcpClient {
    fn connect_and_list_tools(
        &self,
        config: McpServerConfig,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ToolDefinition>, ProviderError>> {
        Box::pin(async move {
            let session = self
                .get_or_spawn_session(&config, true, cancel.clone())
                .await?;
            let server_id = config.id.clone();
            let server_name = config.name.clone();

            let result = self
                .run_blocking_with_guard(&session, cancel, move |io_arc| {
                    let mut io = io_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    let raw = io.request("tools/list", json!({}))?;
                    parse_tools_list(&server_id, &server_name, &raw)
                })
                .await;

            if result.is_err()
                && let Some(dead) = self.sessions.lock().await.remove(&config.id)
            {
                let _ = tokio::task::spawn_blocking(move || dead.kill_and_reap()).await;
            }
            result
        })
    }

    fn call_tool(
        &self,
        config: McpServerConfig,
        tool_call_id: String,
        tool_name: String,
        arguments: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolExecutionResult, ProviderError>> {
        Box::pin(async move {
            let session = self
                .get_or_spawn_session(&config, false, cancel.clone())
                .await?;
            let result = self
                .run_blocking_with_guard(&session, cancel, move |io_arc| {
                    let mut io = io_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    let raw = io.request(
                        "tools/call",
                        json!({
                            "name": tool_name,
                            "arguments": arguments,
                        }),
                    )?;
                    Ok(parse_tool_call_result(tool_call_id, &raw))
                })
                .await;

            if result.is_err()
                && let Some(dead) = self.sessions.lock().await.remove(&config.id)
            {
                let _ = tokio::task::spawn_blocking(move || dead.kill_and_reap()).await;
            }
            result
        })
    }

    fn disconnect_server<'a>(&'a self, server_id: &'a McpServerId) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let removed = self.sessions.lock().await.remove(server_id);
            if let Some(session) = removed {
                let _ = tokio::task::spawn_blocking(move || session.kill_and_reap()).await;
            }
        })
    }

    fn disconnect_all(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let drained: Vec<Arc<ManagedSession>> = {
                let mut guard = self.sessions.lock().await;
                guard.drain().map(|(_, s)| s).collect()
            };
            if !drained.is_empty() {
                let _ = tokio::task::spawn_blocking(move || {
                    for session in drained {
                        session.kill_and_reap();
                    }
                })
                .await;
            }
        })
    }
}

fn parse_tools_list(
    server_id: &McpServerId,
    server_name: &str,
    raw: &Value,
) -> Result<Vec<ToolDefinition>, ProviderError> {
    let tools_arr =
        raw.get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| ProviderError::ProtocolError {
                status: None,
                message: "MCP tools/list response missing 'tools' array".to_owned(),
            })?;

    let mut out = Vec::with_capacity(tools_arr.len());
    for entry in tools_arr {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let description = entry
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let input_schema = entry
            .get("inputSchema")
            .or_else(|| entry.get("input_schema"))
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));

        out.push(ToolDefinition {
            server_id: server_id.clone(),
            server_name: server_name.to_owned(),
            name: name.to_owned(),
            qualified_name: qualify_mcp_tool_name(server_id, name),
            description,
            input_schema,
        });
    }
    Ok(out)
}

fn parse_tool_call_result(tool_call_id: String, raw: &Value) -> ToolExecutionResult {
    let is_error = raw.get("isError").and_then(Value::as_bool).unwrap_or(false);

    let mut parts: Vec<String> = Vec::new();
    if let Some(content_arr) = raw.get("content").and_then(Value::as_array) {
        for item in content_arr {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            } else if let Some(s) = item.as_str() {
                parts.push(s.to_owned());
            } else {
                parts.push(item.to_string());
            }
        }
    } else if !raw.is_null() {
        parts.push(raw.to_string());
    }

    let combined = parts.join("\n");
    let content = truncate_utf8_bytes(&combined, MAX_TOOL_OUTPUT_BYTES);

    ToolExecutionResult {
        tool_call_id,
        content,
        is_error,
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = s[..end].to_owned();
    truncated.push_str("\n[output truncated at 64 KiB]");
    truncated
}
