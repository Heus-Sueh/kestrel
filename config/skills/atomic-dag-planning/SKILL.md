---
name: Atomic DAG Planning
description: Update ExecutionPlan strictly via atomic task.* mutations with verifiable EvidenceRef.
tags: [planning, dag, atomic]
---

# Atomic DAG Planning

1. **Atomic mutations only:** Never emit or overwrite the whole task graph; use `task__add`, `task__modify`, `task__complete`, `task__fail_or_block`, and `task__remove`.
2. **Evidence before complete:** Attach valid `EvidenceRef` (`FileExists`, `CommandSuccess`, or `ToolOutput`) before calling `task__complete`.
3. **Preserve history:** Only revise affected downstream steps when replanning.
