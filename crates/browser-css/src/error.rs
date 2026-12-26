//! CSS error type.

use std::fmt;

/// A non-fatal CSS parse error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CssError {
    pub message: String,
}

impl CssError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CssError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CssError {}
