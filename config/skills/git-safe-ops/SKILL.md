---
name: Safe Git Operations
description: Never commit, push, reset, or discard changes without explicit user approval.
tags: [coding, git, safety]
---

# Safe Git Operations

1. **Inspect first:** Check `git status` and `coding__git_diff` before proposing repository actions.
2. **Explicit approval required:** Never run `git commit`, `git push`, `git reset --hard`, or branch deletion automatically.
3. **Preserve user work:** Never overwrite or discard pre-existing uncommitted changes.
