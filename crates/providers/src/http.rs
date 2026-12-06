//! Shared `rustls`-backed HTTP transport, timeout/cancellation control, and error classification.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use kestrel_core::error::ProviderError;
use kestrel_core::ports::BoxStream;
use kestrel_core::ports::provider::ChatEventStream;
use reqwest::Method;
use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::security::{ValidatedEndpoint, ensure_credential_transport_safe};
use crate::sse::parse_openai_sse_stream;

const MAX_ERROR_BODY_CHARS: usize = 512;

/// Raw SSE `(event_name, data)` frame stream yielded by [`ProviderHttpClient::post_raw_sse_stream`].
pub type RawSseStream = BoxStream<'static, Result<(Option<String>, String), ProviderError>>;

/// Percent-encodes a single URL path segment per RFC 3986 unreserved characters.
#[must_use]
pub(crate) fn percent_encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Operation timeouts applied to provider HTTP requests and SSE streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// TCP/TLS connect timeout.
    pub connect: Duration,
    /// Total timeout for non-streaming JSON requests.
    pub request: Duration,
    /// Per-frame idle timeout for SSE streams.
    pub stream_idle: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            request: Duration::from_secs(30),
            stream_idle: Duration::from_secs(120),
        }
    }
}

/// Shared HTTP client enforcing endpoint security, safe auth handling, and typed errors.
pub struct ProviderHttpClient {
    client: reqwest::Client,
    endpoint: ValidatedEndpoint,
    api_key: Option<String>,
    allow_insecure_http: bool,
    custom_headers: HeaderMap,
    custom_header_names: Vec<String>,
    has_sensitive_custom_header: bool,
    connect_timeout: Duration,
}

impl fmt::Debug for ProviderHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderHttpClient")
            .field("endpoint", &self.endpoint)
            .field("has_api_key", &self.api_key.is_some())
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("custom_header_names", &self.custom_header_names)
            .field("connect_timeout", &self.connect_timeout)
            .finish()
    }
}

impl ProviderHttpClient {
    /// Constructs a new `rustls` HTTP client for a validated endpoint.
    ///
    /// Rejects transmitting credentials over plain HTTP to non-loopback hosts unless
    /// `allow_insecure_http` is explicitly `true`.
    pub fn new(
        endpoint: ValidatedEndpoint,
        api_key: Option<String>,
        allow_insecure_http: bool,
        custom_headers: BTreeMap<String, String>,
        connect_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::new_with_credential_hint(
            endpoint,
            api_key,
            false,
            allow_insecure_http,
            custom_headers,
            connect_timeout,
        )
    }

    /// Constructs a new `rustls` HTTP client, additionally enforcing credential transport safety
    /// whenever `has_configured_credentials` is `true` (e.g. `api_key_ref.is_some()`, even if
    /// an environment variable or keyring secret is not currently resolved).
    pub fn new_with_credential_hint(
        endpoint: ValidatedEndpoint,
        api_key: Option<String>,
        has_configured_credentials: bool,
        allow_insecure_http: bool,
        custom_headers: BTreeMap<String, String>,
        connect_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let api_key = api_key.filter(|key| !key.trim().is_empty());
        let has_sensitive_custom_header =
            custom_headers.keys().any(|name| is_sensitive_header(name));
        let has_credentials =
            api_key.is_some() || has_configured_credentials || has_sensitive_custom_header;

        ensure_credential_transport_safe(&endpoint, has_credentials, allow_insecure_http)?;

        let mut header_map = HeaderMap::new();
        let mut header_names = Vec::with_capacity(custom_headers.len());
        for (name, value) in custom_headers {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                ProviderError::ProtocolError {
                    status: None,
                    message: format!("invalid custom header name '{name}': {err}"),
                }
            })?;
            let header_value =
                HeaderValue::from_str(&value).map_err(|err| ProviderError::ProtocolError {
                    status: None,
                    message: format!("invalid value for custom header '{name}': {err}"),
                })?;
            header_names.push(name);
            header_map.insert(header_name, header_value);
        }

        let mut client_builder = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("kestrel/", env!("CARGO_PKG_VERSION")));
        if endpoint.is_loopback {
            // Never route loopback providers (e.g., local Lemonade) through HTTP_PROXY.
            client_builder = client_builder.no_proxy();
        }
        let client = client_builder
            .build()
            .map_err(|err| ProviderError::ProtocolError {
                status: None,
                message: format!("failed to construct HTTP client: {err}"),
            })?;

        Ok(Self {
            client,
            endpoint,
            api_key,
            allow_insecure_http,
            custom_headers: header_map,
            custom_header_names: header_names,
            has_sensitive_custom_header,
            connect_timeout,
        })
    }

    /// Returns the normalized endpoint metadata bound to this client.
    #[must_use]
    pub fn endpoint(&self) -> &ValidatedEndpoint {
        &self.endpoint
    }

    /// Joins `relative_path` onto `base_url` and `api_prefix` cleanly.
    #[must_use]
    pub fn build_url(&self, relative_path: &str) -> Url {
        let mut url = self.endpoint.base_url.clone();
        let base_path = self.endpoint.base_url.path().trim_end_matches('/');
        let prefix = self.endpoint.api_prefix.as_str();
        let rel = relative_path.trim_start_matches('/');

        let full_path = if rel.is_empty() {
            if base_path.is_empty() && prefix.is_empty() {
                "/".to_owned()
            } else {
                format!("{base_path}{prefix}")
            }
        } else {
            format!("{base_path}{prefix}/{rel}")
        };

        url.set_path(&full_path);
        url.set_query(None);
        url.set_fragment(None);
        url
    }

    /// Joins `relative_path` onto `base_url` and `api_prefix` and appends query parameters
    /// without percent-encoding `?`.
    #[must_use]
    pub fn build_url_with_query(&self, relative_path: &str, query: &[(&str, &str)]) -> Url {
        let mut url = self.build_url(relative_path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        url
    }

    /// Executes an HTTP `GET` request and deserializes the JSON response body.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        url: Url,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<T, ProviderError> {
        let builder = self.prepare_request(Method::GET, &url)?;
        let started = Instant::now();
        let response = self
            .send_checked(builder, started, timeout, &cancel)
            .await?;
        self.read_json_body(response, started, timeout, &cancel)
            .await
    }

    /// Executes an HTTP `POST` request with a JSON body and deserializes the JSON response.
    pub async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        url: Url,
        body: &B,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<T, ProviderError> {
        let builder = self.prepare_request(Method::POST, &url)?.json(body);
        let started = Instant::now();
        let response = self
            .send_checked(builder, started, timeout, &cancel)
            .await?;
        self.read_json_body(response, started, timeout, &cancel)
            .await
    }

    /// Executes an HTTP `POST` request expecting an OpenAI-compatible `text/event-stream`.
    pub async fn post_sse_stream<B: Serialize + ?Sized>(
        &self,
        url: Url,
        body: &B,
        idle_timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<ChatEventStream, ProviderError> {
        let builder = self
            .prepare_request(Method::POST, &url)?
            .header(ACCEPT, "text/event-stream")
            .json(body);
        let started = Instant::now();
        let response = self
            .send_checked(builder, started, idle_timeout, &cancel)
            .await?;
        Ok(parse_openai_sse_stream(response, idle_timeout, cancel))
    }

    /// Executes an HTTP `POST` request and yields raw named `(event_name, data)` SSE frames.
    pub async fn post_raw_sse_stream<B: Serialize + ?Sized>(
        &self,
        url: Url,
        body: &B,
        idle_timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<RawSseStream, ProviderError> {
        let builder = self
            .prepare_request(Method::POST, &url)?
            .header(ACCEPT, "text/event-stream")
            .json(body);
        let started = Instant::now();
        let response = self
            .send_checked(builder, started, idle_timeout, &cancel)
            .await?;
        let endpoint = redact_url_origin(&url);
        let events = response.bytes_stream().eventsource();
        let stream = futures_util::stream::unfold(
            (events, cancel, idle_timeout, endpoint, false),
            |(mut events, cancel, idle_timeout, endpoint, terminated)| async move {
                if terminated {
                    return None;
                }
                let next_item = tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        return Some((Err(ProviderError::Cancelled), (events, cancel, idle_timeout, endpoint, true)));
                    }
                    timed = tokio::time::timeout(idle_timeout, events.next()) => timed,
                };
                match next_item {
                    Err(_) => Some((
                        Err(ProviderError::Timeout {
                            elapsed_ms: duration_to_ms(idle_timeout),
                        }),
                        (events, cancel, idle_timeout, endpoint, true),
                    )),
                    Ok(None) => None,
                    Ok(Some(Ok(ev))) => {
                        let name =
                            (!ev.event.is_empty() && ev.event != "message").then_some(ev.event);
                        Some((
                            Ok((name, ev.data)),
                            (events, cancel, idle_timeout, endpoint, false),
                        ))
                    }
                    Ok(Some(Err(EventStreamError::Utf8(err)))) => Some((
                        Err(ProviderError::ProtocolError {
                            status: None,
                            message: format!("invalid UTF-8 in SSE stream: {err}"),
                        }),
                        (events, cancel, idle_timeout, endpoint, true),
                    )),
                    Ok(Some(Err(EventStreamError::Parser(err)))) => Some((
                        Err(ProviderError::ProtocolError {
                            status: None,
                            message: format!("SSE parser error: {err}"),
                        }),
                        (events, cancel, idle_timeout, endpoint, true),
                    )),
                    Ok(Some(Err(EventStreamError::Transport(err)))) => {
                        let mapped = if cancel.is_cancelled() {
                            ProviderError::Cancelled
                        } else {
                            map_transport_error(&endpoint, err, idle_timeout)
                        };
                        Some((Err(mapped), (events, cancel, idle_timeout, endpoint, true)))
                    }
                }
            },
        );
        Ok(Box::pin(stream))
    }

    fn prepare_request(
        &self,
        method: Method,
        url: &Url,
    ) -> Result<reqwest::RequestBuilder, ProviderError> {
        self.ensure_request_url_safe(url)?;

        let mut builder = self.client.request(method, url.clone());
        if !self.custom_headers.is_empty() {
            builder = builder.headers(self.custom_headers.clone());
        }
        if let Some(api_key) = &self.api_key {
            builder = builder.bearer_auth(api_key);
        }
        Ok(builder)
    }

    fn ensure_request_url_safe(&self, url: &Url) -> Result<(), ProviderError> {
        let has_credentials = self.api_key.is_some() || self.has_sensitive_custom_header;
        if !has_credentials
            || url.scheme() == "https"
            || is_url_loopback(url)
            || self.allow_insecure_http
        {
            return Ok(());
        }

        Err(ProviderError::InsecureEndpointBlocked {
            endpoint: redact_url_origin(url),
        })
    }

    async fn send_checked(
        &self,
        builder: reqwest::RequestBuilder,
        started: Instant,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = tokio::time::timeout(timeout, builder.send()) => match res {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) => {
                    return Err(map_transport_error(
                        self.endpoint.base_url.as_str(),
                        err,
                        started.elapsed(),
                    ));
                }
                Err(_) => {
                    return Err(ProviderError::Timeout {
                        elapsed_ms: duration_to_ms(started.elapsed()),
                    });
                }
            }
        };

        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }

        let retry_after = parse_retry_after(response.headers());
        if matches!(status.as_u16(), 401 | 403) {
            return Err(ProviderError::Unauthorized {
                status: status.as_u16(),
            });
        }
        if status.as_u16() == 429 {
            return Err(ProviderError::RateLimited {
                retry_after_secs: retry_after,
            });
        }

        let remaining = timeout.saturating_sub(started.elapsed());
        let body_text = self
            .read_error_body(response, started, remaining, cancel)
            .await?;
        Err(classify_http_error(status, retry_after, &body_text))
    }

    async fn read_error_body(
        &self,
        response: reqwest::Response,
        started: Instant,
        remaining: Duration,
        cancel: &CancellationToken,
    ) -> Result<String, ProviderError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ProviderError::Cancelled),
            res = tokio::time::timeout(remaining, response.bytes()) => match res {
                Ok(Ok(bytes)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
                Ok(Err(err)) => Err(map_transport_error(
                    self.endpoint.base_url.as_str(),
                    err,
                    started.elapsed(),
                )),
                Err(_) => Err(ProviderError::Timeout {
                    elapsed_ms: duration_to_ms(started.elapsed()),
                }),
            }
        }
    }

    async fn read_json_body<T: DeserializeOwned>(
        &self,
        response: reqwest::Response,
        started: Instant,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<T, ProviderError> {
        let status = response.status().as_u16();
        let remaining = timeout.saturating_sub(started.elapsed());

        let bytes = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = tokio::time::timeout(remaining, response.bytes()) => match res {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(err)) => {
                    return Err(map_transport_error(
                        self.endpoint.base_url.as_str(),
                        err,
                        started.elapsed(),
                    ));
                }
                Err(_) => {
                    return Err(ProviderError::Timeout {
                        elapsed_ms: duration_to_ms(started.elapsed()),
                    });
                }
            }
        };

        serde_json::from_slice::<T>(&bytes).map_err(|err| ProviderError::ProtocolError {
            status: Some(status),
            message: format!("invalid JSON response: {err}"),
        })
    }
}

pub(crate) fn map_transport_error(
    endpoint: &str,
    err: reqwest::Error,
    elapsed: Duration,
) -> ProviderError {
    let is_timeout = err.is_timeout();
    let is_connect = err.is_connect();
    let is_request = err.is_request();
    let status = err.status().map(|code| code.as_u16());
    let sanitized = err.without_url().to_string();

    if is_timeout {
        return ProviderError::Timeout {
            elapsed_ms: duration_to_ms(elapsed),
        };
    }

    if is_connect || (status.is_none() && is_request) {
        return ProviderError::Unreachable {
            endpoint: endpoint.to_owned(),
            message: sanitized,
        };
    }

    ProviderError::ProtocolError {
        status,
        message: sanitized,
    }
}

pub(crate) fn classify_error_message(status: Option<u16>, raw_body: &str) -> ProviderError {
    let parsed = serde_json::from_str::<serde_json::Value>(raw_body).ok();
    let error_code = parsed
        .as_ref()
        .and_then(|val| {
            val.get("error")
                .and_then(|err| err.get("code"))
                .or_else(|| val.get("code"))
        })
        .and_then(|code| code.as_str())
        .map(str::to_ascii_lowercase);

    let extracted = parsed
        .as_ref()
        .and_then(extract_json_error_message)
        .unwrap_or_else(|| raw_body.trim().to_owned());
    let concise = truncate_chars(&extracted, MAX_ERROR_BODY_CHARS);
    let lower = concise.to_ascii_lowercase();
    let raw_lower = raw_body.to_ascii_lowercase();

    if error_code.as_deref() == Some("context_length_exceeded")
        || matches_context_limit(&lower)
        || matches_context_limit(&raw_lower)
    {
        return ProviderError::ContextLimitExceeded {
            details: fallback_detail(concise, "context length exceeded"),
        };
    }

    if matches_oom(&lower) || matches_oom(&raw_lower) {
        return ProviderError::OutOfMemory {
            details: fallback_detail(concise, "out of memory"),
        };
    }

    if status == Some(404)
        || error_code.as_deref() == Some("model_not_found")
        || error_code.as_deref() == Some("unknown_model")
        || lower.contains("model not found")
    {
        return ProviderError::ModelNotFound {
            model: extract_model_name(&concise),
        };
    }

    ProviderError::ProtocolError {
        status,
        message: fallback_detail(concise, "provider returned an error response"),
    }
}

pub(crate) fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn classify_http_error(
    status: reqwest::StatusCode,
    retry_after_secs: Option<u64>,
    raw_body: &str,
) -> ProviderError {
    match status.as_u16() {
        401 | 403 => ProviderError::Unauthorized {
            status: status.as_u16(),
        },
        429 => ProviderError::RateLimited { retry_after_secs },
        code => classify_error_message(Some(code), raw_body),
    }
}

fn extract_json_error_message(value: &serde_json::Value) -> Option<String> {
    if let Some(err) = value.get("error") {
        if let Some(msg) = err.get("message").and_then(|m| m.as_str()) {
            return Some(msg.trim().to_owned());
        }
        if let Some(msg) = err.as_str() {
            return Some(msg.trim().to_owned());
        }
    }
    if let Some(detail) = value.get("detail").and_then(|d| d.as_str()) {
        return Some(detail.trim().to_owned());
    }
    if let Some(message) = value.get("message").and_then(|m| m.as_str()) {
        return Some(message.trim().to_owned());
    }
    None
}

fn matches_context_limit(text_lower: &str) -> bool {
    const CONTEXT_PHRASES: &[&str] = &[
        "context length",
        "context_length_exceeded",
        "context window",
        "context size",
        "max_context",
        "maximum context",
        "exceeds context",
        "exceeds the available context",
        "n_ctx",
        "too many tokens",
        "prompt is too long",
    ];
    CONTEXT_PHRASES
        .iter()
        .any(|phrase| text_lower.contains(phrase))
}

fn matches_oom(text_lower: &str) -> bool {
    const OOM_PHRASES: &[&str] = &[
        "out of memory",
        "out-of-memory",
        "insufficient memory",
        "not enough memory",
        "insufficient vram",
        "not enough vram",
        "out of vram",
        "failed to allocate",
        "cannot allocate memory",
        "memory allocation",
        "std::bad_alloc",
        "bad_alloc",
        "outofdevicememory",
    ];
    OOM_PHRASES.iter().any(|phrase| text_lower.contains(phrase))
        || text_lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "oom")
}

fn extract_model_name(concise: &str) -> String {
    if let Some(quoted) = extract_delimited(concise, '\'') {
        return quoted.to_owned();
    }
    if let Some(quoted) = extract_delimited(concise, '`') {
        return quoted.to_owned();
    }
    if !concise.is_empty() {
        return concise.to_owned();
    }
    "unknown".to_owned()
}

fn extract_delimited(input: &str, delim: char) -> Option<&str> {
    let start = input.find(delim)? + delim.len_utf8();
    let rest = input.get(start..)?;
    let end = rest.find(delim)?;
    let inner = rest[..end].trim();
    if inner.is_empty() { None } else { Some(inner) }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
}

fn is_sensitive_header(name: &str) -> bool {
    kestrel_core::domain::is_sensitive_custom_header(name)
}

fn is_url_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => {
            domain.eq_ignore_ascii_case("localhost") || domain.eq_ignore_ascii_case("localhost.")
        }
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

fn redact_url_origin(url: &Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        (Some(host), None) => format!("{}://{host}", url.scheme()),
        (None, _) => format!("{}://<unknown>", url.scheme()),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn fallback_detail(concise: String, default_msg: &str) -> String {
    if concise.is_empty() {
        default_msg.to_owned()
    } else {
        concise
    }
}
