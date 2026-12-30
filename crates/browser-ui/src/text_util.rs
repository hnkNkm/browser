//! Unicode-safe text helpers for the widget layer.

use browser_common::Rect;
use browser_gfx::{DisplayItem, DisplayList, TextEngine, TextMetrics, TextStyle};

/// Font family list used across chrome widgets.
pub const UI_FONTS: &[&str] = &["sans-serif"];

/// Build a chrome text style.
pub fn ui_text_style(size: f32, weight: u16, color: browser_common::Color) -> TextStyle {
    TextStyle {
        font_family: UI_FONTS.iter().map(|s| (*s).to_string()).collect(),
        font_size: size,
        font_weight: weight,
        italic: false,
        color,
        letter_spacing: 0.0,
        decoration: browser_gfx::TextDecorations::empty(),
    }
}

/// Safe floating-point clamp that never panics when bounds are inverted.
pub fn clamp_f32(value: f32, lo: f32, hi: f32) -> f32 {
    if !value.is_finite() {
        return lo;
    }
    if hi < lo { lo } else { value.max(lo).min(hi) }
}

/// Clamp a rectangle dimension to non-negative finite values.
pub fn sanitize_rect(rect: Rect) -> Rect {
    Rect::new(
        if rect.x.is_finite() { rect.x } else { 0.0 },
        if rect.y.is_finite() { rect.y } else { 0.0 },
        if rect.width.is_finite() {
            rect.width.max(0.0)
        } else {
            0.0
        },
        if rect.height.is_finite() {
            rect.height.max(0.0)
        } else {
            0.0
        },
    )
}

/// Measure text with a safe empty-string short circuit.
pub fn measure_text(engine: &mut TextEngine, text: &str, style: &TextStyle) -> TextMetrics {
    if text.is_empty() {
        TextMetrics::ZERO
    } else {
        engine.measure(text, style)
    }
}

/// Truncate `text` with an ellipsis so that it fits in `max_width`.
///
/// Returns `None` when the text is empty, `max_width` is non-positive, or even
/// the ellipsis itself does not fit.
pub fn fit_text(
    engine: &mut TextEngine,
    text: &str,
    style: &TextStyle,
    max_width: f32,
) -> Option<(String, f32)> {
    if text.is_empty() || !max_width.is_finite() || max_width <= 0.0 {
        return None;
    }
    let full = engine.measure(text, style).width;
    if full <= max_width {
        return Some((text.to_string(), full));
    }
    const ELLIPSIS: &str = "…";
    let ellipsis_w = engine.measure(ELLIPSIS, style).width;
    if ellipsis_w > max_width {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let prefix: String = chars[..mid].iter().collect();
        let w = engine.measure(&prefix, style).width + ellipsis_w;
        if w <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let prefix: String = chars[..lo].iter().collect();
    let out = format!("{prefix}{ELLIPSIS}");
    let w = engine.measure(&out, style).width;
    Some((out, w))
}

/// Draw truncated text vertically centered inside `rect` starting at `x`.
///
/// Returns the drawn width, or `0.0` when nothing fit.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_fitted(
    list: &mut DisplayList,
    engine: &mut TextEngine,
    text: &str,
    style: &TextStyle,
    x: f32,
    rect_y: f32,
    rect_height: f32,
    max_width: f32,
) -> f32 {
    let Some((fitted, width)) = fit_text(engine, text, style, max_width) else {
        return 0.0;
    };
    draw_text_at(list, engine, &fitted, style, x, rect_y, rect_height, None);
    width
}

/// Draw text vertically centered in a row starting at `x`, using precomputed
/// metrics when supplied.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_at(
    list: &mut DisplayList,
    engine: &mut TextEngine,
    text: &str,
    style: &TextStyle,
    x: f32,
    row_y: f32,
    row_height: f32,
    metrics: Option<TextMetrics>,
) {
    if text.is_empty() || !row_height.is_finite() || row_height <= 0.0 {
        return;
    }
    let m = match metrics {
        Some(m) if m.height > 0.0 => m,
        _ => {
            // Use a shared reference string so text and IME preedit drawn with
            // the same style share one baseline even when font fallback differs.
            let reference = engine.measure("Ag", style);
            if reference.height > 0.0 {
                reference
            } else {
                TextMetrics {
                    width: 0.0,
                    height: style.font_size * 1.2,
                    ascent: style.font_size * 0.96,
                    descent: style.font_size * 0.24,
                }
            }
        }
    };
    let baseline = row_y + (row_height - m.height) * 0.5 + m.ascent;
    list.push(DisplayItem::DrawText {
        origin: browser_common::Point::new(x, baseline),
        text: std::sync::Arc::from(text),
        style: std::sync::Arc::new(style.clone()),
    });
}

/// Byte offset for a char index in `s`, clamped to the end.
pub fn char_to_byte(s: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    s.char_indices()
        .nth(char_idx)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len())
}

/// Prefix of `s` containing the first `char_idx` characters.
pub fn char_prefix(s: &str, char_idx: usize) -> &str {
    let byte = char_to_byte(s, char_idx);
    s.get(..byte).unwrap_or("")
}

/// Push a clip rectangle.
pub fn push_clip(list: &mut DisplayList, rect: Rect) {
    list.push(DisplayItem::PushClip {
        rect,
        border_radius: browser_common::BorderRadii::ZERO,
    });
}

/// Pop the most recent clip rectangle.
pub fn pop_clip(list: &mut DisplayList) {
    list.push(DisplayItem::PopClip);
}
