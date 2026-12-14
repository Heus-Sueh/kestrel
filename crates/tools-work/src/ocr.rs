//! Pluggable OCR provider architecture (`M11 §4`).
//!
//! Supports capability-detected external OCR binaries (e.g. `tesseract`) and vision-capable
//! `AiProvider` adapters without ever assuming the active chat model supports vision.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kestrel_core::domain::{
    CapabilitySupport, ChatMessage, ChatRequest, ChatStreamEvent, ImagePart, MessageRole,
    ModelCapabilities, ModelId, SamplingParams,
};
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::AiProvider;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::error::WorkToolError;

/// Maximum image payload accepted by OCR providers (16 MiB).
pub const MAX_OCR_INPUT_BYTES: usize = 16 * 1024 * 1024;
/// Default per-page OCR timeout.
pub const DEFAULT_OCR_TIMEOUT: Duration = Duration::from_secs(30);

/// Input payload passed to an [`OcrProvider`].
#[derive(Debug, Clone)]
pub struct OcrInput {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub page_number: Option<u32>,
}

/// Runtime options controlling OCR bounds and language hints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrOptions {
    pub language: Option<String>,
    pub timeout_secs: u64,
    pub max_bytes: usize,
    pub include_visual_description: bool,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            language: None,
            timeout_secs: DEFAULT_OCR_TIMEOUT.as_secs(),
            max_bytes: MAX_OCR_INPUT_BYTES,
            include_visual_description: false,
        }
    }
}

/// Optional bounding region reported by OCR engines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrRegion {
    pub page: Option<u32>,
    pub text: String,
    pub confidence: Option<f32>,
}

/// Structured OCR extraction output keeping raw OCR text distinct from visual descriptions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrResult {
    pub backend_id: String,
    pub extracted_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub regions: Vec<OcrRegion>,
    pub source_filename: String,
    pub page_number: Option<u32>,
}

/// Capability descriptor exposed to settings / diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrBackendStatus {
    pub id: String,
    pub display_name: String,
    pub available: bool,
    pub detail: String,
}

/// Pluggable OCR backend trait (`M11 §4`).
pub trait OcrProvider: Send + Sync {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn is_available(&self) -> bool;
    fn availability_detail(&self) -> String;

    fn extract_text(
        &self,
        input: OcrInput,
        options: OcrOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<OcrResult, WorkToolError>>;
}

/// Capability-detected external `tesseract` CLI OCR adapter.
#[derive(Debug, Clone)]
pub struct TesseractOcrProvider {
    binary_path: Option<PathBuf>,
}

impl Default for TesseractOcrProvider {
    fn default() -> Self {
        Self::detect()
    }
}

impl TesseractOcrProvider {
    /// Probes `PATH` for an executable `tesseract` binary without running arbitrary commands.
    #[must_use]
    pub fn detect() -> Self {
        let bin = find_executable_in_path("tesseract");
        Self { binary_path: bin }
    }

    #[must_use]
    pub fn with_binary(path: Option<PathBuf>) -> Self {
        Self { binary_path: path }
    }
}

impl OcrProvider for TesseractOcrProvider {
    fn id(&self) -> &str {
        "tesseract"
    }

    fn display_name(&self) -> &str {
        "Tesseract OCR (local binary)"
    }

    fn is_available(&self) -> bool {
        self.binary_path.is_some()
    }

    fn availability_detail(&self) -> String {
        match &self.binary_path {
            Some(p) => format!("Available at {}", p.display()),
            None => "tesseract binary not found in PATH".to_owned(),
        }
    }

    fn extract_text(
        &self,
        input: OcrInput,
        options: OcrOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<OcrResult, WorkToolError>> {
        let binary = self.binary_path.clone();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(WorkToolError::Cancelled);
            }
            if input.bytes.len() > options.max_bytes {
                return Err(WorkToolError::Ocr(format!(
                    "OCR input '{}' ({} bytes) exceeds limit ({} bytes)",
                    input.filename,
                    input.bytes.len(),
                    options.max_bytes
                )));
            }
            let Some(bin) = binary else {
                return Err(WorkToolError::Ocr(
                    "tesseract binary is not installed or not in PATH".to_owned(),
                ));
            };

            let mut cmd = Command::new(&bin);
            cmd.arg("stdin").arg("stdout");
            if let Some(ref lang) = options.language
                && !lang.trim().is_empty()
                && lang
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '_')
            {
                cmd.arg("-l").arg(lang);
            }
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);

            let mut child = cmd
                .spawn()
                .map_err(|e| WorkToolError::Ocr(format!("failed to start tesseract: {e}")))?;

            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(&input.bytes)
                    .await
                    .map_err(|e| WorkToolError::Ocr(format!("failed writing to tesseract: {e}")))?;
            }

            let timeout = Duration::from_secs(options.timeout_secs.max(1));
            let output = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(WorkToolError::Cancelled);
                }
                res = tokio::time::timeout(timeout, child.wait_with_output()) => {
                    match res {
                        Ok(Ok(out)) => out,
                        Ok(Err(e)) => return Err(WorkToolError::Ocr(format!("tesseract failed: {e}"))),
                        Err(_) => return Err(WorkToolError::Ocr("tesseract OCR timed out".to_owned())),
                    }
                }
            };

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                return Err(WorkToolError::Ocr(if stderr.is_empty() {
                    format!("tesseract exited with status {}", output.status)
                } else {
                    format!("tesseract error: {stderr}")
                }));
            }

            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let region = OcrRegion {
                page: input.page_number,
                text: text.clone(),
                confidence: None,
            };
            Ok(OcrResult {
                backend_id: "tesseract".to_owned(),
                extracted_text: text,
                visual_description: None,
                confidence: None,
                regions: vec![region],
                source_filename: input.filename,
                page_number: input.page_number,
            })
        })
    }
}

/// Vision-model OCR adapter wrapping an [`AiProvider`] **strictly** gated on
/// `ModelCapabilities::supports_vision == CapabilitySupport::Supported`.
pub struct VisionModelOcrProvider {
    provider: Arc<dyn AiProvider>,
    model_id: ModelId,
    capabilities: ModelCapabilities,
}

impl VisionModelOcrProvider {
    #[must_use]
    pub fn new(
        provider: Arc<dyn AiProvider>,
        model_id: ModelId,
        capabilities: ModelCapabilities,
    ) -> Self {
        Self {
            provider,
            model_id,
            capabilities,
        }
    }
}

impl OcrProvider for VisionModelOcrProvider {
    fn id(&self) -> &str {
        "vision_model"
    }

    fn display_name(&self) -> &str {
        "Vision Model OCR (Lemonade / Provider)"
    }

    fn is_available(&self) -> bool {
        self.capabilities.supports_vision == CapabilitySupport::Supported
    }

    fn availability_detail(&self) -> String {
        if self.is_available() {
            format!("Vision model '{}' available", self.model_id)
        } else {
            format!(
                "Model '{}' does not advertise vision capability ({:?})",
                self.model_id, self.capabilities.supports_vision
            )
        }
    }

    fn extract_text(
        &self,
        input: OcrInput,
        options: OcrOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<OcrResult, WorkToolError>> {
        let provider = Arc::clone(&self.provider);
        let model_id = self.model_id.clone();
        let vision_ok = self.is_available();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(WorkToolError::Cancelled);
            }
            if !vision_ok {
                return Err(WorkToolError::Ocr(format!(
                    "model '{model_id}' does not support vision; cannot run vision OCR"
                )));
            }
            if input.bytes.len() > options.max_bytes {
                return Err(WorkToolError::Ocr(format!(
                    "image '{}' exceeds OCR byte limit ({})",
                    input.filename, options.max_bytes
                )));
            }
            let prompt = if options.include_visual_description {
                "Transcribe all visible text verbatim under `TEXT:` and provide a brief factual visual summary under `DESCRIPTION:`."
            } else {
                "Transcribe all visible text in this image verbatim without adding commentary."
            };
            let req = ChatRequest {
                model: model_id.clone(),
                messages: vec![ChatMessage {
                    role: MessageRole::User,
                    content: prompt.to_owned(),
                    images: vec![ImagePart {
                        mime_type: input.mime_type.clone(),
                        bytes: input.bytes.clone(),
                    }],
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                }],
                params: SamplingParams {
                    temperature: Some(0.0),
                    max_tokens: Some(2048),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
            };
            let timeout = Duration::from_secs(options.timeout_secs.max(1));
            let mut stream =
                tokio::time::timeout(timeout, provider.chat_stream(req, cancel.clone()))
                    .await
                    .map_err(|_| WorkToolError::Ocr("vision OCR stream timed out".to_owned()))?
                    .map_err(|e| WorkToolError::Ocr(format!("vision OCR request failed: {e}")))?;

            let mut out = String::new();
            use futures_util::StreamExt as _;
            while let Some(item) = stream.next().await {
                if cancel.is_cancelled() {
                    return Err(WorkToolError::Cancelled);
                }
                match item {
                    Ok(ChatStreamEvent::ContentDelta(d)) => out.push_str(&d),
                    Ok(_) => {}
                    Err(e) => {
                        return Err(WorkToolError::Ocr(format!("vision OCR stream error: {e}")));
                    }
                }
            }

            let (extracted_text, visual_description) = if options.include_visual_description {
                split_text_and_description(&out)
            } else {
                (out.trim().to_owned(), None)
            };

            Ok(OcrResult {
                backend_id: format!("vision_model:{model_id}"),
                extracted_text: extracted_text.clone(),
                visual_description,
                confidence: None,
                regions: vec![OcrRegion {
                    page: input.page_number,
                    text: extracted_text,
                    confidence: None,
                }],
                source_filename: input.filename,
                page_number: input.page_number,
            })
        })
    }
}

fn split_text_and_description(raw: &str) -> (String, Option<String>) {
    if let Some((before, after)) = raw.split_once("DESCRIPTION:") {
        let text = before
            .trim()
            .strip_prefix("TEXT:")
            .unwrap_or(before.trim())
            .trim()
            .to_owned();
        let desc = after.trim().to_owned();
        (text, if desc.is_empty() { None } else { Some(desc) })
    } else {
        (raw.trim().to_owned(), None)
    }
}

/// Registry that selects an available OCR backend automatically or by explicit ID.
#[derive(Default)]
pub struct OcrRegistry {
    providers: Vec<Arc<dyn OcrProvider>>,
}

impl OcrRegistry {
    #[must_use]
    pub fn with_defaults() -> Self {
        let mut reg = Self::default();
        reg.register(Arc::new(TesseractOcrProvider::detect()));
        reg
    }

    pub fn register(&mut self, provider: Arc<dyn OcrProvider>) {
        self.providers.push(provider);
    }

    #[must_use]
    pub fn list_statuses(&self) -> Vec<OcrBackendStatus> {
        self.providers
            .iter()
            .map(|p| OcrBackendStatus {
                id: p.id().to_owned(),
                display_name: p.display_name().to_owned(),
                available: p.is_available(),
                detail: p.availability_detail(),
            })
            .collect()
    }

    /// Selects an explicit backend by ID (when set) or the first available backend automatically.
    pub fn select(
        &self,
        preferred_id: Option<&str>,
    ) -> Result<Arc<dyn OcrProvider>, WorkToolError> {
        if let Some(pref) = preferred_id {
            let found = self
                .providers
                .iter()
                .find(|p| p.id() == pref)
                .ok_or_else(|| {
                    WorkToolError::Ocr(format!("OCR backend '{pref}' is not registered"))
                })?;
            if !found.is_available() {
                return Err(WorkToolError::Ocr(format!(
                    "OCR backend '{pref}' is unavailable: {}",
                    found.availability_detail()
                )));
            }
            return Ok(Arc::clone(found));
        }
        self.providers
            .iter()
            .find(|p| p.is_available())
            .cloned()
            .ok_or_else(|| {
                WorkToolError::Ocr(
                    "No OCR backend is currently available (install 'tesseract' or load a vision-capable model)."
                        .to_owned(),
                )
            })
    }
}

fn find_executable_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
