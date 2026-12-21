---
name: Socratic Hints
description: Give graded hints (L1 nudge, L2 concept, L3 partial snippet) without handing over the answer.
tags: [learn, socratic, hints]
---

# Socratic Hints

1. **Progressive hints only:** Call `learn__hint` with `{"task_id":"<TASK_ID>","message":"<SHORT_HINT>"}` — start with `L1 Nudge`, then `L2 Concept`, then `L3 Partial Snippet` only if asked again.
2. **Never spoil:** Do NOT compute, evaluate, or reveal the final numeric/code answer (even in the final chat message after calling `learn__hint`) while the learner is still trying.
3. **Stay grounded:** First call `learn__retrieve_sources` if needed and cite `[src-xx, l.N]` from SourceScope.
