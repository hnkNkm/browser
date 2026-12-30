//! Basic CSS Grid layout: template tracks, repeat(), fr, gap, auto-placement.

use std::collections::HashSet;
use std::sync::Arc;

use browser_css::{
    AlignItems, BoxSizing, ComputedStyle, GridAutoFlow, GridLine, GridTrack, RepeatCount,
};

use crate::boxtree::BoxId;
use crate::state::{BlockCb, FloatCtx, LayoutState, PendingAbs};
use crate::util::{edges_px, is_out_of_flow, resolve_len, used_border};

#[derive(Clone, Copy, Debug, Default)]
struct TrackSize {
    base: f32,
    fr: Option<f32>,
    auto_min: bool,
    auto_max: bool,
    max: Option<f32>,
    /// Max-content growth limit for tracks with an `auto` max sizing
    /// function. Used before `fr` resolution and for auto stretching.
    auto_limit: f32,
}

impl TrackSize {
    fn fixed(&self) -> bool {
        !self.auto_min && !self.auto_max && self.fr.is_none()
    }

    fn auto(&self) -> bool {
        self.auto_min || self.auto_max
    }
}

const MAX_TRACKS: usize = 256;
const MAX_GRID_CELLS: usize = 100_000;

fn expand_tracks(tracks: &[GridTrack], avail: f32, gap: f32) -> Vec<GridTrack> {
    let mut out = Vec::new();
    for t in tracks {
        if out.len() >= MAX_TRACKS {
            break;
        }
        match t {
            GridTrack::Repeat {
                count,
                tracks: inner,
            } => {
                let flat = expand_tracks(inner, avail, gap);
                if flat.is_empty() {
                    continue;
                }
                let n = match count {
                    RepeatCount::Count(n) => (*n as usize).clamp(1, MAX_TRACKS),
                    RepeatCount::AutoFill | RepeatCount::AutoFit => {
                        let mut min_total = 0.0f32;
                        for it in &flat {
                            min_total += repeat_min_size(it, avail);
                        }
                        let assumed = min_total.max(1.0);
                        let count = ((avail + gap) / (assumed + gap)).floor();
                        if count.is_finite() && count >= 1.0 {
                            (count as usize).clamp(1, MAX_TRACKS)
                        } else {
                            1
                        }
                    }
                };
                for _ in 0..n {
                    for it in &flat {
                        if out.len() >= MAX_TRACKS {
                            break;
                        }
                        out.push(it.clone());
                    }
                }
            }
            other => out.push(other.clone()),
        }
    }
    out
}

fn repeat_min_size(track: &GridTrack, avail: f32) -> f32 {
    match track {
        GridTrack::Px(v) => v.max(0.0),
        GridTrack::Percent(p) => (p * avail / 100.0).max(0.0),
        GridTrack::Fr(_) => 0.0,
        GridTrack::MinMax(min, _) => repeat_min_size(min, avail),
        GridTrack::Repeat { .. } => 0.0,
        _ => 0.0,
    }
}

fn resolve_track(track: &GridTrack, avail: f32) -> TrackSize {
    let resolve_len = |t: &GridTrack| -> Option<f32> {
        match t {
            GridTrack::Px(v) => Some(v.max(0.0)),
            GridTrack::Percent(p) => Some((p * avail / 100.0).max(0.0)),
            _ => None,
        }
    };
    match track {
        GridTrack::Px(v) => TrackSize {
            base: v.max(0.0),
            fr: None,
            auto_min: false,
            auto_max: false,
            max: None,
            auto_limit: 0.0,
        },
        GridTrack::Percent(p) => TrackSize {
            base: (p * avail / 100.0).max(0.0),
            fr: None,
            auto_min: false,
            auto_max: false,
            max: None,
            auto_limit: 0.0,
        },
        GridTrack::Fr(f) => TrackSize {
            base: 0.0,
            fr: Some(f.max(0.0)),
            auto_min: false,
            auto_max: false,
            max: None,
            auto_limit: 0.0,
        },
        GridTrack::Auto | GridTrack::MinContent | GridTrack::MaxContent => TrackSize {
            base: 0.0,
            fr: None,
            auto_min: true,
            auto_max: true,
            max: None,
            auto_limit: 0.0,
        },
        GridTrack::MinMax(min, max) => {
            let mut ts = TrackSize::default();
            // Min sizing.
            if let Some(b) = resolve_len(min) {
                ts.base = b;
            } else if let GridTrack::Fr(f) = **min {
                ts.fr = Some(f.max(0.0));
            } else if let GridTrack::MinMax(_, _) = **min {
                let inner = resolve_track(min, avail);
                ts.base = inner.base;
                ts.fr = inner.fr;
                ts.auto_min = inner.auto_min;
                ts.auto_max = inner.auto_max;
                ts.max = inner.max;
                ts.auto_limit = inner.auto_limit;
            } else {
                ts.auto_min = true;
            }
            // Max sizing.
            if let Some(m) = resolve_len(max) {
                ts.max = Some(m);
                ts.base = ts.base.min(m);
            } else if let GridTrack::Fr(f) = **max {
                ts.fr = Some(f.max(0.0));
            } else if matches!(
                **max,
                GridTrack::Auto | GridTrack::MinContent | GridTrack::MaxContent
            ) && ts.fr.is_none()
            {
                ts.auto_max = true;
            }
            ts
        }
        GridTrack::Repeat { .. } => TrackSize {
            base: 0.0,
            fr: Some(1.0),
            auto_min: false,
            auto_max: false,
            max: None,
            auto_limit: 0.0,
        },
    }
}

#[derive(Clone, Copy, Debug)]
struct AxisSpec {
    start: Option<usize>,
    span: usize,
}

fn line_index(line: GridLine, tracks: usize) -> Option<i32> {
    match line {
        GridLine::Auto => None,
        GridLine::Span(_) => None,
        GridLine::Line(n) => {
            let idx = if n > 0 { n - 1 } else { tracks as i32 + n + 1 };
            Some(idx)
        }
    }
}

fn parse_axis(start: Option<GridLine>, end: Option<GridLine>, tracks: usize) -> AxisSpec {
    let s = start.and_then(|l| line_index(l, tracks));
    let e = end.and_then(|l| line_index(l, tracks));
    let s_span = match start {
        Some(GridLine::Span(n)) => Some((n.max(1)) as usize),
        _ => None,
    };
    let e_span = match end {
        Some(GridLine::Span(n)) => Some((n.max(1)) as usize),
        _ => None,
    };
    match (s, s_span, e, e_span) {
        (Some(sl), _, Some(el), _) => {
            let sl = sl.max(0);
            let span = (el - sl).max(1) as usize;
            AxisSpec {
                start: Some(sl as usize),
                span,
            }
        }
        (Some(sl), _, None, Some(span)) => AxisSpec {
            start: Some(sl.max(0) as usize),
            span,
        },
        (Some(sl), _, None, None) => AxisSpec {
            start: Some(sl.max(0) as usize),
            span: 1,
        },
        (None, Some(span), Some(el), _) => {
            let st = (el - span as i32).max(0) as usize;
            AxisSpec {
                start: Some(st),
                span,
            }
        }
        (None, Some(span), None, _) => AxisSpec { start: None, span },
        (None, None, Some(el), _) => AxisSpec {
            start: Some((el - 1).max(0) as usize),
            span: 1,
        },
        (None, None, None, Some(span)) => AxisSpec { start: None, span },
        _ => AxisSpec {
            start: None,
            span: 1,
        },
    }
}

#[derive(Clone)]
struct GridItem {
    box_id: BoxId,
    col: usize,
    row: usize,
    colspan: usize,
    rowspan: usize,
}

impl<'a> LayoutState<'a> {
    /// Lay out grid items. Returns the auto content height.
    pub(crate) fn layout_grid_children(
        &mut self,
        id: BoxId,
        cx: f32,
        cy: f32,
        cw: f32,
        ch_def: Option<f32>,
        style: &Arc<ComputedStyle>,
    ) -> f32 {
        let row_gap = resolve_len(&style.flex.row_gap, ch_def.unwrap_or(cw))
            .unwrap_or(0.0)
            .max(0.0);
        let col_gap = resolve_len(&style.flex.column_gap, cw)
            .unwrap_or(0.0)
            .max(0.0);
        let row_template = expand_tracks(&style.grid.template_rows, ch_def.unwrap_or(0.0), row_gap);
        let col_template = expand_tracks(&style.grid.template_columns, cw, col_gap);

        let children = self.children(id);
        let mut raw_items: Vec<(BoxId, AxisSpec, AxisSpec)> = Vec::new();
        for c in children {
            let cs = Arc::clone(&self.boxes[c as usize].style);
            if is_out_of_flow(&cs) {
                let p = PendingAbs {
                    box_id: c,
                    static_x: cx,
                    static_y: cy,
                };
                if matches!(cs.position(), browser_css::Position::Fixed) {
                    self.pending_fixed.push(p);
                } else {
                    self.pending_abs.push(p);
                }
                continue;
            }
            let (col_spec, row_spec) = if let Some(area) = cs
                .grid
                .area
                .as_deref()
                .and_then(|name| find_grid_area(&style.grid.template_areas, name))
            {
                (
                    AxisSpec {
                        start: Some(area.1),
                        span: area.3 - area.1 + 1,
                    },
                    AxisSpec {
                        start: Some(area.0),
                        span: area.2 - area.0 + 1,
                    },
                )
            } else {
                (
                    parse_axis(cs.grid.column_start, cs.grid.column_end, col_template.len()),
                    parse_axis(cs.grid.row_start, cs.grid.row_end, row_template.len()),
                )
            };
            raw_items.push((c, col_spec, row_spec));
        }
        if raw_items.is_empty() {
            return 0.0;
        }

        let flow = style.grid.auto_flow;
        let dense = matches!(flow, GridAutoFlow::RowDense | GridAutoFlow::ColumnDense);
        let row_flow = matches!(flow, GridAutoFlow::Row | GridAutoFlow::RowDense);
        let area_cols = style
            .grid
            .template_areas
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        let area_rows = style.grid.template_areas.len();
        let mut num_cols = if row_flow {
            col_template.len().max(1)
        } else {
            col_template.len()
        }
        .max(area_cols);
        let mut num_rows = if row_flow {
            row_template.len()
        } else {
            row_template.len().max(1)
        }
        .max(area_rows);
        if num_cols == 0 {
            num_cols = 1;
        }
        if num_rows == 0 {
            num_rows = 1;
        }

        let mut occupied: HashSet<(usize, usize)> = HashSet::new();
        let mut max_occupied_row = 0usize;
        let mut max_occupied_col = 0usize;
        let mut placed: Vec<Option<GridItem>> = vec![None; raw_items.len()];

        // Pass 1: fully explicit placements.
        for (i, (box_id, col_spec, row_spec)) in raw_items.iter().enumerate() {
            if let (Some(c), Some(r)) = (col_spec.start, row_spec.start) {
                let item = GridItem {
                    box_id: *box_id,
                    col: c,
                    row: r,
                    colspan: col_spec.span.max(1),
                    rowspan: row_spec.span.max(1),
                };
                num_cols = num_cols.max(item.col + item.colspan);
                num_rows = num_rows.max(item.row + item.rowspan);
                if occupied.len() < MAX_GRID_CELLS {
                    max_occupied_row = max_occupied_row.max(item.row + item.rowspan);
                    max_occupied_col = max_occupied_col.max(item.col + item.colspan);
                    for rr in item.row..item.row + item.rowspan {
                        for cc in item.col..item.col + item.colspan {
                            occupied.insert((rr, cc));
                        }
                    }
                }
                placed[i] = Some(item);
            }
        }

        // Pass 2: auto placement.
        let mut cursor_row = 0usize;
        let mut cursor_col = 0usize;
        for (i, (box_id, col_spec, row_spec)) in raw_items.iter().enumerate() {
            if placed[i].is_some() {
                continue;
            }
            let colspan = col_spec.span.max(1);
            let rowspan = row_spec.span.max(1);
            let fits = |r0: usize, c0: usize, occ: &HashSet<(usize, usize)>| -> bool {
                if occ.len() >= MAX_GRID_CELLS {
                    return false;
                }
                for rr in r0..r0 + rowspan {
                    for cc in c0..c0 + colspan {
                        if occ.contains(&(rr, cc)) {
                            return false;
                        }
                    }
                }
                true
            };
            let mut found: Option<(usize, usize)> = None;
            if row_flow {
                if let Some(c) = col_spec.start {
                    let c = c.min(MAX_TRACKS.saturating_sub(colspan));
                    num_cols = num_cols.max(c + colspan);
                    let mut r = if dense { 0 } else { cursor_row };
                    let limit = num_rows.max(max_occupied_row) + 1024;
                    while r < limit && r < MAX_TRACKS * 4 {
                        if fits(r, c, &occupied) {
                            found = Some((r, c));
                            break;
                        }
                        r += 1;
                    }
                } else if let Some(rs) = row_spec.start {
                    let r = rs.min(MAX_TRACKS - 1);
                    num_rows = num_rows.max(r + rowspan);
                    let mut c = if !dense && cursor_row == r {
                        cursor_col
                    } else {
                        0
                    };
                    let mut guard = 0usize;
                    while guard < MAX_TRACKS * 4 {
                        if fits(r, c, &occupied) {
                            found = Some((r, c));
                            break;
                        }
                        c += 1;
                        guard += 1;
                    }
                } else {
                    // Row-major scan.
                    let mut r = if dense { 0 } else { cursor_row };
                    let mut scanned = 0usize;
                    'scan_row: while scanned < MAX_TRACKS * 8 {
                        let start_c = if r == cursor_row && !dense {
                            cursor_col
                        } else {
                            0
                        };
                        let mut c = start_c;
                        while c + colspan <= num_cols {
                            if fits(r, c, &occupied) {
                                found = Some((r, c));
                                break 'scan_row;
                            }
                            c += 1;
                            scanned += 1;
                            if scanned > MAX_TRACKS * 8 {
                                break 'scan_row;
                            }
                        }
                        // Wrap onto the next row.
                        r += 1;
                        scanned += 1;
                    }
                }
            } else if let Some(r) = row_spec.start {
                let r = r.min(MAX_TRACKS.saturating_sub(rowspan));
                num_rows = num_rows.max(r + rowspan);
                let mut c = if dense { 0 } else { cursor_col };
                let limit = num_cols.max(max_occupied_col) + 1024;
                while c < limit && c < MAX_TRACKS * 4 {
                    if fits(r, c, &occupied) {
                        found = Some((r, c));
                        break;
                    }
                    c += 1;
                }
            } else {
                // Column-major scan.
                let mut c = if dense { 0 } else { cursor_col };
                let mut scanned = 0usize;
                'scan_col: while scanned < MAX_TRACKS * 8 {
                    let start_r = if c == cursor_col && !dense {
                        cursor_row
                    } else {
                        0
                    };
                    let mut r = start_r;
                    while r + rowspan <= num_rows {
                        if fits(r, c, &occupied) {
                            found = Some((r, c));
                            break 'scan_col;
                        }
                        r += 1;
                        scanned += 1;
                        if scanned > MAX_TRACKS * 8 {
                            break 'scan_col;
                        }
                    }
                    c += 1;
                    scanned += 1;
                }
            }
            let (r, c) = found.unwrap_or((num_rows, 0));
            let item = GridItem {
                box_id: *box_id,
                col: c,
                row: r,
                colspan,
                rowspan,
            };
            num_cols = num_cols.max(c + colspan);
            num_rows = num_rows.max(r + rowspan);
            if occupied.len() < MAX_GRID_CELLS {
                max_occupied_row = max_occupied_row.max(item.row + item.rowspan);
                max_occupied_col = max_occupied_col.max(item.col + item.colspan);
                for rr in item.row..item.row + item.rowspan {
                    for cc in item.col..item.col + item.colspan {
                        occupied.insert((rr, cc));
                    }
                }
            }
            if row_flow {
                cursor_row = r;
                cursor_col = c + colspan;
                if cursor_col >= num_cols {
                    cursor_col = 0;
                    cursor_row = r + 1;
                }
                if dense {
                    cursor_row = 0;
                    cursor_col = 0;
                }
            } else {
                cursor_col = c;
                cursor_row = r + rowspan;
                if cursor_row >= num_rows {
                    cursor_row = 0;
                    cursor_col = c + 1;
                }
                if dense {
                    cursor_row = 0;
                    cursor_col = 0;
                }
            }
            placed[i] = Some(item);
        }

        let mut grid_items: Vec<GridItem> = placed.into_iter().flatten().collect();
        grid_items.sort_by_key(|g| (g.row, g.col));

        num_cols = num_cols.clamp(1, MAX_TRACKS);
        num_rows = num_rows.clamp(1, MAX_TRACKS * 4);

        // Build final track specs.
        let mut col_sizes: Vec<TrackSize> = Vec::with_capacity(num_cols);
        for i in 0..num_cols {
            let t = col_template.get(i).cloned().unwrap_or(GridTrack::Auto);
            col_sizes.push(resolve_track(&t, cw));
        }
        let mut row_sizes: Vec<TrackSize> = Vec::with_capacity(num_rows);
        for i in 0..num_rows {
            let t = row_template.get(i).cloned().unwrap_or(GridTrack::Auto);
            row_sizes.push(resolve_track(&t, ch_def.unwrap_or(0.0)));
        }

        // Pre-compute item intrinsic widths for auto column sizing. Skip the
        // expensive intrinsic traversal entirely when no track is auto.
        let has_auto_cols = col_sizes.iter().any(|t| t.auto());
        let mut item_intrinsic_w: Vec<(f32, f32)> = Vec::new();
        if has_auto_cols {
            item_intrinsic_w.reserve(grid_items.len());
            for it in &grid_items {
                let cs = Arc::clone(&self.boxes[it.box_id as usize].style);
                let margins = edges_px(cs.margin(), cw);
                let pad = edges_px(cs.padding(), cw);
                let border = used_border(&cs);
                let leaf = self.leaf_size_for_cb(it.box_id, &cs, ch_def);
                let (min_c, max_c) = if leaf.is_some() {
                    (0.0, 0.0)
                } else {
                    self.intrinsic_width(it.box_id)
                };
                let leaf_w = leaf.map_or(0.0, |(w, _)| w);
                let extra = margins.horizontal() + pad.horizontal() + border.horizontal();
                let w_def = resolve_len(cs.width(), cw).map(|w| {
                    if matches!(cs.box_sizing(), BoxSizing::BorderBox) {
                        w + margins.horizontal()
                    } else {
                        w + pad.horizontal() + border.horizontal() + margins.horizontal()
                    }
                });
                let min_contrib = w_def.unwrap_or(leaf_w.max(min_c) + extra);
                let max_contrib = w_def.unwrap_or(leaf_w.max(max_c) + extra);
                item_intrinsic_w.push((min_contrib, max_contrib));
            }

            // Auto minimum sizing: base sizes start from min-content
            // contributions so auto tracks never overflow their container
            // just because a child's max-content is wider.
            for (idx, it) in grid_items.iter().enumerate() {
                let c0 = it.col.min(num_cols.saturating_sub(1));
                let c1 = (it.col + it.colspan).min(num_cols);
                if c1 <= c0 {
                    continue;
                }
                let spanned_gaps = col_gap * (c1 - c0 - 1) as f32;
                let fixed_sum: f32 = (c0..c1)
                    .filter(|&c| !col_sizes[c].auto_min && col_sizes[c].fr.is_none())
                    .map(|c| col_sizes[c].base)
                    .sum();
                let auto_tracks: Vec<usize> = (c0..c1).filter(|&c| col_sizes[c].auto_min).collect();
                if auto_tracks.is_empty() {
                    continue;
                }
                let contribution = (item_intrinsic_w[idx].0 - fixed_sum - spanned_gaps).max(0.0);
                let share = contribution / auto_tracks.len() as f32;
                for c in auto_tracks {
                    let ts = &mut col_sizes[c];
                    let mut new_base = ts.base.max(share);
                    if let Some(max) = ts.max {
                        new_base = new_base.min(max);
                    }
                    ts.base = new_base;
                }
            }

            // Auto maximum sizing: record max-content growth limits for
            // tracks whose max sizing function is auto.
            for (idx, it) in grid_items.iter().enumerate() {
                let c0 = it.col.min(num_cols.saturating_sub(1));
                let c1 = (it.col + it.colspan).min(num_cols);
                if c1 <= c0 {
                    continue;
                }
                let spanned_gaps = col_gap * (c1 - c0 - 1) as f32;
                let fixed_sum: f32 = (c0..c1)
                    .filter(|&c| !col_sizes[c].auto_max && col_sizes[c].fr.is_none())
                    .map(|c| col_sizes[c].base)
                    .sum();
                let auto_tracks: Vec<usize> = (c0..c1).filter(|&c| col_sizes[c].auto_max).collect();
                if auto_tracks.is_empty() {
                    continue;
                }
                let contribution = (item_intrinsic_w[idx].1 - fixed_sum - spanned_gaps).max(0.0);
                let share = contribution / auto_tracks.len() as f32;
                for c in auto_tracks {
                    let ts = &mut col_sizes[c];
                    let mut limit = ts.auto_limit.max(share);
                    if let Some(max) = ts.max {
                        limit = limit.min(max);
                    }
                    ts.auto_limit = limit;
                }
            }
            for ts in &mut col_sizes {
                if ts.auto_max {
                    ts.auto_limit = ts.auto_limit.max(ts.base);
                }
            }
        }

        // Maximize tracks with growth limits (`minmax(min, fixed-max)` and
        // auto tracks up to max-content), then stretch auto tracks if no
        // flexible tracks remain; flexible tracks take the rest.
        let gaps_total = col_gap * num_cols.saturating_sub(1) as f32;
        let base_total: f32 = col_sizes.iter().map(|t| t.base).sum::<f32>() + gaps_total;
        let free = (cw - base_total).max(0.0);
        let fr_sum: f32 = col_sizes.iter().filter_map(|t| t.fr).sum();
        let mut col_widths: Vec<f32> = col_sizes.iter().map(|t| t.base).collect();
        if free > 0.0 {
            grow_tracks(&col_sizes, &mut col_widths, free);
        }
        if fr_sum == 0.0 {
            let used: f32 = col_widths.iter().sum::<f32>() + gaps_total;
            let remaining = (cw - used).max(0.0);
            if remaining > 0.0 {
                stretch_auto_tracks(&col_sizes, &mut col_widths, remaining);
            }
        } else {
            let non_fr_total: f32 = col_sizes
                .iter()
                .enumerate()
                .filter(|(_, t)| t.fr.is_none())
                .map(|(i, _)| col_widths[i])
                .sum::<f32>()
                + gaps_total;
            let available = (cw - non_fr_total).max(0.0);
            resolve_fr_tracks(&col_sizes, &mut col_widths, available);
        }
        col_widths = col_widths.into_iter().map(|w| w.max(0.0)).collect();

        // Lay out items provisionally at their cell widths to measure real
        // content heights (no height estimates), then size rows from those.
        struct ItemMetrics {
            r0: usize,
            r1: usize,
            margins: browser_common::EdgeSizes,
            pad: browser_common::EdgeSizes,
            border: browser_common::EdgeSizes,
            height_auto: bool,
            is_leaf: bool,
            outer_h: f32,
        }
        let mut metrics: Vec<ItemMetrics> = Vec::with_capacity(grid_items.len());
        let mut col_x: Vec<f32> = Vec::with_capacity(num_cols);
        let mut x = cx;
        for w in &col_widths {
            col_x.push(x);
            x += *w + col_gap;
        }
        for it in &grid_items {
            let c0 = it.col.min(num_cols.saturating_sub(1));
            let c1 = (it.col + it.colspan).min(num_cols);
            let r0 = it.row.min(num_rows.saturating_sub(1));
            let r1 = (it.row + it.rowspan).min(num_rows);
            let cell_w: f32 = col_widths[c0..c1].iter().sum::<f32>()
                + col_gap * (c1 - c0).saturating_sub(1) as f32;
            let cs = Arc::clone(&self.boxes[it.box_id as usize].style);
            let margins = edges_px(cs.margin(), cell_w);
            let pad = edges_px(cs.padding(), cell_w);
            let border = used_border(&cs);
            let leaf = self.leaf_size_for_cb(it.box_id, &cs, None);
            let width_auto = !cs.width().is_definite();
            let is_leaf = leaf.is_some();
            let content_w = if width_auto && !is_leaf {
                let stretched =
                    (cell_w - margins.horizontal() - pad.horizontal() - border.horizontal())
                        .max(0.0);
                crate::state::clamp_width(
                    &cs,
                    stretched,
                    pad.horizontal(),
                    border.horizontal(),
                    cell_w,
                )
            } else {
                let wr = self.resolve_width(
                    &cs,
                    cell_w,
                    (cell_w - margins.horizontal()).max(0.0),
                    true,
                    leaf,
                    (0.0, 0.0),
                    None,
                );
                wr.content_w
            };
            let cell_x = col_x[c0];
            let item_cb = BlockCb {
                x: cell_x,
                y: cy + margins.top,
                width: cell_w,
                height: None,
                x_override: Some(cell_x + margins.left),
                width_override: Some(content_w),
                height_override: None,
                shrink_to_fit: false,
                collapse_top: false,
                collapse_bottom: false,
            };
            let mut local = FloatCtx::default();
            self.layout_box(it.box_id, item_cb, &mut local);
            let outer_h = self.boxes[it.box_id as usize].rect.height + margins.vertical();
            metrics.push(ItemMetrics {
                r0,
                r1,
                margins,
                pad,
                border,
                height_auto: !cs.height().is_definite(),
                is_leaf,
                outer_h,
            });
        }

        // Row auto sizing from actual laid-out item heights.
        for (idx, it) in grid_items.iter().enumerate() {
            let m = &metrics[idx];
            let (r0, r1) = (m.r0, m.r1);
            if r1 <= r0 {
                continue;
            }
            let outer_h = m.outer_h;
            let row_gaps = row_gap * (r1 - r0).saturating_sub(1) as f32;
            let fixed_sum: f32 = (r0..r1)
                .filter(|&r| row_sizes[r].fixed() || row_sizes[r].fr.is_some())
                .map(|r| row_sizes[r].base)
                .sum();
            let auto_rows: Vec<usize> = (r0..r1)
                .filter(|&r| row_sizes[r].auto() || (row_sizes[r].fr.is_some() && ch_def.is_none()))
                .collect();
            if auto_rows.is_empty() {
                continue;
            }
            let _ = it;
            let contribution = (outer_h - fixed_sum - row_gaps).max(0.0);
            let share = contribution / auto_rows.len() as f32;
            for r in auto_rows {
                let ts = &mut row_sizes[r];
                let mut nb = ts.base.max(share);
                if let Some(max) = ts.max {
                    nb = nb.min(max);
                }
                ts.base = nb;
            }
        }

        // Row heights: maximize fixed-max rows, then distribute fr rows if
        // the container height is definite.
        let mut row_heights: Vec<f32> = row_sizes.iter().map(|t| t.base).collect();
        let row_fr_sum: f32 = row_sizes.iter().filter_map(|t| t.fr).sum();
        if let Some(ch) = ch_def {
            let row_gaps_total = row_gap * num_rows.saturating_sub(1) as f32;
            let row_base_total = row_heights.iter().sum::<f32>() + row_gaps_total;
            let row_free = (ch - row_base_total).max(0.0);
            if row_free > 0.0 {
                grow_tracks(&row_sizes, &mut row_heights, row_free);
            }
            if row_fr_sum > 0.0 {
                let non_fr_total: f32 = row_sizes
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.fr.is_none())
                    .map(|(i, _)| row_heights[i])
                    .sum::<f32>()
                    + row_gaps_total;
                let available = (ch - non_fr_total).max(0.0);
                resolve_fr_tracks(&row_sizes, &mut row_heights, available);
            }
        } else if row_fr_sum > 0.0 {
            // Indefinite height: fr rows share content height equally.
            let auto_heights: Vec<(usize, f32)> = row_sizes
                .iter()
                .enumerate()
                .filter(|(_, t)| t.fr.is_some())
                .map(|(i, _)| (i, row_heights[i]))
                .collect();
            let max_h = auto_heights.iter().map(|(_, h)| *h).fold(0.0f32, f32::max);
            for (i, _) in auto_heights {
                row_heights[i] = max_h.max(row_heights[i]);
            }
        }
        row_heights = row_heights.into_iter().map(|h| h.max(0.0)).collect();

        let mut row_y: Vec<f32> = Vec::with_capacity(num_rows);
        let mut y = cy;
        for h in &row_heights {
            row_y.push(y);
            y += *h + row_gap;
        }
        let total_height = (y - cy - if num_rows > 0 { row_gap } else { 0.0 }).max(0.0);

        // Position items in their cells and stretch/align along the block axis.
        let align_items = style.flex.align_items;
        for (idx, it) in grid_items.iter().enumerate() {
            let m = &metrics[idx];
            let cell_y = row_y[m.r0];
            let cell_h: f32 = row_heights[m.r0..m.r1].iter().sum::<f32>()
                + row_gap * (m.r1 - m.r0).saturating_sub(1) as f32;
            let cs = Arc::clone(&self.boxes[it.box_id as usize].style);
            let margin_v = m.margins.vertical();
            let pad_v = m.pad.vertical();
            let border_v = m.border.vertical();
            let stretch_h =
                matches!(align_items, AlignItems::Stretch) && m.height_auto && !m.is_leaf;
            let mut offset = 0.0f32;
            if stretch_h {
                let bs = cs.box_sizing();
                let min_outer = resolve_len(&cs.box_model.min_height, cell_h).map(|h| {
                    let h = h.max(0.0);
                    if matches!(bs, BoxSizing::BorderBox) {
                        h + margin_v
                    } else {
                        h + pad_v + border_v + margin_v
                    }
                });
                let max_outer = resolve_len(&cs.box_model.max_height, cell_h).map(|h| {
                    let h = h.max(0.0);
                    if matches!(bs, BoxSizing::BorderBox) {
                        h + margin_v
                    } else {
                        h + pad_v + border_v + margin_v
                    }
                });
                let mut target_outer = (cell_h - margin_v).max(0.0);
                if let Some(max) = max_outer {
                    target_outer = target_outer.min(max);
                }
                if let Some(min) = min_outer {
                    target_outer = target_outer.max(min);
                }
                let border_h = (target_outer - margin_v).max(0.0);
                let b = &mut self.boxes[it.box_id as usize];
                let old_h = b.rect.height;
                if (old_h - border_h).abs() > 0.01 {
                    b.rect.height = border_h;
                    b.content_height = (border_h - pad_v - border_v).max(0.0);
                    if (b.baseline - old_h).abs() < 0.01 {
                        b.baseline = border_h;
                    } else {
                        b.baseline = b.baseline.min(border_h);
                    }
                }
            } else {
                let actual_outer = self.boxes[it.box_id as usize].rect.height + margin_v;
                let free = (cell_h - actual_outer).max(0.0);
                offset = match align_items {
                    AlignItems::FlexEnd | AlignItems::End | AlignItems::SelfEnd => free,
                    AlignItems::Center => free / 2.0,
                    _ => 0.0,
                };
            }
            let desired_y = cell_y + m.margins.top + offset;
            let current_y = self.boxes[it.box_id as usize].rect.y;
            let dy = desired_y - current_y;
            if dy.abs() > 0.01 {
                self.translate_subtree(it.box_id, 0.0, dy);
            }
        }

        total_height
    }
}

/// Find the bounding rectangle `(row_start, col_start, row_end, col_end)` of a
/// named area in a parsed `grid-template-areas` matrix.
fn find_grid_area(
    areas: &[Vec<Option<String>>],
    name: &str,
) -> Option<(usize, usize, usize, usize)> {
    let mut found: Option<(usize, usize, usize, usize)> = None;
    for (r, row) in areas.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell.as_deref() == Some(name) {
                found = Some(match found {
                    Some((r0, c0, r1, c1)) => (r0.min(r), c0.min(c), r1.max(r), c1.max(c)),
                    None => (r, c, r, c),
                });
            }
        }
    }
    found
}

/// Maximize track base sizes with free space, freezing tracks at their growth
/// limit (`max` for fixed maxima, max-content limit for auto maxima).
fn grow_tracks(tracks: &[TrackSize], widths: &mut [f32], free: f32) {
    let mut remaining = free.max(0.0);
    if remaining <= 0.0 {
        return;
    }
    let growth_cap = |t: &TrackSize| -> Option<f32> {
        if t.fr.is_some() {
            None
        } else if t.auto_max {
            Some(t.auto_limit)
        } else {
            t.max
        }
    };
    let mut active: Vec<usize> = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        if i >= widths.len() {
            continue;
        }
        let Some(cap) = growth_cap(t) else {
            continue;
        };
        if widths[i] < cap - 0.001 {
            active.push(i);
        }
    }
    while remaining > 0.001 && !active.is_empty() {
        let share = remaining / active.len() as f32;
        let mut consumed = 0.0f32;
        let mut next = Vec::new();
        for &i in &active {
            let cap = growth_cap(&tracks[i]).unwrap_or(f32::INFINITY);
            let room = (cap - widths[i]).max(0.0);
            let add = share.min(room);
            if add > 0.0 {
                widths[i] += add;
                consumed += add;
            }
            if widths[i] < cap - 0.001 {
                next.push(i);
            }
        }
        if consumed <= 0.001 {
            break;
        }
        remaining -= consumed;
        active = next;
    }
}

/// Stretch auto-max tracks equally into remaining free space (CSS grid's
/// default `justify-content: normal` behavior when no flexible tracks exist).
fn stretch_auto_tracks(tracks: &[TrackSize], widths: &mut [f32], remaining: f32) {
    let active: Vec<usize> = tracks
        .iter()
        .enumerate()
        .filter(|(i, t)| *i < widths.len() && t.auto_max && t.fr.is_none())
        .map(|(i, _)| i)
        .collect();
    if active.is_empty() || remaining <= 0.0 {
        return;
    }
    let share = remaining / active.len() as f32;
    for i in active {
        widths[i] += share;
    }
}

/// CSS grid flexible track resolution (`fr` units) with min/max clamping.
fn resolve_fr_tracks(tracks: &[TrackSize], widths: &mut [f32], available: f32) {
    let mut active: Vec<usize> = tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.fr.is_some_and(|f| f > 0.0))
        .map(|(i, _)| i)
        .collect();
    let mut remaining = available.max(0.0);
    let mut guard = 0usize;
    while !active.is_empty() && guard < tracks.len() + 2 {
        guard += 1;
        let fr_sum: f32 = active.iter().filter_map(|&i| tracks[i].fr).sum();
        if fr_sum <= 0.0 {
            break;
        }
        let unit = remaining / fr_sum;
        // Freeze tracks whose base exceeds the flex share.
        if let Some(&i) = active.iter().find(|&&i| {
            let cand = tracks[i].fr.unwrap_or(0.0) * unit;
            cand + 0.001 < tracks[i].base
        }) {
            let w = tracks[i].base;
            if let Some(slot) = widths.get_mut(i) {
                *slot = w;
            }
            remaining = (remaining - w).max(0.0);
            active.retain(|&x| x != i);
            continue;
        }
        // Freeze tracks that hit their maximum.
        if let Some(&i) = active.iter().find(|&&i| {
            tracks[i]
                .max
                .is_some_and(|max| tracks[i].fr.unwrap_or(0.0) * unit > max)
        }) {
            let w = tracks[i].max.unwrap_or(0.0);
            if let Some(slot) = widths.get_mut(i) {
                *slot = w;
            }
            remaining = (remaining - w).max(0.0);
            active.retain(|&x| x != i);
            continue;
        }
        for &i in &active {
            let w = tracks[i].fr.unwrap_or(0.0) * unit;
            if let Some(slot) = widths.get_mut(i) {
                *slot = w.max(0.0);
            }
        }
        break;
    }
}
