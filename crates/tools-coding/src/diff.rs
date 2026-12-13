//! Pure-Rust unified diff engine and optimistic SHA-256 staged edit staging/application.
//!
//! Proposed edits NEVER touch disk until the user explicitly accepts and applies them.

use std::fs;
use std::path::Path;

use kestrel_core::chat_service::unix_timestamp_secs;
use kestrel_core::domain::{StagedEdit, StagedEditId, StagedEditStatus, ToolExecutionContext};
use sha2::{Digest, Sha256};

use crate::policy::{CodingToolError, WorkspacePolicy};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

/// Computes a standard POSIX unified diff (`--- a/<path>`, `+++ b/<path>`, `@@ ... @@`).
#[must_use]
pub fn compute_unified_diff(
    rel_path: &str,
    original: &str,
    proposed: &str,
    context_lines: usize,
) -> String {
    if original == proposed {
        return String::new();
    }
    let old_lines: Vec<&str> = original.lines().collect();
    let new_lines: Vec<&str> = proposed.lines().collect();
    let ops = diff_lines(&old_lines, &new_lines);

    // Map each op to its 1-based `(old_line, new_line)` coordinates.
    let mut old_ln = 1usize;
    let mut new_ln = 1usize;
    let mut annotated: Vec<(DiffOp<'_>, usize, usize)> = Vec::with_capacity(ops.len());
    for op in ops {
        annotated.push((op, old_ln, new_ln));
        match op {
            DiffOp::Equal(_) => {
                old_ln += 1;
                new_ln += 1;
            }
            DiffOp::Delete(_) => old_ln += 1,
            DiffOp::Insert(_) => new_ln += 1,
        }
    }

    let change_indices: Vec<usize> = annotated
        .iter()
        .enumerate()
        .filter_map(|(idx, (op, _, _))| (!matches!(op, DiffOp::Equal(_))).then_some(idx))
        .collect();
    if change_indices.is_empty() {
        return String::new();
    }

    // Group nearby changes into hunks separated by > 2*context_lines.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut start = change_indices[0].saturating_sub(context_lines);
    let mut end = (change_indices[0] + context_lines + 1).min(annotated.len());
    for &idx in &change_indices[1..] {
        let next_start = idx.saturating_sub(context_lines);
        let next_end = (idx + context_lines + 1).min(annotated.len());
        if next_start <= end {
            end = end.max(next_end);
        } else {
            hunks.push((start, end));
            start = next_start;
            end = next_end;
        }
    }
    hunks.push((start, end));

    let mut out = format!("--- a/{rel_path}\n+++ b/{rel_path}\n");
    for (hs, he) in hunks {
        let slice = &annotated[hs..he];
        let old_start = slice.first().map_or(1, |(_, o, _)| *o);
        let new_start = slice.first().map_or(1, |(_, _, n)| *n);
        let old_count = slice
            .iter()
            .filter(|(op, _, _)| !matches!(op, DiffOp::Insert(_)))
            .count();
        let new_count = slice
            .iter()
            .filter(|(op, _, _)| !matches!(op, DiffOp::Delete(_)))
            .count();
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for (op, _, _) in slice {
            match op {
                DiffOp::Equal(line) => {
                    out.push(' ');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Delete(line) => {
                    out.push('-');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Insert(line) => {
                    out.push('+');
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// Validates that `proposed_content` is actual file content rather than a unified diff patch or
/// line-numbered `read_file` output accidentally pasted by a small model.
pub fn validate_proposed_file_content(
    rel_path: &str,
    proposed_content: &str,
) -> Result<(), CodingToolError> {
    let lower_path = rel_path.to_ascii_lowercase();
    if lower_path.ends_with(".diff") || lower_path.ends_with(".patch") {
        return Ok(());
    }

    let mut in_fence = false;
    let mut has_hunk_header = false;
    let mut has_diff_file_header = false;
    let mut has_diff_body_line = false;

    let mut non_empty_outside_fence = 0usize;
    let mut seq_run_len = 0usize;
    let mut seq_run_start = 0usize;
    let mut prev_line_num: Option<usize> = None;
    let mut best_run_len = 0usize;
    let mut best_run_start = 0usize;

    for line in proposed_content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            prev_line_num = None;
            seq_run_len = 0;
            continue;
        }
        if in_fence {
            continue;
        }
        if !line.trim().is_empty() {
            non_empty_outside_fence += 1;
        }

        if is_unified_diff_hunk_header(line) {
            has_hunk_header = true;
        } else if line == "---"
            || line == "+++"
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
        {
            has_diff_file_header = true;
        } else if line == "+"
            || (line.starts_with('+') && !line.starts_with("++"))
            || (line.starts_with('-') && !line.starts_with("--") && !line.starts_with("- "))
        {
            has_diff_body_line = true;
        }

        if let Some(num) = parse_read_file_line_prefix(line) {
            if prev_line_num == Some(num.saturating_sub(1)) && num > 0 {
                seq_run_len += 1;
            } else {
                seq_run_len = 1;
                seq_run_start = num;
            }
            prev_line_num = Some(num);
            if seq_run_len > best_run_len {
                best_run_len = seq_run_len;
                best_run_start = seq_run_start;
            }
        } else {
            prev_line_num = None;
            seq_run_len = 0;
        }
    }

    if has_hunk_header && (has_diff_file_header || has_diff_body_line) {
        return Err(CodingToolError::InvalidArgument {
            field: "proposed_content",
            message: "proposed_content looks like a unified diff patch ('@@ ... @@' / '---' / '+++'). Pass the complete raw file content instead of a diff.".to_owned(),
        });
    }

    let numbered_slice_paste = best_run_len >= 3
        && (best_run_start >= 2
            || best_run_len >= 5
            || best_run_len * 5 >= non_empty_outside_fence.max(1) * 3);
    if numbered_slice_paste {
        return Err(CodingToolError::InvalidArgument {
            field: "proposed_content",
            message: "proposed_content contains sequential line-number prefixes (e.g. '1: ...', '12: ...') copied from read_file output. Strip all line numbers and pass only the complete raw file content.".to_owned(),
        });
    }

    Ok(())
}

fn is_unified_diff_hunk_header(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("@@ -") else {
        return false;
    };
    let Some(first_char) = rest.chars().next() else {
        return false;
    };
    first_char.is_ascii_digit() && rest.contains(" +") && rest.contains(" @@")
}

fn parse_read_file_line_prefix(line: &str) -> Option<usize> {
    let colon = line.find(':')?;
    if colon == 0 || colon > 7 {
        return None;
    }
    let digits = &line[..colon];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after = &line[colon + 1..];
    if !after.is_empty() && !after.starts_with(' ') {
        return None;
    }
    digits.parse::<usize>().ok().filter(|&n| n >= 1)
}

/// Stages a proposed edit in memory (validating `WorkspacePolicy` and generating a unified diff)
/// WITHOUT mutating the file on disk.
pub fn stage_file_edit(
    policy: &WorkspacePolicy,
    ctx: &ToolExecutionContext,
    rel_path: &str,
    proposed_content: String,
    description: String,
) -> Result<StagedEdit, CodingToolError> {
    let (target_abs, clean_rel) = policy.resolve_write_path(rel_path)?;
    validate_proposed_file_content(&clean_rel, &proposed_content)?;
    let (original_content, original_sha256) = if target_abs.is_file() {
        let bytes = fs::read(&target_abs)
            .map_err(|err| CodingToolError::Io(format!("read '{}': {err}", clean_rel)))?;
        let sha = sha256_hex(&bytes);
        let text = String::from_utf8(bytes)
            .map_err(|_| CodingToolError::Io(format!("file '{}' is not valid UTF-8", clean_rel)))?;
        (text, Some(sha))
    } else {
        (String::new(), None)
    };

    let unified_diff = compute_unified_diff(&clean_rel, &original_content, &proposed_content, 3);
    Ok(StagedEdit {
        id: StagedEditId::new_ulid(),
        project_id: ctx.project_id.clone(),
        conversation_id: ctx.conversation_id.clone(),
        rel_path: clean_rel,
        description,
        original_sha256,
        original_content,
        proposed_content,
        unified_diff,
        status: StagedEditStatus::Pending,
        created_at: unix_timestamp_secs(),
    })
}

/// Applies an explicitly accepted [`StagedEdit`] atomically to disk after verifying
/// `WorkspacePolicy` and optimistic SHA-256 concurrency check.
pub fn apply_staged_edit_to_disk(
    policy: &WorkspacePolicy,
    edit: &StagedEdit,
) -> Result<String, CodingToolError> {
    let (target_abs, clean_rel) = policy.resolve_write_path(&edit.rel_path)?;

    // Optimistic concurrency check: refuse to overwrite if disk content diverged since staging.
    let current_sha = if target_abs.is_file() {
        let bytes = fs::read(&target_abs)
            .map_err(|err| CodingToolError::Io(format!("read '{}': {err}", clean_rel)))?;
        Some(sha256_hex(&bytes))
    } else {
        None
    };
    if current_sha != edit.original_sha256 {
        return Err(CodingToolError::StaleStagedEdit { path: clean_rel });
    }

    if let Some(parent) = target_abs.parent()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|err| {
            CodingToolError::Io(format!("create parent dirs for '{}': {err}", clean_rel))
        })?;
    }

    atomic_write(&target_abs, edit.proposed_content.as_bytes())?;
    Ok(format!(
        "Applied staged edit to '{}' ({} bytes).",
        clean_rel,
        edit.proposed_content.len()
    ))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), CodingToolError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("edit");
    let tmp = parent.join(format!(".{fname}.{}.kestrel.tmp", std::process::id()));
    fs::write(&tmp, bytes)
        .map_err(|err| CodingToolError::Io(format!("write temp '{}': {err}", tmp.display())))?;
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        CodingToolError::Io(format!("commit '{}': {err}", path.display()))
    })
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// LCS line diff with common prefix/suffix stripping for fast, minimal unified hunks.
fn diff_lines<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffOp<'a>> {
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (old.len() - prefix)
        && suffix < (new.len() - prefix)
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    let mut ops = Vec::with_capacity(old.len() + new.len());
    for &line in &old[..prefix] {
        ops.push(DiffOp::Equal(line));
    }

    // Guard DP memory for huge files (>4000 changed lines): fall back to whole-block replacement.
    if old_mid.len().saturating_mul(new_mid.len()) > 4_000_000 {
        for &l in old_mid {
            ops.push(DiffOp::Delete(l));
        }
        for &l in new_mid {
            ops.push(DiffOp::Insert(l));
        }
    } else {
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![vec![0u32; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if old_mid[i] == new_mid[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                ops.push(DiffOp::Equal(old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[i + 1][j] >= dp[i][j + 1] {
                ops.push(DiffOp::Delete(old_mid[i]));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(new_mid[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Delete(old_mid[i]));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Insert(new_mid[j]));
            j += 1;
        }
    }

    for &line in &old[old.len() - suffix..] {
        ops.push(DiffOp::Equal(line));
    }
    ops
}
