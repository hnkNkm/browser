//! OS clipboard access via `arboard`.
//!
//! Clipboard initialization fails on headless systems or when no display /
//! portal is available; callers receive a structured error instead of a panic.
//! A fresh `arboard::Clipboard` handle is created per call so no thread-local
//! state leaks between the UI thread and background callers.

use arboard::Clipboard;

/// Error returned by clipboard operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    /// The platform clipboard could not be initialized (e.g. headless session).
    #[error("clipboard is unavailable: {0}")]
    Unavailable(String),
    /// The clipboard handle was created but the operation failed.
    #[error("clipboard operation failed: {0}")]
    Operation(String),
}

fn open_clipboard() -> Result<Clipboard, ClipboardError> {
    Clipboard::new().map_err(|error| ClipboardError::Unavailable(error.to_string()))
}

/// Read plain text from the system clipboard.
pub fn get_text() -> Result<String, ClipboardError> {
    let mut clipboard = open_clipboard()?;
    clipboard
        .get_text()
        .map_err(|error| ClipboardError::Operation(error.to_string()))
}

/// Write plain text to the system clipboard.
pub fn set_text(text: &str) -> Result<(), ClipboardError> {
    let mut clipboard = open_clipboard()?;
    clipboard
        .set_text(text)
        .map_err(|error| ClipboardError::Operation(error.to_string()))
}
