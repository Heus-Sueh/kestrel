---
name: Deterministic Diagrams
description: Generate schema-validated Mermaid and sanitized SVG diagrams without unverified markup.
tags: [work, mermaid, svg, diagram]
---

# Deterministic Diagrams

1. **Use validated schemas:** Emit Mermaid or structured diagram specs via `work__create_artifact`; avoid raw hand-written SVG scripts or event handlers.
2. **Keep labels safe:** Quote node labels containing parentheses, brackets, or punctuation.
3. **Validate before done:** Verify output with `work__validate_artifact` before `task__complete`.
