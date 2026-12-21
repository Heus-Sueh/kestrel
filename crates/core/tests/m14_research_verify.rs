use kestrel_core::domain::{ModelId, ProviderId};
use kestrel_core::research::{
    CandidateClaim, ClaimVerificationStatus, ConfidenceLevel, ResearchBudget, ResearchBudgetUsed,
    ResearchClaimRecord, ResearchReport, ResearchSessionId, ResearchSessionRecord,
    ResearchSessionStatus, ResearchSourceId, ResearchSourceRecord, ResearchStage, RetrievalMode,
    canonicalize_url_key, chunk_source_text, compute_summary, locate_quote_span,
    render_research_json, render_research_markdown, verify_and_cluster_claims,
};

fn sample_source(
    session_id: &ResearchSessionId,
    id: &str,
    url: &str,
    title: &str,
    text: &str,
) -> ResearchSourceRecord {
    ResearchSourceRecord {
        id: ResearchSourceId::new(id),
        session_id: session_id.clone(),
        url: url.to_owned(),
        final_url: url.to_owned(),
        title: title.to_owned(),
        snippet: String::new(),
        query: "test query".to_owned(),
        content_sha256: "abcdef1234567890".to_owned(),
        extracted_text: text.to_owned(),
        truncated: false,
        claims_extracted: true,
        fetched_at: 1_700_000_000,
    }
}

#[test]
fn quote_span_handles_whitespace_accents_and_smart_quotes() {
    let text =
        "Introdução.\nA versão  \u{201C}estável\u{201D} do\nKestrel atingiu   98% de cobertura.";
    let quote = "a versao \"estavel\"";
    // Accents remain distinct unless identical — exact accented quote with normalized quotes/space matches:
    assert_eq!(locate_quote_span(text, quote), None);

    let accented_quote = "a versão \"estável\" do kestrel atingiu 98%";
    let (start, end) = locate_quote_span(text, accented_quote).expect("should locate quote");
    let matched: String = text.chars().skip(start).take(end - start).collect();
    assert!(matched.contains("estável"));
    assert!(matched.contains("98%"));
}

#[test]
fn verify_marks_fabricated_quote_and_missing_source_unsupported_low() {
    let sid = ResearchSessionId::new("sess-1");
    let sources = vec![sample_source(
        &sid,
        "src-1",
        "https://example.com/a",
        "Source A",
        "Rust provides memory safety without garbage collection.",
    )];
    let candidates = vec![
        CandidateClaim {
            claim_text: "Rust runs on a JVM".to_owned(),
            source_id: ResearchSourceId::new("src-1"),
            quote: "Rust runs on the Java Virtual Machine".to_owned(),
        },
        CandidateClaim {
            claim_text: "Unknown source claim".to_owned(),
            source_id: ResearchSourceId::new("src-missing"),
            quote: "memory safety".to_owned(),
        },
    ];

    let claims = verify_and_cluster_claims(&sid, &candidates, &sources, 1_700_000_100);
    assert_eq!(claims.len(), 2);
    for claim in &claims {
        assert_eq!(
            claim.verification_status,
            ClaimVerificationStatus::Unsupported
        );
        assert_eq!(claim.confidence, ConfidenceLevel::Low);
        assert!(claim.citations.is_empty());
    }
}

#[test]
fn verify_clusters_agreeing_sources_to_high_confidence() {
    let sid = ResearchSessionId::new("sess-2");
    let sources = vec![
        sample_source(
            &sid,
            "src-1",
            "https://example.com/1",
            "Bench 1",
            "SQLite FTS5 provides fast local full-text search without external servers.",
        ),
        sample_source(
            &sid,
            "src-2",
            "https://example.com/2",
            "Bench 2",
            "Embedded SQLite FTS5 delivers fast local full-text search with zero external servers.",
        ),
        sample_source(
            &sid,
            "src-3",
            "https://example.com/3",
            "Note 3",
            "WAL mode improves concurrent reads during background indexing.",
        ),
    ];
    let candidates = vec![
        CandidateClaim {
            claim_text: "SQLite FTS5 provides fast local full-text search without external servers"
                .to_owned(),
            source_id: ResearchSourceId::new("src-1"),
            quote: "SQLite FTS5 provides fast local full-text search without external servers"
                .to_owned(),
        },
        CandidateClaim {
            claim_text: "SQLite FTS5 delivers fast local full-text search without external servers"
                .to_owned(),
            source_id: ResearchSourceId::new("src-2"),
            quote: "fast local full-text search with zero external servers".to_owned(),
        },
        CandidateClaim {
            claim_text: "WAL mode improves concurrent reads during background indexing".to_owned(),
            source_id: ResearchSourceId::new("src-3"),
            quote: "WAL mode improves concurrent reads".to_owned(),
        },
    ];

    let claims = verify_and_cluster_claims(&sid, &candidates, &sources, 1_700_000_200);
    assert_eq!(claims.len(), 2);

    let fts_claim = claims
        .iter()
        .find(|c| c.claim_text.contains("FTS5"))
        .expect("FTS5 claim present");
    assert_eq!(
        fts_claim.verification_status,
        ClaimVerificationStatus::Supported
    );
    assert_eq!(fts_claim.confidence, ConfidenceLevel::High);
    assert_eq!(fts_claim.citations.len(), 2);

    let wal_claim = claims
        .iter()
        .find(|c| c.claim_text.contains("WAL"))
        .expect("WAL claim present");
    assert_eq!(
        wal_claim.verification_status,
        ClaimVerificationStatus::Supported
    );
    assert_eq!(wal_claim.confidence, ConfidenceLevel::Medium);
    assert_eq!(wal_claim.citations.len(), 1);
}

#[test]
fn verify_flags_numeric_and_polarity_contradictions() {
    let sid = ResearchSessionId::new("sess-3");
    let sources = vec![
        sample_source(
            &sid,
            "src-1",
            "https://example.com/a",
            "A",
            "The RX 7600 GPU ships with 42% higher throughput and supports Vulkan natively.",
        ),
        sample_source(
            &sid,
            "src-2",
            "https://example.com/b",
            "B",
            "The RX 7600 GPU ships with 68% higher throughput and does not support Vulkan natively.",
        ),
        sample_source(
            &sid,
            "src-3",
            "https://example.com/c",
            "C",
            "O cliente desktop suporta Vulkan no Linux.",
        ),
        sample_source(
            &sid,
            "src-4",
            "https://example.com/d",
            "D",
            "O cliente desktop não suporta Vulkan no Linux.",
        ),
    ];
    let candidates = vec![
        CandidateClaim {
            claim_text: "RX 7600 throughput gain is 42%".to_owned(),
            source_id: ResearchSourceId::new("src-1"),
            quote: "42% higher throughput".to_owned(),
        },
        CandidateClaim {
            claim_text: "RX 7600 throughput gain is 68%".to_owned(),
            source_id: ResearchSourceId::new("src-2"),
            quote: "68% higher throughput".to_owned(),
        },
        CandidateClaim {
            claim_text: "Cliente desktop suporta Vulkan Linux".to_owned(),
            source_id: ResearchSourceId::new("src-3"),
            quote: "O cliente desktop suporta Vulkan no Linux.".to_owned(),
        },
        CandidateClaim {
            claim_text: "Cliente desktop não suporta Vulkan Linux".to_owned(),
            source_id: ResearchSourceId::new("src-4"),
            quote: "O cliente desktop não suporta Vulkan no Linux.".to_owned(),
        },
    ];

    let claims = verify_and_cluster_claims(&sid, &candidates, &sources, 1_700_000_300);
    assert_eq!(claims.len(), 4);
    for claim in &claims {
        assert_eq!(
            claim.verification_status,
            ClaimVerificationStatus::Contradicted,
            "expected contradiction for: {}",
            claim.claim_text
        );
        assert_eq!(claim.confidence, ConfidenceLevel::Low);
        assert!(!claim.contradicting_source_ids.is_empty());
    }
}

#[test]
fn render_markdown_and_json_include_all_sections_and_schema_version() {
    let sid = ResearchSessionId::new("sess-4");
    let sources = vec![sample_source(
        &sid,
        "src-1",
        "https://example.com/spec",
        "Spec Doc",
        "Kestrel enforces unsafe_code = forbid across the workspace.",
    )];
    let claims: Vec<ResearchClaimRecord> = verify_and_cluster_claims(
        &sid,
        &[
            CandidateClaim {
                claim_text: "Kestrel enforces unsafe_code forbid".to_owned(),
                source_id: ResearchSourceId::new("src-1"),
                quote: "enforces unsafe_code = forbid".to_owned(),
            },
            CandidateClaim {
                claim_text: "Kestrel embeds Chromium".to_owned(),
                source_id: ResearchSourceId::new("src-1"),
                quote: "embeds Chromium".to_owned(),
            },
        ],
        &sources,
        1_700_000_400,
    );
    let summary = compute_summary(&sources, &claims);
    let session = ResearchSessionRecord {
        id: sid,
        project_id: None,
        conversation_id: None,
        job_id: None,
        provider_id: ProviderId::new("lemonade"),
        model_id: ModelId::new("test-model"),
        topic: "Kestrel Safety".to_owned(),
        status: ResearchSessionStatus::Completed,
        current_stage: ResearchStage::PersistArtifacts,
        retrieval_mode: RetrievalMode::Fts5Only,
        sub_queries: vec!["Kestrel unsafe".to_owned()],
        executed_queries: vec!["Kestrel unsafe".to_owned()],
        pending_urls: Vec::new(),
        budget: ResearchBudget::default(),
        budget_used: ResearchBudgetUsed {
            sub_queries: 1,
            searches: 1,
            pages: 1,
        },
        report_markdown: String::new(),
        report_artifact_version_id: None,
        summary,
        error_message: None,
        created_at: 1_700_000_400,
        updated_at: 1_700_000_401,
        completed_at: Some(1_700_000_401),
    };
    let report = ResearchReport {
        schema_version: 1,
        session,
        narrative: "Kestrel uses pure Rust without unsafe code [S1].".to_owned(),
        sources,
        claims,
        markdown: String::new(),
    };

    let md = render_research_markdown(&report);
    assert!(md.contains("# Research Report: Kestrel Safety"));
    assert!(md.contains("## Executive Summary"));
    assert!(md.contains("## Verified Claims"));
    assert!(md.contains("## Contradictions & Conflicts"));
    assert!(md.contains("## Unsupported / Unverified Claims"));
    assert!(md.contains("## Sources"));
    assert!(md.contains("[S1]"));

    let json = render_research_json(&report).expect("json renders");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["claims"].as_array().map(Vec::len), Some(2));
}

#[test]
fn canonicalize_url_key_and_chunk_source_text_are_safe() {
    assert_eq!(
        canonicalize_url_key("https://EXAMPLE.com/docs/page/#section-2"),
        canonicalize_url_key("https://example.com/docs/page")
    );
    assert_eq!(
        canonicalize_url_key("https://example.com/"),
        "https://example.com/"
    );

    let unicode = "ação🚀 ".repeat(400);
    let chunks = chunk_source_text(&unicode, 1200, 150);
    assert!(chunks.len() >= 2);
    for c in &chunks {
        assert!(!c.is_empty());
        assert!(c.chars().count() <= 1200);
    }
}
