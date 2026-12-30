//! Table layout: row groups, colspan/rowspan, column width distribution,
//! border-spacing, captions and vertical-align.

use std::collections::HashSet;
use std::sync::Arc;

use browser_common::{EdgeSizes, Rect};
use browser_css::{
    BorderCollapse, BoxSizing, ComputedStyle, Display, LengthValue, Position, TableLayout,
    VerticalAlign,
};

use crate::boxtree::BoxId;
use crate::state::{BlockCb, FloatCtx, LayoutState, PendingAbs};

struct CellPlace {
    box_id: BoxId,
    row: usize,
    col: usize,
    colspan: usize,
    rowspan: usize,
}

struct RowInfo {
    group: Option<BoxId>,
    row: BoxId,
    cells: Vec<BoxId>,
}

struct TableColumns {
    placements: Vec<CellPlace>,
    num_cols: usize,
    col_min: Vec<f32>,
    col_max: Vec<f32>,
    /// Column percentage width as a fraction of the table width (0 = auto).
    col_percent: Vec<f32>,
}

fn collect_rows(state: &LayoutState<'_>, table: BoxId) -> (Vec<BoxId>, Vec<RowInfo>) {
    let mut captions = Vec::new();
    let mut rows = Vec::new();
    for c in state.children(table) {
        let disp = state.boxes[c as usize].display;
        match disp {
            Display::TableCaption => captions.push(c),
            Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
                for r in state.children(c) {
                    if matches!(state.boxes[r as usize].display, Display::TableRow) {
                        let cells: Vec<BoxId> = state
                            .children(r)
                            .into_iter()
                            .filter(|&cc| {
                                matches!(state.boxes[cc as usize].display, Display::TableCell)
                            })
                            .collect();
                        rows.push(RowInfo {
                            group: Some(c),
                            row: r,
                            cells,
                        });
                    }
                }
            }
            Display::TableRow => {
                let cells: Vec<BoxId> = state
                    .children(c)
                    .into_iter()
                    .filter(|&cc| matches!(state.boxes[cc as usize].display, Display::TableCell))
                    .collect();
                rows.push(RowInfo {
                    group: None,
                    row: c,
                    cells,
                });
            }
            _ => {}
        }
    }
    (captions, rows)
}

pub(crate) fn table_intrinsic_width(
    state: &mut LayoutState<'_>,
    id: BoxId,
    depth: u32,
) -> (f32, f32) {
    if depth > 64 {
        return (0.0, 0.0);
    }
    let style = state.style(id);
    let (h_space, _) = if matches!(style.box_model.border_collapse, BorderCollapse::Separate) {
        style.box_spacing()
    } else {
        (0.0, 0.0)
    };
    let (_, rows) = collect_rows(state, id);
    if rows.is_empty() {
        return (0.0, 0.0);
    }
    let cols = state.compute_table_columns(&rows, h_space, 0.0, depth + 1);
    if cols.placements.is_empty() {
        return (0.0, 0.0);
    }
    let spacing_cols = h_space * (cols.num_cols + 1) as f32;
    let col_max_sum: f32 = cols.col_max.iter().sum();
    let col_min_sum: f32 = cols.col_min.iter().sum();
    let mut percent_total = 0.0f32;
    let mut auto_max = 0.0f32;
    let mut auto_min = 0.0f32;
    let mut need_max = 0.0f32;
    let mut need_min = 0.0f32;
    for c in 0..cols.num_cols {
        let p = cols.col_percent[c].clamp(0.0, 1.0);
        if p > 0.0 {
            percent_total += p;
            need_max = need_max.max(cols.col_max[c] / p);
            need_min = need_min.max(cols.col_min[c] / p);
        } else {
            auto_max += cols.col_max[c];
            auto_min += cols.col_min[c];
        }
    }
    let mut max_total = col_max_sum;
    let mut min_total = col_min_sum;
    if percent_total > 0.0 {
        if percent_total < 1.0 {
            let denom = 1.0 - percent_total;
            if denom > 0.0001 {
                max_total = max_total.max(auto_max / denom);
                min_total = min_total.max(auto_min / denom);
            }
        }
        max_total = max_total.max(need_max);
        min_total = min_total.max(need_min);
    }
    (min_total + spacing_cols, max_total + spacing_cols)
}

trait TableStyleExt {
    fn box_spacing(&self) -> (f32, f32);
}

impl TableStyleExt for ComputedStyle {
    fn box_spacing(&self) -> (f32, f32) {
        let (h, v) = self.box_model.border_spacing;
        (
            if h.is_finite() { h.max(0.0) } else { 0.0 },
            if v.is_finite() { v.max(0.0) } else { 0.0 },
        )
    }
}

fn parse_span_attr(state: &LayoutState<'_>, cell: BoxId, attr: &str, default: usize) -> usize {
    let node = state.boxes[cell as usize].node;
    state
        .dom
        .get_attribute(node, attr)
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(default)
        .clamp(1, 1000)
}

/// Collect out-of-flow boxes attached to table rows/row groups/table itself.
/// Cells and captions are laid out through `layout_box`, which already queues
/// their own positioned descendants, so recursion stops there.
fn collect_out_of_flow_rows(
    state: &LayoutState<'_>,
    parent: BoxId,
    out: &mut Vec<BoxId>,
    depth: u32,
) {
    if depth > 64 {
        return;
    }
    for c in state.children(parent) {
        let Some(b) = state.boxes.get(c as usize) else {
            continue;
        };
        if crate::util::is_out_of_flow(&b.style) {
            out.push(c);
            continue;
        }
        if matches!(
            b.display,
            Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableRow
        ) {
            collect_out_of_flow_rows(state, c, out, depth + 1);
        }
    }
}

impl<'a> LayoutState<'a> {
    /// Compute cell placements and column min/max/percentage constraints.
    fn compute_table_columns(
        &mut self,
        rows: &[RowInfo],
        h_space: f32,
        cw: f32,
        depth: u32,
    ) -> TableColumns {
        let num_rows_total = rows.len();
        let mut placements: Vec<CellPlace> = Vec::new();
        let mut occupied: HashSet<(usize, usize)> = HashSet::new();
        let mut num_cols = 1usize;
        for (r, row) in rows.iter().enumerate() {
            let mut c = 0usize;
            for &cell in &row.cells {
                let colspan = parse_span_attr(self, cell, "colspan", 1).min(1000);
                let mut rowspan = state_span(self, cell, "rowspan", 1);
                if rowspan == 0 {
                    rowspan = (num_rows_total - r).max(1);
                }
                rowspan = rowspan.min(1000);
                while occupied.contains(&(r, c)) {
                    c += 1;
                }
                let col = c;
                for rr in r..(r + rowspan).min(num_rows_total.max(r + rowspan)) {
                    for cc in col..col + colspan {
                        occupied.insert((rr, cc));
                    }
                }
                num_cols = num_cols.max(col + colspan);
                placements.push(CellPlace {
                    box_id: cell,
                    row: r,
                    col,
                    colspan,
                    rowspan,
                });
                c = col + colspan;
            }
        }
        let mut col_min = vec![0.0f32; num_cols];
        let mut col_max = vec![0.0f32; num_cols];
        let mut col_percent = vec![0.0f32; num_cols];
        let mut cell_intrinsics: Vec<(f32, f32)> = Vec::with_capacity(placements.len());
        for p in &placements {
            let cs = self.boxes[p.box_id as usize].style.clone();
            let (min_c, max_c) = self.intrinsic_width_direct(p.box_id, depth);
            let pad = crate::util::edges_px(cs.padding(), cw);
            let border = crate::util::used_border(&cs);
            let extra = pad.horizontal() + border.horizontal();
            let mut cmax = max_c + extra;
            let mut cmin = min_c + extra;
            match cs.width() {
                LengthValue::Percent(pct) => {
                    let frac = (*pct / 100.0).max(0.0);
                    if frac > 0.0 {
                        let span = p.colspan.min(num_cols - p.col).max(1);
                        let each = frac / span as f32;
                        for slot in &mut col_percent[p.col..p.col + span] {
                            *slot = (*slot).max(each);
                        }
                    }
                }
                _ => {
                    if let Some(w) = crate::util::resolve_len(cs.width(), cw) {
                        let total = match cs.box_sizing() {
                            BoxSizing::BorderBox => w,
                            BoxSizing::ContentBox => w + extra,
                        };
                        cmax = cmax.max(total);
                        cmin = cmin.max(total);
                    }
                }
            }
            cell_intrinsics.push((cmin, cmax));
        }
        // Single-column cells first.
        for (idx, p) in placements.iter().enumerate() {
            if p.colspan == 1 {
                let (cmin, cmax) = cell_intrinsics[idx];
                col_min[p.col] = col_min[p.col].max(cmin);
                col_max[p.col] = col_max[p.col].max(cmax);
            }
        }
        // Colspan cells distribute deficit across spanned columns.
        for (idx, p) in placements.iter().enumerate() {
            if p.colspan <= 1 {
                continue;
            }
            let span = p.colspan.min(num_cols - p.col).max(1);
            let (cmin, cmax) = cell_intrinsics[idx];
            let gaps = h_space * (span - 1) as f32;
            let sum_max: f32 = col_max[p.col..p.col + span].iter().sum();
            if cmax > sum_max + gaps {
                let add = (cmax - sum_max - gaps) / span as f32;
                for w in &mut col_max[p.col..p.col + span] {
                    *w += add;
                }
            }
            let sum_min: f32 = col_min[p.col..p.col + span].iter().sum();
            if cmin > sum_min + gaps {
                let add = (cmin - sum_min - gaps) / span as f32;
                for w in &mut col_min[p.col..p.col + span] {
                    *w += add;
                }
            }
        }
        for c in 0..num_cols {
            col_max[c] = col_max[c].max(col_min[c]);
        }
        TableColumns {
            placements,
            num_cols,
            col_min,
            col_max,
            col_percent,
        }
    }

    /// Lay out table rows, cells and captions. Returns the content height.
    pub(crate) fn layout_table_children(
        &mut self,
        id: BoxId,
        cx: f32,
        cy: f32,
        cw: f32,
        ch_def: Option<f32>,
        style: &Arc<ComputedStyle>,
    ) -> f32 {
        let (h_space, v_space) =
            if matches!(style.box_model.border_collapse, BorderCollapse::Separate) {
                style.box_spacing()
            } else {
                (0.0, 0.0)
            };
        let _ = style.box_model.table_layout;
        let (captions, rows) = collect_rows(self, id);

        // Absolutely positioned table-row children (for example an
        // `position:absolute` icon cell) are out of table flow; queue them so
        // the table's containing-block drain lays them out like any other
        // positioned descendant.
        let mut out_of_flow = Vec::new();
        collect_out_of_flow_rows(self, id, &mut out_of_flow, 0);
        for box_id in out_of_flow {
            let p = PendingAbs {
                box_id,
                static_x: cx,
                static_y: cy,
            };
            if matches!(self.style(box_id).position(), Position::Fixed) {
                self.pending_fixed.push(p);
            } else {
                self.pending_abs.push(p);
            }
        }

        // Layout captions above the table.
        let mut cap_y = cy;
        for cap in &captions {
            let cb = BlockCb {
                x: cx,
                y: cap_y,
                width: cw,
                height: ch_def,
                x_override: None,
                width_override: None,
                height_override: None,
                shrink_to_fit: false,
                collapse_top: false,
                collapse_bottom: false,
            };
            let mut local = FloatCtx::default();
            self.layout_box(*cap, cb, &mut local);
            cap_y = self.boxes[*cap as usize].rect.bottom();
        }
        let captions_total = (cap_y - cy).max(0.0);

        let num_rows_total = rows.len();
        let TableColumns {
            placements,
            num_cols,
            col_min,
            col_max,
            col_percent,
        } = self.compute_table_columns(&rows, h_space, cw, 0);
        if placements.is_empty() {
            return captions_total;
        }
        let spacing_cols = h_space * (num_cols + 1) as f32;
        let avail = (cw - spacing_cols).max(0.0);
        let col_w = distribute_columns(avail, &col_min, &col_max, &col_percent);

        // Lay out each cell at the origin with its final content width.
        let mut cell_heights: Vec<f32> = vec![0.0; placements.len()];
        let mut cell_orig_content_h: Vec<f32> = vec![0.0; placements.len()];
        for (idx, p) in placements.iter().enumerate() {
            let span = p.colspan.min(num_cols - p.col).max(1);
            let cell_border_w =
                col_w[p.col..p.col + span].iter().sum::<f32>() + h_space * (span - 1) as f32;
            let cs = self.boxes[p.box_id as usize].style.clone();
            let pad = crate::util::edges_px(cs.padding(), cell_border_w);
            let border = crate::util::used_border(&cs);
            let content_w = (cell_border_w - pad.horizontal() - border.horizontal()).max(0.0);
            let cell_cb = BlockCb {
                x: 0.0,
                y: 0.0,
                width: content_w,
                height: None,
                x_override: Some(0.0),
                width_override: Some(content_w),
                height_override: None,
                shrink_to_fit: false,
                collapse_top: false,
                collapse_bottom: false,
            };
            let mut local = FloatCtx::default();
            self.layout_box(p.box_id, cell_cb, &mut local);
            let b = &self.boxes[p.box_id as usize];
            cell_heights[idx] = b.rect.height;
            cell_orig_content_h[idx] = b.content_height;
        }

        // Row heights from single-row cells.
        let mut row_h = vec![0.0f32; num_rows_total];
        for (idx, p) in placements.iter().enumerate() {
            if p.rowspan <= 1 && p.row < num_rows_total {
                row_h[p.row] = row_h[p.row].max(cell_heights[idx]);
            }
        }
        // Rowspan cells distribute any deficit across their rows.
        for (idx, p) in placements.iter().enumerate() {
            if p.rowspan <= 1 || p.row >= num_rows_total {
                continue;
            }
            let end = (p.row + p.rowspan).min(num_rows_total).max(p.row + 1);
            let span = end - p.row;
            let gaps = v_space * (span - 1) as f32;
            let available: f32 = row_h[p.row..end].iter().sum::<f32>() + gaps;
            if cell_heights[idx] > available {
                let add = (cell_heights[idx] - available) / span as f32;
                for h in &mut row_h[p.row..end] {
                    *h += add;
                }
            }
        }

        // Row y positions.
        let mut rows_total = 0.0f32;
        let mut row_y = vec![0.0f32; num_rows_total];
        let mut cursor = cy + captions_total;
        for r in 0..num_rows_total {
            cursor += v_space;
            row_y[r] = cursor;
            cursor += row_h[r];
            rows_total += row_h[r] + v_space;
        }
        rows_total += if num_rows_total > 0 { 0.0 } else { v_space };
        let _ = rows_total;
        let table_bottom = if num_rows_total > 0 {
            cursor + v_space
        } else {
            cy + captions_total
        };

        // Position cells and rows.
        let mut col_x_offset = vec![0.0f32; num_cols];
        let mut acc = h_space;
        for c in 0..num_cols {
            col_x_offset[c] = acc;
            acc += col_w[c] + h_space;
        }
        for (idx, p) in placements.iter().enumerate() {
            let span = p.colspan.min(num_cols - p.col).max(1);
            let cell_x = cx + col_x_offset[p.col];
            let cell_border_w =
                col_w[p.col..p.col + span].iter().sum::<f32>() + h_space * (span - 1) as f32;
            let end_row = (p.row + p.rowspan).min(num_rows_total).max(p.row + 1);
            let cell_y = row_y[p.row];
            let cell_h =
                row_h[p.row..end_row].iter().sum::<f32>() + v_space * (end_row - p.row - 1) as f32;
            let (old_x, old_y) = {
                let b = &self.boxes[p.box_id as usize];
                (b.rect.x, b.rect.y)
            };
            {
                let b = &mut self.boxes[p.box_id as usize];
                b.rect.width = cell_border_w.max(0.0);
                b.rect.height = cell_h.max(0.0);
                let inner_h = (cell_h - b.padding.vertical() - b.border.vertical()).max(0.0);
                b.content_height = inner_h;
                b.content_width =
                    (cell_border_w - b.padding.horizontal() - b.border.horizontal()).max(0.0);
            }
            self.translate_subtree(p.box_id, cell_x - old_x, cell_y - old_y);
            // Vertical alignment of cell content.
            let cs = self.boxes[p.box_id as usize].style.clone();
            let inner_h = (cell_h
                - self.boxes[p.box_id as usize].padding.vertical()
                - self.boxes[p.box_id as usize].border.vertical())
            .max(0.0);
            let content_h = cell_orig_content_h[idx];
            let delta = match cs.box_model.vertical_align {
                VerticalAlign::Middle => ((inner_h - content_h) * 0.5).max(0.0),
                VerticalAlign::Bottom => (inner_h - content_h).max(0.0),
                _ => 0.0,
            };
            if delta > 0.0 {
                let children = self.children(p.box_id);
                for ch in children {
                    self.translate_subtree(ch, 0.0, delta);
                }
            }
        }

        // Row and row-group geometry (for hit testing/painting backgrounds).
        for (r, row) in rows.iter().enumerate() {
            if let Some(b) = self.boxes.get_mut(row.row as usize) {
                b.rect = Rect::new(
                    cx + h_space,
                    row_y[r],
                    (cw - 2.0 * h_space).max(0.0),
                    row_h[r],
                );
                b.content_width = b.rect.width;
                b.content_height = row_h[r];
                b.laid_out = true;
            }
        }
        // Group rectangles union their rows.
        let mut group_rows: Vec<(BoxId, usize, usize)> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            if let Some(g) = row.group {
                if let Some(entry) = group_rows.iter_mut().find(|e| e.0 == g) {
                    entry.2 = r;
                } else {
                    group_rows.push((g, r, r));
                }
            }
        }
        for (g, first, last) in group_rows {
            let y0 = row_y[first];
            let y1 = row_y[last] + row_h[last];
            if let Some(b) = self.boxes.get_mut(g as usize) {
                b.rect = Rect::new(
                    cx + h_space,
                    y0,
                    (cw - 2.0 * h_space).max(0.0),
                    (y1 - y0).max(0.0),
                );
                b.content_width = b.rect.width;
                b.content_height = b.rect.height;
                b.laid_out = true;
            }
        }

        // Mark row/group boxes' children relationships already set; update parent rects.
        self.mark_table_descendants_laid(id);
        let _ = TableLayout::Auto;
        let _ = LengthValue::Auto;
        let _ = EdgeSizes::ZERO;

        (table_bottom - cy).max(0.0)
    }

    fn mark_table_descendants_laid(&mut self, id: BoxId) {
        let mut stack = vec![id];
        let mut guard = 0usize;
        let limit = self.boxes.len().saturating_add(16);
        while let Some(cur) = stack.pop() {
            guard += 1;
            if guard > limit {
                break;
            }
            let Some(b) = self.boxes.get_mut(cur as usize) else {
                continue;
            };
            if matches!(b.display, Display::TableColumn | Display::TableColumnGroup) {
                b.laid_out = true;
            }
            for &child in &b.children {
                stack.push(child);
            }
        }
    }

    pub(crate) fn intrinsic_width_direct(&mut self, id: BoxId, depth: u32) -> (f32, f32) {
        self.intrinsic_width_depth_pub(id, depth)
    }
}

fn distribute_columns(
    avail: f32,
    col_min: &[f32],
    col_max: &[f32],
    col_percent: &[f32],
) -> Vec<f32> {
    let n = col_min.len();
    if n == 0 {
        return Vec::new();
    }
    let avail = avail.max(0.0);
    let mut widths = vec![0.0f32; n];
    let mut percent_indices: Vec<usize> = Vec::new();
    let mut auto_indices: Vec<usize> = Vec::new();
    let mut percent_sum = 0.0f32;
    for c in 0..n {
        let p = col_percent.get(c).copied().unwrap_or(0.0);
        if p > 0.0 {
            percent_indices.push(c);
            let w = col_min[c].max(p * avail);
            widths[c] = w;
            percent_sum += w;
        } else {
            auto_indices.push(c);
        }
    }
    if !auto_indices.is_empty() {
        let auto_min_sum: f32 = auto_indices.iter().map(|&c| col_min[c]).sum();
        if percent_sum + auto_min_sum > avail + 0.01 && !percent_indices.is_empty() {
            let target = (avail - auto_min_sum).max(0.0);
            shrink_to_target(&mut widths, &percent_indices, col_min, target);
            percent_sum = percent_indices.iter().map(|&c| widths[c]).sum();
        }
        let remaining = (avail - percent_sum).max(0.0);
        let auto_min_sum: f32 = auto_indices.iter().map(|&c| col_min[c]).sum();
        let auto_max_sum: f32 = auto_indices.iter().map(|&c| col_max[c]).sum();
        if remaining >= auto_max_sum {
            let extra = remaining - auto_max_sum;
            if auto_max_sum > 0.0 {
                for &c in &auto_indices {
                    widths[c] = col_max[c] + extra * (col_max[c] / auto_max_sum);
                }
            } else {
                let each = extra / auto_indices.len() as f32;
                for &c in &auto_indices {
                    widths[c] = col_max[c] + each;
                }
            }
        } else if remaining >= auto_min_sum {
            let extra = remaining - auto_min_sum;
            let diff_sum: f32 = auto_indices
                .iter()
                .map(|&c| (col_max[c] - col_min[c]).max(0.0))
                .sum();
            if diff_sum > 0.0 {
                for &c in &auto_indices {
                    widths[c] =
                        col_min[c] + extra * ((col_max[c] - col_min[c]).max(0.0) / diff_sum);
                }
            } else {
                let each = extra / auto_indices.len() as f32;
                for &c in &auto_indices {
                    widths[c] = col_min[c] + each;
                }
            }
        } else if auto_min_sum > 0.0 {
            let scale = remaining / auto_min_sum;
            for &c in &auto_indices {
                widths[c] = col_min[c] * scale;
            }
        }
    } else if percent_sum > 0.0 {
        if percent_sum < avail {
            let extra = avail - percent_sum;
            for &c in &percent_indices {
                widths[c] += extra * (widths[c] / percent_sum);
            }
        } else if percent_sum > avail {
            shrink_to_target(&mut widths, &percent_indices, col_min, avail);
        }
    }
    widths
}

fn shrink_to_target(widths: &mut [f32], indices: &[usize], col_min: &[f32], target: f32) {
    let target = target.max(0.0);
    let total: f32 = indices.iter().map(|&c| widths[c]).sum();
    if total <= target || total <= 0.0 {
        return;
    }
    let excess = total - target;
    let reducible: f32 = indices
        .iter()
        .map(|&c| (widths[c] - col_min[c]).max(0.0))
        .sum();
    if reducible >= excess && reducible > 0.0 {
        for &c in indices {
            let red = (widths[c] - col_min[c]).max(0.0);
            widths[c] -= excess * (red / reducible);
        }
    } else {
        for &c in indices {
            widths[c] = col_min[c];
        }
        let min_total: f32 = indices.iter().map(|&c| widths[c]).sum();
        if min_total > target && min_total > 0.0 {
            let scale = target / min_total;
            for &c in indices {
                widths[c] *= scale;
            }
        }
    }
}

fn state_span(state: &LayoutState<'_>, cell: BoxId, attr: &str, default: usize) -> usize {
    let node = state.boxes[cell as usize].node;
    state
        .dom
        .get_attribute(node, attr)
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(default)
}
