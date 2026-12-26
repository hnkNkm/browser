//! Rendered frame buffer exchanged between the engine and UI.

use crate::memory::MemoryUsage;
use serde::{Deserialize, Serialize};

/// A fully composed frame in physical pixels.
///
/// Pixel format is **straight (non-premultiplied) RGBA8**, row-major from the
/// top-left corner, 4 bytes per pixel in `[r, g, b, a]` order. `width` and
/// `height` are physical pixels; `scale_factor` records the device pixel ratio
/// used to produce them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    /// Straight RGBA8 pixel data; length must equal [`RenderedFrame::byte_len`].
    pub pixels: Vec<u8>,
}

impl RenderedFrame {
    /// Construct a frame from its metadata and pixel buffer.
    pub fn new(width: u32, height: u32, scale_factor: f32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            scale_factor,
            pixels,
        }
    }

    /// Number of pixels (`width * height`), saturating on overflow.
    pub fn pixel_count(&self) -> usize {
        (self.width as usize).saturating_mul(self.height as usize)
    }

    /// Required buffer length in bytes (`width * height * 4`), saturating on
    /// overflow.
    pub fn byte_len(&self) -> usize {
        self.pixel_count().saturating_mul(4)
    }

    /// Whether `pixels` has exactly the expected length.
    pub fn is_valid(&self) -> bool {
        self.pixels.len() == self.byte_len()
    }
}

impl MemoryUsage for RenderedFrame {
    fn estimated_bytes(&self) -> usize {
        self.pixels
            .capacity()
            .saturating_add(std::mem::size_of::<Self>())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn frame_byte_len_and_validity() {
        let frame = RenderedFrame::new(2, 3, 2.0, vec![0; 24]);
        assert_eq!(frame.pixel_count(), 6);
        assert_eq!(frame.byte_len(), 24);
        assert!(frame.is_valid());
        let short = RenderedFrame::new(2, 3, 1.0, vec![0; 20]);
        assert!(!short.is_valid());
    }
}
