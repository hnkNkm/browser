//! Engine-level error type for helpers that cannot surface a `LoadError`.

use thiserror::Error;

/// Failure at an engine integration boundary (headless helpers, rendering,
/// tab crash recovery and resources).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EngineError {
    /// Underlying network or load failure.
    #[error("network error: {0}")]
    Network(String),
    /// Rendering or PNG encoding failure.
    #[error("render error: {0}")]
    Render(String),
    /// A URL or command argument was invalid.
    #[error("invalid URL or input: {0}")]
    InvalidUrl(String),
    /// The requested resource could not be found.
    #[error("not found: {0}")]
    NotFound(String),
    /// The tab engine panicked and was recovered into an error page.
    #[error("tab crashed: {0}")]
    TabCrashed(String),
}

impl From<EngineError> for String {
    fn from(error: EngineError) -> Self {
        error.to_string()
    }
}
