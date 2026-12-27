//! Errors produced by the network layer and their mapping to shared load errors.

use browser_common::LoadError;

/// Failure while fetching a resource or operating the network stack.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    /// Rejected before any network I/O by the content blocker.
    #[error("blocked by content blocker{}", rule_suffix(*rule_id))]
    Blocked {
        /// Identifier of the matching block rule, when known.
        rule_id: Option<u32>,
    },
    /// Non-successful HTTP status code.
    #[error("HTTP error {0}")]
    Http(u16),
    /// Transport, DNS or protocol failure.
    #[error("network error: {0}")]
    Network(String),
    /// Connection or request deadline exceeded.
    #[error("request timed out")]
    Timeout,
    /// Resource exceeded a configured response or decompression limit.
    #[error("resource too large")]
    TooLarge,
    /// Certificate, origin or policy violation.
    #[error("security error: {0}")]
    Security(String),
    /// Cross-origin resource sharing policy violation.
    #[error("CORS error: {0}")]
    Cors(String),
    /// URL could not be parsed or resolved.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    /// Explicitly cancelled by the caller.
    #[error("request cancelled")]
    Cancelled,
    /// Scheme not handled by the fetcher.
    #[error("unsupported scheme: {0}")]
    UnsupportedScheme(String),
    /// Local file read failure.
    #[error("file I/O error: {0}")]
    FileIo(String),
    /// HTTP cache read/write failure.
    #[error("cache error: {0}")]
    Cache(String),
    /// Any other failure.
    #[error("{0}")]
    Other(String),
}

fn rule_suffix(rule_id: Option<u32>) -> String {
    match rule_id {
        Some(id) => format!(" (rule {id})"),
        None => String::new(),
    }
}

impl From<NetError> for LoadError {
    fn from(error: NetError) -> Self {
        match error {
            NetError::Blocked { .. } => LoadError::Blocked,
            NetError::Http(status) => LoadError::Http(status),
            NetError::Network(message) => LoadError::Network(message),
            NetError::Timeout => LoadError::Timeout,
            NetError::TooLarge => LoadError::TooLarge,
            NetError::Security(message) => LoadError::Security(message),
            NetError::Cors(message) => LoadError::Security(message),
            NetError::InvalidUrl(message) => LoadError::InvalidUrl(message),
            NetError::UnsupportedScheme(scheme) => {
                LoadError::InvalidUrl(format!("unsupported scheme: {scheme}"))
            }
            NetError::Cancelled => LoadError::Cancelled,
            NetError::FileIo(message) | NetError::Cache(message) | NetError::Other(message) => {
                LoadError::Network(message)
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn display_messages() {
        assert_eq!(
            NetError::Blocked { rule_id: None }.to_string().as_str(),
            "blocked by content blocker",
        );
        assert_eq!(
            NetError::Blocked { rule_id: Some(7) }.to_string().as_str(),
            "blocked by content blocker (rule 7)"
        );
        assert_eq!(NetError::Http(404).to_string(), "HTTP error 404");
        assert_eq!(NetError::Timeout.to_string(), "request timed out");
        assert_eq!(NetError::TooLarge.to_string(), "resource too large");
        assert_eq!(
            NetError::Cors("missing header".into()).to_string(),
            "CORS error: missing header"
        );
    }

    #[test]
    fn maps_to_load_error() {
        assert_eq!(
            LoadError::from(NetError::Blocked { rule_id: Some(1) }),
            LoadError::Blocked
        );
        assert_eq!(LoadError::from(NetError::Http(503)), LoadError::Http(503));
        assert_eq!(LoadError::from(NetError::Timeout), LoadError::Timeout);
        assert_eq!(LoadError::from(NetError::TooLarge), LoadError::TooLarge);
        assert_eq!(
            LoadError::from(NetError::Security("tls".into())),
            LoadError::Security("tls".into())
        );
        assert_eq!(
            LoadError::from(NetError::Cors("denied".into())),
            LoadError::Security("denied".into())
        );
        assert_eq!(
            LoadError::from(NetError::InvalidUrl("bad".into())),
            LoadError::InvalidUrl("bad".into())
        );
        assert_eq!(LoadError::from(NetError::Cancelled), LoadError::Cancelled);
        assert_eq!(
            LoadError::from(NetError::Other("oops".into())),
            LoadError::Network("oops".into())
        );
        assert_eq!(
            LoadError::from(NetError::Network("dns".into())),
            LoadError::Network("dns".into())
        );
    }
}
