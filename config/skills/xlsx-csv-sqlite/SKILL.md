---
name: Spreadsheet & SQL Analytics
description: Strict guardrails for analyzing CSV/XLSX via read-only SQLite and generating typed Excel spreadsheets with real formulas.
tags: [work, spreadsheet, xlsx, csv, sql]
---

# Spreadsheet & SQL Analytics

1. **SQL only for math:** Run sums/averages/rankings via `work__execute_readonly_sql` (`SELECT`). For weighted totals, compute per row (`SELECT SUM(a * b)`), NEVER `SUM(a) * SUM(b)`.
2. **Real formulas in Total row ONLY:** Data rows hold raw numbers (no `R$`, `$`, `€`, `%`, or `45,00`). Write shares/percentages as `0..1` decimals (e.g. `0.25`, not `25`). In `Total`, use `=SUM(...)` for quantities, values, and shares (shares must sum to `1.00`); use `=AVERAGE(...)` ONLY for unit prices or rates.
3. **Use real data, separate sections:** Copy actual rows from the source file or prompt — NEVER reuse placeholder names/numbers. Put data in `# Dados` and assumptions/notes in `# Premissas`.
4. **Exact requested filename + `markdown_content` only:**
```json
{"output_path":"<EXACT_REQUESTED_FILE>.xlsx","title":"<TITLE>","markdown_content":"# Dados\n| ColA | Quantidade | Participacao |\n| --- | --- | --- |\n| <ROW_1> | <QTY_1> | <SHARE_1> |\n| <ROW_2> | <QTY_2> | <SHARE_2> |\n| Total | =SUM(B2:B3) | =SUM(C2:C3) |\n\n# Premissas\n<SOURCE_OR_NOTE>"}
```
5. **Verify:** Run `work__validate_artifact` before `task__complete`.
