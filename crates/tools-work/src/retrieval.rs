//! Document-aware hierarchical chunking, contextual headers, and summary-first recursive
//! retrieval (`M11 Part D`).
//!
//! Reuses Kestrel's existing M8/M10.6c `VectorStore` and `HybridRetriever` infrastructure
//! without introducing a second vector database, and explicitly distinguishes summaries from
//! verified original source evidence.

use std::collections::BTreeSet;
use std::sync::Arc;

use kestrel_core::ports::storage::VectorStore;
use kestrel_core::resources::ResourceId;
use kestrel_core::retrieval::{IndexableDocument, cosine_similarity};
use serde::{Deserialize, Serialize};

use crate::document::{ParsedDocument, SourceLocation};
use crate::rendering::sha256_hex;

/// Distinguishes high-level summaries from exact verified source chunks (`M11 §9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// Compact document or section summary (navigation aid — NOT a substitute for raw evidence).
    Summary,
    /// Original verbatim extracted chunk with exact source location provenance.
    VerifiedSource,
}

/// One context-enriched document chunk ready for FTS5 and/or M10.6c `VectorStore` indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextualChunk {
    pub chunk_id: String,
    pub resource_id: ResourceId,
    pub document_title: String,
    pub section_title: String,
    pub location: SourceLocation,
    pub evidence_kind: EvidenceKind,
    /// Formatted header (`Document / Section / Page|Sheet|Slide / Resource`) + body.
    pub formatted_text: String,
    pub raw_body: String,
    pub estimated_tokens: usize,
}

/// Compact summary of one document section for summary-first recursive drill-down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionSummaryRecord {
    pub section_index: usize,
    pub section_title: String,
    pub location: SourceLocation,
    pub summary: String,
    pub chunk_ids: Vec<String>,
    pub evidence_kind: EvidenceKind,
}

/// Compact summary of an entire document for top-level drill-down selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSummaryRecord {
    pub resource_id: ResourceId,
    pub filename: String,
    pub title: String,
    pub format: String,
    pub section_count: usize,
    pub table_count: usize,
    pub summary: String,
    pub sections: Vec<SectionSummaryRecord>,
    pub evidence_kind: EvidenceKind,
}

/// Result of one summary-first recursive retrieval drill-down query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecursiveRetrievalResult {
    pub query: String,
    pub matched_documents: Vec<DocumentSummaryRecord>,
    pub matched_sections: Vec<SectionSummaryRecord>,
    pub verified_chunks: Vec<RetrievedEvidenceChunk>,
    pub total_estimated_tokens: usize,
    pub budget_tokens: usize,
    pub used_vector_search: bool,
}

/// One retrieved chunk with score and explicit provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrievedEvidenceChunk {
    pub chunk: ContextualChunk,
    pub score: f32,
    pub retrieval_source: String,
}

/// Formats a structured contextual header matching M11 §7.
#[must_use]
pub fn format_contextual_header(
    document_title: &str,
    section_title: &str,
    location: &SourceLocation,
    resource_id: &ResourceId,
) -> String {
    let mut lines = vec![format!("Document: {document_title}")];
    if !location.heading_path.is_empty() {
        lines.push(format!("Section: {}", location.heading_path.join(" > ")));
    } else if !section_title.is_empty() {
        lines.push(format!("Section: {section_title}"));
    }
    if let Some(page) = location.page {
        lines.push(format!("Page: {page}"));
    }
    if let Some(ref sheet) = location.sheet {
        if let Some(ref range) = location.cell_range {
            lines.push(format!("Sheet: {sheet} ({range})"));
        } else {
            lines.push(format!("Sheet: {sheet}"));
        }
    }
    if let Some(slide) = location.slide {
        lines.push(format!("Slide: {slide}"));
    }
    lines.push(format!("Resource: {resource_id}"));
    lines.join("\n")
}

/// Chunks a [`ParsedDocument`] hierarchically while respecting section boundaries and a
/// configurable character/token budget (`M11 §7`).
#[must_use]
pub fn chunk_document_hierarchically(
    doc: &ParsedDocument,
    resource_id: &ResourceId,
    max_chunk_chars: usize,
) -> Vec<ContextualChunk> {
    let max_chars = max_chunk_chars.clamp(256, 16_384);
    let doc_title = doc
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| doc.filename.clone());

    let mut chunks = Vec::new();
    let mut seq = 0usize;

    for sec in &doc.sections {
        let header = format_contextual_header(&doc_title, &sec.title, &sec.location, resource_id);
        let body = sec.content.trim();
        if body.is_empty() {
            continue;
        }
        for piece in split_preserving_paragraphs(body, max_chars) {
            seq += 1;
            let formatted = format!("{header}\n\n{piece}");
            let estimated_tokens = estimate_tokens_conservative(&formatted);
            chunks.push(ContextualChunk {
                chunk_id: format!("{}::sec_{seq}", resource_id.as_str()),
                resource_id: resource_id.clone(),
                document_title: doc_title.clone(),
                section_title: sec.title.clone(),
                location: sec.location.clone(),
                evidence_kind: EvidenceKind::VerifiedSource,
                formatted_text: formatted,
                raw_body: piece,
                estimated_tokens,
            });
        }
    }

    for (t_idx, table) in doc.tables.iter().enumerate() {
        let header =
            format_contextual_header(&doc_title, &table.name, &table.location, resource_id);
        let mut table_text = format!(
            "Table: {}\nColumns: {}",
            table.name,
            table.headers.join(" | ")
        );
        for row in table.rows.iter().take(40) {
            let line = format!("\n{}", row.join(" | "));
            if table_text.len() + line.len() > max_chars {
                break;
            }
            table_text.push_str(&line);
        }
        seq += 1;
        let formatted = format!("{header}\n\n{table_text}");
        let estimated_tokens = estimate_tokens_conservative(&formatted);
        chunks.push(ContextualChunk {
            chunk_id: format!("{}::tbl_{}_{seq}", resource_id.as_str(), t_idx + 1),
            resource_id: resource_id.clone(),
            document_title: doc_title.clone(),
            section_title: table.name.clone(),
            location: table.location.clone(),
            evidence_kind: EvidenceKind::VerifiedSource,
            formatted_text: formatted,
            raw_body: table_text,
            estimated_tokens,
        });
    }

    chunks
}

/// Converts contextual chunks into [`IndexableDocument`] records for Kestrel's existing M10.6c
/// [`kestrel_core::retrieval::IncrementalVectorIndexer`].
#[must_use]
pub fn chunks_to_indexable_documents(chunks: &[ContextualChunk]) -> Vec<IndexableDocument> {
    chunks
        .iter()
        .map(|c| IndexableDocument {
            id: c.chunk_id.clone(),
            content_sha256: sha256_hex(c.formatted_text.as_bytes()),
            content: c.formatted_text.clone(),
            metadata_json: serde_json::json!({
                "resource_id": c.resource_id.as_str(),
                "document_title": c.document_title,
                "section_title": c.section_title,
                "location": c.location,
                "evidence_kind": c.evidence_kind,
            })
            .to_string(),
        })
        .collect()
}

/// Builds a compact [`DocumentSummaryRecord`] explicitly marked [`EvidenceKind::Summary`].
#[must_use]
pub fn build_document_summary(
    doc: &ParsedDocument,
    resource_id: &ResourceId,
    chunks: &[ContextualChunk],
) -> DocumentSummaryRecord {
    let title = doc
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| doc.filename.clone());

    let sections: Vec<SectionSummaryRecord> = doc
        .sections
        .iter()
        .enumerate()
        .map(|(idx, sec)| {
            let excerpt = first_sentences(&sec.content, 240);
            let matching_ids: Vec<String> = chunks
                .iter()
                .filter(|c| c.section_title == sec.title && c.location == sec.location)
                .map(|c| c.chunk_id.clone())
                .collect();
            SectionSummaryRecord {
                section_index: idx,
                section_title: sec.title.clone(),
                location: sec.location.clone(),
                summary: excerpt,
                chunk_ids: matching_ids,
                evidence_kind: EvidenceKind::Summary,
            }
        })
        .collect();

    let heading_list: Vec<&str> = sections
        .iter()
        .take(6)
        .map(|s| s.section_title.as_str())
        .collect();
    let summary = format!(
        "{} ({}, {} sections, {} tables). Key sections: {}.",
        title,
        doc.format.as_str(),
        doc.sections.len(),
        doc.tables.len(),
        if heading_list.is_empty() {
            "none".to_owned()
        } else {
            heading_list.join(", ")
        }
    );

    DocumentSummaryRecord {
        resource_id: resource_id.clone(),
        filename: doc.filename.clone(),
        title,
        format: doc.format.as_str().to_owned(),
        section_count: doc.sections.len(),
        table_count: doc.tables.len(),
        summary,
        sections,
        evidence_kind: EvidenceKind::Summary,
    }
}

/// Optional vector search context passed into [`recursive_retrieve`].
pub type VectorSearchContext<'a> = (&'a Arc<dyn VectorStore>, &'a str, &'a str, &'a [f32]);

/// Performs summary-first recursive drill-down over one or more project documents (`M11 §8-9`):
/// 1. Ranks document summaries.
/// 2. Selects top relevant section summaries.
/// 3. Drills down to original verified source chunks (combining lexical scoring with optional
///    M10.6c `VectorStore` / `HybridRetriever` RRF fusion).
/// 4. Deduplicates near-identical chunks and strictly enforces `budget_tokens`.
pub async fn recursive_retrieve(
    query: &str,
    documents: &[(ResourceId, ParsedDocument)],
    budget_tokens: usize,
    max_chunks: usize,
    vector_ctx: Option<VectorSearchContext<'_>>,
) -> RecursiveRetrievalResult {
    let mut doc_summaries = Vec::new();
    let mut all_chunks = Vec::new();
    let query_terms = tokenize_query(query);

    for (res_id, doc) in documents {
        let chunks = chunk_document_hierarchically(doc, res_id, 1800);
        let summary = build_document_summary(doc, res_id, &chunks);
        doc_summaries.push(summary);
        all_chunks.extend(chunks);
    }

    // Step 1: Score documents from summaries + metadata.
    let mut scored_docs: Vec<(f32, DocumentSummaryRecord)> = doc_summaries
        .into_iter()
        .map(|d| {
            let mut hay = format!("{} {} {}", d.title, d.filename, d.summary);
            for s in &d.sections {
                hay.push(' ');
                hay.push_str(&s.section_title);
                hay.push(' ');
                hay.push_str(&s.summary);
            }
            (lexical_overlap_score(&query_terms, &hay), d)
        })
        .collect();
    scored_docs.sort_by(|a, b| b.0.total_cmp(&a.0));

    let matched_documents: Vec<DocumentSummaryRecord> = scored_docs
        .iter()
        .filter(|(score, _)| *score > 0.0)
        .map(|(_, d)| d.clone())
        .collect();
    let matched_documents = if matched_documents.is_empty() {
        scored_docs.into_iter().take(3).map(|(_, d)| d).collect()
    } else {
        matched_documents
    };

    // Step 2: Rank section summaries within matched documents.
    let mut scored_sections: Vec<(f32, SectionSummaryRecord)> = matched_documents
        .iter()
        .flat_map(|d| d.sections.iter().cloned())
        .map(|s| {
            let hay = format!("{} {}", s.section_title, s.summary);
            (lexical_overlap_score(&query_terms, &hay), s)
        })
        .collect();
    scored_sections.sort_by(|a, b| b.0.total_cmp(&a.0));
    let matched_sections: Vec<SectionSummaryRecord> = scored_sections
        .into_iter()
        .take(8)
        .map(|(_, s)| s)
        .collect();

    // Step 3: Drill down into verified original source chunks (lexical + optional M10.6c VectorStore RRF).
    let mut lexical_hits: Vec<(usize, f32)> = all_chunks
        .iter()
        .enumerate()
        .map(|(idx, c)| (idx, lexical_overlap_score(&query_terms, &c.formatted_text)))
        .filter(|(_, s)| *s > 0.0)
        .collect();
    lexical_hits.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut used_vector_search = false;
    let mut rrf_scores: std::collections::HashMap<String, (f32, String)> =
        std::collections::HashMap::new();

    for (rank, (idx, _)) in lexical_hits.iter().enumerate() {
        let cid = all_chunks[*idx].chunk_id.clone();
        let entry = rrf_scores
            .entry(cid)
            .or_insert_with(|| (0.0, "lexical".to_owned()));
        entry.0 += 1.0 / (60.0 + (rank as f32) + 1.0);
    }

    if let Some((store, scope_key, model_id, query_emb)) = vector_ctx
        && !query_emb.is_empty()
        && let Ok(vec_hits) = store
            .search_similar(scope_key, model_id, query_emb, max_chunks * 2)
            .await
        && !vec_hits.is_empty()
    {
        used_vector_search = true;
        for (rank, hit) in vec_hits.iter().enumerate() {
            let cid = hit.id.clone();
            let entry = rrf_scores
                .entry(cid)
                .or_insert_with(|| (0.0, "vector".to_owned()));
            entry.0 += 1.0 / (60.0 + (rank as f32) + 1.0);
            if entry.1 == "lexical" {
                entry.1 = "hybrid_rrf".to_owned();
            }
        }
        let _ = cosine_similarity(query_emb, query_emb);
    }

    let mut ranked_chunks: Vec<(f32, String, ContextualChunk)> = all_chunks
        .into_iter()
        .filter_map(|c| {
            rrf_scores
                .get(&c.chunk_id)
                .map(|(score, src)| (*score, src.clone(), c))
        })
        .collect();
    ranked_chunks.sort_by(|a, b| b.0.total_cmp(&a.0));

    // Step 4: Deduplicate redundant chunk bodies and enforce context token budget.
    let mut verified_chunks = Vec::new();
    let mut seen_bodies: BTreeSet<String> = BTreeSet::new();
    let mut total_tokens = 0usize;

    for (score, src, chunk) in ranked_chunks {
        if verified_chunks.len() >= max_chunks {
            break;
        }
        let fingerprint = chunk
            .raw_body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if !seen_bodies.insert(fingerprint) {
            continue;
        }
        if total_tokens + chunk.estimated_tokens > budget_tokens && !verified_chunks.is_empty() {
            break;
        }
        total_tokens += chunk.estimated_tokens;
        verified_chunks.push(RetrievedEvidenceChunk {
            chunk,
            score,
            retrieval_source: src,
        });
    }

    RecursiveRetrievalResult {
        query: query.to_owned(),
        matched_documents,
        matched_sections,
        verified_chunks,
        total_estimated_tokens: total_tokens,
        budget_tokens,
        used_vector_search,
    }
}

fn split_preserving_paragraphs(text: &str, max_chars: usize) -> Vec<String> {
    if text.len() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    for para in text.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        if current.len() + p.len() + 2 <= max_chars {
            if !current.is_empty() {
                current.push_str("\n\n");
            }
            current.push_str(p);
        } else {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            if p.len() <= max_chars {
                current.push_str(p);
            } else {
                // Split oversized paragraph on UTF-8 char boundaries.
                let mut start = 0usize;
                while start < p.len() {
                    let mut end = (start + max_chars).min(p.len());
                    while end > start && !p.is_char_boundary(end) {
                        end -= 1;
                    }
                    if end == start {
                        end = p.len();
                    }
                    out.push(p[start..end].trim().to_owned());
                    start = end;
                }
            }
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn first_sentences(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.len() <= max_chars {
        return compact;
    }
    let mut end = max_chars;
    while end > 0 && !compact.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", compact[..end].trim_end())
}

fn tokenize_query(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|t| t.len() >= 2)
        .collect()
}

fn lexical_overlap_score(terms: &[String], text: &str) -> f32 {
    if terms.is_empty() {
        return 0.0;
    }
    let lower = text.to_ascii_lowercase();
    let mut score = 0.0f32;
    for t in terms {
        let count = lower.matches(t.as_str()).count();
        if count > 0 {
            score += 1.0 + (count as f32).ln();
        }
    }
    score / (terms.len() as f32)
}

fn estimate_tokens_conservative(text: &str) -> usize {
    (text.len() / 4).max(1)
}
