//! Shared error types.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Failure while loading a document or subresource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
pub enum LoadError {
    /// Transport or DNS failure.
    #[error("network error: {0}")]
    Network(String),
    /// Non-successful HTTP status code.
    #[error("HTTP error {0}")]
    Http(u16),
    /// Rejected before any network I/O by the content blocker.
    #[error("blocked by content blocker")]
    Blocked,
    /// Request exceeded its deadline or was cancelled by a timeout.
    #[error("request timed out")]
    Timeout,
    /// Resource exceeded a configured size or decompression limit.
    #[error("resource too large")]
    TooLarge,
    /// URL could not be parsed or is not supported.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    /// Certificate, same-origin or policy violation.
    #[error("security error: {0}")]
    Security(String),
    /// Explicitly cancelled by the user or tab lifecycle.
    #[error("request cancelled")]
    Cancelled,
    /// Any other failure.
    #[error("{0}")]
    Other(String),
}

/// Top-level error type for library boundaries that can fail for non-load
/// reasons.
#[derive(Debug, Error)]
pub enum BrowserError {
    /// Document or resource load failure.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// Persistence / configuration failure.
    #[error("storage error: {0}")]
    Storage(String),
    /// Filesystem I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Any other failure.
    #[error("{0}")]
    Other(String),
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn load_error_display() {
        assert_eq!(LoadError::Blocked.to_string(), "blocked by content blocker");
        assert_eq!(LoadError::Http(404).to_string(), "HTTP error 404");
        assert_eq!(
            LoadError::InvalidUrl("x".into()).to_string(),
            "invalid URL: x"
        );
    }

    #[test]
    fn browser_error_from_load_error() {
        let err: BrowserError = LoadError::Timeout.into();
        assert_eq!(err.to_string(), "request timed out");
    }
}
