//! Flat display list produced by the painter and consumed by the rasterizer.
//!
//! Items are emitted in CSS paint order. Logical coordinates are in CSS
//! pixels; the rasterizer applies the scroll offset and device scale factor.

use browser_common::{Affine2D, BorderRadii, Color, EdgeSizes, ImageId, MemoryUsage, Point, Rect};
use serde::{Deserialize, Serialize};

use crate::text::TextStyle;

/// Per-edge border colors.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderColors {
    /// Top border color.
    pub top: Color,
    /// Right border color.
    pub right: Color,
    /// Bottom border color.
    pub bottom: Color,
    /// Left border color.
    pub left: Color,
}

impl Default for BorderColors {
    fn default() -> Self {
        Self::uniform(Color::TRANSPARENT)
    }
}

impl BorderColors {
    /// All four edges share one color.
    pub const fn uniform(color: Color) -> Self {
        Self {
            top: color,
            right: color,
            bottom: color,
            left: color,
        }
    }
}

/// Alias matching the wording used in `docs/03-rendering-engine.md`.
pub type EdgeColors = BorderColors;

/// Border line style for one edge.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BorderLineStyle {
    /// No border is painted on this edge.
    #[default]
    None,
    /// Continuous solid line.
    Solid,
    /// Dashed line (approximated with dash segments by the rasterizer).
    Dashed,
    /// Dotted line (approximated with short dash segments).
    Dotted,
    /// Two parallel thin lines.
    Double,
    /// Any other CSS style (`groove`, `ridge`, `inset`, `outset`, ...);
    /// painted as solid.
    Other,
}

/// Per-edge border styles.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderStyles {
    /// Top border style.
    pub top: BorderLineStyle,
    /// Right border style.
    pub right: BorderLineStyle,
    /// Bottom border style.
    pub bottom: BorderLineStyle,
    /// Left border style.
    pub left: BorderLineStyle,
}

impl BorderStyles {
    /// All four edges share one style.
    pub const fn uniform(style: BorderLineStyle) -> Self {
        Self {
            top: style,
            right: style,
            bottom: style,
            left: style,
        }
    }
}

/// Alias matching the wording used in `docs/03-rendering-engine.md`.
pub type EdgeStyles = BorderStyles;

/// Image resampling filter used by [`DisplayItem::DrawImage`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageSampling {
    /// Nearest-neighbor sampling (hard pixels, fastest).
    #[default]
    Nearest,
    /// Bilinear sampling.
    Linear,
}

/// One drawing command in a [`DisplayList`].
///
/// Coordinates are logical CSS pixels in the current local coordinate system
/// established by [`DisplayItem::PushTransform`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DisplayItem {
    /// Intersect the clip region with a rounded rectangle.
    PushClip {
        /// Clip rectangle in logical pixels.
        rect: Rect,
        /// Corner radii of the clip rectangle.
        border_radius: BorderRadii,
    },
    /// Restore the clip region saved by the matching `PushClip`.
    PopClip,
    /// Multiply the current opacity by `alpha` (`0.0..=1.0`).
    PushOpacity {
        /// Opacity multiplier.
        alpha: f32,
    },
    /// Restore the opacity saved by the matching `PushOpacity`.
    PopOpacity,
    /// Push a local affine transform (`current = current * matrix`).
    PushTransform {
        /// Transform applied to subsequent items.
        matrix: Affine2D,
    },
    /// Restore the transform saved by the matching `PushTransform`.
    PopTransform,
    /// Fill a (possibly rounded) rectangle.
    FillRect {
        /// Rectangle in current local coordinates.
        rect: Rect,
        /// Straight-alpha fill color.
        color: Color,
        /// Corner radii.
        border_radius: BorderRadii,
    },
    /// Stroke a rectangular CSS border with per-edge widths, colors and styles.
    StrokeBorder {
        /// Outer border box.
        rect: Rect,
        /// Per-edge border thicknesses.
        widths: EdgeSizes,
        /// Per-edge border colors.
        colors: BorderColors,
        /// Per-edge border line styles.
        styles: BorderStyles,
        /// Outer corner radii.
        radii: BorderRadii,
    },
    /// Approximate drop shadow or inset shadow.
    ///
    /// The rasterizer approximates the blur by expanding the shadow rectangle
    /// by `blur * 0.5` rather than running a Gaussian filter.
    BoxShadow {
        /// Border box of the element.
        rect: Rect,
        /// Shadow offset.
        offset: Point,
        /// Blur radius (logical pixels); approximated.
        blur: f32,
        /// Spread radius (logical pixels).
        spread: f32,
        /// Straight-alpha shadow color.
        color: Color,
        /// Whether this is an inset shadow.
        inset: bool,
    },
    /// Draw a run of shaped text.
    ///
    /// `origin` is the **baseline at the left edge of the first glyph** in
    /// current local logical coordinates. Layout converts a top-left text
    /// position to a baseline with `origin.y = top.y + metrics.ascent`.
    DrawText {
        /// Baseline origin (left edge).
        origin: Point,
        /// UTF-8 text content.
        text: String,
        /// Font, size, color and decoration styling.
        style: TextStyle,
    },
    /// Draw a decoded image into `dest`, stretched to fill the rectangle.
    DrawImage {
        /// Destination rectangle in current local coordinates.
        dest: Rect,
        /// Handle into the rasterizer's image cache.
        image_id: ImageId,
        /// Resampling filter.
        sampling: ImageSampling,
    },
}

/// Flat sequence of drawing commands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayList {
    /// Commands in paint order.
    pub items: Vec<DisplayItem>,
}

impl DisplayList {
    /// Create an empty display list.
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    /// Create an empty display list with space for `capacity` items.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
        }
    }

    /// Append one item.
    pub fn push(&mut self, item: DisplayItem) {
        self.items.push(item);
    }

    /// Borrow all items as a slice.
    pub fn items(&self) -> &[DisplayItem] {
        &self.items
    }

    /// Number of items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the list contains no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Remove all items, keeping the allocation.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Move all items out of `other` and append them to this list.
    ///
    /// `other` is left empty.
    pub fn append(&mut self, other: &mut DisplayList) {
        self.items.append(&mut other.items);
    }

    /// Approximate retained heap bytes (vector capacity plus per-item strings).
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.items.capacity() * std::mem::size_of::<DisplayItem>();
        for item in &self.items {
            if let DisplayItem::DrawText { text, style, .. } = item {
                bytes = bytes.saturating_add(text.capacity());
                for family in &style.font_family {
                    bytes = bytes.saturating_add(family.capacity());
                }
                bytes = bytes
                    .saturating_add(style.font_family.capacity() * std::mem::size_of::<String>());
            }
        }
        bytes
    }
}

impl MemoryUsage for DisplayList {
    fn estimated_bytes(&self) -> usize {
        DisplayList::estimated_bytes(self)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::field_reassign_with_default
)]
mod tests {
    use super::*;

    #[test]
    fn list_basics_and_append() {
        let mut a = DisplayList::new();
        assert!(a.is_empty());
        a.push(DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::BLACK,
            border_radius: BorderRadii::ZERO,
        });
        assert_eq!(a.len(), 1);
        assert_eq!(a.items().len(), 1);
        let mut b = DisplayList::new();
        b.push(DisplayItem::PopClip);
        a.append(&mut b);
        assert_eq!(a.len(), 2);
        assert!(b.is_empty());
        assert!(a.estimated_bytes() >= std::mem::size_of::<DisplayList>());
        a.clear();
        assert!(a.is_empty());
        assert_eq!(DisplayList::default(), DisplayList::new());
    }

    #[test]
    fn serde_roundtrip() {
        let mut list = DisplayList::new();
        let mut style = TextStyle::default();
        style.decoration = crate::TextDecorations::UNDERLINE | crate::TextDecorations::LINE_THROUGH;
        list.push(DisplayItem::DrawText {
            origin: Point::new(4.0, 12.0),
            text: "hello".into(),
            style,
        });
        let json = serde_json::to_string(&list).unwrap();
        let back: DisplayList = serde_json::from_str(&json).unwrap();
        assert_eq!(list, back);
    }
}
