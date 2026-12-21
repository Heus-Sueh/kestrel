//! M12 — Intelligent Model Routing & Analytical Hardware Advisor.
//!
//! Pure-Rust, deterministic, zero-VRAM routing and hardware sizing built over
//! existing [`ModelInfo`], [`ModelCapabilities`], [`SystemInfo`], [`SystemStats`],
//! and [`assess_memory_pressure`] contracts.

use serde::{Deserialize, Serialize};

use crate::domain::{
    CapabilitySupport, HostHardwareProfile, ModelCapabilities, ModelId, ModelInfo, ProviderId,
    SystemInfo, SystemStats,
};
use crate::small_model::{MemoryPressureLevel, assess_memory_pressure};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const DISPLAY_VRAM_HEADROOM_BYTES: u64 = 512 * MIB;
const OS_RAM_HEADROOM_BYTES: u64 = 2 * GIB;
const RUNTIME_COMPUTE_OVERHEAD_BYTES: u64 = 512 * MIB;

/// Specialized task role used for capability-gated model routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    Chat,
    Coder,
    Vision,
    Tools,
    StructuredOutput,
    Embedding,
    Reranker,
}

/// Deployment locality used for privacy/latency/offline routing policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingLocality {
    Local,
    LanRemote,
    Cloud,
}

/// High-level routing preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    /// Never route outside local runtimes.
    LocalOnly,
    /// Prefer local models; fall back to LAN/cloud only if no local model qualifies.
    #[default]
    LocalFirst,
    /// Start on the fastest qualifying small model and escalate via `fallback_chain`.
    FastestCascade,
    /// Prefer highest quality score (with remote models eligible when online).
    BestQuality,
}

/// Optional reasoning-effort hint emitted strictly for reasoning-capable models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
}

/// Deterministic prompt/task complexity bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplexityTier {
    Simple,
    Moderate,
    Complex,
}

/// Deterministic complexity estimate with explainable signals (zero LLM calls).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplexityEstimate {
    pub tier: ComplexityTier,
    /// Normalized score in `[0.0, 1.0]`.
    pub score: f32,
    pub signals: Vec<String>,
}

/// One eligible model snapshot fed into [`route_model`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingCandidate {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub display_name: String,
    pub locality: RoutingLocality,
    pub available: bool,
    pub size_bytes: Option<u64>,
    pub labels: Vec<String>,
    pub capabilities: ModelCapabilities,
    /// Optional observed eval pass rate in `[0.0, 1.0]`.
    pub historical_pass_rate: Option<f32>,
    /// Optional observed generation speed in tokens/sec.
    pub tokens_per_second: Option<f32>,
}

impl RoutingCandidate {
    #[must_use]
    pub fn from_model_info(info: &ModelInfo, locality: RoutingLocality, available: bool) -> Self {
        Self {
            provider_id: info.provider_id.clone(),
            model_id: info.id.clone(),
            display_name: info.display_name.clone(),
            locality,
            available,
            size_bytes: info.size_bytes,
            labels: info.labels.clone(),
            capabilities: info.capabilities,
            historical_pass_rate: None,
            tokens_per_second: None,
        }
    }
}

/// Routing request describing the task and required capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingRequest {
    pub role: ModelRole,
    pub prompt: String,
    pub requires_tools: bool,
    pub requires_vision: bool,
    pub requires_structured_output: bool,
    pub estimated_context_tokens: u32,
}

/// Policy flags controlling candidate eligibility and cascading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingPolicy {
    pub strategy: RoutingStrategy,
    /// When `true`, offline/unloaded remote endpoints are excluded.
    pub require_available: bool,
    /// Minimum complexity score to skip straight to a larger model under `FastestCascade`.
    pub cascade_direct_escalation_threshold: f32,
}

impl Default for RoutingPolicy {
    fn default() -> Self {
        Self {
            strategy: RoutingStrategy::LocalFirst,
            require_available: true,
            cascade_direct_escalation_threshold: 0.78,
        }
    }
}

/// Lightweight fallback target retained for deterministic cascading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackTarget {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub locality: RoutingLocality,
}

/// Output of [`route_model`] with ordered fallback/escalation chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingDecision {
    pub selected_provider_id: ProviderId,
    pub selected_model_id: ModelId,
    pub selected_locality: RoutingLocality,
    pub role: ModelRole,
    pub complexity: ComplexityEstimate,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub fallback_chain: Vec<FallbackTarget>,
    pub rationale: String,
}

/// Trigger indicating why the current model should escalate along `fallback_chain`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationTrigger {
    ValidationFailed,
    VerificationFailed,
    ToolCallMalformed,
    ContextOverflow,
    ProviderUnavailable,
}

/// Deterministic heuristic complexity estimator (zero LLM / GPU overhead).
#[must_use]
pub fn estimate_complexity(req: &RoutingRequest) -> ComplexityEstimate {
    let mut score: f32 = 0.15;
    let mut signals = Vec::new();
    let low = req.prompt.to_ascii_lowercase();

    if req.prompt.chars().count() > 600 || req.estimated_context_tokens > 8_192 {
        score += 0.25;
        signals.push("long_prompt_or_context".to_owned());
    } else if req.prompt.chars().count() > 220 || req.estimated_context_tokens > 4_096 {
        score += 0.12;
        signals.push("medium_context".to_owned());
    }

    if matches!(req.role, ModelRole::Coder | ModelRole::StructuredOutput) {
        score += 0.20;
        signals.push(format!("role:{:?}", req.role));
    }
    if req.requires_tools {
        score += 0.15;
        signals.push("requires_tools".to_owned());
    }
    if req.requires_vision {
        score += 0.15;
        signals.push("requires_vision".to_owned());
    }
    if req.requires_structured_output {
        score += 0.10;
        signals.push("requires_structured_output".to_owned());
    }

    let complex_keywords = [
        "arquitetura",
        "architecture",
        "refator",
        "refactor",
        "sql",
        "xlsx",
        "docx",
        "dashboard",
        "multi-file",
        "multifile",
        "debug",
        "migra",
        "security",
        "segurança",
        "benchmark",
    ];
    let hit_count = complex_keywords.iter().filter(|k| low.contains(*k)).count();
    if hit_count >= 2 {
        score += 0.22;
        signals.push(format!("complex_keywords:{hit_count}"));
    } else if hit_count == 1 {
        score += 0.10;
        signals.push("complex_keyword:1".to_owned());
    }

    let clamped = score.clamp(0.0, 1.0);
    let tier = if clamped >= 0.70 {
        ComplexityTier::Complex
    } else if clamped >= 0.40 {
        ComplexityTier::Moderate
    } else {
        ComplexityTier::Simple
    };
    ComplexityEstimate {
        tier,
        score: clamped,
        signals,
    }
}

fn has_label(labels: &[String], needles: &[&str]) -> bool {
    labels.iter().any(|l| {
        let norm = l.trim().to_ascii_lowercase();
        needles.iter().any(|n| norm == *n || norm.contains(*n))
    })
}

fn candidate_matches_role_and_caps(cand: &RoutingCandidate, req: &RoutingRequest) -> bool {
    let is_embed = has_label(&cand.labels, &["embedding", "embeddings", "embed"]);
    let is_rerank = has_label(&cand.labels, &["rerank", "reranker", "reranking"]);
    let is_non_text = has_label(
        &cand.labels,
        &[
            "tts",
            "stt",
            "asr",
            "audio-only",
            "image-gen",
            "image-generation",
            "diffusion",
            "whisper",
            "kokoro",
        ],
    );

    match req.role {
        ModelRole::Embedding => return is_embed,
        ModelRole::Reranker => return is_rerank,
        _ => {
            if is_embed || is_rerank || is_non_text {
                return false;
            }
        }
    }

    if (req.requires_vision || req.role == ModelRole::Vision)
        && cand.capabilities.supports_vision != CapabilitySupport::Supported
    {
        return false;
    }
    if (req.requires_tools || req.role == ModelRole::Tools)
        && cand.capabilities.supports_tools == CapabilitySupport::Unsupported
    {
        return false;
    }
    if (req.requires_structured_output || req.role == ModelRole::StructuredOutput)
        && cand.capabilities.supports_structured_output == CapabilitySupport::Unsupported
    {
        return false;
    }
    if let Some(max_ctx) = cand.capabilities.context_length
        && req.estimated_context_tokens > max_ctx
    {
        return false;
    }
    true
}

fn candidate_size_score(cand: &RoutingCandidate) -> u64 {
    if let Some(bytes) = cand.size_bytes {
        return bytes;
    }
    let params = parse_params_billions(cand.model_id.as_str())
        .or_else(|| parse_params_billions(&cand.display_name))
        .unwrap_or(4.0);
    (params * 600.0 * MIB as f32) as u64
}

fn score_candidate(
    cand: &RoutingCandidate,
    req: &RoutingRequest,
    complexity: &ComplexityEstimate,
    policy: &RoutingPolicy,
) -> f32 {
    let mut score = 0.0_f32;

    match policy.strategy {
        RoutingStrategy::LocalOnly => {
            if cand.locality == RoutingLocality::Local {
                score += 50.0;
            }
        }
        RoutingStrategy::LocalFirst => {
            score += match cand.locality {
                RoutingLocality::Local => 40.0,
                RoutingLocality::LanRemote => 20.0,
                RoutingLocality::Cloud => 5.0,
            };
        }
        RoutingStrategy::FastestCascade => {
            // Favor fast/smaller models unless complexity exceeds threshold.
            let size_gib = candidate_size_score(cand) as f32 / GIB as f32;
            if complexity.score >= policy.cascade_direct_escalation_threshold {
                score += size_gib.min(12.0) * 3.0;
            } else {
                score += (12.0 - size_gib.min(12.0)) * 3.5;
            }
            if let Some(tps) = cand.tokens_per_second {
                score += (tps / 20.0).min(15.0);
            }
            if cand.locality == RoutingLocality::Local {
                score += 12.0;
            }
        }
        RoutingStrategy::BestQuality => {
            let size_gib = candidate_size_score(cand) as f32 / GIB as f32;
            score += size_gib.min(20.0) * 2.5;
            if cand.locality == RoutingLocality::Cloud {
                score += 15.0;
            }
        }
    }

    if let Some(pass_rate) = cand.historical_pass_rate {
        score += pass_rate.clamp(0.0, 1.0) * 35.0;
    }

    if req.role == ModelRole::Coder {
        let id_low =
            format!("{} {}", cand.model_id.as_str(), cand.display_name).to_ascii_lowercase();
        if id_low.contains("coder") || id_low.contains("code") || has_label(&cand.labels, &["code"])
        {
            score += 18.0;
        }
    }
    if req.requires_tools && cand.capabilities.supports_tools == CapabilitySupport::Supported {
        score += 12.0;
    }
    if req.requires_structured_output
        && cand.capabilities.supports_structured_output == CapabilitySupport::Supported
    {
        score += 10.0;
    }
    if cand.capabilities.supports_reasoning == CapabilitySupport::Supported
        && complexity.tier == ComplexityTier::Complex
    {
        score += 8.0;
    }

    score
}

/// Deterministically selects the best eligible model and an ordered cascading fallback chain.
#[must_use]
pub fn route_model(
    req: &RoutingRequest,
    candidates: &[RoutingCandidate],
    policy: &RoutingPolicy,
) -> Option<RoutingDecision> {
    let complexity = estimate_complexity(req);

    let mut eligible: Vec<(&RoutingCandidate, f32)> = candidates
        .iter()
        .filter(|c| !policy.require_available || c.available)
        .filter(|c| {
            policy.strategy != RoutingStrategy::LocalOnly || c.locality == RoutingLocality::Local
        })
        .filter(|c| candidate_matches_role_and_caps(c, req))
        .map(|c| (c, score_candidate(c, req, &complexity, policy)))
        .collect();

    if eligible.is_empty() {
        return None;
    }

    // Deterministic tie-breaking by model ID so routing never fluctuates across runs.
    eligible.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.model_id.as_str().cmp(b.0.model_id.as_str()))
    });

    let (best, best_score) = eligible[0];
    let mut fallback_chain: Vec<FallbackTarget> = eligible[1..]
        .iter()
        .map(|(c, _)| FallbackTarget {
            provider_id: c.provider_id.clone(),
            model_id: c.model_id.clone(),
            locality: c.locality,
        })
        .collect();

    // Under FastestCascade, make sure larger/stronger models follow immediately for escalation.
    if policy.strategy == RoutingStrategy::FastestCascade
        && complexity.score < policy.cascade_direct_escalation_threshold
    {
        let best_size = candidate_size_score(best);
        fallback_chain.sort_by_key(|f| {
            let sz = candidates
                .iter()
                .find(|c| c.model_id == f.model_id && c.provider_id == f.provider_id)
                .map(candidate_size_score)
                .unwrap_or(0);
            (sz <= best_size, std::cmp::Reverse(sz))
        });
    }

    let reasoning_effort = if best.capabilities.supports_reasoning == CapabilitySupport::Supported {
        Some(match complexity.tier {
            ComplexityTier::Simple => ReasoningEffort::Low,
            ComplexityTier::Moderate => ReasoningEffort::Medium,
            ComplexityTier::Complex => ReasoningEffort::High,
        })
    } else {
        None
    };

    let rationale = format!(
        "Selected {} ({:?}, score={best_score:.1}) for role {:?} at {:?} complexity ({:.2}); {} fallback(s).",
        best.model_id.as_str(),
        best.locality,
        req.role,
        complexity.tier,
        complexity.score,
        fallback_chain.len()
    );

    Some(RoutingDecision {
        selected_provider_id: best.provider_id.clone(),
        selected_model_id: best.model_id.clone(),
        selected_locality: best.locality,
        role: req.role,
        complexity,
        reasoning_effort,
        fallback_chain,
        rationale,
    })
}

/// Escalates a [`RoutingDecision`] to the next candidate in `fallback_chain` when triggered.
#[must_use]
pub fn escalate_decision(
    current: &RoutingDecision,
    trigger: EscalationTrigger,
) -> Option<RoutingDecision> {
    let next = current.fallback_chain.first()?.clone();
    let remaining = current.fallback_chain[1..].to_vec();
    Some(RoutingDecision {
        selected_provider_id: next.provider_id,
        selected_model_id: next.model_id.clone(),
        selected_locality: next.locality,
        role: current.role,
        complexity: current.complexity.clone(),
        reasoning_effort: current.reasoning_effort,
        fallback_chain: remaining,
        rationale: format!(
            "Escalated from {} to {} due to {trigger:?}.",
            current.selected_model_id.as_str(),
            next.model_id.as_str()
        ),
    })
}

// ---------------------------------------------------------------------------
// Analytical Hardware & Model Advisor
// ---------------------------------------------------------------------------

/// Hardware fit classification for a model at a given context size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryFitStatus {
    FitsGpu,
    PartialOffload,
    RamOnly,
    OverflowRisk,
}

impl MemoryFitStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FitsGpu => "Fits GPU",
            Self::PartialOffload => "Partial Offload",
            Self::RamOnly => "RAM Only",
            Self::OverflowRisk => "Overflow Risk",
        }
    }
}

/// Analytical VRAM/RAM footprint estimate for one model configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelMemoryEstimate {
    pub model_id: ModelId,
    pub display_name: String,
    pub context_tokens: u32,
    pub estimated_params_b: f32,
    pub weights_bytes: u64,
    pub kv_cache_bytes: u64,
    pub runtime_overhead_bytes: u64,
    pub total_bytes: u64,
    pub available_vram_bytes: u64,
    pub available_ram_bytes: u64,
    pub fit_status: MemoryFitStatus,
    pub recommended_ctx: u32,
    pub recommended_quant: String,
    pub warnings: Vec<String>,
}

/// Recommended target + draft pair for speculative decoding when both fit in VRAM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeculativePairRecommendation {
    pub target_model_id: ModelId,
    pub draft_model_id: ModelId,
    pub combined_bytes: u64,
    pub available_vram_bytes: u64,
    pub rationale: String,
}

/// Complete passive read-only Hardware Advisor report rendered in `Settings -> Hardware`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareAdvisorReport {
    pub target_ctx: u32,
    pub pressure: MemoryPressureLevel,
    pub available_vram_bytes: u64,
    pub available_ram_bytes: u64,
    pub model_estimates: Vec<ModelMemoryEstimate>,
    pub speculative_pair: Option<SpeculativePairRecommendation>,
    pub alerts: Vec<String>,
}

/// Extracts parameter count in billions from common model naming conventions (`1.7B`, `4B`, `8B`, etc.).
#[must_use]
pub fn parse_params_billions(name: &str) -> Option<f32> {
    let up = name.to_ascii_uppercase();
    for token in up.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        if let Some(num_str) = token.strip_suffix('B')
            && !num_str.is_empty()
            && num_str.chars().all(|c| c.is_ascii_digit() || c == '.')
            && let Ok(val) = num_str.parse::<f32>()
            && (0.1..=500.0).contains(&val)
        {
            return Some(val);
        }
    }
    None
}

/// Estimates bits-per-parameter from a GGUF/quantization label (`Q4_K_M`, `Q8_0`, `F16`, etc.).
#[must_use]
pub fn infer_quant_bits(name: &str) -> f32 {
    let up = name.to_ascii_uppercase();
    if up.contains("IQ2") || up.contains("Q2_") {
        2.6
    } else if up.contains("IQ3") || up.contains("Q3_") {
        3.5
    } else if up.contains("Q4_") || up.contains("Q4") {
        4.8
    } else if up.contains("Q5_") {
        5.7
    } else if up.contains("Q6_") {
        6.6
    } else if up.contains("Q8_") || up.contains("INT8") {
        8.5
    } else if up.contains("FP16") || up.contains("F16") || up.contains("BF16") {
        16.0
    } else {
        4.8
    }
}

fn kv_bytes_per_token(params_b: f32, q8_kv_cache: bool) -> u64 {
    let fp16_bytes: u64 = if params_b <= 2.2 {
        36 * 1024
    } else if params_b <= 5.0 {
        72 * 1024
    } else if params_b <= 9.0 {
        128 * 1024
    } else if params_b <= 16.0 {
        192 * 1024
    } else {
        256 * 1024
    };
    if q8_kv_cache {
        fp16_bytes / 2
    } else {
        fp16_bytes
    }
}

/// Computes an analytical VRAM/RAM footprint estimate for `model` on `hw`.
#[must_use]
pub fn estimate_model_memory(
    model_id: &ModelId,
    display_name: &str,
    size_bytes: Option<u64>,
    ctx_tokens: u32,
    q8_kv_cache: bool,
    hw: &SystemInfo,
) -> ModelMemoryEstimate {
    let quant_bits = infer_quant_bits(model_id.as_str());
    let estimated_params_b = parse_params_billions(model_id.as_str())
        .or_else(|| parse_params_billions(display_name))
        .or_else(|| size_bytes.map(|b| ((b as f64 * 8.0) / quant_bits as f64 / 1e9) as f32))
        .unwrap_or(4.0)
        .max(0.2);

    let weights_bytes = size_bytes
        .unwrap_or_else(|| (estimated_params_b as f64 * 1e9 * quant_bits as f64 / 8.0) as u64);
    let kv_per_tok = kv_bytes_per_token(estimated_params_b, q8_kv_cache);
    let kv_cache_bytes = kv_per_tok.saturating_mul(u64::from(ctx_tokens));
    let runtime_overhead_bytes = RUNTIME_COMPUTE_OVERHEAD_BYTES;
    let total_bytes = weights_bytes
        .saturating_add(kv_cache_bytes)
        .saturating_add(runtime_overhead_bytes);

    let raw_vram = hw.gpus.first().and_then(|g| g.vram_bytes).unwrap_or(0);
    let available_vram_bytes = raw_vram.saturating_sub(DISPLAY_VRAM_HEADROOM_BYTES);
    let raw_ram = hw.total_ram_bytes.unwrap_or(8 * GIB);
    let available_ram_bytes = raw_ram.saturating_sub(OS_RAM_HEADROOM_BYTES);

    let mut warnings = Vec::new();
    let fit_status = if available_vram_bytes > 0 && total_bytes <= available_vram_bytes {
        MemoryFitStatus::FitsGpu
    } else if available_vram_bytes > 0
        && total_bytes <= available_vram_bytes.saturating_add(available_ram_bytes)
    {
        warnings.push(format!(
            "Exceeds usable GPU VRAM ({:.1} GiB); expect partial CPU offload and lower tok/s.",
            available_vram_bytes as f64 / GIB as f64
        ));
        MemoryFitStatus::PartialOffload
    } else if available_vram_bytes == 0 && total_bytes <= available_ram_bytes {
        MemoryFitStatus::RamOnly
    } else {
        warnings.push(format!(
            "Estimated footprint ({:.1} GiB) risks OOM/swap on this machine.",
            total_bytes as f64 / GIB as f64
        ));
        MemoryFitStatus::OverflowRisk
    };

    let target_budget = if available_vram_bytes > 0 {
        available_vram_bytes
    } else {
        available_ram_bytes
    };
    let kv_budget =
        target_budget.saturating_sub(weights_bytes.saturating_add(runtime_overhead_bytes));
    let raw_rec_ctx = (kv_budget / kv_per_tok.max(1)) as u32;
    let recommended_ctx = if raw_rec_ctx >= 32_768 {
        32_768
    } else if raw_rec_ctx >= 16_384 {
        16_384
    } else if raw_rec_ctx >= 8_192 {
        8_192
    } else if raw_rec_ctx >= 4_096 {
        4_096
    } else {
        2_048
    };

    let recommended_quant = if raw_vram >= 16 * GIB || estimated_params_b <= 3.0 {
        "Q4_K_M / Q6_K".to_owned()
    } else if raw_vram >= 8 * GIB {
        "Q4_K_M".to_owned()
    } else {
        "Q4_K_M / IQ4_XS".to_owned()
    };

    ModelMemoryEstimate {
        model_id: model_id.clone(),
        display_name: display_name.to_owned(),
        context_tokens: ctx_tokens,
        estimated_params_b,
        weights_bytes,
        kv_cache_bytes,
        runtime_overhead_bytes,
        total_bytes,
        available_vram_bytes,
        available_ram_bytes,
        fit_status,
        recommended_ctx,
        recommended_quant,
        warnings,
    }
}

fn family_prefix(model_id: &str) -> String {
    model_id
        .split(['-', '_', '.'])
        .next()
        .unwrap_or(model_id)
        .to_ascii_lowercase()
}

/// Suggests a compatible installed target + draft model pair for speculative decoding if both fit in VRAM.
#[must_use]
pub fn recommend_speculative_pair(
    models: &[ModelInfo],
    hw: &SystemInfo,
    ctx_tokens: u32,
) -> Option<SpeculativePairRecommendation> {
    let raw_vram = hw.gpus.first().and_then(|g| g.vram_bytes).unwrap_or(0);
    let available_vram_bytes = raw_vram.saturating_sub(DISPLAY_VRAM_HEADROOM_BYTES);
    if available_vram_bytes == 0 {
        return None;
    }

    let text_models: Vec<&ModelInfo> = models
        .iter()
        .filter(|m| m.downloaded && m.is_text_generation_model())
        .collect();
    if text_models.len() < 2 {
        return None;
    }

    for target in &text_models {
        let t_est = estimate_model_memory(
            &target.id,
            &target.display_name,
            target.size_bytes,
            ctx_tokens,
            false,
            hw,
        );
        let t_fam = family_prefix(target.id.as_str());
        for draft in &text_models {
            if draft.id == target.id {
                continue;
            }
            let d_fam = family_prefix(draft.id.as_str());
            if d_fam != t_fam {
                continue;
            }
            let d_est = estimate_model_memory(
                &draft.id,
                &draft.display_name,
                draft.size_bytes,
                ctx_tokens,
                false,
                hw,
            );
            if d_est.weights_bytes as f64 > t_est.weights_bytes as f64 * 0.45 {
                continue;
            }
            let combined = t_est
                .total_bytes
                .saturating_add(d_est.weights_bytes)
                .saturating_add(d_est.kv_cache_bytes / 2);
            if combined <= available_vram_bytes {
                return Some(SpeculativePairRecommendation {
                    target_model_id: target.id.clone(),
                    draft_model_id: draft.id.clone(),
                    combined_bytes: combined,
                    available_vram_bytes,
                    rationale: format!(
                        "Same family ('{t_fam}'), combined estimate {:.1} GiB fits usable VRAM ({:.1} GiB).",
                        combined as f64 / GIB as f64,
                        available_vram_bytes as f64 / GIB as f64
                    ),
                });
            }
        }
    }
    None
}

/// Builds a complete passive Hardware Advisor report reusing [`assess_memory_pressure`].
#[must_use]
pub fn build_hardware_advisor_report(
    hw: &SystemInfo,
    stats: Option<&SystemStats>,
    models: &[ModelInfo],
    target_ctx: u32,
) -> HardwareAdvisorReport {
    let raw_vram = hw.gpus.first().and_then(|g| g.vram_bytes).unwrap_or(0);
    let available_vram_bytes = raw_vram.saturating_sub(DISPLAY_VRAM_HEADROOM_BYTES);
    let raw_ram = hw.total_ram_bytes.unwrap_or(8 * GIB);
    let available_ram_bytes = raw_ram.saturating_sub(OS_RAM_HEADROOM_BYTES);

    let host_profile = HostHardwareProfile {
        total_ram_gib: (raw_ram as f64 / GIB as f64) as f32,
        gpu_name: hw.gpus.first().map(|g| g.name.clone()),
        vram_gib: (raw_vram > 0).then_some((raw_vram as f64 / GIB as f64) as f32),
        recommended_backend: if raw_vram > 0 { "vulkan" } else { "cpu" }.to_owned(),
    };
    let pressure = assess_memory_pressure(&host_profile, stats);

    let mut model_estimates: Vec<ModelMemoryEstimate> = models
        .iter()
        .filter(|m| m.downloaded && m.is_text_generation_model())
        .map(|m| estimate_model_memory(&m.id, &m.display_name, m.size_bytes, target_ctx, false, hw))
        .collect();
    model_estimates.sort_by_key(|a| a.total_bytes);

    let speculative_pair = recommend_speculative_pair(models, hw, target_ctx);

    let mut alerts = Vec::new();
    if raw_vram > 0 && raw_vram <= 8 * GIB + 128 * MIB {
        alerts.push(
            "8 GiB VRAM budget: keep 1 local model active at a time and prefer Q4_K_M at 4k-8k context."
                .to_owned(),
        );
    }
    if matches!(
        pressure,
        MemoryPressureLevel::Elevated | MemoryPressureLevel::Critical
    ) {
        alerts.push(format!(
            "Current memory pressure is {pressure:?}: consider reducing context window or unloading unused models."
        ));
    }
    if model_estimates
        .iter()
        .any(|e| e.fit_status == MemoryFitStatus::OverflowRisk)
    {
        alerts.push(
            "One or more installed models risk VRAM/RAM overflow at the selected context size."
                .to_owned(),
        );
    }

    HardwareAdvisorReport {
        target_ctx,
        pressure,
        available_vram_bytes,
        available_ram_bytes,
        model_estimates,
        speculative_pair,
        alerts,
    }
}
