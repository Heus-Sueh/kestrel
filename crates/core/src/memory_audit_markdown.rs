//! Phase 4 (`Task 59317 §6 & §8`): Semantic/Entity Deduplication, Actionable Auditing,
//! and Editable Markdown Projection (SQLite canonical; explicit validated import).
//!
//! ### Architectural Decision — Markdown vs. SQLite
//! - **SQLite (`memories`, `decision_history`, `memories_fts`, `decision_history_fts`,
//!   `memory_observations`) is the single canonical transactional store.**
//! - **Markdown (`<data_dir>/memory/profile/*.md` and `<data_dir>/memory/projects/<slug>/*.md`)
//!   is an editable, versionable derived projection.**
//! - There is **NO silent bidirectional sync**: export and import are explicit actions.
//! - Import validates every entry with [`validate_memory_record`], compares `revision` and
//!   `sha256` against SQLite to surface external/concurrent edits as explicit conflicts, and
//!   never silently overwrites unless the caller opts in (`overwrite_conflicts = true`).
//! - Auditing is strictly read-only and **never** deletes memories automatically.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::ProjectId;
use crate::memory::{
    DecisionRecord, MemoryCategory, MemoryConsolidationPlan, MemoryDurability, MemoryId,
    MemoryKind, MemoryOrigin, MemoryRecord, conflict_pair_key, normalize_content_sha256,
    validate_memory_record,
};
use crate::state_store::EvidenceRef;

/// Default staleness threshold for unpinned, unused memories (90 days in seconds).
pub const DEFAULT_STALE_MEMORY_SECS: i64 = 90 * 24 * 60 * 60;

/// Conservative embedding cosine threshold required (alongside entity compatibility) to consider
/// two memories equivalent paraphrases.
pub const PARAPHRASE_COSINE_THRESHOLD: f32 = 0.90;

/// Extracted normalized entity/attribute triple used for conservative deduplication and
/// contradiction detection without invoking an LLM.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExtractedAttribute {
    /// Canonical attribute slot (e.g. `"gpu"`, `"cpu"`, `"ram"`, `"response_language"`,
    /// `"preferred_language"`, `"database"`, `"user_name"`, `"style"`).
    pub slot: &'static str,
    /// Normalized canonical value (e.g. `"rx_7600"`, `"pt"`, `"rust"`, `"sqlite"`).
    pub value: String,
    /// `true` for affirmative assertion, `false` for explicit negation (`"não responda em inglês"`).
    pub positive: bool,
}

impl ExtractedAttribute {
    /// Returns `true` when two distinct affirmative values on this slot are mutually exclusive
    /// (e.g. two different response languages or two different user names).
    #[must_use]
    pub fn is_exclusive_slot(slot: &str) -> bool {
        matches!(slot, "response_language" | "user_name" | "style")
    }
}

/// Extracts structured entity/attribute assertions from natural-language memory text (EN + PT).
#[must_use]
pub fn extract_memory_attributes(text: &str) -> Vec<ExtractedAttribute> {
    let lower = text.to_ascii_lowercase();
    let padded = format!(" {lower} ");
    let negated = contains_negation_marker(&padded);
    let mut attrs: Vec<ExtractedAttribute> = Vec::new();
    let mut seen: HashSet<(&'static str, String, bool)> = HashSet::new();

    let mut push = |slot: &'static str, value: &str, positive: bool| {
        let key = (slot, value.to_owned(), positive);
        if seen.insert(key) {
            attrs.push(ExtractedAttribute {
                slot,
                value: value.to_owned(),
                positive,
            });
        }
    };

    // Hardware — GPU models.
    for (needle, norm) in [
        ("rx 7600", "rx_7600"),
        ("rx7600", "rx_7600"),
        ("gfx1102", "rx_7600"),
        ("rtx 4090", "rtx_4090"),
        ("rtx 4080", "rtx_4080"),
        ("rtx 4070", "rtx_4070"),
        ("rtx 4060", "rtx_4060"),
        ("rtx 3090", "rtx_3090"),
        ("rtx 3080", "rtx_3080"),
        ("rtx 3060", "rtx_3060"),
    ] {
        if lower.contains(needle) {
            push("gpu", norm, !negated);
        }
    }

    // Hardware — CPU models.
    for (needle, norm) in [
        ("i7-8700k", "i7_8700k"),
        ("i7 8700k", "i7_8700k"),
        ("8700k", "i7_8700k"),
        ("ryzen 9", "ryzen_9"),
        ("ryzen 7", "ryzen_7"),
        ("ryzen 5", "ryzen_5"),
        ("apple m1", "apple_m1"),
        ("apple m2", "apple_m2"),
        ("apple m3", "apple_m3"),
        ("apple m4", "apple_m4"),
    ] {
        if lower.contains(needle) {
            push("cpu", norm, !negated);
        }
    }

    // Hardware — VRAM / RAM capacities.
    for (needle, slot, norm) in [
        ("8 gb vram", "vram", "8gb"),
        ("8gb vram", "vram", "8gb"),
        ("8 gib vram", "vram", "8gb"),
        ("16 gb vram", "vram", "16gb"),
        ("16gb vram", "vram", "16gb"),
        ("24 gb vram", "vram", "24gb"),
        ("16 gb ram", "ram", "16gb"),
        ("16gb ram", "ram", "16gb"),
        ("32 gb ram", "ram", "32gb"),
        ("32gb ram", "ram", "32gb"),
        ("64 gb ram", "ram", "64gb"),
    ] {
        if lower.contains(needle) {
            push(slot, norm, !negated);
        }
    }

    // Response language preference / instruction.
    let mentions_reply_lang = lower.contains("portugu")
        || lower.contains("pt-br")
        || lower.contains("inglês")
        || lower.contains("ingles")
        || lower.contains("english")
        || lower.contains("espanhol")
        || lower.contains("spanish");
    let mentions_communication = lower.contains("respond")
        || lower.contains("answer")
        || lower.contains("reply")
        || lower.contains("speak")
        || lower.contains("fale")
        || lower.contains("idioma")
        || lower.contains("language")
        || lower.contains("em português")
        || lower.contains("em portugues")
        || lower.contains("em inglês")
        || lower.contains("em ingles")
        || lower.contains("in english")
        || lower.contains("in portuguese");
    if mentions_reply_lang && mentions_communication {
        if lower.contains("portugu") || lower.contains("pt-br") {
            let local_neg = phrase_is_negated(&padded, &["portugu", "pt-br"]);
            push("response_language", "pt", !local_neg);
        }
        if lower.contains("inglês") || lower.contains("ingles") || lower.contains("english") {
            let local_neg = phrase_is_negated(&padded, &["inglês", "ingles", "english"]);
            push("response_language", "en", !local_neg);
        }
        if lower.contains("espanhol") || lower.contains("spanish") {
            let local_neg = phrase_is_negated(&padded, &["espanhol", "spanish"]);
            push("response_language", "es", !local_neg);
        }
    }

    // Programming languages & databases.
    for (needle, slot, norm) in [
        (" rust ", "programming_language", "rust"),
        (" rust,", "programming_language", "rust"),
        (" rust.", "programming_language", "rust"),
        (" python ", "programming_language", "python"),
        (" python,", "programming_language", "python"),
        (" python.", "programming_language", "python"),
        (" typescript ", "programming_language", "typescript"),
        (" javascript ", "programming_language", "javascript"),
        (" golang ", "programming_language", "go"),
        (" c++ ", "programming_language", "cpp"),
        (" sqlite", "database", "sqlite"),
        (" postgres", "database", "postgresql"),
        (" mysql", "database", "mysql"),
        (" duckdb", "database", "duckdb"),
        (" rustls", "tls", "rustls"),
        (" openssl", "tls", "openssl"),
        (" vulkan", "graphics_api", "vulkan"),
        (" rocm", "graphics_api", "rocm"),
        (" cuda", "graphics_api", "cuda"),
    ] {
        if padded.contains(needle) {
            let local_neg = phrase_is_negated(&padded, &[needle.trim()]);
            push(slot, norm, !local_neg);
        }
    }

    // Communication style (concise vs verbose).
    if lower.contains("concis")
        || lower.contains("objetiv")
        || lower.contains("direto ao ponto")
        || lower.contains("curta")
        || lower.contains("brief")
        || lower.contains("short answer")
    {
        push("style", "concise", !negated);
    } else if lower.contains("detalhad")
        || lower.contains("verbose")
        || lower.contains("long explanation")
        || lower.contains("explicação longa")
    {
        push("style", "detailed", !negated);
    }

    // User name extraction (e.g. "chame de Heus", "call me Heus", "meu nome é Heus").
    for prefix in [
        "me chame de ",
        "chame de ",
        "call me ",
        "meu nome é ",
        "meu nome e ",
        "my name is ",
    ] {
        if let Some(idx) = lower.find(prefix) {
            let rest = &lower[idx + prefix.len()..];
            if let Some(name) = rest
                .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                .find(|s| !s.is_empty())
                && name.len() >= 2
            {
                push("user_name", name, true);
                break;
            }
        }
    }

    attrs
}

fn contains_negation_marker(padded_lower: &str) -> bool {
    [
        " not ",
        " never ",
        " don't ",
        " dont ",
        " do not ",
        " avoid ",
        " forbid ",
        " without ",
        " disabled ",
        " não ",
        " nao ",
        " nunca ",
        " evitar ",
        " evite ",
        " sem ",
        " proibido ",
        " desabilitado ",
    ]
    .iter()
    .any(|kw| padded_lower.contains(kw))
}

fn phrase_is_negated(padded_lower: &str, needles: &[&str]) -> bool {
    for needle in needles {
        if let Some(pos) = padded_lower.find(needle) {
            let window_start = pos.saturating_sub(42);
            let mut safe_start = window_start;
            while safe_start < pos && !padded_lower.is_char_boundary(safe_start) {
                safe_start += 1;
            }
            let prefix = &padded_lower[safe_start..pos];
            if contains_negation_marker(&format!(" {prefix} ")) {
                return true;
            }
        }
    }
    false
}

/// Computes cosine similarity in `[-1.0, 1.0]` between two equal-length embeddings.
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += f64::from(x) * f64::from(y);
        na += f64::from(x) * f64::from(x);
        nb += f64::from(y) * f64::from(y);
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= f64::EPSILON {
        0.0
    } else {
        (dot / denom) as f32
    }
}

/// Significant normalized lexical tokens for conservative similarity comparison.
#[must_use]
pub fn significant_tokens(text: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the",
        "and",
        "for",
        "with",
        "that",
        "this",
        "from",
        "are",
        "was",
        "have",
        "has",
        "not",
        "never",
        "dont",
        "don't",
        "para",
        "com",
        "que",
        "uma",
        "por",
        "sem",
        "use",
        "usar",
        "uso",
        "sempre",
        "always",
        "favor",
        "please",
        "quero",
        "want",
        "prefiro",
        "prefer",
        "user",
        "usuario",
        "usuário",
        "lembre",
        "remember",
        "save",
        "salve",
        "project",
        "projeto",
        "neste",
        "nesse",
        "aqui",
        "minha",
        "meu",
        "minhas",
        "meus",
        "voce",
        "você",
        "you",
        "your",
        "responses",
        "respostas",
        "answers",
    ];
    text.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(normalize_token_ascii)
        .filter(|tok| tok.len() >= 2 && !STOP.contains(&tok.as_str()))
        .collect()
}

fn normalize_token_ascii(raw: &str) -> String {
    raw.to_ascii_lowercase()
        .replace(['á', 'à', 'â', 'ã'], "a")
        .replace(['é', 'ê'], "e")
        .replace('í', "i")
        .replace(['ó', 'ô', 'õ'], "o")
        .replace('ú', "u")
        .replace('ç', "c")
}

/// Returns `true` only when `a` and `b` represent equivalent paraphrases of the same memory
/// within the same scope/kind/category.
///
/// ### Conservative Invariants
/// - Different `project_id`, `kind`, or `category` → NEVER equivalent.
/// - Any contradiction or incompatible entity/attribute value (e.g. `RX 7600` vs `i7-8700K`,
///   or `Rust` vs `Python`) → NEVER equivalent (related-but-distinct facts MUST remain separate).
/// - When in doubt, returns `false` to preserve user information.
#[must_use]
pub fn is_equivalent_paraphrase(
    a: &MemoryRecord,
    b: &MemoryRecord,
    embedding_cosine: Option<f32>,
) -> bool {
    if a.project_id != b.project_id || a.kind != b.kind || a.category != b.category {
        return false;
    }
    if a.content_sha256 == b.content_sha256 {
        return true;
    }
    if detect_contradiction(a, b).is_some() {
        return false;
    }

    let attrs_a = extract_memory_attributes(&format!("{} {}", a.title, a.content));
    let attrs_b = extract_memory_attributes(&format!("{} {}", b.title, b.content));

    // If both carry structured attributes, verify exact attribute-set compatibility so two
    // distinct hardware specs (GPU vs CPU) or two distinct languages (Rust vs Python) never merge.
    if !attrs_a.is_empty() || !attrs_b.is_empty() {
        let set_a: HashSet<(&str, &str, bool)> = attrs_a
            .iter()
            .map(|x| (x.slot, x.value.as_str(), x.positive))
            .collect();
        let set_b: HashSet<(&str, &str, bool)> = attrs_b
            .iter()
            .map(|x| (x.slot, x.value.as_str(), x.positive))
            .collect();
        if set_a.is_empty() != set_b.is_empty() {
            return false;
        }
        if set_a != set_b {
            return false;
        }
        // Identical structured attribute set (e.g. both express `style=concise (+)` or
        // `response_language=pt (+)` or `gpu=rx_7600 (+)`) — confirm no extra distinct domain
        // claims diverge wildly.
        let tok_a = significant_tokens(&a.content);
        let tok_b = significant_tokens(&b.content);
        let overlap = tok_a.intersection(&tok_b).count();
        let min_len = tok_a.len().min(tok_b.len()).max(1);
        let containment = (overlap as f32) / (min_len as f32);
        if set_a.len() == 1 && (containment >= 0.34 || tok_a.len().max(tok_b.len()) <= 6) {
            return true;
        }
        if containment >= 0.60 {
            return true;
        }
    }

    // Pure lexical / optional-embedding paraphrase check (must share same negation polarity).
    let neg_a = contains_negation_marker(&format!(" {} ", a.content.to_ascii_lowercase()));
    let neg_b = contains_negation_marker(&format!(" {} ", b.content.to_ascii_lowercase()));
    if neg_a != neg_b {
        return false;
    }

    let tok_a = significant_tokens(&a.content);
    let tok_b = significant_tokens(&b.content);
    if tok_a.len() < 2 || tok_b.len() < 2 {
        return false;
    }
    let inter = tok_a.intersection(&tok_b).count();
    let union = tok_a.union(&tok_b).count().max(1);
    let jaccard = (inter as f32) / (union as f32);
    let min_len = tok_a.len().min(tok_b.len()).max(1);
    let containment = (inter as f32) / (min_len as f32);

    if jaccard >= 0.68 || (inter >= 3 && containment >= 0.85) {
        return true;
    }

    if let Some(cos) = embedding_cosine
        && cos >= PARAPHRASE_COSINE_THRESHOLD
        && (inter >= 1 || !attrs_a.is_empty())
    {
        return true;
    }

    false
}

/// Detects whether two memories in the same scope contradict each other via either:
/// 1. Opposite polarity on the same attribute `(slot, value)` (e.g. `response_language=en (+)`
///    vs `response_language=en (-)`).
/// 2. Conflicting affirmative values on an exclusive attribute slot (e.g. `response_language=pt`
///    vs `response_language=en`, or `style=concise` vs `style=detailed`).
/// 3. High lexical overlap with opposite negation polarity.
#[must_use]
pub fn detect_contradiction(a: &MemoryRecord, b: &MemoryRecord) -> Option<String> {
    if a.project_id != b.project_id || a.kind != b.kind {
        return None;
    }

    let attrs_a = extract_memory_attributes(&format!("{} {}", a.title, a.content));
    let attrs_b = extract_memory_attributes(&format!("{} {}", b.title, b.content));

    for xa in &attrs_a {
        for xb in &attrs_b {
            if xa.slot != xb.slot {
                continue;
            }
            if xa.value == xb.value && xa.positive != xb.positive {
                return Some(format!(
                    "Conflicting polarity on {}={} between '{}' and '{}'",
                    xa.slot, xa.value, a.title, b.title
                ));
            }
            if ExtractedAttribute::is_exclusive_slot(xa.slot)
                && xa.positive
                && xb.positive
                && xa.value != xb.value
            {
                return Some(format!(
                    "Mutually exclusive {} values ('{}' vs '{}')",
                    xa.slot, xa.value, xb.value
                ));
            }
        }
    }

    let ta = significant_tokens(&a.content);
    let tb = significant_tokens(&b.content);
    if ta.len() >= 3 && tb.len() >= 3 {
        let inter = ta.intersection(&tb).count();
        let union = ta.union(&tb).count().max(1);
        let jaccard = (inter as f32) / (union as f32);
        let neg_a = contains_negation_marker(&format!(" {} ", a.content.to_ascii_lowercase()));
        let neg_b = contains_negation_marker(&format!(" {} ", b.content.to_ascii_lowercase()));
        if jaccard >= 0.55 && neg_a != neg_b {
            return Some(format!(
                "Opposite polarity on overlapping topic between '{}' and '{}'",
                a.title, b.title
            ));
        }
    }

    None
}

/// Enhanced conservative consolidation planner supporting:
/// - Expired non-pinned cleanup,
/// - Exact-hash AND conservative paraphrase deduplication (never letting `Inferred` overwrite
///   `Explicit`, incrementing `revision`, and merging provenance `source_observation_ids`),
/// - Entity + polarity contradiction flagging (skipping dismissed pairs).
#[must_use]
pub fn plan_enhanced_consolidation(
    records: &[MemoryRecord],
    dismissed_pairs: &HashSet<String>,
    embeddings_by_id: &HashMap<MemoryId, Vec<f32>>,
    now: i64,
) -> MemoryConsolidationPlan {
    let mut plan = MemoryConsolidationPlan::default();
    let mut alive: Vec<MemoryRecord> = Vec::new();

    for rec in records {
        if rec.is_expired(now) {
            plan.expired_ids.push((rec.id.clone(), rec.scope_key()));
        } else {
            alive.push(rec.clone());
        }
    }

    // Sort candidates so higher-authority entries always anchor paraphrase clusters:
    // Explicit > pinned > verifiable evidence > higher revision > oldest created_at > id.
    alive.sort_by(|a, b| {
        (b.origin == MemoryOrigin::Explicit)
            .cmp(&(a.origin == MemoryOrigin::Explicit))
            .then_with(|| b.pinned.cmp(&a.pinned))
            .then_with(|| b.evidence_ref.is_some().cmp(&a.evidence_ref.is_some()))
            .then_with(|| b.revision.cmp(&a.revision))
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut survivors: Vec<MemoryRecord> = Vec::new();
    let mut keeper_dirty: Vec<bool> = Vec::new();

    for candidate in alive {
        let matched_idx = survivors.iter().position(|keeper| {
            let cos = match (
                embeddings_by_id.get(&keeper.id),
                embeddings_by_id.get(&candidate.id),
            ) {
                (Some(ea), Some(eb)) => Some(cosine_similarity(ea, eb)),
                _ => None,
            };
            is_equivalent_paraphrase(keeper, &candidate, cos)
        });

        if let Some(idx) = matched_idx {
            let keeper = &mut survivors[idx];
            // Never allow an Inferred record to silently replace an Explicit record's content.
            // Because `alive` is sorted Explicit-first, `keeper` is already guaranteed to have
            // >= authority than `candidate`.
            keeper.access_count = keeper.access_count.saturating_add(candidate.access_count);
            if keeper.last_used_at.is_none() {
                keeper.last_used_at = candidate.last_used_at;
            } else if let (Some(k), Some(d)) = (keeper.last_used_at, candidate.last_used_at) {
                keeper.last_used_at = Some(k.max(d));
            }
            for obs_id in &candidate.source_observation_ids {
                if !keeper.source_observation_ids.contains(obs_id) {
                    keeper.source_observation_ids.push(obs_id.clone());
                }
            }
            if candidate.content_sha256 != keeper.content_sha256 {
                // Paraphrase consolidated: record provenance bump via monotonic revision.
                keeper.revision = keeper.revision.saturating_add(1);
            }
            keeper.updated_at = now.max(keeper.updated_at);
            keeper_dirty[idx] = true;
            plan.duplicate_deletes
                .push((candidate.id.clone(), candidate.scope_key()));
        } else {
            survivors.push(candidate);
            keeper_dirty.push(false);
        }
    }

    for (keeper, dirty) in survivors.iter().zip(keeper_dirty.iter()) {
        if *dirty {
            plan.keeper_updates.push(keeper.clone());
        }
    }

    // Contradiction detection across surviving records.
    let mut visited_pairs: HashSet<String> = HashSet::new();
    for i in 0..survivors.len() {
        for j in (i + 1)..survivors.len() {
            let a = &survivors[i];
            let b = &survivors[j];
            let pair_key = conflict_pair_key(&a.id, &b.id);
            if dismissed_pairs.contains(&pair_key) || !visited_pairs.insert(pair_key) {
                continue;
            }
            if detect_contradiction(a, b).is_some() {
                let group_id = format!(
                    "cg-{}",
                    &normalize_content_sha256(&format!("{}:{}", a.id, b.id))[..12]
                );
                plan.conflict_groups
                    .push((group_id, vec![a.id.clone(), b.id.clone()]));
            }
        }
    }

    plan
}

/// Classification of an actionable non-destructive memory audit finding (`Task 59317 §6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditFindingKind {
    Duplicate,
    Obsolete,
    Contradiction,
    LowEvidence,
    TooGeneric,
    Stale,
}

impl AuditFindingKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Duplicate => "Duplicate",
            Self::Obsolete => "Obsolete",
            Self::Contradiction => "Contradiction",
            Self::LowEvidence => "Low evidence",
            Self::TooGeneric => "Too generic",
            Self::Stale => "Stale",
        }
    }
}

/// Severity level for an audit finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSeverity {
    Info,
    Warning,
    ActionRequired,
}

/// Single diagnostic finding produced by [`audit_memories`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAuditFinding {
    pub kind: AuditFindingKind,
    pub severity: AuditSeverity,
    pub memory_ids: Vec<MemoryId>,
    pub summary: String,
    pub recommendation: String,
}

/// Read-only audit report across a memory scope. Never deletes or mutates records automatically.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAuditReport {
    pub audited_count: usize,
    pub findings: Vec<MemoryAuditFinding>,
    pub duplicate_count: usize,
    pub obsolete_count: usize,
    pub contradiction_count: usize,
    pub low_evidence_count: usize,
    pub too_generic_count: usize,
    pub stale_count: usize,
    pub generated_at: i64,
}

/// Runs a deterministic, strictly read-only periodic audit over `records` (and optional
/// `embeddings_by_id` already present in `VectorStore`).
///
/// Identifies duplicates, obsolete/expired items, contradictions, low-evidence inferred items,
/// overly generic entries, and stale unpinned items — WITHOUT deleting any memory automatically.
#[must_use]
pub fn audit_memories(
    records: &[MemoryRecord],
    dismissed_pairs: &HashSet<String>,
    embeddings_by_id: &HashMap<MemoryId, Vec<f32>>,
    now: i64,
    stale_after_secs: i64,
) -> MemoryAuditReport {
    let mut report = MemoryAuditReport {
        audited_count: records.len(),
        generated_at: now,
        ..MemoryAuditReport::default()
    };

    // Per-record hygiene checks.
    for rec in records {
        if rec.is_expired(now) {
            report.obsolete_count += 1;
            report.findings.push(MemoryAuditFinding {
                kind: AuditFindingKind::Obsolete,
                severity: AuditSeverity::Warning,
                memory_ids: vec![rec.id.clone()],
                summary: format!("Memory '{}' has passed its expiration time.", rec.title),
                recommendation:
                    "Run Consolidate now to purge expired non-pinned items, or pin it to keep it."
                        .to_owned(),
            });
        }

        if rec.origin == MemoryOrigin::Inferred
            && (rec.confidence < 0.55
                || (rec.evidence_ref.is_none() && rec.source_observation_ids.is_empty()))
        {
            report.low_evidence_count += 1;
            report.findings.push(MemoryAuditFinding {
                kind: AuditFindingKind::LowEvidence,
                severity: AuditSeverity::Info,
                memory_ids: vec![rec.id.clone()],
                summary: format!(
                    "Inferred memory '{}' has low confidence ({:.2}) or limited provenance.",
                    rec.title, rec.confidence
                ),
                recommendation:
                    "Confirm and edit to promote to Explicit, or delete if no longer accurate."
                        .to_owned(),
            });
        }

        let tokens = significant_tokens(&rec.content);
        if tokens.len() < 2 || is_generic_platitude(&rec.content) {
            report.too_generic_count += 1;
            report.findings.push(MemoryAuditFinding {
                kind: AuditFindingKind::TooGeneric,
                severity: AuditSeverity::Info,
                memory_ids: vec![rec.id.clone()],
                summary: format!(
                    "Memory '{}' appears too generic to guide future tasks reliably.",
                    rec.title
                ),
                recommendation: "Refine with concrete constraints or remove to keep context focused.".to_owned(),
            });
        }

        let last_activity = rec.last_used_at.unwrap_or(rec.updated_at);
        if !rec.pinned
            && !rec.is_expired(now)
            && rec.access_count == 0
            && now.saturating_sub(last_activity) >= stale_after_secs
        {
            report.stale_count += 1;
            report.findings.push(MemoryAuditFinding {
                kind: AuditFindingKind::Stale,
                severity: AuditSeverity::Info,
                memory_ids: vec![rec.id.clone()],
                summary: format!(
                    "Unpinned memory '{}' has not been accessed in over {} days.",
                    rec.title,
                    stale_after_secs / 86_400
                ),
                recommendation: "Review whether this memory is still relevant, pin it, or delete it.".to_owned(),
            });
        }
    }

    // Pairwise duplicate & contradiction checks.
    for i in 0..records.len() {
        for j in (i + 1)..records.len() {
            let a = &records[i];
            let b = &records[j];
            let pair_key = conflict_pair_key(&a.id, &b.id);
            let cos = match (embeddings_by_id.get(&a.id), embeddings_by_id.get(&b.id)) {
                (Some(ea), Some(eb)) => Some(cosine_similarity(ea, eb)),
                _ => None,
            };

            if is_equivalent_paraphrase(a, b, cos) {
                report.duplicate_count += 1;
                report.findings.push(MemoryAuditFinding {
                    kind: AuditFindingKind::Duplicate,
                    severity: AuditSeverity::Warning,
                    memory_ids: vec![a.id.clone(), b.id.clone()],
                    summary: format!(
                        "Memories '{}' and '{}' appear to be equivalent paraphrases.",
                        a.title, b.title
                    ),
                    recommendation:
                        "Run Consolidate now to merge into the authoritative entry while preserving provenance."
                            .to_owned(),
                });
                continue;
            }

            if !dismissed_pairs.contains(&pair_key)
                && let Some(reason) = detect_contradiction(a, b)
            {
                report.contradiction_count += 1;
                report.findings.push(MemoryAuditFinding {
                    kind: AuditFindingKind::Contradiction,
                    severity: AuditSeverity::ActionRequired,
                    memory_ids: vec![a.id.clone(), b.id.clone()],
                    summary: reason,
                    recommendation:
                        "Edit or delete the outdated entry, or dismiss if both apply in different contexts."
                            .to_owned(),
                });
            }
        }
    }

    report
}

fn is_generic_platitude(content: &str) -> bool {
    let lower = content.trim().to_ascii_lowercase();
    let generic = [
        "be helpful",
        "seja util",
        "seja útil",
        "write good code",
        "escreva bom codigo",
        "escreva bom código",
        "do a good job",
        "ajude o usuario",
        "ajude o usuário",
        "follow best practices",
        "siga boas praticas",
        "siga boas práticas",
    ];
    generic.iter().any(|g| lower == *g)
}

// ============================================================================
// Editable Markdown Projection (`Task 59317 §8`)
// ============================================================================

/// Single rendered Markdown file in the derived projection tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownExportFile {
    pub relative_path: PathBuf,
    pub content: String,
    pub entry_count: usize,
}

/// Summary returned after explicitly exporting SQLite memories/decisions to Markdown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownExportReport {
    pub base_dir: PathBuf,
    pub files_written: Vec<PathBuf>,
    pub memory_count: usize,
    pub decision_count: usize,
}

/// External/concurrent edit conflict detected during explicit Markdown -> SQLite import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownConflict {
    pub memory_id: MemoryId,
    pub file_path: PathBuf,
    pub expected_revision: u32,
    pub current_revision: u32,
    pub title: String,
    pub reason: String,
}

/// Validation failure on a Markdown section during explicit import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImportValidationError {
    pub file_path: PathBuf,
    pub section_title: String,
    pub error: String,
}

/// Dry-run / executable import plan computed by comparing Markdown files against canonical SQLite.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkdownImportPlan {
    pub to_create: Vec<MemoryRecord>,
    pub to_update: Vec<MemoryRecord>,
    pub unchanged_ids: Vec<MemoryId>,
    pub conflicts: Vec<MarkdownConflict>,
    pub validation_errors: Vec<MarkdownImportValidationError>,
}

/// Summary emitted after applying an explicit Markdown -> SQLite import.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownImportReport {
    pub base_dir: PathBuf,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub conflicts: Vec<MarkdownConflict>,
    pub validation_errors: Vec<MarkdownImportValidationError>,
}

/// Sanitizes a project name or ID into a deterministic filesystem-safe slug.
#[must_use]
pub fn slugify_project_name(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "project".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn route_memory_markdown_path(
    rec: &MemoryRecord,
    project_slugs: &HashMap<ProjectId, String>,
) -> PathBuf {
    match &rec.project_id {
        None => {
            let file = match rec.category {
                MemoryCategory::TechnicalContext => "technical-environment.md",
                MemoryCategory::Instruction => "communication-style.md",
                MemoryCategory::Preference => {
                    let lower = rec.content.to_ascii_lowercase();
                    if lower.contains("portugu")
                        || lower.contains("english")
                        || lower.contains("inglês")
                        || lower.contains("concis")
                        || lower.contains("objetiv")
                        || lower.contains("tom ")
                    {
                        "communication-style.md"
                    } else {
                        "preferences.md"
                    }
                }
                MemoryCategory::PersonalFact | MemoryCategory::ProjectContext => "preferences.md",
            };
            PathBuf::from("memory").join("profile").join(file)
        }
        Some(pid) => {
            let slug = project_slugs
                .get(pid)
                .cloned()
                .unwrap_or_else(|| slugify_project_name(pid.as_str()));
            let lower = format!("{} {}", rec.title, rec.content).to_ascii_lowercase();
            let file = if rec.kind == MemoryKind::Episodic {
                "current-state.md"
            } else if rec.category == MemoryCategory::TechnicalContext
                || lower.contains("arquitet")
                || lower.contains("architect")
                || lower.contains("sqlite")
                || lower.contains("schema")
                || lower.contains("crate")
            {
                "architecture.md"
            } else if matches!(
                rec.category,
                MemoryCategory::Instruction | MemoryCategory::Preference
            ) || lower.contains("conven")
                || lower.contains("pattern")
                || lower.contains("padrão")
                || lower.contains("regra")
            {
                "conventions.md"
            } else {
                "current-state.md"
            };
            PathBuf::from("memory")
                .join("projects")
                .join(slug)
                .join(file)
        }
    }
}

/// Renders SQLite memories and decisions into deterministic, human-editable Markdown files.
#[must_use]
pub fn render_markdown_projection(
    memories: &[MemoryRecord],
    decisions: &[DecisionRecord],
    project_slugs: &HashMap<ProjectId, String>,
) -> Vec<MarkdownExportFile> {
    let mut mem_groups: BTreeMap<PathBuf, Vec<&MemoryRecord>> = BTreeMap::new();
    for rec in memories {
        let path = route_memory_markdown_path(rec, project_slugs);
        mem_groups.entry(path).or_default().push(rec);
    }

    let mut out: Vec<MarkdownExportFile> = Vec::new();
    for (rel_path, mut entries) in mem_groups {
        entries.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        let heading = rel_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("memory")
            .replace('-', " ");
        let mut buf = format!(
            "# Kestrel Memory — {heading}\n\n<!-- Exported from SQLite canonical store. Edit body text and run explicit Import to apply changes. -->\n\n"
        );
        for rec in &entries {
            let pid_str = rec.project_id.as_ref().map_or("none", |p| p.as_str());
            let clean_title = rec.title.replace('\n', " ").trim().to_owned();
            let clean_source = rec.source_ref.replace(['\n', ' '], "_");
            buf.push_str(&format!(
                "## {clean_title}\n<!-- kestrel-memory id={} kind={} category={} origin={} durability={} revision={} sha256={} pinned={} source_ref={} project_id={} -->\n{}\n\n",
                rec.id.as_str(),
                rec.kind.as_str(),
                rec.category.as_str(),
                rec.origin.as_str(),
                rec.durability.as_str(),
                rec.revision,
                rec.content_sha256,
                rec.pinned,
                clean_source,
                pid_str,
                rec.content.trim()
            ));
        }
        out.push(MarkdownExportFile {
            relative_path: rel_path,
            content: buf,
            entry_count: entries.len(),
        });
    }

    // Group project decisions by project slug into `memory/projects/<slug>/decisions.md`.
    let mut dec_groups: BTreeMap<PathBuf, Vec<&DecisionRecord>> = BTreeMap::new();
    for dec in decisions {
        let slug = project_slugs
            .get(&dec.project_id)
            .cloned()
            .unwrap_or_else(|| slugify_project_name(dec.project_id.as_str()));
        let rel = PathBuf::from("memory")
            .join("projects")
            .join(slug)
            .join("decisions.md");
        dec_groups.entry(rel).or_default().push(dec);
    }
    for (rel_path, mut decs) in dec_groups {
        decs.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut buf = String::from(
            "# Project Decisions\n\n<!-- Read-only projection of SQLite decision_history. Manage status transitions via Kestrel Decisions. -->\n\n",
        );
        for dec in &decs {
            let clean_title = dec.title.replace('\n', " ").trim().to_owned();
            buf.push_str(&format!(
                "## {clean_title}\n<!-- kestrel-decision id={} status={} project_id={} source_ref={} -->\n{}\n",
                dec.id.as_str(),
                dec.status.as_str(),
                dec.project_id.as_str(),
                dec.source_ref.replace(['\n', ' '], "_"),
                dec.summary.trim()
            ));
            if !dec.rationale.trim().is_empty() {
                buf.push_str(&format!("\n_Rationale:_ {}\n", dec.rationale.trim()));
            }
            buf.push('\n');
        }
        out.push(MarkdownExportFile {
            relative_path: rel_path,
            content: buf,
            entry_count: decs.len(),
        });
    }

    out
}

/// Writes rendered Markdown projection files atomically under `base_dir`.
pub fn write_markdown_projection(
    base_dir: &Path,
    files: &[MarkdownExportFile],
    memory_count: usize,
    decision_count: usize,
) -> Result<MarkdownExportReport, std::io::Error> {
    let mut written = Vec::with_capacity(files.len());
    for file in files {
        let full_path = base_dir.join(&file.relative_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = full_path.with_extension("md.tmp");
        fs::write(&tmp_path, &file.content)?;
        fs::rename(&tmp_path, &full_path)?;
        written.push(full_path);
    }
    Ok(MarkdownExportReport {
        base_dir: base_dir.to_path_buf(),
        files_written: written,
        memory_count,
        decision_count,
    })
}

#[derive(Debug, Clone)]
struct ParsedMarkdownSection {
    title: String,
    meta: HashMap<String, String>,
    body: String,
    is_decision: bool,
}

fn parse_markdown_sections(content: &str) -> Vec<ParsedMarkdownSection> {
    let mut sections = Vec::new();
    let mut current_title: Option<String> = None;
    let mut current_meta: HashMap<String, String> = HashMap::new();
    let mut current_body_lines: Vec<String> = Vec::new();
    let mut current_is_decision = false;

    let flush = |sections: &mut Vec<ParsedMarkdownSection>,
                 title: &mut Option<String>,
                 meta: &mut HashMap<String, String>,
                 body_lines: &mut Vec<String>,
                 is_decision: &mut bool| {
        if let Some(t) = title.take() {
            let body = body_lines.join("\n").trim().to_owned();
            sections.push(ParsedMarkdownSection {
                title: t,
                meta: std::mem::take(meta),
                body,
                is_decision: *is_decision,
            });
        }
        body_lines.clear();
        *is_decision = false;
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## ") {
            flush(
                &mut sections,
                &mut current_title,
                &mut current_meta,
                &mut current_body_lines,
                &mut current_is_decision,
            );
            current_title = Some(rest.trim().to_owned());
            continue;
        }
        if current_title.is_none() {
            continue;
        }
        if let Some(inner) = trimmed
            .strip_prefix("<!--")
            .and_then(|s| s.strip_suffix("-->"))
        {
            let inner = inner.trim();
            if let Some(kv_str) = inner.strip_prefix("kestrel-memory") {
                for tok in kv_str.split_whitespace() {
                    if let Some((k, v)) = tok.split_once('=') {
                        current_meta.insert(k.to_owned(), v.to_owned());
                    }
                }
                continue;
            }
            if inner.starts_with("kestrel-decision") {
                current_is_decision = true;
                continue;
            }
            continue;
        }
        current_body_lines.push(line.to_owned());
    }

    flush(
        &mut sections,
        &mut current_title,
        &mut current_meta,
        &mut current_body_lines,
        &mut current_is_decision,
    );

    sections
}

fn collect_markdown_files(root: &Path, out: &mut Vec<PathBuf>) -> Result<(), std::io::Error> {
    if !root.exists() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_markdown_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(path);
        }
    }
    Ok(())
}

/// Explicitly scans `<base_dir>/memory/**/*.md`, validates every section against Kestrel's
/// canonical invariants, and builds a [`MarkdownImportPlan`] detecting external/concurrent
/// revision conflicts against `existing_memories`.
///
/// Never mutates SQLite directly; callers inspect/apply the plan explicitly.
pub fn plan_markdown_import(
    base_dir: &Path,
    existing_memories: &[MemoryRecord],
    overwrite_conflicts: bool,
    now: i64,
) -> Result<MarkdownImportPlan, std::io::Error> {
    let mut plan = MarkdownImportPlan::default();
    let existing_by_id: HashMap<&str, &MemoryRecord> = existing_memories
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();

    let memory_root = base_dir.join("memory");
    let mut md_files = Vec::new();
    collect_markdown_files(&memory_root, &mut md_files)?;

    for path in md_files {
        let raw = fs::read_to_string(&path)?;
        let sections = parse_markdown_sections(&raw);
        let is_profile_file = path.components().any(|c| c.as_os_str() == "profile");
        let default_category = default_category_for_path(&path);

        for sec in sections {
            if sec.is_decision {
                continue;
            }
            if sec.body.trim().is_empty() {
                plan.validation_errors.push(MarkdownImportValidationError {
                    file_path: path.clone(),
                    section_title: sec.title,
                    error: "section content is empty".to_owned(),
                });
                continue;
            }

            let new_sha = normalize_content_sha256(&sec.body);
            if let Some(id_str) = sec.meta.get("id")
                && let Some(existing) = existing_by_id.get(id_str.as_str())
            {
                let md_rev = sec
                    .meta
                    .get("revision")
                    .and_then(|r| r.parse::<u32>().ok())
                    .unwrap_or(1);
                let md_sha = sec.meta.get("sha256").map(String::as_str);
                let md_pinned = sec
                    .meta
                    .get("pinned")
                    .and_then(|p| p.parse::<bool>().ok())
                    .unwrap_or(existing.pinned);
                let md_category = sec
                    .meta
                    .get("category")
                    .map(|c| MemoryCategory::parse_db(c))
                    .unwrap_or(existing.category);

                let content_changed = new_sha != existing.content_sha256
                    || sec.title.trim() != existing.title.trim()
                    || md_pinned != existing.pinned
                    || md_category != existing.category;

                if !content_changed {
                    plan.unchanged_ids.push(existing.id.clone());
                    continue;
                }

                // Detect concurrent/external SQLite modification since Markdown was exported.
                let revision_conflict = existing.revision != md_rev
                    || md_sha.is_some_and(|exported| exported != existing.content_sha256);

                if revision_conflict && !overwrite_conflicts {
                    plan.conflicts.push(MarkdownConflict {
                        memory_id: existing.id.clone(),
                        file_path: path.clone(),
                        expected_revision: md_rev,
                        current_revision: existing.revision,
                        title: sec.title,
                        reason: format!(
                            "SQLite revision {} differs from Markdown exported revision {} (or canonical content changed since export).",
                            existing.revision, md_rev
                        ),
                    });
                    continue;
                }

                let mut updated = (*existing).clone();
                updated.title = sec.title.trim().to_owned();
                updated.content = sec.body.trim().to_owned();
                updated.content_sha256 = new_sha;
                updated.pinned = md_pinned;
                updated.category = md_category;
                updated.origin = MemoryOrigin::Explicit;
                updated.confidence = 1.0;
                updated.revision = existing.revision.saturating_add(1);
                updated.updated_at = now;
                if let Err(err) = validate_memory_record(&updated) {
                    plan.validation_errors.push(MarkdownImportValidationError {
                        file_path: path.clone(),
                        section_title: updated.title,
                        error: err.to_string(),
                    });
                } else {
                    plan.to_update.push(updated);
                }
                continue;
            }

            // New entry created manually in Markdown (or unknown ID): validate strictly.
            let project_id = sec
                .meta
                .get("project_id")
                .filter(|v| !v.is_empty() && v.as_str() != "none")
                .map(|v| ProjectId::new(v.clone()));
            let kind = sec
                .meta
                .get("kind")
                .map(|k| MemoryKind::parse_db(k))
                .unwrap_or_else(|| {
                    if is_profile_file || project_id.is_none() {
                        MemoryKind::Global
                    } else {
                        MemoryKind::Project
                    }
                });
            let category = sec
                .meta
                .get("category")
                .map(|c| MemoryCategory::parse_db(c))
                .unwrap_or(default_category);
            let durability = sec
                .meta
                .get("durability")
                .map(|d| MemoryDurability::parse_db(d))
                .unwrap_or(MemoryDurability::Permanent);
            let pinned = sec
                .meta
                .get("pinned")
                .and_then(|p| p.parse::<bool>().ok())
                .unwrap_or(false);

            let rec = MemoryRecord {
                id: MemoryId::new_ulid(),
                kind,
                project_id: if kind == MemoryKind::Global {
                    None
                } else {
                    project_id
                },
                category,
                origin: MemoryOrigin::Explicit,
                durability,
                confidence: 1.0,
                revision: 1,
                source_observation_ids: Vec::new(),
                title: sec.title.trim().to_owned(),
                content: sec.body.trim().to_owned(),
                content_sha256: new_sha,
                source_ref: format!(
                    "markdown:{}",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("import.md")
                ),
                evidence_ref: Some(EvidenceRef::UserConfirmed),
                pinned,
                conflict_group_id: None,
                expires_at: None,
                access_count: 0,
                last_used_at: None,
                created_at: now,
                updated_at: now,
            };

            if let Err(err) = validate_memory_record(&rec) {
                plan.validation_errors.push(MarkdownImportValidationError {
                    file_path: path.clone(),
                    section_title: rec.title,
                    error: err.to_string(),
                });
            } else {
                plan.to_create.push(rec);
            }
        }
    }

    Ok(plan)
}

fn default_category_for_path(path: &Path) -> MemoryCategory {
    match path.file_name().and_then(|s| s.to_str()).unwrap_or("") {
        "technical-environment.md" | "architecture.md" => MemoryCategory::TechnicalContext,
        "communication-style.md" | "conventions.md" => MemoryCategory::Instruction,
        "preferences.md" => MemoryCategory::Preference,
        _ => MemoryCategory::ProjectContext,
    }
}
