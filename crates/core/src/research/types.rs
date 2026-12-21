//! Domain types for `M14 — Deep Research Agent`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::domain::{BackgroundJobId, ConversationId, ModelId, ProjectId, ProviderId, new_ulid};
use crate::error::StorageError;
use crate::resources::ArtifactVersionId;

/// Unique identifier for a persisted Deep Research session (ULID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResearchSessionId(pub String);

impl ResearchSessionId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResearchSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Unique identifier for a fetched web source inside a research session (ULID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResearchSourceId(pub String);

impl ResearchSourceId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResearchSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Unique identifier for a verified/flagged research claim (ULID).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResearchClaimId(pub String);

impl ResearchClaimId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn new_ulid() -> Self {
        Self(new_ulid())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ResearchClaimId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Ordered stages of the 8-stage Deep Research pipeline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchStage {
    #[default]
    Decompose,
    Search,
    Fetch,
    Index,
    ExtractClaims,
    VerifyClaims,
    Synthesize,
    PersistArtifacts,
}

impl ResearchStage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decompose => "decompose",
            Self::Search => "search",
            Self::Fetch => "fetch",
            Self::Index => "index",
            Self::ExtractClaims => "extract_claims",
            Self::VerifyClaims => "verify_claims",
            Self::Synthesize => "synthesize",
            Self::PersistArtifacts => "persist_artifacts",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Decompose => "Planning queries",
            Self::Search => "Searching web",
            Self::Fetch => "Reading sources",
            Self::Index => "Indexing evidence",
            Self::ExtractClaims => "Extracting claims",
            Self::VerifyClaims => "Verifying citations",
            Self::Synthesize => "Writing report",
            Self::PersistArtifacts => "Saving report",
        }
    }

    #[must_use]
    pub const fn progress_fraction(self) -> f32 {
        match self {
            Self::Decompose => 0.10,
            Self::Search => 0.25,
            Self::Fetch => 0.45,
            Self::Index => 0.60,
            Self::ExtractClaims => 0.72,
            Self::VerifyClaims => 0.82,
            Self::Synthesize => 0.92,
            Self::PersistArtifacts => 1.0,
        }
    }
}

impl FromStr for ResearchStage {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "decompose" => Ok(Self::Decompose),
            "search" => Ok(Self::Search),
            "fetch" => Ok(Self::Fetch),
            "index" => Ok(Self::Index),
            "extract_claims" => Ok(Self::ExtractClaims),
            "verify_claims" => Ok(Self::VerifyClaims),
            "synthesize" => Ok(Self::Synthesize),
            "persist_artifacts" => Ok(Self::PersistArtifacts),
            other => Err(StorageError::Database(format!(
                "unknown research stage '{other}'"
            ))),
        }
    }
}

/// Lifecycle status of a [`ResearchSessionRecord`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchSessionStatus {
    #[default]
    PendingApproval,
    Running,
    Completed,
    Cancelled,
    Failed,
}

impl ResearchSessionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingApproval => "pending_approval",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PendingApproval => "Waiting approval",
            Self::Running => "Researching",
            Self::Completed => "Completed",
            Self::Cancelled => "Cancelled",
            Self::Failed => "Failed",
        }
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::PendingApproval | Self::Running)
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

impl FromStr for ResearchSessionStatus {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending_approval" => Ok(Self::PendingApproval),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            other => Err(StorageError::Database(format!(
                "unknown research session status '{other}'"
            ))),
        }
    }
}

/// Deterministic verification outcome for a research claim.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimVerificationStatus {
    Supported,
    #[default]
    Unsupported,
    Contradicted,
}

impl ClaimVerificationStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Unsupported => "unsupported",
            Self::Contradicted => "contradicted",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Supported => "Supported",
            Self::Unsupported => "Unsupported",
            Self::Contradicted => "Contradicted",
        }
    }
}

impl FromStr for ClaimVerificationStatus {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "supported" => Ok(Self::Supported),
            "unsupported" => Ok(Self::Unsupported),
            "contradicted" => Ok(Self::Contradicted),
            other => Err(StorageError::Database(format!(
                "unknown claim verification status '{other}'"
            ))),
        }
    }
}

/// Conservative confidence rating derived strictly from deterministic evidence checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceLevel {
    High,
    Medium,
    #[default]
    Low,
}

impl ConfidenceLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low",
        }
    }
}

impl FromStr for ConfidenceLevel {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "high" => Ok(Self::High),
            "medium" => Ok(Self::Medium),
            "low" => Ok(Self::Low),
            other => Err(StorageError::Database(format!(
                "unknown confidence level '{other}'"
            ))),
        }
    }
}

/// Supported export formats for Deep Research reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchExportFormat {
    Markdown,
    Json,
    Pdf,
}

impl ResearchExportFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Json => "json",
            Self::Pdf => "pdf",
        }
    }

    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Json => "json",
            Self::Pdf => "pdf",
        }
    }

    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Markdown => "text/markdown",
            Self::Json => "application/json",
            Self::Pdf => "application/pdf",
        }
    }
}

impl FromStr for ResearchExportFormat {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "md" | "markdown" => Ok(Self::Markdown),
            "json" => Ok(Self::Json),
            "pdf" => Ok(Self::Pdf),
            other => Err(StorageError::InvalidConfig(format!(
                "unsupported research export format '{other}'"
            ))),
        }
    }
}

/// Retrieval mode actually used during indexing and claim extraction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalMode {
    Hybrid,
    #[default]
    Fts5Only,
}

impl RetrievalMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Fts5Only => "fts5_only",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hybrid => "Hybrid (FTS5 + Vector)",
            Self::Fts5Only => "FTS5 only",
        }
    }
}

impl FromStr for RetrievalMode {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "hybrid" => Ok(Self::Hybrid),
            "fts5_only" => Ok(Self::Fts5Only),
            other => Err(StorageError::Database(format!(
                "unknown retrieval mode '{other}'"
            ))),
        }
    }
}

/// Immutable per-run web & concurrency limits approved upfront by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchBudget {
    pub max_sub_queries: usize,
    pub max_searches: usize,
    pub max_pages: usize,
    pub max_concurrency_http: usize,
    #[serde(default)]
    pub allow_private_and_http: bool,
}

impl Default for ResearchBudget {
    fn default() -> Self {
        Self {
            max_sub_queries: 4,
            max_searches: 6,
            max_pages: 8,
            max_concurrency_http: 4,
            allow_private_and_http: false,
        }
    }
}

impl ResearchBudget {
    /// Clamps every numeric ceiling to its hard safety range.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            max_sub_queries: self.max_sub_queries.clamp(1, 8),
            max_searches: self.max_searches.clamp(1, 12),
            max_pages: self.max_pages.clamp(1, 20),
            max_concurrency_http: self.max_concurrency_http.clamp(1, 4),
            allow_private_and_http: self.allow_private_and_http,
        }
    }

    /// Production budget: clamped AND forces HTTPS-only / non-private target URLs.
    #[must_use]
    pub fn for_production(self) -> Self {
        let mut b = self.clamped();
        b.allow_private_and_http = false;
        b
    }

    /// Extends numeric limits safely without changing `allow_private_and_http`.
    #[must_use]
    pub fn extended_by(self, extra: &Self) -> Self {
        Self {
            max_sub_queries: self
                .max_sub_queries
                .saturating_add(extra.max_sub_queries)
                .clamp(1, 8),
            max_searches: self
                .max_searches
                .saturating_add(extra.max_searches)
                .clamp(1, 12),
            max_pages: self.max_pages.saturating_add(extra.max_pages).clamp(1, 20),
            max_concurrency_http: self.max_concurrency_http.clamp(1, 4),
            allow_private_and_http: self.allow_private_and_http,
        }
    }

    /// Human-readable budget description shown inside the upfront approval modal.
    #[must_use]
    pub fn summary_label(&self) -> String {
        format!(
            "Up to {} sub-queries, {} web searches, {} pages (read-only HTTPS, <= {} concurrent fetches)",
            self.max_sub_queries, self.max_searches, self.max_pages, self.max_concurrency_http
        )
    }
}

/// Cumulative budget counters persisted for safe resume without re-spending.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchBudgetUsed {
    pub sub_queries: usize,
    pub searches: usize,
    pub pages: usize,
}

/// Persisted web source fetched during a research session (`research_sources`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchSourceRecord {
    pub id: ResearchSourceId,
    pub session_id: ResearchSessionId,
    pub url: String,
    pub final_url: String,
    pub title: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub content_sha256: String,
    #[serde(default)]
    pub extracted_text: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub claims_extracted: bool,
    pub fetched_at: i64,
}

/// Grounded quote citation linking a claim back to exact UTF-8 character offsets inside a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimCitation {
    pub source_id: ResearchSourceId,
    pub url: String,
    pub quote: String,
    pub char_start: usize,
    pub char_end: usize,
}

/// Unverified candidate claim emitted by the `ExtractClaims` LLM stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateClaim {
    pub claim_text: String,
    pub source_id: ResearchSourceId,
    pub quote: String,
}

/// Deterministically verified research claim (`research_claims`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchClaimRecord {
    pub id: ResearchClaimId,
    pub session_id: ResearchSessionId,
    pub claim_text: String,
    pub verification_status: ClaimVerificationStatus,
    pub confidence: ConfidenceLevel,
    #[serde(default)]
    pub citations: Vec<ClaimCitation>,
    #[serde(default)]
    pub contradicting_source_ids: Vec<ResearchSourceId>,
    #[serde(default)]
    pub notes: String,
    pub created_at: i64,
}

/// Compact summary counters persisted on `research_sessions.summary_json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchSummary {
    pub total_sources: usize,
    pub supported_claims: usize,
    pub high_confidence_claims: usize,
    pub medium_confidence_claims: usize,
    pub contradicted_claims: usize,
    pub unsupported_claims: usize,
}

/// Persisted Deep Research session record (`research_sessions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchSessionRecord {
    pub id: ResearchSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<BackgroundJobId>,
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub topic: String,
    pub status: ResearchSessionStatus,
    pub current_stage: ResearchStage,
    pub retrieval_mode: RetrievalMode,
    #[serde(default)]
    pub sub_queries: Vec<String>,
    #[serde(default)]
    pub executed_queries: Vec<String>,
    #[serde(default)]
    pub pending_urls: Vec<String>,
    pub budget: ResearchBudget,
    pub budget_used: ResearchBudgetUsed,
    #[serde(default)]
    pub report_markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_artifact_version_id: Option<ArtifactVersionId>,
    #[serde(default)]
    pub summary: ResearchSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
}

/// Full versioned research report returned by the pipeline and exported to MD/JSON/PDF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchReport {
    pub schema_version: u32,
    pub session: ResearchSessionRecord,
    pub narrative: String,
    pub sources: Vec<ResearchSourceRecord>,
    pub claims: Vec<ResearchClaimRecord>,
    pub markdown: String,
}

impl ResearchReport {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;
}
