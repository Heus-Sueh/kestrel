//! Zero-configuration starter model recommendations and human-friendly error translation
//! supporting the Simplicity-First UX Principle (`M10.5`).

use crate::domain::{
    HostHardwareProfile, ModelId, ModelInfo, StarterModelRecommendation, StarterModelTier,
};

/// Returns 3 jargon-free starter model recommendations (`Fast`, `Balanced`, `Quality`)
/// automatically matched against `catalog` (when available) and sized to `hardware`.
#[must_use]
pub fn recommend_starter_models(
    hardware: &HostHardwareProfile,
    catalog: &[ModelInfo],
) -> Vec<StarterModelRecommendation> {
    let effective_mem = hardware
        .vram_gib
        .filter(|&v| v > 0.0)
        .map_or(hardware.total_ram_gib, |vram| {
            hardware.total_ram_gib.max(vram)
        });

    let pick_from_catalog =
        |patterns: &[&str], fallback_id: &str, fallback_name: &str| -> (ModelId, String) {
            for pat in patterns {
                if let Some(m) = catalog.iter().find(|m| {
                    let id_l = m.id.as_str().to_ascii_lowercase();
                    let name_l = m.display_name.to_ascii_lowercase();
                    id_l.contains(pat) || name_l.contains(pat)
                }) {
                    return (m.id.clone(), m.display_name.clone());
                }
            }
            (ModelId::new(fallback_id), fallback_name.to_owned())
        };

    let (fast_id, fast_name) = pick_from_catalog(
        &["qwen3-0.6b", "llama-3.2-1b", "gemma-3-1b", "qwen2.5-1.5b"],
        "Qwen3-0.6B-GGUF",
        "Qwen 3 (Compact)",
    );
    let (bal_id, bal_name) = pick_from_catalog(
        &["gemma-4-e4b", "llama-3.2-3b", "qwen3-4b", "phi-4-mini"],
        "Gemma-4-E4B-it-GGUF",
        "Gemma 4 (Everyday)",
    );
    let (qual_id, qual_name) = pick_from_catalog(
        &["qwen3-8b", "gemma-4-12b", "llama-3.1-8b", "mistral-small"],
        "Qwen3-8B-GGUF",
        "Qwen 3 (High Quality)",
    );

    let mut recs =
        vec![
        StarterModelRecommendation {
            tier: StarterModelTier::Fast,
            model_id: fast_id,
            display_name: fast_name,
            size_label: "~0.6 GB".to_owned(),
            min_ram_gib: 4.0,
            summary: "Instant responses on almost any computer. Great for quick answers and drafts."
                .to_owned(),
            fits_hardware: effective_mem >= 4.0,
            recommended: false,
        },
        StarterModelRecommendation {
            tier: StarterModelTier::Balanced,
            model_id: bal_id,
            display_name: bal_name,
            size_label: "~3.5 GB".to_owned(),
            min_ram_gib: 8.0,
            summary:
                "Best everyday balance of speed, writing quality, and reasoning on modern laptops."
                    .to_owned(),
            fits_hardware: effective_mem >= 8.0,
            recommended: false,
        },
        StarterModelRecommendation {
            tier: StarterModelTier::Quality,
            model_id: qual_id,
            display_name: qual_name,
            size_label: "~5.5 GB".to_owned(),
            min_ram_gib: 16.0,
            summary: "Strongest local reasoning and document analysis for machines with 16 GB+ RAM."
                .to_owned(),
            fits_hardware: effective_mem >= 16.0,
            recommended: false,
        },
    ];

    // Pick the best single default recommendation that fits comfortably on this machine.
    let best_idx = usize::from(effective_mem >= 8.0);
    recs[best_idx].recommended = true;
    recs
}

/// Translates low-level HTTP, socket, or inference runtime error strings into calm,
/// jargon-free guidance for non-technical users in Simple Mode.
#[must_use]
pub fn friendly_runtime_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("connection refused")
        || lower.contains("econnrefused")
        || lower.contains("unreachable")
        || lower.contains("error sending request")
    {
        "The local AI engine isn't responding right now. Click 'Restart Engine' to bring it back."
            .to_owned()
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "The AI model took too long to respond. Try sending your message again or choosing a faster model."
            .to_owned()
    } else if lower.contains("out of memory")
        || lower.contains("vram")
        || lower.contains("oom")
        || lower.contains("alloc")
    {
        "This model needs more memory than is currently free. Switch to a smaller 'Fast' or 'Balanced' model."
            .to_owned()
    } else if lower.contains("401") || lower.contains("unauthorized") || lower.contains("api key") {
        "Authentication failed for this AI service. Check your key in Settings → Advanced."
            .to_owned()
    } else if lower.contains("image input is not supported") || lower.contains("mmproj") {
        "This model does not have a multimodal projector (mmproj) loaded for images. Switch to a vision-ready model (with the \"vision\" label, e.g. Gemma-4 or Qwen3.5-9B-GGUF), or register the model's mmproj file in Lemonade."
            .to_owned()
    } else if lower.contains("not found") && lower.contains("model") {
        "That model isn't downloaded yet. Pick a model from Models to download it in one click."
            .to_owned()
    } else if lower.contains("failed to parse tool call arguments")
        || (lower.contains("tool call") && lower.contains("json.exception.parse_error"))
        || (lower.contains("missing closing quote") && lower.contains("tool call"))
    {
        "The model produced an incomplete tool call (often because the file was too large for one edit). Try asking it to split the changes into smaller files or click Retry."
            .to_owned()
    } else {
        raw.to_owned()
    }
}
