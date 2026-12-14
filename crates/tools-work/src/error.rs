//! Structured typed errors for the M11 Work Agent (`kestrel-tools-work`).

use thiserror::Error;

/// Typed errors across document ingestion, OCR, SQL safety, rendering, validation, and security.
#[derive(Debug, Error)]
pub enum WorkToolError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("path policy violation: {0}")]
    PathViolation(String),

    #[error("scope policy violation: {0}")]
    ScopeViolation(String),

    #[error("security policy violation: {0}")]
    SecurityViolation(String),

    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),

    #[error("document parse error: {0}")]
    DocumentParse(String),

    #[error("OCR unavailable or failed: {0}")]
    Ocr(String),

    #[error("SQL validation rejected query: {0}")]
    SqlValidation(String),

    #[error("SQL execution failed: {0}")]
    SqlExecution(String),

    #[error("SQL query exceeded execution limit or timeout")]
    SqlTimeout,

    #[error("structured artifact schema validation failed: {0}")]
    SchemaValidation(String),

    #[error("artifact rendering failed: {0}")]
    Rendering(String),

    #[error("artifact validation failed: {0}")]
    ArtifactValidation(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(String),
}
