//! Built-in default provider configurations.

use std::collections::BTreeMap;

use kestrel_core::domain::{ProviderConfig, ProviderId, ProviderKind};

/// Returns the default local Lemonade Server provider configuration.
#[must_use]
pub fn default_lemonade_config() -> ProviderConfig {
    ProviderConfig {
        id: ProviderId::new("lemonade-local"),
        kind: ProviderKind::Lemonade,
        display_name: "Lemonade (Local)".to_owned(),
        base_url: "http://127.0.0.1:13305".to_owned(),
        api_prefix: "/v1".to_owned(),
        enabled: true,
        api_key_ref: None,
        allow_insecure_http: false,
        custom_headers: BTreeMap::new(),
        custom_models: Vec::new(),
        request_timeout_secs: None,
        created_at: 0,
        updated_at: 0,
    }
}
