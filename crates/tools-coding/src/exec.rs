//! Controlled terminal/code execution, safe Git operations (`status`/`diff`/`log`/`commit`),
//! and deterministic test-runner output parsing (`cargo test`, `pytest`, `jest`/`vitest`).

use std::process::Stdio;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::policy::{CodingToolError, MAX_COMMAND_OUTPUT_BYTES, WorkspacePolicy};

const DEFAULT_CMD_TIMEOUT_SECS: u64 = 60;
const MAX_CMD_TIMEOUT_SECS: u64 = 300;

/// Bounded execution output returned by [`run_command_bounded`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandExecutionOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub test_summary: Option<TestRunSummary>,
}

/// Structured summary extracted from `cargo test`, `pytest`, or `jest`/`vitest` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRunSummary {
    pub framework: String,
    pub passed: usize,
    pub failed: usize,
    pub ignored: usize,
    pub failing_tests: Vec<String>,
}

/// Runs a bounded command inside `policy.root()` with strict timeout, output cap, and cancellation.
pub async fn run_command_bounded(
    policy: &WorkspacePolicy,
    program: &str,
    args: &[String],
    timeout_secs: Option<u64>,
    cancel: CancellationToken,
) -> Result<CommandExecutionOutput, CodingToolError> {
    if program.trim().is_empty() {
        return Err(CodingToolError::InvalidArgument {
            field: "program",
            message: "program must not be empty".to_owned(),
        });
    }
    let timeout_val = timeout_secs
        .unwrap_or(DEFAULT_CMD_TIMEOUT_SECS)
        .clamp(1, MAX_CMD_TIMEOUT_SECS);

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(policy.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|err| CodingToolError::Io(format!("failed to spawn '{program}': {err}")))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let run_fut = async {
        let out_fut = async {
            let mut buf = Vec::new();
            let mut truncated = false;
            if let Some(ref mut pipe) = stdout_pipe {
                read_bounded(pipe, &mut buf, MAX_COMMAND_OUTPUT_BYTES, &mut truncated).await;
            }
            (buf, truncated)
        };
        let err_fut = async {
            let mut buf = Vec::new();
            let mut truncated = false;
            if let Some(ref mut pipe) = stderr_pipe {
                read_bounded(pipe, &mut buf, MAX_COMMAND_OUTPUT_BYTES, &mut truncated).await;
            }
            (buf, truncated)
        };
        let ((out_bytes, out_trunc), (err_bytes, err_trunc)) = tokio::join!(out_fut, err_fut);
        let status = child
            .wait()
            .await
            .map_err(|err| CodingToolError::Io(format!("wait '{program}': {err}")))?;
        let stdout = String::from_utf8_lossy(&out_bytes).into_owned();
        let stderr = String::from_utf8_lossy(&err_bytes).into_owned();
        let combined = format!("{stdout}\n{stderr}");
        let test_summary = parse_test_runner_output(&combined);
        Ok(CommandExecutionOutput {
            exit_code: status.code().unwrap_or(-1),
            stdout,
            stderr,
            truncated: out_trunc || err_trunc,
            test_summary,
        })
    };

    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            let _ = child.kill().await;
            Err(CodingToolError::Cancelled)
        }
        res = tokio::time::timeout(Duration::from_secs(timeout_val), run_fut) => {
            match res {
                Ok(inner) => inner,
                Err(_) => {
                    let _ = child.kill().await;
                    Err(CodingToolError::CommandTimedOut { timeout_secs: timeout_val })
                }
            }
        }
    }
}

/// Runs `git status --short --branch` inside `policy.root()`.
pub async fn git_status(
    policy: &WorkspacePolicy,
    cancel: CancellationToken,
) -> Result<CommandExecutionOutput, CodingToolError> {
    run_command_bounded(
        policy,
        "git",
        &[
            "status".to_owned(),
            "--short".to_owned(),
            "--branch".to_owned(),
        ],
        Some(15),
        cancel,
    )
    .await
}

/// Runs `git diff` (optionally scoped to `rel_path` validated by `WorkspacePolicy`).
pub async fn git_diff(
    policy: &WorkspacePolicy,
    rel_path: Option<&str>,
    staged: bool,
    cancel: CancellationToken,
) -> Result<CommandExecutionOutput, CodingToolError> {
    let mut args = vec!["diff".to_owned()];
    if staged {
        args.push("--cached".to_owned());
    }
    if let Some(p) = rel_path.filter(|s| !s.trim().is_empty()) {
        let (_, clean) = policy.resolve_read_path(p)?;
        args.push("--".to_owned());
        args.push(clean);
    }
    run_command_bounded(policy, "git", &args, Some(15), cancel).await
}

/// Runs `git log -n <limit> --oneline`.
pub async fn git_log(
    policy: &WorkspacePolicy,
    limit: usize,
    cancel: CancellationToken,
) -> Result<CommandExecutionOutput, CodingToolError> {
    let n = limit.clamp(1, 50).to_string();
    run_command_bounded(
        policy,
        "git",
        &["log".to_owned(), "-n".to_owned(), n, "--oneline".to_owned()],
        Some(15),
        cancel,
    )
    .await
}

/// Stages validated workspace paths (or all tracked modified files when `paths` is empty)
/// and creates a Git commit with `message`. Must ONLY be called after explicit user approval.
pub async fn git_commit(
    policy: &WorkspacePolicy,
    message: &str,
    paths: &[String],
    cancel: CancellationToken,
) -> Result<CommandExecutionOutput, CodingToolError> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err(CodingToolError::InvalidArgument {
            field: "message",
            message: "commit message must not be empty".to_owned(),
        });
    }
    if paths.is_empty() {
        let add_res = run_command_bounded(
            policy,
            "git",
            &["add".to_owned(), "-u".to_owned()],
            Some(15),
            cancel.clone(),
        )
        .await?;
        if add_res.exit_code != 0 {
            return Ok(add_res);
        }
    } else {
        let mut add_args = vec!["add".to_owned(), "--".to_owned()];
        for p in paths {
            let (_, clean) = policy.resolve_write_path(p)?;
            add_args.push(clean);
        }
        let add_res =
            run_command_bounded(policy, "git", &add_args, Some(15), cancel.clone()).await?;
        if add_res.exit_code != 0 {
            return Ok(add_res);
        }
    }

    run_command_bounded(
        policy,
        "git",
        &["commit".to_owned(), "-m".to_owned(), msg.to_owned()],
        Some(30),
        cancel,
    )
    .await
}

/// Parses structured test counts and failing test names from `cargo test`, `pytest`, or `jest`/`vitest`.
#[must_use]
pub fn parse_test_runner_output(output: &str) -> Option<TestRunSummary> {
    // 1. Rust `cargo test` (`test result: ok. 12 passed; 0 failed; 1 ignored; ...`)
    if let Ok(re) =
        Regex::new(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
    {
        let mut total_passed = 0usize;
        let mut total_failed = 0usize;
        let mut total_ignored = 0usize;
        let mut matched = false;
        for cap in re.captures_iter(output) {
            matched = true;
            total_passed += cap[1].parse::<usize>().unwrap_or(0);
            total_failed += cap[2].parse::<usize>().unwrap_or(0);
            total_ignored += cap[3].parse::<usize>().unwrap_or(0);
        }
        if matched {
            let mut failing = Vec::new();
            for line in output.lines() {
                if let Some(rest) = line.trim().strip_prefix("test ")
                    && let Some(name) = rest.strip_suffix(" ... FAILED")
                {
                    failing.push(name.trim().to_owned());
                }
            }
            return Some(TestRunSummary {
                framework: "cargo_test".to_owned(),
                passed: total_passed,
                failed: total_failed,
                ignored: total_ignored,
                failing_tests: failing,
            });
        }
    }

    // 2. Python `pytest` (`=== 2 failed, 10 passed, 1 skipped in 0.42s ===`)
    if output.contains(" passed") || output.contains(" failed") {
        let passed = capture_count(output, r"(\d+)\s+passed");
        let failed = capture_count(output, r"(\d+)\s+failed");
        let skipped = capture_count(output, r"(\d+)\s+skipped");
        if (passed > 0 || failed > 0)
            && (output.contains("pytest")
                || output.contains("FAILED ")
                || output.contains(" in ") && output.contains("s =="))
        {
            let failing: Vec<String> = output
                .lines()
                .filter_map(|l| {
                    l.trim()
                        .strip_prefix("FAILED ")
                        .map(|s| s.split(" - ").next().unwrap_or(s).trim().to_owned())
                })
                .collect();
            return Some(TestRunSummary {
                framework: "pytest".to_owned(),
                passed,
                failed,
                ignored: skipped,
                failing_tests: failing,
            });
        }
    }

    // 3. JS/TS `jest` / `vitest` (`Tests: 1 failed, 5 passed, 6 total`)
    if output.contains("Tests:") && output.contains("total") {
        let passed = capture_count(output, r"(\d+)\s+passed");
        let failed = capture_count(output, r"(\d+)\s+failed");
        let skipped = capture_count(output, r"(\d+)\s+skipped");
        if passed > 0 || failed > 0 {
            return Some(TestRunSummary {
                framework: "jest_vitest".to_owned(),
                passed,
                failed,
                ignored: skipped,
                failing_tests: Vec::new(),
            });
        }
    }

    None
}

fn capture_count(text: &str, pat: &str) -> usize {
    Regex::new(pat)
        .ok()
        .and_then(|re| re.captures(text))
        .and_then(|cap| cap.get(1))
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(0)
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    dst: &mut Vec<u8>,
    max_bytes: usize,
    truncated: &mut bool,
) {
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = max_bytes.saturating_sub(dst.len());
                if remaining == 0 {
                    *truncated = true;
                    continue;
                }
                let take = n.min(remaining);
                dst.extend_from_slice(&chunk[..take]);
                if take < n {
                    *truncated = true;
                }
            }
        }
    }
}
