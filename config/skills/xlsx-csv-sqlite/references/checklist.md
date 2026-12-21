# XLSX / CSV / SQLite L2 Checklist

- **Column types:** `number`, `currency`, `percent`, `date`, `text` (`column_types.len() == headers.len()`).
- **Allowed values in numeric columns:** empty `""`, finite decimal (`-123.45`, `42`), or formula starting with `=`.
- **Rejected values in numeric columns:** currency symbols (`R$`, `$`, `€`), trailing `%`, or text annotations.
- **Summary/Total rows:** rows starting with `Total`, `Subtotal`, `Soma`, `Sum`, `Média`, or `Average` must include at least one Excel formula (`=SUM(...)`, `=AVERAGE(...)`, `=COUNT(...)`) in `rows` or `formulas`.
- **Provenance:** include `sources: [{ resource_id, label, location }]` whenever presenting imported records (`>= 2` rows).
