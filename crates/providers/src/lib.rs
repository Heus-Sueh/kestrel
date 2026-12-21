//! Provider adapters and remote endpoint security guards for Kestrel.

pub mod defaults;
pub mod http;
pub mod lemonade;
pub mod mcp_stdio;
mod openai_chat;
pub mod openai_compatible;
pub mod runtime_manager;
pub mod security;
pub mod sse;
pub mod tool_capabilities;
pub mod web;

pub use defaults::default_lemonade_config;
pub use http::{HttpTimeouts, ProviderHttpClient};
pub use lemonade::LemonadeProvider;
pub use mcp_stdio::StdioMcpClient;
pub use openai_compatible::OpenAiCompatibleProvider;
pub use runtime_manager::{
    ManagedLemonadeRuntime, ManagedRuntimeConfig, detect_host_hardware_sync,
    discover_runtime_binary,
};
pub use security::{ValidatedEndpoint, ensure_credential_transport_safe, validate_endpoint};
pub use sse::parse_openai_sse_stream;
pub use web::{HttpWebSearchProvider, HttpWebSearchProviderFactory, default_web_search_provider};
