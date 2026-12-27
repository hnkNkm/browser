//! Frameset grid layout and `<frame>` cell geometry.
//!
//! Implements the lightweight frameset approximation from ADR-0007 §2.3:
//! `rows`/`cols` tracks support absolute lengths (bare numbers and optional
//! `px` suffix), percentages and weighted stars; direct `frame`/`frameset`
//! children are assigned row-major to cells; the frameset border/framespacing
//! attributes reserve separator lines between tracks; and `frame` content
//! boxes are the assigned cell minus border/padding.
//!
//! Track sizing follows Blink's `FrameSetLayoutAlgorithm::LayoutAxis`: bare
//! numeric tokens are absolute lengths in the HTML dimension list, but
//! leftover space is redistributed proportionally over fixed tracks when no
//! percentage/star track consumes it. Consequently legacy all-bare lists such
//! as `cols="18,82"` render as 18% / 82%, while mixed lists such as
//! `cols="100, 50%, *"` keep 100 as a fixed 100px track, matching Chrome.

use std::sync::Arc;

use browser_common::{Color, EdgeSizes, NodeId, Rect};
use browser_css::{BorderStyle, ComputedStyle, EdgeColors, EdgeStyles};
use browser_dom::DomTree;

use crate::boxtree::{BoxId, BoxKind};
use crate::state::LayoutState;
use crate::util::{edges_px, is_frame_tag, is_frameset_tag, used_border};

/// Upper bound on tracks parsed from one `rows`/`cols` attribute.
const MAX_TRACKS: usize = 256;
/// Upper bound on frameset nesting depth handled by this layout pass.
const MAX_FRAMESET_DEPTH: u32 = 32;
/// Upper bound on frameset border/framespacing attribute values (CSS px).
const MAX_FRAMESET_SPACING: f32 = 64.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum TrackSize {
    Px(f32),
    Percent(f32),
    Star(f32),
}

impl<'a> LayoutState<'a> {
    /// Lay out a root frameset filling `border_box` (usually the layout
    /// viewport in unzoomed CSS pixels).
    pub(crate) fn layout_frameset(&mut self, id: BoxId, border_box: Rect) {
        self.layout_frameset_depth(id, border_box, 0);
    }

    fn layout_frameset_depth(&mut self, id: BoxId, border_box: Rect, fs_depth: u32) {
        if fs_depth > MAX_FRAMESET_DEPTH || self.depth >= 1024 {
            return;
        }
        let Some(b) = self.boxes.get(id as usize) else {
            return;
        };
        if b.laid_out || b.kind != BoxKind::Element {
            return;
        }
        if !b.tag.as_deref().is_some_and(is_frameset_tag) {
            return;
        }
        self.boxes[id as usize].laid_out = true;
        self.depth += 1;

        let rect = sanitize_rect(border_box);
        let style = self.style(id);
        let mut padding = edges_px(style.padding(), rect.width);
        let mut border = used_border(&style);
        sanitize_edges(&mut padding);
        sanitize_edges(&mut border);
        let content = rect.inset(EdgeSizes::new(
            border.top + padding.top,
            border.right + padding.right,
            border.bottom + padding.bottom,
            border.left + padding.left,
        ));
        {
            let b = &mut self.boxes[id as usize];
            b.rect = rect;
            b.padding = padding;
            b.border = border;
            b.margin = EdgeSizes::ZERO;
            b.content_width = content.width;
            b.content_height = content.height;
            b.baseline = rect.height;
            b.bfc_root = true;
        }

        let node = self.boxes[id as usize].node;
        let rows_attr = self.dom.get_attribute(node, "rows").map(str::to_string);
        let cols_attr = self.dom.get_attribute(node, "cols").map(str::to_string);
        let rows_spec = parse_tracks(rows_attr.as_deref());
        let cols_spec = parse_tracks(cols_attr.as_deref());
        let (row_specs, col_specs) = match (rows_spec, cols_spec) {
            (Some(rows), Some(cols)) => (rows, cols),
            (Some(rows), None) => (rows, vec![TrackSize::Star(1.0)]),
            (None, Some(cols)) => (vec![TrackSize::Star(1.0)], cols),
            (None, None) => (vec![TrackSize::Star(1.0)], vec![TrackSize::Star(1.0)]),
        };
        let nrows = row_specs.len().max(1);
        let ncols = col_specs.len().max(1);
        let border_px = frameset_border_px(self.dom, node);
        let spacing = (border_px + frameset_framespacing(self.dom, node)).min(MAX_FRAMESET_SPACING);
        let gap_x = if ncols > 1 { spacing } else { 0.0 };
        let gap_y = if nrows > 1 { spacing } else { 0.0 };
        let avail_w = (content.width - gap_x * (ncols.saturating_sub(1) as f32)).max(0.0);
        let avail_h = (content.height - gap_y * (nrows.saturating_sub(1) as f32)).max(0.0);
        let col_lengths = resolve_tracks(&col_specs, avail_w);
        let row_lengths = resolve_tracks(&row_specs, avail_h);
        let col_offsets = track_offsets(&col_lengths);
        let row_offsets = track_offsets(&row_lengths);

        let children = self.children(id);
        let max_cells = nrows.saturating_mul(ncols);
        let mut cell_index = 0usize;
        for child in children {
            if cell_index >= max_cells {
                break;
            }
            let Some(tag) = self.boxes.get(child as usize).and_then(|b| {
                (b.kind == BoxKind::Element)
                    .then_some(b.tag.as_deref())
                    .flatten()
            }) else {
                continue;
            };
            let is_nested_frameset = is_frameset_tag(tag);
            let is_frame = is_frame_tag(tag);
            if !is_nested_frameset && !is_frame {
                continue;
            }
            let row = cell_index / ncols;
            let col = cell_index % ncols;
            cell_index += 1;
            let x = content.x + col_offsets.get(col).copied().unwrap_or(0.0) + gap_x * col as f32;
            let y = content.y + row_offsets.get(row).copied().unwrap_or(0.0) + gap_y * row as f32;
            let width = col_lengths.get(col).copied().unwrap_or(0.0);
            let height = row_lengths.get(row).copied().unwrap_or(0.0);
            let cell = Rect::new(x, y, width, height);
            if is_nested_frameset {
                self.layout_frameset_depth(child, cell, fs_depth + 1);
            } else {
                self.layout_frame_box(child, cell, border_px);
            }
        }

        self.depth = self.depth.saturating_sub(1);
    }

    /// Lay out a `<frame>` inside an assigned frameset cell border box.
    fn layout_frame_box(&mut self, id: BoxId, cell: Rect, frameset_border: f32) {
        if self.depth >= 1024 {
            return;
        }
        let Some(b) = self.boxes.get(id as usize) else {
            return;
        };
        if b.laid_out || b.kind != BoxKind::Element {
            return;
        }
        self.boxes[id as usize].laid_out = true;
        self.depth += 1;

        let cell = sanitize_rect(cell);
        let node = self.boxes[id as usize].node;
        let style = self.style(id);
        let mut padding = edges_px(style.padding(), cell.width);
        let mut border = used_border(&style);
        let style_has_border =
            border.top > 0.0 || border.right > 0.0 || border.bottom > 0.0 || border.left > 0.0;
        if !style_has_border {
            let show_border = frameset_border > 0.0 && frame_frameborder_enabled(self.dom, node);
            if show_border {
                border = EdgeSizes::uniform(1.0);
                // Keep the synthesized presentational frame border visible
                // to paint/hit-testing by mirroring it into the box style.
                let mut bm = (*style.box_model).clone();
                bm.border_width = border;
                bm.border_style = EdgeStyles {
                    top: BorderStyle::Solid,
                    right: BorderStyle::Solid,
                    bottom: BorderStyle::Solid,
                    left: BorderStyle::Solid,
                };
                bm.border_color = EdgeColors::uniform(Color::rgb(0x76, 0x76, 0x76));
                let updated = Arc::new(ComputedStyle {
                    inherited: Arc::clone(&style.inherited),
                    box_model: Arc::new(bm),
                    flex: Arc::clone(&style.flex),
                    grid: Arc::clone(&style.grid),
                    pseudo: style.pseudo,
                });
                self.boxes[id as usize].style = updated;
            }
        }
        sanitize_edges(&mut padding);
        sanitize_edges(&mut border);
        let content = cell.inset(EdgeSizes::new(
            border.top + padding.top,
            border.right + padding.right,
            border.bottom + padding.bottom,
            border.left + padding.left,
        ));
        let b = &mut self.boxes[id as usize];
        b.rect = cell;
        b.border = border;
        b.padding = padding;
        b.margin = EdgeSizes::ZERO;
        b.content_width = content.width;
        b.content_height = content.height;
        b.baseline = cell.height;
        b.bfc_root = true;

        self.depth = self.depth.saturating_sub(1);
    }
}

fn sanitize_rect(rect: Rect) -> Rect {
    let x = if rect.x.is_finite() { rect.x } else { 0.0 };
    let y = if rect.y.is_finite() { rect.y } else { 0.0 };
    let width = if rect.width.is_finite() {
        rect.width.max(0.0)
    } else {
        0.0
    };
    let height = if rect.height.is_finite() {
        rect.height.max(0.0)
    } else {
        0.0
    };
    Rect::new(x, y, width, height)
}

fn sanitize_edges(edges: &mut EdgeSizes) {
    for edge in [
        &mut edges.top,
        &mut edges.right,
        &mut edges.bottom,
        &mut edges.left,
    ] {
        if !edge.is_finite() || *edge < 0.0 {
            *edge = 0.0;
        }
    }
}

/// Parse a `rows`/`cols` dimension list following Blink's
/// `ParseListOfDimensions`: bare numbers and `<number>px` are absolute
/// lengths, `N%` is a percentage, and `*`/`N*` are relative weights.
/// `resolve_tracks` then redistributes leftover space over fixed tracks
/// proportionally, which is what makes all-bare lists like `18,82` behave as
/// 18% / 82% in Chrome while keeping mixed lists like `100, 50%, *` fixed.
fn parse_tracks(raw: Option<&str>) -> Option<Vec<TrackSize>> {
    let raw = raw?;
    let mut tracks = Vec::new();
    for token in raw.split(',') {
        if tracks.len() >= MAX_TRACKS {
            break;
        }
        let token = token.trim();
        if token.is_empty() {
            tracks.push(TrackSize::Star(1.0));
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if let Some(prefix) = lower.strip_suffix('*') {
            let weight = prefix
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(1.0);
            tracks.push(TrackSize::Star(weight));
        } else if let Some(prefix) = lower.strip_suffix('%') {
            let pct = prefix
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|p| p.is_finite())
                .map(|p| p.max(0.0));
            match pct {
                Some(p) => tracks.push(TrackSize::Percent(p)),
                None => tracks.push(TrackSize::Star(1.0)),
            }
        } else {
            let numeric = lower.strip_suffix("px").unwrap_or(&lower).trim();
            let px = numeric
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0);
            match px {
                Some(v) => tracks.push(TrackSize::Px(v)),
                None => tracks.push(TrackSize::Star(1.0)),
            }
        }
    }
    if tracks.is_empty() {
        tracks.push(TrackSize::Star(1.0));
    }
    Some(tracks)
}

fn resolve_tracks(tracks: &[TrackSize], available: f32) -> Vec<f32> {
    let available = if available.is_finite() {
        available.max(0.0)
    } else {
        0.0
    };
    let n = tracks.len();
    if n == 0 {
        return Vec::new();
    }
    let mut lengths = vec![0.0f32; n];
    let mut fixed_indices: Vec<usize> = Vec::new();
    let mut percent_indices: Vec<usize> = Vec::new();
    let mut relative_indices: Vec<usize> = Vec::new();
    let mut total_fixed = 0.0f32;
    let mut total_percent = 0.0f32;
    let mut total_relative = 0.0f32;
    for (i, track) in tracks.iter().enumerate() {
        match *track {
            TrackSize::Px(v) => {
                let v = if v.is_finite() { v.max(0.0) } else { 0.0 };
                lengths[i] = v;
                total_fixed += v;
                fixed_indices.push(i);
            }
            TrackSize::Percent(p) => {
                let v = if p.is_finite() {
                    p.max(0.0) * available / 100.0
                } else {
                    0.0
                };
                lengths[i] = v;
                total_percent += v;
                percent_indices.push(i);
            }
            TrackSize::Star(w) => {
                let w = track_weight(w);
                total_relative += w;
                relative_indices.push(i);
            }
        }
    }

    let mut remaining = available;
    // Fixed tracks have first priority; shrink them proportionally if needed.
    if total_fixed > remaining {
        let remaining_fixed = remaining;
        for &i in &fixed_indices {
            let size = (lengths[i] * remaining_fixed / total_fixed).max(0.0);
            lengths[i] = size;
            remaining = (remaining - size).max(0.0);
        }
    } else {
        remaining -= total_fixed;
    }
    // Percentage tracks have second priority; percentages are relative to the
    // total percentage (matching Blink), shrinking proportionally if needed.
    if total_percent > remaining {
        let remaining_percent = remaining;
        for &i in &percent_indices {
            let size = (lengths[i] * remaining_percent / total_percent).max(0.0);
            lengths[i] = size;
            remaining = (remaining - size).max(0.0);
        }
    } else {
        remaining -= total_percent;
    }
    // Weighted stars consume whatever space remains.
    if !relative_indices.is_empty() {
        let remaining_relative = remaining;
        let mut last_relative = 0usize;
        for &i in &relative_indices {
            let weight = match tracks[i] {
                TrackSize::Star(w) => track_weight(w),
                _ => 1.0,
            };
            let size = (weight * remaining_relative / total_relative).max(0.0);
            lengths[i] = size;
            remaining = (remaining - size).max(0.0);
            last_relative = i;
        }
        if remaining > 0.0 {
            lengths[last_relative] += remaining;
            remaining = 0.0;
        }
    }
    // Blink distributes any leftover space proportionally over percentage
    // tracks first, then fixed tracks. This makes all-bare lists such as
    // `18,82` grow to 18% / 82% of the available length.
    if remaining > 0.0 {
        if !percent_indices.is_empty() && total_percent > 0.0 {
            let remaining_percent = remaining;
            for &i in &percent_indices {
                let change = lengths[i] * remaining_percent / total_percent;
                lengths[i] += change;
                remaining = (remaining - change).max(0.0);
            }
        } else if total_fixed > 0.0 {
            let remaining_fixed = remaining;
            for &i in &fixed_indices {
                let change = lengths[i] * remaining_fixed / total_fixed;
                lengths[i] += change;
                remaining = (remaining - change).max(0.0);
            }
        }
    }
    // Spread any final remainder equally over percentage or fixed tracks.
    if remaining > 0.0 && !percent_indices.is_empty() {
        let share = remaining / percent_indices.len() as f32;
        for &i in &percent_indices {
            lengths[i] += share;
        }
        remaining = 0.0;
    } else if remaining > 0.0 && !fixed_indices.is_empty() {
        let share = remaining / fixed_indices.len() as f32;
        for &i in &fixed_indices {
            lengths[i] += share;
        }
        remaining = 0.0;
    }
    if remaining > 0.0 {
        lengths[n - 1] += remaining;
    }
    for len in &mut lengths {
        if !len.is_finite() || *len < 0.0 {
            *len = 0.0;
        }
    }
    lengths
}

fn track_weight(w: f32) -> f32 {
    if w.is_finite() && w > 0.0 { w } else { 1.0 }
}

fn track_offsets(lengths: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(lengths.len().saturating_add(1));
    let mut acc = 0.0f32;
    out.push(0.0);
    for &len in lengths {
        acc += len;
        out.push(acc);
    }
    out
}

fn parse_spacing_attr(raw: Option<&str>) -> Option<f32> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let numeric = lower.strip_suffix("px").unwrap_or(&lower).trim();
    let value = numeric.parse::<f32>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(value.clamp(0.0, MAX_FRAMESET_SPACING))
}

fn frameset_border_px(dom: &DomTree, node: NodeId) -> f32 {
    let mut border = 1.0f32;
    let border_attr = dom.get_attribute(node, "border");
    if let Some(v) = parse_spacing_attr(border_attr) {
        border = v;
    }
    if let Some(fb) = dom.get_attribute(node, "frameborder") {
        let fb = fb.trim().to_ascii_lowercase();
        if fb == "0" || fb == "no" {
            border = 0.0;
        } else if (fb == "1" || fb == "yes") && border_attr.is_none() {
            border = 1.0;
        }
    }
    border
}

fn frameset_framespacing(dom: &DomTree, node: NodeId) -> f32 {
    parse_spacing_attr(dom.get_attribute(node, "framespacing")).unwrap_or(0.0)
}

fn frame_frameborder_enabled(dom: &DomTree, node: NodeId) -> bool {
    match dom.get_attribute(node, "frameborder") {
        Some(value) => {
            let value = value.trim().to_ascii_lowercase();
            value != "0" && value != "no"
        }
        None => true,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parses_px_percent_star_and_invalid_tracks() {
        let tracks = parse_tracks(Some("100, 50%, 2*, *, , bogus")).unwrap();
        assert_eq!(
            tracks,
            vec![
                TrackSize::Px(100.0),
                TrackSize::Percent(50.0),
                TrackSize::Star(2.0),
                TrackSize::Star(1.0),
                TrackSize::Star(1.0),
                TrackSize::Star(1.0),
            ]
        );
        assert_eq_none(parse_tracks(None));
    }

    fn assert_eq_none(v: Option<Vec<TrackSize>>) {
        assert!(v.is_none());
    }

    fn approx_slice(actual: &[f32], expected: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        for (a, e) in actual.iter().zip(expected) {
            assert!((a - e).abs() < 0.6, "expected {expected:?}, got {actual:?}");
        }
    }

    #[test]
    fn bare_numeric_tracks_fill_proportionally_like_chrome() {
        // Chrome parses bare numbers as absolute lengths, then distributes
        // leftover space proportionally over fixed tracks; all-bare lists
        // therefore behave like percentages (`18,82` -> 18% / 82%).
        let cols = resolve_tracks(&[TrackSize::Px(18.0), TrackSize::Px(82.0)], 1280.0);
        approx_slice(&cols, &[230.4, 1049.6]);
        let cols = resolve_tracks(&[TrackSize::Px(18.0), TrackSize::Px(82.0)], 1000.0);
        approx_slice(&cols, &[180.0, 820.0]);
        let cols = resolve_tracks(&[TrackSize::Px(100.0), TrackSize::Px(200.0)], 300.0);
        approx_slice(&cols, &[100.0, 200.0]);

        // Mixed list matches Chrome: 100px fixed, 50% of available, star gets
        // the remainder (`cols="100, 50%, *"` and `cols="100px, 50%, *"` are
        // identical in Chrome).
        let mixed = resolve_tracks(
            &[
                TrackSize::Px(100.0),
                TrackSize::Percent(50.0),
                TrackSize::Star(1.0),
            ],
            1280.0,
        );
        approx_slice(&mixed, &[100.0, 640.0, 540.0]);

        // Percentage tracks absorb leftover space proportionally.
        let percent = resolve_tracks(
            &[TrackSize::Percent(25.0), TrackSize::Percent(25.0)],
            1280.0,
        );
        approx_slice(&percent, &[640.0, 640.0]);
    }

    #[test]
    fn resolves_fixed_percent_star_and_deficit() {
        let mixed = resolve_tracks(
            &[
                TrackSize::Px(100.0),
                TrackSize::Percent(50.0),
                TrackSize::Star(1.0),
                TrackSize::Star(3.0),
            ],
            400.0,
        );
        // 100 px + 200 px (50%) fixed; remaining 100 split 1:3.
        assert_eq!(mixed, vec![100.0, 200.0, 25.0, 75.0]);

        let no_star = resolve_tracks(&[TrackSize::Px(100.0), TrackSize::Percent(50.0)], 400.0);
        // 100 + 200 = 300; the percentage track absorbs the remaining 100.
        assert_eq!(no_star, vec![100.0, 300.0]);

        let deficit = resolve_tracks(&[TrackSize::Px(300.0), TrackSize::Px(100.0)], 200.0);
        assert_eq!(deficit, vec![150.0, 50.0]);
    }
}
