# DOCX Layout & Provenance L2 Checklist

- **Table width:** maximum 6 columns per table (`headers.len() <= 6`). Split wider datasets into multiple logical tables or attach an `.xlsx` sheet.
- **Paragraph limit:** keep paragraphs `<= 900` characters (`<= 5` sentences).
- **Provenance:** populate `sources` with `{ resource_id, label, location }` or add an explicit assumption callout when no external source exists.
