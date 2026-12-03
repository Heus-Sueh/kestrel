//! Lemonade Server provider adapter implementing `AiProvider`, `ModelLifecycle`,
//! and `HardwareTelemetry`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::Duration;

use kestrel_core::domain::{
    BackendDescriptor, BackendId, CapabilitySupport, ChatRequest, InferenceStats, LoadOptions,
    LoadedModelInfo, MessageRole, ModelCapabilities, ModelId, ModelInfo, ModelListFilter,
    ProviderCapabilities, ProviderConfig, ProviderId, ProviderKind, ProviderStatus, RecipeBackends,
    RecipeId, SystemInfo, SystemStats,
};
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{
    AiProvider, ChatEventStream, HardwareTelemetry, ModelLifecycle,
};
use serde::{Deserialize, Deserializer, Serialize};
use tokio_util::sync::CancellationToken;

use crate::http::{HttpTimeouts, ProviderHttpClient, classify_error_message};
use crate::security::validate_endpoint;

const DEFAULT_LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_TELEMETRY_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const LOAD_MODEL_TIMEOUT: Duration = Duration::from_secs(300);
const UNLOAD_MODEL_TIMEOUT: Duration = Duration::from_secs(30);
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

        let http = ProviderHttpClient::new(
            endpoint,
            api_key,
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
            supports_catalog: false,
            supports_per_model_options: false,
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

    fn chat_stream(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ChatEventStream, ProviderError>> {
        Box::pin(async move {
            let url = self.http.build_url("chat/completions");
            let body = build_chat_request_dto(&request);
            self.http
                .post_sse_stream(url, &body, self.stream_idle_timeout(), cancel)
                .await
        })
    }

    fn as_model_lifecycle(&self) -> Option<&dyn ModelLifecycle> {
        Some(self)
    }

    fn as_hardware_telemetry(&self) -> Option<&dyn HardwareTelemetry> {
        Some(self)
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
    #[serde(default, deserialize_with = "deserialize_null_default")]
    recipes: BTreeMap<String, RecipeDto>,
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

#[derive(Debug, Serialize)]
struct ChatCompletionRequestDto<'a> {
    model: &'a str,
    messages: Vec<ChatMessageDto<'a>>,
    stream: bool,
    stream_options: StreamOptionsDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stop: Vec<&'a str>,
}

#[derive(Debug, Serialize)]
struct ChatMessageDto<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Debug, Serialize)]
struct StreamOptionsDto {
    include_usage: bool,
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
    let capabilities = infer_model_capabilities(
        &entry.labels,
        entry.context_length,
        entry.max_context_window,
    );

    Some(ModelInfo {
        id,
        provider_id: provider_id.clone(),
        display_name,
        recipe: non_empty_trimmed(entry.recipe).map(RecipeId::new),
        backend,
        size_bytes,
        downloaded: entry.downloaded.unwrap_or(default_downloaded),
        loaded,
        labels: entry.labels,
        capabilities,
    })
}

fn infer_model_capabilities(
    labels: &[String],
    context_length: Option<i64>,
    max_context_window: Option<i64>,
) -> ModelCapabilities {
    let mut caps = ModelCapabilities::default();
    for label in labels {
        match label.trim().to_ascii_lowercase().as_str() {
            "reasoning" => caps.supports_reasoning = CapabilitySupport::Supported,
            "vision" => caps.supports_vision = CapabilitySupport::Supported,
            "tools" | "tool-calling" => caps.supports_tools = CapabilitySupport::Supported,
            _ => {}
        }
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

    SystemInfo {
        os,
        cpu,
        total_ram_bytes,
        gpus: Vec::new(),
        model_storage: None,
        recipes,
        raw,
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

fn build_chat_request_dto(request: &ChatRequest) -> ChatCompletionRequestDto<'_> {
    let mut messages: Vec<ChatMessageDto<'_>> = request
        .messages
        .iter()
        .map(|msg| ChatMessageDto {
            role: msg.role.as_str(),
            content: msg.content.as_str(),
        })
        .collect();

    if let Some(prefill) = request
        .assistant_prefill
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        messages.push(ChatMessageDto {
            role: MessageRole::Assistant.as_str(),
            content: prefill,
        });
    }

    ChatCompletionRequestDto {
        model: request.model.as_str(),
        messages,
        stream: true,
        stream_options: StreamOptionsDto {
            include_usage: true,
        },
        temperature: request.params.temperature,
        top_p: request.params.top_p,
        max_tokens: request.params.max_tokens,
        top_k: request.params.top_k,
        min_p: request.params.min_p,
        repeat_penalty: request.params.repeat_penalty,
        frequency_penalty: request.params.frequency_penalty,
        presence_penalty: request.params.presence_penalty,
        stop: request.params.stop.iter().map(String::as_str).collect(),
    }
}
