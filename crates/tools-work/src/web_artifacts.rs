//! HTML/CSS/Controlled Interactive Web Artifacts, Dashboards, Strict SVG/HTML Sanitization,
//! and Sandboxed Preview Security Boundaries (`M11 §12.7-12.9, §14, §23`).

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::artifacts::{ContentBlock, StructuredArtifactSpec};
use crate::design::{ArtifactThemeMode, DesignTokens};
use crate::error::WorkToolError;
use crate::rendering::xml_escape;
use crate::visualization::DataOrigin;

/// Strict Content-Security-Policy applied to every generated static HTML artifact & preview.
pub const STRICT_STATIC_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src 'none'; script-src 'none'; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none';";

/// Controlled CSP for declarative bundled interactive dashboards (no network, no eval, no forms).
pub const STRICT_SANDBOX_INTERACTIVE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src 'none'; script-src 'unsafe-inline'; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none';";

/// Explicit sandbox security metadata attached to every previewable HTML/SVG artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxedPreviewPolicy {
    pub csp: String,
    pub allow_scripts: bool,
    pub allow_network: bool,
    pub allow_filesystem: bool,
    pub allow_credentials: bool,
    pub read_only: bool,
    pub max_bytes: usize,
}

impl SandboxedPreviewPolicy {
    #[must_use]
    pub fn strict_static() -> Self {
        Self {
            csp: STRICT_STATIC_CSP.to_owned(),
            allow_scripts: false,
            allow_network: false,
            allow_filesystem: false,
            allow_credentials: false,
            read_only: true,
            max_bytes: 2 * 1024 * 1024,
        }
    }

    #[must_use]
    pub fn controlled_declarative() -> Self {
        Self {
            csp: STRICT_SANDBOX_INTERACTIVE_CSP.to_owned(),
            allow_scripts: false,
            allow_network: false,
            allow_filesystem: false,
            allow_credentials: false,
            read_only: true,
            max_bytes: 2 * 1024 * 1024,
        }
    }
}

/// Output of SVG sanitization recording every stripped unsafe construct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedSvgResult {
    pub sanitized_svg: String,
    pub stripped_items: Vec<String>,
}

/// Output of HTML sanitization & sandboxed preview preparation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedHtmlPreview {
    pub sanitized_html: String,
    pub plain_text_fallback: String,
    pub policy: SandboxedPreviewPolicy,
    pub stripped_items: Vec<String>,
}

/// Sanitizes SVG strictly using a real XML tokenizer (`quick-xml`) rather than regexes
/// (`M11 §12.9`): strips `<script>`, `<foreignObject>`, `<iframe>`, `<object>`, `<embed>`,
/// inline `on*` event handlers, `javascript:`/`vbscript:`/`data:text/html` URIs, and external
/// `http(s)://`/`file://` references on `href`/`xlink:href`/`src`.
pub fn sanitize_svg(raw_svg: &str) -> Result<SanitizedSvgResult, WorkToolError> {
    use quick_xml::events::{BytesStart, Event as XmlEvent};
    use quick_xml::{Reader as XmlReader, Writer as XmlWriter};
    use std::io::Cursor;

    if raw_svg.len() > 4 * 1024 * 1024 {
        return Err(WorkToolError::SecurityViolation(
            "SVG exceeds 4 MiB safety limit".to_owned(),
        ));
    }

    let mut reader = XmlReader::from_str(raw_svg);
    reader.config_mut().trim_text(false);
    let mut writer = XmlWriter::new(Cursor::new(Vec::with_capacity(raw_svg.len())));
    let mut buf = Vec::new();
    let mut stripped = Vec::new();
    let mut record_stripped = |label: &str| {
        if !stripped.iter().any(|s: &String| s == label) {
            stripped.push(label.to_owned());
        }
    };

    let mut saw_svg_root = false;
    let mut skip_depth: usize = 0;

    let filter_attrs = |e: &BytesStart<'_>, record: &mut dyn FnMut(&str)| -> BytesStart<'static> {
        let mut clean = BytesStart::new(e.name().as_ref().to_owned());
        for attr in e.attributes().flatten() {
            let key_cow = attr.key.as_ref().to_owned();
            let key_lower = key_cow.to_ascii_lowercase();
            let val_cow = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| attr.value.clone().into_owned());
            let val_trim_lower = val_cow.trim().to_ascii_lowercase();

            if key_lower.starts_with("on") {
                record("inline event handler");
                continue;
            }
            if matches!(key_lower.as_str(), "href" | "xlink:href" | "src") {
                if val_trim_lower.starts_with("javascript:")
                    || val_trim_lower.starts_with("vbscript:")
                {
                    record("javascript URI");
                    continue;
                }
                if val_trim_lower.starts_with("data:text/html")
                    || val_trim_lower.starts_with("data:image/svg+xml")
                {
                    record("unsafe data URI");
                    continue;
                }
                if val_trim_lower.starts_with("http://")
                    || val_trim_lower.starts_with("https://")
                    || val_trim_lower.starts_with("file://")
                    || val_trim_lower.starts_with("//")
                {
                    record("external resource URL");
                    continue;
                }
            }
            if key_lower == "style"
                && (val_trim_lower.contains("javascript:")
                    || val_trim_lower.contains("expression(")
                    || val_trim_lower.contains("http://")
                    || val_trim_lower.contains("https://")
                    || val_trim_lower.contains("file://"))
            {
                record("unsafe inline style");
                continue;
            }
            clean.push_attribute((key_cow.as_str(), val_cow.as_str()));
        }
        clean
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e)) => {
                let name = e.name().as_ref().to_ascii_lowercase();
                if skip_depth > 0 {
                    skip_depth += 1;
                } else if let Some(label) = forbidden_svg_element_label(&name) {
                    record_stripped(label);
                    skip_depth = 1;
                } else {
                    if name == "svg" || name.ends_with(":svg") {
                        saw_svg_root = true;
                    }
                    let clean = filter_attrs(e, &mut record_stripped);
                    let _ = writer.write_event(XmlEvent::Start(clean));
                }
            }
            Ok(XmlEvent::Empty(ref e)) => {
                let name = e.name().as_ref().to_ascii_lowercase();
                if skip_depth == 0 {
                    if let Some(label) = forbidden_svg_element_label(&name) {
                        record_stripped(label);
                    } else {
                        if name == "svg" || name.ends_with(":svg") {
                            saw_svg_root = true;
                        }
                        let clean = filter_attrs(e, &mut record_stripped);
                        let _ = writer.write_event(XmlEvent::Empty(clean));
                    }
                }
            }
            Ok(XmlEvent::End(ref e)) => {
                if skip_depth > 0 {
                    skip_depth -= 1;
                } else {
                    let _ = writer.write_event(XmlEvent::End(e.to_owned()));
                }
            }
            Ok(XmlEvent::Eof) => break,
            Ok(other) => {
                if skip_depth == 0 {
                    let _ = writer.write_event(other.into_owned());
                }
            }
            Err(err) => {
                return Err(WorkToolError::ArtifactValidation(format!(
                    "malformed SVG XML rejected during sanitization: {err}"
                )));
            }
        }
        buf.clear();
    }

    if !saw_svg_root {
        return Err(WorkToolError::ArtifactValidation(
            "input does not contain a root <svg> element".to_owned(),
        ));
    }

    let sanitized_svg = String::from_utf8(writer.into_inner().into_inner())
        .map_err(|e| WorkToolError::ArtifactValidation(format!("invalid UTF-8 in SVG: {e}")))?;
    Ok(SanitizedSvgResult {
        sanitized_svg,
        stripped_items: stripped,
    })
}

fn forbidden_svg_element_label(tag_lower: &str) -> Option<&'static str> {
    let local = tag_lower.rsplit(':').next().unwrap_or(tag_lower);
    match local {
        "script" => Some("script element"),
        "foreignobject" => Some("foreignObject element"),
        "iframe" => Some("iframe element"),
        "object" => Some("object element"),
        "embed" => Some("embed element"),
        "handler" | "listener" => Some("script handler element"),
        _ => None,
    }
}

/// Sanitizes untrusted HTML for read-only sandboxed preview using `ammonia` (`html5ever`)
/// rather than regexes (`M11 §23`).
pub fn sanitize_html_for_preview(raw_html: &str) -> Result<SanitizedHtmlPreview, WorkToolError> {
    use std::collections::HashSet;

    let policy = SandboxedPreviewPolicy::strict_static();
    if raw_html.len() > policy.max_bytes {
        return Err(WorkToolError::SecurityViolation(format!(
            "HTML preview ({} bytes) exceeds sandbox limit ({} bytes)",
            raw_html.len(),
            policy.max_bytes
        )));
    }

    let lower = raw_html.to_ascii_lowercase();
    let mut stripped = Vec::new();
    for (label, needle) in [
        ("script element", "<script"),
        ("iframe element", "<iframe"),
        ("object element", "<object"),
        ("embed element", "<embed"),
        ("base tag", "<base"),
        ("meta refresh", "http-equiv"),
        ("javascript URI", "javascript:"),
    ] {
        if lower.contains(needle) {
            stripped.push(label.to_owned());
        }
    }

    let mut builder = ammonia::Builder::default();
    let mut clean_content = HashSet::new();
    for tag in ["script", "iframe", "object", "embed", "noscript", "svg"] {
        clean_content.insert(tag);
    }
    builder.clean_content_tags(clean_content);
    // Allow only inline `data:` URLs (no network http/https or local file:// fetches in preview).
    let mut schemes = HashSet::new();
    schemes.insert("data");
    builder.url_schemes(schemes);
    builder.link_rel(Some("noopener noreferrer"));
    builder.add_generic_attributes(["id", "class"]);

    let clean_body = builder.clean(raw_html).to_string();
    let csp_meta = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
        policy.csp
    );
    let out = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  {csp_meta}\n</head>\n<body>\n{clean_body}\n</body>\n</html>"
    );

    // Readable static text fallback via ammonia with an empty tag allowlist.
    let mut text_builder = ammonia::Builder::new();
    text_builder.tags(HashSet::new());
    let mut text_clean = HashSet::new();
    for tag in ["script", "style", "iframe", "object", "embed", "noscript"] {
        text_clean.insert(tag);
    }
    text_builder.clean_content_tags(text_clean);
    let plain = text_builder
        .clean(raw_html)
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    Ok(SanitizedHtmlPreview {
        sanitized_html: out,
        plain_text_fallback: plain,
        policy,
        stripped_items: stripped,
    })
}

/// Sanitizes a standalone HTML artifact (e.g., dashboards with inline `<style>`, `<svg>`, and
/// `<table>`) using `ammonia` (`html5ever`) + strict CSP while blocking scripts, iframes,
/// event handlers, external CDN fetches, and unsafe CSS.
pub fn sanitize_html_document_artifact(raw_html: &str) -> Result<String, WorkToolError> {
    use std::collections::HashSet;

    let policy = SandboxedPreviewPolicy::strict_static();
    if raw_html.len() > policy.max_bytes {
        return Err(WorkToolError::SecurityViolation(format!(
            "HTML artifact ({} bytes) exceeds size limit ({} bytes)",
            raw_html.len(),
            policy.max_bytes
        )));
    }

    // Extract safe inline <style> blocks separately so ammonia doesn't drop them.
    let mut safe_styles = Vec::new();
    let lower = raw_html.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel_start) = lower[cursor..].find("<style") {
        let start = cursor + rel_start;
        let Some(tag_end_rel) = lower[start..].find('>') else {
            break;
        };
        let body_start = start + tag_end_rel + 1;
        let Some(close_rel) = lower[body_start..].find("</style>") else {
            break;
        };
        let css = &raw_html[body_start..body_start + close_rel];
        validate_safe_css(css)?;
        safe_styles.push(css.trim().to_owned());
        cursor = body_start + close_rel + "</style>".len();
    }

    let mut builder = ammonia::Builder::default();
    let mut clean_content = HashSet::new();
    for tag in ["script", "iframe", "object", "embed", "noscript", "style"] {
        clean_content.insert(tag);
    }
    builder.clean_content_tags(clean_content);
    builder.add_tags([
        "header",
        "nav",
        "main",
        "section",
        "article",
        "aside",
        "footer",
        "svg",
        "g",
        "rect",
        "circle",
        "ellipse",
        "line",
        "polyline",
        "polygon",
        "path",
        "text",
        "tspan",
        "title",
        "desc",
        "defs",
        "lineargradient",
        "stop",
    ]);
    builder.add_generic_attributes(["id", "class"]);
    builder.add_tag_attributes(
        "svg",
        [
            "xmlns",
            "viewbox",
            "viewBox",
            "width",
            "height",
            "role",
            "aria-label",
            "preserveaspectratio",
            "preserveAspectRatio",
        ],
    );
    for shape in [
        "g", "rect", "circle", "ellipse", "line", "polyline", "polygon", "path", "text", "tspan",
        "stop",
    ] {
        builder.add_tag_attributes(
            shape,
            [
                "x",
                "y",
                "x1",
                "y1",
                "x2",
                "y2",
                "cx",
                "cy",
                "r",
                "rx",
                "ry",
                "dx",
                "dy",
                "width",
                "height",
                "d",
                "points",
                "fill",
                "fill-opacity",
                "stroke",
                "stroke-width",
                "stroke-dasharray",
                "opacity",
                "font-size",
                "font-family",
                "font-weight",
                "text-anchor",
                "transform",
                "offset",
                "stop-color",
            ],
        );
    }
    let mut schemes = HashSet::new();
    schemes.insert("data");
    builder.url_schemes(schemes);
    builder.link_rel(Some("noopener noreferrer"));

    let body_source = if let (Some(bs), Some(be)) = (lower.find("<body"), lower.rfind("</body>")) {
        let content_start = lower[bs..].find('>').map_or(bs, |off| bs + off + 1);
        &raw_html[content_start..be]
    } else {
        raw_html
    };
    let clean_body = builder.clean(body_source).to_string();
    let style_block = if safe_styles.is_empty() {
        String::new()
    } else {
        format!("\n  <style>\n{}\n  </style>", safe_styles.join("\n"))
    };
    let csp_meta = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
        policy.csp
    );
    Ok(format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n  {csp_meta}{style_block}\n</head>\n<body>\n{clean_body}\n</body>\n</html>\n"
    ))
}

/// Validates CSS constraints (rejects `@import url(http...)`, `expression(...)`, `javascript:`).
pub fn validate_safe_css(css: &str) -> Result<(), WorkToolError> {
    let lower = css.to_ascii_lowercase();
    for forbidden in [
        "@import",
        "javascript:",
        "expression(",
        "behavior:",
        "file://",
    ] {
        if lower.contains(forbidden) {
            return Err(WorkToolError::SecurityViolation(format!(
                "CSS contains prohibited construct '{forbidden}'"
            )));
        }
    }
    Ok(())
}

/// Renders a validated [`StructuredArtifactSpec`] into deterministic, accessible, responsive
/// HTML + CSS using Kestrel's versioned [`DesignTokens`] and strict static CSP (`M11 §12.7`).
#[must_use]
pub fn render_structured_html_page(spec: &StructuredArtifactSpec, tokens: &DesignTokens) -> String {
    let css = format!(
        "{}\n\
         * {{ box-sizing: border-box; }}\n\
         body {{ margin: 0; font-family: var(--font-sans); background: var(--bg-page); color: var(--text-primary); line-height: 1.6; }}\n\
         main {{ max-width: var(--max-width); margin: 0 auto; padding: 32px 24px; }}\n\
         header {{ border-bottom: 1px solid var(--border-subtle); padding-bottom: 16px; margin-bottom: 24px; }}\n\
         h1 {{ margin: 0 0 8px 0; font-size: 2rem; }}\n\
         .subtitle, .summary {{ color: var(--text-secondary); }}\n\
         .callout {{ background: var(--bg-surface); border-left: 4px solid var(--accent-primary); padding: 12px 16px; border-radius: 6px; margin: 16px 0; }}\n\
         table {{ width: 100%; border-collapse: collapse; margin: 16px 0; font-size: 0.92rem; }}\n\
         th, td {{ border: 1px solid var(--border-subtle); padding: 8px 10px; text-align: left; }}\n\
         th {{ background: var(--bg-surface); font-weight: 600; }}\n\
         pre {{ background: var(--bg-surface); border: 1px solid var(--border-subtle); padding: 12px; border-radius: 6px; overflow-x: auto; font-family: var(--font-mono); }}\n\
         @media (max-width: 640px) {{ main {{ padding: 16px 12px; }} h1 {{ font-size: 1.5rem; }} }}",
        tokens.to_css_variables()
    );

    let mut body = String::new();
    let _ = writeln!(&mut body, "<header>");
    let _ = writeln!(&mut body, "  <h1>{}</h1>", xml_escape(&spec.title));
    if let Some(ref sub) = spec.subtitle {
        let _ = writeln!(&mut body, "  <p class=\"subtitle\">{}</p>", xml_escape(sub));
    }
    if let Some(ref summary) = spec.summary {
        let _ = writeln!(
            &mut body,
            "  <div class=\"callout\"><strong>Summary:</strong> {}</div>",
            xml_escape(summary)
        );
    }
    body.push_str("</header>\n");

    for sec in &spec.sections {
        let tag = format!("h{}", sec.level.clamp(1, 5) + 1);
        let _ = writeln!(
            &mut body,
            "<section id=\"{}\">\n  <{tag}>{}</{tag}>",
            xml_escape(&sec.id),
            xml_escape(&sec.heading)
        );
        for block in &sec.blocks {
            match block {
                ContentBlock::Heading { level, text } => {
                    let h = format!("h{}", (*level).clamp(1, 6));
                    let _ = writeln!(&mut body, "  <{h}>{}</{h}>", xml_escape(text));
                }
                ContentBlock::Paragraph { text } => {
                    let _ = writeln!(&mut body, "  <p>{}</p>", xml_escape(text));
                }
                ContentBlock::List { ordered, items } => {
                    let tag = if *ordered { "ol" } else { "ul" };
                    let _ = writeln!(&mut body, "  <{tag}>");
                    for item in items {
                        let _ = writeln!(&mut body, "    <li>{}</li>", xml_escape(item));
                    }
                    let _ = writeln!(&mut body, "  </{tag}>");
                }
                ContentBlock::Table {
                    title,
                    headers,
                    rows,
                    ..
                } => {
                    if let Some(t) = title {
                        let _ = writeln!(&mut body, "  <p><strong>{}</strong></p>", xml_escape(t));
                    }
                    body.push_str("  <table><thead><tr>");
                    for h in headers {
                        let _ = write!(&mut body, "<th>{}</th>", xml_escape(h));
                    }
                    body.push_str("</tr></thead><tbody>");
                    for row in rows {
                        body.push_str("<tr>");
                        for c in row {
                            let _ = write!(&mut body, "<td>{}</td>", xml_escape(c));
                        }
                        body.push_str("</tr>");
                    }
                    body.push_str("</tbody></table>\n");
                }
                ContentBlock::CodeBlock { code, .. } => {
                    let _ = writeln!(&mut body, "  <pre><code>{}</code></pre>", xml_escape(code));
                }
                ContentBlock::Callout { title, body: b, .. } => {
                    let _ = writeln!(
                        &mut body,
                        "  <div class=\"callout\"><strong>{}</strong>: {}</div>",
                        xml_escape(title),
                        xml_escape(b)
                    );
                }
                ContentBlock::Equation { latex, .. } => {
                    let _ = writeln!(
                        &mut body,
                        "  <pre class=\"equation\">{}</pre>",
                        xml_escape(latex)
                    );
                }
                ContentBlock::Citation { key, text, .. } => {
                    let _ = writeln!(
                        &mut body,
                        "  <p class=\"citation\">[{}] {}</p>",
                        xml_escape(key),
                        xml_escape(text)
                    );
                }
                ContentBlock::Link { label, url } => {
                    let _ = writeln!(
                        &mut body,
                        "  <p><a href=\"{}\" rel=\"noopener noreferrer\">{}</a></p>",
                        xml_escape(url),
                        xml_escape(label)
                    );
                }
                ContentBlock::ChartRef {
                    title, svg_inline, ..
                }
                | ContentBlock::DiagramRef {
                    title, svg_inline, ..
                } => {
                    let _ = writeln!(
                        &mut body,
                        "  <figure><figcaption>{}</figcaption>",
                        xml_escape(title)
                    );
                    if let Some(svg) = svg_inline
                        && let Ok(clean) = sanitize_svg(svg)
                    {
                        body.push_str(&clean.sanitized_svg);
                    }
                    body.push_str("</figure>\n");
                }
                ContentBlock::ImageRef { alt, caption, .. } => {
                    let cap = caption.as_deref().unwrap_or(alt);
                    let _ = writeln!(
                        &mut body,
                        "  <figure><figcaption>{}</figcaption></figure>",
                        xml_escape(cap)
                    );
                }
                ContentBlock::EmbeddedArtifactRef { label, .. } => {
                    let _ = writeln!(
                        &mut body,
                        "  <p><em>Artifact: {}</em></p>",
                        xml_escape(label)
                    );
                }
            }
        }
        body.push_str("</section>\n");
    }

    if !spec.sources.is_empty() {
        body.push_str("<footer><h2>Sources</h2><ul>");
        for src in &spec.sources {
            let loc = src
                .location
                .as_deref()
                .map(|l| format!(" ({})", xml_escape(l)))
                .unwrap_or_default();
            let _ = write!(
                &mut body,
                "<li><strong>{}</strong>{loc} — <code>{}</code></li>",
                xml_escape(&src.label),
                xml_escape(&src.resource_id)
            );
        }
        body.push_str("</ul></footer>\n");
    }

    format!(
        "<!DOCTYPE html>\n\
         <html lang=\"en\">\n\
         <head>\n\
           <meta charset=\"UTF-8\">\n\
           <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n\
           <meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_STATIC_CSP}\">\n\
           <title>{}</title>\n\
           <style>\n{css}\n  </style>\n\
         </head>\n\
         <body>\n\
         <main>\n\
         {body}\
         </main>\n\
         </body>\n\
         </html>\n",
        xml_escape(&spec.title)
    )
}

// ---------------------------------------------------------------------------
// Dashboard Composition (`M11 §14`) — Controlled Declarative Interactions + Static Fallback
// ---------------------------------------------------------------------------

/// One KPI card inside a [`DashboardSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardKpiCard {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    #[serde(default)]
    pub data_origin: DataOrigin,
}

/// One tabular panel inside a [`DashboardSpec`] supporting declarative filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardTablePanel {
    pub id: String,
    pub title: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    #[serde(default)]
    pub filterable: bool,
}

/// One embedded chart panel inside a [`DashboardSpec`] (reusing `visualization.rs` SVG output).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardChartPanel {
    pub id: String,
    pub title: String,
    pub svg: String,
    #[serde(default)]
    pub data_origin: DataOrigin,
}

/// Structured Dashboard specification (`M11 §14`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardSpec {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub kpis: Vec<DashboardKpiCard>,
    #[serde(default)]
    pub charts: Vec<DashboardChartPanel>,
    #[serde(default)]
    pub tables: Vec<DashboardTablePanel>,
    #[serde(default)]
    pub enable_declarative_controls: bool,
    #[serde(default)]
    pub data_sources: Vec<String>,
    #[serde(default)]
    pub theme: ArtifactThemeMode,
}

/// Rendered Dashboard containing both interactive-sandboxed HTML and guaranteed static fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedDashboard {
    pub title: String,
    pub html: String,
    pub static_fallback_html: String,
    pub policy: SandboxedPreviewPolicy,
}

/// Validates and composes a [`DashboardSpec`] using only trusted declarative controls and
/// sanitized embedded chart SVGs (`M11 §14`).
pub fn render_dashboard(spec: &DashboardSpec) -> Result<RenderedDashboard, WorkToolError> {
    if spec.title.trim().is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "dashboard title must not be empty".to_owned(),
        ));
    }
    if spec.kpis.is_empty() && spec.charts.is_empty() && spec.tables.is_empty() {
        return Err(WorkToolError::SchemaValidation(
            "dashboard must include at least one KPI, chart, or table".to_owned(),
        ));
    }

    let tokens = DesignTokens::for_mode(spec.theme);
    let mut sanitized_charts = Vec::with_capacity(spec.charts.len());
    for chart in &spec.charts {
        let clean = sanitize_svg(&chart.svg)?;
        sanitized_charts.push((chart, clean.sanitized_svg));
    }

    let mut body = String::new();
    let _ = writeln!(&mut body, "<header><h1>{}</h1>", xml_escape(&spec.title));
    if let Some(ref s) = spec.summary {
        let _ = writeln!(&mut body, "<p class=\"subtitle\">{}</p>", xml_escape(s));
    }
    body.push_str("</header>\n");

    if !spec.kpis.is_empty() {
        body.push_str("<section class=\"kpi-grid\" aria-label=\"Key Metrics\">\n");
        for kpi in &spec.kpis {
            let _ = writeln!(
                &mut body,
                "  <article class=\"kpi-card\"><div class=\"kpi-label\">{}</div><div class=\"kpi-value\">{}</div><div class=\"kpi-meta\">{}</div></article>",
                xml_escape(&kpi.label),
                xml_escape(&kpi.value),
                xml_escape(kpi.change.as_deref().unwrap_or(kpi.data_origin.label())),
            );
        }
        body.push_str("</section>\n");
    }

    if !sanitized_charts.is_empty() {
        body.push_str("<section class=\"charts-grid\" aria-label=\"Charts\">\n");
        for (chart, clean_svg) in &sanitized_charts {
            let _ = writeln!(
                &mut body,
                "  <details class=\"panel\" open><summary>{} <span class=\"badge\">{}</span></summary><div class=\"chart-wrap\">{clean_svg}</div></details>",
                xml_escape(&chart.title),
                xml_escape(chart.data_origin.label())
            );
        }
        body.push_str("</section>\n");
    }

    for tbl in &spec.tables {
        let _ = writeln!(
            &mut body,
            "<details class=\"panel\" open><summary>{}</summary>",
            xml_escape(&tbl.title)
        );
        if tbl.filterable && spec.enable_declarative_controls {
            let _ = writeln!(
                &mut body,
                "  <input type=\"search\" class=\"kestrel-table-filter\" data-target=\"tbl-{}\" placeholder=\"Filter rows...\" aria-label=\"Filter {}\">",
                xml_escape(&tbl.id),
                xml_escape(&tbl.title)
            );
        }
        let _ = write!(
            &mut body,
            "  <table id=\"tbl-{}\"><thead><tr>",
            xml_escape(&tbl.id)
        );
        for h in &tbl.headers {
            let _ = write!(&mut body, "<th>{}</th>", xml_escape(h));
        }
        body.push_str("</tr></thead><tbody>");
        for row in tbl.rows.iter().take(500) {
            body.push_str("<tr>");
            for cell in row {
                let _ = write!(&mut body, "<td>{}</td>", xml_escape(cell));
            }
            body.push_str("</tr>");
        }
        body.push_str("</tbody></table></details>\n");
    }

    if !spec.data_sources.is_empty() {
        let _ = writeln!(
            &mut body,
            "<footer class=\"subtitle\">Data provenance: {}</footer>",
            xml_escape(&spec.data_sources.join(" · "))
        );
    }

    let css = format!(
        "{}\n\
         * {{ box-sizing: border-box; }}\n\
         body {{ margin: 0; font-family: var(--font-sans); background: var(--bg-page); color: var(--text-primary); }}\n\
         main {{ max-width: 1120px; margin: 0 auto; padding: 24px; }}\n\
         .subtitle {{ color: var(--text-secondary); font-size: 0.9rem; }}\n\
         .kpi-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 12px; margin: 16px 0; }}\n\
         .kpi-card {{ background: var(--bg-surface); border: 1px solid var(--border-subtle); border-radius: 10px; padding: 14px; }}\n\
         .kpi-label {{ color: var(--text-secondary); font-size: 0.82rem; }}\n\
         .kpi-value {{ font-size: 1.6rem; font-weight: 700; color: var(--accent-primary); margin: 4px 0; }}\n\
         .kpi-meta {{ font-size: 0.78rem; color: var(--text-secondary); }}\n\
         .panel {{ background: var(--bg-surface); border: 1px solid var(--border-subtle); border-radius: 10px; padding: 14px; margin: 14px 0; }}\n\
         .panel summary {{ font-weight: 600; cursor: pointer; }}\n\
         .badge {{ font-size: 0.75rem; color: var(--text-secondary); font-weight: 400; margin-left: 8px; }}\n\
         .kestrel-table-filter {{ width: 100%; max-width: 320px; margin: 10px 0; padding: 6px 10px; border: 1px solid var(--border-subtle); border-radius: 6px; background: var(--bg-page); color: var(--text-primary); }}\n\
         table {{ width: 100%; border-collapse: collapse; margin-top: 8px; font-size: 0.88rem; }}\n\
         th, td {{ border: 1px solid var(--border-subtle); padding: 6px 8px; text-align: left; }}\n\
         th {{ background: var(--bg-page); }}",
        tokens.to_css_variables()
    );

    // Static fallback uses zero JS and strict static CSP (native HTML <details> still collapses!).
    let static_fallback_html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"UTF-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n  <meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_STATIC_CSP}\">\n  <title>{}</title>\n  <style>\n{css}\n  </style>\n</head>\n<body>\n<main>\n{body}</main>\n</body>\n</html>\n",
        xml_escape(&spec.title)
    );

    // Controlled bundled declarative filter script (never model-authored arbitrary JS!).
    let (html, policy) = if spec.enable_declarative_controls {
        let bundled_runtime = "<script>\n\
            (function() {\n\
              document.querySelectorAll('.kestrel-table-filter').forEach(function(input) {\n\
                input.addEventListener('input', function() {\n\
                  var q = input.value.toLowerCase();\n\
                  var tbl = document.getElementById(input.dataset.target);\n\
                  if (!tbl) return;\n\
                  tbl.querySelectorAll('tbody tr').forEach(function(tr) {\n\
                    tr.style.display = tr.textContent.toLowerCase().indexOf(q) >= 0 ? '' : 'none';\n\
                  });\n\
                });\n\
              });\n\
            })();\n\
            </script>";
        let interactive_html = format!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"UTF-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n  <meta http-equiv=\"Content-Security-Policy\" content=\"{STRICT_SANDBOX_INTERACTIVE_CSP}\">\n  <title>{}</title>\n  <style>\n{css}\n  </style>\n</head>\n<body>\n<main>\n{body}<noscript><p class=\"subtitle\">Static fallback active (scripts disabled).</p></noscript>\n</main>\n{bundled_runtime}\n</body>\n</html>\n",
            xml_escape(&spec.title)
        );
        (
            interactive_html,
            SandboxedPreviewPolicy::controlled_declarative(),
        )
    } else {
        (
            static_fallback_html.clone(),
            SandboxedPreviewPolicy::strict_static(),
        )
    };

    Ok(RenderedDashboard {
        title: spec.title.clone(),
        html,
        static_fallback_html,
        policy,
    })
}
