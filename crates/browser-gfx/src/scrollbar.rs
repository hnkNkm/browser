//! Scrollbar geometry helpers shared by layout, paint and rasterization.
//!
//! Scrollbars are overlay UI: they never change layout geometry. Thickness and
//! minimum thumb length are fixed CSS pixels (scaled by zoom/device scale via
//! the normal display-list transform), and thumb length/offset are proportional
//! to the scrollport/content ratio and current scroll offset.

use browser_common::{Color, Point, Rect, Size};
use serde::{Deserialize, Serialize};

/// Scrollbar thickness in unzoomed CSS pixels.
pub const SCROLLBAR_THICKNESS: f32 = 10.0;
/// Minimum thumb length along the track in unzoomed CSS pixels.
pub const SCROLLBAR_MIN_THUMB: f32 = 20.0;
/// Translucent neutral track color visible on light and dark pages.
pub const SCROLLBAR_TRACK_COLOR: Color = Color::rgba(128, 128, 128, 80);
/// Translucent neutral thumb color visible on light and dark pages.
pub const SCROLLBAR_THUMB_COLOR: Color = Color::rgba(110, 110, 110, 200);

/// Scrollbar orientation.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScrollbarAxis {
    /// Vertical scrollbar (right edge, scrolls `y`).
    Vertical,
    /// Horizontal scrollbar (bottom edge, scrolls `x`).
    Horizontal,
}

impl ScrollbarAxis {
    /// Track length along this axis.
    pub fn track_len(self, track: Rect) -> f32 {
        match self {
            Self::Vertical => track.height,
            Self::Horizontal => track.width,
        }
    }

    /// Scrollport length along this axis.
    pub fn port_len(self, port: Size) -> f32 {
        match self {
            Self::Vertical => port.height,
            Self::Horizontal => port.width,
        }
    }

    /// Coordinate of `point` along this axis.
    pub fn axis_coord(self, point: Point) -> f32 {
        match self {
            Self::Vertical => point.y,
            Self::Horizontal => point.x,
        }
    }

    /// Start coordinate of `rect` along this axis.
    pub fn rect_start(self, rect: Rect) -> f32 {
        match self {
            Self::Vertical => rect.y,
            Self::Horizontal => rect.x,
        }
    }

    /// Scroll offset component for this axis.
    pub fn scroll_component(self, scroll: Point) -> f32 {
        match self {
            Self::Vertical => scroll.y,
            Self::Horizontal => scroll.x,
        }
    }

    /// Return `scroll` with this axis component replaced by `value`.
    pub fn with_scroll_component(self, scroll: Point, value: f32) -> Point {
        match self {
            Self::Vertical => Point::new(scroll.x, value),
            Self::Horizontal => Point::new(value, scroll.y),
        }
    }
}

/// Compute `(thumb_len, thumb_offset)` along a track.
///
/// When `max_scroll <= 0` the thumb fills the track (used by
/// `overflow: scroll` containers with no overflow). The thumb length is
/// proportional to `port / (port + max_scroll)` and clamped to
/// [`SCROLLBAR_MIN_THUMB`] (or the full track when the track is shorter). The
/// offset is proportional to `scroll / max_scroll` over the remaining travel.
pub fn thumb_metrics(track_len: f32, port: f32, max_scroll: f32, scroll: f32) -> (f32, f32) {
    let track_len = if track_len.is_finite() {
        track_len.max(0.0)
    } else {
        0.0
    };
    if track_len <= 0.0 {
        return (0.0, 0.0);
    }
    let port = if port.is_finite() { port.max(0.0) } else { 0.0 };
    let max_scroll = if max_scroll.is_finite() {
        max_scroll.max(0.0)
    } else {
        0.0
    };
    if max_scroll <= 0.0 || port <= 0.0 {
        return (track_len, 0.0);
    }
    let content = port + max_scroll;
    let ratio = if content > 0.0 {
        (port / content).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let min_thumb = SCROLLBAR_MIN_THUMB.min(track_len);
    let thumb_len = (track_len * ratio).clamp(min_thumb, track_len);
    let travel = (track_len - thumb_len).max(0.0);
    let scroll = if scroll.is_finite() {
        scroll.clamp(0.0, max_scroll)
    } else {
        0.0
    };
    let offset = if travel > 0.0 {
        (scroll / max_scroll) * travel
    } else {
        0.0
    };
    (thumb_len, offset.clamp(0.0, travel))
}

/// Resolve the thumb rectangle inside `track`.
pub fn thumb_rect(
    track: Rect,
    axis: ScrollbarAxis,
    port: f32,
    max_scroll: f32,
    scroll: f32,
) -> Rect {
    match axis {
        ScrollbarAxis::Vertical => {
            let (len, offset) = thumb_metrics(track.height, port, max_scroll, scroll);
            Rect::new(track.x, track.y + offset, track.width, len)
        }
        ScrollbarAxis::Horizontal => {
            let (len, offset) = thumb_metrics(track.width, port, max_scroll, scroll);
            Rect::new(track.x + offset, track.y, len, track.height)
        }
    }
}

/// Track rectangles inside `padding` for the requested visible axes.
///
/// Vertical scrollbars occupy the right edge and horizontal scrollbars the
/// bottom edge. When both axes are visible their tracks stop short of the
/// opposite scrollbar so the corner is not painted twice.
pub fn scrollbar_tracks(
    padding: Rect,
    vertical: bool,
    horizontal: bool,
) -> (Option<Rect>, Option<Rect>) {
    let width = if padding.width.is_finite() {
        padding.width.max(0.0)
    } else {
        0.0
    };
    let height = if padding.height.is_finite() {
        padding.height.max(0.0)
    } else {
        0.0
    };
    if width <= 0.0 || height <= 0.0 {
        return (None, None);
    }
    let thickness_v = SCROLLBAR_THICKNESS.min(width * 0.5);
    let thickness_h = SCROLLBAR_THICKNESS.min(height * 0.5);
    let vertical_track = if vertical && thickness_v > 0.0 {
        let len = height - if horizontal { thickness_h } else { 0.0 };
        (len > 0.0).then(|| Rect::new(padding.right() - thickness_v, padding.y, thickness_v, len))
    } else {
        None
    };
    let horizontal_track = if horizontal && thickness_h > 0.0 {
        let len = width - if vertical { thickness_v } else { 0.0 };
        (len > 0.0).then(|| Rect::new(padding.x, padding.bottom() - thickness_h, len, thickness_h))
    } else {
        None
    };
    (vertical_track, horizontal_track)
}

/// Track rectangles for a viewport-anchored (root/child page) scrollbar.
pub fn viewport_scrollbar_tracks(
    viewport: Size,
    vertical: bool,
    horizontal: bool,
) -> (Option<Rect>, Option<Rect>) {
    scrollbar_tracks(
        Rect::new(0.0, 0.0, viewport.width, viewport.height),
        vertical,
        horizontal,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn thumb_metrics_proportional_and_min_clamped() {
        // 100px track, 100px port, 300px max: content 400 -> 25px thumb.
        let (len, offset) = thumb_metrics(100.0, 100.0, 300.0, 0.0);
        assert!((len - 25.0).abs() < 0.01);
        assert_eq!(offset, 0.0);
        let (_, offset) = thumb_metrics(100.0, 100.0, 300.0, 150.0);
        assert!((offset - 37.5).abs() < 0.01);
        // Tiny ratio clamps to the minimum thumb length.
        let (len, _) = thumb_metrics(100.0, 10.0, 10_000.0, 0.0);
        assert!((len - SCROLLBAR_MIN_THUMB).abs() < 0.01);
        // No overflow fills the track.
        let (len, offset) = thumb_metrics(100.0, 100.0, 0.0, 0.0);
        assert_eq!((len, offset), (100.0, 0.0));
    }

    #[test]
    fn tracks_trim_corner_and_place_at_edges() {
        let pad = Rect::new(10.0, 20.0, 200.0, 100.0);
        let (v, h) = scrollbar_tracks(pad, true, true);
        let v = v.unwrap();
        let h = h.unwrap();
        assert!((v.right() - 210.0).abs() < 0.01);
        assert!((v.width - SCROLLBAR_THICKNESS).abs() < 0.01);
        assert!((v.height - (100.0 - SCROLLBAR_THICKNESS)).abs() < 0.01);
        assert!((h.bottom() - 120.0).abs() < 0.01);
        assert!((h.height - SCROLLBAR_THICKNESS).abs() < 0.01);
        assert!((h.width - (200.0 - SCROLLBAR_THICKNESS)).abs() < 0.01);
        let (v_only, h_only) = scrollbar_tracks(pad, true, false);
        assert!((v_only.unwrap().height - 100.0).abs() < 0.01);
        assert!(h_only.is_none());
    }
}
