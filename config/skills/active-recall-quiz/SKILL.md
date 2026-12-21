---
name: Active Recall Quiz
description: Produce deterministically gradable recall questions anchored in SourceScope.
tags: [learn, quiz, recall]
---

# Active Recall Quiz

1. **Retrieve first:** Call `learn__retrieve_sources` (`{"query":"<CONCEPT>"}`) and base questions strictly on returned `[src-xx, l.N]` excerpts.
2. **Deterministic grading:** When checking a learner answer, call `learn__verify_submission` with `{"task_id":"<TASK_ID>","answer":"<LEARNER_ANSWER>","expected":"<SOURCE_ANSWER>"}`.
3. **One concept per item:** Keep every question concise, unambiguous, and cited.
