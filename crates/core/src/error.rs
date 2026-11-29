//! Typed error hierarchy for `kestrel-core` and its port boundaries.

use thiserror::Error;

/// Top-level domain and orchestration error returned by `kestrel-core` services.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreError {
    /// Failure originating from an AI provider port or adapter.
    #[error(transparent)]
    Provider(#[from] ProviderError),

    /// Failure originating from persistence or secret storage ports.
    #[error(transparent)]
    Storage(#[from] StorageError),

    /// Operation attempted in an invalid domain or lifecycle state.
    #[error("invalid state: {0}")]
    InvalidState(String),

    /// Core command or control channel was closed.
    #[error("channel closed")]
    ChannelClosed,

    /// Core command queue is full and cannot accept commands without blocking.
    #[error("command queue full")]
    ChannelFull,

    /// Operation was cancelled via a `CancellationToken`.
    #[error("operation cancelled")]
    Cancelled,
}

/// Typed failure contract for all AI provider ports (`AiProvider` and extensions).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProviderError {
    /// Network or connection error reaching the provider endpoint.
    #[error("provider unreachable at {endpoint}: {message}")]
    Unreachable { endpoint: String, message: String },

    /// HTTP authentication/authorization failure (e.g., 401/403).
    #[error("authentication failed (HTTP {status})")]
    Unauthorized { status: u16 },

    /// Sending credentials over plain HTTP to a non-loopback host was blocked.
    #[error("insecure endpoint blocked: {endpoint} requires HTTPS or explicit confirmation")]
    InsecureEndpointBlocked { endpoint: String },

    /// Endpoint URL or prefix failed validation (bad scheme, embedded credentials, syntax).
    #[error("invalid endpoint '{endpoint}': {reason}")]
    InvalidEndpoint { endpoint: String, reason: String },

    /// Provider request timed out before completion or next stream frame.
    #[error("request timed out after {elapsed_ms} ms")]
    Timeout { elapsed_ms: u64 },

    /// Requested model was not found on the provider.
    #[error("model '{model}' not found")]
    ModelNotFound { model: String },

    /// Prompt or conversation exceeded the active model's context window.
    #[error("context limit exceeded ({details})")]
    ContextLimitExceeded { details: String },

    /// Provider ran out of RAM/VRAM while loading or running a model.
    #[error("out of memory while loading or running model ({details})")]
    OutOfMemory { details: String },

    /// Provider rate-limited the request (e.g., HTTP 429).
    #[error("rate limited (retry after {retry_after_secs:?}s)")]
    RateLimited { retry_after_secs: Option<u64> },

    /// Operation was cancelled by the caller.
    #[error("operation cancelled")]
    Cancelled,

    /// Provider or model does not support the requested capability.
    #[error("unsupported capability: {capability}")]
    Unsupported { capability: &'static str },

    /// Malformed HTTP status, JSON payload, or SSE frame returned by the provider.
    #[error("invalid provider response (HTTP {status:?}): {message}")]
    ProtocolError {
        status: Option<u16>,
        message: String,
    },
}

/// Typed failure contract for SQLite, TOML settings, and secret storage ports.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StorageError {
    /// Settings or database schema version is unsupported by this build.
    #[error("unsupported schema version: found {found}, supported {supported}")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },

    /// Configuration file or field value failed validation.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// Secret reference is malformed or attempts to embed a raw plaintext secret.
    #[error("invalid secret reference: {0}")]
    InvalidSecretRef(String),

    /// SQLite binary was compiled without FTS5 or failed the runtime FTS5 probe.
    #[error("SQLite FTS5 support is unavailable in this build")]
    Fts5Unavailable,

    /// OS keyring service is unavailable or failed to respond.
    #[error("OS keyring is unavailable: {0}")]
    KeyringUnavailable(String),

    /// Expected persistence record was not found.
    #[error("record not found: {0}")]
    NotFound(String),

    /// SQLite database or migration error.
    #[error("database error: {0}")]
    Database(String),

    /// Filesystem I/O failure.
    #[error("filesystem I/O error: {0}")]
    Io(String),

    /// JSON or TOML serialization/deserialization error.
    #[error("serialization error: {0}")]
    Serialization(String),

    /// Background storage worker thread stopped or dropped its channel.
    #[error("storage worker unavailable")]
    WorkerUnavailable,
}

impl From<std::io::Error> for StorageError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
