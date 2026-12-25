//! AI provider port traits, optional capability downcasts, and deterministic registry.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::domain::{
    ChatRequest, ChatStreamEvent, DownloadAction, DownloadInfo, HostHardwareProfile,
    InferenceStats, LoadOptions, ManagedRuntimeStatus, McpServerConfig, McpServerId, ModelId,
    ModelInfo, ModelListFilter, ModelLoadOptions, ModelServerOptions, ProviderCapabilities,
    ProviderConfig, ProviderId, ProviderKind, ProviderStatus, PullProgressEvent, PullRequest,
    PullVariantsInfo, SystemInfo, SystemStats, ToolDefinition, ToolExecutionResult,
};
use crate::error::{ProviderError, StorageError};
use crate::ports::{BoxFuture, BoxStream};
use crate::research::ResearchReport;
use crate::web_tools::{WebFetchResult, WebSearchHit};

/// Streaming event sequence returned by `AiProvider::chat_stream`.
pub type ChatEventStream = BoxStream<'static, Result<ChatStreamEvent, ProviderError>>;

/// Streaming progress sequence returned by `ModelCatalog::pull_model`.
pub type PullProgressStream = BoxStream<'static, Result<PullProgressEvent, ProviderError>>;

/// Optional port rendering a [`ResearchReport`] into PDF bytes without coupling
/// `kestrel-core` directly to `kestrel-tools-work`.
pub trait ResearchPdfExporter: Send + Sync {
    fn render_pdf<'a>(
        &'a self,
        report: &'a ResearchReport,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>>;
}

/// Headless Model Context Protocol (MCP) client port implemented by transport adapters.
pub trait McpClient: Send + Sync {
    /// Connects to `config` (performing `initialize` + `notifications/initialized`) and lists its tools.
    fn connect_and_list_tools(
        &self,
        config: McpServerConfig,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ToolDefinition>, ProviderError>>;

    /// Invokes `tool_name` on `config` with JSON `arguments` after explicit user approval.
    fn call_tool(
        &self,
        config: McpServerConfig,
        tool_call_id: String,
        tool_name: String,
        arguments: serde_json::Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolExecutionResult, ProviderError>>;

    /// Terminates any active session/child process for `server_id`.
    fn disconnect_server<'a>(&'a self, server_id: &'a McpServerId) -> BoxFuture<'a, ()>;

    /// Terminates all active MCP server sessions cleanly (called during shutdown).
    fn disconnect_all(&self) -> BoxFuture<'_, ()>;
}

/// Primary provider port implemented by local and remote inference adapters.
pub trait AiProvider: Send + Sync {
    fn id(&self) -> &ProviderId;
    fn kind(&self) -> ProviderKind;
    fn display_name(&self) -> &str;
    fn provider_capabilities(&self) -> ProviderCapabilities;

    /// Declares backend-specific tool-choice and constrained-decoding capabilities for `model_id`.
    /// Defaults conservatively so unknown OpenAI-compatible endpoints never receive unsupported flags.
    fn tool_calling_capabilities(
        &self,
        _model_id: &ModelId,
    ) -> crate::tool_reliability::BackendToolCapabilities {
        crate::tool_reliability::BackendToolCapabilities::conservative_default()
    }

    fn health_check(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>>;

    fn list_models(
        &self,
        filter: ModelListFilter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>>;

    fn chat_stream(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>>;

    fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
        None
    }

    fn as_model_catalog(&self) -> Option<&dyn ModelCatalog> {
        None
    }

    fn as_model_options(&self) -> Option<&dyn ModelOptions> {
        None
    }

    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> {
        None
    }

    fn as_embedding_provider(&self) -> Option<&dyn EmbeddingProvider> {
        None
    }

    fn as_rerank_provider(&self) -> Option<&dyn RerankProvider> {
        None
    }
}

/// Ranked document score returned by [`RerankProvider::rerank`].
#[derive(Debug, Clone, PartialEq)]
pub struct RerankScore {
    pub index: usize,
    pub relevance_score: f32,
}

/// Optional semantic embeddings capability port (`/v1/embeddings`).
pub trait EmbeddingProvider: Send + Sync {
    fn embed<'a>(
        &'a self,
        model: &'a ModelId,
        inputs: &'a [String],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, ProviderError>>;
}

/// Optional cross-encoder reranking capability port (`/v1/rerank`).
pub trait RerankProvider: Send + Sync {
    fn rerank<'a>(
        &'a self,
        model: &'a ModelId,
        query: &'a str,
        documents: &'a [String],
        top_n: Option<usize>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<RerankScore>, ProviderError>>;
}

/// Provider-agnostic Native Web Search & Page Extraction port (`M10.6c`).
///
/// Implemented in `kestrel-providers` via `reqwest` (`rustls`) for SearXNG, Tavily, Exa,
/// and compatible backends without tying `kestrel-core` to any HTTP client or search vendor.
pub trait WebSearchProvider: Send + Sync {
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<WebSearchHit>, ProviderError>>;

    fn fetch_page<'a>(
        &'a self,
        url: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<WebFetchResult, ProviderError>>;
}

/// Factory port for constructing live [`WebSearchProvider`] instances from persisted settings.
pub trait WebSearchProviderFactory: Send + Sync {
    fn build(
        &self,
        config: &crate::web_tools::WebSearchConfig,
        api_key: Option<String>,
    ) -> Result<Arc<dyn WebSearchProvider>, ProviderError>;

    fn build_default(&self) -> Result<Arc<dyn WebSearchProvider>, ProviderError>;
}

/// Port for zero-configuration lifecycle management of the local inference runtime (`M10.5`).
pub trait ManagedRuntimeController: Send + Sync {
    /// Detects lightweight host hardware specs (RAM, GPU/VRAM, recommended backend).
    fn detect_hardware(&self) -> BoxFuture<'_, HostHardwareProfile>;

    /// Returns the most recently observed managed runtime status without blocking.
    fn status(&self) -> ManagedRuntimeStatus;

    /// Ensures the local inference server is running: adopts an already-healthy local instance
    /// or spawns & supervises a managed child process cleanly.
    fn ensure_started(&self, cancel: CancellationToken) -> BoxFuture<'_, ManagedRuntimeStatus>;

    /// Restarts the managed child runtime (or re-probes an external runtime) for error recovery.
    fn restart(&self, cancel: CancellationToken) -> BoxFuture<'_, ManagedRuntimeStatus>;

    /// Gracefully terminates any managed child process spawned by Kestrel on exit
    /// (never terminating externally owned servers).
    fn shutdown(&self) -> BoxFuture<'_, ()>;
}

/// Optional provider capability port for loading and unloading local models.
pub trait ModelLifecycle: Send + Sync {
    fn load_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        options: LoadOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>>;

    fn unload_model<'a>(
        &'a self,
        model_id: Option<&'a ModelId>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>>;
}

/// Optional provider capability port for downloading and deleting models.
pub trait ModelCatalog: Send + Sync {
    fn pull_model(
        &self,
        request: PullRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PullProgressStream, ProviderError>>;

    fn delete_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        confirm: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>>;

    fn list_downloads(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "downloads listing",
            })
        })
    }

    fn control_download<'a>(
        &'a self,
        _download_id: &'a str,
        _action: DownloadAction,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "download control",
            })
        })
    }

    /// Inspects a remote repository (e.g. Hugging Face or ModelScope) via the provider's
    /// variant-discovery endpoint (`GET /v1/pull/variants`) to list installable GGUF / ONNX /
    /// collection variants, sizes, and optional `mmproj` vision projectors before pulling.
    fn inspect_pull_variants<'a>(
        &'a self,
        _checkpoint: &'a str,
        _source: Option<&'a str>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<PullVariantsInfo, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "pull variant inspection",
            })
        })
    }
}

/// Optional provider capability port for inspecting and saving per-model runtime options.
pub trait ModelOptions: Send + Sync {
    fn get_model_options<'a>(
        &'a self,
        _model_id: &'a ModelId,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ModelServerOptions, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::Unsupported {
                capability: "get model options",
            })
        })
    }

    fn save_model_options<'a>(
        &'a self,
        model_id: &'a ModelId,
        options: ModelLoadOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>>;
}

/// Optional provider capability port for querying host hardware info and stats.
pub trait HardwareTelemetry: Send + Sync {
    fn system_info(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemInfo, ProviderError>>;

    fn system_stats(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemStats, ProviderError>>;

    fn last_inference_stats(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<InferenceStats>, ProviderError>>;
}

/// Factory port constructing concrete `AiProvider` instances from persisted configuration and resolved secrets.
pub trait ProviderFactory: Send + Sync {
    fn build(
        &self,
        config: &ProviderConfig,
        secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError>;
}

/// Default [`ProviderFactory`] returning [`ProviderError::Unsupported`] when no concrete adapter factory is wired.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedProviderFactory;

impl ProviderFactory for UnsupportedProviderFactory {
    fn build(
        &self,
        _config: &ProviderConfig,
        _secret: Option<String>,
    ) -> Result<Arc<dyn AiProvider>, ProviderError> {
        Err(ProviderError::Unsupported {
            capability: "provider factory not configured",
        })
    }
}

/// Registry of active `AiProvider` instances preserving deterministic insertion order.
#[derive(Default)]
pub struct ProviderRegistry {
    providers: HashMap<ProviderId, Arc<dyn AiProvider>>,
    order: Vec<ProviderId>,
}

impl ProviderRegistry {
    /// Creates an empty provider registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no providers are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Returns the number of registered providers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// Registers a provider, replacing an existing entry with the same ID in place
    /// while preserving original display order.
    pub fn register(&mut self, provider: Arc<dyn AiProvider>) -> Option<Arc<dyn AiProvider>> {
        let id = provider.id().clone();
        if !self.providers.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.providers.insert(id, provider)
    }

    /// Removes a provider by ID while keeping the relative order of remaining providers.
    pub fn remove(&mut self, id: &ProviderId) -> Option<Arc<dyn AiProvider>> {
        let removed = self.providers.remove(id);
        if removed.is_some() {
            self.order.retain(|existing| existing != id);
        }
        removed
    }

    /// Looks up a provider by ID.
    #[must_use]
    pub fn get(&self, id: &ProviderId) -> Option<&Arc<dyn AiProvider>> {
        self.providers.get(id)
    }

    /// Iterates over registered providers in deterministic insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn AiProvider>> {
        self.order.iter().filter_map(|id| self.providers.get(id))
    }

    /// Returns the ordered slice of registered provider IDs.
    #[must_use]
    pub fn ids(&self) -> &[ProviderId] {
        &self.order
    }
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderRegistry")
            .field("order", &self.order)
            .finish()
    }
}
