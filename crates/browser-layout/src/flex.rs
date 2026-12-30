//! Flexbox Level 1 layout (row/column, wrap, grow/shrink, alignment, gap).

use std::sync::Arc;

use browser_common::EdgeSizes;
use browser_css::{
    AlignContent, AlignItems, AlignSelf, BoxSizing, ComputedStyle, FlexDirection, FlexWrap,
    JustifyContent, LengthValue, Overflow,
};

use crate::boxtree::BoxId;
use crate::state::{BlockCb, FloatCtx, LayoutState, PendingAbs};
use crate::util::{
    edges_px, is_auto, is_block_level_display, is_out_of_flow, line_height_px, resolve_len,
    used_border,
};

struct FlexItem {
    box_id: BoxId,
    margin: EdgeSizes,
    pad: EdgeSizes,
    border: EdgeSizes,
    grow: f32,
    shrink: f32,
    base_outer: f32,
    base_inner: f32,
    hyp_outer: f32,
    main_outer: f32,
    min_outer: Option<f32>,
    max_outer: Option<f32>,
    align: AlignSelf,
    align_items: AlignItems,
    order: i32,
    original: usize,
    auto_main_start: bool,
    auto_main_end: bool,
    auto_cross_start: bool,
    auto_cross_end: bool,
    content_w: f32,
    cross_size_definite: bool,
    actual_outer_cross: f32,
    main_pos: f32,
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

/// Resolve a length along an axis whose containing size may be indefinite.
/// Percentages/calc against an indefinite size behave as `auto`.
fn resolve_axis_len(value: &LengthValue, cb: Option<f32>) -> Option<f32> {
    match value {
        LengthValue::Px(px) => Some(*px),
        LengthValue::Percent(p) => cb.map(|c| p * c / 100.0),
        LengthValue::Calc(c) => cb.map(|v| c.resolve(v)),
        LengthValue::Math(e) => cb.map(|v| e.resolve(v)),
        _ => None,
    }
}

fn content_from_len(value: f32, box_sizing: BoxSizing, pad_border: f32) -> f32 {
    match box_sizing {
        BoxSizing::BorderBox => (value - pad_border).max(0.0),
        BoxSizing::ContentBox => value.max(0.0),
    }
}

/// Convert a min/max length into an outer margin-box constraint.
fn outer_constraint(
    value: &LengthValue,
    cb: Option<f32>,
    box_sizing: BoxSizing,
    pad_border: f32,
    margin: f32,
) -> Option<f32> {
    let v = resolve_axis_len(value, cb)?;
    let v = v.max(0.0);
    Some(match box_sizing {
        BoxSizing::BorderBox => v + margin,
        BoxSizing::ContentBox => v + pad_border + margin,
    })
}

fn clamp_outer(v: f32, min: Option<f32>, max: Option<f32>) -> f32 {
    let mut out = v.max(0.0);
    if let Some(max) = max {
        out = out.min(max);
    }
    if let Some(min) = min {
        out = out.max(min);
    }
    out.max(0.0)
}

fn split_lines(
    items: &[FlexItem],
    can_wrap: bool,
    main_limit: f32,
    main_gap: f32,
) -> Vec<FlexLine> {
    let mut lines: Vec<FlexLine> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut used = 0.0f32;
    for (i, it) in items.iter().enumerate() {
        let outer = it.hyp_outer;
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
    lines
}

/// Resolve flexible lengths for one line (CSS Flexbox §9.7) with iterative
/// min/max freezing.
fn resolve_line_flex(
    items: &mut [FlexItem],
    line: &mut FlexLine,
    container_main: f32,
    main_gap: f32,
) {
    let n = line.items.len();
    if n == 0 {
        line.used_main = 0.0;
        return;
    }
    let gaps = main_gap * n.saturating_sub(1) as f32;
    let sum_hyp: f32 = line.items.iter().map(|&i| items[i].hyp_outer).sum();
    let use_grow = sum_hyp + gaps < container_main;
    let mut frozen = vec![false; n];
    let mut target = vec![0.0f32; n];

    for (pos, &i) in line.items.iter().enumerate() {
        let it = &items[i];
        let factor = if use_grow { it.grow } else { it.shrink };
        let freeze = if factor <= 0.0 {
            true
        } else if use_grow {
            it.base_outer > it.hyp_outer + 0.001
        } else {
            it.base_outer < it.hyp_outer - 0.001
        };
        if freeze {
            frozen[pos] = true;
            target[pos] = it.hyp_outer;
        }
    }

    for _ in 0..(n + 2) {
        let mut unfrozen = 0usize;
        let mut sum = 0.0f32;
        for (pos, &i) in line.items.iter().enumerate() {
            if frozen[pos] {
                sum += target[pos];
            } else {
                sum += items[i].base_outer;
                unfrozen += 1;
            }
        }
        if unfrozen == 0 {
            break;
        }
        let free = container_main - sum - gaps;
        let mut total_factor = 0.0f32;
        if use_grow {
            for (pos, &i) in line.items.iter().enumerate() {
                if !frozen[pos] {
                    total_factor += items[i].grow;
                }
            }
        } else {
            for (pos, &i) in line.items.iter().enumerate() {
                if !frozen[pos] {
                    total_factor += items[i].shrink * items[i].base_inner.max(0.0);
                }
            }
        }
        if total_factor <= 0.0 || !free.is_finite() {
            for (pos, &i) in line.items.iter().enumerate() {
                if !frozen[pos] {
                    target[pos] =
                        clamp_outer(items[i].base_outer, items[i].min_outer, items[i].max_outer);
                    frozen[pos] = true;
                }
            }
            break;
        }
        for (pos, &i) in line.items.iter().enumerate() {
            if frozen[pos] {
                continue;
            }
            let it = &items[i];
            let share = if use_grow {
                it.grow / total_factor
            } else {
                it.shrink * it.base_inner.max(0.0) / total_factor
            };
            target[pos] = it.base_outer + free * share;
        }
        let mut violated = vec![false; n];
        let mut any = false;
        for (pos, &i) in line.items.iter().enumerate() {
            if frozen[pos] {
                continue;
            }
            let it = &items[i];
            let clamped = clamp_outer(target[pos], it.min_outer, it.max_outer);
            if (clamped - target[pos]).abs() > 0.001 {
                violated[pos] = true;
                any = true;
            }
            target[pos] = clamped;
        }
        if !any {
            frozen.fill(true);
            break;
        }
        for (f, v) in frozen.iter_mut().zip(violated.iter()) {
            if *v {
                *f = true;
            }
        }
    }

    for (pos, &i) in line.items.iter().enumerate() {
        items[i].main_outer = target[pos].max(0.0);
    }
    line.used_main = line.items.iter().map(|&i| items[i].main_outer).sum::<f32>() + gaps;
}

fn position_main_axis(
    items: &mut [FlexItem],
    line: &mut FlexLine,
    container_main: f32,
    main_gap: f32,
    justify: JustifyContent,
    reverse: bool,
) {
    let free = (container_main - line.used_main).max(0.0);
    let auto_count: usize = line
        .items
        .iter()
        .map(|&i| usize::from(items[i].auto_main_start) + usize::from(items[i].auto_main_end))
        .sum();
    let auto_share = if auto_count > 0 && free > 0.0 {
        free / auto_count as f32
    } else {
        0.0
    };
    let free_after = if auto_share > 0.0 { 0.0 } else { free };
    let mut justify_extra = 0.0f32;
    let mut start = 0.0f32;
    let n = line.items.len();
    match justify {
        JustifyContent::FlexStart | JustifyContent::Start | JustifyContent::Left => {}
        JustifyContent::FlexEnd | JustifyContent::End | JustifyContent::Right => {
            start += free_after;
        }
        JustifyContent::Center => start += free_after / 2.0,
        JustifyContent::SpaceBetween => {
            if n > 1 {
                justify_extra = free_after / (n - 1) as f32;
            }
        }
        JustifyContent::SpaceAround => {
            if n > 0 {
                justify_extra = free_after / n as f32;
                start += justify_extra / 2.0;
            }
        }
        JustifyContent::SpaceEvenly => {
            if n > 0 {
                justify_extra = free_after / (n + 1) as f32;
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
    if reverse {
        for &i in &line.items {
            let it = &mut items[i];
            it.main_pos = (container_main - (it.main_pos + it.main_outer)).max(0.0);
        }
    }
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
        let key_w = if content_width.is_finite() {
            (content_width.clamp(0.0, 1.0e7) * 4.0) as u32
        } else {
            0
        };
        if let Some(&cached) = self.auto_height_cache.get(&(id, key_w)) {
            return cached;
        }
        let result = self.estimate_auto_height_depth_uncached(id, content_width, depth);
        self.auto_height_cache.insert((id, key_w), result);
        result
    }

    fn estimate_auto_height_depth_uncached(
        &mut self,
        id: BoxId,
        content_width: f32,
        depth: u32,
    ) -> f32 {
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
        let children = self.children(id);
        if matches!(
            display,
            browser_css::Display::Flex | browser_css::Display::InlineFlex
        ) {
            let row = matches!(
                style.flex.direction,
                FlexDirection::Row | FlexDirection::RowReverse
            );
            let mut total = 0.0f32;
            let mut max_h = 0.0f32;
            let mut count = 0usize;
            for c in children {
                let cs = Arc::clone(&self.boxes[c as usize].style);
                if is_out_of_flow(&cs) {
                    continue;
                }
                let is_text = self.boxes[c as usize].is_text();
                let (pad, border, margins) = if is_text {
                    (EdgeSizes::ZERO, EdgeSizes::ZERO, EdgeSizes::ZERO)
                } else {
                    (
                        edges_px(cs.padding(), content_width),
                        used_border(&cs),
                        edges_px(cs.margin(), content_width),
                    )
                };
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
                count += 1;
            }
            if row {
                return max_h;
            }
            if count > 1 {
                let gap = resolve_len(&style.flex.row_gap, content_width)
                    .unwrap_or(0.0)
                    .max(0.0);
                total += gap * (count - 1) as f32;
            }
            return total.max(0.0);
        }
        if matches!(
            display,
            browser_css::Display::Grid | browser_css::Display::InlineGrid
        ) {
            let mut total = 0.0f32;
            let mut max_h = 0.0f32;
            for c in children {
                let cs = Arc::clone(&self.boxes[c as usize].style);
                if is_out_of_flow(&cs) {
                    continue;
                }
                let is_text = self.boxes[c as usize].is_text();
                let (pad, border, margins) = if is_text {
                    (EdgeSizes::ZERO, EdgeSizes::ZERO, EdgeSizes::ZERO)
                } else {
                    (
                        edges_px(cs.padding(), content_width),
                        used_border(&cs),
                        edges_px(cs.margin(), content_width),
                    )
                };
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
            if !is_text && is_block_level_display(cdisp) {
                if has_inline {
                    total += inline_max;
                    inline_max = 0.0;
                    has_inline = false;
                }
                let pad = edges_px(cs.padding(), content_width);
                let border = used_border(&cs);
                let margins = edges_px(cs.margin(), content_width);
                let cw =
                    (content_width - pad.horizontal() - border.horizontal() - margins.horizontal())
                        .max(0.0);
                total += self.estimate_auto_height_depth(c, cw, depth + 1)
                    + pad.vertical()
                    + border.vertical()
                    + margins.vertical();
            } else {
                let h = self.estimate_auto_height_depth(c, content_width, depth + 1);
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
        let mut items: Vec<FlexItem> = Vec::with_capacity(children.len());
        let mut pending_abs_local: Vec<PendingAbs> = Vec::new();
        let container_align_items = style.flex.align_items;

        for c in children {
            let cs = self.style(c);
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
            let margins = edges_px(cs.margin(), cw);
            let pad = edges_px(cs.padding(), cw);
            let border = used_border(&cs);
            let m = cs.margin();
            let (auto_main_start, auto_main_end, auto_cross_start, auto_cross_end) = if is_row {
                (
                    is_auto(&m.left),
                    is_auto(&m.right),
                    is_auto(&m.top),
                    is_auto(&m.bottom),
                )
            } else {
                (
                    is_auto(&m.top),
                    is_auto(&m.bottom),
                    is_auto(&m.left),
                    is_auto(&m.right),
                )
            };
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
                base_outer: 0.0,
                base_inner: 0.0,
                hyp_outer: 0.0,
                main_outer: 0.0,
                min_outer: None,
                max_outer: None,
                align: cs.flex.align_self,
                align_items: container_align_items,
                order: cs.flex.order,
                original: items.len(),
                auto_main_start,
                auto_main_end,
                auto_cross_start,
                auto_cross_end,
                content_w: 0.0,
                cross_size_definite: false,
                actual_outer_cross: 0.0,
                main_pos: 0.0,
            });
        }

        // Stable sort by order, then document order.
        items.sort_by_key(|it| (it.order, it.original));

        if items.is_empty() {
            self.pending_abs.append(&mut pending_abs_local);
            return 0.0;
        }

        if is_row {
            self.prepare_row_items(&mut items, cw, ch_def);
            self.layout_row_flex(
                &mut items,
                cx,
                cy,
                cw,
                ch_def,
                style,
                main_gap,
                cross_gap,
                can_wrap,
                wrap_reverse,
                reverse_main,
                &mut pending_abs_local,
            )
        } else {
            self.prepare_col_cross(&mut items, cw, ch_def, can_wrap);
            self.layout_col_flex(
                &mut items,
                cx,
                cy,
                cw,
                ch_def,
                style,
                main_gap,
                cross_gap,
                can_wrap,
                wrap_reverse,
                reverse_main,
                &mut pending_abs_local,
            )
        }
    }

    fn prepare_row_items(&mut self, items: &mut [FlexItem], cw: f32, ch_def: Option<f32>) {
        for it in items.iter_mut() {
            let cs = self.style(it.box_id);
            let pad_h = it.pad.horizontal();
            let border_h = it.border.horizontal();
            let margin_h = it.margin.horizontal();
            let bs = cs.box_sizing();
            let basis = resolve_axis_len(&cs.flex.basis, Some(cw));
            let width_spec = resolve_axis_len(cs.width(), Some(cw));
            let (base_inner, base_outer) = if let Some(b) = basis {
                let content = content_from_len(b, bs, pad_h + border_h);
                (content, content + pad_h + border_h + margin_h)
            } else if let Some(w) = width_spec {
                let content = content_from_len(w, bs, pad_h + border_h);
                (content, content + pad_h + border_h + margin_h)
            } else if let Some((lw, _)) = self.leaf_size_for_cb(it.box_id, &cs, ch_def) {
                let content = lw.max(0.0);
                (content, content + pad_h + border_h + margin_h)
            } else {
                let max_c = self.intrinsic_width(it.box_id).1.max(0.0);
                (max_c, max_c + pad_h + border_h + margin_h)
            };
            let max_outer = outer_constraint(
                &cs.box_model.max_width,
                Some(cw),
                bs,
                pad_h + border_h,
                margin_h,
            );
            let mut min_outer = outer_constraint(
                &cs.box_model.min_width,
                Some(cw),
                bs,
                pad_h + border_h,
                margin_h,
            );
            // CSS Flexbox automatic minimum size: `min-width: auto` uses the
            // content-based minimum (min-content, capped by a definite width
            // and max-width) for non-scrollable items.
            if min_outer.is_none()
                && matches!(cs.box_model.min_width, LengthValue::Auto)
                && matches!(cs.box_model.overflow_x, Overflow::Visible)
                && matches!(cs.box_model.overflow_y, Overflow::Visible)
            {
                let (min_c, _) = self.intrinsic_width(it.box_id);
                let content_min = min_c.max(0.0) + pad_h + border_h + margin_h;
                let mut m = match width_spec {
                    Some(w) => content_min.min(
                        content_from_len(w, bs, pad_h + border_h) + pad_h + border_h + margin_h,
                    ),
                    None => content_min,
                };
                if let Some(max) = max_outer {
                    m = m.min(max);
                }
                min_outer = Some(m);
            }
            it.base_inner = base_inner.max(0.0);
            it.base_outer = base_outer.max(0.0);
            it.hyp_outer = clamp_outer(it.base_outer, min_outer, max_outer);
            it.min_outer = min_outer;
            it.max_outer = max_outer;
            it.main_outer = it.hyp_outer;
            it.cross_size_definite = resolve_axis_len(cs.height(), ch_def).is_some();
        }
    }

    fn prepare_col_cross(
        &mut self,
        items: &mut [FlexItem],
        cw: f32,
        ch_def: Option<f32>,
        can_wrap: bool,
    ) {
        let single_line = !can_wrap || ch_def.is_none();
        for it in items.iter_mut() {
            let cs = self.style(it.box_id);
            let pad_h = it.pad.horizontal();
            let border_h = it.border.horizontal();
            let margin_h = it.margin.horizontal();
            let bs = cs.box_sizing();
            let w_spec = resolve_axis_len(cs.width(), Some(cw));
            let stretch = it.is_stretch() && !it.auto_cross_start && !it.auto_cross_end;
            let content = if let Some(w) = w_spec {
                let c = content_from_len(w, bs, pad_h + border_h);
                crate::state::clamp_width(&cs, c, pad_h, border_h, cw)
            } else if stretch {
                if single_line {
                    crate::state::clamp_width(
                        &cs,
                        (cw - margin_h - pad_h - border_h).max(0.0),
                        pad_h,
                        border_h,
                        cw,
                    )
                } else {
                    let max_c = self.intrinsic_width(it.box_id).1.max(0.0);
                    crate::state::clamp_width(&cs, max_c, pad_h, border_h, cw)
                }
            } else {
                let leaf = self.leaf_size_for_cb(it.box_id, &cs, ch_def);
                let intrinsic = if leaf.is_none() {
                    self.intrinsic_width(it.box_id)
                } else {
                    (0.0, 0.0)
                };
                let inner_avail = (cw - margin_h).max(0.0);
                let wr = self.resolve_width(&cs, cw, inner_avail, true, leaf, intrinsic, None);
                wr.content_w
            };
            it.content_w = content.max(0.0);
            it.actual_outer_cross = it.content_w + pad_h + border_h + margin_h;
            it.cross_size_definite = w_spec.is_some();
        }
    }

    fn align_line_baseline(&mut self, items: &[FlexItem], line_items: &[usize]) {
        let mut max_baseline = f32::NEG_INFINITY;
        let mut any = false;
        for &i in line_items {
            if matches!(items[i].effective_align(), AlignSelf::Baseline) {
                let b = &self.boxes[items[i].box_id as usize];
                max_baseline = max_baseline.max(b.rect.y + b.baseline);
                any = true;
            }
        }
        if any && max_baseline.is_finite() {
            for &i in line_items {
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

    #[allow(clippy::too_many_arguments)]
    fn layout_row_flex(
        &mut self,
        items: &mut [FlexItem],
        cx: f32,
        cy: f32,
        cw: f32,
        ch_def: Option<f32>,
        style: &ComputedStyle,
        main_gap: f32,
        cross_gap: f32,
        can_wrap: bool,
        wrap_reverse: bool,
        reverse_main: bool,
        pending_abs_local: &mut Vec<PendingAbs>,
    ) -> f32 {
        let mut lines = split_lines(items, can_wrap, cw, main_gap);
        for line in &mut lines {
            resolve_line_flex(items, line, cw, main_gap);
            position_main_axis(
                items,
                line,
                cw,
                main_gap,
                style.flex.justify_content,
                reverse_main,
            );
        }
        for it in items.iter_mut() {
            it.content_w = (it.main_outer
                - it.margin.left
                - it.margin.right
                - it.pad.horizontal()
                - it.border.horizontal())
            .max(0.0);
        }

        let align_lines = style.flex.align_content;
        if let Some(h_def) = ch_def
            && lines.len() == 1
        {
            let line_items = &lines[0].items;
            let line_cross = h_def.max(0.0);
            for &i in line_items {
                let it = &items[i];
                let cs = self.style(it.box_id);
                let h_spec = resolve_axis_len(cs.height(), Some(h_def));
                let mut height_override = None;
                if it.is_stretch() && !it.auto_cross_start && !it.auto_cross_end && h_spec.is_none()
                {
                    let pad_v = it.pad.vertical();
                    let border_v = it.border.vertical();
                    let margin_v = it.margin.vertical();
                    let min_outer = outer_constraint(
                        &cs.box_model.min_height,
                        Some(h_def),
                        cs.box_sizing(),
                        pad_v + border_v,
                        margin_v,
                    );
                    let max_outer = outer_constraint(
                        &cs.box_model.max_height,
                        Some(h_def),
                        cs.box_sizing(),
                        pad_v + border_v,
                        margin_v,
                    );
                    let target_outer = clamp_outer(line_cross - margin_v, min_outer, max_outer);
                    let content_h = (target_outer - margin_v - pad_v - border_v).max(0.0);
                    height_override = Some(content_h);
                }
                let border_x = cx + it.main_pos + it.margin.left;
                let border_y = cy + it.margin.top;
                let item_cb = BlockCb {
                    x: cx,
                    y: border_y,
                    width: cw,
                    height: Some(h_def),
                    x_override: Some(border_x),
                    width_override: Some(it.content_w),
                    height_override,
                    shrink_to_fit: false,
                    collapse_top: false,
                    collapse_bottom: false,
                };
                let mut local = FloatCtx::default();
                self.layout_box(it.box_id, item_cb, &mut local);
                let rect_h = self.boxes[it.box_id as usize].rect.height;
                items[i].actual_outer_cross = rect_h + it.margin.vertical();
            }
            for &i in line_items {
                let it = &items[i];
                let free = (line_cross - it.actual_outer_cross).max(0.0);
                let auto_count = usize::from(it.auto_cross_start) + usize::from(it.auto_cross_end);
                let mut dy = 0.0f32;
                if auto_count > 0 && free > 0.0 {
                    let share = free / auto_count as f32;
                    if it.auto_cross_start {
                        dy += share;
                    }
                } else {
                    dy += match it.effective_align() {
                        AlignSelf::FlexEnd | AlignSelf::End => free,
                        AlignSelf::Center => free / 2.0,
                        _ => 0.0,
                    };
                }
                if dy.abs() > 0.01 {
                    self.translate_subtree(it.box_id, 0.0, dy);
                }
            }
            self.align_line_baseline(items, line_items);
            self.pending_abs.append(pending_abs_local);
            return h_def.max(0.0);
        }

        // Auto-height (or multi-line) row flex: lay items out naturally to
        // measure their real cross sizes instead of estimating heights.
        for line in &lines {
            for &i in &line.items {
                let it = &items[i];
                let border_x = cx + it.main_pos + it.margin.left;
                let border_y = cy + it.margin.top;
                let item_cb = BlockCb {
                    x: cx,
                    y: border_y,
                    width: cw,
                    height: ch_def,
                    x_override: Some(border_x),
                    width_override: Some(it.content_w),
                    height_override: None,
                    shrink_to_fit: false,
                    collapse_top: false,
                    collapse_bottom: false,
                };
                let mut local = FloatCtx::default();
                self.layout_box(it.box_id, item_cb, &mut local);
                let rect_h = self.boxes[it.box_id as usize].rect.height;
                items[i].actual_outer_cross = rect_h + it.margin.vertical();
            }
        }
        for line in &mut lines {
            let mut line_cross = 0.0f32;
            for &i in &line.items {
                line_cross = line_cross.max(items[i].actual_outer_cross);
            }
            line.cross = line_cross.max(0.0);
        }

        let mut lines_total: f32 = lines.iter().map(|l| l.cross).sum::<f32>()
            + cross_gap * lines.len().saturating_sub(1) as f32;
        if lines.len() > 1
            && matches!(align_lines, AlignContent::Stretch)
            && let Some(h) = ch_def
        {
            let free = (h - lines_total).max(0.0);
            if free > 0.0 {
                let add = free / lines.len() as f32;
                for l in &mut lines {
                    l.cross += add;
                }
                lines_total = h;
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

        for li in 0..nlines {
            let line_top = line_tops[li];
            let line_cross = lines[li].cross;
            for &i in &lines[li].items {
                let it = &items[i];
                if it.is_stretch()
                    && !it.cross_size_definite
                    && !it.auto_cross_start
                    && !it.auto_cross_end
                {
                    let cs = self.style(it.box_id);
                    let pad_v = it.pad.vertical();
                    let border_v = it.border.vertical();
                    let margin_v = it.margin.vertical();
                    let min_outer = outer_constraint(
                        &cs.box_model.min_height,
                        ch_def,
                        cs.box_sizing(),
                        pad_v + border_v,
                        margin_v,
                    );
                    let max_outer = outer_constraint(
                        &cs.box_model.max_height,
                        ch_def,
                        cs.box_sizing(),
                        pad_v + border_v,
                        margin_v,
                    );
                    let target_outer = clamp_outer(line_cross - margin_v, min_outer, max_outer);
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
                    items[i].actual_outer_cross = border_h + margin_v;
                }
            }
            for &i in &lines[li].items {
                let it = &items[i];
                let free = (line_cross - it.actual_outer_cross).max(0.0);
                let auto_count = usize::from(it.auto_cross_start) + usize::from(it.auto_cross_end);
                let mut offset = 0.0f32;
                if auto_count > 0 && free > 0.0 {
                    let share = free / auto_count as f32;
                    if it.auto_cross_start {
                        offset += share;
                    }
                } else {
                    offset += match it.effective_align() {
                        AlignSelf::FlexEnd | AlignSelf::End => free,
                        AlignSelf::Center => free / 2.0,
                        _ => 0.0,
                    };
                }
                let desired_y = cy + line_top + it.margin.top + offset;
                let current_y = self.boxes[it.box_id as usize].rect.y;
                let dy = desired_y - current_y;
                if dy.abs() > 0.01 {
                    self.translate_subtree(it.box_id, 0.0, dy);
                }
            }
            let line_items = &lines[li].items;
            self.align_line_baseline(items, line_items);
        }
        self.pending_abs.append(pending_abs_local);
        if ch_def.is_some() {
            ch_def.unwrap_or(0.0).max(0.0)
        } else {
            lines_total
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_col_flex(
        &mut self,
        items: &mut [FlexItem],
        cx: f32,
        cy: f32,
        cw: f32,
        ch_def: Option<f32>,
        style: &ComputedStyle,
        main_gap: f32,
        cross_gap: f32,
        can_wrap: bool,
        wrap_reverse: bool,
        reverse_main: bool,
        pending_abs_local: &mut Vec<PendingAbs>,
    ) -> f32 {
        if ch_def.is_none() {
            // Auto-height column: lay items out sequentially at their real
            // content heights (no flex grow/shrink applies without free space).
            let mut pos = 0.0f32;
            for it in items.iter_mut() {
                let cs = self.style(it.box_id);
                let bs = cs.box_sizing();
                let pad_v = it.pad.vertical();
                let border_v = it.border.vertical();
                let margin_v = it.margin.vertical();
                let basis = resolve_axis_len(&cs.flex.basis, None);
                let height_override = basis.map(|b| content_from_len(b, bs, pad_v + border_v));
                let free_x = (cw - it.actual_outer_cross).max(0.0);
                let auto_count = usize::from(it.auto_cross_start) + usize::from(it.auto_cross_end);
                let mut x_extra = 0.0f32;
                if auto_count > 0 && free_x > 0.0 {
                    let share = free_x / auto_count as f32;
                    if it.auto_cross_start {
                        x_extra += share;
                    }
                } else {
                    x_extra += match it.effective_align() {
                        AlignSelf::FlexEnd | AlignSelf::End => free_x,
                        AlignSelf::Center => free_x / 2.0,
                        _ => 0.0,
                    };
                }
                let border_x = cx + x_extra + it.margin.left;
                let border_y = cy + pos + it.margin.top;
                let content_w = it.content_w;
                let item_cb = BlockCb {
                    x: cx,
                    y: border_y,
                    width: cw,
                    height: None,
                    x_override: Some(border_x),
                    width_override: Some(content_w),
                    height_override,
                    shrink_to_fit: false,
                    collapse_top: false,
                    collapse_bottom: false,
                };
                let mut local = FloatCtx::default();
                self.layout_box(it.box_id, item_cb, &mut local);
                let rect_h = self.boxes[it.box_id as usize].rect.height;
                let outer = rect_h + margin_v;
                it.main_outer = outer;
                it.main_pos = pos;
                pos += outer + main_gap;
            }
            let total = if items.is_empty() {
                0.0
            } else {
                (pos - main_gap).max(0.0)
            };
            if reverse_main {
                for it in items.iter() {
                    let final_rel = (total - (it.main_pos + it.main_outer)).max(0.0);
                    let desired_y = cy + final_rel + it.margin.top;
                    let current_y = self.boxes[it.box_id as usize].rect.y;
                    let dy = desired_y - current_y;
                    if dy.abs() > 0.01 {
                        self.translate_subtree(it.box_id, 0.0, dy);
                    }
                }
            }
            self.pending_abs.append(pending_abs_local);
            return total;
        }

        let h_def = ch_def.unwrap_or(0.0);
        for it in items.iter_mut() {
            let cs = self.style(it.box_id);
            let bs = cs.box_sizing();
            let pad_v = it.pad.vertical();
            let border_v = it.border.vertical();
            let margin_v = it.margin.vertical();
            let basis = resolve_axis_len(&cs.flex.basis, Some(h_def));
            let h_spec = resolve_axis_len(cs.height(), Some(h_def));
            let content = if let Some(b) = basis {
                content_from_len(b, bs, pad_v + border_v)
            } else if let Some(h) = h_spec {
                content_from_len(h, bs, pad_v + border_v)
            } else {
                self.estimate_auto_height(it.box_id, it.content_w)
            };
            let base_outer = content + pad_v + border_v + margin_v;
            let min_outer = outer_constraint(
                &cs.box_model.min_height,
                Some(h_def),
                bs,
                pad_v + border_v,
                margin_v,
            );
            let max_outer = outer_constraint(
                &cs.box_model.max_height,
                Some(h_def),
                bs,
                pad_v + border_v,
                margin_v,
            );
            it.base_inner = content.max(0.0);
            it.base_outer = base_outer.max(0.0);
            it.min_outer = min_outer;
            it.max_outer = max_outer;
            it.hyp_outer = clamp_outer(it.base_outer, min_outer, max_outer);
            it.main_outer = it.hyp_outer;
        }

        let mut lines = split_lines(items, can_wrap, h_def, main_gap);
        for line in &mut lines {
            resolve_line_flex(items, line, h_def, main_gap);
        }
        for line in &mut lines {
            let mut cross = 0.0f32;
            for &i in &line.items {
                cross = cross.max(items[i].actual_outer_cross);
            }
            line.cross = cross.max(0.0);
        }
        if lines.len() == 1 {
            lines[0].cross = cw;
        }
        let align_lines = style.flex.align_content;
        let mut lines_total: f32 = lines.iter().map(|l| l.cross).sum::<f32>()
            + cross_gap * lines.len().saturating_sub(1) as f32;
        if lines.len() > 1 && matches!(align_lines, AlignContent::Stretch) {
            let free = (cw - lines_total).max(0.0);
            if free > 0.0 {
                let add = free / lines.len() as f32;
                for l in &mut lines {
                    l.cross += add;
                }
                lines_total = cw;
            }
        }
        let free_cross = (cw - lines_total).max(0.0);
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

        for li in 0..nlines {
            let line_left = cx + line_lefts[li];
            let line_cross = lines[li].cross;
            // Multi-line column stretch: widen auto-width items to the line.
            if nlines > 1 {
                for &i in &lines[li].items {
                    let it = &items[i];
                    if it.is_stretch()
                        && !it.cross_size_definite
                        && !it.auto_cross_start
                        && !it.auto_cross_end
                    {
                        let cs = self.style(it.box_id);
                        let pad_h = it.pad.horizontal();
                        let border_h = it.border.horizontal();
                        let margin_h = it.margin.horizontal();
                        let content_w = crate::state::clamp_width(
                            &cs,
                            (line_cross - margin_h - pad_h - border_h).max(0.0),
                            pad_h,
                            border_h,
                            cw,
                        );
                        items[i].content_w = content_w;
                        items[i].actual_outer_cross = content_w + pad_h + border_h + margin_h;
                    }
                }
            }
            let mut free = (h_def - lines[li].used_main).max(0.0);
            let auto_count: usize = lines[li]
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
            let n = lines[li].items.len();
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
            for &i in &lines[li].items {
                let it = &items[i];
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
                    (h_def - (rel + it.main_outer)).max(0.0)
                } else {
                    rel
                };
                let border_y = cy + rel_final + it.margin.top;
                let free_x = (line_cross - it.actual_outer_cross).max(0.0);
                let auto_cross_count =
                    usize::from(it.auto_cross_start) + usize::from(it.auto_cross_end);
                let mut x_extra = 0.0f32;
                if auto_cross_count > 0 && free_x > 0.0 {
                    let share = free_x / auto_cross_count as f32;
                    if it.auto_cross_start {
                        x_extra += share;
                    }
                } else {
                    x_extra += match it.effective_align() {
                        AlignSelf::FlexEnd | AlignSelf::End => free_x,
                        AlignSelf::Center => free_x / 2.0,
                        _ => 0.0,
                    };
                }
                let border_x = line_left + x_extra + it.margin.left;
                let target_content_h = (it.main_outer
                    - it.margin.vertical()
                    - it.pad.vertical()
                    - it.border.vertical())
                .max(0.0);
                let content_w = it.content_w;
                let item_cb = BlockCb {
                    x: cx,
                    y: border_y,
                    width: cw,
                    height: ch_def,
                    x_override: Some(border_x),
                    width_override: Some(content_w),
                    height_override: Some(target_content_h),
                    shrink_to_fit: false,
                    collapse_top: false,
                    collapse_bottom: false,
                };
                let mut local = FloatCtx::default();
                self.layout_box(it.box_id, item_cb, &mut local);
            }
        }
        self.pending_abs.append(pending_abs_local);
        h_def.max(0.0)
    }
}
