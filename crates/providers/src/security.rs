//! Endpoint URL normalization and credential transport security guards.

use std::net::IpAddr;

use kestrel_core::error::ProviderError;
use url::{Host, Url};

/// Normalized endpoint URL and prefix along with whether the host is strictly loopback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedEndpoint {
    pub base_url: Url,
    pub api_prefix: String,
    pub is_loopback: bool,
}

/// Parses and normalizes a provider `base_url` and `api_prefix`, enforcing safe URL structure.
pub fn validate_endpoint(
    base_url: &str,
    api_prefix: &str,
) -> Result<ValidatedEndpoint, ProviderError> {
    let mut url =
        Url::parse(base_url).map_err(|err| invalid_endpoint(base_url, err.to_string()))?;

    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid_endpoint(
            base_url,
            format!(
                "unsupported URL scheme '{}'; expected 'http' or 'https'",
                url.scheme()
            ),
        ));
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid_endpoint(
            base_url,
            "embedded URL credentials are forbidden",
        ));
    }

    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid_endpoint(
            base_url,
            "endpoint URL must not contain query parameters or fragments",
        ));
    }

    let host = url
        .host()
        .ok_or_else(|| invalid_endpoint(base_url, "endpoint URL must include a host"))?;
    let is_loopback = is_loopback_host(host);

    let normalized_path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&normalized_path);

    let api_prefix = normalize_api_prefix(base_url, api_prefix)?;

    Ok(ValidatedEndpoint {
        base_url: url,
        api_prefix,
        is_loopback,
    })
}

fn invalid_endpoint(base_url: &str, reason: impl Into<String>) -> ProviderError {
    ProviderError::InvalidEndpoint {
        endpoint: redact_endpoint_for_error(base_url),
        reason: reason.into(),
    }
}

fn redact_endpoint_for_error(raw: &str) -> String {
    let stripped: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();

    let (before_fragment, has_fragment) = match stripped.split_once('#') {
        Some((head, _)) => (head, true),
        None => (stripped.as_str(), false),
    };
    let (before_query, has_query) = match before_fragment.split_once('?') {
        Some((head, _)) => (head, true),
        None => (before_fragment, false),
    };

    let mut out = if let Some((scheme, rest)) = before_query.split_once("://") {
        let auth_end = rest.find(['/', '\\']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(auth_end);
        if let Some((_, host_part)) = authority.rsplit_once('@') {
            format!("{scheme}://<redacted>@{host_part}{tail}")
        } else {
            before_query.to_owned()
        }
    } else if let Some((_, after_at)) = before_query.rsplit_once('@') {
        format!("<redacted>@{after_at}")
    } else {
        before_query.to_owned()
    };

    if has_query {
        out.push_str("?<redacted>");
    }
    if has_fragment {
        out.push_str("#<redacted>");
    }
    out
}

/// Blocks transmitting credentials over plain HTTP to non-loopback hosts unless explicitly allowed.
pub fn ensure_credential_transport_safe(
    endpoint: &ValidatedEndpoint,
    has_credentials: bool,
    allow_insecure_http: bool,
) -> Result<(), ProviderError> {
    if !has_credentials
        || endpoint.base_url.scheme() == "https"
        || endpoint.is_loopback
        || allow_insecure_http
    {
        return Ok(());
    }

    Err(ProviderError::InsecureEndpointBlocked {
        endpoint: endpoint.base_url.to_string(),
    })
}

fn is_loopback_host(host: Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => {
            domain.eq_ignore_ascii_case("localhost") || domain.eq_ignore_ascii_case("localhost.")
        }
        Host::Ipv4(ip) => IpAddr::V4(ip).is_loopback(),
        Host::Ipv6(ip) => IpAddr::V6(ip).is_loopback(),
    }
}

fn normalize_api_prefix(base_url: &str, api_prefix: &str) -> Result<String, ProviderError> {
    let trimmed = api_prefix.trim().trim_matches('/');
    if trimmed.contains(['?', '#']) || trimmed.chars().any(char::is_whitespace) {
        return Err(invalid_endpoint(
            base_url,
            "api_prefix must not contain whitespace, '?', or '#'",
        ));
    }

    if trimmed.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("/{trimmed}"))
    }
}
