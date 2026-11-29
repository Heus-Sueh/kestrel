use kestrel_core::domain::ProviderId;
use kestrel_core::domain::ProviderKind;
use kestrel_core::error::ProviderError;
use kestrel_providers::defaults::default_lemonade_config;
use kestrel_providers::security::{ensure_credential_transport_safe, validate_endpoint};

#[test]
fn loopback_http_is_allowed_for_credentials() {
    for host in [
        "http://127.0.0.1:13305",
        "http://127.0.1.5:13305",
        "http://localhost:13305",
        "http://LOCALHOST:13305",
        "http://localhost.:13305",
        "http://[::1]:13305",
    ] {
        let ep = validate_endpoint(host, "/v1").unwrap();
        assert!(ep.is_loopback, "expected {host} to be loopback");
        assert!(ensure_credential_transport_safe(&ep, true, false).is_ok());
    }
}

#[test]
fn non_loopback_plain_http_blocks_credentials_unless_explicitly_confirmed() {
    for host in [
        "http://api.example.com",
        "http://192.168.1.20:8080",
        "http://0.0.0.0:13305",
        "http://[::]:13305",
        "http://localhost.example.com:13305",
    ] {
        let ep = validate_endpoint(host, "/v1").unwrap();
        assert!(!ep.is_loopback, "expected {host} NOT to be loopback");
        assert!(matches!(
            ensure_credential_transport_safe(&ep, true, false),
            Err(ProviderError::InsecureEndpointBlocked { .. })
        ));
        assert!(ensure_credential_transport_safe(&ep, true, true).is_ok());
        assert!(ensure_credential_transport_safe(&ep, false, false).is_ok());
    }
}

#[test]
fn https_non_loopback_is_allowed_for_credentials() {
    let ep = validate_endpoint("https://api.example.com", "/v1").unwrap();
    assert!(!ep.is_loopback);
    assert!(ensure_credential_transport_safe(&ep, true, false).is_ok());
}

#[test]
fn rejects_embedded_url_credentials_and_non_http_schemes() {
    assert!(matches!(
        validate_endpoint("https://user:pass@api.example.com", "/v1"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("https://token@api.example.com", "/v1"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("https://:pass@api.example.com", "/v1"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("file:///etc/passwd", "/v1"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("ftp://example.com", "/v1"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("not a url", "/v1"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
}

#[test]
fn normalizes_base_url_trailing_slashes_and_api_prefix() {
    let ep1 = validate_endpoint("http://127.0.0.1:13305/proxy///", "v1").unwrap();
    assert_eq!(ep1.base_url.as_str(), "http://127.0.0.1:13305/proxy");
    assert_eq!(ep1.api_prefix, "/v1");

    let ep2 = validate_endpoint("https://api.example.com///", "/v1/").unwrap();
    assert_eq!(ep2.base_url.as_str(), "https://api.example.com/");
    assert_eq!(ep2.api_prefix, "/v1");

    let ep3 = validate_endpoint("https://api.example.com", "").unwrap();
    assert_eq!(ep3.api_prefix, "");

    let ep4 = validate_endpoint("https://api.example.com", "/").unwrap();
    assert_eq!(ep4.api_prefix, "");

    let ep5 = validate_endpoint("https://api.example.com", "///api/v1///").unwrap();
    assert_eq!(ep5.api_prefix, "/api/v1");
}

#[test]
fn rejects_malformed_api_prefix() {
    assert!(matches!(
        validate_endpoint("https://api.example.com", "v1?foo=bar"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("https://api.example.com", "v1#frag"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
    assert!(matches!(
        validate_endpoint("https://api.example.com", "v1 bad"),
        Err(ProviderError::InvalidEndpoint { .. })
    ));
}

#[test]
fn default_lemonade_uses_v1_prefix_and_13305() {
    let cfg = default_lemonade_config();
    assert_eq!(cfg.id, ProviderId::new("lemonade-local"));
    assert_eq!(cfg.kind, ProviderKind::Lemonade);
    assert_eq!(cfg.base_url, "http://127.0.0.1:13305");
    assert_eq!(cfg.api_prefix, "/v1");
    assert!(cfg.enabled);
    assert!(!cfg.allow_insecure_http);
    assert!(cfg.api_key_ref.is_none());
}
