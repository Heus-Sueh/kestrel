---
name: Rust Cargo Workflow
description: Require targeted cargo check/test verification before completing Rust code changes.
tags: [coding, rust, cargo]
---

# Rust Cargo Workflow

1. **Read before editing:** Inspect the target file and callers before proposing changes.
2. **Verify with real exit codes:** Run `cargo check` or the narrowest relevant `cargo test` via `coding__run_command` before calling `task__complete`.
3. **Never fabricate green:** Never claim tests or builds pass without observing `exit_code=0`.
