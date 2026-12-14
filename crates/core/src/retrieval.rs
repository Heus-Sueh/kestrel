//! Vector Retrieval, Persistent Embedding Cache, Incremental Indexing, and Hybrid RRF (`M10.6c`).
//!
//! Combines SQLite FTS5 lexical retrieval with optional dense vector retrieval via Reciprocal
//! Rank Fusion (`RRF`) while degrading cleanly to pure FTS5 with zero errors whenever no
//! embedding provider or model is configured.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::chat_service::unix_timestamp_secs;
use crate::domain::{ModelId, ModelInfo, ProjectChunkHit};
use crate::error::StorageError;
use crate::ports::provider::{EmbeddingProvider, RerankProvider};
use crate::ports::storage::VectorStore;

/// Default Reciprocal Rank Fusion constant (`k = 60.0`, standard Cormack et al.).
pub const DEFAULT_RRF_K: f32 = 60.0;

/// One persisted embedding vector scoped to a project, session, or memory namespace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorEntry {
    /// Stable document/chunk identifier (e.g. `"project_chunk:<file_id>:<chunk_idx>"`).
    pub id: String,
    /// Isolation scope key (e.g. `"project:<project_id>"` or `"session:<conversation_id>"`).
    pub scope_key: String,
    /// SHA-256 hex digest of the indexed text for incremental change detection and cache lookup.
    pub content_sha256: String,
    /// Embedding model identifier used to generate `embedding`.
    pub model_id: String,
    /// Dense float32 embedding vector.
    pub embedding: Vec<f32>,
    /// Optional structured JSON metadata (filename, chunk_index, source path, etc.).
    pub metadata_json: String,
    pub updated_at: i64,
}

/// Ranked vector similarity match returned by [`VectorStore::search_similar`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorSearchHit {
    pub id: String,
    pub score: f32,
    pub metadata_json: String,
}

/// Document input supplied to [`IncrementalVectorIndexer::index_documents`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexableDocument {
    pub id: String,
    pub content: String,
    pub content_sha256: String,
    pub metadata_json: String,
}

/// Deterministic summary reported by [`IncrementalVectorIndexer::index_documents`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncrementalIndexReport {
    pub total_documents: usize,
    pub skipped_unchanged: usize,
    pub cache_hits: usize,
    pub freshly_embedded: usize,
    pub degraded_no_provider: bool,
}

/// Fused hybrid retrieval match combining lexical FTS5 and semantic vector search via RRF.
#[derive(Debug, Clone, PartialEq)]
pub struct HybridRetrievalHit {
    pub id: String,
    pub rrf_score: f32,
    pub lexical_rank: Option<usize>,
    pub vector_rank: Option<usize>,
}

/// Computes cosine similarity between two `f32` vectors, returning `0.0` on empty, zero-norm,
/// or mismatched-dimension inputs.
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f64::EPSILON || !denom.is_finite() {
        0.0
    } else {
        (dot / denom) as f32
    }
}

/// Encodes a slice of `f32` values into deterministic little-endian bytes without `unsafe`.
#[must_use]
pub fn pack_f32_le(values: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len().saturating_mul(4));
    for &v in values {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

/// Decodes little-endian bytes back into `Vec<f32>`, returning `None` if length is not divisible by 4.
#[must_use]
pub fn unpack_f32_le(bytes: &[u8]) -> Option<Vec<f32>> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len());
    for &arr in chunks {
        out.push(f32::from_le_bytes(arr));
    }
    Some(out)
}

/// Performs deterministic Reciprocal Rank Fusion (`score = sum(1 / (k + rank_1based))`)
/// over ranked lexical document IDs and ranked semantic [`VectorSearchHit`]s.
#[must_use]
pub fn rrf_fuse(
    lexical_ids: &[String],
    vector_hits: &[VectorSearchHit],
    k: f32,
    top_k: usize,
) -> Vec<HybridRetrievalHit> {
    let k = if k.is_finite() && k > 0.0 {
        k
    } else {
        DEFAULT_RRF_K
    };
    let mut scores: HashMap<String, (f32, Option<usize>, Option<usize>)> = HashMap::new();

    for (rank, id) in lexical_ids.iter().enumerate() {
        let contrib = 1.0_f32 / (k + (rank + 1) as f32);
        let entry = scores.entry(id.clone()).or_insert((0.0, None, None));
        entry.0 += contrib;
        entry.1 = Some(rank + 1);
    }

    for (rank, hit) in vector_hits.iter().enumerate() {
        let contrib = 1.0_f32 / (k + (rank + 1) as f32);
        let entry = scores.entry(hit.id.clone()).or_insert((0.0, None, None));
        entry.0 += contrib;
        entry.2 = Some(rank + 1);
    }

    let mut fused: Vec<HybridRetrievalHit> = scores
        .into_iter()
        .map(
            |(id, (rrf_score, lexical_rank, vector_rank))| HybridRetrievalHit {
                id,
                rrf_score,
                lexical_rank,
                vector_rank,
            },
        )
        .collect();
    fused.sort_by(|a, b| {
        b.rrf_score
            .total_cmp(&a.rrf_score)
            .then_with(|| a.id.cmp(&b.id))
    });
    if top_k > 0 && fused.len() > top_k {
        fused.truncate(top_k);
    }
    fused
}

/// Incremental indexer backed by [`VectorStore`] and its persistent content-addressed
/// embedding cache (`(content_sha256, model_id)`).
pub struct IncrementalVectorIndexer {
    store: Arc<dyn VectorStore>,
}

impl IncrementalVectorIndexer {
    #[must_use]
    pub fn new(store: Arc<dyn VectorStore>) -> Self {
        Self { store }
    }

    /// Indexes `docs` under `scope_key`, skipping unchanged documents and reusing cached
    /// embeddings whenever possible. Degrades cleanly with zero errors when `embedder` or
    /// `model_id` is absent or the embedding call fails.
    pub async fn index_documents(
        &self,
        scope_key: &str,
        docs: &[IndexableDocument],
        embedder: Option<&dyn EmbeddingProvider>,
        model_id: Option<&ModelId>,
        cancel: CancellationToken,
    ) -> Result<IncrementalIndexReport, StorageError> {
        let mut report = IncrementalIndexReport {
            total_documents: docs.len(),
            ..Default::default()
        };
        let (Some(embedder), Some(model_id)) = (embedder, model_id) else {
            report.degraded_no_provider = true;
            return Ok(report);
        };

        let mut pending_embed: Vec<&IndexableDocument> = Vec::new();
        let now = unix_timestamp_secs();

        for doc in docs {
            if let Some(existing_sha) = self
                .store
                .get_indexed_sha256(&doc.id, model_id.as_str())
                .await?
                && existing_sha == doc.content_sha256
            {
                report.skipped_unchanged += 1;
                continue;
            }

            if let Some(cached_vec) = self
                .store
                .get_cached_embedding(&doc.content_sha256, model_id.as_str())
                .await?
            {
                self.store
                    .upsert_vector(VectorEntry {
                        id: doc.id.clone(),
                        scope_key: scope_key.to_owned(),
                        content_sha256: doc.content_sha256.clone(),
                        model_id: model_id.as_str().to_owned(),
                        embedding: cached_vec,
                        metadata_json: doc.metadata_json.clone(),
                        updated_at: now,
                    })
                    .await?;
                report.cache_hits += 1;
                continue;
            }

            pending_embed.push(doc);
        }

        if pending_embed.is_empty() {
            return Ok(report);
        }

        let inputs: Vec<String> = pending_embed
            .iter()
            .map(|d| format_embedding_document(model_id.as_str(), &d.content))
            .collect();
        let embeddings = match embedder.embed(model_id, &inputs, cancel).await {
            Ok(vecs) if vecs.len() == pending_embed.len() => vecs,
            Ok(_) | Err(_) => {
                // Graceful fallback: indexing degrades cleanly without breaking FTS5.
                report.degraded_no_provider = true;
                return Ok(report);
            }
        };

        for (doc, embedding) in pending_embed.into_iter().zip(embeddings) {
            if embedding.is_empty() {
                continue;
            }
            self.store
                .put_cached_embedding(&doc.content_sha256, model_id.as_str(), embedding.clone())
                .await?;
            self.store
                .upsert_vector(VectorEntry {
                    id: doc.id.clone(),
                    scope_key: scope_key.to_owned(),
                    content_sha256: doc.content_sha256.clone(),
                    model_id: model_id.as_str().to_owned(),
                    embedding,
                    metadata_json: doc.metadata_json.clone(),
                    updated_at: now,
                })
                .await?;
            report.freshly_embedded += 1;
        }

        Ok(report)
    }
}

/// Hybrid retriever combining FTS5 lexical project hits with optional dense vector similarity
/// via Reciprocal Rank Fusion (`RRF`), falling back seamlessly to FTS5 when embeddings are absent.
pub struct HybridRetriever {
    store: Arc<dyn VectorStore>,
}

impl HybridRetriever {
    #[must_use]
    pub fn new(store: Arc<dyn VectorStore>) -> Self {
        Self { store }
    }

    /// Re-ranks and augments `lexical_hits` using semantic similarity in `scope_key` when an
    /// embedding provider/model is available; otherwise returns `lexical_hits` untouched.
    #[expect(clippy::too_many_arguments)]
    pub async fn retrieve_project_chunks(
        &self,
        scope_key: &str,
        query: &str,
        lexical_hits: Vec<ProjectChunkHit>,
        embedder: Option<&dyn EmbeddingProvider>,
        model_id: Option<&ModelId>,
        top_k: usize,
        cancel: CancellationToken,
    ) -> Vec<ProjectChunkHit> {
        self.retrieve_project_chunks_with_rerank(
            scope_key,
            query,
            lexical_hits,
            embedder,
            model_id,
            None,
            None,
            top_k,
            cancel,
        )
        .await
    }

    /// Hybrid FTS5 + dense vector RRF retrieval with optional cross-encoder reranking
    /// (e.g. `bge-reranker-v2-m3-GGUF` or `Qwen3-Reranker-0.6B-GGUF`). Degrades seamlessly
    /// at every stage so missing or busy auxiliary models never fail retrieval.
    #[expect(clippy::too_many_arguments)]
    pub async fn retrieve_project_chunks_with_rerank(
        &self,
        scope_key: &str,
        query: &str,
        lexical_hits: Vec<ProjectChunkHit>,
        embedder: Option<&dyn EmbeddingProvider>,
        model_id: Option<&ModelId>,
        reranker: Option<&dyn RerankProvider>,
        rerank_model_id: Option<&ModelId>,
        top_k: usize,
        cancel: CancellationToken,
    ) -> Vec<ProjectChunkHit> {
        if query.trim().is_empty() {
            return truncate_hits(lexical_hits, top_k);
        }

        let candidate_limit = if reranker.is_some() && rerank_model_id.is_some() {
            top_k.max(8)
        } else {
            top_k
        };

        let fused_candidates = if let (Some(embedder), Some(model_id)) = (embedder, model_id) {
            let formatted_query = format_embedding_query(model_id.as_str(), query);
            match embedder
                .embed(model_id, &[formatted_query], cancel.clone())
                .await
            {
                Ok(mut vecs) if !vecs.is_empty() && !vecs[0].is_empty() => {
                    let query_vec = vecs.remove(0);
                    match self
                        .store
                        .search_similar(scope_key, model_id.as_str(), &query_vec, top_k.max(8))
                        .await
                    {
                        Ok(vector_hits) if !vector_hits.is_empty() => {
                            let mut by_id: HashMap<String, ProjectChunkHit> = HashMap::new();
                            let mut lexical_ids = Vec::with_capacity(lexical_hits.len());
                            for hit in lexical_hits {
                                let key = format!("{}:{}", hit.file_id.as_str(), hit.chunk_index);
                                lexical_ids.push(key.clone());
                                by_id.insert(key, hit);
                            }

                            for vhit in &vector_hits {
                                if !by_id.contains_key(&vhit.id)
                                    && let Ok(parsed) =
                                        serde_json::from_str::<ProjectChunkHit>(&vhit.metadata_json)
                                {
                                    by_id.insert(vhit.id.clone(), parsed);
                                }
                            }

                            let fused = rrf_fuse(
                                &lexical_ids,
                                &vector_hits,
                                DEFAULT_RRF_K,
                                candidate_limit,
                            );
                            fused
                                .into_iter()
                                .filter_map(|item| by_id.remove(&item.id))
                                .collect()
                        }
                        _ => truncate_hits(lexical_hits, candidate_limit),
                    }
                }
                _ => truncate_hits(lexical_hits, candidate_limit),
            }
        } else {
            truncate_hits(lexical_hits, candidate_limit)
        };

        if let (Some(reranker), Some(rerank_model)) = (reranker, rerank_model_id)
            && fused_candidates.len() > 1
        {
            let docs: Vec<String> = fused_candidates
                .iter()
                .map(|h| format!("{}:\n{}", h.filename, h.content))
                .collect();
            if let Ok(mut scores) = reranker
                .rerank(rerank_model, query, &docs, Some(top_k.max(1)), cancel)
                .await
                && !scores.is_empty()
            {
                scores.sort_by(|a, b| {
                    b.relevance_score
                        .partial_cmp(&a.relevance_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let mut reranked = Vec::with_capacity(top_k.min(fused_candidates.len()));
                let mut used = vec![false; fused_candidates.len()];
                for s in scores {
                    if let Some(hit) = fused_candidates.get(s.index)
                        && !used[s.index]
                    {
                        used[s.index] = true;
                        reranked.push(hit.clone());
                        if top_k > 0 && reranked.len() >= top_k {
                            break;
                        }
                    }
                }
                if !reranked.is_empty() {
                    return reranked;
                }
            }
        }

        truncate_hits(fused_candidates, top_k)
    }
}

/// Applies model-specific document indexing prefixes (e.g. `search_document: ` for `nomic-embed*`).
#[must_use]
pub fn format_embedding_document(model_id: &str, text: &str) -> String {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("nomic-embed") {
        let trimmed = text.trim_start();
        if trimmed.starts_with("search_document:") {
            return text.to_owned();
        }
        return format!("search_document: {text}");
    }
    text.to_owned()
}

/// Applies model-specific query prefixes (`search_query: ` for `nomic-embed*`, instruction format
/// for `qwen3-embedding*`).
#[must_use]
pub fn format_embedding_query(model_id: &str, query: &str) -> String {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("nomic-embed") {
        let trimmed = query.trim_start();
        if trimmed.starts_with("search_query:") {
            return query.to_owned();
        }
        return format!("search_query: {query}");
    }
    if lower.contains("qwen3-embedding") {
        if query.trim_start().starts_with("Instruct:") {
            return query.to_owned();
        }
        return format!(
            "Instruct: Given a search query, retrieve relevant passages that answer the query\nQuery: {query}"
        );
    }
    query.to_owned()
}

/// Returns `true` if `model` is a downloaded/installed embedding model.
#[must_use]
pub fn is_embedding_model(model: &ModelInfo) -> bool {
    if !model.downloaded {
        return false;
    }
    if model
        .labels
        .iter()
        .any(|l| l.eq_ignore_ascii_case("embeddings") || l.eq_ignore_ascii_case("embedding"))
    {
        return true;
    }
    let lower = model.id.as_str().to_ascii_lowercase();
    lower.contains("embed") || lower.contains("minilm")
}

/// Returns `true` if `model` is a downloaded/installed cross-encoder reranking model.
#[must_use]
pub fn is_reranking_model(model: &ModelInfo) -> bool {
    if !model.downloaded {
        return false;
    }
    if model
        .labels
        .iter()
        .any(|l| l.eq_ignore_ascii_case("reranking") || l.eq_ignore_ascii_case("rerank"))
    {
        return true;
    }
    model.id.as_str().to_ascii_lowercase().contains("rerank")
}

/// Deterministically picks the best installed embedding model on a provider, preferring:
/// already-loaded models -> multilingual compact (`nomic-embed-text-v2-moe`, `qwen3-embedding-0.6b`)
/// -> `nomic-embed-text-v1` -> smallest installed embedding model.
#[must_use]
pub fn select_best_installed_embedding_model(models: &[ModelInfo]) -> Option<ModelId> {
    let mut candidates: Vec<&ModelInfo> = models.iter().filter(|m| is_embedding_model(m)).collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        fn rank(m: &ModelInfo) -> (u8, u8, u64, &str) {
            let loaded_rank = if m.loaded { 0 } else { 1 };
            let lower = m.id.as_str().to_ascii_lowercase();
            let family_rank = if lower.contains("nomic-embed-text-v2") {
                0
            } else if lower.contains("qwen3-embedding-0.6b") {
                1
            } else if lower.contains("nomic-embed") {
                2
            } else if lower.contains("bge-") {
                3
            } else if lower.contains("minilm") {
                4
            } else {
                5
            };
            (
                loaded_rank,
                family_rank,
                m.size_bytes.unwrap_or(u64::MAX),
                m.id.as_str(),
            )
        }
        rank(a).cmp(&rank(b))
    });
    candidates.first().map(|m| m.id.clone())
}

/// Deterministically picks the best installed reranking model on a provider, preferring:
/// already-loaded models -> multilingual (`bge-reranker-v2-m3`, `qwen3-reranker-0.6b`)
/// -> `jina-reranker` -> other installed rerankers.
#[must_use]
pub fn select_best_installed_rerank_model(models: &[ModelInfo]) -> Option<ModelId> {
    let mut candidates: Vec<&ModelInfo> = models.iter().filter(|m| is_reranking_model(m)).collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        fn rank(m: &ModelInfo) -> (u8, u8, u64, &str) {
            let loaded_rank = if m.loaded { 0 } else { 1 };
            let lower = m.id.as_str().to_ascii_lowercase();
            let family_rank = if lower.contains("bge-reranker-v2-m3") {
                0
            } else if lower.contains("qwen3-reranker-0.6b") {
                1
            } else if lower.contains("jina-reranker") {
                2
            } else {
                3
            };
            (
                loaded_rank,
                family_rank,
                m.size_bytes.unwrap_or(u64::MAX),
                m.id.as_str(),
            )
        }
        rank(a).cmp(&rank(b))
    });
    candidates.first().map(|m| m.id.clone())
}

fn truncate_hits(mut hits: Vec<ProjectChunkHit>, top_k: usize) -> Vec<ProjectChunkHit> {
    if top_k > 0 && hits.len() > top_k {
        hits.truncate(top_k);
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_and_le_packing_roundtrip_accurately() {
        let a = vec![1.0_f32, 0.0, -0.5, 0.25];
        let packed = pack_f32_le(&a);
        assert_eq!(packed.len(), 16);
        let unpacked = unpack_f32_le(&packed).unwrap();
        assert_eq!(a, unpacked);
        assert!(unpack_f32_le(&[1, 2, 3]).is_none());

        assert!((cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
    }

    #[test]
    fn rrf_fuse_boosts_documents_matching_both_lexical_and_vector_channels() {
        let lex = vec!["doc_a".to_owned(), "doc_b".to_owned(), "doc_c".to_owned()];
        let vec_hits = vec![
            VectorSearchHit {
                id: "doc_b".to_owned(),
                score: 0.95,
                metadata_json: "{}".to_owned(),
            },
            VectorSearchHit {
                id: "doc_d".to_owned(),
                score: 0.90,
                metadata_json: "{}".to_owned(),
            },
        ];
        let fused = rrf_fuse(&lex, &vec_hits, DEFAULT_RRF_K, 4);
        assert_eq!(fused[0].id, "doc_b");
        assert_eq!(fused[0].lexical_rank, Some(2));
        assert_eq!(fused[0].vector_rank, Some(1));
    }
}
