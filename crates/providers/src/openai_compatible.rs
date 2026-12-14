//! Generic OpenAI-compatible provider adapter (`GET /models`, `POST /chat/completions`)
//! reusing Kestrel's shared `rustls` HTTP client, transport security guards, and SSE parser.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use kestrel_core::domain::{
    CapabilitySupport, ChatRequest, ModelCapabilities, ModelId, ModelInfo, ModelListFilter,
    ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, EmbeddingProvider, RerankProvider, RerankScore,
};
use tokio_util::sync::CancellationToken;

use crate::http::{HttpTimeouts, ProviderHttpClient};
use crate::openai_chat::{
    EmbeddingsRequestDto, EmbeddingsResponseDto, OpenAiModelsListDto, RerankRequestDto,
    RerankResponseDto, build_chat_request_dto_with_caps,
};
use crate::security::validate_endpoint;
use crate::tool_capabilities::resolve_openai_compatible_tool_capabilities;

const DEFAULT_LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_LIST_MODELS_TIMEOUT: Duration = Duration::from_secs(15);

/// Adapter communicating with any OpenAI-compatible chat completions endpoint.
pub struct OpenAiCompatibleProvider {
    config: ProviderConfig,
    http: ProviderHttpClient,
}

impl fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatibleProvider")
            .field("id", &self.config.id)
            .field("kind", &self.config.kind)
            .field("display_name", &self.config.display_name)
            .field("base_url", &self.config.base_url)
            .field("api_prefix", &self.config.api_prefix)
            .field("enabled", &self.config.enabled)
            .field("allow_insecure_http", &self.config.allow_insecure_http)
            .field("custom_models_count", &self.config.custom_models.len())
            .field("request_timeout_secs", &self.config.request_timeout_secs)
            .field("http", &self.http)
            .finish()
    }
}

impl OpenAiCompatibleProvider {
    /// Validates endpoint URL, transport security, and headers, returning a `rustls`-backed adapter.
    pub fn new(config: ProviderConfig, api_key: Option<String>) -> Result<Self, ProviderError> {
        if config.kind != ProviderKind::OpenAiCompatible {
            return Err(ProviderError::ProtocolError {
                status: None,
                message: format!(
                    "OpenAiCompatibleProvider expected kind 'openai_compatible', got '{}'",
                    config.kind
                ),
            });
        }

        let endpoint = validate_endpoint(&config.base_url, &config.api_prefix)?;
        let default_connect = if endpoint.is_loopback {
            DEFAULT_LOOPBACK_CONNECT_TIMEOUT
        } else {
            DEFAULT_REMOTE_CONNECT_TIMEOUT
        };
        let effective_request_secs = config.request_timeout_secs.filter(|secs| *secs > 0);
        let connect_timeout = effective_request_secs
            .map(Duration::from_secs)
            .map_or(default_connect, |req| default_connect.min(req));

        let http = ProviderHttpClient::new_with_credential_hint(
            endpoint,
            api_key,
            config.api_key_ref.is_some(),
            config.allow_insecure_http,
            config.custom_headers.clone(),
            connect_timeout,
        )?;

        Ok(Self { config, http })
    }

    fn probe_timeout(&self) -> Duration {
        self.config
            .request_timeout_secs
            .filter(|secs| *secs > 0)
            .map(Duration::from_secs)
            .map_or(DEFAULT_PROBE_TIMEOUT, |req| DEFAULT_PROBE_TIMEOUT.min(req))
    }

    fn list_models_timeout(&self) -> Duration {
        self.config
            .request_timeout_secs
            .filter(|secs| *secs > 0)
            .map(Duration::from_secs)
            .map_or(DEFAULT_LIST_MODELS_TIMEOUT, |req| {
                DEFAULT_LIST_MODELS_TIMEOUT.min(req)
            })
    }

    fn stream_idle_timeout(&self) -> Duration {
        self.config
            .request_timeout_secs
            .filter(|secs| *secs > 0)
            .map(Duration::from_secs)
            .unwrap_or_else(|| HttpTimeouts::default().stream_idle)
    }

    fn cleaned_custom_models(&self) -> Vec<String> {
        let mut out = Vec::new();
        for raw in &self.config.custom_models {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
        out
    }

    fn build_model_info(
        &self,
        id: String,
        display_name: Option<String>,
        context_length: Option<u32>,
    ) -> ModelInfo {
        let display = display_name
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.clone());
        ModelInfo {
            provider_id: self.config.id.clone(),
            id: ModelId::new(id),
            display_name: display,
            recipe: None,
            backend: None,
            size_bytes: None,
            downloaded: true,
            loaded: false,
            capabilities: conservative_remote_capabilities(context_length),
            labels: Vec::new(),
        }
    }
}

impl AiProvider for OpenAiCompatibleProvider {
    fn id(&self) -> &ProviderId {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }

    fn display_name(&self) -> &str {
        &self.config.display_name
    }

    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_lifecycle: false,
            supports_catalog: false,
            supports_per_model_options: false,
            supports_hardware_telemetry: false,
        }
    }

    fn health_check(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("models");
            match self
                .http
                .get_json::<OpenAiModelsListDto>(url, self.probe_timeout(), cancel)
                .await
            {
                Ok(_) => Ok(ProviderStatus {
                    healthy: true,
                    version: None,
                    loaded_models: Vec::new(),
                    max_loaded_models: None,
                }),
                Err(err) if is_models_endpoint_unsupported(&err) => {
                    if !self.cleaned_custom_models().is_empty() {
                        Ok(ProviderStatus {
                            healthy: true,
                            version: Some(
                                "models endpoint unsupported; using manual models".to_owned(),
                            ),
                            loaded_models: Vec::new(),
                            max_loaded_models: None,
                        })
                    } else {
                        Err(err)
                    }
                }
                Err(err) => Err(err),
            }
        })
    }

    fn list_models(
        &self,
        _filter: ModelListFilter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("models");
            let custom = self.cleaned_custom_models();

            let mut by_id: BTreeMap<String, ModelInfo> = BTreeMap::new();
            match self
                .http
                .get_json::<OpenAiModelsListDto>(url, self.list_models_timeout(), cancel)
                .await
            {
                Ok(dto) => {
                    for entry in dto.data {
                        let Some(raw_id) = entry.id.as_deref() else {
                            continue;
                        };
                        let trimmed = raw_id.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let ctx = entry.effective_context_length();
                        let info = self.build_model_info(trimmed.to_owned(), entry.name, ctx);
                        by_id.insert(trimmed.to_owned(), info);
                    }
                }
                Err(err) if is_models_endpoint_unsupported(&err) && !custom.is_empty() => {}
                Err(err) => return Err(err),
            }

            // Merge manual custom_models (server metadata wins when IDs overlap).
            for manual_id in custom {
                by_id
                    .entry(manual_id.clone())
                    .or_insert_with(|| self.build_model_info(manual_id, None, None));
            }

            Ok(by_id.into_values().collect())
        })
    }

    fn tool_calling_capabilities(
        &self,
        model_id: &ModelId,
    ) -> kestrel_core::tool_reliability::BackendToolCapabilities {
        resolve_openai_compatible_tool_capabilities(&self.config, model_id)
    }

    fn chat_stream(
        &self,
        mut request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("chat/completions");
            request.messages =
                kestrel_core::chat_service::normalize_system_messages(request.messages);
            let caps = self.tool_calling_capabilities(&request.model);
            let body = build_chat_request_dto_with_caps(&request, caps);
            self.http
                .post_sse_stream(url, &body, self.stream_idle_timeout(), cancel)
                .await
        })
    }

    fn as_embedding_provider(&self) -> Option<&dyn EmbeddingProvider> {
        Some(self)
    }

    fn as_rerank_provider(&self) -> Option<&dyn RerankProvider> {
        Some(self)
    }
}

impl EmbeddingProvider for OpenAiCompatibleProvider {
    fn embed<'a>(
        &'a self,
        model: &'a ModelId,
        inputs: &'a [String],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("embeddings");
            let body = EmbeddingsRequestDto {
                model: model.as_str(),
                input: inputs,
            };
            let mut resp: EmbeddingsResponseDto = self
                .http
                .post_json(url, &body, self.stream_idle_timeout(), cancel)
                .await?;
            resp.data.sort_by_key(|item| item.index);
            Ok(resp.data.into_iter().map(|i| i.embedding).collect())
        })
    }
}

impl RerankProvider for OpenAiCompatibleProvider {
    fn rerank<'a>(
        &'a self,
        model: &'a ModelId,
        query: &'a str,
        documents: &'a [String],
        top_n: Option<usize>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<RerankScore>, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("rerank");
            let body = RerankRequestDto {
                model: model.as_str(),
                query,
                documents,
                top_n,
            };
            let resp: RerankResponseDto = self
                .http
                .post_json(url, &body, self.stream_idle_timeout(), cancel)
                .await?;
            Ok(resp
                .results
                .into_iter()
                .map(|r| RerankScore {
                    index: r.index,
                    relevance_score: r.relevance_score,
                })
                .collect())
        })
    }
}

fn conservative_remote_capabilities(context_length: Option<u32>) -> ModelCapabilities {
    ModelCapabilities {
        supports_assistant_prefill: CapabilitySupport::Unsupported,
        supports_reasoning: CapabilitySupport::Unknown,
        supports_extended_samplers: CapabilitySupport::Unsupported,
        supports_vision: CapabilitySupport::Unknown,
        supports_tools: CapabilitySupport::Unknown,
        supports_structured_output: CapabilitySupport::Unknown,
        context_length,
    }
}

fn is_models_endpoint_unsupported(err: &ProviderError) -> bool {
    matches!(
        err,
        ProviderError::ProtocolError {
            status: Some(404 | 405),
            ..
        } | ProviderError::ModelNotFound { .. }
    )
}
