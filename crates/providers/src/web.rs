//! Provider-agnostic Native Web Search & Page Extraction adapter (`M10.6c`).
//!
//! Uses `reqwest` over `rustls` (no OpenSSL), enforces SSRF & redirect validation via
//! [`validate_web_url`], never leaks API keys in logs or debug output, and supports
//! SearXNG, Tavily, Exa, and compatible custom endpoints.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::provider::{WebSearchProvider, WebSearchProviderFactory};
use kestrel_core::web_tools::{
    MAX_WEB_FETCH_CHARS, WebFetchResult, WebSearchBackendKind, WebSearchConfig, WebSearchHit,
    extract_readable_text_from_html, validate_web_url,
};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue, USER_AGENT};
use reqwest::redirect::Policy as RedirectPolicy;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Maximum raw response bytes downloaded by `fetch_page` (512 KiB).
pub const MAX_WEB_FETCH_BYTES: usize = 512 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;

/// `rustls`-backed implementation of [`WebSearchProvider`] supporting SearXNG, Tavily, Exa,
/// and custom JSON search endpoints, plus SSRF-hardened HTML/text page fetching.
pub struct HttpWebSearchProvider {
    config: WebSearchConfig,
    api_key: Option<String>,
    client: reqwest::Client,
}

impl fmt::Debug for HttpWebSearchProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpWebSearchProvider")
            .field("backend", &self.config.backend)
            .field("endpoint_url", &self.config.endpoint_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("allow_insecure_http", &self.config.allow_insecure_http)
            .field("max_results", &self.config.max_results)
            .field("timeout_secs", &self.config.timeout_secs)
            .finish()
    }
}

impl HttpWebSearchProvider {
    /// Builds a new HTTP web search and page-fetch provider from `config` and an optional
    /// resolved API key (never stored on disk).
    pub fn new(config: WebSearchConfig, api_key: Option<String>) -> Result<Self, ProviderError> {
        let allow_private_and_http = config.allow_insecure_http;
        if let Err(reason) = validate_web_url(&config.endpoint_url, allow_private_and_http) {
            return Err(ProviderError::InvalidEndpoint {
                endpoint: config.endpoint_url,
                reason,
            });
        }

        let timeout = Duration::from_secs(config.timeout_secs.clamp(2, 120));
        let redirect_policy = RedirectPolicy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECT_HOPS {
                return attempt.error("too many HTTP redirects");
            }
            let target = attempt.url().as_str();
            if let Err(reason) = validate_web_url(target, allow_private_and_http) {
                return attempt.error(format!("redirect target blocked: {reason}"));
            }
            attempt.follow()
        });

        let is_loopback_endpoint = Url::parse(&config.endpoint_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "[::1]");

        let mut client_builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5).min(timeout))
            .timeout(timeout)
            .redirect(redirect_policy)
            .user_agent("Kestrel/0.1 (+https://github.com/kestrel-ai)");
        if is_loopback_endpoint {
            // Never route loopback search backends (e.g., local SearXNG or tests) through HTTP_PROXY.
            client_builder = client_builder.no_proxy();
        }
        let client = client_builder
            .build()
            .map_err(|err| ProviderError::ProtocolError {
                status: None,
                message: format!("failed to build web HTTP client: {err}"),
            })?;

        Ok(Self {
            config,
            api_key,
            client,
        })
    }

    async fn send_cancellable(
        &self,
        request: reqwest::RequestBuilder,
        endpoint_label: &str,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let started = Instant::now();
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = request.send() => res,
        };
        let response = response.map_err(|err| {
            if err.is_timeout() {
                ProviderError::Timeout {
                    elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                }
            } else {
                ProviderError::Unreachable {
                    endpoint: endpoint_label.to_owned(),
                    message: err.to_string(),
                }
            }
        })?;

        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(ProviderError::Unauthorized {
                status: status.as_u16(),
            });
        }
        if status.as_u16() == 429 {
            return Err(ProviderError::RateLimited {
                retry_after_secs: None,
            });
        }
        if !status.is_success() {
            return Err(ProviderError::ProtocolError {
                status: Some(status.as_u16()),
                message: format!("web endpoint returned HTTP {}", status.as_u16()),
            });
        }
        Ok(response)
    }
}

impl WebSearchProvider for HttpWebSearchProvider {
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<WebSearchHit>, ProviderError>> {
        Box::pin(async move {
            let trimmed = query.trim();
            if trimmed.is_empty() {
                return Ok(Vec::new());
            }
            let limit = max_results.min(self.config.max_results.max(1)).clamp(1, 20);

            let response = match &self.config.backend {
                WebSearchBackendKind::DuckDuckGo => {
                    let mut parsed = Url::parse(&self.config.endpoint_url).map_err(|err| {
                        ProviderError::InvalidEndpoint {
                            endpoint: self.config.endpoint_url.clone(),
                            reason: err.to_string(),
                        }
                    })?;
                    parsed.query_pairs_mut().append_pair("q", trimmed);
                    let url = parsed.to_string();
                    let req = self
                        .client
                        .get(&url)
                        .header(ACCEPT, HeaderValue::from_static("text/html"));
                    self.send_cancellable(req, &self.config.endpoint_url, &cancel)
                        .await?
                }
                WebSearchBackendKind::Searxng => {
                    let base = self.config.endpoint_url.trim_end_matches('/');
                    let base_url = if base.ends_with("/search") {
                        base.to_owned()
                    } else {
                        format!("{base}/search")
                    };
                    let mut parsed =
                        Url::parse(&base_url).map_err(|err| ProviderError::InvalidEndpoint {
                            endpoint: base_url.clone(),
                            reason: err.to_string(),
                        })?;
                    parsed
                        .query_pairs_mut()
                        .append_pair("format", "json")
                        .append_pair("q", trimmed);
                    let url = parsed.to_string();
                    let req = self
                        .client
                        .get(&url)
                        .header(ACCEPT, HeaderValue::from_static("application/json"));
                    self.send_cancellable(req, &base_url, &cancel).await?
                }
                WebSearchBackendKind::Tavily => {
                    let url = self.config.endpoint_url.trim_end_matches('/').to_owned();
                    let mut body = json!({
                        "query": trimmed,
                        "max_results": limit,
                        "include_answer": false,
                    });
                    if let Some(key) = self.api_key.as_deref()
                        && let Some(obj) = body.as_object_mut()
                    {
                        obj.insert("api_key".to_owned(), Value::String(key.to_owned()));
                    }
                    let req = self
                        .client
                        .post(&url)
                        .header(ACCEPT, HeaderValue::from_static("application/json"))
                        .json(&body);
                    self.send_cancellable(req, &url, &cancel).await?
                }
                WebSearchBackendKind::Exa => {
                    let url = self.config.endpoint_url.trim_end_matches('/').to_owned();
                    let is_mcp = self.api_key.is_none() || url.ends_with("/mcp");
                    if is_mcp {
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/call",
                            "params": {
                                "name": "web_search_exa",
                                "arguments": {
                                    "query": trimmed,
                                    "numResults": limit
                                }
                            }
                        });
                        let mut req = self
                            .client
                            .post(&url)
                            .header(
                                ACCEPT,
                                HeaderValue::from_static("application/json, text/event-stream"),
                            )
                            .json(&body);
                        if let Some(key) = self.api_key.as_deref() {
                            req = req.header("x-api-key", key);
                        }
                        self.send_cancellable(req, &url, &cancel).await?
                    } else {
                        let body = json!({
                            "query": trimmed,
                            "numResults": limit,
                            "contents": {
                                "text": true
                            }
                        });
                        let mut req = self
                            .client
                            .post(&url)
                            .header(ACCEPT, HeaderValue::from_static("application/json"))
                            .json(&body);
                        if let Some(key) = self.api_key.as_deref() {
                            req = req.header("x-api-key", key);
                        }
                        self.send_cancellable(req, &url, &cancel).await?
                    }
                }
                WebSearchBackendKind::Custom(_) => {
                    let mut parsed = Url::parse(&self.config.endpoint_url).map_err(|err| {
                        ProviderError::InvalidEndpoint {
                            endpoint: self.config.endpoint_url.clone(),
                            reason: err.to_string(),
                        }
                    })?;
                    parsed
                        .query_pairs_mut()
                        .append_pair("format", "json")
                        .append_pair("q", trimmed);
                    let url = parsed.to_string();
                    let mut req = self
                        .client
                        .get(&url)
                        .header(ACCEPT, HeaderValue::from_static("application/json"));
                    if let Some(key) = self.api_key.as_deref() {
                        req = req.bearer_auth(key);
                    }
                    self.send_cancellable(req, &self.config.endpoint_url, &cancel)
                        .await?
                }
            };

            let body_bytes = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ProviderError::Cancelled),
                bytes = response.bytes() => bytes.map_err(|err| ProviderError::ProtocolError {
                    status: None,
                    message: format!("failed to read web search response body: {err}"),
                })?,
            };
            if matches!(self.config.backend, WebSearchBackendKind::DuckDuckGo) {
                let html = String::from_utf8_lossy(&body_bytes);
                return Ok(parse_duckduckgo_html_hits(&html, limit));
            }
            if matches!(self.config.backend, WebSearchBackendKind::Exa)
                && (self.api_key.is_none()
                    || self
                        .config
                        .endpoint_url
                        .trim_end_matches('/')
                        .ends_with("/mcp"))
            {
                return parse_exa_mcp_search_hits(&body_bytes, limit);
            }
            let parsed: Value = serde_json::from_slice(&body_bytes).map_err(|err| {
                ProviderError::ProtocolError {
                    status: None,
                    message: format!("invalid JSON from web search backend: {err}"),
                }
            })?;

            Ok(parse_search_hits(&parsed, limit))
        })
    }

    fn fetch_page<'a>(
        &'a self,
        url: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<WebFetchResult, ProviderError>> {
        Box::pin(async move {
            let validated_url =
                validate_web_url(url, self.config.allow_insecure_http).map_err(|reason| {
                    ProviderError::InvalidEndpoint {
                        endpoint: url.to_owned(),
                        reason,
                    }
                })?;

            let req = self
                .client
                .get(&validated_url)
                .header(
                    ACCEPT,
                    HeaderValue::from_static(
                        "text/html,text/plain,application/json;q=0.9,*/*;q=0.1",
                    ),
                )
                .header(USER_AGENT, HeaderValue::from_static("Kestrel/0.1"));

            let response = self.send_cancellable(req, &validated_url, &cancel).await?;
            let final_url = response.url().as_str().to_owned();
            validate_web_url(&final_url, self.config.allow_insecure_http).map_err(|reason| {
                ProviderError::InvalidEndpoint {
                    endpoint: final_url.clone(),
                    reason,
                }
            })?;

            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("text/plain")
                .to_owned();

            if !is_text_like_content_type(&content_type) {
                return Err(ProviderError::ProtocolError {
                    status: Some(response.status().as_u16()),
                    message: format!("unsupported non-text content-type: {content_type}"),
                });
            }

            let mut stream = response.bytes_stream();
            let mut raw = Vec::new();
            let mut byte_truncated = false;
            while let Some(next_chunk) = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ProviderError::Cancelled),
                chunk = stream.next() => chunk,
            } {
                let chunk = next_chunk.map_err(|err| ProviderError::ProtocolError {
                    status: None,
                    message: format!("failed reading page stream: {err}"),
                })?;
                if raw.len().saturating_add(chunk.len()) > MAX_WEB_FETCH_BYTES {
                    let remaining = MAX_WEB_FETCH_BYTES.saturating_sub(raw.len());
                    raw.extend_from_slice(&chunk[..remaining]);
                    byte_truncated = true;
                    break;
                }
                raw.extend_from_slice(&chunk);
            }

            let body_text = String::from_utf8_lossy(&raw);
            let is_html = content_type.to_ascii_lowercase().contains("html");
            let (title, extracted_text, text_truncated) = if is_html {
                extract_readable_text_from_html(&body_text, MAX_WEB_FETCH_CHARS)
            } else {
                let count = body_text.chars().count();
                if count > MAX_WEB_FETCH_CHARS {
                    let prefix: String = body_text.chars().take(MAX_WEB_FETCH_CHARS).collect();
                    (None, format!("{prefix}…"), true)
                } else {
                    (None, body_text.into_owned(), false)
                }
            };

            Ok(WebFetchResult {
                url: validated_url,
                final_url,
                content_type,
                title,
                extracted_text,
                truncated: byte_truncated || text_truncated,
            })
        })
    }
}

fn parse_search_hits(payload: &Value, limit: usize) -> Vec<WebSearchHit> {
    let Some(items) = payload.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in items.iter().take(limit) {
        let Some(url) = item.get("url").and_then(Value::as_str) else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(url)
            .trim()
            .to_owned();
        let snippet = item
            .get("content")
            .or_else(|| item.get("snippet"))
            .or_else(|| item.get("text"))
            .or_else(|| item.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(1_200)
            .collect::<String>();
        let published_at = item
            .get("publishedDate")
            .or_else(|| item.get("published_date"))
            .or_else(|| item.get("published_at"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        hits.push(WebSearchHit {
            title,
            url: url.trim().to_owned(),
            snippet,
            published_at,
        });
    }
    hits
}

fn is_text_like_content_type(content_type: &str) -> bool {
    let lower = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    lower.is_empty()
        || lower.starts_with("text/")
        || lower == "application/xhtml+xml"
        || lower == "application/json"
        || lower == "application/xml"
        || lower.ends_with("+json")
        || lower.ends_with("+xml")
}

/// Builds a default [`HttpWebSearchProvider`] using **Exa** by default (`EXA_API_KEY` REST API
/// when set, or Exa's keyless hosted MCP endpoint `https://mcp.exa.ai/mcp`), while honoring
/// explicit `KESTREL_SEARXNG_URL` or `TAVILY_API_KEY` environment overrides.
pub fn default_web_search_provider() -> Result<HttpWebSearchProvider, ProviderError> {
    if let Ok(url) = std::env::var("KESTREL_SEARXNG_URL")
        && !url.trim().is_empty()
    {
        let trimmed = url.trim().to_owned();
        let is_local = Url::parse(&trimmed)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "[::1]");
        return HttpWebSearchProvider::new(
            WebSearchConfig {
                backend: WebSearchBackendKind::Searxng,
                endpoint_url: trimmed,
                api_key_ref: None,
                allow_insecure_http: is_local,
                max_results: 6,
                timeout_secs: 15,
            },
            None,
        );
    }
    if let Ok(key) = std::env::var("TAVILY_API_KEY")
        && !key.trim().is_empty()
    {
        return HttpWebSearchProvider::new(
            WebSearchConfig {
                backend: WebSearchBackendKind::Tavily,
                endpoint_url: "https://api.tavily.com/search".to_owned(),
                api_key_ref: None,
                allow_insecure_http: false,
                max_results: 6,
                timeout_secs: 15,
            },
            Some(key.trim().to_owned()),
        );
    }
    if let Ok(key) = std::env::var("EXA_API_KEY")
        && !key.trim().is_empty()
    {
        return HttpWebSearchProvider::new(
            WebSearchConfig {
                backend: WebSearchBackendKind::Exa,
                endpoint_url: "https://api.exa.ai/search".to_owned(),
                api_key_ref: None,
                allow_insecure_http: false,
                max_results: 6,
                timeout_secs: 15,
            },
            Some(key.trim().to_owned()),
        );
    }
    HttpWebSearchProvider::new(
        WebSearchConfig {
            backend: WebSearchBackendKind::Exa,
            endpoint_url: "https://mcp.exa.ai/mcp".to_owned(),
            api_key_ref: None,
            allow_insecure_http: false,
            max_results: 6,
            timeout_secs: 15,
        },
        None,
    )
}

/// Concrete [`WebSearchProviderFactory`] constructing `rustls`-backed [`HttpWebSearchProvider`]s.
#[derive(Debug, Default, Clone, Copy)]
pub struct HttpWebSearchProviderFactory;

impl WebSearchProviderFactory for HttpWebSearchProviderFactory {
    fn build(
        &self,
        config: &WebSearchConfig,
        api_key: Option<String>,
    ) -> Result<Arc<dyn WebSearchProvider>, ProviderError> {
        let provider = HttpWebSearchProvider::new(config.clone(), api_key)?;
        Ok(Arc::new(provider))
    }

    fn build_default(&self) -> Result<Arc<dyn WebSearchProvider>, ProviderError> {
        let provider = default_web_search_provider()?;
        Ok(Arc::new(provider))
    }
}

fn parse_exa_mcp_search_hits(
    body_bytes: &[u8],
    limit: usize,
) -> Result<Vec<WebSearchHit>, ProviderError> {
    let raw = String::from_utf8_lossy(body_bytes);
    // Streamable HTTP MCP returns either raw JSON-RPC or SSE (`event: message\ndata: {...}`).
    let json_payload: Value = if let Ok(v) = serde_json::from_str::<Value>(raw.trim()) {
        v
    } else {
        let mut parsed_frame = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(data) = trimmed.strip_prefix("data:")
                && let Ok(v) = serde_json::from_str::<Value>(data.trim())
            {
                parsed_frame = Some(v);
            }
        }
        parsed_frame.ok_or_else(|| ProviderError::ProtocolError {
            status: None,
            message: "invalid SSE/JSON-RPC response from Exa MCP endpoint".to_owned(),
        })?
    };

    if let Some(err) = json_payload.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Exa MCP tool error");
        return Err(ProviderError::ProtocolError {
            status: None,
            message: msg.to_owned(),
        });
    }

    let result_obj = json_payload.get("result");
    let is_error = result_obj
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_rate_limited = result_obj
        .and_then(|r| r.get("_meta"))
        .and_then(|m| m.get("ai.exa/rateLimited"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let Some(content_arr) = result_obj
        .and_then(|r| r.get("content"))
        .and_then(Value::as_array)
    else {
        if is_error {
            return Err(ProviderError::ProtocolError {
                status: is_rate_limited.then_some(429),
                message: "Exa MCP search returned an error".to_owned(),
            });
        }
        return Ok(Vec::new());
    };

    let mut combined_text = String::new();
    for item in content_arr {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            if !combined_text.is_empty() {
                combined_text.push_str("\n\n---\n\n");
            }
            combined_text.push_str(text);
        }
    }
    if is_error {
        let detail = combined_text
            .lines()
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Exa MCP search returned an error");
        let message = if is_rate_limited {
            format!(
                "Web search rate-limited by Exa free tier ({detail}). Set EXA_API_KEY, TAVILY_API_KEY, or KESTREL_SEARXNG_URL."
            )
        } else {
            detail.to_owned()
        };
        return Err(ProviderError::ProtocolError {
            status: is_rate_limited.then_some(429),
            message,
        });
    }
    if combined_text.trim().is_empty() {
        return Ok(Vec::new());
    }

    // If Exa returned structured JSON inside the text content, parse `results` directly.
    if let Ok(inner_json) = serde_json::from_str::<Value>(combined_text.trim()) {
        let direct = parse_search_hits(&inner_json, limit);
        if !direct.is_empty() {
            return Ok(direct);
        }
    }

    let mut hits = Vec::new();
    for block in combined_text.split("\n\n---\n\n") {
        if hits.len() >= limit {
            break;
        }
        let mut title = String::new();
        let mut url = String::new();
        let mut published_at = None;
        let mut snippet_lines = Vec::new();
        let mut in_body = false;

        for line in block.lines() {
            let trimmed = line.trim();
            if !in_body {
                if let Some(rest) = trimmed.strip_prefix("Title:") {
                    title = rest.trim().to_owned();
                    continue;
                }
                if let Some(rest) = trimmed.strip_prefix("URL:") {
                    url = rest.trim().to_owned();
                    continue;
                }
                if let Some(rest) = trimmed.strip_prefix("Published:") {
                    let val = rest.trim();
                    if !val.is_empty() && !val.eq_ignore_ascii_case("n/a") {
                        published_at = Some(val.to_owned());
                    }
                    continue;
                }
                if trimmed.starts_with("Author:") {
                    continue;
                }
                if let Some(rest) = trimmed
                    .strip_prefix("Highlights:")
                    .or_else(|| trimmed.strip_prefix("Text:"))
                {
                    in_body = true;
                    if !rest.trim().is_empty() {
                        snippet_lines.push(rest.trim().to_owned());
                    }
                    continue;
                }
            }
            if in_body && !trimmed.is_empty() {
                snippet_lines.push(trimmed.to_owned());
            }
        }

        if url.is_empty() {
            continue;
        }
        let snippet: String = snippet_lines.join("\n").chars().take(900).collect();
        hits.push(WebSearchHit {
            title: if title.is_empty() { url.clone() } else { title },
            url,
            snippet,
            published_at,
        });
    }

    Ok(hits)
}

fn parse_duckduckgo_html_hits(html: &str, limit: usize) -> Vec<WebSearchHit> {
    let mut hits = Vec::new();
    let mut cursor = 0usize;
    let marker = "class=\"result__a\"";
    while hits.len() < limit {
        let Some(pos) = html[cursor..].find(marker) else {
            break;
        };
        let marker_abs = cursor + pos;
        let tag_start = html[..marker_abs].rfind('<').unwrap_or(marker_abs);
        let Some(tag_end_rel) = html[marker_abs..].find('>') else {
            break;
        };
        let open_tag = &html[tag_start..marker_abs + tag_end_rel + 1];
        let content_start = marker_abs + tag_end_rel + 1;
        let Some(close_rel) = html[content_start..].find("</a>") else {
            break;
        };
        let raw_title = &html[content_start..content_start + close_rel];
        cursor = content_start + close_rel + 4;

        let Some(raw_href) = extract_html_attr(open_tag, "href") else {
            continue;
        };
        let resolved_url = resolve_duckduckgo_href(&raw_href);
        if resolved_url.is_empty() {
            continue;
        }
        let (_, title, _) = extract_readable_text_from_html(raw_title, 200);

        // Look ahead within the next 1200 bytes (aligned to a UTF-8 boundary) for `result__snippet`.
        let lookahead_end = html.floor_char_boundary(cursor.saturating_add(1200).min(html.len()));
        let window = &html[cursor..lookahead_end];
        let snippet = if let Some(snip_idx) = window.find("result__snippet") {
            if let Some(gt) = window[snip_idx..].find('>') {
                let s_start = snip_idx + gt + 1;
                let s_end = window[s_start..]
                    .find("</a>")
                    .or_else(|| window[s_start..].find("</div>"))
                    .unwrap_or(window.len() - s_start);
                let (_, clean_snip, _) =
                    extract_readable_text_from_html(&window[s_start..s_start + s_end], 600);
                clean_snip
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        hits.push(WebSearchHit {
            title: if title.is_empty() {
                resolved_url.clone()
            } else {
                title
            },
            url: resolved_url,
            snippet,
            published_at: None,
        });
    }
    hits
}

fn extract_html_attr(tag: &str, attr_name: &str) -> Option<String> {
    let pat = format!("{attr_name}=\"");
    let start = tag.find(&pat)? + pat.len();
    let end = tag[start..].find('"')? + start;
    Some(tag[start..end].replace("&amp;", "&"))
}

fn resolve_duckduckgo_href(href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_owned();
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        return String::new();
    };
    if let Ok(parsed) = Url::parse(&normalized) {
        for (k, v) in parsed.query_pairs() {
            if k == "uddg" && (v.starts_with("https://") || v.starts_with("http://")) {
                return v.into_owned();
            }
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::parse_exa_mcp_search_hits;
    use kestrel_core::error::ProviderError;

    #[test]
    fn exa_mcp_rate_limit_is_error_surfaces_429_instead_of_empty_hits() {
        let sse = b"event: message\ndata: {\"result\":{\"_meta\":{\"ai.exa/rateLimited\":true},\"content\":[{\"type\":\"text\",\"text\":\"You've hit Exa's free MCP rate limit.\"}],\"isError\":true},\"jsonrpc\":\"2.0\",\"id\":1}\n\n";
        let err = parse_exa_mcp_search_hits(sse, 5).expect_err("must surface rate limit error");
        assert!(matches!(
            err,
            ProviderError::ProtocolError { status: Some(429), ref message }
                if message.contains("rate-limited") && message.contains("EXA_API_KEY")
        ));
    }
}
