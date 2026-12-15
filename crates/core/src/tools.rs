//! Unified `ToolRegistry` unifying built-in native tools (Coding Agent M10, Work Agent M11)
//! and external MCP server tools (`M7c`) behind one capability gate and explicit approval pipeline.

use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::activity::ToolProgressReporter;
use crate::domain::{
    StagedEdit, ToolDefinition, ToolExecutionContext, ToolExecutionResult, ToolSafetyClass,
};
use crate::error::{ProviderError, StorageError};
use crate::ports::BoxFuture;

/// Output of executing a native built-in tool, optionally staging a reviewable [`StagedEdit`]
/// instead of mutating workspace files directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeToolCallResult {
    pub result: ToolExecutionResult,
    pub staged_edit: Option<StagedEdit>,
}

/// Extension trait implemented by built-in native tool suites (`crates/tools-coding`,
/// `crates/tools-work`, etc.) and registered in [`ToolRegistry`].
pub trait NativeToolProvider: Send + Sync {
    /// Stable namespace prefix (e.g. `"coding"` -> `coding__read_file`).
    fn namespace(&self) -> &str;

    /// Returns available tool definitions for `ctx` (e.g. empty if no `project_root` is bound).
    fn list_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition>;

    /// Risk classification for `tool_name` (unqualified or qualified) governing approval rules.
    fn safety_class(&self, tool_name: &str) -> ToolSafetyClass;

    /// Executes a single native tool invocation cleanly with cancellation support.
    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>>;

    /// Optional progress-aware execution hook for native tools that can report real measurable
    /// progress. Defaults to [`Self::call_tool`] without fabricating progress.
    fn call_tool_with_progress<'a>(
        &'a self,
        ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        _progress: Option<Arc<dyn ToolProgressReporter>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        self.call_tool(ctx, tool_call_id, tool_name, arguments, cancel)
    }

    /// Applies an explicitly accepted [`StagedEdit`] to disk after verifying its base SHA-256.
    fn apply_staged_edit<'a>(
        &'a self,
        _ctx: &'a ToolExecutionContext,
        _edit: &'a StagedEdit,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "this native tool provider does not support staged edits".to_owned(),
            ))
        })
    }

    /// Applies (`accept = true`) or rejects (`accept = false`) a single diff hunk by 0-based index,
    /// immediately updating disk on acceptance (after SHA-256 verification) and returning the
    /// refreshed [`StagedEdit`] representing any remaining pending hunks.
    fn apply_staged_hunk<'a>(
        &'a self,
        _ctx: &'a ToolExecutionContext,
        _edit: &'a StagedEdit,
        _hunk_index: usize,
        _accept: bool,
    ) -> BoxFuture<'a, Result<StagedEdit, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "this native tool provider does not support hunk-level staged edits".to_owned(),
            ))
        })
    }

    /// Rolls back a previously applied [`StagedEdit`] to its `original_content` (or removes a
    /// newly created file if `original_sha256` was `None`).
    fn rollback_staged_edit<'a>(
        &'a self,
        _ctx: &'a ToolExecutionContext,
        _edit: &'a StagedEdit,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        Box::pin(async {
            Err(StorageError::Io(
                "this native tool provider does not support staged edit rollback".to_owned(),
            ))
        })
    }
}

/// Unified registry merging built-in native tool providers with external MCP tools.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    native_providers: Vec<Arc<dyn NativeToolProvider>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let namespaces: Vec<&str> = self
            .native_providers
            .iter()
            .map(|p| p.namespace())
            .collect();
        f.debug_struct("ToolRegistry")
            .field("namespaces", &namespaces)
            .finish()
    }
}

impl ToolRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a native tool provider, replacing any existing provider with the same namespace.
    pub fn register(&mut self, provider: Arc<dyn NativeToolProvider>) {
        let ns = provider.namespace().to_owned();
        if let Some(slot) = self
            .native_providers
            .iter_mut()
            .find(|p| p.namespace() == ns)
        {
            *slot = provider;
        } else {
            self.native_providers.push(provider);
        }
    }

    /// Lists all native tools currently eligible in `ctx`.
    #[must_use]
    pub fn list_native_tools(&self, ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        let mut out = Vec::new();
        for p in &self.native_providers {
            out.extend(p.list_tools(ctx));
        }
        out.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
        out
    }

    /// Merges native tools and external MCP tools into one sorted deduplicated catalog.
    #[must_use]
    pub fn list_unified_tools(
        &self,
        ctx: &ToolExecutionContext,
        mcp_tools: Vec<ToolDefinition>,
    ) -> Vec<ToolDefinition> {
        let mut out = self.list_native_tools(ctx);
        for mcp in mcp_tools {
            if !out.iter().any(|t| t.qualified_name == mcp.qualified_name) {
                out.push(mcp);
            }
        }
        out.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
        out
    }

    /// Looks up the native provider owning `qualified_or_short_name` for `ctx`.
    #[must_use]
    pub fn find_native(
        &self,
        ctx: &ToolExecutionContext,
        tool_name: &str,
    ) -> Option<(Arc<dyn NativeToolProvider>, ToolDefinition)> {
        for p in &self.native_providers {
            for def in p.list_tools(ctx) {
                if def.qualified_name == tool_name || def.name == tool_name {
                    return Some((Arc::clone(p), def));
                }
            }
        }
        None
    }

    /// Returns the [`ToolSafetyClass`] for a native tool, defaulting conservatively to
    /// [`ToolSafetyClass::ExecuteCommand`] for unknown or external MCP tools.
    #[must_use]
    pub fn safety_class(&self, ctx: &ToolExecutionContext, tool_name: &str) -> ToolSafetyClass {
        if let Some((provider, def)) = self.find_native(ctx, tool_name) {
            provider.safety_class(&def.name)
        } else {
            ToolSafetyClass::ExecuteCommand
        }
    }

    /// Dispatches a native tool invocation by qualified or short name.
    pub async fn call_native(
        &self,
        ctx: &ToolExecutionContext,
        tool_call_id: String,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Option<Result<NativeToolCallResult, ProviderError>> {
        self.call_native_with_progress(ctx, tool_call_id, tool_name, arguments, None, cancel)
            .await
    }

    /// Dispatches a native tool invocation with an optional real [`ToolProgressReporter`].
    pub async fn call_native_with_progress(
        &self,
        ctx: &ToolExecutionContext,
        tool_call_id: String,
        tool_name: &str,
        arguments: Value,
        progress: Option<Arc<dyn ToolProgressReporter>>,
        cancel: CancellationToken,
    ) -> Option<Result<NativeToolCallResult, ProviderError>> {
        let (provider, def) = self.find_native(ctx, tool_name)?;
        Some(
            provider
                .call_tool_with_progress(ctx, tool_call_id, &def.name, arguments, progress, cancel)
                .await,
        )
    }

    /// Applies a staged edit using the first registered native provider capable of staging edits.
    pub async fn apply_staged_edit(
        &self,
        ctx: &ToolExecutionContext,
        edit: &StagedEdit,
    ) -> Result<String, StorageError> {
        for p in &self.native_providers {
            if p.namespace() == "coding" {
                return p.apply_staged_edit(ctx, edit).await;
            }
        }
        if let Some(first) = self.native_providers.first() {
            return first.apply_staged_edit(ctx, edit).await;
        }
        Err(StorageError::Io(
            "no native coding tool provider registered to apply staged edit".to_owned(),
        ))
    }

    /// Applies or rejects a single diff hunk on a staged edit using the coding provider.
    pub async fn apply_staged_hunk(
        &self,
        ctx: &ToolExecutionContext,
        edit: &StagedEdit,
        hunk_index: usize,
        accept: bool,
    ) -> Result<StagedEdit, StorageError> {
        for p in &self.native_providers {
            if p.namespace() == "coding" {
                return p.apply_staged_hunk(ctx, edit, hunk_index, accept).await;
            }
        }
        if let Some(first) = self.native_providers.first() {
            return first.apply_staged_hunk(ctx, edit, hunk_index, accept).await;
        }
        Err(StorageError::Io(
            "no native coding tool provider registered for hunk diff apply".to_owned(),
        ))
    }

    /// Rolls back a previously applied staged edit to its pre-apply backup content.
    pub async fn rollback_staged_edit(
        &self,
        ctx: &ToolExecutionContext,
        edit: &StagedEdit,
    ) -> Result<String, StorageError> {
        for p in &self.native_providers {
            if p.namespace() == "coding" {
                return p.rollback_staged_edit(ctx, edit).await;
            }
        }
        if let Some(first) = self.native_providers.first() {
            return first.rollback_staged_edit(ctx, edit).await;
        }
        Err(StorageError::Io(
            "no native coding tool provider registered to rollback staged edit".to_owned(),
        ))
    }
}
