//! Straight-alpha sRGB color type.

use serde::{Deserialize, Serialize};

/// An sRGB color with straight (non-premultiplied) alpha.
///
/// All channels are `u8`; `a == 0` is fully transparent and `a == 255` opaque.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    /// Fully transparent black.
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    /// Opaque black.
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    /// Opaque white.
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    /// Construct an opaque color from 8-bit channels.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Construct a color from 8-bit channels including alpha.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Construct an opaque color from a `0xRRGGBB` integer (higher bits ignored).
    pub const fn hex(rgb: u32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xff) as u8,
            g: ((rgb >> 8) & 0xff) as u8,
            b: (rgb & 0xff) as u8,
            a: 255,
        }
    }

    /// Construct a color from a `0xRRGGBBAA` integer.
    pub const fn hex_rgba(rgba: u32) -> Self {
        Self {
            r: ((rgba >> 24) & 0xff) as u8,
            g: ((rgba >> 16) & 0xff) as u8,
            b: ((rgba >> 8) & 0xff) as u8,
            a: (rgba & 0xff) as u8,
        }
    }

    /// Replace the alpha channel.
    #[must_use]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// Channels as `[r, g, b, a]`.
    pub const fn to_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Source-over compositing of this color (source) over `backdrop`
    /// (destination), using straight alpha.
    ///
    /// The result is opaque when the backdrop is opaque. If both colors are
    /// fully transparent, [`Color::TRANSPARENT`] is returned.
    #[must_use]
    pub fn blend_over(self, backdrop: Self) -> Self {
        let sa = f32::from(self.a) / 255.0;
        if self.a == 255 {
            return self;
        }
        if self.a == 0 {
            return backdrop;
        }
        let ba = f32::from(backdrop.a) / 255.0;
        let out_a = sa + ba * (1.0 - sa);
        if out_a <= 0.0 {
            return Self::TRANSPARENT;
        }

        let channel = |src: u8, dst: u8| -> u8 {
            let s = f32::from(src) / 255.0;
            let d = f32::from(dst) / 255.0;
            let out = (s * sa + d * ba * (1.0 - sa)) / out_a;
            (out * 255.0).round().clamp(0.0, 255.0) as u8
        };

        Self {
            r: channel(self.r, backdrop.r),
            g: channel(self.g, backdrop.g),
            b: channel(self.b, backdrop.b),
            a: (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
        }
    }
}

impl Default for Color {
    fn default() -> Self {
        Self::TRANSPARENT
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing() {
        assert_eq!(Color::hex(0x00_ff_7f), Color::rgb(0, 255, 127));
        assert_eq!(Color::hex(0x12_34_56), Color::rgb(0x12, 0x34, 0x56));
        assert_eq!(Color::hex(0xff_00_00).a, 255);
        assert_eq!(
            Color::hex_rgba(0x11_22_33_44),
            Color::rgba(0x11, 0x22, 0x33, 0x44)
        );
        assert_eq!(Color::WHITE.with_alpha(10), Color::rgba(255, 255, 255, 10));
    }

    #[test]
    fn blend_over_behaviour() {
        let red = Color::rgb(255, 0, 0);
        assert_eq!(red.blend_over(Color::WHITE), red);
        assert_eq!(Color::TRANSPARENT.blend_over(Color::WHITE), Color::WHITE);
        assert_eq!(
            Color::TRANSPARENT.blend_over(Color::TRANSPARENT),
            Color::TRANSPARENT
        );
        assert_eq!(
            Color::rgba(255, 0, 0, 128).blend_over(Color::WHITE),
            Color::rgb(255, 127, 127)
        );
        let semi_black = Color::rgba(0, 0, 0, 128).blend_over(Color::WHITE);
        assert_eq!(semi_black, Color::rgb(127, 127, 127));
        assert_eq!(semi_black.a, 255);
    }
}
