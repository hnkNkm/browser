//! Flexbox Level 1 layout (row/column, wrap, grow/shrink, alignment, gap).

use std::sync::Arc;

use browser_common::{EdgeSizes, Rect};
use browser_css::{
    AlignContent, AlignItems, AlignSelf, BoxSizing, ComputedStyle, FlexDirection, FlexWrap,
    JustifyContent, LengthValue,
};

use crate::boxtree::BoxId;
use crate::state::{BlockCb, FloatCtx, LayoutState, PendingAbs};
use crate::util::{
    edges_px, is_block_level_display, is_out_of_flow, line_height_px, resolve_len, used_border,
};

#[derive(Clone)]
struct FlexItem {
    box_id: BoxId,
    margin: EdgeSizes,
    pad: EdgeSizes,
    border: EdgeSizes,
    grow: f32,
    shrink: f32,
    base_outer: f32,
    main_outer: f32,
    min_outer: Option<f32>,
    max_outer: Option<f32>,
    align: AlignSelf,
    align_items: AlignItems,
    order: i32,
    original: usize,
    // Layout overrides determined per axis.
    content_w: f32,
    content_h_override: Option<f32>,
    actual_outer_cross: f32,
    main_pos: f32,
    auto_main_start: bool,
    auto_main_end: bool,
    width_known: bool,
    cross_size_definite: bool,
}

impl FlexItem {
    fn is_stretch(&self) -> bool {
        match self.align {
            AlignSelf::Auto => matches!(self.align_items, AlignItems::Stretch),
            AlignSelf::Stretch => true,
            _ => false,
        }
    }

    fn effective_align(&self) -> AlignSelf {
        match self.align {
            AlignSelf::Auto => match self.align_items {
                AlignItems::Stretch => AlignSelf::Stretch,
                AlignItems::FlexStart | AlignItems::Start | AlignItems::SelfStart => {
                    AlignSelf::FlexStart
                }
                AlignItems::FlexEnd | AlignItems::End | AlignItems::SelfEnd => AlignSelf::FlexEnd,
                AlignItems::Center => AlignSelf::Center,
                AlignItems::Baseline => AlignSelf::Baseline,
            },
            other => other,
        }
    }
}

struct FlexLine {
    items: Vec<usize>,
    used_main: f32,
    cross: f32,
}

impl<'a> LayoutState<'a> {
    /// Estimate a box's auto content height for a given content width.
    pub(crate) fn estimate_auto_height(&mut self, id: BoxId, content_width: f32) -> f32 {
        self.estimate_auto_height_depth(id, content_width, 0)
    }

    fn estimate_auto_height_depth(&mut self, id: BoxId, content_width: f32, depth: u32) -> f32 {
        if depth > 64 {
            return 0.0;
        }
        let Some(b) = self.boxes.get(id as usize) else {
            return 0.0;
        };
        let style = Arc::clone(&b.style);
        let kind = b.kind;
        let display = b.display;
        if kind == crate::boxtree::BoxKind::Text {
            let text = self.boxes[id as usize].text.clone().unwrap_or_default();
            let ts = crate::util::gfx_text_style(&style);
            let wrap = !matches!(
                style.white_space(),
                browser_css::WhiteSpace::Nowrap | browser_css::WhiteSpace::Pre
            );
            let max_w = if wrap {
                Some(content_width.max(0.0))
            } else {
                None
            };
            let size = self.text.measure_paragraph(&text, &ts, max_w);
            let lh = line_height_px(&style);
            return size.height.max(lh);
        }
        if self.is_leaf(id) {
            if let Some(h) = self.specified_content_height(&style, None) {
                return h;
            }
            if let Some((_, ih)) = self.leaf_content_size(id) {
                return ih;
            }
            return 0.0;
        }
        if let Some(h) = self.specified_content_height(&style, None) {
            return h;
        }
        if matches!(
            display,
            browser_css::Display::Flex | browser_css::Display::InlineFlex
        ) {
            let row = matches!(
                style.flex.direction,
                FlexDirection::Row | FlexDirection::RowReverse
            );
            let children = self.children(id);
            let mut total = 0.0f32;
            let mut max_h = 0.0f32;
            for c in children {
                let cs = &self.boxes[c as usize].style;
                if is_out_of_flow(cs) {
                    continue;
                }
                let pad = edges_px(cs.padding(), content_width);
                let border = used_border(cs);
                let margins = edges_px(cs.margin(), content_width);
                let cw =
                    (content_width - pad.horizontal() - border.horizontal() - margins.horizontal())
                        .max(0.0);
                let h = self.estimate_auto_height_depth(c, cw, depth + 1)
                    + pad.vertical()
                    + border.vertical()
                    + margins.vertical();
                if row {
                    max_h = max_h.max(h);
                } else {
                    total += h;
                }
            }
            return if row { max_h } else { total };
        }
        if matches!(
            display,
            browser_css::Display::Grid | browser_css::Display::InlineGrid
        ) {
            let children = self.children(id);
            let mut total = 0.0f32;
            let mut max_h = 0.0f32;
            for c in children {
                let cs = &self.boxes[c as usize].style;
                if is_out_of_flow(cs) {
                    continue;
                }
                let pad = edges_px(cs.padding(), content_width);
                let border = used_border(cs);
                let margins = edges_px(cs.margin(), content_width);
                let cw =
                    (content_width - pad.horizontal() - border.horizontal() - margins.horizontal())
                        .max(0.0);
                let h = self.estimate_auto_height_depth(c, cw, depth + 1)
                    + pad.vertical()
                    + border.vertical()
                    + margins.vertical();
                max_h = max_h.max(h);
                total += h;
            }
            return max_h.max(total / 2.0);
        }
        // Block container: sum block children; inline runs contribute their max height.
        let children = self.children(id);
        let mut total = 0.0f32;
        let mut inline_max = 0.0f32;
        let mut has_inline = false;
        for c in children {
            let (cs, cdisp, is_text) = {
                let cb = &self.boxes[c as usize];
                (Arc::clone(&cb.style), cb.display, cb.is_text())
            };
            if is_out_of_flow(&cs) {
                continue;
            }
            let pad = edges_px(cs.padding(), content_width);
            let border = used_border(&cs);
            let margins = edges_px(cs.margin(), content_width);
            if !is_text && is_block_level_display(cdisp) {
                if has_inline {
                    total += inline_max;
                    inline_max = 0.0;
                    has_inline = false;
                }
                let cw =
                    (content_width - pad.horizontal() - border.horizontal() - margins.horizontal())
                        .max(0.0);
                total += self.estimate_auto_height_depth(c, cw, depth + 1)
                    + pad.vertical()
                    + border.vertical()
                    + margins.vertical();
            } else {
                let cw =
                    (content_width - pad.horizontal() - border.horizontal() - margins.horizontal())
                        .max(0.0);
                let h = self.estimate_auto_height_depth(c, cw, depth + 1)
                    + pad.vertical()
                    + border.vertical();
                inline_max = inline_max.max(h);
                has_inline = true;
            }
        }
        if has_inline {
            total += inline_max;
        }
        total.max(0.0)
    }

    /// Lay out the flex items of container `id`. Returns the auto content height.
    pub(crate) fn layout_flex_children(
        &mut self,
        id: BoxId,
        cx: f32,
        cy: f32,
        cw: f32,
        ch_def: Option<f32>,
        style: &Arc<ComputedStyle>,
    ) -> f32 {
        let dir = style.flex.direction;
        let is_row = matches!(dir, FlexDirection::Row | FlexDirection::RowReverse);
        let reverse_main = matches!(
            dir,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        );
        let wrap = style.flex.wrap;
        let can_wrap = !matches!(wrap, FlexWrap::Nowrap);
        let wrap_reverse = matches!(wrap, FlexWrap::WrapReverse);

        let row_gap = resolve_len(&style.flex.row_gap, ch_def.unwrap_or(cw))
            .unwrap_or(0.0)
            .max(0.0);
        let col_gap = resolve_len(&style.flex.column_gap, cw)
            .unwrap_or(0.0)
            .max(0.0);
        let main_gap = if is_row { col_gap } else { row_gap };
        let cross_gap = if is_row { row_gap } else { col_gap };

        let children = self.children(id);
        let mut items: Vec<FlexItem> = Vec::new();
        let mut pending_abs_local: Vec<PendingAbs> = Vec::new();

        for c in children {
            let (cs, cdisp) = {
                let cb = &self.boxes[c as usize];
                (Arc::clone(&cb.style), cb.display)
            };
            if is_out_of_flow(&cs) {
                let p = PendingAbs {
                    box_id: c,
                    static_x: cx,
                    static_y: cy,
                };
                if matches!(cs.position(), browser_css::Position::Fixed) {
                    self.pending_fixed.push(p);
                } else {
                    pending_abs_local.push(p);
                }
                continue;
            }
            let _ = cdisp;
            let margins = edges_px(cs.margin(), cw);
            let pad = edges_px(cs.padding(), cw);
            let border = used_border(&cs);
            let m = cs.margin();
            let (auto_main_start, auto_main_end) = if is_row {
                (
                    crate::util::is_auto(&m.left),
                    crate::util::is_auto(&m.right),
                )
            } else {
                (
                    crate::util::is_auto(&m.top),
                    crate::util::is_auto(&m.bottom),
                )
            };
            let align = cs.flex.align_self;
            let align_items = style.flex.align_items;
            let item_pad_border_main = if is_row {
                pad.horizontal() + border.horizontal()
            } else {
                pad.vertical() + border.vertical()
            };
            let item_margin_main = if is_row {
                margins.horizontal()
            } else {
                margins.vertical()
            };
            let cb_main = if is_row { cw } else { ch_def.unwrap_or(0.0) };

            // Compute the flex base size as an outer margin-box main size.
            let basis_def = resolve_len(&cs.flex.basis, cb_main);
            let main_prop = if is_row { cs.width() } else { cs.height() };
            let main_prop_def = resolve_len(main_prop, cb_main);
            let border_box = matches!(cs.box_sizing(), BoxSizing::BorderBox);
            let to_outer = |v: f32| -> f32 {
                if border_box {
                    v + item_margin_main
                } else {
                    v + item_pad_border_main + item_margin_main
                }
            };
            let base_outer = if let Some(b) = basis_def {
                to_outer(b.max(0.0))
            } else if let Some(m) = main_prop_def {
                to_outer(m.max(0.0))
            } else if is_row {
                let (_, max_c) = self.intrinsic_width(c);
                max_c + item_pad_border_main + item_margin_main
            } else {
                // Column with auto height: estimate content height at resolved cross width.
                let stretch = match align {
                    AlignSelf::Auto => matches!(align_items, AlignItems::Stretch),
                    AlignSelf::Stretch => true,
                    _ => false,
                };
                let inner_avail = (cw - margins.horizontal()).max(0.0);
                let leaf_sz = self.leaf_content_size(c);
                let intr = if stretch || cs.width().is_definite() {
                    (0.0, 0.0)
                } else {
                    self.intrinsic_width(c)
                };
                let wr = self.resolve_width(&cs, cw, inner_avail, !stretch, leaf_sz, intr, None);
                let content_h = self.estimate_auto_height(c, wr.content_w);
                content_h + pad.vertical() + border.vertical() + margins.vertical()
            };

            // Min/max main-axis constraints (outer margin-box sizes).
            let (min_prop, max_prop) = if is_row {
                (
                    cs.box_model.min_width.clone(),
                    cs.box_model.max_width.clone(),
                )
            } else {
                (
                    cs.box_model.min_height.clone(),
                    cs.box_model.max_height.clone(),
                )
            };
            let min_outer = resolve_len(&min_prop, cb_main).map(|v| to_outer(v.max(0.0)));
            let max_outer = resolve_len(&max_prop, cb_main).map(|v| to_outer(v.max(0.0)));
            let mut hyp = base_outer;
            if let Some(min) = min_outer {
                hyp = hyp.max(min);
            }
            if let Some(max) = max_outer {
                hyp = hyp.min(max);
            }
            hyp = hyp.max(0.0);

            items.push(FlexItem {
                box_id: c,
                margin: margins,
                pad,
                border,
                grow: if cs.flex.grow.is_finite() && cs.flex.grow > 0.0 {
                    cs.flex.grow
                } else {
                    0.0
                },
                shrink: if cs.flex.shrink.is_finite() && cs.flex.shrink >= 0.0 {
                    cs.flex.shrink
                } else {
                    1.0
                },
                base_outer: base_outer.max(0.0),
                main_outer: hyp,
                min_outer,
                max_outer,
                align,
                align_items,
                order: cs.flex.order,
                original: items.len(),
                content_w: 0.0,
                content_h_override: None,
                actual_outer_cross: 0.0,
                main_pos: 0.0,
                auto_main_start,
                auto_main_end,
                width_known: false,
                cross_size_definite: false,
            });
        }

        // Stable sort by order, then document order.
        items.sort_by_key(|it| (it.order, it.original));

        if items.is_empty() {
            for p in pending_abs_local {
                self.pending_abs.push(p);
            }
            return 0.0;
        }

        // Container main size.
        let container_main = if is_row {
            cw
        } else {
            match ch_def {
                Some(h) => h,
                None => {
                    // Auto height: no free space for grow; lines fit content.
                    let total: f32 = items.iter().map(|it| it.main_outer).sum::<f32>()
                        + main_gap * (items.len().saturating_sub(1)) as f32;
                    total
                }
            }
        };

        // Split into flex lines.
        let mut lines: Vec<FlexLine> = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        let mut used = 0.0f32;
        let main_limit = if is_row {
            cw
        } else {
            ch_def.unwrap_or(f32::INFINITY)
        };
        for (i, it) in items.iter().enumerate() {
            let outer = it.main_outer;
            let needs_new =
                can_wrap && !current.is_empty() && used + main_gap + outer > main_limit + 0.01;
            if needs_new {
                lines.push(FlexLine {
                    items: std::mem::take(&mut current),
                    used_main: used,
                    cross: 0.0,
                });
                used = 0.0;
            }
            if !current.is_empty() {
                used += main_gap;
            }
            used += outer;
            current.push(i);
        }
        if !current.is_empty() {
            lines.push(FlexLine {
                items: current,
                used_main: used,
                cross: 0.0,
            });
        }

        // Resolve flexible lengths per line.
        for line in &mut lines {
            let gaps = main_gap * (line.items.len().saturating_sub(1)) as f32;
            let hyp_sum: f32 = line.items.iter().map(|&i| items[i].main_outer).sum();
            let free = container_main - hyp_sum - gaps;
            if free > 0.0 {
                let total_grow: f32 = line.items.iter().map(|&i| items[i].grow).sum();
                if total_grow > 0.0 {
                    for &i in &line.items {
                        let it = &mut items[i];
                        let mut target = it.main_outer + free * (it.grow / total_grow);
                        if let Some(min) = it.min_outer {
                            target = target.max(min);
                        }
                        if let Some(max) = it.max_outer {
                            target = target.min(max);
                        }
                        it.main_outer = target.max(0.0);
                    }
                }
            } else if free < 0.0 {
                let total_scaled: f32 = line
                    .items
                    .iter()
                    .map(|&i| items[i].shrink * items[i].base_outer.max(0.0))
                    .sum();
                if total_scaled > 0.0 {
                    for &i in &line.items {
                        let it = &mut items[i];
                        let scaled = it.shrink * it.base_outer.max(0.0);
                        let mut target = it.base_outer + free * (scaled / total_scaled);
                        if let Some(min) = it.min_outer {
                            target = target.max(min);
                        }
                        if let Some(max) = it.max_outer {
                            target = target.min(max);
                        }
                        it.main_outer = target.max(0.0);
                    }
                }
            }
            line.used_main = line.items.iter().map(|&i| items[i].main_outer).sum::<f32>() + gaps;
        }

        // Position items along the main axis within each line.
        let align_lines = style.flex.align_content;
        for line in &mut lines {
            let _gaps = main_gap * (line.items.len().saturating_sub(1)) as f32;
            let line_container_main = if is_row || ch_def.is_some() {
                container_main
            } else {
                line.used_main
            };
            let mut free = (line_container_main - line.used_main).max(0.0);
            // Auto main margins absorb free space first.
            let auto_count: usize = line
                .items
                .iter()
                .map(|&i| {
                    usize::from(items[i].auto_main_start) + usize::from(items[i].auto_main_end)
                })
                .sum();
            let auto_share = if auto_count > 0 && free > 0.0 {
                free / auto_count as f32
            } else {
                0.0
            };
            if auto_share > 0.0 {
                free = 0.0;
            }
            let mut justify_extra = 0.0f32;
            let mut start = 0.0f32;
            let n = line.items.len();
            match style.flex.justify_content {
                JustifyContent::FlexStart | JustifyContent::Start | JustifyContent::Left => {}
                JustifyContent::FlexEnd | JustifyContent::End | JustifyContent::Right => {
                    start += free;
                }
                JustifyContent::Center => start += free / 2.0,
                JustifyContent::SpaceBetween => {
                    if n > 1 {
                        justify_extra = free / (n - 1) as f32;
                    }
                }
                JustifyContent::SpaceAround => {
                    if n > 0 {
                        justify_extra = free / n as f32;
                        start += justify_extra / 2.0;
                    }
                }
                JustifyContent::SpaceEvenly => {
                    if n > 0 {
                        justify_extra = free / (n + 1) as f32;
                        start += justify_extra;
                    }
                }
            }
            let mut pos = start;
            for &i in &line.items {
                let it = &mut items[i];
                if it.auto_main_start {
                    pos += auto_share;
                }
                it.main_pos = pos;
                pos += it.main_outer;
                if it.auto_main_end {
                    pos += auto_share;
                }
                pos += main_gap + justify_extra;
            }
            if reverse_main {
                for &i in &line.items {
                    let it = &mut items[i];
                    it.main_pos = (line_container_main - (it.main_pos + it.main_outer)).max(0.0);
                }
            }
        }

        // Cross-axis layout & alignment.
        let total_main_height;
        if is_row {
            // Determine each line's cross (height).
            for line in &mut lines {
                let mut line_cross = 0.0f32;
                for &i in &line.items {
                    let it = &mut items[i];
                    let content_w = (it.main_outer
                        - it.margin.left
                        - it.margin.right
                        - it.pad.horizontal()
                        - it.border.horizontal())
                    .max(0.0);
                    it.content_w = content_w;
                    it.width_known = true;
                    let h_def = resolve_len(
                        self.boxes[it.box_id as usize].style.height(),
                        ch_def.unwrap_or(0.0),
                    );
                    it.cross_size_definite = h_def.is_some();
                    if it.is_stretch() && h_def.is_none() {
                        // Stretch height uses the line cross size; compute from content estimate.
                        let est = self.estimate_auto_height(it.box_id, content_w)
                            + it.pad.vertical()
                            + it.border.vertical()
                            + it.margin.vertical();
                        line_cross = line_cross.max(est);
                    } else if let Some(h) = h_def {
                        let cs = Arc::clone(&self.boxes[it.box_id as usize].style);
                        let border_box = matches!(cs.box_sizing(), BoxSizing::BorderBox);
                        let h_total = if border_box {
                            h
                        } else {
                            h + it.pad.vertical() + it.border.vertical()
                        };
                        line_cross = line_cross.max(h_total + it.margin.vertical());
                    } else {
                        let est = self.estimate_auto_height(it.box_id, content_w)
                            + it.pad.vertical()
                            + it.border.vertical()
                            + it.margin.vertical();
                        line_cross = line_cross.max(est);
                    }
                }
                line.cross = line_cross.max(0.0);
            }
            if lines.len() == 1 {
                if let Some(h) = ch_def {
                    lines[0].cross = h.max(lines[0].cross.min(h)).max(0.0);
                    lines[0].cross = h;
                }
            }
            // Cross-axis positions of lines (align-content for multi-line).
            let mut lines_total: f32 = lines.iter().map(|l| l.cross).sum::<f32>()
                + cross_gap * (lines.len().saturating_sub(1)) as f32;
            if lines.len() > 1 && matches!(align_lines, AlignContent::Stretch) {
                if let Some(h) = ch_def {
                    let free = (h - lines_total).max(0.0);
                    if free > 0.0 {
                        let add = free / lines.len() as f32;
                        for l in &mut lines {
                            l.cross += add;
                        }
                        lines_total = h;
                    }
                }
            }
            let container_cross = ch_def.unwrap_or(lines_total);
            let free_cross = (container_cross - lines_total).max(0.0);
            let nlines = lines.len();
            let (line_start, line_extra) = if nlines > 1 {
                match align_lines {
                    AlignContent::FlexStart | AlignContent::Start | AlignContent::Stretch => {
                        (0.0f32, 0.0f32)
                    }
                    AlignContent::FlexEnd | AlignContent::End => (free_cross, 0.0),
                    AlignContent::Center => (free_cross / 2.0, 0.0),
                    AlignContent::SpaceBetween => (0.0, free_cross / (nlines - 1) as f32),
                    AlignContent::SpaceAround => {
                        let e = free_cross / nlines as f32;
                        (e / 2.0, e)
                    }
                    AlignContent::SpaceEvenly => {
                        let e = free_cross / (nlines + 1) as f32;
                        (e, e)
                    }
                }
            } else {
                (0.0, 0.0)
            };
            let mut line_tops = vec![0.0f32; nlines];
            let mut line_cursor = line_start;
            for li in 0..nlines {
                line_tops[li] = line_cursor;
                line_cursor += lines[li].cross + cross_gap + line_extra;
            }
            if wrap_reverse {
                for li in 0..nlines {
                    line_tops[li] = (container_cross - line_tops[li] - lines[li].cross).max(0.0);
                }
            }

            // Lay out each item and apply cross alignment.
            for (li, line) in lines.iter().enumerate() {
                let line_top = cy + line_tops[li];
                let line_cross = line.cross;
                for &i in &line.items {
                    let it = &mut items[i];
                    let mut h_override: Option<f32> = None;
                    if it.is_stretch() && !it.cross_size_definite {
                        let content_h = (line_cross
                            - it.margin.vertical()
                            - it.pad.vertical()
                            - it.border.vertical())
                        .max(0.0);
                        h_override = Some(content_h);
                    }
                    it.content_h_override = h_override;
                    let border_x = cx + it.main_pos + it.margin.left;
                    let border_y = line_top + it.margin.top;
                    let item_cb = BlockCb {
                        x: cx,
                        y: border_y,
                        width: cw,
                        height: ch_def,
                        x_override: Some(border_x),
                        width_override: Some(it.content_w),
                        height_override: h_override,
                        shrink_to_fit: false,
                        collapse_top: false,
                        collapse_bottom: false,
                    };
                    let mut local = FloatCtx::default();
                    self.layout_box(it.box_id, item_cb, &mut local);
                    let (act_w, act_h) = {
                        let b = &self.boxes[it.box_id as usize];
                        (b.rect.width, b.rect.height)
                    };
                    it.actual_outer_cross = act_h + it.margin.vertical();
                    let _ = act_w;
                }
                // Align items in cross axis (start is default).
                for &i in &line.items {
                    let it = &items[i];
                    let free_cross = line_cross - it.actual_outer_cross;
                    let dy = match it.effective_align() {
                        AlignSelf::FlexEnd | AlignSelf::End => free_cross.max(0.0),
                        AlignSelf::Center => (free_cross / 2.0).max(0.0),
                        _ => 0.0,
                    };
                    if dy != 0.0 {
                        self.translate_subtree(it.box_id, 0.0, dy);
                    }
                }
                // Baseline alignment: align first/last baselines among baseline items.
                let mut max_baseline = f32::NEG_INFINITY;
                let mut any_baseline = false;
                for &i in &line.items {
                    if matches!(items[i].effective_align(), AlignSelf::Baseline) {
                        let b = &self.boxes[items[i].box_id as usize];
                        let baseline_abs = b.rect.y + b.baseline;
                        if baseline_abs > max_baseline {
                            max_baseline = baseline_abs;
                        }
                        any_baseline = true;
                    }
                }
                if any_baseline && max_baseline.is_finite() {
                    for &i in &line.items {
                        if matches!(items[i].effective_align(), AlignSelf::Baseline) {
                            let b = &self.boxes[items[i].box_id as usize];
                            let dy = max_baseline - (b.rect.y + b.baseline);
                            if dy.abs() > 0.01 {
                                self.translate_subtree(items[i].box_id, 0.0, dy);
                            }
                        }
                    }
                }
            }
            total_main_height = lines_total;
            for p in pending_abs_local {
                self.pending_abs.push(p);
            }
            total_main_height
        } else {
            // Column flex: main axis vertical, cross axis horizontal.
            // Determine cross (width) for each item and line cross sizes.
            for line in &mut lines {
                let mut line_cross = 0.0f32;
                for &i in &line.items {
                    let it = &mut items[i];
                    let cs = Arc::clone(&self.boxes[it.box_id as usize].style);
                    let stretch = it.is_stretch();
                    let w_def = resolve_len(cs.width(), cw);
                    let inner_avail = (cw - it.margin.horizontal()).max(0.0);
                    let (content_w, cross_outer) = if let Some(w) = w_def {
                        let border_box = matches!(cs.box_sizing(), BoxSizing::BorderBox);
                        let content = if border_box {
                            (w - it.pad.horizontal() - it.border.horizontal()).max(0.0)
                        } else {
                            w.max(0.0)
                        };
                        (content, w + it.margin.horizontal())
                    } else if stretch {
                        let leaf = self.leaf_content_size(it.box_id);
                        let intrinsic = if leaf.is_none() && !self.is_leaf(it.box_id) {
                            self.intrinsic_width(it.box_id)
                        } else {
                            (0.0, 0.0)
                        };
                        let wr =
                            self.resolve_width(&cs, cw, inner_avail, true, leaf, intrinsic, None);
                        (
                            wr.content_w,
                            wr.content_w
                                + it.pad.horizontal()
                                + it.border.horizontal()
                                + it.margin.horizontal(),
                        )
                    } else {
                        let leaf = self.leaf_content_size(it.box_id);
                        let intrinsic = if leaf.is_none() && !self.is_leaf(it.box_id) {
                            self.intrinsic_width(it.box_id)
                        } else {
                            (0.0, 0.0)
                        };
                        let wr =
                            self.resolve_width(&cs, cw, inner_avail, true, leaf, intrinsic, None);
                        let outer = wr.content_w
                            + it.pad.horizontal()
                            + it.border.horizontal()
                            + it.margin.horizontal();
                        (wr.content_w, outer)
                    };
                    it.content_w = content_w;
                    it.width_known = true;
                    it.actual_outer_cross = cross_outer;
                    it.cross_size_definite = w_def.is_some();
                    line_cross = line_cross.max(cross_outer);
                }
                line.cross = line_cross.max(0.0);
            }
            if lines.len() == 1 {
                lines[0].cross = cw;
            }
            for line in &mut lines {
                for &i in &line.items {
                    let it = &items[i];
                    if it.is_stretch() && !it.cross_size_definite {
                        let content_w = (line.cross
                            - it.margin.horizontal()
                            - it.pad.horizontal()
                            - it.border.horizontal())
                        .max(0.0);
                        items[i].content_w = content_w;
                        items[i].actual_outer_cross = line.cross;
                    }
                }
            }

            // Line cross positions (x) with align-content.
            let mut lines_total: f32 = lines.iter().map(|l| l.cross).sum::<f32>()
                + cross_gap * (lines.len().saturating_sub(1)) as f32;
            let nlines = lines.len();
            if nlines > 1 && matches!(align_lines, AlignContent::Stretch) {
                let free = (cw - lines_total).max(0.0);
                if free > 0.0 {
                    let add = free / nlines as f32;
                    for l in &mut lines {
                        l.cross += add;
                    }
                    lines_total = cw;
                }
            }
            let free_cross = (cw - lines_total).max(0.0);
            let (line_start, line_extra) = if nlines > 1 {
                match align_lines {
                    AlignContent::FlexStart | AlignContent::Start | AlignContent::Stretch => {
                        (0.0f32, 0.0f32)
                    }
                    AlignContent::FlexEnd | AlignContent::End => (free_cross, 0.0),
                    AlignContent::Center => (free_cross / 2.0, 0.0),
                    AlignContent::SpaceBetween => (0.0, free_cross / (nlines - 1) as f32),
                    AlignContent::SpaceAround => {
                        let e = free_cross / nlines as f32;
                        (e / 2.0, e)
                    }
                    AlignContent::SpaceEvenly => {
                        let e = free_cross / (nlines + 1) as f32;
                        (e, e)
                    }
                }
            } else {
                (0.0, 0.0)
            };
            let mut line_lefts = vec![0.0f32; nlines];
            let mut cross_cursor = line_start;
            for li in 0..nlines {
                line_lefts[li] = cross_cursor;
                cross_cursor += lines[li].cross + cross_gap + line_extra;
            }
            if wrap_reverse {
                for li in 0..nlines {
                    line_lefts[li] = (cw - line_lefts[li] - lines[li].cross).max(0.0);
                }
            }

            let mut max_main_height = 0.0f32;
            for (li, line) in lines.iter().enumerate() {
                let line_left = cx + line_lefts[li];
                let line_main_container = if ch_def.is_some() {
                    ch_def.unwrap_or(0.0)
                } else {
                    line.used_main
                };
                let _gaps = main_gap * (line.items.len().saturating_sub(1)) as f32;
                let mut free = (line_main_container - line.used_main).max(0.0);
                let auto_count: usize = line
                    .items
                    .iter()
                    .map(|&i| {
                        usize::from(items[i].auto_main_start) + usize::from(items[i].auto_main_end)
                    })
                    .sum();
                let auto_share = if auto_count > 0 && free > 0.0 {
                    free / auto_count as f32
                } else {
                    0.0
                };
                if auto_share > 0.0 {
                    free = 0.0;
                }
                let mut justify_extra = 0.0f32;
                let mut start = 0.0f32;
                let n = line.items.len();
                match style.flex.justify_content {
                    JustifyContent::FlexStart | JustifyContent::Start | JustifyContent::Left => {}
                    JustifyContent::FlexEnd | JustifyContent::End | JustifyContent::Right => {
                        start += free;
                    }
                    JustifyContent::Center => start += free / 2.0,
                    JustifyContent::SpaceBetween => {
                        if n > 1 {
                            justify_extra = free / (n - 1) as f32;
                        }
                    }
                    JustifyContent::SpaceAround => {
                        if n > 0 {
                            justify_extra = free / n as f32;
                            start += justify_extra / 2.0;
                        }
                    }
                    JustifyContent::SpaceEvenly => {
                        if n > 0 {
                            justify_extra = free / (n + 1) as f32;
                            start += justify_extra;
                        }
                    }
                }
                let mut pos = start;
                for &i in &line.items {
                    let it = &mut items[i];
                    if it.auto_main_start {
                        pos += auto_share;
                    }
                    let rel = pos;
                    pos += it.main_outer;
                    if it.auto_main_end {
                        pos += auto_share;
                    }
                    pos += main_gap + justify_extra;
                    let rel_final = if reverse_main {
                        (line_main_container - (rel + it.main_outer)).max(0.0)
                    } else {
                        rel
                    };
                    let border_y = cy + rel_final + it.margin.top;
                    let content_h = (it.main_outer
                        - it.margin.vertical()
                        - it.pad.vertical()
                        - it.border.vertical())
                    .max(0.0);
                    let free_x = (line.cross - it.actual_outer_cross).max(0.0);
                    let dx = match it.effective_align() {
                        AlignSelf::FlexEnd | AlignSelf::End => free_x,
                        AlignSelf::Center => free_x / 2.0,
                        _ => 0.0,
                    };
                    let border_x = line_left + dx + it.margin.left;
                    let item_cb = BlockCb {
                        x: cx,
                        y: border_y,
                        width: cw,
                        height: ch_def,
                        x_override: Some(border_x),
                        width_override: Some(it.content_w),
                        height_override: Some(content_h),
                        shrink_to_fit: false,
                        collapse_top: false,
                        collapse_bottom: false,
                    };
                    let mut local = FloatCtx::default();
                    self.layout_box(it.box_id, item_cb, &mut local);
                    let bottom = self.boxes[it.box_id as usize].rect.bottom() + it.margin.bottom;
                    max_main_height = max_main_height.max(bottom - cy);
                }
                max_main_height = max_main_height.max(line.used_main);
            }
            for p in pending_abs_local {
                self.pending_abs.push(p);
            }
            // Container auto height: height of the tallest column (main total).
            if ch_def.is_some() {
                max_main_height
            } else {
                max_main_height.max(line_cross_max(&lines))
            }
        }
    }
}

fn line_cross_max(_lines: &[FlexLine]) -> f32 {
    0.0
}

/// Unused helper to make sure LengthValue import stays meaningful.
#[allow(dead_code)]
fn _len_marker(_v: &LengthValue) {}

#[allow(dead_code)]
fn _rect_marker(_r: Rect) {}
