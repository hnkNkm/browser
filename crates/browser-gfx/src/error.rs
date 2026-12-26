//! Error types returned by the graphics layer.

use thiserror::Error;

/// Failure while decoding, rasterizing or encoding graphics data.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GfxError {
    /// The encoded bytes are malformed or could not be decoded.
    #[error("image decode failed: {0}")]
    Decode(String),

    /// The decoded image would exceed the configured dimension or byte limits.
    #[error("image too large: {0}")]
    TooLarge(String),

    /// The format or requested feature is not supported.
    #[error("unsupported image format: {0}")]
    Unsupported(String),

    /// The rasterized frame could not be allocated or exceeds limits.
    #[error("rasterization failed: {0}")]
    Raster(String),

    /// PNG encoding of a rendered frame failed.
    #[error("PNG encode failed: {0}")]
    Encode(String),

    /// An argument was invalid (non-finite geometry, wrong buffer length, ...).
    #[error("invalid graphics input: {0}")]
    InvalidInput(String),
}
