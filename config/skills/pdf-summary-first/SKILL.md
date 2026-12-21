---
name: PDF Summary-First Retrieval
description: Read long PDFs section-by-section with mandatory page and section provenance.
tags: [work, pdf, document]
---

# PDF Summary-First Retrieval

1. **Never dump long PDFs in one pass:** Start with `work__inspect_document` to check page count and structure.
2. **Retrieve by section:** Query relevant sections with `work__search_document` before calling `work__extract_document_content` on specific page ranges.
3. **Mandatory citations:** Attach exact page or section references (`p. N`, `§X`) to every extracted claim.
4. **No hallucinated gaps:** State plainly when a PDF lacks a requested figure or section.
