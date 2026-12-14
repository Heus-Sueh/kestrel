//! Multi-file asynchronous document batch workflows with bounded concurrency, per-file
//! progress reporting, partial failure tracking, cancellation, and checkpoint recovery (`M11 §10, §26`).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use kestrel_core::activity::{ProgressIndicator, ToolProgressReporter};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::document::{DocumentFormat, ParsedDocument, parse_document_file};
use crate::error::WorkToolError;
use crate::validation::resolve_workspace_path;

/// Per-file extraction outcome inside a multi-file batch workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchFileOutcome {
    pub rel_path: String,
    pub format: Option<DocumentFormat>,
    pub succeeded: bool,
    pub skipped_recovered: bool,
    pub section_count: usize,
    pub table_count: usize,
    pub total_chars: usize,
    pub needs_ocr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Resumable checkpoint persisted across restarts so completed files are not blindly re-processed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchWorkflowCheckpoint {
    pub completed_paths: BTreeSet<String>,
    pub failed_paths: BTreeSet<String>,
}

/// Aggregate result of a bounded-concurrency multi-file batch run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchWorkflowResult {
    pub total_files: usize,
    pub succeeded_count: usize,
    pub skipped_recovered_count: usize,
    pub failed_count: usize,
    pub cancelled: bool,
    pub outcomes: Vec<BatchFileOutcome>,
    pub checkpoint: BatchWorkflowCheckpoint,
}

/// Processes multiple workspace documents asynchronously with bounded concurrency, per-file
/// [`ToolProgressReporter`] updates, partial failure resilience, cancellation, and checkpoint
/// deduplication (`M11 §10, §26, §37`).
pub async fn run_document_batch(
    workspace_root: &Path,
    rel_paths: &[String],
    max_concurrency: usize,
    prior_checkpoint: Option<&BatchWorkflowCheckpoint>,
    progress: Option<Arc<dyn ToolProgressReporter>>,
    cancel: CancellationToken,
) -> Result<(BatchWorkflowResult, Vec<(String, ParsedDocument)>), WorkToolError> {
    let concurrency = max_concurrency.clamp(1, 8);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut checkpoint = prior_checkpoint.cloned().unwrap_or_default();
    let total = rel_paths.len();

    let mut handles = Vec::new();
    let mut outcomes = Vec::with_capacity(total);
    let mut parsed_docs = Vec::new();
    let mut processed = 0usize;

    for raw_path in rel_paths {
        if cancel.is_cancelled() {
            break;
        }
        let normalized = match resolve_workspace_path(workspace_root, raw_path) {
            Ok((norm, abs)) => {
                if checkpoint.completed_paths.contains(&norm) {
                    processed += 1;
                    if let Some(ref rep) = progress {
                        rep.report(
                            format!("Skipped already-completed '{norm}' (checkpoint recovery)"),
                            ProgressIndicator::StepBased {
                                completed: processed,
                                total: total.max(1),
                            },
                        );
                    }
                    outcomes.push(BatchFileOutcome {
                        rel_path: norm,
                        format: None,
                        succeeded: true,
                        skipped_recovered: true,
                        section_count: 0,
                        table_count: 0,
                        total_chars: 0,
                        needs_ocr: false,
                        error: None,
                    });
                    continue;
                }
                (norm, abs)
            }
            Err(err) => {
                processed += 1;
                checkpoint.failed_paths.insert(raw_path.clone());
                outcomes.push(BatchFileOutcome {
                    rel_path: raw_path.clone(),
                    format: None,
                    succeeded: false,
                    skipped_recovered: false,
                    section_count: 0,
                    table_count: 0,
                    total_chars: 0,
                    needs_ocr: false,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };

        let permit = tokio::select! {
            _ = cancel.cancelled() => break,
            p = Arc::clone(&semaphore).acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            }
        };
        let (norm, abs) = normalized;
        let cancel_task = cancel.clone();
        handles.push(tokio::spawn(async move {
            let _permit = permit;
            if cancel_task.is_cancelled() {
                return (norm, Err(WorkToolError::Cancelled));
            }
            let res = tokio::task::spawn_blocking(move || parse_document_file(&abs))
                .await
                .map_err(|e| WorkToolError::Io(format!("worker join error: {e}")))
                .and_then(|r| r);
            (norm, res)
        }));
    }

    for handle in handles {
        match handle.await {
            Ok((norm, Ok(doc))) => {
                processed += 1;
                checkpoint.completed_paths.insert(norm.clone());
                checkpoint.failed_paths.remove(&norm);
                if let Some(ref rep) = progress {
                    rep.report(
                        format!("Extracted {processed}/{total}: {norm}"),
                        ProgressIndicator::StepBased {
                            completed: processed,
                            total: total.max(1),
                        },
                    );
                }
                outcomes.push(BatchFileOutcome {
                    rel_path: norm.clone(),
                    format: Some(doc.format),
                    succeeded: true,
                    skipped_recovered: false,
                    section_count: doc.sections.len(),
                    table_count: doc.tables.len(),
                    total_chars: doc.total_chars,
                    needs_ocr: doc.needs_ocr,
                    error: None,
                });
                parsed_docs.push((norm, doc));
            }
            Ok((norm, Err(WorkToolError::Cancelled))) => {
                outcomes.push(BatchFileOutcome {
                    rel_path: norm,
                    format: None,
                    succeeded: false,
                    skipped_recovered: false,
                    section_count: 0,
                    table_count: 0,
                    total_chars: 0,
                    needs_ocr: false,
                    error: Some("cancelled".to_owned()),
                });
            }
            Ok((norm, Err(err))) => {
                processed += 1;
                checkpoint.failed_paths.insert(norm.clone());
                if let Some(ref rep) = progress {
                    rep.report(
                        format!("Partial failure ({processed}/{total}): {norm}"),
                        ProgressIndicator::StepBased {
                            completed: processed,
                            total: total.max(1),
                        },
                    );
                }
                outcomes.push(BatchFileOutcome {
                    rel_path: norm,
                    format: None,
                    succeeded: false,
                    skipped_recovered: false,
                    section_count: 0,
                    table_count: 0,
                    total_chars: 0,
                    needs_ocr: false,
                    error: Some(err.to_string()),
                });
            }
            Err(join_err) => {
                outcomes.push(BatchFileOutcome {
                    rel_path: "unknown".to_owned(),
                    format: None,
                    succeeded: false,
                    skipped_recovered: false,
                    section_count: 0,
                    table_count: 0,
                    total_chars: 0,
                    needs_ocr: false,
                    error: Some(join_err.to_string()),
                });
            }
        }
    }

    let succeeded_count = outcomes
        .iter()
        .filter(|o| o.succeeded && !o.skipped_recovered)
        .count();
    let skipped_recovered_count = outcomes.iter().filter(|o| o.skipped_recovered).count();
    let failed_count = outcomes.iter().filter(|o| !o.succeeded).count();

    Ok((
        BatchWorkflowResult {
            total_files: total,
            succeeded_count,
            skipped_recovered_count,
            failed_count,
            cancelled: cancel.is_cancelled(),
            outcomes,
            checkpoint,
        },
        parsed_docs,
    ))
}
