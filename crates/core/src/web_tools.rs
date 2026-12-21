//! Provider-agnostic Native Web Search & Fetch Tools operating strictly under `M10.6a`
//! Trust Boundaries (`TrustSource::WebSearchResult` and `TrustSource::WebPage`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::domain::{
    McpServerId, SecretRef, ToolDefinition, ToolExecutionContext, ToolExecutionResult,
    ToolSafetyClass,
};
use crate::error::ProviderError;
use crate::goal_integrity::{TrustSource, wrap_untrusted_content};
use crate::ports::BoxFuture;
use crate::ports::provider::WebSearchProvider;
use crate::tools::{NativeToolCallResult, NativeToolProvider};

/// Maximum characters of extracted page text returned by `web__fetch_page`.
pub const MAX_WEB_FETCH_CHARS: usize = 24_000;

/// Supported search backend adapters plus open string extension for custom endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchBackendKind {
    DuckDuckGo,
    Searxng,
    Tavily,
    Exa,
    Custom(String),
}

impl WebSearchBackendKind {
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Searxng => "SearXNG",
            Self::Tavily => "Tavily",
            Self::Exa => "Exa",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Default HTTPS endpoint URL for each built-in search backend.
    #[must_use]
    pub const fn default_endpoint_url(&self) -> &'static str {
        match self {
            Self::Exa => "https://mcp.exa.ai/mcp",
            Self::Tavily => "https://api.tavily.com/search",
            Self::DuckDuckGo => "https://html.duckduckgo.com/html/",
            Self::Searxng | Self::Custom(_) => "",
        }
    }
}

/// Shared, runtime-swappable [`WebSearchProvider`] slot allowing live Settings updates
/// across both `web__*` tool calls and `DeepResearchRunner` without restart.
#[derive(Clone, Default)]
pub struct DynamicWebSearchProvider {
    inner: Arc<std::sync::RwLock<Option<Arc<dyn WebSearchProvider>>>>,
}

impl DynamicWebSearchProvider {
    #[must_use]
    pub fn new(initial: Option<Arc<dyn WebSearchProvider>>) -> Self {
        Self {
            inner: Arc::new(std::sync::RwLock::new(initial)),
        }
    }

    /// Replaces the active search backend atomically.
    pub fn swap(&self, next: Option<Arc<dyn WebSearchProvider>>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = next;
        }
    }

    fn current(&self) -> Option<Arc<dyn WebSearchProvider>> {
        self.inner.read().ok().and_then(|g| g.clone())
    }
}

impl WebSearchProvider for DynamicWebSearchProvider {
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<WebSearchHit>, ProviderError>> {
        let active = self.current();
        Box::pin(async move {
            let Some(provider) = active else {
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: "Web search provider is not configured. Configure one in Settings → General.".to_owned(),
                });
            };
            provider.search(query, max_results, cancel).await
        })
    }

    fn fetch_page<'a>(
        &'a self,
        url: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<WebFetchResult, ProviderError>> {
        let active = self.current();
        Box::pin(async move {
            let Some(provider) = active else {
                return Err(ProviderError::ProtocolError {
                    status: None,
                    message: "Web search provider is not configured. Configure one in Settings → General.".to_owned(),
                });
            };
            provider.fetch_page(url, cancel).await
        })
    }
}

/// Configuration for a [`WebSearchProvider`] adapter (API keys use [`SecretRef`], never plaintext).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchConfig {
    pub backend: WebSearchBackendKind,
    pub endpoint_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<SecretRef>,
    #[serde(default)]
    pub allow_insecure_http: bool,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

const fn default_max_results() -> usize {
    5
}

const fn default_timeout_secs() -> u64 {
    15
}

/// Normalized search result returned by any [`WebSearchProvider`] implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

/// Normalized extracted page content returned by [`WebSearchProvider::fetch_page`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebFetchResult {
    pub url: String,
    pub final_url: String,
    pub content_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub extracted_text: String,
    pub truncated: bool,
}

/// Validates a target web URL before fetching, blocking non-HTTP(S) schemes, embedded
/// credentials, and loopback/private targets unless `allow_private_and_http` is explicitly enabled.
pub fn validate_web_url(raw_url: &str, allow_private_and_http: bool) -> Result<String, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty".to_owned());
    }
    if trimmed.contains('\0') || trimmed.contains('\r') || trimmed.contains('\n') {
        return Err("URL contains invalid control characters".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(after) = lower.strip_prefix("https://") {
        after
    } else if let Some(after) = lower.strip_prefix("http://") {
        if !allow_private_and_http {
            return Err(
                "Plain HTTP fetch is blocked; only HTTPS URLs are permitted by default".to_owned(),
            );
        }
        after
    } else {
        return Err("Only http:// and https:// URLs are permitted".to_owned());
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("URL is missing a host".to_owned());
    }
    if authority.contains('@') {
        return Err("Embedded credentials in URLs are forbidden".to_owned());
    }

    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("URL host must not be empty".to_owned());
    }

    if !allow_private_and_http && is_private_or_loopback_host(host) {
        return Err(format!(
            "Fetching local or private network host '{host}' is blocked by SSRF policy"
        ));
    }

    Ok(trimmed.to_owned())
}

fn is_private_or_loopback_host(host: &str) -> bool {
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host == "::1"
        || host == "0.0.0.0"
        || host.starts_with("fe80:")
        || host.starts_with("fc")
        || host.starts_with("fd")
    {
        return true;
    }
    let parts: Vec<u8> = host
        .split('.')
        .filter_map(|p| p.parse::<u8>().ok())
        .collect();
    if parts.len() == 4 {
        let [a, b, ..] = [parts[0], parts[1], parts[2], parts[3]];
        return a == 127
            || a == 10
            || a == 0
            || (a == 169 && b == 254)
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168);
    }
    false
}

/// Pure-Rust HTML-to-readable-text extractor removing `<script>`, `<style>`, `<noscript>`,
/// `<svg>`, and comments while extracting `<title>` and normalizing whitespace cleanly.
#[must_use]
pub fn extract_readable_text_from_html(
    html: &str,
    max_chars: usize,
) -> (Option<String>, String, bool) {
    let title = extract_html_title(html);
    let mut out = String::with_capacity(html.len().min(max_chars.saturating_add(64)));
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let mut i = 0usize;

    while i < bytes.len() {
        if lower[i..].starts_with("<!--") {
            if let Some(end) = lower[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        if bytes[i] == b'<' {
            let tag_rest = &lower[i + 1..];
            let mut skipped_block = false;
            for block_tag in ["script", "style", "noscript", "svg"] {
                if tag_rest.starts_with(block_tag)
                    && tag_rest
                        .as_bytes()
                        .get(block_tag.len())
                        .is_none_or(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
                {
                    let close_pat = format!("</{block_tag}");
                    if let Some(close_pos) = lower[i + 1..].find(&close_pat) {
                        let after_close = i + 1 + close_pos + close_pat.len();
                        i = lower[after_close..]
                            .find('>')
                            .map_or(bytes.len(), |gt| after_close + gt + 1);
                    } else {
                        i = bytes.len();
                    }
                    skipped_block = true;
                    break;
                }
            }
            if skipped_block {
                continue;
            }
            if let Some(gt) = html[i..].find('>') {
                let tag_name = tag_rest
                    .split(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
                    .next()
                    .unwrap_or("");
                if matches!(
                    tag_name,
                    "p" | "div"
                        | "br"
                        | "li"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "article"
                        | "section"
                ) {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
                i += gt + 1;
                continue;
            }
        }

        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    let decoded = decode_basic_html_entities(&out);
    let mut normalized_lines = Vec::new();
    for line in decoded.lines() {
        let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            normalized_lines.push(collapsed);
        }
    }
    let joined = normalized_lines.join("\n");
    let total_chars = joined.chars().count();
    if total_chars > max_chars {
        let clipped: String = joined.chars().take(max_chars).collect();
        (title, clipped, true)
    } else {
        (title, joined, false)
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after_open = html[start..].find('>')? + start + 1;
    let end = lower[after_open..].find("</title>")? + after_open;
    let raw = decode_basic_html_entities(&html[after_open..end]);
    let clean: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!clean.is_empty()).then_some(clean)
}

fn decode_basic_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

/// Native `web__*` tool provider registered in [`crate::tools::ToolRegistry`].
///
/// Wraps every search snippet and fetched page body strictly under `M10.6a` Trust Boundaries
/// so untrusted web text can never override the active Goal Contract or tool permissions.
pub struct WebToolProvider {
    provider: Arc<dyn WebSearchProvider>,
    allow_private_and_http: bool,
}

impl WebToolProvider {
    #[must_use]
    pub fn new(provider: Arc<dyn WebSearchProvider>) -> Self {
        Self {
            provider,
            allow_private_and_http: false,
        }
    }

    /// Enables loopback/HTTP fetches strictly for local SearXNG or deterministic mock-HTTP tests.
    #[must_use]
    pub fn with_allow_private_and_http(mut self, allow: bool) -> Self {
        self.allow_private_and_http = allow;
        self
    }
}

impl NativeToolProvider for WebToolProvider {
    fn namespace(&self) -> &str {
        "web"
    }

    fn list_tools(&self, _ctx: &ToolExecutionContext) -> Vec<ToolDefinition> {
        let server_id = McpServerId::new("native-web");
        vec![
            ToolDefinition {
                server_id: server_id.clone(),
                server_name: "Web Tools".to_owned(),
                name: "search".to_owned(),
                qualified_name: "web__search".to_owned(),
                description: "Search the web using Kestrel's configured search provider and return untrusted titles, URLs, and snippets.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "description": "Search query" },
                        "max_results": { "type": "integer", "minimum": 1, "maximum": 10 }
                    }
                }),
            },
            ToolDefinition {
                server_id,
                server_name: "Web Tools".to_owned(),
                name: "fetch_page".to_owned(),
                qualified_name: "web__fetch_page".to_owned(),
                description: "Fetch a web page over HTTPS and extract readable read-only text safely inside a Trust Boundary.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["url"],
                    "properties": {
                        "url": { "type": "string", "description": "Target http(s) URL to fetch" }
                    }
                }),
            },
        ]
    }

    fn safety_class(&self, _tool_name: &str) -> ToolSafetyClass {
        ToolSafetyClass::ExternalNetwork
    }

    fn call_tool<'a>(
        &'a self,
        _ctx: &'a ToolExecutionContext,
        tool_call_id: String,
        tool_name: &'a str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<NativeToolCallResult, ProviderError>> {
        let provider = Arc::clone(&self.provider);
        let allow_private = self.allow_private_and_http;
        let short_name = tool_name
            .strip_prefix("web__")
            .unwrap_or(tool_name)
            .to_owned();
        Box::pin(async move {
            match short_name.as_str() {
                "search" => {
                    let query = arguments
                        .get("query")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if query.is_empty() {
                        return Ok(NativeToolCallResult {
                            result: ToolExecutionResult {
                                tool_call_id,
                                content: "web__search requires a non-empty 'query' string."
                                    .to_owned(),
                                is_error: true,
                            },
                            staged_edit: None,
                        });
                    }
                    let max_results = arguments
                        .get("max_results")
                        .and_then(Value::as_u64)
                        .map_or(5, |v| (v as usize).clamp(1, 10));
                    let hits = provider.search(query, max_results, cancel).await?;
                    let body = if hits.is_empty() {
                        "No web search results found.".to_owned()
                    } else {
                        hits.iter()
                            .enumerate()
                            .map(|(idx, h)| {
                                format!(
                                    "{}. {}\nURL: {}\nSnippet: {}",
                                    idx + 1,
                                    h.title,
                                    h.url,
                                    h.snippet
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    };
                    let wrapped =
                        wrap_untrusted_content(TrustSource::WebSearchResult, query, &body);
                    Ok(NativeToolCallResult {
                        result: ToolExecutionResult {
                            tool_call_id,
                            content: wrapped.wrapped_content,
                            is_error: false,
                        },
                        staged_edit: None,
                    })
                }
                "fetch_page" => {
                    let raw_url = arguments.get("url").and_then(Value::as_str).unwrap_or("");
                    let validated = match validate_web_url(raw_url, allow_private) {
                        Ok(url) => url,
                        Err(reason) => {
                            return Ok(NativeToolCallResult {
                                result: ToolExecutionResult {
                                    tool_call_id,
                                    content: format!("Blocked web__fetch_page: {reason}"),
                                    is_error: true,
                                },
                                staged_edit: None,
                            });
                        }
                    };
                    let fetched = provider.fetch_page(&validated, cancel).await?;
                    let header = match fetched.title.as_deref() {
                        Some(t) => format!("Title: {t}\nURL: {}\n\n", fetched.final_url),
                        None => format!("URL: {}\n\n", fetched.final_url),
                    };
                    let raw_body = format!("{header}{}", fetched.extracted_text);
                    let wrapped =
                        wrap_untrusted_content(TrustSource::WebPage, &fetched.final_url, &raw_body);
                    Ok(NativeToolCallResult {
                        result: ToolExecutionResult {
                            tool_call_id,
                            content: wrapped.wrapped_content,
                            is_error: false,
                        },
                        staged_edit: None,
                    })
                }
                other => Ok(NativeToolCallResult {
                    result: ToolExecutionResult {
                        tool_call_id,
                        content: format!("Unknown web tool '{other}'."),
                        is_error: true,
                    },
                    staged_edit: None,
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_extractor_strips_scripts_styles_and_comments() {
        let html = r#"<!doctype html>
        <html><head><title>Kestrel &amp; Docs</title>
        <style>body { color: red; }</style></head>
        <body><!-- hidden comment --><script>alert("xss")</script>
        <h1>Overview</h1><p>Fast native Rust &lt;client&gt;.</p>
        </body></html>"#;
        let (title, text, truncated) = extract_readable_text_from_html(html, 4096);
        assert_eq!(title.as_deref(), Some("Kestrel & Docs"));
        assert!(!truncated);
        assert!(text.contains("Overview"));
        assert!(text.contains("Fast native Rust <client>."));
        assert!(!text.contains("alert"));
        assert!(!text.contains("color: red"));
        assert!(!text.contains("hidden comment"));
    }

    #[test]
    fn web_url_validator_blocks_ssrf_schemes_and_credentials() {
        assert!(validate_web_url("https://example.com/docs", false).is_ok());
        assert!(validate_web_url("http://example.com/docs", false).is_err());
        assert!(validate_web_url("file:///etc/passwd", false).is_err());
        assert!(validate_web_url("https://user:pass@example.com/", false).is_err());
        assert!(validate_web_url("https://127.0.0.1:8080/admin", false).is_err());
        assert!(validate_web_url("https://169.254.169.254/latest/meta-data/", false).is_err());
        assert!(validate_web_url("https://192.168.1.10/status", false).is_err());
    }
}
