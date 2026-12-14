# M11 — Work Agent & Unified Artifact Generation System

## Overview

`kestrel-tools-work` (`crates/tools-work`, workspace-enforced `unsafe_code = "forbid"`) implements Kestrel's built-in local Work Agent and Shared Artifact Generation Pipeline while preserving strict Ports & Adapters crate boundaries (`kestrel-core` never depends on `kestrel-tools-work`, and `kestrel-ui` remains strictly passive).

## Architecture & Subsystem Reuse

- **Unified Tool Registry (`kestrel-core::tools::ToolRegistry`):** `WorkToolProvider` registers under namespace `"work"` alongside `CodingToolProvider` (`"coding"`) and `WebToolProvider` (`"web"`).
- **Unified Resource Registry & SQLite `v10` (`project_file_versions`):** Artifact version history (`ArtifactVersionRecord`, `ArtifactCategory`, `ArtifactLifecycleStage`, `ArtifactValidationStatus`, `ArtifactAcceptanceStatus`) persists in `project_file_versions` linked directly to `ResourceId` — zero duplicate artifact registry.
- **Contextual & Recursive Retrieval:** Reuses Kestrel's existing M8/M10.6c `VectorStore` and `HybridRetriever` (FTS5 + Vector + RRF) with format-aware hierarchical chunking (`Document / Section / Page|Sheet|Slide / Resource` headers) and summary-first recursive drill-down keeping `EvidenceKind::Summary` strictly distinct from `EvidenceKind::VerifiedSource`.
- **Goal Integrity & Scope Authority:** Reuses M10.6a `GoalContract` (`allow_mutations`, `allowed_path_prefixes`, `denied_path_prefixes`) + workspace path confinement (`validate_safe_relative_path`), blocking silent overwrites of existing source files.
- **Real-Time Agent Activity:** Multi-file batch workflows report per-file progress via `kestrel_core::activity::ToolProgressReporter` and persist resumable `BatchWorkflowCheckpoint` sets so recovered runs skip already-completed files.

## Supported Formats & Dependencies

| Format | Ingestion | Deterministic Generation & Read-Back Validation |
|---|---|---|
| PDF | Pure-Rust page/stream/FlateDecode extractor + scanned-PDF OCR detection | Pure-Rust PDF 1.4 multi-page writer with headers, footers, page numbers, tables |
| DOCX | OOXML `word/document.xml` + `docProps/core.xml` (`zip` + `quick-xml`, macros ignored) | Deterministic OOXML `.docx` writer (headings, paragraphs, tables, styles) |
| XLSX | `calamine` (`0.40`) workbook/sheet/cell/formula/type extraction | `rust_xlsxwriter` (`0.84`) multi-sheet writer with headers, widths, formatting, formulas, summary sheet |
| CSV | Auto-delimiter, RFC-4180 quoting, header & column type inference | RFC-4180 deterministic CSV serializer |
| PPTX | OOXML `ppt/slides/slide*.xml` + speaker notes (`zip` + `quick-xml`) | Deterministic OOXML `.pptx` slide + table + speaker notes writer |
| Markdown / TXT | `pulldown-cmark` heading hierarchy, code blocks, links, equations | Structured Markdown generator with citations & source sections |
| HTML / CSS / Dashboards | Structural parser (untrusted data; `<script>` stripped, never executed) | Design-token responsive HTML/CSS + bundled declarative controls + mandatory static fallback + strict CSP |
| SVG / Charts / Infographics / Diagrams | Sanitized SVG + Mermaid syntax & directive validation | Accessible deterministic SVG charts (10 types), infographics, structured diagrams + PNG rasterization (`usvg` + `resvg` + `tiny-skia`) |
| LaTeX | Section, equation, citation parser (zero command execution) | Structured `.tex` source generator + optional isolated `tectonic`/`pdflatex` (`-no-shell-escape`) clearly distinguishing `SourceGeneratedOnly` from `CompiledPdf` |
| Images / OCR | Header dimension metadata + pluggable `OcrProvider` (`TesseractOcrProvider` + vision-gated `VisionModelOcrProvider`) | PNG export from validated SVG visuals |

### Justified Dependencies Added in M11
- `calamine = "0.40"`: pure-Rust XLSX/XLS/ODS workbook reading (required by M11 §3.3).
- `rust_xlsxwriter = "0.84"`: pure-Rust XLSX workbook generation (required by M11 §12.2).
- `zip = { version = "2", default-features = false, features = ["deflate"] }`: minimal pure-Rust ZIP reader/writer for OOXML DOCX/PPTX containers.
- Existing workspace crates reused directly: `rusqlite` (`hooks` feature for real SQLite authorizer + progress handler), `quick-xml`, `flate2`, `pulldown-cmark`, `resvg`, `usvg`, `tiny-skia`, `regex`, `sha2`.

## Security Boundaries

1. **Read-Only SQL Defense-in-Depth (`sql.rs`):** Every dataset query runs against an isolated temporary SQLite database (`TempSqlWorkspace`, auto-deleted on `Drop`) protected by (a) lexical/token SQL validation rejecting mutations, DDL, `ATTACH`, `PRAGMA`, `LOAD_EXTENSION`, system tables, multi-statements, and unknown tables, (b) `PRAGMA query_only = ON`, (c) a real SQLite C-level authorizer callback (`rusqlite::hooks::AuthAction`) whitelisting ONLY read/select/safe-function operations, (d) `EXPLAIN` pre-verification, and (e) `progress_handler` query timeout + row/byte output caps.
2. **Untrusted Content & Sandboxed Previews (`web_artifacts.rs`):** Imported HTML, SVG, LaTeX, and OOXML macros are never executed. SVG sanitization strips `<script>`, `<foreignObject>`, `<iframe>`, `<object>`, `<embed>`, inline `on*` handlers, `javascript:`/`data:text/html` URIs, and external `http(s)://`/`file://` URLs. HTML previews enforce `Content-Security-Policy: default-src 'none'; ... script-src 'none'; connect-src 'none'` with zero network, filesystem, or credential access.
3. **Visualization Data Integrity (`visualization.rs`):** Charts validate every referenced dataset column and numeric type, skip missing values explicitly without fabricating or interpolating data, and tag `DataOrigin::{Measured, Calculated, Illustrative}`.

## Known Limitations & Deferred Scope
- Complex encrypted or Type0/CID-CMap PDFs may require external `pdftotext` or OCR (`tesseract` / vision model) when pure-Rust stream extraction finds no text operators (`needs_ocr = true`).
- LaTeX PDF compilation is optional and capability-detected (`tectonic`/`pdflatex`); without an installed TeX compiler, `.tex` source is generated and explicitly marked `SourceGeneratedOnly`.
- Embedded native WebView rendering for live interactive JS dashboards is intentionally deferred; Kestrel previews HTML/dashboard artifacts via strict CSP-sanitized static fallback and read-only source inspection inside `egui`.
- Image generation remains in M16.
