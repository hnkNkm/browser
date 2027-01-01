//! Flat display list produced by the painter and consumed by the rasterizer.
//!
//! Items are emitted in CSS paint order. Logical coordinates are in CSS
//! pixels; the rasterizer applies the scroll offset and device scale factor.

use std::sync::{Arc, OnceLock};

use browser_common::{
    Affine2D, BorderRadii, Color, EdgeSizes, ImageId, MemoryUsage, NodeId, Point, Rect, Size,
};
use serde::{Deserialize, Serialize};

use crate::scrollbar::ScrollbarAxis;
use crate::text::TextStyle;

mod arc_str_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(val: &Arc<str>, s: S) -> Result<S::Ok, S::Error> {
        val.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<str>, D::Error> {
        let v = String::deserialize(d)?;
        Ok(Arc::from(v))
    }
}

mod arc_style_serde {
    use crate::text::TextStyle;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(val: &Arc<TextStyle>, s: S) -> Result<S::Ok, S::Error> {
        val.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<TextStyle>, D::Error> {
        let v = TextStyle::deserialize(d)?;
        Ok(Arc::new(v))
    }
}

mod arc_list_serde {
    use super::DisplayList;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(val: &Arc<DisplayList>, s: S) -> Result<S::Ok, S::Error> {
        val.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<DisplayList>, D::Error> {
        let v = DisplayList::deserialize(d)?;
        Ok(Arc::new(v))
    }
}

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

/// One resolved color stop of a display-list gradient (position 0..=1).
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GradientStop {
    pub color: Color,
    pub position: f32,
}

/// One CSS `mask-image` layer used by [`DisplayItem::PushMask`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaskLayer {
    /// Decoded mask image sampled for alpha coverage.
    pub image_id: ImageId,
    /// Destination tiles in current local coordinates; empty masks the
    /// element completely (for example an unresolved mask URL).
    pub tiles: Vec<Rect>,
    /// Resampling filter used when sampling the mask image.
    pub sampling: ImageSampling,
}

/// Resolved gradient geometry in current local logical coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GradientKind {
    Linear {
        start: Point,
        end: Point,
    },
    Radial {
        center: Point,
        radius_x: f32,
        radius_y: f32,
    },
}

/// Resolved gradient paint for [`DisplayItem::FillGradient`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GradientSpec {
    pub kind: GradientKind,
    pub stops: Vec<GradientStop>,
    pub repeating: bool,
}

/// Resolved CSS inset values for a sticky-positioned box.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StickyInsets {
    /// Distance from the viewport top (`None` when `auto`).
    pub top: Option<f32>,
    /// Distance from the viewport right (`None` when `auto`).
    pub right: Option<f32>,
    /// Distance from the viewport bottom (`None` when `auto`).
    pub bottom: Option<f32>,
    /// Distance from the viewport left (`None` when `auto`).
    pub left: Option<f32>,
}

/// Compute the sticky translation for a box at `scroll` (unzoomed CSS px).
///
/// The returned offset is added to the box's normal-flow position so its
/// border box stays inside the viewport insets while remaining within its
/// containing block. When both opposite insets are non-`auto`, `top` takes
/// precedence over `bottom` and `left` over `right` (CSS sticky precedence).
pub fn compute_sticky_offset(
    normal_rect: Rect,
    containing_rect: Rect,
    insets: StickyInsets,
    viewport: Size,
    scroll: Point,
) -> Point {
    let finite_rect =
        |r: Rect| r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite();
    if !finite_rect(normal_rect) || !finite_rect(containing_rect) {
        return Point::ZERO;
    }
    let scroll_x = if scroll.x.is_finite() { scroll.x } else { 0.0 };
    let scroll_y = if scroll.y.is_finite() { scroll.y } else { 0.0 };
    let width = normal_rect.width.max(0.0);
    let height = normal_rect.height.max(0.0);
    let viewport_w = if viewport.width.is_finite() {
        viewport.width.max(0.0)
    } else {
        0.0
    };
    let viewport_h = if viewport.height.is_finite() {
        viewport.height.max(0.0)
    } else {
        0.0
    };

    let dy = if let Some(top) = insets.top.filter(|v| v.is_finite()) {
        let desired = scroll_y + top - normal_rect.y;
        let max = (containing_rect.bottom() - height - normal_rect.y).max(0.0);
        desired.clamp(0.0, max)
    } else if let Some(bottom) = insets.bottom.filter(|v| v.is_finite()) {
        let desired = (scroll_y + viewport_h - bottom) - (normal_rect.y + height);
        let min = (containing_rect.y - normal_rect.y).min(0.0);
        desired.min(0.0).max(min)
    } else {
        0.0
    };
    let dx = if let Some(left) = insets.left.filter(|v| v.is_finite()) {
        let desired = scroll_x + left - normal_rect.x;
        let max = (containing_rect.right() - width - normal_rect.x).max(0.0);
        desired.clamp(0.0, max)
    } else if let Some(right) = insets.right.filter(|v| v.is_finite()) {
        let desired = (scroll_x + viewport_w - right) - (normal_rect.x + width);
        let min = (containing_rect.x - normal_rect.x).min(0.0);
        desired.min(0.0).max(min)
    } else {
        0.0
    };
    Point::new(
        if dx.is_finite() { dx } else { 0.0 },
        if dy.is_finite() { dy } else { 0.0 },
    )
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
    /// Apply CSS `mask-image` alpha layers to subsequent drawing until the
    /// matching [`DisplayItem::PopMask`]. Mask coverage is clipped to `rect`.
    PushMask {
        /// Mask-clip border box in logical pixels.
        rect: Rect,
        /// Mask image layers (bottom-to-top, alpha-composited additively).
        layers: Vec<MaskLayer>,
    },
    /// Restore the mask saved by the matching [`DisplayItem::PushMask`].
    PopMask,
    /// Push a local affine transform (`current = current * matrix`).
    PushTransform {
        /// Transform applied to subsequent items.
        matrix: Affine2D,
    },
    /// Restore the transform saved by the matching `PushTransform`.
    PopTransform,
    /// Begin a sticky-positioned subtree.
    ///
    /// Items until the matching [`DisplayItem::PopSticky`] are translated by
    /// the rasterizer according to the sticky insets and the current scroll
    /// offset, relative to any enclosing sticky translation.
    PushSticky {
        /// Normal-flow border box in unzoomed content CSS pixels.
        normal_rect: Rect,
        /// Containing block content box in unzoomed content CSS pixels.
        containing_rect: Rect,
        /// Resolved sticky insets.
        insets: StickyInsets,
        /// Layout viewport size in unzoomed CSS pixels.
        viewport: Size,
    },
    /// Restore the transform saved by the matching `PushSticky`.
    PopSticky,
    /// Begin a fixed-positioned subtree anchored to the viewport.
    PushFixed,
    /// Restore the transform saved by the matching `PushFixed`.
    PopFixed,
    /// Establish a nested child viewport local coordinate system.
    ///
    /// Subsequent items until the matching [`DisplayItem::PopViewport`] are
    /// translated by `-scroll` (in unzoomed CSS pixels) relative to the
    /// enclosing coordinate system. A nested [`DisplayItem::PushFixed`]
    /// cancels only this viewport's scroll, and a nested
    /// [`DisplayItem::PushSticky`] computes its offset against `viewport` and
    /// `scroll`.
    PushViewport {
        /// Child viewport size in unzoomed CSS pixels.
        viewport: Size,
        /// Child viewport scroll offset in unzoomed CSS pixels.
        scroll: Point,
    },
    /// Restore the coordinate system saved by the matching
    /// [`DisplayItem::PushViewport`].
    PopViewport,
    /// Placeholder for an embedded `<frame>`/`<iframe>` browsing context.
    ///
    /// The engine expands this item into the child display list before
    /// rasterization; the rasterizer treats it as a no-op.
    DrawFrame {
        /// DOM node of the frame element in the parent document.
        node: NodeId,
        /// Frame content box in parent content coordinates (unzoomed CSS px).
        content_rect: Rect,
    },
    /// Fill a (possibly rounded) rectangle.
    FillRect {
        /// Rectangle in current local coordinates.
        rect: Rect,
        /// Straight-alpha fill color.
        color: Color,
        /// Corner radii.
        border_radius: BorderRadii,
    },
    /// Fill a (possibly rounded) rectangle with a linear/radial gradient.
    FillGradient {
        /// Rectangle in current local coordinates.
        rect: Rect,
        /// Corner radii.
        border_radius: BorderRadii,
        /// Resolved gradient paint.
        gradient: GradientSpec,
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
    /// Rounded box shadow with border-box corner radii.
    BoxShadowRounded {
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
        /// Border-box corner radii.
        border_radius: BorderRadii,
    },
    /// Embedded child display list referenced via `Arc` without cloning items.
    SubList(#[serde(with = "arc_list_serde")] Arc<DisplayList>),
    /// Draw a run of shaped text.
    ///
    /// `origin` is the **baseline at the left edge of the first glyph** in
    /// current local logical coordinates. Layout converts a top-left text
    /// position to a baseline with `origin.y = top.y + metrics.ascent`.
    DrawText {
        /// Baseline origin (left edge).
        origin: Point,
        /// UTF-8 text content (shared via `Arc<str>`).
        #[serde(with = "arc_str_serde")]
        text: Arc<str>,
        /// Font, size, color and decoration styling (shared via `Arc<TextStyle>`).
        #[serde(with = "arc_style_serde")]
        style: Arc<TextStyle>,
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
    /// Draw an overlay scrollbar for an inner scroll container.
    ///
    /// `track` is in current local CSS pixels (inside the container padding
    /// box, outside the container's own inner-scroll translation). The thumb
    /// is derived from `port`, `max_scroll` and `scroll` in unzoomed CSS px.
    /// Scrollbars are painted in a dedicated pass on top of content and are
    /// skipped by content-anchored scroll tiles.
    Scrollbar {
        /// Scrollbar orientation.
        axis: ScrollbarAxis,
        /// Track rectangle in current local CSS pixels.
        track: Rect,
        /// Scrollport extent along the axis in unzoomed CSS pixels.
        port: f32,
        /// Maximum scroll offset along the axis in unzoomed CSS pixels.
        max_scroll: f32,
        /// Current scroll offset along the axis in unzoomed CSS pixels.
        scroll: f32,
    },
    /// Draw a viewport-anchored (page) scrollbar.
    ///
    /// `track` is in viewport-local CSS pixels (root or child viewport). The
    /// rasterizer cancels the enclosing viewport/page scroll translation and
    /// derives the thumb offset from the current scroll offset so page
    /// scrolling does not require rebuilding the display list.
    ViewportScrollbar {
        /// Scrollbar orientation.
        axis: ScrollbarAxis,
        /// Track rectangle in viewport-local CSS pixels.
        track: Rect,
        /// Scrollport extent along the axis in unzoomed CSS pixels.
        port: f32,
        /// Maximum scroll offset along the axis in unzoomed CSS pixels.
        max_scroll: f32,
    },
}

/// Flat sequence of drawing commands.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DisplayList {
    /// Commands in paint order.
    pub items: Vec<DisplayItem>,
    /// Lazy jump table mapping each `PushClip` index to the index right after
    /// its matching `PopClip` (or `items.len()` if unbalanced).
    #[serde(skip)]
    pop_clip_jumps: OnceLock<Vec<u32>>,
    /// Cached result of [`DisplayList::has_scrollbar_items`] so per-frame
    /// raster passes do not rescan the list and nested sub-lists.
    #[serde(skip)]
    has_scrollbars: OnceLock<bool>,
    /// Lazy prefix counts of scrollbar-bearing items: `prefix[i]` is the
    /// number of items in `items[..i]` that are a scrollbar or a sub-list
    /// containing one. `prefix.len() == items.len() + 1`, so a range
    /// `items[start..end]` has no scrollbar items iff
    /// `prefix[end] == prefix[start]`. Used by the `ScrollbarsOnly` raster
    /// pass to jump over clip subtrees that cannot draw a scrollbar.
    #[serde(skip)]
    scrollbar_prefix: OnceLock<Vec<u32>>,
}

impl Clone for DisplayList {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            pop_clip_jumps: OnceLock::new(),
            has_scrollbars: OnceLock::new(),
            scrollbar_prefix: OnceLock::new(),
        }
    }
}

impl PartialEq for DisplayList {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}

impl DisplayList {
    /// Create an empty display list.
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            pop_clip_jumps: OnceLock::new(),
            has_scrollbars: OnceLock::new(),
            scrollbar_prefix: OnceLock::new(),
        }
    }

    /// Create an empty display list with space for `capacity` items.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
            pop_clip_jumps: OnceLock::new(),
            has_scrollbars: OnceLock::new(),
            scrollbar_prefix: OnceLock::new(),
        }
    }

    /// Append one item.
    pub fn push(&mut self, item: DisplayItem) {
        self.items.push(item);
        self.invalidate_lazy_caches();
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
        self.invalidate_lazy_caches();
    }

    /// Move all items out of `other` and append them to this list.
    ///
    /// `other` is left empty.
    pub fn append(&mut self, other: &mut DisplayList) {
        self.items.append(&mut other.items);
        self.invalidate_lazy_caches();
        other.invalidate_lazy_caches();
    }

    fn invalidate_lazy_caches(&mut self) {
        if self.pop_clip_jumps.get().is_some() {
            self.pop_clip_jumps = OnceLock::new();
        }
        if self.has_scrollbars.get().is_some() {
            self.has_scrollbars = OnceLock::new();
        }
        if self.scrollbar_prefix.get().is_some() {
            self.scrollbar_prefix = OnceLock::new();
        }
    }

    /// Whether this list or any nested sub-list contains a scrollbar item.
    pub fn has_scrollbar_items(&self) -> bool {
        *self
            .has_scrollbars
            .get_or_init(|| self.items.iter().any(item_may_contain_scrollbar))
    }

    /// Lazy prefix counts of scrollbar-bearing items.
    ///
    /// `prefix[i]` is the number of items in `items[..i]` that are a
    /// scrollbar item or a sub-list containing one; `prefix.len()` is
    /// `items.len() + 1`. A range `items[start..end]` contains no scrollbar
    /// item when `prefix[end] == prefix[start]`.
    pub fn scrollbar_prefix(&self) -> &[u32] {
        self.scrollbar_prefix.get_or_init(|| {
            let mut prefix = Vec::with_capacity(self.items.len() + 1);
            let mut count = 0u32;
            prefix.push(0);
            for item in &self.items {
                if item_may_contain_scrollbar(item) {
                    count = count.saturating_add(1);
                }
                prefix.push(count);
            }
            prefix
        })
    }

    /// Returns a jump table mapping each `PushClip` index to the index right
    /// after its matching `PopClip` so empty clip subtrees can be skipped in O(1).
    pub fn pop_clip_jumps(&self) -> &[u32] {
        self.pop_clip_jumps.get_or_init(|| {
            let len = self.items.len();
            let mut jumps = vec![u32::MAX; len];
            let mut stack: Vec<usize> = Vec::new();
            for (idx, item) in self.items.iter().enumerate() {
                match item {
                    DisplayItem::PushClip { .. } => stack.push(idx),
                    DisplayItem::PopClip => {
                        if let Some(open) = stack.pop() {
                            jumps[open] = u32::try_from(idx + 1).unwrap_or(u32::MAX);
                        }
                    }
                    _ => {}
                }
            }
            for open in stack {
                jumps[open] = u32::try_from(len).unwrap_or(u32::MAX);
            }
            jumps
        })
    }

    /// Approximate retained heap bytes (vector capacity plus per-item strings).
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            + self.items.capacity() * std::mem::size_of::<DisplayItem>();
        for item in &self.items {
            match item {
                DisplayItem::DrawText { text, style, .. } => {
                    bytes = bytes.saturating_add(text.len());
                    for family in style.font_family.iter() {
                        bytes = bytes.saturating_add(family.capacity());
                    }
                    bytes = bytes
                        .saturating_add(style.font_family.len() * std::mem::size_of::<String>());
                }
                DisplayItem::FillGradient { gradient, .. } => {
                    bytes = bytes.saturating_add(
                        gradient
                            .stops
                            .capacity()
                            .saturating_mul(std::mem::size_of::<GradientStop>()),
                    );
                }
                DisplayItem::PushMask { layers, .. } => {
                    bytes = bytes.saturating_add(
                        layers
                            .capacity()
                            .saturating_mul(std::mem::size_of::<MaskLayer>()),
                    );
                    for layer in layers {
                        bytes = bytes.saturating_add(
                            layer
                                .tiles
                                .capacity()
                                .saturating_mul(std::mem::size_of::<Rect>()),
                        );
                    }
                }
                DisplayItem::SubList(sub) => {
                    bytes = bytes.saturating_add(sub.estimated_bytes());
                }
                _ => {}
            }
        }
        bytes
    }
}

fn item_may_contain_scrollbar(item: &DisplayItem) -> bool {
    match item {
        DisplayItem::Scrollbar { .. } | DisplayItem::ViewportScrollbar { .. } => true,
        DisplayItem::SubList(sub) => sub.has_scrollbar_items(),
        _ => false,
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
    fn scrollbar_metadata_cache_tracks_mutations_and_sub_lists() {
        let scrollbar = || DisplayItem::Scrollbar {
            axis: ScrollbarAxis::Vertical,
            track: Rect::new(0.0, 0.0, 10.0, 10.0),
            port: 10.0,
            max_scroll: 20.0,
            scroll: 0.0,
        };
        let mut list = DisplayList::new();
        assert!(!list.has_scrollbar_items());
        list.push(DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::BLACK,
            border_radius: BorderRadii::ZERO,
        });
        assert!(!list.has_scrollbar_items());
        list.push(scrollbar());
        assert!(list.has_scrollbar_items());
        list.clear();
        assert!(!list.has_scrollbar_items());

        let mut sub = DisplayList::new();
        sub.push(scrollbar());
        let mut outer = DisplayList::new();
        outer.push(DisplayItem::SubList(Arc::new(sub)));
        assert!(outer.has_scrollbar_items());
        // Clone and serde roundtrip recompute metadata instead of carrying a
        // stale cache.
        assert!(outer.clone().has_scrollbar_items());
        let json = serde_json::to_string(&outer).unwrap();
        let decoded: DisplayList = serde_json::from_str(&json).unwrap();
        assert!(decoded.has_scrollbar_items());
        let mut appended = DisplayList::new();
        appended.append(&mut outer);
        assert!(appended.has_scrollbar_items());
        assert!(!outer.has_scrollbar_items());
    }

    #[test]
    fn scrollbar_prefix_tracks_mutations_and_nested_sub_lists() {
        let fill = || DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::BLACK,
            border_radius: BorderRadii::ZERO,
        };
        let scrollbar = || DisplayItem::Scrollbar {
            axis: ScrollbarAxis::Vertical,
            track: Rect::new(0.0, 0.0, 10.0, 10.0),
            port: 10.0,
            max_scroll: 20.0,
            scroll: 0.0,
        };
        let clip = || DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            border_radius: BorderRadii::ZERO,
        };

        let mut inner = DisplayList::new();
        inner.push(fill());
        assert_eq!(inner.scrollbar_prefix(), &[0, 0]);

        let mut plain_sub = DisplayList::new();
        plain_sub.push(clip());
        plain_sub.push(DisplayItem::SubList(Arc::new(inner.clone())));
        plain_sub.push(DisplayItem::PopClip);
        assert_eq!(plain_sub.scrollbar_prefix(), &[0, 0, 0, 0]);

        let mut leaf = DisplayList::new();
        leaf.push(scrollbar());
        let mut nested_scroll = DisplayList::new();
        nested_scroll.push(clip());
        nested_scroll.push(DisplayItem::SubList(Arc::new(leaf)));
        nested_scroll.push(DisplayItem::PopClip);
        assert_eq!(nested_scroll.scrollbar_prefix(), &[0, 0, 1, 1]);

        let mut list = DisplayList::new();
        list.push(fill());
        list.push(DisplayItem::SubList(Arc::new(plain_sub)));
        assert_eq!(list.scrollbar_prefix(), &[0, 0, 0]);
        list.push(DisplayItem::SubList(Arc::new(nested_scroll.clone())));
        assert_eq!(list.scrollbar_prefix(), &[0, 0, 0, 1]);
        list.push(scrollbar());
        assert_eq!(list.scrollbar_prefix(), &[0, 0, 0, 1, 2]);
        list.clear();
        assert_eq!(list.scrollbar_prefix(), &[0]);

        // `append` invalidates the cached prefix on both lists.
        let mut left = DisplayList::new();
        left.push(fill());
        assert_eq!(left.scrollbar_prefix(), &[0, 0]);
        let mut right = DisplayList::new();
        right.push(scrollbar());
        assert_eq!(right.scrollbar_prefix(), &[0, 1]);
        left.append(&mut right);
        assert_eq!(left.scrollbar_prefix(), &[0, 0, 1]);
        assert_eq!(right.scrollbar_prefix(), &[0]);

        // Clone and serde round-trip recompute the prefix from items.
        assert_eq!(left.clone().scrollbar_prefix(), &[0, 0, 1]);
        let json = serde_json::to_string(&left).unwrap();
        let decoded: DisplayList = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.scrollbar_prefix(), &[0, 0, 1]);
    }

    #[test]
    fn sticky_offset_clamps_top_bottom_and_horizontal_insets() {
        let viewport = Size::new(400.0, 300.0);
        let containing = Rect::new(0.0, 100.0, 400.0, 500.0);
        let normal = Rect::new(20.0, 150.0, 100.0, 60.0);
        let insets = StickyInsets {
            top: Some(40.0),
            right: None,
            bottom: None,
            left: None,
        };
        // Before reaching the top inset threshold the box stays in flow.
        assert_eq!(
            compute_sticky_offset(normal, containing, insets, viewport, Point::new(0.0, 50.0)),
            Point::ZERO
        );
        // Once stuck it follows the scroll offset.
        assert_eq!(
            compute_sticky_offset(normal, containing, insets, viewport, Point::new(0.0, 200.0)),
            Point::new(0.0, 90.0)
        );
        // Containing block bottom (600) clamps the offset to 600 - 60 - 150.
        assert_eq!(
            compute_sticky_offset(normal, containing, insets, viewport, Point::new(0.0, 900.0)),
            Point::new(0.0, 390.0)
        );

        // Bottom/right sticky pull the box back into the sticky view rectangle
        // and clamp against the containing block's top/left edge.
        let bottom_right = StickyInsets {
            top: None,
            right: Some(10.0),
            bottom: Some(20.0),
            left: None,
        };
        let far = Rect::new(350.0, 500.0, 100.0, 60.0);
        assert_eq!(
            compute_sticky_offset(
                far,
                Rect::new(0.0, 100.0, 400.0, 500.0),
                bottom_right,
                viewport,
                Point::new(0.0, 0.0)
            ),
            Point::new(-60.0, -280.0)
        );

        // When both opposite insets are present, top wins over bottom and
        // left wins over right.
        let both = StickyInsets {
            top: Some(40.0),
            right: Some(10.0),
            bottom: Some(20.0),
            left: Some(30.0),
        };
        assert_eq!(
            compute_sticky_offset(normal, containing, both, viewport, Point::new(0.0, 200.0)),
            Point::new(10.0, 90.0)
        );
    }

    #[test]
    fn serde_roundtrip() {
        let mut list = DisplayList::new();
        let mut style = TextStyle::default();
        style.decoration = crate::TextDecorations::UNDERLINE | crate::TextDecorations::LINE_THROUGH;
        list.push(DisplayItem::DrawText {
            origin: Point::new(4.0, 12.0),
            text: Arc::from("hello"),
            style: Arc::new(style),
        });
        list.push(DisplayItem::DrawFrame {
            node: NodeId(7),
            content_rect: Rect::new(1.0, 2.0, 3.0, 4.0),
        });
        list.push(DisplayItem::PushViewport {
            viewport: Size::new(100.0, 50.0),
            scroll: Point::new(5.0, 6.0),
        });
        list.push(DisplayItem::PopViewport);
        let mut sub = DisplayList::new();
        sub.push(DisplayItem::FillRect {
            rect: Rect::new(7.0, 8.0, 9.0, 10.0),
            color: Color::WHITE,
            border_radius: BorderRadii::ZERO,
        });
        list.push(DisplayItem::SubList(Arc::new(sub)));
        let json = serde_json::to_string(&list).unwrap();
        let back: DisplayList = serde_json::from_str(&json).unwrap();
        assert_eq!(list, back);
    }
}
