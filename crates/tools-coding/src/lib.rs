//! Built-in local Coding Agent tool suite (`kestrel-tools-coding`, `unsafe_code = "forbid"`).
//!
//! Registers into `kestrel_core::tools::ToolRegistry` under namespace `"coding"` and provides:
//! - Strict `WorkspacePolicy` confined to `project.root_dir` + sensitive-path denylist
//! - `.gitignore`-aware repository indexing, directory listing, bounded file reads, regex search
//! - Structural AST symbol outlines & hierarchical repository summaries
//! - Pure-Rust unified diff staging (`coding__propose_edit` -> `StagedEdit` review before disk write)
//! - Safe Git (`status`, `diff`, `log`, approval-gated `commit`)
//! - Controlled bounded terminal/test execution with test-runner output parsing
//! - Pure-Rust async stdio JSON-RPC 2.0 LSP client (`lsp::LspClient`)
//! - Hybrid Search (lexical + semantic RRF) & Reranking helpers (`search`)

pub mod ast;
pub mod diff;
pub mod exec;
pub mod lsp;
pub mod policy;
pub mod search;

use std::path::Path;

use kestrel_core::domain::{
    McpServerId, StagedEdit, ToolDefinition, ToolExecutionContext, ToolExecutionResult,
    ToolSafetyClass,
};
use kestrel_core::error::{ProviderError, StorageError};
use kestrel_core::ports::BoxFuture;
use kestrel_core::tools::{NativeToolCallResult, NativeToolProvider};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::ast::parse_source_symbols;
use crate::diff::{
    apply_or_reject_staged_hunk, apply_staged_edit_to_disk, rollback_staged_edit_on_disk,
    stage_file_edit,
};
use crate::exec::{git_commit, git_diff, git_log, git_status, run_command_bounded};
use crate::policy::{CodingToolError, WorkspacePolicy};
use crate::search::{
    list_workspace_dir, read_workspace_file, search_code, summarize_repository_hierarchy,
};

/// Returns `true` when `root` (or an ancestor directory) contains a `.git` entry.
#[must_use]
pub fn is_git_repository(root: &Path) -> bool {
    let start = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut cursor: Option<&Path> = Some(start.as_path());
    while let Some(dir) = cursor {
        if dir.join(".git").exists() {
            return true;
        }
        cursor = dir.parent();
    }
    false
}

/// Native Coding Agent tool provider implementing [`NativeToolProvider`].
#[derive(Debug, Default, Clone)]
pub struct CodingToolProvider;

impl CodingToolProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl NativeToolProvider for CodingToolProvider {
    fn namespace(&self) -> &str {
        "coding"
    }

    fn list_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        let Some(ref root) = ctx.project_root else {
            return Vec::new();
        };
        let has_git = is_git_repository(root);
        let server_id = McpServerId::new("native-coding");
        let server_name = "Coding Agent".to_owned();
        let mut specs: Vec<(&str, &str, Value)> = vec![
            (
                "list_dir",
                "List non-ignored files and directories inside the active project workspace.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative directory path (default '.')" }
                    }
                }),
            ),
            (
                "read_file",
                "Read a UTF-8 file inside the active project workspace with optional 1-based line range.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" },
                        "start_line": { "type": "integer", "minimum": 1 },
                        "end_line": { "type": "integer", "minimum": 1 }
                    }
                }),
            ),
            (
                "search_code",
                "Search workspace source files by regex or text pattern (respects .gitignore).",
                json!({
                    "type": "object",
                    "required": ["pattern"],
                    "properties": {
                        "pattern": { "type": "string" },
                        "path": { "type": "string" },
                        "case_insensitive": { "type": "boolean" },
                        "max_hits": { "type": "integer", "minimum": 1, "maximum": 200 }
                    }
                }),
            ),
            (
                "ast_outline",
                "Parse structural AST symbols (functions, structs, traits, classes) and line spans for a file.",
                json!({
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "path": { "type": "string" }
                    }
                }),
            ),
            (
                "repo_summary",
                "Generate a hierarchical symbol summary across workspace files.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "max_files": { "type": "integer", "minimum": 1, "maximum": 100 }
                    }
                }),
            ),
            (
                "propose_edit",
                "Create a new UTF-8 source/text file or replace an existing UTF-8 text file inside the active workspace (works in any regular folder; no Git repository required). Submits the file change to Kestrel's pending review queue — it is NOT written to disk until the user clicks Accept & Apply, so do NOT call read_file/list_dir expecting it on disk yet and do NOT re-submit the same file unchanged. NEVER use this tool for binary office/document files (.docx, .xlsx, .pptx, .pdf) — use work__create_artifact instead. Always pass the complete raw file content in proposed_content — never pass a unified diff or line-numbered read_file output.",
                json!({
                    "type": "object",
                    "required": ["path", "proposed_content"],
                    "properties": {
                        "path": { "type": "string" },
                        "proposed_content": {
                            "type": "string",
                            "description": "Complete raw UTF-8 file content to write. Never include unified diff headers (---/+++/@@) or line-number prefixes (1: ...) from read_file."
                        },
                        "description": { "type": "string" }
                    }
                }),
            ),
            (
                "run_command",
                "Execute a bounded command or test runner inside the project root (requires explicit user approval).",
                json!({
                    "type": "object",
                    "required": ["program"],
                    "properties": {
                        "program": { "type": "string" },
                        "args": { "type": "array", "items": { "type": "string" } },
                        "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 300 }
                    }
                }),
            ),
        ];

        if has_git {
            specs.extend([
                (
                    "git_status",
                    "Show Git branch and working-tree status inside the active project.",
                    json!({ "type": "object", "properties": {} }),
                ),
                (
                    "git_diff",
                    "Show Git unified diff for unstaged or staged changes inside the active project.",
                    json!({
                        "type": "object",
                        "properties": {
                            "path": { "type": "string" },
                            "staged": { "type": "boolean" }
                        }
                    }),
                ),
                (
                    "git_log",
                    "Show recent Git commits inside the active project.",
                    json!({
                        "type": "object",
                        "properties": {
                            "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                        }
                    }),
                ),
                (
                    "git_commit",
                    "Stage validated workspace paths and create a Git commit (requires explicit user approval).",
                    json!({
                        "type": "object",
                        "required": ["message"],
                        "properties": {
                            "message": { "type": "string" },
                            "paths": { "type": "array", "items": { "type": "string" } }
                        }
                    }),
                ),
            ]);
        }

        specs
            .into_iter()
            .map(|(name, desc, schema)| ToolDefinition {
                server_id: server_id.clone(),
                server_name: server_name.clone(),
                name: name.to_owned(),
                qualified_name: format!("coding__{name}"),
                description: desc.to_owned(),
                input_schema: schema,
            })
            .collect()
    }

    fn safety_class(&self, tool_name: &str) -> ToolSafetyClass {
        let short = tool_name.strip_prefix("coding__").unwrap_or(tool_name);
        match short {
            "list_dir" | "read_file" | "search_code" | "ast_outline" | "repo_summary"
            | "git_status" | "git_diff" | "git_log" => ToolSafetyClass::ReadOnly,
            "propose_edit" => ToolSafetyClass::ProposeEdit,
            "git_commit" => ToolSafetyClass::GitCommit,
            "run_command" => ToolSafetyClass::ExecuteCommand,
            _ => ToolSafetyClass::ExecuteCommand,
        }
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        let short = tool_name
            .strip_prefix("coding__")
            .unwrap_or(tool_name)
            .to_owned();
        Box::pin(async move {
            let Some(ref root) = ctx.project_root else {
                return Ok(err_result(
                    tool_call_id,
                    "No active project root directory configured for Coding Agent.".to_owned(),
                ));
            };
            let policy = match WorkspacePolicy::new(root) {
                Ok(p) => p,
                Err(err) => return Ok(err_result(tool_call_id, err.to_string())),
            };

            match dispatch_coding_tool(&policy, ctx, &short, &arguments, cancel).await {
                Ok((content, staged_edit)) => Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content,
                        is_error: false,
                    },
                    staged_edit,
                }),
                Err(CodingToolError::Cancelled) => Err(ProviderError::Cancelled),
                Err(err) => Ok(err_result(tool_call_id, err.to_string())),
            }
        })
    }

    fn apply_staged_edit<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        edit: &'a StagedEdit,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(async move {
            let root = ctx.project_root.as_deref().ok_or_else(|| {
                StorageError::Io("project root directory required to apply staged edit".to_owned())
            })?;
            let policy = WorkspacePolicy::new(root).map_err(|e| StorageError::Io(e.to_string()))?;
            apply_staged_edit_to_disk(&policy, edit).map_err(|e| StorageError::Io(e.to_string()))
        })
    }

    fn apply_staged_hunk<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        edit: &'a StagedEdit,
        hunk_index: usize,
        accept: bool,
    ) -> BoxFuture<'a, Result<StagedEdit, StorageError>> {
        Box::pin(async move {
            let root = ctx.project_root.as_deref().ok_or_else(|| {
                StorageError::Io("project root directory required to apply diff hunk".to_owned())
            })?;
            let policy = WorkspacePolicy::new(root).map_err(|e| StorageError::Io(e.to_string()))?;
            apply_or_reject_staged_hunk(&policy, edit, hunk_index, accept)
                .map_err(|e| StorageError::Io(e.to_string()))
        })
    }

    fn rollback_staged_edit<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        edit: &'a StagedEdit,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(async move {
            let root = ctx.project_root.as_deref().ok_or_else(|| {
                StorageError::Io("project root directory required to rollback edit".to_owned())
            })?;
            let policy = WorkspacePolicy::new(root).map_err(|e| StorageError::Io(e.to_string()))?;
            rollback_staged_edit_on_disk(&policy, edit).map_err(|e| StorageError::Io(e.to_string()))
        })
    }
}

fn err_result(tool_call_id: String, msg: String) -> NativeToolCallResult {
    NativeToolCallResult {
        result: ToolExecutionResult {
            tool_call_id,
            content: msg,
            is_error: true,
        },
        staged_edit: None,
    }
}

async fn dispatch_coding_tool(
    policy: &WorkspacePolicy,
    ctx: &ToolExecutionContext,
    short: &str,
    args: &Value,
    cancel: CancellationToken,
) -> Result<(String, Option<StagedEdit>), CodingToolError> {
    match short {
        "list_dir" => {
            let path = args.get("path").and_then(Value::as_str);
            let entries = list_workspace_dir(policy, path)?;
            Ok((entries.join("\n"), None))
        }
        "read_file" => {
            let path = req_str(args, "path")?;
            let start_line = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            let end_line = args
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            let (rel, body) = read_workspace_file(policy, path, start_line, end_line)?;
            Ok((format!("File: {rel}\n{body}"), None))
        }
        "search_code" => {
            let pattern = req_str(args, "pattern")?;
            let path = args.get("path").and_then(Value::as_str);
            let ci = args
                .get("case_insensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_hits = args
                .get("max_hits")
                .and_then(Value::as_u64)
                .map_or(50, |v| (v as usize).clamp(1, 200));
            let hits = search_code(policy, pattern, path, ci, max_hits)?;
            let text = serde_json::to_string_pretty(&hits).unwrap_or_default();
            Ok((text, None))
        }
        "ast_outline" => {
            let path = req_str(args, "path")?;
            let (abs, rel) = policy.resolve_read_path(path)?;
            let content = std::fs::read_to_string(&abs)
                .map_err(|err| CodingToolError::Io(format!("read '{rel}': {err}")))?;
            let symbols = parse_source_symbols(&rel, &content);
            let text = serde_json::to_string_pretty(&symbols).unwrap_or_default();
            Ok((text, None))
        }
        "repo_summary" => {
            let path = args.get("path").and_then(Value::as_str);
            let max_files = args
                .get("max_files")
                .and_then(Value::as_u64)
                .map_or(30, |v| (v as usize).clamp(1, 100));
            let summary = summarize_repository_hierarchy(policy, path, max_files)?;
            let text = serde_json::to_string_pretty(&summary).unwrap_or_default();
            Ok((text, None))
        }
        "propose_edit" => {
            let path = req_str(args, "path")?;
            let proposed = req_str(args, "proposed_content")?.to_owned();
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("Proposed file edit")
                .to_owned();
            let edit = stage_file_edit(policy, ctx, path, proposed, description)?;
            let summary = format!(
                "STAGED SUCCESSFULLY ({}): '{}' is saved in Kestrel's pending review queue (NOT written to disk yet until the user clicks Accept & Apply; no Git repository or git_commit is needed). Do NOT call read_file or list_dir expecting '{}' on disk yet, and do NOT re-submit '{}' unless you intentionally want to change its content. Move on to the next file or finish your response.\n{}",
                edit.id, edit.rel_path, edit.rel_path, edit.rel_path, edit.unified_diff
            );
            Ok((summary, Some(edit)))
        }
        "git_status" => {
            require_git_repo(policy)?;
            let out = git_status(policy, cancel).await?;
            Ok((format_cmd_output(&out), None))
        }
        "git_diff" => {
            require_git_repo(policy)?;
            let path = args.get("path").and_then(Value::as_str);
            let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
            let out = git_diff(policy, path, staged, cancel).await?;
            Ok((format_cmd_output(&out), None))
        }
        "git_log" => {
            require_git_repo(policy)?;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(10, |v| v as usize);
            let out = git_log(policy, limit, cancel).await?;
            Ok((format_cmd_output(&out), None))
        }
        "git_commit" => {
            require_git_repo(policy)?;
            let message = req_str(args, "message")?;
            let paths: Vec<String> = args
                .get("paths")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let out = git_commit(policy, message, &paths, cancel).await?;
            if out.exit_code != 0 {
                return Err(CodingToolError::Io(format!(
                    "git commit failed (exit {}): {}",
                    out.exit_code,
                    out.stderr.trim()
                )));
            }
            Ok((format_cmd_output(&out), None))
        }
        "run_command" => {
            let program = req_str(args, "program")?;
            let cmd_args: Vec<String> = args
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64);
            let out = run_command_bounded(policy, program, &cmd_args, timeout_secs, cancel).await?;
            let rendered = serde_json::to_string_pretty(&out).unwrap_or_default();
            if out.exit_code != 0 {
                return Err(CodingToolError::Io(rendered));
            }
            Ok((rendered, None))
        }
        other => Err(CodingToolError::InvalidArgument {
            field: "tool_name",
            message: format!("unknown coding tool '{other}'"),
        }),
    }
}

fn require_git_repo(policy: &WorkspacePolicy) -> Result<(), CodingToolError> {
    if is_git_repository(policy.root()) {
        return Ok(());
    }
    Err(CodingToolError::Io(
        "This workspace is a regular folder (not a Git repository). Git is NOT required to create, edit, or save files — use propose_edit directly; the user reviews and applies edits in Kestrel without Git."
            .to_owned(),
    ))
}

fn req_str<'a>(args: &'a Value, field: &'static str) -> Result<&'a str, CodingToolError> {
    args.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| CodingToolError::InvalidArgument {
            field,
            message: format!("missing required string field '{field}'"),
        })
}

fn format_cmd_output(out: &crate::exec::CommandExecutionOutput) -> String {
    let mut s = String::new();
    if !out.stdout.is_empty() {
        s.push_str(&out.stdout);
    }
    if !out.stderr.is_empty() {
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&out.stderr);
    }
    if s.trim().is_empty() {
        format!("(exit code {})", out.exit_code)
    } else {
        s
    }
}
