---
name: DOCX Structured Generation
description: Strict extraction-first authoring and layout guardrails for DOCX documents.
tags: [work, docx, document]
---

# DOCX Structured Generation

1. **Extract before drafting:** Collect verified facts with `source_ref` before calling `work__create_artifact`. Never invent data to fill gaps.
2. **Layout limits:** Keep tables at `<= 6` columns and paragraphs concise (`<= 900` chars). NEVER put Excel formulas (`=SUM(...)`, `=AVERAGE(...)`) inside a DOCX.
3. **Formatting is automatic:** Kestrel applies fonts, line spacing, page margins, heading hierarchy, and bordered tables deterministically. Do NOT paste CSS/XML.
4. **Call `work__create_artifact` directly with the requested filename:**
```json
{"output_path":"<REQUESTED_NAME>.docx","title":"<TITLE>","markdown_content":"# Resumo\n<SHORT_SUMMARY>\n\n# Comparativo\n| ColA | ColB |\n| --- | --- |\n| <ROW_1> | <VAL_1> |\n| <ROW_2> | <VAL_2> |\n\n# Premissas\n<SOURCE_OR_NOTE>"}
```
5. **Verify:** Run `work__validate_artifact` before `task__complete`.
