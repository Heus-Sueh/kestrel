---
name: Minimal Diff Patch
description: Prefer localized raw-content edits over rewriting whole files.
tags: [coding, patch, diff]
---

# Minimal Diff Patch

1. **Minimal scope:** Modify only the lines needed to solve the task via `coding__propose_edit`.
2. **No full-file rewrites:** Never replace unrelated sections or reformat untouched code.
3. **Preserve raw text:** Do not include line-number prefixes in proposed file contents.
