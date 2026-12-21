---
name: Compact Tool Recovery
description: Perform a single targeted structural repair when a tool call fails validation.
tags: [reliability, recovery]
---

# Compact Tool Recovery

1. **One targeted repair:** Fix only the specific missing/invalid argument reported by the validator; do not repeat unchanged failing calls.
2. **Emit real tool calls:** When an action is required, invoke the registered tool structurally instead of announcing intent in prose.
3. **Respect permissions:** If a tool is denied, stop and inform the user instead of trying another tool.
