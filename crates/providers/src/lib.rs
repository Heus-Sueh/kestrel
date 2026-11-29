//! Provider adapters and remote endpoint security guards for Kestrel.

pub mod defaults;
pub mod security;

pub use defaults::default_lemonade_config;
pub use security::{ValidatedEndpoint, ensure_credential_transport_safe, validate_endpoint};
