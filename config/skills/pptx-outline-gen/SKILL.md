---
name: PPTX Outline Generation
description: Slide-outline-first authoring and layout guardrails for PPTX presentations.
tags: [work, pptx, slides]
---

# PPTX Outline Generation

1. **Outline + provenance first:** Draft slide titles and sourced facts (`source_ref`) before calling `work__create_artifact`. Do not invent filler metrics.
2. **Slide limits:** Keep tables at `<= 5` columns and paragraphs short (`<= 400` chars). NEVER put Excel formulas inside a PPTX.
3. **Layout is automatic:** Kestrel applies slide typography, spacing, and built-in templates deterministically.
4. **Call `work__create_artifact` directly with the requested filename:**
```json
{"output_path":"<REQUESTED_NAME>.pptx","title":"<TITLE>","markdown_content":"# Slide 1\n- <POINT_1>\n- <POINT_2>\n\n# Comparativo\n| ColA | ColB |\n| --- | --- |\n| <ROW_1> | <VAL_1> |\n\n# Premissas\n<SOURCE_OR_NOTE>"}
```
5. **Verify:** Run `work__validate_artifact` before `task__complete`.
