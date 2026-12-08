//! Repository indexing (`.gitignore`-aware), fast regex/textual code search,
//! Hybrid Search (lexical + semantic cosine via Reciprocal Rank Fusion), and Reranking integration.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use kestrel_core::ports::provider::RerankScore;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::ast::{FileHierarchySummary, summarize_file_hierarchy};
use crate::policy::{CodingToolError, MAX_READ_FILE_BYTES, WorkspacePolicy, path_to_posix};

/// One line hit returned by [`search_code`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSearchHit {
    pub rel_path: String,
    pub line_number: usize,
    pub line_text: String,
}

/// Indexed repository file entry for lexical/hybrid retrieval and hierarchical summarization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedRepoFile {
    pub rel_path: String,
    pub size_bytes: u64,
    pub line_count: usize,
}

/// Ranked candidate produced by lexical, semantic, or RRF hybrid search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HybridSearchHit {
    pub id: String,
    pub score: f32,
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
}

/// Lists non-ignored files inside the workspace bounded by `max_files`.
pub fn index_repository_files(
    policy: &WorkspacePolicy,
    sub_rel: Option<&str>,
    max_files: usize,
) -> Result<Vec<IndexedRepoFile>, CodingToolError> {
    let start_dir = if let Some(rel) = sub_rel.filter(|s| !s.trim().is_empty() && *s != ".") {
        policy.resolve_read_path(rel)?.0
    } else {
        policy.root().to_path_buf()
    };

    let mut files = Vec::new();
    let iter = WalkDir::new(&start_dir).follow_links(false).into_iter();
    for entry in iter.filter_entry(|e| {
        let Ok(rel) = e.path().strip_prefix(policy.root()) else {
            return true;
        };
        if rel.as_os_str().is_empty() {
            return true;
        }
        !policy.is_ignored(rel, e.file_type().is_dir())
    }) {
        if files.len() >= max_files {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(policy.root()) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        let line_count = if meta.len() <= MAX_READ_FILE_BYTES as u64 {
            fs::read(entry.path())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .map_or(0, |s| s.lines().count())
        } else {
            0
        };
        files.push(IndexedRepoFile {
            rel_path: path_to_posix(rel),
            size_bytes: meta.len(),
            line_count,
        });
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(files)
}

/// Builds hierarchical symbol summaries for top workspace files (small-model friendly repo overview).
pub fn summarize_repository_hierarchy(
    policy: &WorkspacePolicy,
    sub_rel: Option<&str>,
    max_files: usize,
) -> Result<Vec<FileHierarchySummary>, CodingToolError> {
    let files = index_repository_files(policy, sub_rel, max_files)?;
    let mut summaries = Vec::with_capacity(files.len());
    for f in files {
        let abs = policy.root().join(&f.rel_path);
        if f.size_bytes <= MAX_READ_FILE_BYTES as u64
            && let Ok(text) = fs::read_to_string(&abs)
        {
            summaries.push(summarize_file_hierarchy(&f.rel_path, &text));
        }
    }
    Ok(summaries)
}

/// Fast `.gitignore`-aware regex/textual search inside `project.root_dir`.
pub fn search_code(
    policy: &WorkspacePolicy,
    pattern: &str,
    sub_rel: Option<&str>,
    case_insensitive: bool,
    max_hits: usize,
) -> Result<Vec<CodeSearchHit>, CodingToolError> {
    if pattern.trim().is_empty() {
        return Err(CodingToolError::InvalidArgument {
            field: "pattern",
            message: "search pattern must not be empty".to_owned(),
        });
    }
    let re = RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .size_limit(2 * 1024 * 1024)
        .build()
        .map_err(|err| CodingToolError::InvalidArgument {
            field: "pattern",
            message: format!("invalid regex: {err}"),
        })?;

    let files = index_repository_files(policy, sub_rel, 2000)?;
    let mut hits = Vec::new();
    for file in files {
        if hits.len() >= max_hits {
            break;
        }
        if file.size_bytes > MAX_READ_FILE_BYTES as u64 {
            continue;
        }
        let abs = policy.root().join(&file.rel_path);
        let Ok(bytes) = fs::read(&abs) else { continue };
        // Skip binary files quickly.
        if bytes.iter().take(512).any(|&b| b == 0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if re.is_match(line) {
                hits.push(CodeSearchHit {
                    rel_path: file.rel_path.clone(),
                    line_number: idx + 1,
                    line_text: line.chars().take(240).collect(),
                });
                if hits.len() >= max_hits {
                    break;
                }
            }
        }
    }
    Ok(hits)
}

/// Computes cosine similarity between two embedding vectors (`0.0` on empty/mismatched dims).
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= f32::EPSILON {
        0.0
    } else {
        dot / denom
    }
}

/// Ranks documents by lightweight lexical TF overlap against `query`.
#[must_use]
pub fn lexical_rank_documents(query: &str, docs: &[(String, String)]) -> Vec<String> {
    let q_terms: HashSet<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 2)
        .collect();
    if q_terms.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, &str)> = docs
        .iter()
        .filter_map(|(id, body)| {
            let mut hits = 0usize;
            for tok in body
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .map(str::to_lowercase)
            {
                if q_terms.contains(&tok) {
                    hits += 1;
                }
            }
            (hits > 0).then_some((hits, id.as_str()))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().map(|(_, id)| id.to_owned()).collect()
}

/// Ranks documents by cosine similarity to `query_embedding`.
#[must_use]
pub fn semantic_rank_documents(
    query_embedding: &[f32],
    doc_embeddings: &[(String, Vec<f32>)],
) -> Vec<String> {
    let mut scored: Vec<(f32, &str)> = doc_embeddings
        .iter()
        .map(|(id, vec)| (cosine_similarity(query_embedding, vec), id.as_str()))
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(b.1))
    });
    scored.into_iter().map(|(_, id)| id.to_owned()).collect()
}

/// Fuses lexical and semantic rankings using Reciprocal Rank Fusion (`1 / (k + rank)`).
#[must_use]
pub fn reciprocal_rank_fusion(
    lexical_ids: &[String],
    semantic_ids: &[String],
    k: f32,
) -> Vec<HybridSearchHit> {
    let k = k.max(1.0);
    let mut scores: HashMap<String, (f32, Option<usize>, Option<usize>)> = HashMap::new();

    for (idx, id) in lexical_ids.iter().enumerate() {
        let rank = idx + 1;
        let entry = scores.entry(id.clone()).or_insert((0.0, None, None));
        entry.0 += 1.0 / (k + rank as f32);
        entry.1 = Some(rank);
    }
    for (idx, id) in semantic_ids.iter().enumerate() {
        let rank = idx + 1;
        let entry = scores.entry(id.clone()).or_insert((0.0, None, None));
        entry.0 += 1.0 / (k + rank as f32);
        entry.2 = Some(rank);
    }

    let mut out: Vec<HybridSearchHit> = scores
        .into_iter()
        .map(
            |(id, (score, lexical_rank, semantic_rank))| HybridSearchHit {
                id,
                score,
                lexical_rank,
                semantic_rank,
            },
        )
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Reorders candidate hits according to cross-encoder [`RerankScore`] results from `/v1/rerank`.
#[must_use]
pub fn apply_rerank_scores(
    candidates: &[HybridSearchHit],
    rerank_scores: &[RerankScore],
) -> Vec<HybridSearchHit> {
    let mut scored: Vec<(f32, HybridSearchHit)> = rerank_scores
        .iter()
        .filter_map(|rs| {
            candidates.get(rs.index).cloned().map(|mut hit| {
                hit.score = rs.relevance_score;
                (rs.relevance_score, hit)
            })
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    scored.into_iter().map(|(_, hit)| hit).collect()
}

/// Reads a workspace file bounded to `MAX_READ_FILE_BYTES` with optional 1-based line slice.
pub fn read_workspace_file(
    policy: &WorkspacePolicy,
    rel_path: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<(String, String), CodingToolError> {
    let (abs, clean_rel) = policy.resolve_read_path(rel_path)?;
    let bytes = fs::read(&abs)
        .map_err(|err| CodingToolError::Io(format!("read '{}': {err}", clean_rel)))?;
    let truncated_bytes = if bytes.len() > MAX_READ_FILE_BYTES {
        &bytes[..MAX_READ_FILE_BYTES]
    } else {
        &bytes
    };
    let text = String::from_utf8(truncated_bytes.to_vec()).map_err(|_| {
        CodingToolError::Io(format!("file '{}' is binary or invalid UTF-8", clean_rel))
    })?;
    let lines: Vec<&str> = text.lines().collect();
    let from = start_line.unwrap_or(1).max(1);
    let to = end_line.unwrap_or(lines.len().max(1)).min(lines.len());
    if from > lines.len() && !lines.is_empty() {
        return Ok((clean_rel, String::new()));
    }
    let slice = if lines.is_empty() {
        String::new()
    } else {
        lines[from - 1..to]
            .iter()
            .enumerate()
            .map(|(i, l)| format!("{}: {}", from + i, l))
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok((clean_rel, slice))
}

/// Lists direct entries in a workspace directory respecting `WorkspacePolicy`.
pub fn list_workspace_dir(
    policy: &WorkspacePolicy,
    rel_path: Option<&str>,
) -> Result<Vec<String>, CodingToolError> {
    let (dir, _) = match rel_path.filter(|s| !s.trim().is_empty() && *s != ".") {
        Some(r) => policy.resolve_read_path(r)?,
        None => (policy.root().to_path_buf(), String::new()),
    };
    if !dir.is_dir() {
        return Err(CodingToolError::InvalidArgument {
            field: "path",
            message: format!("'{}' is not a directory", dir.display()),
        });
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir)
        .map_err(|err| CodingToolError::Io(format!("read_dir: {err}")))?
        .flatten()
    {
        let p = entry.path();
        let is_dir = p.is_dir();
        if let Ok(rel) = p.strip_prefix(policy.root())
            && !policy.is_ignored(rel, is_dir)
        {
            let mut label = path_to_posix(rel);
            if is_dir {
                label.push('/');
            }
            entries.push(label);
        }
    }
    entries.sort();
    Ok(entries)
}

/// Helper converting an OS path into a `file://` URI for LSP calls.
#[must_use]
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}
