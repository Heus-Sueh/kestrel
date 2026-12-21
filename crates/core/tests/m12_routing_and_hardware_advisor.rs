//! M12 — Intelligent Model Routing & Analytical Hardware Advisor tests.

use kestrel_core::domain::{
    CapabilitySupport, GpuDeviceInfo, ModelCapabilities, ModelId, ModelInfo, ProviderId,
    SystemInfo, SystemStats,
};
use kestrel_core::routing::{
    ComplexityTier, EscalationTrigger, MemoryFitStatus, ModelRole, ReasoningEffort,
    RoutingCandidate, RoutingLocality, RoutingPolicy, RoutingRequest, RoutingStrategy,
    build_hardware_advisor_report, escalate_decision, estimate_complexity, estimate_model_memory,
    recommend_speculative_pair, route_model,
};

const GIB: u64 = 1024 * 1024 * 1024;

fn rx7600_host() -> SystemInfo {
    SystemInfo {
        os: Some("Linux x86_64".to_owned()),
        cpu: Some("Intel i7-8700K".to_owned()),
        total_ram_bytes: Some(16 * GIB),
        gpus: vec![GpuDeviceInfo {
            name: "AMD Radeon RX 7600".to_owned(),
            vendor: "AMD".to_owned(),
            family: Some("gfx1102".to_owned()),
            vram_bytes: Some(8 * GIB),
            virtual_mem_bytes: None,
            integrated: Some(false),
            available: true,
        }],
        model_storage: None,
        recipes: Vec::new(),
        raw: serde_json::Value::Null,
    }
}

fn make_model(id: &str, size_bytes: u64, labels: &[&str], caps: ModelCapabilities) -> ModelInfo {
    ModelInfo {
        id: ModelId::new(id),
        provider_id: ProviderId::new("lemonade-local"),
        display_name: id.to_owned(),
        recipe: None,
        backend: None,
        size_bytes: Some(size_bytes),
        downloaded: true,
        loaded: false,
        labels: labels.iter().map(|s| (*s).to_owned()).collect(),
        capabilities: caps,
    }
}

#[test]
fn capability_routing_and_offline_fallback_work_deterministically() {
    let vision_caps = ModelCapabilities {
        supports_vision: CapabilitySupport::Supported,
        supports_tools: CapabilitySupport::Supported,
        context_length: Some(16_384),
        ..ModelCapabilities::default()
    };
    let text_caps = ModelCapabilities {
        supports_vision: CapabilitySupport::Unsupported,
        supports_tools: CapabilitySupport::Supported,
        supports_reasoning: CapabilitySupport::Supported,
        context_length: Some(16_384),
        ..ModelCapabilities::default()
    };

    let candidates = vec![
        RoutingCandidate::from_model_info(
            &make_model("LFM3-1.7B-GGUF", 1_100_000_000, &[], text_caps),
            RoutingLocality::Local,
            true,
        ),
        RoutingCandidate::from_model_info(
            &make_model(
                "LFM3-Omni-2B-Q4_K_M",
                1_400_000_000,
                &["vision"],
                vision_caps,
            ),
            RoutingLocality::Local,
            true,
        ),
        RoutingCandidate::from_model_info(
            &make_model(
                "nomic-embed-text-v2-moe-GGUF",
                400_000_000,
                &["embedding"],
                ModelCapabilities::default(),
            ),
            RoutingLocality::Local,
            true,
        ),
        RoutingCandidate::from_model_info(
            &make_model("remote-coder-70b", 40 * GIB, &["code"], text_caps),
            RoutingLocality::Cloud,
            false, // offline
        ),
    ];

    // Vision strictly picks the vision-capable model (never text-only or embedding).
    let vis_req = RoutingRequest {
        role: ModelRole::Vision,
        prompt: "Descreva esta imagem".to_owned(),
        requires_tools: false,
        requires_vision: true,
        requires_structured_output: false,
        estimated_context_tokens: 2_048,
    };
    let vis = route_model(&vis_req, &candidates, &RoutingPolicy::default()).unwrap();
    assert_eq!(vis.selected_model_id.as_str(), "LFM3-Omni-2B-Q4_K_M");
    assert!(vis.reasoning_effort.is_none());

    // Embedding role strictly picks the embedding model.
    let emb_req = RoutingRequest {
        role: ModelRole::Embedding,
        prompt: "embed query".to_owned(),
        requires_tools: false,
        requires_vision: false,
        requires_structured_output: false,
        estimated_context_tokens: 128,
    };
    let emb = route_model(&emb_req, &candidates, &RoutingPolicy::default()).unwrap();
    assert_eq!(
        emb.selected_model_id.as_str(),
        "nomic-embed-text-v2-moe-GGUF"
    );

    // Offline cloud model is excluded and LocalOnly keeps only local models.
    let code_req = RoutingRequest {
        role: ModelRole::Coder,
        prompt: "Refatore este módulo Rust com testes de segurança".to_owned(),
        requires_tools: true,
        requires_vision: false,
        requires_structured_output: false,
        estimated_context_tokens: 4_096,
    };
    let code_dec = route_model(
        &code_req,
        &candidates,
        &RoutingPolicy {
            strategy: RoutingStrategy::LocalOnly,
            ..RoutingPolicy::default()
        },
    )
    .unwrap();
    assert_eq!(code_dec.selected_locality, RoutingLocality::Local);
    assert!(
        code_dec
            .fallback_chain
            .iter()
            .all(|f| f.model_id.as_str() != "remote-coder-70b")
    );
}

#[test]
fn complexity_estimation_cascading_and_reasoning_effort_work() {
    let small_caps = ModelCapabilities {
        supports_tools: CapabilitySupport::Supported,
        context_length: Some(8_192),
        ..ModelCapabilities::default()
    };
    let med_caps = ModelCapabilities {
        supports_tools: CapabilitySupport::Supported,
        supports_reasoning: CapabilitySupport::Supported,
        context_length: Some(32_768),
        ..ModelCapabilities::default()
    };
    let candidates = vec![
        RoutingCandidate {
            tokens_per_second: Some(120.0),
            ..RoutingCandidate::from_model_info(
                &make_model("LFM3-1.7B-GGUF", 1_100_000_000, &[], small_caps),
                RoutingLocality::Local,
                true,
            )
        },
        RoutingCandidate {
            tokens_per_second: Some(60.0),
            ..RoutingCandidate::from_model_info(
                &make_model("Spark-X2.6-4B-Q4_K_M", 2_600_000_000, &[], med_caps),
                RoutingLocality::Local,
                true,
            )
        },
    ];

    let simple_req = RoutingRequest {
        role: ModelRole::Chat,
        prompt: "Qual a capital do Brasil?".to_owned(),
        requires_tools: false,
        requires_vision: false,
        requires_structured_output: false,
        estimated_context_tokens: 1_024,
    };
    assert_eq!(
        estimate_complexity(&simple_req).tier,
        ComplexityTier::Simple
    );

    let cascade_policy = RoutingPolicy {
        strategy: RoutingStrategy::FastestCascade,
        ..RoutingPolicy::default()
    };
    let initial = route_model(&simple_req, &candidates, &cascade_policy).unwrap();
    assert_eq!(initial.selected_model_id.as_str(), "LFM3-1.7B-GGUF");
    assert!(initial.reasoning_effort.is_none());

    let escalated = escalate_decision(&initial, EscalationTrigger::ValidationFailed).unwrap();
    assert_eq!(escalated.selected_model_id.as_str(), "Spark-X2.6-4B-Q4_K_M");
    assert!(escalate_decision(&escalated, EscalationTrigger::VerificationFailed).is_none());

    // Complex request on BestQuality picks reasoning model with High effort.
    let complex_req = RoutingRequest {
        role: ModelRole::Coder,
        prompt: "Analise a arquitetura multi-file, refatore o SQL e crie dashboard e benchmark de segurança.".to_owned(),
        requires_tools: true,
        requires_vision: false,
        requires_structured_output: true,
        estimated_context_tokens: 10_000,
    };
    assert_eq!(
        estimate_complexity(&complex_req).tier,
        ComplexityTier::Complex
    );
    let best = route_model(
        &complex_req,
        &candidates,
        &RoutingPolicy {
            strategy: RoutingStrategy::BestQuality,
            ..RoutingPolicy::default()
        },
    )
    .unwrap();
    assert_eq!(best.selected_model_id.as_str(), "Spark-X2.6-4B-Q4_K_M");
    assert_eq!(best.reasoning_effort, Some(ReasoningEffort::High));
}

#[test]
fn hardware_advisor_estimates_rx7600_fit_overflow_and_speculative_pair() {
    let hw = rx7600_host();

    let est_1_7b = estimate_model_memory(
        &ModelId::new("LFM3-1.7B-GGUF"),
        "LFM3-1.7B-GGUF",
        Some(1_100_000_000),
        8_192,
        false,
        &hw,
    );
    assert_eq!(est_1_7b.fit_status, MemoryFitStatus::FitsGpu);
    assert!(est_1_7b.warnings.is_empty());

    let est_8b = estimate_model_memory(
        &ModelId::new("Llama-3-8B-Q4_K_M"),
        "Llama-3-8B-Q4_K_M",
        Some(5 * GIB),
        32_768,
        false,
        &hw,
    );
    assert_eq!(est_8b.fit_status, MemoryFitStatus::PartialOffload);
    assert!(!est_8b.warnings.is_empty());

    let est_32b = estimate_model_memory(
        &ModelId::new("Qwen-32B-Q4_K_M"),
        "Qwen-32B-Q4_K_M",
        Some(22 * GIB),
        16_384,
        false,
        &hw,
    );
    assert_eq!(est_32b.fit_status, MemoryFitStatus::OverflowRisk);

    let models = vec![
        make_model(
            "Qwen3-4B-Q4_K_M",
            (2.5 * GIB as f64) as u64,
            &[],
            ModelCapabilities::default(),
        ),
        make_model(
            "Qwen3-0.6B-Q4_K_M",
            (0.45 * GIB as f64) as u64,
            &[],
            ModelCapabilities::default(),
        ),
        make_model(
            "Qwen3-32B-Q4_K_M",
            22 * GIB,
            &[],
            ModelCapabilities::default(),
        ),
    ];
    let pair = recommend_speculative_pair(&models, &hw, 4_096).expect("4B + 0.6B fits 8 GiB VRAM");
    assert_eq!(pair.target_model_id.as_str(), "Qwen3-4B-Q4_K_M");
    assert_eq!(pair.draft_model_id.as_str(), "Qwen3-0.6B-Q4_K_M");

    let stats = SystemStats {
        ram_used_bytes: Some(13 * GIB),
        gpu_percent: Some(85.0),
        ..SystemStats::default()
    };
    let report = build_hardware_advisor_report(&hw, Some(&stats), &models, 8_192);
    assert!(report.alerts.iter().any(|a| a.contains("8 GiB VRAM")));
    assert!(report.alerts.iter().any(|a| a.contains("overflow")));
    assert!(report.alerts.iter().any(|a| a.contains("pressure")));
}
