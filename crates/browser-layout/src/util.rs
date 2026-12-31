//! Shared helpers for length resolution, margin collapsing and style mapping.

use std::borrow::Cow;
use std::sync::Arc;

use browser_common::{Affine2D, Color, EdgeSizes, Rect};
use browser_css::{
    BorderStyle, BoxModelStyle, BoxSizing, ComputedStyle, Display, EdgeLengths, LengthValue,
    LineHeight, Overflow, Position, TextAlign, TransformFunction, WhiteSpace,
};
use browser_gfx::{TextDecorations, TextStyle};

/// Sanitize a finite non-negative length.
#[inline]
pub(crate) fn non_negative(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Sanitize any finite number to zero when invalid.
#[inline]
pub(crate) fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Resolve a `LengthValue` against a containing block size.
pub(crate) fn resolve_len(value: &LengthValue, ctx: f32) -> Option<f32> {
    let v = value.resolve_px(ctx)?;
    if v.is_finite() { Some(v) } else { None }
}

/// Resolve a length, treating `auto`/keywords as zero.
pub(crate) fn resolve_or_zero(value: &LengthValue, ctx: f32) -> f32 {
    resolve_len(value, ctx).unwrap_or(0.0)
}

/// Resolve one edge of lengths against the containing block width.
pub(crate) fn edge_px(value: &LengthValue, cb_width: f32) -> f32 {
    resolve_or_zero(value, cb_width)
}

/// Resolve an `EdgeLengths` into physical px.
pub(crate) fn edges_px(edges: &EdgeLengths, cb_width: f32) -> EdgeSizes {
    EdgeSizes::new(
        edge_px(&edges.top, cb_width),
        edge_px(&edges.right, cb_width),
        edge_px(&edges.bottom, cb_width),
        edge_px(&edges.left, cb_width),
    )
}

/// True when a margin edge is `auto`.
pub(crate) fn is_auto(value: &LengthValue) -> bool {
    matches!(value, LengthValue::Auto)
}

/// Resolve used border widths (already zeroed for style none by CSS, but be defensive).
pub(crate) fn used_border(style: &ComputedStyle) -> EdgeSizes {
    let bw = style.border_width();
    let bs = style.border_style();
    let edge = |w: f32, s: BorderStyle| -> f32 {
        if matches!(s, BorderStyle::None | BorderStyle::Hidden) || !w.is_finite() || w < 0.0 {
            0.0
        } else {
            w
        }
    };
    EdgeSizes::new(
        edge(bw.top, bs.top),
        edge(bw.right, bs.right),
        edge(bw.bottom, bs.bottom),
        edge(bw.left, bs.left),
    )
}

/// Collapse two vertical margins per CSS 2.1 §8.3.1.
pub(crate) fn collapse_margins(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a <= 0.0 && b <= 0.0 {
        a.min(b)
    } else {
        a + b
    }
}

/// Resolve a box's CSS `transform` into a local-to-content matrix.
///
/// Returns `None` when the box has no transform functions. Translation
/// percentages resolve against the border box width/height; transforms rotate
/// and scale about `transform-origin` (default 50% 50%).
pub(crate) fn transform_matrix(style: &ComputedStyle, rect: Rect) -> Option<Affine2D> {
    if !style.has_transform() {
        return None;
    }
    let w = if rect.width.is_finite() {
        rect.width.max(0.0)
    } else {
        0.0
    };
    let h = if rect.height.is_finite() {
        rect.height.max(0.0)
    } else {
        0.0
    };
    let mut m = Affine2D::IDENTITY;
    if let Some((tx, ty)) = style.translate() {
        m = m * Affine2D::translate(resolve_or_zero(tx, w), resolve_or_zero(ty, h));
    }
    if let Some(rad) = style.rotate() {
        if !rad.is_finite() {
            return None;
        }
        m = m * Affine2D::rotate(rad);
    }
    if let Some((sx, sy)) = style.scale() {
        if !sx.is_finite() || !sy.is_finite() {
            return None;
        }
        m = m * Affine2D::scale(sx, sy);
    }
    for func in style.transform() {
        let fm = match func {
            TransformFunction::TranslateX(x) => Affine2D::translate(resolve_or_zero(x, w), 0.0),
            TransformFunction::TranslateY(y) => Affine2D::translate(0.0, resolve_or_zero(y, h)),
            TransformFunction::Translate(x, y) => {
                Affine2D::translate(resolve_or_zero(x, w), resolve_or_zero(y, h))
            }
            TransformFunction::Scale(sx, sy) => {
                if !sx.is_finite() || !sy.is_finite() {
                    return None;
                }
                Affine2D::scale(*sx, *sy)
            }
            TransformFunction::Rotate(rad) => {
                if !rad.is_finite() {
                    return None;
                }
                Affine2D::rotate(*rad)
            }
        };
        m = m * fm;
    }
    let origin = style.transform_origin();
    let ox = resolve_or_zero(&origin.x, w);
    let oy = resolve_or_zero(&origin.y, h);
    let cx = rect.x + ox;
    let cy = rect.y + oy;
    let out = Affine2D::translate(cx, cy) * m * Affine2D::translate(-cx, -cy);
    if [out.a, out.b, out.c, out.d, out.e, out.f]
        .iter()
        .all(|v| v.is_finite())
    {
        Some(out)
    } else {
        None
    }
}

/// Map a computed style to a graphics `TextStyle` (unzoomed CSS pixels).
pub(crate) fn gfx_text_style(style: &ComputedStyle) -> TextStyle {
    let inh = &style.inherited;
    let deco = inh.text_decoration;
    let mut decorations = TextDecorations::empty();
    if deco.underline {
        decorations |= TextDecorations::UNDERLINE;
    }
    if deco.line_through {
        decorations |= TextDecorations::LINE_THROUGH;
    }
    if deco.overline {
        decorations |= TextDecorations::OVERLINE;
    }
    TextStyle {
        font_family: inh.font_family.clone(),
        font_size: finite_or_zero(inh.font_size).max(0.01),
        font_weight: inh.font_weight,
        italic: !matches!(inh.font_style, browser_css::FontStyle::Normal),
        color: inh.color,
        letter_spacing: finite_or_zero(inh.letter_spacing),
        decoration: decorations,
    }
}

/// Resolve the used line height for a style.
pub(crate) fn line_height_px(style: &ComputedStyle) -> f32 {
    let font_size = non_negative(style.font_size());
    match style.line_height() {
        LineHeight::Normal => font_size * 1.2,
        LineHeight::Number(n) => {
            let n = if n.is_finite() && n > 0.0 { n } else { 1.2 };
            font_size * n
        }
        LineHeight::Px(v) => non_negative(v),
    }
}

/// Apply CSS `text-transform` to a string.
pub(crate) fn apply_text_transform<'a>(
    text: &'a str,
    transform: browser_css::TextTransform,
) -> Cow<'a, str> {
    use browser_css::TextTransform;
    match transform {
        TextTransform::None => Cow::Borrowed(text),
        TextTransform::Uppercase => Cow::Owned(text.to_uppercase()),
        TextTransform::Lowercase => Cow::Owned(text.to_lowercase()),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut start_of_word = true;
            for ch in text.chars() {
                if ch.is_whitespace() {
                    start_of_word = true;
                    out.push(ch);
                } else if start_of_word {
                    start_of_word = false;
                    for u in ch.to_uppercase() {
                        out.push(u);
                    }
                } else {
                    out.push(ch);
                }
            }
            Cow::Owned(out)
        }
    }
}

/// Block-level display values in normal flow (for anonymous block wrapping).
pub(crate) fn is_block_level_display(d: Display) -> bool {
    matches!(
        d,
        Display::Block
            | Display::ListItem
            | Display::FlowRoot
            | Display::Flex
            | Display::Grid
            | Display::Table
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumn
            | Display::TableColumnGroup
            | Display::TableCaption
    )
}

/// True for replaced image elements rendered from a decoded `ImageId`.
pub(crate) fn is_image_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("img")
        || tag.eq_ignore_ascii_case("svg")
        || tag.eq_ignore_ascii_case("canvas")
}

/// True for `<video>` / `<audio>` replaced media elements.
pub(crate) fn is_media_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("video") || tag.eq_ignore_ascii_case("audio")
}

/// True for frame elements laid out as replaced leaves.
pub(crate) fn is_frame_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("iframe") || tag.eq_ignore_ascii_case("frame")
}

/// True for `<frameset>` elements that partition their area into frame cells.
pub(crate) fn is_frameset_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("frameset")
}

/// True for out-of-flow positioned boxes.
pub(crate) fn is_out_of_flow(style: &ComputedStyle) -> bool {
    matches!(style.position(), Position::Absolute | Position::Fixed)
}

/// True when a box establishes a new block formatting context.
pub(crate) fn establishes_bfc(style: &ComputedStyle, display: Display) -> bool {
    let bm = &style.box_model;
    matches!(
        bm.overflow_x,
        Overflow::Hidden | Overflow::Scroll | Overflow::Auto | Overflow::Clip
    ) || matches!(
        bm.overflow_y,
        Overflow::Hidden | Overflow::Scroll | Overflow::Auto | Overflow::Clip
    ) || matches!(
        style.float(),
        browser_css::Float::Left | browser_css::Float::Right
    ) || matches!(style.position(), Position::Absolute | Position::Fixed)
        || matches!(
            display,
            Display::InlineBlock
                | Display::FlowRoot
                | Display::TableCell
                | Display::Flex
                | Display::Grid
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::Table
                | Display::InlineTable
        )
}

/// Creates an anonymous block style derived from an inherited style.
#[allow(clippy::field_reassign_with_default)]
pub(crate) fn anonymous_block_style(parent: &ComputedStyle) -> Arc<ComputedStyle> {
    let mut bm = BoxModelStyle::default();
    bm.display = Display::Block;
    bm.width = LengthValue::Auto;
    bm.height = LengthValue::Auto;
    bm.margin = EdgeLengths::zero();
    bm.padding = EdgeLengths::zero();
    bm.border_width = EdgeSizes::ZERO;
    bm.background_color = Color::TRANSPARENT;
    bm.position = Position::Static;
    bm.float = browser_css::Float::None;
    bm.clear = browser_css::Clear::None;
    bm.box_sizing = BoxSizing::ContentBox;
    bm.overflow_x = Overflow::Visible;
    bm.overflow_y = Overflow::Visible;
    bm.opacity = 1.0;
    Arc::new(ComputedStyle {
        inherited: Arc::clone(&parent.inherited),
        box_model: Arc::new(bm),
        flex: ComputedStyle::default_flex(),
        grid: ComputedStyle::default_grid(),
        pseudo: None,
    })
}

/// Helper for text-align direction.
pub(crate) fn effective_text_align(align: TextAlign) -> TextAlign {
    match align {
        TextAlign::Start => TextAlign::Left,
        TextAlign::End => TextAlign::Right,
        other => other,
    }
}

/// Whether a whitespace mode preserves whitespace sequences.
pub(crate) fn preserves_whitespace(ws: WhiteSpace) -> bool {
    matches!(
        ws,
        WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
    )
}

/// Whether a whitespace mode preserves newlines.
pub(crate) fn preserves_newlines(ws: WhiteSpace) -> bool {
    matches!(
        ws,
        WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine
    )
}
