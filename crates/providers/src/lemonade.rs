//! Lemonade Server provider adapter implementing `AiProvider`, `ModelLifecycle`,
//! and `HardwareTelemetry`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::Duration;

use futures_util::StreamExt;
use kestrel_core::domain::{
    BackendDescriptor, BackendId, CapabilitySupport, ChatRequest, DownloadAction, DownloadInfo,
    GpuDeviceInfo, InferenceStats, LoadOptions, LoadedModelInfo, ModelCapabilities, ModelId,
    ModelInfo, ModelListFilter, ModelLoadOptions, ModelServerOptions, ProviderCapabilities,
    ProviderConfig, ProviderId, ProviderKind, ProviderStatus, PullProgressEvent, PullRequest,
    PullVariantInfo, PullVariantsInfo, RecipeBackends, RecipeId, StorageInfo, SystemInfo,
    SystemStats,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, EmbeddingProvider, HardwareTelemetry, ModelCatalog,
    ModelLifecycle, ModelOptions, PullProgressStream, RerankProvider, RerankScore,
};
use serde::{Deserialize, Deserializer, Serialize};
use tokio_util::sync::CancellationToken;

use crate::http::{
    HttpTimeouts, ProviderHttpClient, classify_error_message, percent_encode_path_segment,
};
use crate::openai_chat::{
    EmbeddingsRequestDto, EmbeddingsResponseDto, RerankRequestDto, RerankResponseDto,
    build_chat_request_dto_with_caps,
};
use crate::security::validate_endpoint;
use crate::tool_capabilities::resolve_lemonade_tool_capabilities;

const DEFAULT_LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_TELEMETRY_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const LOAD_MODEL_TIMEOUT: Duration = Duration::from_secs(300);
const UNLOAD_MODEL_TIMEOUT: Duration = Duration::from_secs(30);
const DELETE_MODEL_TIMEOUT: Duration = Duration::from_secs(60);
const MODEL_OPTIONS_TIMEOUT: Duration = Duration::from_secs(15);
const PULL_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const BYTES_PER_KIB: f64 = 1024.0;
const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const BYTES_PER_TIB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
const MAX_SMALL_GB_INTEGER: u64 = 1_048_576;

/// Adapter communicating with a local or remote Lemonade Server instance.
pub struct LemonadeProvider {
    config: ProviderConfig,
    http: ProviderHttpClient,
}

impl fmt::Debug for LemonadeProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LemonadeProvider")
            .field("id", &self.config.id)
            .field("kind", &self.config.kind)
            .field("display_name", &self.config.display_name)
            .field("base_url", &self.config.base_url)
            .field("api_prefix", &self.config.api_prefix)
            .field("enabled", &self.config.enabled)
            .field("allow_insecure_http", &self.config.allow_insecure_http)
            .field("request_timeout_secs", &self.config.request_timeout_secs)
            .field("http", &self.http)
            .finish()
    }
}

impl LemonadeProvider {
    /// Validates endpoint configuration and builds a `rustls`-backed Lemonade provider adapter.
    pub fn new(config: ProviderConfig, api_key: Option<String>) -> Result<Self, ProviderError> {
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

    fn stream_idle_timeout(&self) -> Duration {
        self.config
            .request_timeout_secs
            .filter(|secs| *secs > 0)
            .map(Duration::from_secs)
            .unwrap_or_else(|| HttpTimeouts::default().stream_idle)
    }
}

impl AiProvider for LemonadeProvider {
    fn id(&self) -> &ProviderId {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Lemonade
    }

    fn display_name(&self) -> &str {
        &self.config.display_name
    }

    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_lifecycle: true,
            supports_catalog: true,
            supports_per_model_options: true,
            supports_hardware_telemetry: true,
        }
    }

    fn health_check(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ProviderStatus, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("health");
            let dto: HealthResponseDto = self
                .http
                .get_json(url, HEALTH_TELEMETRY_TIMEOUT, cancel)
                .await?;
            Ok(map_health_status(dto))
        })
    }

    fn list_models(
        &self,
        filter: ModelListFilter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ModelInfo>, ProviderError>> {
        Box::pin(async move {
            let url = match filter {
                ModelListFilter::InstalledOnly => self.http.build_url("models"),
                ModelListFilter::AllCatalog => self
                    .http
                    .build_url_with_query("models", &[("show_all", "true")]),
            };

            let dto: ModelsResponseDto = self
                .http
                .get_json(url, LIST_MODELS_TIMEOUT, cancel.clone())
                .await?;

            // Merge live loaded flags best-effort without masking /models if /health temporarily fails.
            let loaded_by_id = match self.health_check(cancel).await {
                Ok(status) => Some(
                    status
                        .loaded_models
                        .into_iter()
                        .map(|loaded| (loaded.model_id.clone(), loaded))
                        .collect::<HashMap<ModelId, LoadedModelInfo>>(),
                ),
                Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
                Err(_) => None,
            };

            let default_downloaded = matches!(filter, ModelListFilter::InstalledOnly);
            let models = dto
                .data
                .into_iter()
                .filter_map(|entry| {
                    map_model_entry(
                        entry,
                        &self.config.id,
                        default_downloaded,
                        loaded_by_id.as_ref(),
                    )
                })
                .collect();

            Ok(models)
        })
    }

    fn tool_calling_capabilities(
        &self,
        model_id: &ModelId,
    ) -> kestrel_core::tool_reliability::BackendToolCapabilities {
        resolve_lemonade_tool_capabilities(model_id)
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

    fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
        Some(self)
    }

    fn as_model_catalog(&self) -> Option<&dyn ModelCatalog> {
        Some(self)
    }

    fn as_model_options(&self) -> Option<&dyn ModelOptions> {
        Some(self)
    }

    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> {
        Some(self)
    }

    fn as_embedding_provider(&self) -> Option<&dyn EmbeddingProvider> {
        Some(self)
    }

    fn as_rerank_provider(&self) -> Option<&dyn RerankProvider> {
        Some(self)
    }
}

impl EmbeddingProvider for LemonadeProvider {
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

impl RerankProvider for LemonadeProvider {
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

impl ModelLifecycle for LemonadeProvider {
    fn load_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        options: LoadOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("load");
            let body = LoadRequestDto {
                model_name: model_id.as_str(),
                ctx_size: options.ctx_size,
                llamacpp_backend: options
                    .backend
                    .as_ref()
                    .map(BackendId::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                llamacpp_device: options
                    .device
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                llamacpp_args: options
                    .extra_args
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                merge_args: options.merge_args,
                save_options: options.save_options,
            };

            let resp: StatusMessageDto = self
                .http
                .post_json(url, &body, LOAD_MODEL_TIMEOUT, cancel)
                .await?;
            check_status_message(resp, "model load failed", Some(model_id))
        })
    }

    fn unload_model<'a>(
        &'a self,
        model_id: Option<&'a ModelId>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("unload");
            let body = UnloadRequestDto {
                model_name: model_id.map(ModelId::as_str),
            };
            let resp: StatusMessageDto = self
                .http
                .post_json(url, &body, UNLOAD_MODEL_TIMEOUT, cancel)
                .await?;
            check_status_message(resp, "model unload failed", model_id)
        })
    }
}

impl ModelCatalog for LemonadeProvider {
    fn pull_model(
        &self,
        request: PullRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<PullProgressStream, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("pull");
            let model_name = request.model_id.as_str().trim();
            let checkpoint = request
                .checkpoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            // Lemonade treats any `/v1/pull` payload containing `checkpoint` or `recipe` as
            // registering a new custom model definition, which requires a `user.*` prefix.
            // Built-in catalog models must omit `recipe` and `checkpoint` when pulling.
            let is_custom_registration = model_name.starts_with("user.") || checkpoint.is_some();
            let recipe = if is_custom_registration {
                request
                    .recipe
                    .as_ref()
                    .map(RecipeId::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let mmproj = if is_custom_registration {
                request
                    .mmproj
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let labels = if is_custom_registration && !request.labels.is_empty() {
                Some(request.labels.as_slice())
            } else {
                None
            };
            let source = if is_custom_registration {
                request
                    .source
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            let body = PullRequestDto {
                model_name,
                stream: true,
                checkpoint,
                recipe,
                mmproj,
                labels,
                source,
            };
            let raw_stream = self
                .http
                .post_raw_sse_stream(url, &body, PULL_STREAM_IDLE_TIMEOUT, cancel)
                .await?;
            let mapped = futures_util::stream::unfold(
                (raw_stream, false, false),
                |(mut raw_stream, finished, saw_done)| async move {
                    if finished {
                        return None;
                    }
                    loop {
                        match raw_stream.next().await {
                            None => {
                                if saw_done {
                                    return None;
                                }
                                return Some((
                                    Err(ProviderError::ProtocolError {
                                        status: None,
                                        message: "pull SSE stream closed before completion"
                                            .to_owned(),
                                    }),
                                    (raw_stream, true, saw_done),
                                ));
                            }
                            Some(Err(err)) => {
                                return Some((Err(err), (raw_stream, true, saw_done)));
                            }
                            Some(Ok((event_name, data))) => {
                                let trimmed = data.trim();
                                if trimmed.is_empty() || trimmed == "[DONE]" {
                                    continue;
                                }
                                match map_pull_sse_frame(event_name.as_deref(), trimmed) {
                                    Ok(progress) => {
                                        let done = progress.done;
                                        return Some((
                                            Ok(progress),
                                            (raw_stream, done, saw_done || done),
                                        ));
                                    }
                                    Err(err) => {
                                        return Some((Err(err), (raw_stream, true, saw_done)));
                                    }
                                }
                            }
                        }
                    }
                },
            );
            Ok(Box::pin(mapped) as PullProgressStream)
        })
    }

    fn delete_model<'a>(
        &'a self,
        model_id: &'a ModelId,
        confirm: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            if !confirm {
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: "explicit confirmation is required before deleting a model".to_owned(),
                });
            }
            let url = self.http.build_url("delete");
            let body = DeleteRequestDto {
                model_name: model_id.as_str(),
            };
            let resp: StatusMessageDto = self
                .http
                .post_json(url, &body, DELETE_MODEL_TIMEOUT, cancel)
                .await?;
            check_status_message(resp, "model deletion failed", Some(model_id))
        })
    }

    fn list_downloads(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("downloads");
            let dtos: Vec<DownloadItemDto> = match self
                .http
                .get_json(url, HEALTH_TELEMETRY_TIMEOUT, cancel)
                .await
            {
                Ok(items) => items,
                Err(ProviderError::ModelNotFound { .. })
                | Err(ProviderError::ProtocolError {
                    status: Some(404), ..
                }) => {
                    return Err(ProviderError::Unsupported {
                        capability: "downloads listing",
                    });
                }
                Err(err) => return Err(err),
            };
            Ok(dtos.into_iter().map(map_download_item).collect())
        })
    }

    fn control_download<'a>(
        &'a self,
        download_id: &'a str,
        action: DownloadAction,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("downloads/control");
            let body = DownloadControlRequestDto {
                id: download_id,
                action: action.as_str(),
            };
            let resp: StatusMessageDto = self
                .http
                .post_json(url, &body, HEALTH_TELEMETRY_TIMEOUT, cancel)
                .await?;
            check_status_message(resp, "download control failed", None)
        })
    }

    fn inspect_pull_variants<'a>(
        &'a self,
        checkpoint: &'a str,
        source: Option<&'a str>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<PullVariantsInfo, ProviderError>> {
        Box::pin(async move {
            let mut query: Vec<(&str, &str)> = vec![("checkpoint", checkpoint.trim())];
            if let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) {
                query.push(("source", src));
            }
            let url = self.http.build_url_with_query("pull/variants", &query);
            let dto: PullVariantsResponseDto =
                match self.http.get_json(url, MODEL_OPTIONS_TIMEOUT, cancel).await {
                    Ok(resp) => resp,
                    Err(ProviderError::ModelNotFound { .. })
                    | Err(ProviderError::ProtocolError {
                        status: Some(404), ..
                    }) => {
                        return Err(ProviderError::Unsupported {
                            capability: "pull variant inspection",
                        });
                    }
                    Err(err) => return Err(err),
                };
            Ok(PullVariantsInfo {
                checkpoint: dto.checkpoint,
                source: dto.source,
                recipe: dto.recipe,
                repo_kind: dto.repo_kind,
                suggested_name: dto.suggested_name,
                suggested_labels: dto.suggested_labels,
                mmproj_files: dto.mmproj_files,
                draft_files: dto.draft_files,
                variants: dto
                    .variants
                    .into_iter()
                    .map(|v| PullVariantInfo {
                        name: v.name,
                        primary_file: v.primary_file,
                        draft_file: v.draft_file,
                        files: v.files,
                        sharded: v.sharded,
                        size_bytes: v.size_bytes,
                    })
                    .collect(),
            })
        })
    }
}

impl ModelOptions for LemonadeProvider {
    fn get_model_options<'a>(
        &'a self,
        model_id: &'a ModelId,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ModelServerOptions, ProviderError>> {
        Box::pin(async move {
            let encoded = percent_encode_path_segment(model_id.as_str());
            let url = self.http.build_url(&format!("models/{encoded}/options"));
            let dto: ModelOptionsResponseDto = self
                .http
                .get_json(url, MODEL_OPTIONS_TIMEOUT, cancel)
                .await?;
            Ok(map_model_server_options(model_id, dto))
        })
    }

    fn save_model_options<'a>(
        &'a self,
        model_id: &'a ModelId,
        options: ModelLoadOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ProviderError>> {
        Box::pin(async move {
            let encoded = percent_encode_path_segment(model_id.as_str());
            let url = self.http.build_url(&format!("models/{encoded}/options"));
            let body = SaveModelOptionsDto {
                ctx_size: options.ctx_size,
                llamacpp_backend: options
                    .backend
                    .as_ref()
                    .map(BackendId::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                llamacpp_device: options
                    .device
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                llamacpp_args: options
                    .extra_args
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                merge_args: options.merge_args,
            };
            let resp: StatusMessageDto = self
                .http
                .post_json(url, &body, MODEL_OPTIONS_TIMEOUT, cancel)
                .await?;
            check_status_message(resp, "saving model options failed", Some(model_id))
        })
    }
}

impl HardwareTelemetry for LemonadeProvider {
    fn system_info(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemInfo, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("system-info");
            let raw: serde_json::Value = self
                .http
                .get_json(url, HEALTH_TELEMETRY_TIMEOUT, cancel)
                .await?;
            let dto =
                SystemInfoDto::deserialize(&raw).map_err(|err| ProviderError::ProtocolError {
                    status: Some(200),
                    message: format!("invalid /system-info JSON payload: {err}"),
                })?;
            Ok(map_system_info(dto, raw))
        })
    }

    fn system_stats(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SystemStats, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("system-stats");
            let raw: serde_json::Value = self
                .http
                .get_json(url, HEALTH_TELEMETRY_TIMEOUT, cancel)
                .await?;
            let dto =
                SystemStatsDto::deserialize(&raw).map_err(|err| ProviderError::ProtocolError {
                    status: Some(200),
                    message: format!("invalid /system-stats JSON payload: {err}"),
                })?;
            Ok(map_system_stats(dto, raw))
        })
    }

    fn last_inference_stats(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<InferenceStats>, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("stats");
            let dto = match self
                .http
                .get_json::<StatsDto>(url, HEALTH_TELEMETRY_TIMEOUT, cancel)
                .await
            {
                Ok(dto) => dto,
                Err(ProviderError::ModelNotFound { .. }) => return Ok(None),
                Err(err) => return Err(err),
            };
            Ok(map_inference_stats(dto))
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct HealthResponseDto {
    status: Option<String>,
    version: Option<String>,
    model_loaded: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    all_models_loaded: Vec<LoadedModelDto>,
    max_loaded_models: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    max_models: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LoadedModelDto {
    model_name: Option<String>,
    id: Option<String>,
    recipe: Option<String>,
    backend: Option<String>,
    llamacpp_backend: Option<String>,
    device: Option<String>,
    #[serde(rename = "type", alias = "model_type")]
    model_type: Option<String>,
    recipe_options: Option<LoadedRecipeOptionsDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LoadedRecipeOptionsDto {
    backend: Option<String>,
    llamacpp_backend: Option<String>,
    whispercpp_backend: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelsResponseDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    data: Vec<ModelEntryDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelEntryDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: String,
    display_name: Option<String>,
    name: Option<String>,
    recipe: Option<String>,
    backend: Option<String>,
    size_bytes: Option<u64>,
    size: Option<serde_json::Value>,
    downloaded: Option<bool>,
    loaded: Option<bool>,
    context_length: Option<i64>,
    max_context_window: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    labels: Vec<String>,
}

#[derive(Debug, Serialize)]
struct LoadRequestDto<'a> {
    model_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ctx_size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llamacpp_backend: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llamacpp_device: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    llamacpp_args: Option<&'a str>,
    #[serde(skip_serializing_if = "is_false")]
    merge_args: bool,
    #[serde(skip_serializing_if = "is_false")]
    save_options: bool,
}

#[derive(Debug, Serialize)]
struct UnloadRequestDto<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    model_name: Option<&'a str>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StatusMessageDto {
    status: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SystemInfoDto {
    os: Option<String>,
    #[serde(rename = "OS Version")]
    os_version: Option<String>,
    cpu: Option<String>,
    processor: Option<String>,
    #[serde(rename = "Processor")]
    processor_title: Option<String>,
    total_ram_bytes: Option<u64>,
    system_ram_gb: Option<f64>,
    #[serde(rename = "Physical Memory")]
    physical_memory: Option<String>,
    #[serde(default)]
    devices: SystemDevicesDto,
    #[serde(default)]
    model_storage: Option<ModelStorageDto>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    recipes: BTreeMap<String, RecipeDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SystemDevicesDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    amd_gpu: Vec<DeviceGpuDto>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    nvidia_gpu: Vec<DeviceGpuDto>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    intel_gpu: Vec<DeviceGpuDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DeviceGpuDto {
    available: Option<bool>,
    error: Option<String>,
    name: Option<String>,
    family: Option<String>,
    integrated: Option<bool>,
    vram_gb: Option<f64>,
    virtual_mem_gb: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelStorageDto {
    path: Option<String>,
    free_bytes: Option<u64>,
    used_bytes: Option<u64>,
    total_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PullRequestDto<'a> {
    model_name: &'a str,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recipe: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mmproj: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    labels: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PullVariantDto {
    name: String,
    primary_file: String,
    draft_file: Option<String>,
    files: Vec<String>,
    sharded: bool,
    size_bytes: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PullVariantsResponseDto {
    checkpoint: String,
    source: String,
    recipe: String,
    repo_kind: String,
    suggested_name: String,
    suggested_labels: Vec<String>,
    mmproj_files: Vec<String>,
    draft_files: Vec<String>,
    variants: Vec<PullVariantDto>,
}

#[derive(Debug, Serialize)]
struct DeleteRequestDto<'a> {
    model_name: &'a str,
}

#[derive(Debug, Serialize)]
struct DownloadControlRequestDto<'a> {
    id: &'a str,
    action: &'a str,
}

#[derive(Debug, Serialize)]
struct SaveModelOptionsDto<'a> {
    ctx_size: Option<u32>,
    llamacpp_backend: Option<&'a str>,
    llamacpp_device: Option<&'a str>,
    llamacpp_args: Option<&'a str>,
    merge_args: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PullSseFrameDto {
    id: Option<String>,
    download_id: Option<String>,
    status: Option<String>,
    file: Option<String>,
    bytes_downloaded: Option<u64>,
    downloaded_bytes: Option<u64>,
    bytes_total: Option<u64>,
    total_bytes: Option<u64>,
    percent: Option<f32>,
    done: Option<bool>,
    error: Option<serde_json::Value>,
    message: Option<String>,
    code: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DownloadItemDto {
    id: Option<String>,
    model_name: Option<String>,
    model_id: Option<String>,
    status: Option<String>,
    file: Option<String>,
    bytes_downloaded: Option<u64>,
    downloaded_bytes: Option<u64>,
    bytes_total: Option<u64>,
    total_bytes: Option<u64>,
    percent: Option<f32>,
    paused: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelOptionsResponseDto {
    recipe: Option<String>,
    resolved_ctx_size: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    effective: ModelOptionValuesDto,
    #[serde(default)]
    saved: serde_json::Value,
    #[serde(default)]
    defaults: serde_json::Value,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelOptionValuesDto {
    ctx_size: Option<i32>,
    llamacpp_backend: Option<String>,
    llamacpp_device: Option<String>,
    llamacpp_args: Option<String>,
    merge_args: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RecipeDto {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    backends: BTreeMap<String, BackendDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BackendDto {
    state: Option<String>,
    tier: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    devices: Vec<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SystemStatsDto {
    cpu_percent: Option<f32>,
    gpu_percent: Option<f32>,
    vram_used_bytes: Option<u64>,
    vram_total_bytes: Option<u64>,
    vram_gb: Option<f64>,
    vram_used_gb: Option<f64>,
    vram_total_gb: Option<f64>,
    ram_used_bytes: Option<u64>,
    memory_gb: Option<f64>,
    ram_used_gb: Option<f64>,
    primary_gpu_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    gpus: Vec<GpuStatsDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct GpuStatsDto {
    id: Option<String>,
    name: Option<String>,
    gpu_percent: Option<f32>,
    utilization_percent: Option<f32>,
    vram_used_bytes: Option<u64>,
    vram_total_bytes: Option<u64>,
    vram_gb: Option<f64>,
    vram_used_gb: Option<f64>,
    vram_total_gb: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StatsDto {
    prompt_tokens: Option<u32>,
    input_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    output_tokens: Option<u32>,
    tokens_per_second: Option<f64>,
    time_to_first_token_ms: Option<f64>,
    prompt_eval_duration_ms: Option<f64>,
    time_to_first_token: Option<f64>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else if trimmed.len() == s.len() {
            Some(s)
        } else {
            Some(trimmed.to_owned())
        }
    })
}

fn map_health_status(dto: HealthResponseDto) -> ProviderStatus {
    let healthy = dto
        .status
        .as_deref()
        .is_none_or(|status| status.trim().eq_ignore_ascii_case("ok"));

    let mut loaded_models: Vec<LoadedModelInfo> = dto
        .all_models_loaded
        .into_iter()
        .filter_map(|entry| {
            let model_name =
                non_empty_trimmed(entry.model_name).or_else(|| non_empty_trimmed(entry.id))?;
            let backend = non_empty_trimmed(entry.backend)
                .or_else(|| non_empty_trimmed(entry.llamacpp_backend))
                .or_else(|| {
                    entry.recipe_options.and_then(|opts| {
                        non_empty_trimmed(opts.llamacpp_backend)
                            .or_else(|| non_empty_trimmed(opts.backend))
                            .or_else(|| non_empty_trimmed(opts.whispercpp_backend))
                    })
                })
                .map(BackendId::new);

            Some(LoadedModelInfo {
                model_id: ModelId::new(model_name),
                recipe: non_empty_trimmed(entry.recipe).map(RecipeId::new),
                backend,
                device: non_empty_trimmed(entry.device),
                model_type: non_empty_trimmed(entry.model_type),
            })
        })
        .collect();

    if loaded_models.is_empty()
        && let Some(fallback_name) = non_empty_trimmed(dto.model_loaded)
    {
        loaded_models.push(LoadedModelInfo {
            model_id: ModelId::new(fallback_name),
            recipe: None,
            backend: None,
            device: None,
            model_type: None,
        });
    }

    let max_loaded_models = dto.max_loaded_models.or_else(|| {
        dto.max_models
            .get("llm")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    });

    ProviderStatus {
        healthy,
        version: non_empty_trimmed(dto.version),
        loaded_models,
        max_loaded_models,
    }
}

fn map_model_entry(
    entry: ModelEntryDto,
    provider_id: &ProviderId,
    default_downloaded: bool,
    loaded_by_id: Option<&HashMap<ModelId, LoadedModelInfo>>,
) -> Option<ModelInfo> {
    let id_str = non_empty_trimmed(Some(entry.id))?;
    let id = ModelId::new(id_str.clone());
    let display_name = non_empty_trimmed(entry.display_name)
        .or_else(|| non_empty_trimmed(entry.name))
        .unwrap_or(id_str);

    let loaded_info = loaded_by_id.and_then(|map| map.get(&id));
    let loaded = match loaded_by_id {
        Some(_) => loaded_info.is_some(),
        None => entry.loaded.unwrap_or(false),
    };

    let backend = non_empty_trimmed(entry.backend)
        .map(BackendId::new)
        .or_else(|| loaded_info.and_then(|info| info.backend.clone()));

    let size_bytes = resolve_size_bytes(entry.size_bytes, entry.size.as_ref());
    let recipe = non_empty_trimmed(entry.recipe).map(RecipeId::new);
    let capabilities = infer_model_capabilities(
        id.as_str(),
        recipe.as_ref().map(RecipeId::as_str),
        &entry.labels,
        entry.context_length,
        entry.max_context_window,
    );

    Some(ModelInfo {
        id,
        provider_id: provider_id.clone(),
        display_name,
        recipe,
        backend,
        size_bytes,
        downloaded: entry.downloaded.unwrap_or(default_downloaded),
        loaded,
        labels: entry.labels,
        capabilities,
    })
}

fn infer_model_capabilities(
    model_id: &str,
    recipe: Option<&str>,
    labels: &[String],
    context_length: Option<i64>,
    max_context_window: Option<i64>,
) -> ModelCapabilities {
    let mut caps = ModelCapabilities::default();
    if recipe.is_some_and(|r| r.eq_ignore_ascii_case("llamacpp")) {
        caps.supports_structured_output = CapabilitySupport::Supported;
    }
    for label in labels {
        match label.trim().to_ascii_lowercase().as_str() {
            "reasoning" => caps.supports_reasoning = CapabilitySupport::Supported,
            "vision" => caps.supports_vision = CapabilitySupport::Supported,
            "tools" | "tool-calling" | "tool_calling" | "tool-use" | "tool_use"
            | "function-calling" | "function_calling" | "coding" => {
                caps.supports_tools = CapabilitySupport::Supported;
            }
            "structured" | "json" | "json_schema" => {
                caps.supports_structured_output = CapabilitySupport::Supported;
            }
            _ => {}
        }
    }

    // Modern local GGUF/llama.cpp chat families (Gemma 4, Qwen 2.5/3, Llama 3.1+, Mistral,
    // DeepSeek, Phi-4, etc.) support OpenAI-style function calling even when a server omits
    // explicit `"tools"` tags; users can still override to `Unsupported` per model.
    if caps.supports_tools == CapabilitySupport::Unknown && is_known_tool_capable_model(model_id) {
        caps.supports_tools = CapabilitySupport::Supported;
    }

    caps.context_length = context_length
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .or_else(|| {
            max_context_window
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0)
        });

    caps
}

fn is_known_tool_capable_model(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();
    const FAMILIES: &[&str] = &[
        "gemma-4",
        "gemma4",
        "qwen3",
        "qwen2.5",
        "qwen-2.5",
        "llama-3.1",
        "llama-3.2",
        "llama-3.3",
        "llama-4",
        "mistral",
        "devstral",
        "ministral",
        "deepseek",
        "phi-4",
        "gpt-oss",
        "glm-4",
        "command-r",
    ];
    FAMILIES.iter().any(|prefix| lower.contains(prefix))
}

fn resolve_size_bytes(size_bytes: Option<u64>, size: Option<&serde_json::Value>) -> Option<u64> {
    if let Some(bytes) = size_bytes {
        return Some(bytes);
    }
    let val = size?;
    if let Some(int_val) = val.as_u64() {
        if int_val == 0 {
            return Some(0);
        }
        if let Ok(small_gb) = u32::try_from(int_val)
            && int_val < MAX_SMALL_GB_INTEGER
        {
            return gib_to_bytes(f64::from(small_gb));
        }
        return Some(int_val);
    }
    val.as_f64().and_then(gib_to_bytes)
}

fn gib_to_bytes(gib: f64) -> Option<u64> {
    scale_to_bytes(gib, BYTES_PER_GIB)
}

fn parse_memory_string_to_bytes(raw: &str) -> Option<u64> {
    let mut parts = raw.split_whitespace();
    let number: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("GB").to_ascii_uppercase();
    let multiplier = match unit.as_str() {
        "B" | "BYTES" => 1.0,
        "KB" | "KIB" => BYTES_PER_KIB,
        "MB" | "MIB" => BYTES_PER_MIB,
        "GB" | "GIB" => BYTES_PER_GIB,
        "TB" | "TIB" => BYTES_PER_TIB,
        _ => return None,
    };
    scale_to_bytes(number, multiplier)
}

fn scale_to_bytes(value: f64, multiplier: f64) -> Option<u64> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let bytes = (value * multiplier).round();
    if !bytes.is_finite() || bytes < 0.0 || bytes >= (u64::MAX as f64) {
        return None;
    }
    // `bytes` is finite and strictly below 2^64, so `as u64` cannot overflow or lose sign.
    Some(bytes as u64)
}

fn check_status_message(
    resp: StatusMessageDto,
    default_msg: &str,
    model_id: Option<&ModelId>,
) -> Result<(), ProviderError> {
    if resp
        .status
        .as_deref()
        .is_some_and(|status| status.trim().eq_ignore_ascii_case("error"))
    {
        let msg = non_empty_trimmed(resp.message).unwrap_or_else(|| default_msg.to_owned());
        if let Some(id) = model_id
            && msg.to_ascii_lowercase().contains("not found")
        {
            return Err(ProviderError::ModelNotFound {
                model: id.as_str().to_owned(),
            });
        }
        return Err(classify_error_message(None, &msg));
    }
    Ok(())
}

fn map_system_info(dto: SystemInfoDto, raw: serde_json::Value) -> SystemInfo {
    let os = non_empty_trimmed(dto.os).or_else(|| non_empty_trimmed(dto.os_version));
    let cpu = non_empty_trimmed(dto.cpu)
        .or_else(|| non_empty_trimmed(dto.processor))
        .or_else(|| non_empty_trimmed(dto.processor_title));

    let total_ram_bytes = dto
        .total_ram_bytes
        .or_else(|| dto.system_ram_gb.and_then(gib_to_bytes))
        .or_else(|| {
            dto.physical_memory
                .as_deref()
                .and_then(parse_memory_string_to_bytes)
        });

    let recipes = dto
        .recipes
        .into_iter()
        .map(|(recipe_name, recipe_dto)| {
            let backends = recipe_dto
                .backends
                .into_iter()
                .map(|(backend_name, backend_dto)| BackendDescriptor {
                    backend: BackendId::new(backend_name),
                    state: non_empty_trimmed(backend_dto.state)
                        .unwrap_or_else(|| "unknown".to_owned()),
                    tier: non_empty_trimmed(backend_dto.tier),
                    devices: backend_dto.devices,
                    extra: serde_json::Value::Object(backend_dto.extra.into_iter().collect()),
                })
                .collect();

            RecipeBackends {
                recipe: RecipeId::new(recipe_name),
                backends,
            }
        })
        .collect();

    let mut gpus = Vec::new();
    for (vendor, list) in [
        ("amd_gpu", dto.devices.amd_gpu),
        ("nvidia_gpu", dto.devices.nvidia_gpu),
        ("intel_gpu", dto.devices.intel_gpu),
    ] {
        for gpu in list {
            if gpu.available == Some(false)
                || gpu.error.as_deref().is_some_and(|e| !e.trim().is_empty())
            {
                continue;
            }
            let Some(name) = non_empty_trimmed(gpu.name) else {
                continue;
            };
            gpus.push(GpuDeviceInfo {
                name,
                vendor: vendor.to_owned(),
                family: non_empty_trimmed(gpu.family),
                vram_bytes: gpu.vram_gb.and_then(gib_to_bytes),
                virtual_mem_bytes: gpu.virtual_mem_gb.and_then(gib_to_bytes),
                integrated: gpu.integrated,
                available: gpu.available.unwrap_or(true),
            });
        }
    }

    let model_storage = dto.model_storage.and_then(|s| {
        let path = non_empty_trimmed(s.path)?;
        Some(StorageInfo {
            path,
            free_bytes: s.free_bytes.unwrap_or(0),
            used_bytes: s.used_bytes.unwrap_or(0),
            total_bytes: s.total_bytes.unwrap_or(0),
        })
    });

    SystemInfo {
        os,
        cpu,
        total_ram_bytes,
        gpus,
        model_storage,
        recipes,
        raw,
    }
}

fn map_pull_sse_frame(
    event_name: Option<&str>,
    raw_data: &str,
) -> Result<PullProgressEvent, ProviderError> {
    let is_error_event = event_name.is_some_and(|name| name.eq_ignore_ascii_case("error"));
    let dto: PullSseFrameDto =
        serde_json::from_str(raw_data).map_err(|err| ProviderError::ProtocolError {
            status: None,
            message: format!("invalid /pull SSE frame JSON: {err}"),
        })?;

    let is_error_status = dto
        .status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed"));
    let error_text = dto.error.as_ref().and_then(|val| match val {
        serde_json::Value::String(s) => non_empty_trimmed(Some(s.clone())),
        serde_json::Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("error"))
            .and_then(|v| v.as_str())
            .and_then(|s| non_empty_trimmed(Some(s.to_owned()))),
        _ => None,
    });
    let nested_code = dto
        .error
        .as_ref()
        .and_then(|val| val.get("code"))
        .and_then(|v| v.as_str());

    if is_error_event || is_error_status || dto.error.is_some() {
        let detail = error_text
            .or_else(|| non_empty_trimmed(dto.message))
            .unwrap_or_else(|| "model pull failed".to_owned());
        let effective_code = dto.code.as_deref().or(nested_code);
        let is_not_found =
            effective_code.is_some_and(|c| c == "unknown_model" || c == "model_not_found");
        if is_not_found {
            return Err(ProviderError::ModelNotFound { model: detail });
        }
        return Err(classify_error_message(None, &detail));
    }

    let status_from_event = event_name.map(str::to_owned);
    let status = non_empty_trimmed(dto.status)
        .or(status_from_event)
        .unwrap_or_else(|| "downloading".to_owned());
    let done = dto.done.unwrap_or(false)
        || event_name.is_some_and(|n| n.eq_ignore_ascii_case("complete"))
        || status.eq_ignore_ascii_case("complete")
        || status.eq_ignore_ascii_case("completed")
        || status.eq_ignore_ascii_case("success");
    let downloaded_bytes = dto.bytes_downloaded.or(dto.downloaded_bytes);
    let total_bytes = dto.bytes_total.or(dto.total_bytes);
    let percent = dto
        .percent
        .filter(|p| p.is_finite())
        .or_else(|| match (downloaded_bytes, total_bytes) {
            (Some(d), Some(t)) if t > 0 => Some(((d as f64 / t as f64) * 100.0) as f32),
            _ => None,
        })
        .or_else(|| done.then_some(100.0));

    Ok(PullProgressEvent {
        status,
        download_id: non_empty_trimmed(dto.id).or_else(|| non_empty_trimmed(dto.download_id)),
        file: non_empty_trimmed(dto.file),
        downloaded_bytes,
        total_bytes,
        percent,
        done,
    })
}

fn map_download_item(dto: DownloadItemDto) -> DownloadInfo {
    let status = non_empty_trimmed(dto.status).unwrap_or_else(|| "unknown".to_owned());
    let paused = dto
        .paused
        .unwrap_or_else(|| status.eq_ignore_ascii_case("paused"));
    DownloadInfo {
        id: non_empty_trimmed(dto.id).unwrap_or_default(),
        model_id: non_empty_trimmed(dto.model_name)
            .or_else(|| non_empty_trimmed(dto.model_id))
            .map(ModelId::new),
        status,
        file: non_empty_trimmed(dto.file),
        downloaded_bytes: dto.bytes_downloaded.or(dto.downloaded_bytes),
        total_bytes: dto.bytes_total.or(dto.total_bytes),
        percent: dto.percent.filter(|p| p.is_finite()),
        paused,
    }
}

fn map_model_server_options(
    model_id: &ModelId,
    dto: ModelOptionsResponseDto,
) -> ModelServerOptions {
    ModelServerOptions {
        model_id: model_id.clone(),
        recipe: non_empty_trimmed(dto.recipe).map(RecipeId::new),
        ctx_size: dto.effective.ctx_size,
        resolved_ctx_size: dto.resolved_ctx_size,
        backend: non_empty_trimmed(dto.effective.llamacpp_backend).map(BackendId::new),
        device: dto.effective.llamacpp_device,
        extra_args: dto.effective.llamacpp_args,
        merge_args: dto.effective.merge_args,
        saved: dto.saved,
        defaults: dto.defaults,
    }
}

fn map_system_stats(dto: SystemStatsDto, raw: serde_json::Value) -> SystemStats {
    let primary_gpu = select_primary_gpu(&dto);

    let gpu_percent = dto
        .gpu_percent
        .or_else(|| primary_gpu.and_then(|gpu| gpu.gpu_percent.or(gpu.utilization_percent)));

    let vram_used_bytes = dto
        .vram_used_bytes
        .or_else(|| dto.vram_gb.and_then(gib_to_bytes))
        .or_else(|| dto.vram_used_gb.and_then(gib_to_bytes))
        .or_else(|| {
            primary_gpu.and_then(|gpu| {
                gpu.vram_used_bytes
                    .or_else(|| gpu.vram_gb.and_then(gib_to_bytes))
                    .or_else(|| gpu.vram_used_gb.and_then(gib_to_bytes))
            })
        });

    let vram_total_bytes = dto
        .vram_total_bytes
        .or_else(|| dto.vram_total_gb.and_then(gib_to_bytes))
        .or_else(|| {
            primary_gpu.and_then(|gpu| {
                gpu.vram_total_bytes
                    .or_else(|| gpu.vram_total_gb.and_then(gib_to_bytes))
            })
        });

    let ram_used_bytes = dto
        .ram_used_bytes
        .or_else(|| dto.memory_gb.and_then(gib_to_bytes))
        .or_else(|| dto.ram_used_gb.and_then(gib_to_bytes));

    SystemStats {
        cpu_percent: dto.cpu_percent,
        gpu_percent,
        vram_used_bytes,
        vram_total_bytes,
        ram_used_bytes,
        raw,
    }
}

fn select_primary_gpu(dto: &SystemStatsDto) -> Option<&GpuStatsDto> {
    if let Some(primary_id) = dto.primary_gpu_id.as_deref()
        && let Some(matched) = dto.gpus.iter().find(|gpu| {
            gpu.id.as_deref() == Some(primary_id) || gpu.name.as_deref() == Some(primary_id)
        })
    {
        return Some(matched);
    }
    dto.gpus.first()
}

fn map_inference_stats(dto: StatsDto) -> Option<InferenceStats> {
    let prompt_tokens = dto.prompt_tokens.or(dto.input_tokens);
    let completion_tokens = dto.completion_tokens.or(dto.output_tokens);
    let tokens_per_second = dto
        .tokens_per_second
        .filter(|tps| tps.is_finite() && *tps >= 0.0);
    let time_to_first_token_ms = dto
        .time_to_first_token_ms
        .or(dto.prompt_eval_duration_ms)
        .or_else(|| dto.time_to_first_token.map(|secs| secs * 1000.0))
        .filter(|ms| ms.is_finite() && *ms >= 0.0);

    if prompt_tokens.is_none()
        && completion_tokens.is_none()
        && tokens_per_second.is_none()
        && time_to_first_token_ms.is_none()
    {
        return None;
    }

    Some(InferenceStats {
        prompt_tokens,
        completion_tokens,
        tokens_per_second,
        time_to_first_token_ms,
    })
}
