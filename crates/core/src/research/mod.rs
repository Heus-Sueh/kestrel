//! `M14 — Deep Research Agent`: domain types, deterministic quote-grounded verification,
//! contradiction detection, and structured report builders.

pub mod pipeline;
pub mod types;
pub mod verify;

pub use pipeline::{
    DeepResearchDeps, DeepResearchRequest, DeepResearchRunner, SessionUpdateHook,
    export_research_report,
};

pub use types::{
    CandidateClaim, ClaimCitation, ClaimVerificationStatus, ConfidenceLevel, ResearchBudget,
    ResearchBudgetUsed, ResearchClaimId, ResearchClaimRecord, ResearchExportFormat, ResearchReport,
    ResearchSessionId, ResearchSessionRecord, ResearchSessionStatus, ResearchSourceId,
    ResearchSourceRecord, ResearchStage, ResearchSummary, RetrievalMode,
};
pub use verify::{
    CLAIM_CLUSTER_JACCARD_THRESHOLD, DEFAULT_RESEARCH_CHUNK_CHARS,
    DEFAULT_RESEARCH_CHUNK_OVERLAP_CHARS, canonicalize_url_key, chunk_source_text, compute_summary,
    locate_quote_span, normalize_for_match, render_research_json, render_research_markdown,
    verify_and_cluster_claims,
};
