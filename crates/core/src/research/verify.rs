//! Deterministic claim verification, clustering, contradiction detection, and report rendering.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::types::{
    CandidateClaim, ClaimCitation, ClaimVerificationStatus, ConfidenceLevel, ResearchClaimId,
    ResearchClaimRecord, ResearchReport, ResearchSessionId, ResearchSourceId, ResearchSourceRecord,
    ResearchSummary,
};

/// Jaccard similarity threshold for clustering agreeing supported claims.
pub const CLAIM_CLUSTER_JACCARD_THRESHOLD: f32 = 0.55;

/// Topic-token Jaccard threshold for polarity contradiction detection.
const POLARITY_CONTRADICTION_OVERLAP: f32 = 0.50;

/// Topic-token Jaccard threshold for numeric contradiction detection.
const NUMERIC_CONTRADICTION_OVERLAP: f32 = 0.45;

/// Default chunk size (characters) for `research_chunks_fts` and vector indexing.
pub const DEFAULT_RESEARCH_CHUNK_CHARS: usize = 1_200;

/// Default overlap (characters) between adjacent source chunks.
pub const DEFAULT_RESEARCH_CHUNK_OVERLAP_CHARS: usize = 150;

/// Canonicalizes a URL for deduplication across sub-queries (lowercase scheme/host,
/// strips `#fragment`, trims trailing `/` on non-root paths).
#[must_use]
pub fn canonicalize_url_key(url: &str) -> String {
    let trimmed = url.trim();
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let Some((scheme, rest)) = without_frag.split_once("://") else {
        return without_frag.to_ascii_lowercase();
    };
    let lower_scheme = scheme.to_ascii_lowercase();
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let lower_auth = authority.to_ascii_lowercase();
    let (path, query) = match path_and_query.find('?') {
        Some(idx) => (&path_and_query[..idx], &path_and_query[idx..]),
        None => (path_and_query, ""),
    };
    let clean_path = if path.is_empty() {
        "/".to_owned()
    } else if path.len() > 1 {
        path.trim_end_matches('/').to_owned()
    } else {
        path.to_owned()
    };
    format!("{lower_scheme}://{lower_auth}{clean_path}{query}")
}

/// Splits text into UTF-8 char-safe overlapping windows for lexical/vector indexing.
#[must_use]
pub fn chunk_source_text(text: &str, chunk_chars: usize, overlap_chars: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let size = chunk_chars.max(64);
    let overlap = overlap_chars.min(size / 2);
    let step = (size - overlap).max(1);

    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + size).min(chars.len());
        let slice: String = chars[start..end].iter().collect();
        let trimmed = slice.trim();
        if !trimmed.is_empty() {
            chunks.push(trimmed.to_owned());
        }
        if end == chars.len() {
            break;
        }
        start += step;
    }
    chunks
}

/// Normalizes text for deterministic substring quote matching:
/// lowercases Unicode chars, replaces curly quotes and en/em dashes with ASCII equivalents,
/// and collapses whitespace runs into single spaces.
///
/// Returns `(normalized_string, orig_char_map)` where `orig_char_map[norm_char_idx]` gives
/// the corresponding character offset in `input`.
#[must_use]
pub fn normalize_for_match(input: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(input.len());
    let mut map = Vec::with_capacity(input.len());
    let mut pending_space = false;
    let mut pending_space_orig_idx = 0usize;

    for (orig_char_idx, ch) in input.chars().enumerate() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                if !pending_space {
                    pending_space_orig_idx = orig_char_idx;
                }
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            map.push(pending_space_orig_idx);
            pending_space = false;
        }
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            other => other,
        };
        for lc in mapped.to_lowercase() {
            out.push(lc);
            map.push(orig_char_idx);
        }
    }
    (out, map)
}

/// Locates `quote` inside `extracted_text` after normalization and returns exact UTF-8
/// character offsets `(char_start, char_end)` inside `extracted_text`.
#[must_use]
pub fn locate_quote_span(extracted_text: &str, quote: &str) -> Option<(usize, usize)> {
    let (norm_quote, _) = normalize_for_match(quote);
    if norm_quote.is_empty() {
        return None;
    }
    let (norm_text, orig_map) = normalize_for_match(extracted_text);
    let byte_start = norm_text.find(&norm_quote)?;
    let norm_char_start = norm_text[..byte_start].chars().count();
    let norm_char_len = norm_quote.chars().count();
    if norm_char_len == 0 {
        return None;
    }
    let norm_char_end_inclusive = norm_char_start + norm_char_len - 1;
    let orig_start = *orig_map.get(norm_char_start)?;
    let orig_end = orig_map.get(norm_char_end_inclusive)?.saturating_add(1);
    Some((orig_start, orig_end))
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "the"
            | "a"
            | "an"
            | "of"
            | "to"
            | "in"
            | "on"
            | "for"
            | "and"
            | "or"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "this"
            | "that"
            | "these"
            | "those"
            | "with"
            | "from"
            | "by"
            | "as"
            | "at"
            | "it"
            | "its"
            | "has"
            | "have"
            | "had"
            | "does"
            | "do"
            | "did"
            | "can"
            | "will"
            | "o"
            | "os"
            | "de"
            | "da"
            | "dos"
            | "das"
            | "em"
            | "no"
            | "na"
            | "nos"
            | "nas"
            | "para"
            | "com"
            | "por"
            | "que"
            | "um"
            | "uma"
            | "uns"
            | "umas"
            | "e"
            | "ou"
            | "é"
            | "são"
            | "foi"
            | "ser"
            | "está"
            | "estão"
            | "mais"
            | "se"
            | "ao"
            | "aos"
    )
}

fn is_negation_token(token: &str) -> bool {
    matches!(
        token,
        "not"
            | "never"
            | "none"
            | "cannot"
            | "cant"
            | "can't"
            | "doesnt"
            | "doesn't"
            | "dont"
            | "don't"
            | "didnt"
            | "didn't"
            | "isnt"
            | "isn't"
            | "arent"
            | "aren't"
            | "wasnt"
            | "wasn't"
            | "werent"
            | "weren't"
            | "wont"
            | "won't"
            | "without"
            | "não"
            | "nao"
            | "nunca"
            | "jamais"
            | "sem"
            | "nenhum"
            | "nenhuma"
    )
}

/// Normalizes simple English/Portuguese verb inflections for better overlap checks.
fn stem_light(token: &str) -> String {
    if token.len() > 5 && token.ends_with("ing") {
        return token[..token.len() - 3].to_owned();
    }
    if token.len() > 4 && token.ends_with('s') && !token.ends_with("ss") && !token.ends_with('%') {
        return token[..token.len() - 1].to_owned();
    }
    token.to_owned()
}

fn tokenize_raw(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '\'' || ch == '%' || (ch == '.' && !cur.is_empty()) {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            let trimmed = cur.trim_matches(['.', '\'']);
            if !trimmed.is_empty() {
                tokens.push(trimmed.to_owned());
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        let trimmed = cur.trim_matches(['.', '\'']);
        if !trimmed.is_empty() {
            tokens.push(trimmed.to_owned());
        }
    }
    tokens
}

fn content_tokens(text: &str) -> BTreeSet<String> {
    tokenize_raw(text)
        .into_iter()
        .filter(|t| !is_stopword(t) && !is_negation_token(t))
        .map(|t| stem_light(&t))
        .collect()
}

fn non_numeric_topic_tokens(text: &str) -> BTreeSet<String> {
    content_tokens(text)
        .into_iter()
        .filter(|t| !t.chars().any(|c| c.is_ascii_digit()))
        .collect()
}

fn extract_numbers(text: &str) -> BTreeSet<String> {
    tokenize_raw(text)
        .into_iter()
        .filter(|t| t.chars().any(|c| c.is_ascii_digit()))
        .collect()
}

fn has_negation(text: &str) -> bool {
    tokenize_raw(text).iter().any(|t| is_negation_token(t))
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.union(b).count();
    if union == 0 {
        0.0
    } else {
        inter as f32 / union as f32
    }
}

fn claims_contradict(a: &str, b: &str) -> bool {
    let topic_a = non_numeric_topic_tokens(a);
    let topic_b = non_numeric_topic_tokens(b);
    let shared_topic = topic_a.intersection(&topic_b).count();
    if shared_topic < 2 {
        return false;
    }
    let topic_overlap = jaccard(&topic_a, &topic_b);
    if topic_overlap >= POLARITY_CONTRADICTION_OVERLAP && has_negation(a) != has_negation(b) {
        return true;
    }
    if topic_overlap >= NUMERIC_CONTRADICTION_OVERLAP {
        let nums_a = extract_numbers(a);
        let nums_b = extract_numbers(b);
        if !nums_a.is_empty() && !nums_b.is_empty() && nums_a != nums_b {
            let only_a = nums_a.difference(&nums_b).count();
            let only_b = nums_b.difference(&nums_a).count();
            if only_a > 0 && only_b > 0 {
                return true;
            }
        }
    }
    false
}

/// Verifies every candidate claim deterministically against `sources`, clusters agreeing
/// supported claims across distinct sources, flags contradictions and unsupported claims,
/// and assigns conservative confidence levels.
#[must_use]
pub fn verify_and_cluster_claims(
    session_id: &ResearchSessionId,
    candidates: &[CandidateClaim],
    sources: &[ResearchSourceRecord],
    now_secs: i64,
) -> Vec<ResearchClaimRecord> {
    let source_map: HashMap<&str, &ResearchSourceRecord> =
        sources.iter().map(|s| (s.id.as_str(), s)).collect();

    let mut supported: Vec<ResearchClaimRecord> = Vec::new();
    let mut unsupported: Vec<ResearchClaimRecord> = Vec::new();

    for cand in candidates {
        let claim_text = cand.claim_text.trim();
        if claim_text.is_empty() {
            continue;
        }
        let Some(src) = source_map.get(cand.source_id.as_str()).copied() else {
            unsupported.push(ResearchClaimRecord {
                id: ResearchClaimId::new_ulid(),
                session_id: session_id.clone(),
                claim_text: claim_text.to_owned(),
                verification_status: ClaimVerificationStatus::Unsupported,
                confidence: ConfidenceLevel::Low,
                citations: Vec::new(),
                contradicting_source_ids: Vec::new(),
                notes: format!("Cited source '{}' not found in session", cand.source_id),
                created_at: now_secs,
            });
            continue;
        };

        let Some((char_start, char_end)) = locate_quote_span(&src.extracted_text, &cand.quote)
        else {
            unsupported.push(ResearchClaimRecord {
                id: ResearchClaimId::new_ulid(),
                session_id: session_id.clone(),
                claim_text: claim_text.to_owned(),
                verification_status: ClaimVerificationStatus::Unsupported,
                confidence: ConfidenceLevel::Low,
                citations: Vec::new(),
                contradicting_source_ids: Vec::new(),
                notes: format!(
                    "Quoted span could not be grounded in source '{}'",
                    src.title
                ),
                created_at: now_secs,
            });
            continue;
        };

        let citation = ClaimCitation {
            source_id: src.id.clone(),
            url: src.final_url.clone(),
            quote: cand.quote.trim().to_owned(),
            char_start,
            char_end,
        };

        // Cluster with an existing non-contradicting supported claim if sufficiently similar.
        let cand_tokens = content_tokens(claim_text);
        let mut merged = false;
        for existing in &mut supported {
            if claims_contradict(&existing.claim_text, claim_text) {
                continue;
            }
            if has_negation(&existing.claim_text) != has_negation(claim_text) {
                continue;
            }
            let existing_tokens = content_tokens(&existing.claim_text);
            if jaccard(&existing_tokens, &cand_tokens) >= CLAIM_CLUSTER_JACCARD_THRESHOLD {
                let dup = existing.citations.iter().any(|c| {
                    c.source_id == citation.source_id
                        && c.char_start == citation.char_start
                        && c.char_end == citation.char_end
                });
                if !dup {
                    existing.citations.push(citation.clone());
                }
                merged = true;
                break;
            }
        }

        if !merged {
            supported.push(ResearchClaimRecord {
                id: ResearchClaimId::new_ulid(),
                session_id: session_id.clone(),
                claim_text: claim_text.to_owned(),
                verification_status: ClaimVerificationStatus::Supported,
                confidence: ConfidenceLevel::Medium,
                citations: vec![citation],
                contradicting_source_ids: Vec::new(),
                notes: String::new(),
                created_at: now_secs,
            });
        }
    }

    // Detect pairwise contradictions across supported claims.
    let len = supported.len();
    for i in 0..len {
        for j in (i + 1)..len {
            if claims_contradict(&supported[i].claim_text, &supported[j].claim_text) {
                let j_sources: Vec<ResearchSourceId> = supported[j]
                    .citations
                    .iter()
                    .map(|c| c.source_id.clone())
                    .collect();
                let i_sources: Vec<ResearchSourceId> = supported[i]
                    .citations
                    .iter()
                    .map(|c| c.source_id.clone())
                    .collect();
                supported[i].verification_status = ClaimVerificationStatus::Contradicted;
                supported[j].verification_status = ClaimVerificationStatus::Contradicted;
                for s in j_sources {
                    if !supported[i].contradicting_source_ids.contains(&s) {
                        supported[i].contradicting_source_ids.push(s);
                    }
                }
                for s in i_sources {
                    if !supported[j].contradicting_source_ids.contains(&s) {
                        supported[j].contradicting_source_ids.push(s);
                    }
                }
                if supported[i].notes.is_empty() {
                    supported[i].notes = "Conflicts with another retrieved source".to_owned();
                }
                if supported[j].notes.is_empty() {
                    supported[j].notes = "Conflicts with another retrieved source".to_owned();
                }
            }
        }
    }

    // Assign conservative confidence strictly from evidence status and distinct source count.
    for claim in &mut supported {
        claim.confidence = match claim.verification_status {
            ClaimVerificationStatus::Contradicted | ClaimVerificationStatus::Unsupported => {
                ConfidenceLevel::Low
            }
            ClaimVerificationStatus::Supported => {
                let distinct: BTreeSet<&str> = claim
                    .citations
                    .iter()
                    .map(|c| c.source_id.as_str())
                    .collect();
                if distinct.len() >= 2 {
                    ConfidenceLevel::High
                } else {
                    ConfidenceLevel::Medium
                }
            }
        };
    }

    supported.extend(unsupported);
    supported
}

/// Computes compact summary counters from sources and verified claims.
#[must_use]
pub fn compute_summary(
    sources: &[ResearchSourceRecord],
    claims: &[ResearchClaimRecord],
) -> ResearchSummary {
    let mut summary = ResearchSummary {
        total_sources: sources.len(),
        ..ResearchSummary::default()
    };
    for c in claims {
        match c.verification_status {
            ClaimVerificationStatus::Supported => {
                summary.supported_claims += 1;
                match c.confidence {
                    ConfidenceLevel::High => summary.high_confidence_claims += 1,
                    ConfidenceLevel::Medium => summary.medium_confidence_claims += 1,
                    ConfidenceLevel::Low => {}
                }
            }
            ClaimVerificationStatus::Contradicted => summary.contradicted_claims += 1,
            ClaimVerificationStatus::Unsupported => summary.unsupported_claims += 1,
        }
    }
    summary
}

/// Renders the complete deterministic Markdown report with inline `[S#]` citations,
/// Claims Ledger, Contradictions, Unsupported Claims, and numbered Sources table.
#[must_use]
pub fn render_research_markdown(report: &ResearchReport) -> String {
    let mut ref_labels: BTreeMap<&str, String> = BTreeMap::new();
    for (idx, src) in report.sources.iter().enumerate() {
        ref_labels.insert(src.id.as_str(), format!("S{}", idx + 1));
    }

    let mut out = String::new();
    out.push_str(&format!("# Research Report: {}\n\n", report.session.topic));
    out.push_str(&format!(
        "- **Status:** {}\n- **Retrieval Mode:** {}\n- **Sources:** {} | **Verified Claims:** {} ({} high, {} medium) | **Contradicted:** {} | **Unsupported:** {}\n\n",
        report.session.status.label(),
        report.session.retrieval_mode.label(),
        report.session.summary.total_sources,
        report.session.summary.supported_claims,
        report.session.summary.high_confidence_claims,
        report.session.summary.medium_confidence_claims,
        report.session.summary.contradicted_claims,
        report.session.summary.unsupported_claims,
    ));

    out.push_str("## Executive Summary\n\n");
    if report.narrative.trim().is_empty() {
        if report.sources.is_empty() {
            out.push_str("No verifiable web sources were retrieved for this query within the approved budget.\n\n");
        } else {
            out.push_str("See the verified claims ledger and cited sources below.\n\n");
        }
    } else {
        out.push_str(report.narrative.trim());
        out.push_str("\n\n");
    }

    out.push_str("## Verified Claims\n\n");
    let supported: Vec<&ResearchClaimRecord> = report
        .claims
        .iter()
        .filter(|c| c.verification_status == ClaimVerificationStatus::Supported)
        .collect();
    if supported.is_empty() {
        out.push_str("_No grounded claims verified._\n\n");
    } else {
        for claim in supported {
            let cites = format_cite_tags(&claim.citations, &ref_labels);
            out.push_str(&format!(
                "- **[{}]** {} {}\n",
                claim.confidence.label(),
                claim.claim_text,
                cites
            ));
            for c in &claim.citations {
                let tag = ref_labels
                    .get(c.source_id.as_str())
                    .map_or("?", String::as_str);
                out.push_str(&format!("  > \"{}\"\n  > — [{tag}]\n", c.quote));
            }
        }
        out.push('\n');
    }

    out.push_str("## Contradictions & Conflicts\n\n");
    let contradicted: Vec<&ResearchClaimRecord> = report
        .claims
        .iter()
        .filter(|c| c.verification_status == ClaimVerificationStatus::Contradicted)
        .collect();
    if contradicted.is_empty() {
        out.push_str("_No contradictions detected across retrieved sources._\n\n");
    } else {
        for claim in contradicted {
            let cites = format_cite_tags(&claim.citations, &ref_labels);
            let contra_tags: Vec<String> = claim
                .contradicting_source_ids
                .iter()
                .filter_map(|sid| ref_labels.get(sid.as_str()).map(|t| format!("[{t}]")))
                .collect();
            out.push_str(&format!(
                "- **[Contradicted]** {} {} (conflicts with {})\n",
                claim.claim_text,
                cites,
                if contra_tags.is_empty() {
                    "another source".to_owned()
                } else {
                    contra_tags.join(", ")
                }
            ));
        }
        out.push('\n');
    }

    out.push_str("## Unsupported / Unverified Claims\n\n");
    let unsupported: Vec<&ResearchClaimRecord> = report
        .claims
        .iter()
        .filter(|c| c.verification_status == ClaimVerificationStatus::Unsupported)
        .collect();
    if unsupported.is_empty() {
        out.push_str("_None._\n\n");
    } else {
        for claim in unsupported {
            let note = if claim.notes.is_empty() {
                "Missing grounded quote"
            } else {
                claim.notes.as_str()
            };
            out.push_str(&format!("- {} ({note})\n", claim.claim_text));
        }
        out.push('\n');
    }

    out.push_str("## Sources\n\n");
    if report.sources.is_empty() {
        out.push_str("_No sources collected._\n");
    } else {
        out.push_str("| Ref | Title | URL | SHA-256 | Fetched |\n");
        out.push_str("| --- | --- | --- | --- | --- |\n");
        for src in &report.sources {
            let tag = ref_labels.get(src.id.as_str()).map_or("?", String::as_str);
            let title = src.title.replace('|', "\\|");
            let sha_short: String = src.content_sha256.chars().take(12).collect();
            out.push_str(&format!(
                "| [{tag}] | {title} | {} | `{sha_short}` | {} |\n",
                src.final_url, src.fetched_at
            ));
        }
    }
    out
}

fn format_cite_tags(citations: &[ClaimCitation], ref_labels: &BTreeMap<&str, String>) -> String {
    let mut tags: Vec<String> = Vec::new();
    for c in citations {
        if let Some(tag) = ref_labels.get(c.source_id.as_str()) {
            let formatted = format!("[{tag}]");
            if !tags.contains(&formatted) {
                tags.push(formatted);
            }
        }
    }
    tags.join(" ")
}

/// Renders the full versioned JSON report (`schema_version == 1`).
pub fn render_research_json(report: &ResearchReport) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(report)
}
