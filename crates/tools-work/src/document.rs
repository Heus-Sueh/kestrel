//! Multi-format document ingestion with content-based format detection and structural source
//! provenance (`M11 Part B`).
//!
//! Treats all imported documents (HTML, LaTeX, OOXML, PDF, SVG) strictly as untrusted data:
//! zero scripts, macros, or embedded commands are ever executed during ingestion.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::Path;

use calamine::{Data, Reader, open_workbook_auto_from_rs};
use flate2::read::ZlibDecoder;
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use quick_xml::Reader as XmlReader;
use quick_xml::events::Event as XmlEvent;
use regex::Regex;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::error::WorkToolError;

/// Default maximum bytes read from a single document during ingestion (32 MiB).
pub const MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
/// Default maximum CSV/XLSX rows extracted into a single parsed table snapshot.
pub const MAX_EXTRACTED_TABLE_ROWS: usize = 10_000;
/// Default maximum columns extracted per table.
pub const MAX_EXTRACTED_TABLE_COLS: usize = 256;

/// Detected document format based on content inspection first, filename extension second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentFormat {
    Pdf,
    Docx,
    Xlsx,
    Csv,
    Pptx,
    Markdown,
    PlainText,
    Html,
    Css,
    Svg,
    Mermaid,
    Latex,
    Image,
    Unknown,
}

impl DocumentFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Csv => "csv",
            Self::Pptx => "pptx",
            Self::Markdown => "markdown",
            Self::PlainText => "plain_text",
            Self::Html => "html",
            Self::Css => "css",
            Self::Svg => "svg",
            Self::Mermaid => "mermaid",
            Self::Latex => "latex",
            Self::Image => "image",
            Self::Unknown => "unknown",
        }
    }

    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Self::Csv => "text/csv",
            Self::Pptx => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            Self::Markdown => "text/markdown",
            Self::PlainText => "text/plain",
            Self::Html => "text/html",
            Self::Css => "text/css",
            Self::Svg => "image/svg+xml",
            Self::Mermaid => "text/vnd.mermaid",
            Self::Latex => "application/x-tex",
            Self::Image => "image/png",
            Self::Unknown => "application/octet-stream",
        }
    }
}

/// Stable source location within an ingested document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slide: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub heading_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
}

/// One structural section of an ingested document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSection {
    pub title: String,
    pub level: u8,
    pub content: String,
    pub location: SourceLocation,
}

/// One extracted tabular structure with preserved headers, rows, and location provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedTable {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub location: SourceLocation,
    #[serde(default)]
    pub formulas: Vec<(String, String)>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Structured output of multi-format document ingestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub format: DocumentFormat,
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    pub sections: Vec<DocumentSection>,
    pub tables: Vec<ExtractedTable>,
    #[serde(default)]
    pub code_blocks: Vec<(Option<String>, String)>,
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(default)]
    pub equations: Vec<String>,
    #[serde(default)]
    pub citations: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub needs_ocr: bool,
    pub total_chars: usize,
}

impl ParsedDocument {
    /// Joins section text concisely with source markers for bounded previews and summaries.
    #[must_use]
    pub fn combined_text(&self, max_chars: usize) -> String {
        let mut out = String::new();
        for sec in &self.sections {
            if !sec.title.is_empty() {
                out.push_str("## ");
                out.push_str(&sec.title);
                out.push('\n');
            }
            if !sec.content.is_empty() {
                out.push_str(&sec.content);
                out.push_str("\n\n");
            }
            if out.len() >= max_chars {
                break;
            }
        }
        if out.len() > max_chars {
            let mut end = max_chars;
            while end > 0 && !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
        }
        out.trim().to_owned()
    }
}

/// Detects [`DocumentFormat`] from content bytes first (magic numbers, OOXML container entries,
/// and text structure), falling back to filename extension only when content is ambiguous.
#[must_use]
pub fn detect_document_format(filename: &str, bytes: &[u8]) -> DocumentFormat {
    // 1. Binary magic signatures.
    if bytes.starts_with(b"%PDF-") {
        return DocumentFormat::Pdf;
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
    {
        return DocumentFormat::Image;
    }
    // ZIP container: inspect OOXML internal layout rather than trusting extension.
    if (bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06"))
        && let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes))
    {
        let mut has_word = false;
        let mut has_xl = false;
        let mut has_ppt = false;
        for idx in 0..archive.len() {
            if let Ok(entry) = archive.by_index(idx)
                && let Ok(name) = entry.name()
            {
                if name == "word/document.xml" || name.starts_with("word/") {
                    has_word = true;
                } else if name == "xl/workbook.xml" || name.starts_with("xl/") {
                    has_xl = true;
                } else if name == "ppt/presentation.xml" || name.starts_with("ppt/") {
                    has_ppt = true;
                }
            }
        }
        if has_word {
            return DocumentFormat::Docx;
        }
        if has_xl {
            return DocumentFormat::Xlsx;
        }
        if has_ppt {
            return DocumentFormat::Pptx;
        }
    }

    // 2. Text/markup sniffing on UTF-8 prefix (rejecting binary NUL / control-byte payloads).
    let sample_slice = &bytes[..bytes.len().min(4096)];
    let is_likely_text = !sample_slice.contains(&0)
        && sample_slice
            .iter()
            .filter(|&&b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t'))
            .count()
            * 10
            <= sample_slice.len();
    let prefix = if is_likely_text {
        std::str::from_utf8(sample_slice)
            .ok()
            .map(|s| s.trim_start_matches('\u{feff}').trim_start())
    } else {
        None
    };

    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if let Some(head) = prefix {
        let lower = head.to_ascii_lowercase();
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            return DocumentFormat::Svg;
        }
        if lower.starts_with("<!doctype html")
            || lower.starts_with("<html")
            || (lower.contains("<head>") && lower.contains("<body>"))
        {
            return DocumentFormat::Html;
        }
        if head.contains("\\documentclass")
            || head.contains("\\begin{document}")
            || (ext == "tex" && head.contains('\\'))
        {
            return DocumentFormat::Latex;
        }
        if is_mermaid_header(head) {
            return DocumentFormat::Mermaid;
        }
    }

    // 3. Extension fallback for text-based formats whose raw bytes are plain UTF-8.
    match ext.as_str() {
        "pdf" => DocumentFormat::Pdf,
        "docx" => DocumentFormat::Docx,
        "xlsx" | "xls" => DocumentFormat::Xlsx,
        "csv" | "tsv" => DocumentFormat::Csv,
        "pptx" => DocumentFormat::Pptx,
        "md" | "markdown" | "mdx" => DocumentFormat::Markdown,
        "html" | "htm" => DocumentFormat::Html,
        "css" => DocumentFormat::Css,
        "svg" => DocumentFormat::Svg,
        "mmd" | "mermaid" => DocumentFormat::Mermaid,
        "tex" | "latex" => DocumentFormat::Latex,
        "png" | "jpg" | "jpeg" | "gif" | "webp" => DocumentFormat::Image,
        "txt" | "log" => DocumentFormat::PlainText,
        _ => {
            if let Some(head) = prefix {
                if looks_like_csv(head) {
                    return DocumentFormat::Csv;
                }
                if head.contains("# ") || head.contains("## ") {
                    return DocumentFormat::Markdown;
                }
                return DocumentFormat::PlainText;
            }
            DocumentFormat::Unknown
        }
    }
}

fn is_mermaid_header(head: &str) -> bool {
    let first_code_line = head
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("%%"))
        .unwrap_or("");
    let lower = first_code_line.to_ascii_lowercase();
    lower.starts_with("flowchart ")
        || lower.starts_with("graph ")
        || lower.starts_with("sequencediagram")
        || lower.starts_with("classdiagram")
        || lower.starts_with("erdiagram")
        || lower.starts_with("statediagram")
        || lower.starts_with("gantt")
        || lower.starts_with("mindmap")
}

fn looks_like_csv(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(5)
        .collect();
    if lines.len() < 2 {
        return false;
    }
    for delim in [',', ';', '\t'] {
        let first = lines[0].matches(delim).count();
        if first >= 1 && lines.iter().all(|l| l.matches(delim).count() == first) {
            return true;
        }
    }
    false
}

/// Parses raw document bytes into a unified [`ParsedDocument`] using content-based format detection.
pub fn parse_document_bytes(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(WorkToolError::DocumentParse(format!(
            "document '{}' ({} bytes) exceeds bounded ingestion limit ({MAX_DOCUMENT_BYTES} bytes)",
            filename,
            bytes.len()
        )));
    }
    let format = detect_document_format(filename, bytes);
    match format {
        DocumentFormat::Pdf => parse_pdf(filename, bytes),
        DocumentFormat::Docx => parse_docx(filename, bytes),
        DocumentFormat::Xlsx => parse_xlsx(filename, bytes),
        DocumentFormat::Csv => parse_csv(filename, bytes),
        DocumentFormat::Pptx => parse_pptx(filename, bytes),
        DocumentFormat::Markdown => parse_markdown(filename, bytes),
        DocumentFormat::PlainText | DocumentFormat::Css | DocumentFormat::Mermaid => {
            parse_plain_text(filename, bytes, format)
        }
        DocumentFormat::Html => parse_html(filename, bytes),
        DocumentFormat::Svg => parse_svg_document(filename, bytes),
        DocumentFormat::Latex => parse_latex(filename, bytes),
        DocumentFormat::Image => parse_image_metadata(filename, bytes),
        DocumentFormat::Unknown => Err(WorkToolError::UnsupportedFormat(format!(
            "unable to determine supported document format for '{filename}'"
        ))),
    }
}

/// Reads and parses a file on disk with bounded memory enforcement.
pub fn parse_document_file(path: &Path) -> Result<ParsedDocument, WorkToolError> {
    let meta = std::fs::metadata(path)
        .map_err(|e| WorkToolError::Io(format!("cannot stat '{}': {e}", path.display())))?;
    if !meta.is_file() {
        return Err(WorkToolError::InvalidArgument(format!(
            "'{}' is not a regular file",
            path.display()
        )));
    }
    if meta.len() > MAX_DOCUMENT_BYTES as u64 {
        return Err(WorkToolError::DocumentParse(format!(
            "file '{}' ({} bytes) exceeds maximum ingestion limit ({MAX_DOCUMENT_BYTES} bytes)",
            path.display(),
            meta.len()
        )));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| WorkToolError::Io(format!("failed reading '{}': {e}", path.display())))?;
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document");
    parse_document_bytes(filename, &bytes)
}

// ---------------------------------------------------------------------------
// 1. PDF Parser (pure-Rust page/stream extractor + partial-page recovery)
// ---------------------------------------------------------------------------

fn parse_pdf(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(WorkToolError::DocumentParse(format!(
            "'{filename}' does not have a valid %PDF- header"
        )));
    }
    let mut metadata = BTreeMap::new();
    let mut sections = Vec::new();
    let mut warnings = Vec::new();

    // Primary path: real PDF parser (`lopdf`) handling XRef streams, CMap/ToUnicode, CID fonts.
    if let Ok(doc) = lopdf::Document::load_mem(bytes) {
        if let Ok(info_id) = doc.trailer.get(b"Info").and_then(|o| o.as_reference())
            && let Ok(info_dict) = doc.get_dictionary(info_id)
        {
            for (pdf_key, meta_key) in [
                (b"Title".as_slice(), "title"),
                (b"Author".as_slice(), "author"),
                (b"Creator".as_slice(), "creator"),
            ] {
                if let Ok(obj) = info_dict.get(pdf_key)
                    && let Ok(raw) = obj.as_str()
                {
                    let val = lopdf::decode_text_string(obj)
                        .unwrap_or_else(|_| String::from_utf8_lossy(raw).into_owned());
                    if !val.trim().is_empty() {
                        metadata.insert(meta_key.to_owned(), val.trim().to_owned());
                    }
                }
            }
        }
        let pages = doc.get_pages();
        let page_count = u32::try_from(pages.len()).unwrap_or(0);
        metadata.insert("pages".to_owned(), page_count.to_string());
        for &page_num in pages.keys() {
            match doc.extract_text(&[page_num]) {
                Ok(text) if !text.trim().is_empty() => {
                    sections.push(DocumentSection {
                        title: format!("Page {page_num}"),
                        level: 1,
                        content: text.trim().to_owned(),
                        location: SourceLocation {
                            page: Some(page_num),
                            heading_path: vec![format!("Page {page_num}")],
                            ..SourceLocation::default()
                        },
                    });
                }
                Ok(_) => {}
                Err(err) => {
                    warnings.push(format!(
                        "skipped text extraction on PDF page {page_num} (partial recovery): {err}"
                    ));
                }
            }
        }
        let needs_ocr = sections.is_empty();
        if needs_ocr {
            warnings.push(
                "PDF contains no directly extractable text operators; OCR is recommended for scanned pages."
                    .to_owned(),
            );
        }
        let total_chars = sections.iter().map(|s| s.content.len()).sum();
        return Ok(ParsedDocument {
            format: DocumentFormat::Pdf,
            filename: filename.to_owned(),
            title: metadata.get("title").cloned(),
            metadata,
            sections,
            tables: Vec::new(),
            code_blocks: Vec::new(),
            links: Vec::new(),
            equations: Vec::new(),
            citations: Vec::new(),
            warnings,
            needs_ocr,
            total_chars,
        });
    }

    // Recovery fallback for truncated/corrupt PDFs that `lopdf` cannot parse cleanly.
    warnings.push("lopdf could not parse PDF structure; attempting stream recovery".to_owned());
    let lossy = String::from_utf8_lossy(bytes);
    if let Some(title) = extract_pdf_info_field(&lossy, "Title") {
        metadata.insert("title".to_owned(), title);
    }
    if let Some(author) = extract_pdf_info_field(&lossy, "Author") {
        metadata.insert("author".to_owned(), author);
    }
    if let Some(creator) = extract_pdf_info_field(&lossy, "Creator") {
        metadata.insert("creator".to_owned(), creator);
    }

    let mut page_num: u32 = 0;

    // Locate all PDF `stream ... endstream` blocks and extract text operators per content stream.
    let mut cursor = 0usize;
    while let Some(stream_rel) = find_subsequence(&bytes[cursor..], b"stream") {
        let stream_kw_pos = cursor + stream_rel;
        let dict_start = stream_kw_pos.saturating_sub(256);
        let dict_slice = String::from_utf8_lossy(&bytes[dict_start..stream_kw_pos]);
        let is_flate = dict_slice.contains("/FlateDecode");

        let mut data_start = stream_kw_pos + b"stream".len();
        if bytes.get(data_start) == Some(&b'\r') && bytes.get(data_start + 1) == Some(&b'\n') {
            data_start += 2;
        } else if bytes.get(data_start) == Some(&b'\n') {
            data_start += 1;
        }
        let Some(end_rel) = find_subsequence(&bytes[data_start..], b"endstream") else {
            warnings
                .push("truncated PDF stream encountered; partial extraction applied".to_owned());
            break;
        };
        let raw_stream = &bytes[data_start..data_start + end_rel];
        cursor = data_start + end_rel + b"endstream".len();

        let decoded: Vec<u8> = if is_flate {
            let decoder = ZlibDecoder::new(raw_stream);
            let mut buf = Vec::new();
            match decoder.take(4 * 1024 * 1024).read_to_end(&mut buf) {
                Ok(_) => buf,
                Err(err) => {
                    warnings.push(format!(
                        "skipped unreadable compressed PDF stream (partial recovery): {err}"
                    ));
                    continue;
                }
            }
        } else {
            raw_stream.to_vec()
        };

        let content_str = String::from_utf8_lossy(&decoded);
        if content_str.contains("BT") && (content_str.contains("Tj") || content_str.contains("TJ"))
        {
            page_num += 1;
            let text = extract_pdf_text_operators(&content_str);
            if !text.trim().is_empty() {
                sections.push(DocumentSection {
                    title: format!("Page {page_num}"),
                    level: 1,
                    content: text.trim().to_owned(),
                    location: SourceLocation {
                        page: Some(page_num),
                        heading_path: vec![format!("Page {page_num}")],
                        ..SourceLocation::default()
                    },
                });
            }
        }
    }

    // Count `/Type /Page` markers to detect scanned PDFs with zero extractable text.
    let declared_pages = lossy
        .matches("/Type /Page")
        .count()
        .saturating_sub(lossy.matches("/Type /Pages").count());
    let page_count = page_num.max(u32::try_from(declared_pages).unwrap_or(0));
    metadata.insert("pages".to_owned(), page_count.to_string());

    let needs_ocr = sections.is_empty();
    if needs_ocr {
        warnings.push(
            "PDF contains no directly extractable text operators; OCR is recommended for scanned pages."
                .to_owned(),
        );
    }

    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Pdf,
        filename: filename.to_owned(),
        title: metadata.get("title").cloned(),
        metadata,
        sections,
        tables: Vec::new(),
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr,
        total_chars,
    })
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn extract_pdf_info_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("/{key}");
    let idx = text.find(&needle)?;
    let rest = text[idx + needle.len()..].trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let (val, _) = read_pdf_literal_string(rest);
    let trimmed = val.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn read_pdf_literal_string(input: &str) -> (String, usize) {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'(') {
        return (String::new(), 0);
    }
    let mut out = String::new();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'(' => out.push('('),
                b')' => out.push(')'),
                b'\\' => out.push('\\'),
                other => out.push(other as char),
            }
            i += 1;
            continue;
        }
        if b == b'(' {
            if depth > 0 {
                out.push('(');
            }
            depth += 1;
            i += 1;
            continue;
        }
        if b == b')' {
            depth = depth.saturating_sub(1);
            i += 1;
            if depth == 0 {
                break;
            }
            out.push(')');
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    (out, i)
}

fn extract_pdf_text_operators(stream: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let bytes = stream.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'(' {
            let (lit, consumed) = read_pdf_literal_string(&stream[i..]);
            i += consumed.max(1);
            // Peek ahead for Tj / ' / "
            let ahead = stream[i..].trim_start();
            if ahead.starts_with("Tj") || ahead.starts_with('\'') || ahead.starts_with('"') {
                if !current.is_empty() && !current.ends_with(' ') && !lit.starts_with(' ') {
                    current.push(' ');
                }
                current.push_str(&lit);
            }
        } else if bytes[i] == b'[' {
            // TJ array: [(Hello) -20 (World)] TJ
            if let Some(close_rel) = stream[i + 1..].find(']') {
                let arr_slice = &stream[i + 1..i + 1 + close_rel];
                let after = stream[i + 1 + close_rel + 1..].trim_start();
                if after.starts_with("TJ") {
                    let mut j = 0usize;
                    let ab = arr_slice.as_bytes();
                    let mut piece = String::new();
                    while j < ab.len() {
                        if ab[j] == b'(' {
                            let (lit, consumed) = read_pdf_literal_string(&arr_slice[j..]);
                            piece.push_str(&lit);
                            j += consumed.max(1);
                        } else {
                            j += 1;
                        }
                    }
                    if !piece.is_empty() {
                        if !current.is_empty() && !current.ends_with(' ') {
                            current.push(' ');
                        }
                        current.push_str(&piece);
                    }
                }
                i += close_rel + 2;
            } else {
                i += 1;
            }
        } else if stream[i..].starts_with("T*")
            || stream[i..].starts_with("Td")
            || stream[i..].starts_with("TD")
            || stream[i..].starts_with("ET")
        {
            if !current.trim().is_empty() {
                lines.push(current.trim().to_owned());
                current.clear();
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    if !current.trim().is_empty() {
        lines.push(current.trim().to_owned());
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// 2. DOCX Parser (OOXML word/document.xml + docProps/core.xml)
// ---------------------------------------------------------------------------

fn parse_docx(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| WorkToolError::DocumentParse(format!("invalid DOCX zip archive: {e}")))?;
    let mut warnings = Vec::new();
    let mut metadata = BTreeMap::new();

    // Flag macros as untrusted & never executed.
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index(i)
            && let Ok(name) = entry.name()
            && name.to_ascii_lowercase().contains("vbaproject")
        {
            warnings.push(
                "DOCX contains VBA macro binary (ignored; macros are never executed)".to_owned(),
            );
        }
    }

    if let Ok(core) = archive.by_name("docProps/core.xml") {
        let mut xml = String::new();
        let _ = core.take(256 * 1024).read_to_string(&mut xml);
        extract_ooxml_core_metadata(&xml, &mut metadata);
    }

    let doc_xml = {
        let entry = archive.by_name("word/document.xml").map_err(|e| {
            WorkToolError::DocumentParse(format!("missing word/document.xml in DOCX: {e}"))
        })?;
        let mut xml = String::new();
        entry
            .take(MAX_DOCUMENT_BYTES as u64)
            .read_to_string(&mut xml)
            .map_err(|e| WorkToolError::DocumentParse(format!("failed reading DOCX XML: {e}")))?;
        xml
    };

    let mut sections: Vec<DocumentSection> = Vec::new();
    let mut tables: Vec<ExtractedTable> = Vec::new();
    let mut heading_stack: Vec<String> = Vec::new();
    let mut current_title = metadata
        .get("title")
        .cloned()
        .unwrap_or_else(|| "Document".to_owned());
    let mut current_level: u8 = 1;
    let mut current_body: Vec<String> = Vec::new();
    let mut current_has_table = false;

    let mut reader = XmlReader::from_str(&doc_xml);
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut in_cell = false;
    let mut cell_text = String::new();
    let mut in_para = false;
    let mut para_text = String::new();
    let mut para_heading_level: Option<u8> = None;
    let mut in_text_node = false;

    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let qn = e.name();
                let local = local_xml_name(qn.as_ref());
                match local {
                    "tbl" => {
                        in_table = true;
                        table_rows.clear();
                    }
                    "tr" if in_table => current_row.clear(),
                    "tc" if in_table => {
                        in_cell = true;
                        cell_text.clear();
                    }
                    "p" => {
                        in_para = true;
                        para_text.clear();
                        para_heading_level = None;
                    }
                    "pStyle" if in_para => {
                        para_heading_level = extract_heading_level_from_attr(&e);
                    }
                    "t" => in_text_node = true,
                    _ => {}
                }
            }
            Ok(XmlEvent::Empty(e)) => {
                let qn = e.name();
                let local = local_xml_name(qn.as_ref());
                if local == "pStyle" && in_para {
                    para_heading_level = extract_heading_level_from_attr(&e);
                } else if local == "br" && in_para {
                    para_text.push('\n');
                }
            }
            Ok(XmlEvent::Text(e)) if in_text_node => {
                let unescaped = xml_unescape(e.as_ref());
                if in_cell {
                    cell_text.push_str(&unescaped);
                } else if in_para {
                    para_text.push_str(&unescaped);
                }
            }
            Ok(XmlEvent::End(e)) => {
                let qn = e.name();
                let local = local_xml_name(qn.as_ref());
                match local {
                    "t" => in_text_node = false,
                    "p" => {
                        in_para = false;
                        if in_cell {
                            if !cell_text.is_empty() && !cell_text.ends_with('\n') {
                                cell_text.push(' ');
                            }
                        } else {
                            let trimmed = para_text.trim();
                            if !trimmed.is_empty() {
                                if let Some(lvl) = para_heading_level {
                                    if !current_body.is_empty() || current_has_table {
                                        sections.push(DocumentSection {
                                            title: current_title.clone(),
                                            level: current_level,
                                            content: current_body.join("\n\n"),
                                            location: SourceLocation {
                                                heading_path: heading_stack.clone(),
                                                ..SourceLocation::default()
                                            },
                                        });
                                        current_body.clear();
                                        current_has_table = false;
                                    }
                                    while heading_stack.len() >= usize::from(lvl) {
                                        heading_stack.pop();
                                    }
                                    heading_stack.push(trimmed.to_owned());
                                    current_title = trimmed.to_owned();
                                    current_level = lvl;
                                } else {
                                    current_body.push(trimmed.to_owned());
                                }
                            }
                        }
                    }
                    "tc" if in_table => {
                        in_cell = false;
                        current_row.push(cell_text.trim().to_owned());
                    }
                    "tr" if in_table => {
                        if !current_row.is_empty() {
                            table_rows.push(std::mem::take(&mut current_row));
                        }
                    }
                    "tbl" if in_table => {
                        in_table = false;
                        if !table_rows.is_empty() {
                            current_has_table = true;
                            let headers = table_rows[0].clone();
                            let rows = table_rows[1..].to_vec();
                            let tbl_idx = tables.len() + 1;
                            tables.push(ExtractedTable {
                                name: format!("Table {tbl_idx}"),
                                headers,
                                rows,
                                location: SourceLocation {
                                    heading_path: heading_stack.clone(),
                                    element_id: Some(format!("table_{tbl_idx}")),
                                    ..SourceLocation::default()
                                },
                                formulas: Vec::new(),
                                warnings: Vec::new(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(XmlEvent::Eof) => break,
            Err(err) => {
                warnings.push(format!("XML warning while parsing DOCX: {err}"));
                break;
            }
            _ => {}
        }
    }

    if !current_body.is_empty() || current_has_table || sections.is_empty() {
        sections.push(DocumentSection {
            title: current_title,
            level: current_level,
            content: current_body.join("\n\n"),
            location: SourceLocation {
                heading_path: heading_stack,
                ..SourceLocation::default()
            },
        });
    }

    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Docx,
        filename: filename.to_owned(),
        title: metadata.get("title").cloned().or_else(|| {
            sections
                .first()
                .map(|s| s.title.clone())
                .filter(|t| t != "Document")
        }),
        metadata,
        sections,
        tables,
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

fn extract_heading_level_from_attr(e: &quick_xml::events::BytesStart<'_>) -> Option<u8> {
    for attr in e.attributes().flatten() {
        let key = local_xml_name(attr.key.as_ref());
        if key == "val" {
            let lower = attr.value.to_ascii_lowercase();
            if lower == "title" {
                return Some(1);
            }
            if let Some(num) = lower.strip_prefix("heading")
                && let Ok(n) = num.trim().parse::<u8>()
            {
                return Some(n.clamp(1, 6));
            }
        }
    }
    None
}

fn extract_ooxml_core_metadata(xml: &str, metadata: &mut BTreeMap<String, String>) {
    let mut reader = XmlReader::from_str(xml);
    let mut current_tag: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let local = local_xml_name(e.name().as_ref()).to_owned();
                if matches!(
                    local.as_str(),
                    "title" | "creator" | "subject" | "description" | "lastModifiedBy"
                ) {
                    current_tag = Some(local);
                }
            }
            Ok(XmlEvent::Text(e)) => {
                if let Some(ref tag) = current_tag {
                    let trimmed = e.trim();
                    if !trimmed.is_empty() {
                        metadata.insert(tag.clone(), xml_unescape(trimmed));
                    }
                }
            }
            Ok(XmlEvent::End(_)) => current_tag = None,
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// 3. XLSX Parser (calamine)
// ---------------------------------------------------------------------------

fn parse_xlsx(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|e| WorkToolError::DocumentParse(format!("calamine failed to open XLSX: {e}")))?;
    let sheet_names = wb.sheet_names().to_vec();
    let mut metadata = BTreeMap::new();
    metadata.insert("sheet_count".to_owned(), sheet_names.len().to_string());
    metadata.insert("sheets".to_owned(), sheet_names.join(", "));

    let mut sections = Vec::new();
    let mut tables = Vec::new();
    let mut warnings = Vec::new();

    for sheet_name in sheet_names {
        let range = match wb.worksheet_range(&sheet_name) {
            Ok(r) => r,
            Err(err) => {
                warnings.push(format!("failed to read worksheet '{sheet_name}': {err}"));
                continue;
            }
        };
        let formula_range = wb.worksheet_formula(&sheet_name).ok();
        let (height, width) = range.get_size();
        if height == 0 || width == 0 {
            warnings.push(format!("worksheet '{sheet_name}' is empty"));
            continue;
        }

        let capped_rows = height.min(MAX_EXTRACTED_TABLE_ROWS);
        let capped_cols = width.min(MAX_EXTRACTED_TABLE_COLS);
        if height > MAX_EXTRACTED_TABLE_ROWS || width > MAX_EXTRACTED_TABLE_COLS {
            warnings.push(format!(
                "worksheet '{sheet_name}' truncated from {height}x{width} to {capped_rows}x{capped_cols}"
            ));
        }

        let mut all_rows: Vec<Vec<String>> = Vec::with_capacity(capped_rows);
        let mut formulas: Vec<(String, String)> = Vec::new();
        let mut sheet_warnings: Vec<String> = Vec::new();
        let mut uncached_formula_count = 0usize;

        for r in 0..capped_rows {
            let mut row_vals = Vec::with_capacity(capped_cols);
            for c in 0..capped_cols {
                let cell = range.get((r, c)).unwrap_or(&Data::Empty);
                let cell_str = calamine_cell_to_string(cell);
                if let Some(ref fr) = formula_range
                    && let Some(formula_str) = fr.get_value((r as u32, c as u32))
                    && !formula_str.is_empty()
                {
                    let coord = excel_cell_coord(r, c);
                    formulas.push((coord, format!("={formula_str}")));
                    if matches!(cell, Data::Empty) {
                        uncached_formula_count += 1;
                    }
                }
                row_vals.push(cell_str);
            }
            all_rows.push(row_vals);
        }

        if !formulas.is_empty() {
            let msg = if uncached_formula_count > 0 {
                format!(
                    "worksheet '{sheet_name}' has {} formula cell(s) ({uncached_formula_count} without cached values; formulas are not recalculated automatically)",
                    formulas.len()
                )
            } else {
                format!(
                    "worksheet '{sheet_name}' has {} formula cell(s) (cached values are read without automatic recalculation and may be stale)",
                    formulas.len()
                )
            };
            sheet_warnings.push(msg.clone());
            warnings.push(msg);
        }

        let (headers, data_rows) = if let Some((first, rest)) = all_rows.split_first() {
            let hdrs: Vec<String> = first
                .iter()
                .enumerate()
                .map(|(idx, h)| {
                    if h.trim().is_empty() {
                        format!("column_{}", idx + 1)
                    } else {
                        h.trim().to_owned()
                    }
                })
                .collect();
            (hdrs, rest.to_vec())
        } else {
            (Vec::new(), Vec::new())
        };

        let end_coord =
            excel_cell_coord(capped_rows.saturating_sub(1), capped_cols.saturating_sub(1));
        let range_ref = format!("A1:{end_coord}");
        let preview_summary = format!(
            "Worksheet '{sheet_name}' ({range_ref}): {} columns [{}], {} data rows.",
            headers.len(),
            headers.join(", "),
            data_rows.len()
        );
        sections.push(DocumentSection {
            title: format!("Sheet: {sheet_name}"),
            level: 1,
            content: preview_summary,
            location: SourceLocation {
                sheet: Some(sheet_name.clone()),
                cell_range: Some(range_ref.clone()),
                heading_path: vec![sheet_name.clone()],
                ..SourceLocation::default()
            },
        });
        tables.push(ExtractedTable {
            name: sheet_name.clone(),
            headers,
            rows: data_rows,
            location: SourceLocation {
                sheet: Some(sheet_name),
                cell_range: Some(range_ref),
                ..SourceLocation::default()
            },
            formulas,
            warnings: sheet_warnings,
        });
    }

    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Xlsx,
        filename: filename.to_owned(),
        title: Some(filename.to_owned()),
        metadata,
        sections,
        tables,
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

fn calamine_cell_to_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(v) => v.to_string(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{f:.0}")
            } else {
                f.to_string()
            }
        }
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => dt.to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => format!("#ERR({e:?})"),
    }
}

/// Formats 0-based `(row, col)` into Excel A1 notation (e.g. `(0, 0) -> "A1"`).
#[must_use]
pub fn excel_cell_coord(row: usize, col: usize) -> String {
    let mut col_str = String::new();
    let mut n = col + 1;
    while n > 0 {
        let rem = (n - 1) % 26;
        col_str.push((b'A' + rem as u8) as char);
        n = (n - 1) / 26;
    }
    let col_letters: String = col_str.chars().rev().collect();
    format!("{col_letters}{}", row + 1)
}

// ---------------------------------------------------------------------------
// 4. CSV Parser (delimiter detection, RFC-4180 quoting, malformed row recovery)
// ---------------------------------------------------------------------------

fn parse_csv(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let raw = String::from_utf8_lossy(bytes);
    let text = raw.trim_start_matches('\u{feff}');
    let delimiter = detect_csv_delimiter(filename, text);

    let mut records = parse_csv_records(text, delimiter, MAX_EXTRACTED_TABLE_ROWS + 1);
    let mut warnings = Vec::new();
    let mut metadata = BTreeMap::new();
    metadata.insert("delimiter".to_owned(), delimiter.to_string());

    if records.is_empty() {
        return Ok(ParsedDocument {
            format: DocumentFormat::Csv,
            filename: filename.to_owned(),
            title: Some(filename.to_owned()),
            metadata,
            sections: Vec::new(),
            tables: Vec::new(),
            code_blocks: Vec::new(),
            links: Vec::new(),
            equations: Vec::new(),
            citations: Vec::new(),
            warnings: vec!["CSV file is empty".to_owned()],
            needs_ocr: false,
            total_chars: 0,
        });
    }

    let first_row = records.remove(0);
    let has_header = infer_csv_has_header(&first_row, records.first());
    let (headers, mut data_rows) = if has_header {
        let hdrs: Vec<String> = first_row
            .into_iter()
            .take(MAX_EXTRACTED_TABLE_COLS)
            .enumerate()
            .map(|(i, h)| {
                if h.trim().is_empty() {
                    format!("column_{}", i + 1)
                } else {
                    h.trim().to_owned()
                }
            })
            .collect();
        (hdrs, records)
    } else {
        let col_count = first_row.len().min(MAX_EXTRACTED_TABLE_COLS);
        let hdrs = (1..=col_count).map(|i| format!("column_{i}")).collect();
        records.insert(0, first_row);
        (hdrs, records)
    };

    let expected_cols = headers.len();
    let mut malformed_rows = 0usize;
    for row in &mut data_rows {
        if row.len() != expected_cols {
            malformed_rows += 1;
            row.resize(expected_cols, String::new());
        }
    }
    if malformed_rows > 0 {
        warnings.push(format!(
            "{malformed_rows} row(s) had mismatched column counts and were normalized to {expected_cols} columns"
        ));
    }

    metadata.insert("columns".to_owned(), expected_cols.to_string());
    metadata.insert("rows".to_owned(), data_rows.len().to_string());
    metadata.insert("has_header".to_owned(), has_header.to_string());

    let summary = format!(
        "CSV dataset '{filename}': {expected_cols} columns [{}], {} rows.",
        headers.join(", "),
        data_rows.len()
    );
    let section = DocumentSection {
        title: filename.to_owned(),
        level: 1,
        content: summary.clone(),
        location: SourceLocation {
            sheet: Some("csv".to_owned()),
            cell_range: Some(format!(
                "A1:{}",
                excel_cell_coord(data_rows.len(), expected_cols.saturating_sub(1))
            )),
            ..SourceLocation::default()
        },
    };
    let table = ExtractedTable {
        name: Path::new(filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("data")
            .to_owned(),
        headers,
        rows: data_rows,
        location: section.location.clone(),
        formulas: Vec::new(),
        warnings: warnings.clone(),
    };

    Ok(ParsedDocument {
        format: DocumentFormat::Csv,
        filename: filename.to_owned(),
        title: Some(filename.to_owned()),
        metadata,
        sections: vec![section],
        tables: vec![table],
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars: summary.len(),
    })
}

fn detect_csv_delimiter(filename: &str, text: &str) -> char {
    if filename.to_ascii_lowercase().ends_with(".tsv") {
        return '\t';
    }
    let sample_lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(8)
        .collect();
    if sample_lines.is_empty() {
        return ',';
    }
    let mut best = ',';
    let mut best_score = 0usize;
    for delim in [',', ';', '\t', '|'] {
        let counts: Vec<usize> = sample_lines
            .iter()
            .map(|l| l.matches(delim).count())
            .collect();
        let first = counts[0];
        if first == 0 {
            continue;
        }
        let consistent = counts.iter().filter(|&&c| c == first).count();
        let score = first * 10 + consistent * 100;
        if score > best_score {
            best_score = score;
            best = delim;
        }
    }
    best
}

fn parse_csv_records(text: &str, delimiter: char, max_rows: usize) -> Vec<Vec<String>> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter as u8)
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows = Vec::new();
    for result in reader.records() {
        let Ok(record) = result else {
            continue;
        };
        let row: Vec<String> = record.iter().map(str::to_owned).collect();
        if row.len() == 1 && row[0].trim().is_empty() {
            continue;
        }
        rows.push(row);
        if rows.len() >= max_rows {
            break;
        }
    }
    rows
}

fn infer_csv_has_header(first: &[String], second: Option<&Vec<String>>) -> bool {
    let first_numeric = first
        .iter()
        .filter(|s| s.trim().parse::<f64>().is_ok())
        .count();
    if first_numeric == 0 {
        return true;
    }
    if let Some(row2) = second {
        let second_numeric = row2
            .iter()
            .filter(|s| s.trim().parse::<f64>().is_ok())
            .count();
        return first_numeric < second_numeric;
    }
    false
}

// ---------------------------------------------------------------------------
// 5. PPTX Parser (OOXML ppt/slides/slideN.xml + notes)
// ---------------------------------------------------------------------------

fn parse_pptx(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| WorkToolError::DocumentParse(format!("invalid PPTX zip archive: {e}")))?;
    let mut metadata = BTreeMap::new();
    let mut warnings = Vec::new();

    if let Ok(core) = archive.by_name("docProps/core.xml") {
        let mut xml = String::new();
        let _ = core.take(256 * 1024).read_to_string(&mut xml);
        extract_ooxml_core_metadata(&xml, &mut metadata);
    }

    let mut slide_entries: Vec<(u32, String)> = Vec::new();
    for idx in 0..archive.len() {
        if let Ok(entry) = archive.by_index(idx)
            && let Ok(name) = entry.name()
        {
            let name = name.into_owned();
            if let Some(rest) = name.strip_prefix("ppt/slides/slide")
                && let Some(num_str) = rest.strip_suffix(".xml")
                && let Ok(num) = num_str.parse::<u32>()
            {
                slide_entries.push((num, name));
            }
        }
    }
    slide_entries.sort_by_key(|(num, _)| *num);
    metadata.insert("slide_count".to_owned(), slide_entries.len().to_string());

    let mut sections = Vec::new();
    let mut tables = Vec::new();

    for (slide_num, entry_name) in slide_entries {
        let xml = match archive.by_name(&entry_name) {
            Ok(entry) => {
                let mut s = String::new();
                if let Err(err) = entry.take(2 * 1024 * 1024).read_to_string(&mut s) {
                    warnings.push(format!("failed reading slide {slide_num}: {err}"));
                    continue;
                }
                s
            }
            Err(err) => {
                warnings.push(format!("cannot open slide {slide_num}: {err}"));
                continue;
            }
        };

        let (slide_title, body_lines, slide_tables) = parse_pptx_slide_xml(&xml, slide_num);

        // Optional speaker notes
        let notes_name = format!("ppt/notesSlides/notesSlide{slide_num}.xml");
        let notes = archive.by_name(&notes_name).ok().and_then(|entry| {
            let mut nxml = String::new();
            entry.take(256 * 1024).read_to_string(&mut nxml).ok()?;
            let (ntitle, nlines, _) = parse_pptx_slide_xml(&nxml, slide_num);
            let mut all = Vec::new();
            if let Some(t) = ntitle {
                all.push(t);
            }
            all.extend(nlines);
            let joined = all.join("\n").trim().to_owned();
            if joined.is_empty() {
                None
            } else {
                Some(joined)
            }
        });

        let mut content = body_lines.join("\n");
        if let Some(speaker_notes) = notes {
            if !content.is_empty() {
                content.push_str("\n\n");
            }
            content.push_str("Speaker Notes:\n");
            content.push_str(&speaker_notes);
        }

        let title = slide_title.unwrap_or_else(|| format!("Slide {slide_num}"));
        sections.push(DocumentSection {
            title: title.clone(),
            level: 1,
            content,
            location: SourceLocation {
                slide: Some(slide_num),
                heading_path: vec![title],
                ..SourceLocation::default()
            },
        });
        tables.extend(slide_tables);
    }

    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Pptx,
        filename: filename.to_owned(),
        title: metadata
            .get("title")
            .cloned()
            .or_else(|| sections.first().map(|s| s.title.clone())),
        metadata,
        sections,
        tables,
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

fn parse_pptx_slide_xml(
    xml: &str,
    slide_num: u32,
) -> (Option<String>, Vec<String>, Vec<ExtractedTable>) {
    let mut reader = XmlReader::from_str(xml);
    let mut lines: Vec<String> = Vec::new();
    let mut tables: Vec<ExtractedTable> = Vec::new();
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut in_cell = false;
    let mut cell_text = String::new();
    let mut in_para = false;
    let mut para_text = String::new();
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(XmlEvent::Start(e)) => {
                let qn = e.name();
                let local = local_xml_name(qn.as_ref());
                match local {
                    "tbl" => {
                        in_table = true;
                        table_rows.clear();
                    }
                    "tr" if in_table => current_row.clear(),
                    "tc" if in_table => {
                        in_cell = true;
                        cell_text.clear();
                    }
                    "p" => {
                        in_para = true;
                        para_text.clear();
                    }
                    "t" => in_text = true,
                    _ => {}
                }
            }
            Ok(XmlEvent::Text(e)) if in_text => {
                let text = xml_unescape(e.as_ref());
                if in_cell {
                    cell_text.push_str(&text);
                } else if in_para {
                    para_text.push_str(&text);
                }
            }
            Ok(XmlEvent::End(e)) => {
                let qn = e.name();
                let local = local_xml_name(qn.as_ref());
                match local {
                    "t" => in_text = false,
                    "p" => {
                        in_para = false;
                        if !in_cell {
                            let trimmed = para_text.trim();
                            if !trimmed.is_empty() {
                                lines.push(trimmed.to_owned());
                            }
                        } else if !cell_text.is_empty() && !cell_text.ends_with(' ') {
                            cell_text.push(' ');
                        }
                    }
                    "tc" if in_table => {
                        in_cell = false;
                        current_row.push(cell_text.trim().to_owned());
                    }
                    "tr" if in_table => {
                        if !current_row.is_empty() {
                            table_rows.push(std::mem::take(&mut current_row));
                        }
                    }
                    "tbl" if in_table => {
                        in_table = false;
                        if !table_rows.is_empty() {
                            let headers = table_rows[0].clone();
                            let rows = table_rows[1..].to_vec();
                            let idx = tables.len() + 1;
                            tables.push(ExtractedTable {
                                name: format!("Slide {slide_num} Table {idx}"),
                                headers,
                                rows,
                                location: SourceLocation {
                                    slide: Some(slide_num),
                                    element_id: Some(format!("slide_{slide_num}_table_{idx}")),
                                    ..SourceLocation::default()
                                },
                                formulas: Vec::new(),
                                warnings: Vec::new(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(XmlEvent::Eof) | Err(_) => break,
            _ => {}
        }
    }

    let title = if !lines.is_empty() {
        Some(lines.remove(0))
    } else {
        None
    };
    (title, lines, tables)
}

// ---------------------------------------------------------------------------
// 6. Markdown & PlainText Parser (pulldown-cmark)
// ---------------------------------------------------------------------------

fn parse_markdown(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| WorkToolError::DocumentParse(format!("'{filename}' is not valid UTF-8")))?;

    let mut sections: Vec<DocumentSection> = Vec::new();
    let mut code_blocks: Vec<(Option<String>, String)> = Vec::new();
    let mut links: Vec<String> = Vec::new();
    let mut heading_stack: Vec<String> = Vec::new();

    let mut current_title = filename.to_owned();
    let mut current_level: u8 = 1;
    let mut first_h1: Option<String> = None;
    let mut current_buf = String::new();
    let mut in_heading: Option<u8> = None;
    let mut heading_buf = String::new();
    let mut in_code: Option<Option<String>> = None;
    let mut code_buf = String::new();

    for event in Parser::new(text) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
                heading_buf.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(lvl) = in_heading.take() {
                    if !current_buf.trim().is_empty() {
                        sections.push(DocumentSection {
                            title: current_title.clone(),
                            level: current_level,
                            content: current_buf.trim().to_owned(),
                            location: SourceLocation {
                                heading_path: heading_stack.clone(),
                                ..SourceLocation::default()
                            },
                        });
                        current_buf.clear();
                    }
                    let h = heading_buf.trim().to_owned();
                    if lvl == 1 && first_h1.is_none() && !h.is_empty() {
                        first_h1 = Some(h.clone());
                    }
                    while heading_stack.len() >= usize::from(lvl) {
                        heading_stack.pop();
                    }
                    heading_stack.push(h.clone());
                    current_title = h;
                    current_level = lvl;
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(l) if !l.trim().is_empty() => {
                        Some(l.trim().to_owned())
                    }
                    _ => None,
                };
                in_code = Some(lang);
                code_buf.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(lang) = in_code.take() {
                    code_blocks.push((lang.clone(), code_buf.clone()));
                    current_buf.push_str("\n```");
                    if let Some(l) = lang {
                        current_buf.push_str(&l);
                    }
                    current_buf.push('\n');
                    current_buf.push_str(&code_buf);
                    current_buf.push_str("```\n");
                }
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                let url = dest_url.into_string();
                if !url.is_empty() {
                    links.push(url);
                }
            }
            Event::Text(t) | Event::Code(t) => {
                if in_heading.is_some() {
                    heading_buf.push_str(&t);
                } else if in_code.is_some() {
                    code_buf.push_str(&t);
                } else {
                    current_buf.push_str(&t);
                }
            }
            Event::SoftBreak
            | Event::HardBreak
            | Event::End(TagEnd::Paragraph)
            | Event::End(TagEnd::Item)
                if in_heading.is_none() && in_code.is_none() =>
            {
                current_buf.push('\n');
            }
            _ => {}
        }
    }

    if !current_buf.trim().is_empty() || sections.is_empty() {
        sections.push(DocumentSection {
            title: current_title,
            level: current_level,
            content: current_buf.trim().to_owned(),
            location: SourceLocation {
                heading_path: heading_stack,
                ..SourceLocation::default()
            },
        });
    }

    let equations = extract_dollar_equations(text);
    let title = first_h1.or_else(|| sections.first().map(|s| s.title.clone()));
    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Markdown,
        filename: filename.to_owned(),
        title,
        metadata: BTreeMap::new(),
        sections,
        tables: Vec::new(),
        code_blocks,
        links,
        equations,
        citations: Vec::new(),
        warnings: Vec::new(),
        needs_ocr: false,
        total_chars,
    })
}

fn parse_plain_text(
    filename: &str,
    bytes: &[u8],
    format: DocumentFormat,
) -> Result<ParsedDocument, WorkToolError> {
    let mut warnings = Vec::new();
    let content = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            warnings.push("non-UTF-8 bytes decoded with lossy replacement".to_owned());
            String::from_utf8_lossy(bytes).into_owned()
        }
    };
    let total_chars = content.len();
    Ok(ParsedDocument {
        format,
        filename: filename.to_owned(),
        title: Some(filename.to_owned()),
        metadata: BTreeMap::new(),
        sections: vec![DocumentSection {
            title: filename.to_owned(),
            level: 1,
            content,
            location: SourceLocation::default(),
        }],
        tables: Vec::new(),
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

// ---------------------------------------------------------------------------
// 7. HTML & SVG Ingestion (strictly untrusted data, zero script execution)
// ---------------------------------------------------------------------------

fn parse_html(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let raw = String::from_utf8_lossy(bytes);
    let mut warnings = Vec::new();
    let lower_raw = raw.to_ascii_lowercase();
    if lower_raw.contains("<script") {
        warnings.push(
            "HTML contains <script> elements (stripped during ingestion; scripts are never executed)"
                .to_owned(),
        );
    }

    // Strip <script>...</script> and <style>...</style> blocks deterministically.
    let re_script = Regex::new(r"(?is)<script\b[^>]*>.*?</script>").expect("valid regex");
    let re_style = Regex::new(r"(?is)<style\b[^>]*>.*?</style>").expect("valid regex");
    let no_script = re_script.replace_all(&raw, "");
    let stripped = re_style.replace_all(&no_script, "");

    let re_title = Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").expect("valid regex");
    let title = re_title
        .captures(&stripped)
        .map(|c| html_unescape(c[1].trim()));

    let re_links = Regex::new(r#"(?is)<a\b[^>]*href\s*=\s*["']([^"']+)["']"#).expect("valid regex");
    let links: Vec<String> = re_links
        .captures_iter(&stripped)
        .map(|c| c[1].trim().to_owned())
        .filter(|u| !u.to_ascii_lowercase().starts_with("javascript:"))
        .collect();

    let re_tables = Regex::new(r"(?is)<table\b[^>]*>(.*?)</table>").expect("valid regex");
    let re_tr = Regex::new(r"(?is)<tr\b[^>]*>(.*?)</tr>").expect("valid regex");
    let re_cell = Regex::new(r"(?is)<t[hd]\b[^>]*>(.*?)</t[hd]>").expect("valid regex");
    let re_tags = Regex::new(r"(?is)<[^>]+>").expect("valid regex");

    let mut tables = Vec::new();
    for (idx, cap) in re_tables.captures_iter(&stripped).enumerate() {
        let tbl_body = &cap[1];
        let mut rows = Vec::new();
        for tr in re_tr.captures_iter(tbl_body) {
            let cells: Vec<String> = re_cell
                .captures_iter(&tr[1])
                .map(|c| html_unescape(re_tags.replace_all(&c[1], " ").trim()))
                .collect();
            if !cells.is_empty() {
                rows.push(cells);
            }
        }
        if !rows.is_empty() {
            let headers = rows.remove(0);
            tables.push(ExtractedTable {
                name: format!("HTML Table {}", idx + 1),
                headers,
                rows,
                location: SourceLocation {
                    element_id: Some(format!("html_table_{}", idx + 1)),
                    ..SourceLocation::default()
                },
                formulas: Vec::new(),
                warnings: Vec::new(),
            });
        }
    }

    // Split sections on <h1>..<h6> tags.
    let re_heading = Regex::new(r"(?is)<h([1-6])\b[^>]*>(.*?)</h[1-6]>").expect("valid regex");
    let mut sections = Vec::new();
    let mut last_end = 0usize;
    let mut cur_title = title.clone().unwrap_or_else(|| filename.to_owned());
    let mut cur_level = 1u8;
    let mut heading_stack = Vec::new();

    for cap in re_heading.captures_iter(&stripped) {
        let full = cap.get(0).unwrap();
        let before = re_tags.replace_all(&stripped[last_end..full.start()], " ");
        let body = collapse_whitespace(&html_unescape(&before));
        if !body.is_empty() {
            sections.push(DocumentSection {
                title: cur_title.clone(),
                level: cur_level,
                content: body,
                location: SourceLocation {
                    heading_path: heading_stack.clone(),
                    ..SourceLocation::default()
                },
            });
        }
        cur_level = cap[1].parse::<u8>().unwrap_or(1);
        cur_title = collapse_whitespace(&html_unescape(&re_tags.replace_all(&cap[2], "")));
        while heading_stack.len() >= usize::from(cur_level) {
            heading_stack.pop();
        }
        heading_stack.push(cur_title.clone());
        last_end = full.end();
    }
    let tail = collapse_whitespace(&html_unescape(
        &re_tags.replace_all(&stripped[last_end..], " "),
    ));
    if !tail.is_empty() || sections.is_empty() {
        sections.push(DocumentSection {
            title: cur_title,
            level: cur_level,
            content: tail,
            location: SourceLocation {
                heading_path: heading_stack,
                ..SourceLocation::default()
            },
        });
    }

    let mut metadata = BTreeMap::new();
    if let Some(ref t) = title {
        metadata.insert("title".to_owned(), t.clone());
    }
    metadata.insert("trust_level".to_owned(), "untrusted_html".to_owned());

    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Html,
        filename: filename.to_owned(),
        title,
        metadata,
        sections,
        tables,
        code_blocks: Vec::new(),
        links,
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

fn parse_svg_document(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let raw = String::from_utf8_lossy(bytes);
    let mut warnings = Vec::new();
    if raw.to_ascii_lowercase().contains("<script") {
        warnings
            .push("SVG contains <script> tags which must be sanitized before preview".to_owned());
    }
    let re_text = Regex::new(r"(?is)<text\b[^>]*>(.*?)</text>").expect("valid regex");
    let re_tags = Regex::new(r"(?is)<[^>]+>").expect("valid regex");
    let labels: Vec<String> = re_text
        .captures_iter(&raw)
        .map(|c| collapse_whitespace(&xml_unescape(&re_tags.replace_all(&c[1], ""))))
        .filter(|s| !s.is_empty())
        .collect();
    let content = labels.join("\n");
    let total_chars = content.len();
    Ok(ParsedDocument {
        format: DocumentFormat::Svg,
        filename: filename.to_owned(),
        title: Some(filename.to_owned()),
        metadata: BTreeMap::from([("text_labels".to_owned(), labels.len().to_string())]),
        sections: vec![DocumentSection {
            title: filename.to_owned(),
            level: 1,
            content,
            location: SourceLocation::default(),
        }],
        tables: Vec::new(),
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

// ---------------------------------------------------------------------------
// 8. LaTeX Ingestion (sections, equations, citations — zero command execution)
// ---------------------------------------------------------------------------

fn parse_latex(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let raw = String::from_utf8_lossy(bytes);
    let mut metadata = BTreeMap::new();
    let mut warnings = Vec::new();
    if raw.contains("\\write18") || raw.contains("\\immediate\\write") {
        warnings.push(
            "LaTeX contains shell-escape command patterns (treated strictly as untrusted text; never executed)"
                .to_owned(),
        );
    }

    let re_title = Regex::new(r"\\title\{([^}]*)\}").expect("valid regex");
    let re_author = Regex::new(r"\\author\{([^}]*)\}").expect("valid regex");
    let title = re_title.captures(&raw).map(|c| c[1].trim().to_owned());
    if let Some(ref t) = title {
        metadata.insert("title".to_owned(), t.clone());
    }
    if let Some(cap) = re_author.captures(&raw) {
        metadata.insert("author".to_owned(), cap[1].trim().to_owned());
    }

    let re_eq_env =
        Regex::new(r"(?s)\\begin\{equation\*?\}(.*?)\\end\{equation\*?\}").expect("valid regex");
    let mut equations: Vec<String> = re_eq_env
        .captures_iter(&raw)
        .map(|c| c[1].trim().to_owned())
        .collect();
    equations.extend(extract_dollar_equations(&raw));

    let re_cite = Regex::new(r"\\cite(?:\[[^\]]*\])?\{([^}]+)\}").expect("valid regex");
    let citations: Vec<String> = re_cite
        .captures_iter(&raw)
        .flat_map(|c| {
            c[1].split(',')
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .collect::<Vec<_>>()
        })
        .collect();

    let re_sec = Regex::new(r"\\(sub)?(sub)?section\*?\{([^}]*)\}").expect("valid regex");
    let mut sections = Vec::new();
    let mut last_end = 0usize;
    let mut cur_title = title.clone().unwrap_or_else(|| filename.to_owned());
    let mut cur_level = 1u8;
    let mut heading_stack = Vec::new();

    for cap in re_sec.captures_iter(&raw) {
        let full = cap.get(0).unwrap();
        let body = raw[last_end..full.start()].trim();
        if !body.is_empty() {
            sections.push(DocumentSection {
                title: cur_title.clone(),
                level: cur_level,
                content: body.to_owned(),
                location: SourceLocation {
                    heading_path: heading_stack.clone(),
                    ..SourceLocation::default()
                },
            });
        }
        cur_level = 1 + u8::from(cap.get(1).is_some()) + u8::from(cap.get(2).is_some());
        cur_title = cap[3].trim().to_owned();
        while heading_stack.len() >= usize::from(cur_level) {
            heading_stack.pop();
        }
        heading_stack.push(cur_title.clone());
        last_end = full.end();
    }
    let tail = raw[last_end..].trim();
    if !tail.is_empty() || sections.is_empty() {
        sections.push(DocumentSection {
            title: cur_title,
            level: cur_level,
            content: tail.to_owned(),
            location: SourceLocation {
                heading_path: heading_stack,
                ..SourceLocation::default()
            },
        });
    }

    let total_chars = sections.iter().map(|s| s.content.len()).sum();
    Ok(ParsedDocument {
        format: DocumentFormat::Latex,
        filename: filename.to_owned(),
        title,
        metadata,
        sections,
        tables: Vec::new(),
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations,
        citations,
        warnings,
        needs_ocr: false,
        total_chars,
    })
}

// ---------------------------------------------------------------------------
// 9. Image Metadata Extraction (reuses M7b + OCR pipeline)
// ---------------------------------------------------------------------------

fn parse_image_metadata(filename: &str, bytes: &[u8]) -> Result<ParsedDocument, WorkToolError> {
    let mut metadata = BTreeMap::new();
    metadata.insert("size_bytes".to_owned(), bytes.len().to_string());
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) && bytes.len() >= 24 {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        metadata.insert("image_format".to_owned(), "png".to_owned());
        metadata.insert("width".to_owned(), w.to_string());
        metadata.insert("height".to_owned(), h.to_string());
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        metadata.insert("image_format".to_owned(), "jpeg".to_owned());
    } else if bytes.starts_with(b"GIF8") && bytes.len() >= 10 {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]);
        let h = u16::from_le_bytes([bytes[8], bytes[9]]);
        metadata.insert("image_format".to_owned(), "gif".to_owned());
        metadata.insert("width".to_owned(), w.to_string());
        metadata.insert("height".to_owned(), h.to_string());
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        metadata.insert("image_format".to_owned(), "webp".to_owned());
    }

    Ok(ParsedDocument {
        format: DocumentFormat::Image,
        filename: filename.to_owned(),
        title: Some(filename.to_owned()),
        metadata,
        sections: Vec::new(),
        tables: Vec::new(),
        code_blocks: Vec::new(),
        links: Vec::new(),
        equations: Vec::new(),
        citations: Vec::new(),
        warnings: vec![
            "Image requires OCR or a vision-capable model for text/content extraction.".to_owned(),
        ],
        needs_ocr: true,
        total_chars: 0,
    })
}

fn extract_dollar_equations(text: &str) -> Vec<String> {
    let re = Regex::new(r"(?s)\$\$(.+?)\$\$").expect("valid regex");
    re.captures_iter(text)
        .map(|c| c[1].trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn local_xml_name(raw: &str) -> &str {
    raw.rsplit(':').next().unwrap_or(raw)
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn html_unescape(s: &str) -> String {
    xml_unescape(s).replace("&nbsp;", " ")
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
