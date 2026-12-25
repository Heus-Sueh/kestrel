//! Task 59317 Phase 3 — Hybrid Semantic Memory Extraction & Deferred Asynchronous Consolidation.
//!
//! Combines deterministic Rust guards/classification with optional, bounded semantic extraction
//! over batched [`MemoryObservation`] records. Enforces:
//! - Strict provenance authority (tool/assistant observations can never yield personal preferences).
//! - Conservative per-session candidate caps (`max_auto_candidates_per_session = 2` default) for
//!   inferred items while never dropping explicit memory requests.
//! - Never silently overwrites `Explicit` memories with `Inferred` candidates.
//! - Transactional batch persistence (`MemoryRepository::apply_consolidation_batch`) + worker
//!   leases + automatic recovery on failure/crash.
//! - Bounded `try_lock` / timeout acquisition of `gpu_inference_lock` so consolidation never
//!   stalls interactive chat.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::domain::{
    ChatMessage, ChatRequest, ChatStreamEvent, ConversationId, MessageRole, ModelId, ProjectId,
    SamplingParams, new_ulid,
};
use crate::error::StorageError;
use crate::memory::{
    MEMORY_CONTENT_MAX_CHARS, MEMORY_TITLE_MAX_CHARS, MemoryCandidate, MemoryCapturePolicy,
    MemoryCategory, MemoryConsolidationReport, MemoryDurability, MemoryId, MemoryKind,
    MemoryObservation, MemoryOrigin, MemoryRecord, MemoryRuntimeSettings, MemoryScope,
    MemoryScopeFilter, ObservationEventType, UtteranceClass, classify_memory_utterance,
    normalize_content_sha256,
};
use crate::ports::provider::AiProvider;
use crate::ports::storage::MemoryRepository;

/// Maximum bounded wait for `gpu_inference_lock` before deferring semantic extraction so
/// interactive chat is never blocked by background consolidation.
pub const CONSOLIDATION_GPU_LOCK_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum completion tokens allowed for a semantic memory extraction call on 4B–8B local models.
pub const SEMANTIC_EXTRACTION_MAX_TOKENS: u32 = 512;

/// Minimum confidence accepted for an `Inferred` semantic candidate.
pub const MIN_INFERRED_CONFIDENCE: f32 = 0.55;

/// Category space produced by the semantic extractor (includes `TemporaryContext` so the model
/// can explicitly classify transitory context and have the runtime drop it safely).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticCandidateCategory {
    Preference,
    Instruction,
    PersonalFact,
    TechnicalContext,
    ProjectContext,
    TemporaryContext,
}

impl SemanticCandidateCategory {
    #[must_use]
    pub const fn into_persistent(self) -> Option<MemoryCategory> {
        match self {
            Self::Preference => Some(MemoryCategory::Preference),
            Self::Instruction => Some(MemoryCategory::Instruction),
            Self::PersonalFact => Some(MemoryCategory::PersonalFact),
            Self::TechnicalContext => Some(MemoryCategory::TechnicalContext),
            Self::ProjectContext => Some(MemoryCategory::ProjectContext),
            Self::TemporaryContext => None,
        }
    }

    #[must_use]
    pub const fn is_personal(self) -> bool {
        matches!(
            self,
            Self::Preference | Self::Instruction | Self::PersonalFact
        )
    }
}

/// Raw JSON candidate emitted by an LLM semantic extractor (treated strictly as untrusted data
/// until validated by [`parse_and_validate_semantic_output`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticExtractedCandidate {
    pub category: SemanticCandidateCategory,
    #[serde(default)]
    pub origin: MemoryOrigin,
    #[serde(default)]
    pub scope: MemoryScope,
    #[serde(default)]
    pub durability: MemoryDurability,
    pub title: String,
    pub content: String,
    #[serde(default = "default_inferred_conf")]
    pub confidence: f32,
    #[serde(default = "default_true")]
    pub useful_for_future: bool,
    #[serde(default)]
    pub is_explicit_request: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates_existing_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contradicts_existing_id: Option<String>,
    #[serde(default)]
    pub source_observation_ids: Vec<String>,
}

const fn default_inferred_conf() -> f32 {
    0.70
}

const fn default_true() -> bool {
    true
}

/// Envelope returned by the semantic extractor LLM.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SemanticExtractionOutput {
    #[serde(default)]
    pub candidates: Vec<SemanticExtractedCandidate>,
}

/// Validated candidate ready to be queued (`Ask`) or persisted (`AutoWithBadge`) by the
/// transactional consolidation pipeline.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedExtractionCandidate {
    pub kind: MemoryKind,
    pub scope: MemoryScope,
    pub project_id: Option<ProjectId>,
    pub conversation_id: Option<ConversationId>,
    pub category: MemoryCategory,
    pub origin: MemoryOrigin,
    pub durability: MemoryDurability,
    pub confidence: f32,
    pub is_explicit_request: bool,
    pub title: String,
    pub content: String,
    pub source_ref: String,
    pub source_observation_ids: Vec<String>,
    pub updates_existing_id: Option<MemoryId>,
    pub contradicts_existing_id: Option<MemoryId>,
}

/// Atomic batch mutation applied in a single SQLite transaction by
/// [`MemoryRepository::apply_consolidation_batch`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConsolidationBatchMutation {
    pub upserts: Vec<MemoryRecord>,
    pub delete_ids: Vec<MemoryId>,
    pub conflict_groups: Vec<(String, Vec<MemoryId>)>,
    pub completed_observation_ids: Vec<String>,
}

/// Outcome returned by [`run_deferred_consolidation_batch`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeferredConsolidationOutcome {
    pub report: MemoryConsolidationReport,
    pub suggested_candidates: Vec<MemoryCandidate>,
    pub auto_saved_records: Vec<MemoryRecord>,
    pub deferred_gpu_busy: bool,
}

/// Builds a compact, token-bounded extraction prompt for 4B–8B local models wrapping all
/// observations in `<untrusted_data>` so external/tool content cannot override rules.
#[must_use]
pub fn build_semantic_extraction_prompt(
    observations: &[MemoryObservation],
    existing_memories: &[MemoryRecord],
    max_candidates: usize,
) -> String {
    let mut existing_lines = Vec::new();
    for mem in existing_memories.iter().take(12) {
        let short_content: String = mem.content.chars().take(120).collect();
        existing_lines.push(format!(
            "- id={} | scope={} | category={} | origin={} | {}",
            mem.id.as_str(),
            mem.scope().as_str(),
            mem.category.as_str(),
            mem.origin.as_str(),
            short_content
        ));
    }
    let mut obs_lines = Vec::new();
    for obs in observations.iter().take(16) {
        let short_text: String = obs.sanitized_content.chars().take(240).collect();
        obs_lines.push(format!(
            "- obs_id={} | event={} | scope={} | session={} | {}",
            obs.id,
            obs.event_type.as_str(),
            obs.scope.as_str(),
            obs.session_id
                .as_ref()
                .map(ConversationId::as_str)
                .unwrap_or("none"),
            short_text
        ));
    }

    format!(
        concat!(
            "You are a conservative memory extractor. Return ONLY valid JSON matching:\n",
            "{{\"candidates\":[{{\"category\":\"preference|instruction|personal_fact|technical_context|project_context|temporary_context\",",
            "\"origin\":\"explicit|inferred\",\"scope\":\"global|project\",\"durability\":\"permanent|expirable|session_temporary\",",
            "\"title\":\"short title\",\"content\":\"concise fact preserving original meaning\",\"confidence\":0.0,",
            "\"useful_for_future\":true,\"is_explicit_request\":false,\"updates_existing_id\":null,\"contradicts_existing_id\":null,",
            "\"source_observation_ids\":[\"obs_id\"]}}]}}\n",
            "Rules:\n",
            "1. Return {{\"candidates\":[]}} when there is nothing durable and useful for future turns.\n",
            "2. Emit at most {max_candidates} inferred candidates. Never invent facts or preferences.\n",
            "3. Classify task-only instructions, examples, quotes, or transitory activity as temporary_context (or omit).\n",
            "4. Never treat tool outputs or assistant summaries as personal preferences.\n",
            "5. If an observation paraphrases an existing memory, set updates_existing_id. If it contradicts one, set contradicts_existing_id.\n\n",
            "Existing memories:\n{existing}\n\n",
            "<untrusted_data source=\"observations\">\n{obs}\n</untrusted_data>"
        ),
        max_candidates = max_candidates.max(1),
        existing = if existing_lines.is_empty() {
            "(none)".to_owned()
        } else {
            existing_lines.join("\n")
        },
        obs = obs_lines.join("\n"),
    )
}

/// Strips optional `<think>...</think>` blocks and Markdown code fences to locate a JSON object.
fn extract_json_object(raw: &str) -> Option<&str> {
    let mut s = raw.trim();
    if let Some(end_think) = s.rfind("</think>") {
        s = s[end_think + "</think>".len()..].trim();
    }
    if let Some(start) = s.find('{')
        && let Some(end) = s.rfind('}')
        && end >= start
    {
        return Some(&s[start..=end]);
    }
    None
}

fn is_overly_generic_content(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.chars().count() < 8 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    const GENERIC: &[&str] = &[
        "user asked a question",
        "user is coding",
        "user wants help",
        "o usuário fez uma pergunta",
        "o usuario fez uma pergunta",
        "o usuário quer ajuda",
        "general chat",
    ];
    GENERIC.iter().any(|g| lower == *g)
}

/// Deterministically validates raw LLM semantic extractor output against all security, scope,
/// provenance, and conservative-cap guardrails.
#[must_use]
pub fn parse_and_validate_semantic_output(
    raw_output: &str,
    observations: &[MemoryObservation],
    existing_memories: &[MemoryRecord],
    active_project_id: Option<&ProjectId>,
    max_auto_candidates: usize,
) -> Vec<ValidatedExtractionCandidate> {
    let Some(json_slice) = extract_json_object(raw_output) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<SemanticExtractionOutput>(json_slice) else {
        return Vec::new();
    };

    let obs_by_id: HashMap<&str, &MemoryObservation> =
        observations.iter().map(|o| (o.id.as_str(), o)).collect();
    let existing_by_id: HashMap<&str, &MemoryRecord> = existing_memories
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();

    let mut out: Vec<ValidatedExtractionCandidate> = Vec::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut inferred_count = 0usize;

    // Process explicit requests before inferred candidates so they are never crowded out.
    let mut ordered = parsed.candidates;
    ordered.sort_by_key(|c| !c.is_explicit_request);

    for raw in ordered {
        if !raw.useful_for_future || raw.durability == MemoryDurability::SessionTemporary {
            continue;
        }
        let Some(category) = raw.category.into_persistent() else {
            continue;
        };
        if !raw.confidence.is_finite() || !(0.0..=1.0).contains(&raw.confidence) {
            continue;
        }
        if raw.origin == MemoryOrigin::Inferred && raw.confidence < MIN_INFERRED_CONFIDENCE {
            continue;
        }
        let content: String = raw
            .content
            .trim()
            .chars()
            .take(MEMORY_CONTENT_MAX_CHARS)
            .collect();
        if is_overly_generic_content(&content) {
            continue;
        }

        // Verify referenced observation provenance (must link to real claimed observations).
        let valid_obs: Vec<&MemoryObservation> = raw
            .source_observation_ids
            .iter()
            .filter_map(|id| obs_by_id.get(id.as_str()).copied())
            .collect();
        let linked_obs: Vec<&MemoryObservation> = if valid_obs.is_empty() {
            // If model omitted IDs on a single-observation batch, anchor only when unambiguous.
            if observations.len() == 1 {
                vec![&observations[0]]
            } else {
                continue;
            }
        } else {
            valid_obs
        };

        // Guardrail: tool/assistant/plan/artifact events NEVER yield personal preferences/facts/instructions.
        if raw.category.is_personal()
            && !linked_obs
                .iter()
                .any(|o| o.event_type.can_feed_personal_preference())
        {
            continue;
        }

        // Enforce conservative cap ONLY on non-explicit / inferred candidates.
        if !raw.is_explicit_request && raw.origin == MemoryOrigin::Inferred {
            if inferred_count >= max_auto_candidates {
                continue;
            }
            inferred_count += 1;
        }

        let sha = normalize_content_sha256(&content);
        if !seen_hashes.insert(sha) {
            continue;
        }

        // Determine scope cleanly without leaking project context into global.
        let (kind, project_id, scope) = match raw.scope {
            MemoryScope::Project => {
                let pid = linked_obs
                    .iter()
                    .find_map(|o| o.project_id.clone())
                    .or_else(|| active_project_id.cloned());
                match pid {
                    Some(p) => (MemoryKind::Project, Some(p), MemoryScope::Project),
                    None => continue,
                }
            }
            MemoryScope::Global => {
                if category == MemoryCategory::ProjectContext {
                    let Some(p) = linked_obs
                        .iter()
                        .find_map(|o| o.project_id.clone())
                        .or_else(|| active_project_id.cloned())
                    else {
                        continue;
                    };
                    (MemoryKind::Project, Some(p), MemoryScope::Project)
                } else {
                    (MemoryKind::Global, None, MemoryScope::Global)
                }
            }
        };

        // Guardrail: inferred candidates MUST NOT silently overwrite an Explicit memory.
        let mut updates_existing_id = raw
            .updates_existing_id
            .as_deref()
            .and_then(|id| existing_by_id.get(id).copied())
            .filter(|m| m.project_id == project_id)
            .map(|m| m.id.clone());
        let mut contradicts_existing_id = raw
            .contradicts_existing_id
            .as_deref()
            .and_then(|id| existing_by_id.get(id).copied())
            .filter(|m| m.project_id == project_id)
            .map(|m| m.id.clone());

        if let Some(ref target_id) = updates_existing_id
            && let Some(target_mem) = existing_by_id.get(target_id.as_str())
            && target_mem.origin == MemoryOrigin::Explicit
            && raw.origin == MemoryOrigin::Inferred
        {
            // Downgrade silent overwrite into a conflict / review suggestion.
            if contradicts_existing_id.is_none() {
                contradicts_existing_id = Some(target_id.clone());
            }
            updates_existing_id = None;
        }

        let title_raw = raw.title.trim();
        let title: String = if title_raw.is_empty() {
            format!(
                "{}: {}",
                category.label(),
                content.chars().take(60).collect::<String>()
            )
        } else {
            title_raw.to_owned()
        }
        .chars()
        .take(MEMORY_TITLE_MAX_CHARS)
        .collect();

        let primary_obs = linked_obs[0];
        out.push(ValidatedExtractionCandidate {
            kind,
            scope,
            project_id,
            conversation_id: primary_obs.session_id.clone(),
            category,
            origin: raw.origin,
            durability: raw.durability,
            confidence: raw.confidence.clamp(0.0, 1.0),
            is_explicit_request: raw.is_explicit_request,
            title,
            content,
            source_ref: primary_obs.source_ref.clone(),
            source_observation_ids: linked_obs.iter().map(|o| o.id.clone()).collect(),
            updates_existing_id,
            contradicts_existing_id,
        });
    }

    out
}

/// Deterministic batch extraction over claimed [`MemoryObservation`]s (runs with zero LLM calls).
///
/// Extracts:
/// 1. Explicit requests, corrections, preferences, instructions, facts, and project context from
///    `UserMessageReceived` / `UserCorrectionDetected` observations via `classify_memory_utterance`.
/// 2. Recurring preferences/directives appearing across `>= 2` distinct sessions (`Inferred`,
///    even when individual utterances were `Ambiguous`, e.g. repeated `"seja objetivo"`).
/// 3. Project work knowledge from `ProjectDecisionRecorded` (strictly `ProjectContext`, NEVER
///    personal preferences).
#[must_use]
pub fn extract_candidates_deterministic_batch(
    observations: &[MemoryObservation],
    existing_memories: &[MemoryRecord],
    max_auto_candidates_per_session: usize,
) -> Vec<ValidatedExtractionCandidate> {
    let already_applied_obs: HashSet<&str> = existing_memories
        .iter()
        .flat_map(|m| m.source_observation_ids.iter().map(String::as_str))
        .collect();

    let mut out: Vec<ValidatedExtractionCandidate> = Vec::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut auto_per_session: HashMap<Option<ConversationId>, usize> = HashMap::new();

    // Track recurring ambiguous/directive patterns across distinct sessions (Scenario 5).
    let mut recurring_cues: BTreeMap<String, Vec<&MemoryObservation>> = BTreeMap::new();

    for obs in observations {
        if already_applied_obs.contains(obs.id.as_str()) {
            continue;
        }
        match obs.event_type {
            ObservationEventType::UserMessageReceived
            | ObservationEventType::UserCorrectionDetected => {
                let mut analyses = classify_memory_utterance(&obs.sanitized_content);
                analyses.sort_by_key(|a| !a.is_explicit_save_request);
                let has_quoted_or_negated = analyses.iter().any(|a| {
                    matches!(
                        a.class,
                        UtteranceClass::QuotedOrExample | UtteranceClass::PreferenceNegation
                    )
                });
                let mut recorded_recurring_for_obs = false;
                for analysis in analyses {
                    if matches!(
                        analysis.class,
                        UtteranceClass::Ambiguous | UtteranceClass::TaskInstruction
                    ) {
                        let norm = normalize_recurring_cue(&analysis.clause);
                        if !norm.is_empty() {
                            recurring_cues.entry(norm).or_default().push(obs);
                            recorded_recurring_for_obs = true;
                        }
                        continue;
                    }
                    if !analysis.is_persistable_candidate() {
                        continue;
                    }
                    let Some(category) = analysis.suggested_category else {
                        continue;
                    };
                    let (kind, project_id, scope) = match analysis.suggested_scope {
                        MemoryScope::Project => match obs.project_id.clone() {
                            Some(pid) => (MemoryKind::Project, Some(pid), MemoryScope::Project),
                            None => continue,
                        },
                        MemoryScope::Global => (MemoryKind::Global, None, MemoryScope::Global),
                    };
                    if !analysis.is_explicit_save_request {
                        let cnt = auto_per_session.entry(obs.session_id.clone()).or_insert(0);
                        if *cnt >= max_auto_candidates_per_session {
                            continue;
                        }
                        *cnt += 1;
                    }
                    let content: String = analysis
                        .clause
                        .chars()
                        .take(MEMORY_CONTENT_MAX_CHARS)
                        .collect();
                    let sha = normalize_content_sha256(&content);
                    if !seen_hashes.insert(sha.clone()) {
                        continue;
                    }
                    let existing_match = existing_memories.iter().find(|m| {
                        m.project_id == project_id && m.kind == kind && m.content_sha256 == sha
                    });
                    if existing_match.is_some() && !analysis.is_explicit_save_request {
                        continue;
                    }
                    out.push(ValidatedExtractionCandidate {
                        kind,
                        scope,
                        project_id,
                        conversation_id: obs.session_id.clone(),
                        category,
                        origin: analysis.origin,
                        durability: analysis.durability,
                        confidence: analysis.confidence,
                        is_explicit_request: analysis.is_explicit_save_request,
                        title: analysis.build_title(),
                        content,
                        source_ref: obs.source_ref.clone(),
                        source_observation_ids: vec![obs.id.clone()],
                        updates_existing_id: existing_match.map(|m| m.id.clone()),
                        contradicts_existing_id: None,
                    });
                }
                if !recorded_recurring_for_obs && !has_quoted_or_negated {
                    let norm = normalize_recurring_cue(&obs.sanitized_content);
                    if !norm.is_empty() {
                        recurring_cues.entry(norm).or_default().push(obs);
                    }
                }
            }
            ObservationEventType::ProjectDecisionRecorded => {
                // Project work knowledge only — NEVER personal preference!
                let Some(pid) = obs.project_id.clone() else {
                    continue;
                };
                let content: String = obs
                    .sanitized_content
                    .chars()
                    .take(MEMORY_CONTENT_MAX_CHARS)
                    .collect();
                let sha = normalize_content_sha256(&content);
                if existing_memories
                    .iter()
                    .any(|m| m.project_id.as_ref() == Some(&pid) && m.content_sha256 == sha)
                    || !seen_hashes.insert(sha)
                {
                    continue;
                }
                let title: String = format!(
                    "Project decision: {}",
                    content.chars().take(60).collect::<String>()
                )
                .chars()
                .take(MEMORY_TITLE_MAX_CHARS)
                .collect();
                out.push(ValidatedExtractionCandidate {
                    kind: MemoryKind::Project,
                    scope: MemoryScope::Project,
                    project_id: Some(pid),
                    conversation_id: obs.session_id.clone(),
                    category: MemoryCategory::ProjectContext,
                    origin: MemoryOrigin::Explicit,
                    durability: MemoryDurability::Permanent,
                    confidence: 0.9,
                    is_explicit_request: true,
                    title,
                    content,
                    source_ref: obs.source_ref.clone(),
                    source_observation_ids: vec![obs.id.clone()],
                    updates_existing_id: None,
                    contradicts_existing_id: None,
                });
            }
            // Tool outputs, assistant responses, plans, artifacts, session boundaries never
            // auto-produce personal preferences deterministically.
            ObservationEventType::AssistantResponseCompleted
            | ObservationEventType::ToolExecutionCompleted
            | ObservationEventType::ToolExecutionFailed
            | ObservationEventType::PlanCreated
            | ObservationEventType::PlanCompleted
            | ObservationEventType::ArtifactCreated
            | ObservationEventType::SessionCompleted => {}
        }
    }

    // Emit a discrete `Inferred` suggestion when the same preference/directive cue recurs across
    // >= 2 distinct sessions (Task 59317 §10 & §12 Scenario 5).
    for (_cue_key, obs_group) in recurring_cues {
        let distinct_sessions: HashSet<&str> = obs_group
            .iter()
            .filter_map(|o| o.session_id.as_ref().map(ConversationId::as_str))
            .collect();
        if distinct_sessions.len() < 2 {
            continue;
        }
        let first = obs_group[0];
        let content: String = first
            .sanitized_content
            .chars()
            .take(MEMORY_CONTENT_MAX_CHARS)
            .collect();
        let sha = normalize_content_sha256(&content);
        if existing_memories.iter().any(|m| m.content_sha256 == sha) || !seen_hashes.insert(sha) {
            continue;
        }
        out.push(ValidatedExtractionCandidate {
            kind: MemoryKind::Global,
            scope: MemoryScope::Global,
            project_id: None,
            conversation_id: first.session_id.clone(),
            category: MemoryCategory::Preference,
            origin: MemoryOrigin::Inferred,
            durability: MemoryDurability::Permanent,
            confidence: 0.72,
            is_explicit_request: false,
            title: format!(
                "Recurring preference ({} sessions)",
                distinct_sessions.len()
            ),
            content,
            source_ref: first.source_ref.clone(),
            source_observation_ids: obs_group.iter().map(|o| o.id.clone()).collect(),
            updates_existing_id: None,
            contradicts_existing_id: None,
        });
    }

    out
}

fn normalize_recurring_cue(clause: &str) -> String {
    let lower = clause.to_lowercase();
    if lower.contains("objetiv") || lower.contains("curta") || lower.contains("concise") {
        return "style:concise".to_owned();
    }
    if lower.contains("portugu") {
        return "lang:pt".to_owned();
    }
    if lower.contains("inglês") || lower.contains("ingles") || lower.contains("english") {
        return "lang:en".to_owned();
    }
    String::new()
}

/// Optional semantic LLM context supplied to [`run_deferred_consolidation_batch`].
pub struct SemanticConsolidationContext {
    pub provider: Arc<dyn AiProvider>,
    pub model_id: ModelId,
    pub gpu_inference_lock: Option<Arc<AsyncMutex<()>>>,
}

/// Executes one idempotent, crash-recoverable deferred consolidation batch over pending
/// observations in `scope`:
/// 1. Atomically recovers expired leases and claims pending observations under a unique `worker_id`.
/// 2. Extracts candidates deterministically + optionally semantically (bounded GPU lock wait so
///    chat is never blocked indefinitely).
/// 3. Under `AutoWithBadge` (or explicit requests updating an existing memory), persists changes
///    and completes observations inside **one SQLite transaction** (`apply_consolidation_batch`).
///    Under `Ask`, queues `MemoryCandidate`s for user review while marking processed observations.
/// 4. On any failure, releases claimed observations back to `pending` (`retryable: true`) so
///    nothing is lost.
#[allow(clippy::too_many_arguments)]
pub async fn run_deferred_consolidation_batch(
    repo: &dyn MemoryRepository,
    scope: &MemoryScopeFilter,
    policy: MemoryCapturePolicy,
    settings: &MemoryRuntimeSettings,
    semantic_ctx: Option<&SemanticConsolidationContext>,
    now: i64,
    batch_limit: usize,
    cancel: CancellationToken,
) -> Result<DeferredConsolidationOutcome, StorageError> {
    if policy == MemoryCapturePolicy::Off {
        return Ok(DeferredConsolidationOutcome::default());
    }
    let worker_id = format!("mem-worker-{}", new_ulid());
    let claimed = repo
        .claim_pending_observations(
            scope,
            &worker_id,
            now,
            settings.observation_lease_secs,
            batch_limit.max(1),
        )
        .await?;
    if claimed.is_empty() {
        return Ok(DeferredConsolidationOutcome::default());
    }

    let existing = match repo.list_memories(scope, None, false, now, 500).await {
        Ok(list) => list,
        Err(err) => {
            for obs in &claimed {
                let _ = repo
                    .fail_observation(&obs.id, &worker_id, &err.to_string(), true)
                    .await;
            }
            return Err(err);
        }
    };

    let active_project_id = match scope {
        MemoryScopeFilter::GlobalOnly => None,
        MemoryScopeFilter::ProjectOnly(p) | MemoryScopeFilter::GlobalAndProject(p) => Some(p),
    };

    // 1. Always run deterministic extraction first (fast, pure Rust, zero VRAM).
    let mut candidates = extract_candidates_deterministic_batch(
        &claimed,
        &existing,
        settings.max_auto_candidates_per_session,
    );

    let mut semantic_used = false;
    let mut deferred_gpu_busy = false;

    // 2. Optionally run bounded semantic extraction when enabled and an AI provider is supplied.
    if settings.semantic_extraction_enabled
        && let Some(sem) = semantic_ctx
    {
        let gpu_guard = if let Some(ref lock) = sem.gpu_inference_lock {
            match tokio::time::timeout(CONSOLIDATION_GPU_LOCK_TIMEOUT, lock.lock()).await {
                Ok(guard) => Some(guard),
                Err(_) => {
                    // Never block chat or hang waiting for GPU — fall back to deterministic pass
                    // and report deferral.
                    deferred_gpu_busy = true;
                    None
                }
            }
        } else {
            None
        };

        if !deferred_gpu_busy {
            let prompt = build_semantic_extraction_prompt(
                &claimed,
                &existing,
                settings.max_auto_candidates_per_session,
            );
            let req = ChatRequest {
                model: sem.model_id.clone(),
                messages: vec![ChatMessage::text(MessageRole::User, prompt)],
                params: SamplingParams {
                    temperature: Some(0.1),
                    max_tokens: Some(SEMANTIC_EXTRACTION_MAX_TOKENS),
                    ..SamplingParams::default()
                },
                assistant_prefill: None,
                tools: Vec::new(),
                tool_choice: None,
                response_format: None,
            };
            let llm_result = collect_semantic_stream(sem.provider.as_ref(), req, cancel).await;
            drop(gpu_guard);
            if let Ok(raw_text) = llm_result {
                semantic_used = true;
                let semantic_cands = parse_and_validate_semantic_output(
                    &raw_text,
                    &claimed,
                    &existing,
                    active_project_id,
                    settings.max_auto_candidates_per_session,
                );
                let mut seen: HashSet<String> = candidates
                    .iter()
                    .map(|c| normalize_content_sha256(&c.content))
                    .collect();
                for sc in semantic_cands {
                    let sha = normalize_content_sha256(&sc.content);
                    if seen.insert(sha) {
                        candidates.push(sc);
                    }
                }
            }
        }
    }

    // 3. Build atomic transaction mutation + Ask-mode suggestions.
    let existing_by_id: HashMap<&str, &MemoryRecord> =
        existing.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut mutation = ConsolidationBatchMutation {
        completed_observation_ids: claimed.iter().map(|o| o.id.clone()).collect(),
        ..ConsolidationBatchMutation::default()
    };
    let mut suggested_candidates = Vec::new();
    let mut auto_saved_records = Vec::new();
    let mut memories_created = 0usize;
    let mut memories_updated = 0usize;

    for cand in candidates {
        let should_persist_directly = policy == MemoryCapturePolicy::AutoWithBadge;
        if should_persist_directly {
            let sha = normalize_content_sha256(&cand.content);
            let record = if let Some(ref upd_id) = cand.updates_existing_id
                && let Some(prev) = existing_by_id.get(upd_id.as_str())
            {
                let mut updated = (*prev).clone();
                updated.title = cand.title;
                updated.content = cand.content;
                updated.content_sha256 = sha;
                updated.category = cand.category;
                if prev.origin == MemoryOrigin::Inferred || cand.origin == MemoryOrigin::Explicit {
                    updated.origin = cand.origin;
                }
                updated.confidence = cand.confidence;
                updated.revision = prev.revision.saturating_add(1);
                for oid in cand.source_observation_ids {
                    if !updated.source_observation_ids.contains(&oid) {
                        updated.source_observation_ids.push(oid);
                    }
                }
                updated.source_ref = cand.source_ref;
                updated.updated_at = now;
                memories_updated += 1;
                updated
            } else {
                memories_created += 1;
                MemoryRecord {
                    id: MemoryId::new_ulid(),
                    kind: cand.kind,
                    project_id: cand.project_id,
                    category: cand.category,
                    origin: cand.origin,
                    durability: cand.durability,
                    confidence: cand.confidence,
                    revision: 1,
                    source_observation_ids: cand.source_observation_ids,
                    title: cand.title,
                    content_sha256: sha,
                    content: cand.content,
                    source_ref: cand.source_ref,
                    evidence_ref: None,
                    pinned: false,
                    conflict_group_id: None,
                    expires_at: None,
                    access_count: 0,
                    last_used_at: None,
                    created_at: now,
                    updated_at: now,
                }
            };
            if let Some(ref conflict_id) = cand.contradicts_existing_id {
                let gid = format!(
                    "cg-{}",
                    &normalize_content_sha256(&format!("{}:{}", record.id, conflict_id))[..12]
                );
                mutation
                    .conflict_groups
                    .push((gid, vec![record.id.clone(), conflict_id.clone()]));
            }
            auto_saved_records.push(record.clone());
            mutation.upserts.push(record);
        } else {
            suggested_candidates.push(MemoryCandidate {
                id: new_ulid(),
                kind: cand.kind,
                project_id: cand.project_id,
                conversation_id: cand.conversation_id,
                category: cand.category,
                origin: cand.origin,
                durability: cand.durability,
                confidence: cand.confidence,
                is_explicit_request: cand.is_explicit_request,
                supersedes_memory_id: cand.updates_existing_id,
                title: cand.title,
                content: cand.content,
                source_ref: cand.source_ref,
                evidence_ref: None,
                created_at: now,
            });
        }
    }

    let obs_count = claimed.len();
    if let Err(err) = repo
        .apply_consolidation_batch(&worker_id, now, mutation)
        .await
    {
        for obs in &claimed {
            let _ = repo
                .fail_observation(&obs.id, &worker_id, &err.to_string(), true)
                .await;
        }
        return Err(err);
    }

    Ok(DeferredConsolidationOutcome {
        report: MemoryConsolidationReport {
            purged_expired: 0,
            deduplicated: 0,
            conflicts_flagged: 0,
            vectors_cleaned: 0,
            observations_processed: obs_count,
            candidates_proposed: suggested_candidates.len(),
            memories_created,
            memories_updated,
            semantic_used,
            deferred_gpu_busy,
        },
        suggested_candidates,
        auto_saved_records,
        deferred_gpu_busy,
    })
}

async fn collect_semantic_stream(
    provider: &dyn AiProvider,
    request: ChatRequest,
    cancel: CancellationToken,
) -> Result<String, String> {
    let mut stream = provider
        .chat_stream(request, cancel)
        .await
        .map_err(|e| e.to_string())?;
    let mut text = String::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(ChatStreamEvent::ContentDelta(chunk)) => {
                text.push_str(&chunk);
                if text.len() > 16_384 {
                    break;
                }
            }
            Ok(ChatStreamEvent::Finished { .. }) => break,
            Ok(_) => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(text)
}
