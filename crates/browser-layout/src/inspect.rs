//! Hit testing, find-in-page and layout dumps.

use browser_common::{Affine2D, NodeId, Point, Rect};
use browser_css::{Display, PointerEvents, Position, Visibility};
use browser_gfx::compute_sticky_offset;
use serde_json::{Value, json};

use crate::boxtree::{BoxId, BoxKind, LayoutBox};
use crate::state::LayoutState;
use crate::{
    FindMatch, LayoutTree, SelectionFragmentRange, TextFragment, TextPosition, TextSelection,
};

#[derive(Clone)]
struct HitEntry {
    node: NodeId,
    box_id: BoxId,
    clip: Option<Rect>,
    inverse: Option<Affine2D>,
}

fn invert_affine(m: Affine2D) -> Option<Affine2D> {
    let det = m.a * m.d - m.b * m.c;
    if !det.is_finite() || det.abs() < 1.0e-9 {
        return None;
    }
    let inv = 1.0 / det;
    let out = Affine2D::new(
        m.d * inv,
        -m.b * inv,
        -m.c * inv,
        m.a * inv,
        (m.c * m.f - m.d * m.e) * inv,
        (m.b * m.e - m.a * m.f) * inv,
    );
    [out.a, out.b, out.c, out.d, out.e, out.f]
        .iter()
        .all(|v| v.is_finite())
        .then_some(out)
}

#[derive(Clone, Copy)]
struct HitClip {
    owner: BoxId,
    rect: Rect,
    /// Inner scroll offset translated into `acc` for this clip, if any.
    scroll: Option<Point>,
}

fn active_clip(clips: &[HitClip]) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    for c in clips {
        out = Some(match out {
            Some(prev) => prev.intersect(c.rect).unwrap_or(Rect::ZERO),
            None => c.rect,
        });
    }
    out
}

/// Reverse paint-order hit testing with early return and clip-subtree pruning.
pub(crate) fn hit_test(tree: &LayoutTree, viewport_point: Point, scroll: Point) -> Option<NodeId> {
    let zoom = tree.zoom;
    if !viewport_point.x.is_finite() || !viewport_point.y.is_finite() {
        return None;
    }
    let scx = if scroll.x.is_finite() { scroll.x } else { 0.0 };
    let scy = if scroll.y.is_finite() { scroll.y } else { 0.0 };
    let point = Point::new(viewport_point.x / zoom + scx, viewport_point.y / zoom + scy);
    let mut clips: Vec<HitClip> = Vec::new();
    match hit_test_box(
        tree,
        tree.root,
        &mut clips,
        Affine2D::IDENTITY,
        Point::new(scx, scy),
        point,
        0,
    ) {
        Some(NodeId::ROOT) | None => None,
        Some(node) => Some(node),
    }
}

#[allow(clippy::too_many_arguments)]
fn hit_test_box(
    tree: &LayoutTree,
    id: BoxId,
    clips: &mut Vec<HitClip>,
    mut acc: Affine2D,
    scroll: Point,
    point: Point,
    depth: u32,
) -> Option<NodeId> {
    if depth > 1024 {
        return None;
    }
    let b = tree.boxes.get(id as usize)?;
    let style = &b.style;
    let visible = matches!(style.visibility(), Visibility::Visible);
    let pointer_none = matches!(style.pointer_events(), PointerEvents::None);

    let mut popped_clips: Vec<HitClip> = Vec::new();
    let mut escape_shift = Point::ZERO;
    if matches!(style.position(), Position::Absolute | Position::Fixed) {
        while let Some(top) = clips.last().copied() {
            if !tree.box_escapes_clip(top.owner, id) {
                break;
            }
            clips.pop();
            if let Some(offset) = top.scroll {
                escape_shift.x += offset.x;
                escape_shift.y += offset.y;
            }
            popped_clips.push(top);
        }
        if escape_shift.x != 0.0 || escape_shift.y != 0.0 {
            acc = acc * Affine2D::translate(escape_shift.x, escape_shift.y);
        }
    }

    if let Some(info) = &b.sticky {
        let containing_rect = tree.sticky_containing_rect(info);
        if let Some((port, offset)) = tree.nearest_scrollport(id) {
            let scroll_origin = Point::new(port.x + offset.x, port.y + offset.y);
            let delta = compute_sticky_offset(
                b.rect,
                containing_rect,
                info.insets,
                port.size(),
                scroll_origin,
            );
            acc = Affine2D::translate(delta.x, delta.y) * acc;
        } else {
            let effective = Point::new(scroll.x - acc.e, scroll.y - acc.f);
            let delta = compute_sticky_offset(
                b.rect,
                containing_rect,
                info.insets,
                tree.viewport,
                effective,
            );
            acc = Affine2D::translate(delta.x, delta.y) * acc;
        }
    } else if matches!(style.position(), Position::Fixed) {
        acc = Affine2D::translate(scroll.x, scroll.y);
    }
    let box_acc = match crate::util::transform_matrix(style, b.rect) {
        Some(matrix) => acc * matrix,
        None => acc,
    };

    let clip = active_clip(clips);
    let scroll_offset = tree.inner_scroll_for_box(b);
    let has_scroll = scroll_offset.x != 0.0 || scroll_offset.y != 0.0;
    let clip_rect = if b.clips {
        Some(box_acc.transform_rect(b.padding_rect()))
    } else {
        None
    };

    let mut hit: Option<NodeId> = None;

    // Descendants paint after self, so test them first (reverse paint order).
    // Prune descendants when this box clips them, the point is outside the
    // clip rect, and no descendant can escape via absolute/fixed positioning.
    let descend =
        !matches!(clip_rect, Some(pad) if !b.has_escaping_descendant && !pad.contains(point));
    if descend && !b.children.is_empty() {
        let pushed_clip = if let Some(pad) = clip_rect {
            clips.push(HitClip {
                owner: id,
                rect: pad,
                scroll: has_scroll.then_some(scroll_offset),
            });
            true
        } else {
            false
        };
        let child_acc = if has_scroll {
            box_acc * Affine2D::translate(-scroll_offset.x, -scroll_offset.y)
        } else {
            box_acc
        };

        let parent_flex_grid = matches!(
            b.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        );
        let is_stacking = |cb: &LayoutBox| -> bool {
            let pos = cb.style.position();
            let z = cb.style.z_index();
            let opacity = cb.style.opacity();
            let is_positioned = !matches!(pos, Position::Static);
            let z_applies = z.is_some() && (is_positioned || parent_flex_grid);
            is_positioned || z_applies || cb.style.has_transform() || opacity < 1.0
        };
        let is_float = |cb: &LayoutBox| -> bool {
            matches!(
                cb.style.float(),
                browser_css::Float::Left | browser_css::Float::Right
            )
        };
        let is_inline = |cb: &LayoutBox| -> bool {
            matches!(
                cb.display,
                Display::Inline
                    | Display::InlineBlock
                    | Display::InlineFlex
                    | Display::InlineGrid
                    | Display::InlineTable
            ) || cb.is_text()
        };

        // Fast path: 1 child or all children in same non-stacking bucket.
        let mut fast = b.children.len() == 1;
        if !fast {
            let mut all_block = true;
            let mut all_inline = true;
            for &c in &b.children {
                let Some(cb) = tree.boxes.get(c as usize) else {
                    continue;
                };
                if !cb.laid_out {
                    continue;
                }
                if is_stacking(cb) || is_float(cb) {
                    all_block = false;
                    all_inline = false;
                    break;
                }
                if is_inline(cb) {
                    all_block = false;
                } else {
                    all_inline = false;
                }
            }
            fast = all_block || all_inline;
        }
        if fast {
            for &c in b.children.iter().rev() {
                if tree.boxes.get(c as usize).is_some_and(|cb| cb.laid_out)
                    && let Some(n) =
                        hit_test_box(tree, c, clips, child_acc, scroll, point, depth + 1)
                {
                    hit = Some(n);
                    break;
                }
            }
        } else {
            let mut neg: Vec<(i32, usize, BoxId)> = Vec::new();
            let mut normal_blocks: Vec<BoxId> = Vec::new();
            let mut floats: Vec<BoxId> = Vec::new();
            let mut inline: Vec<BoxId> = Vec::new();
            let mut positioned: Vec<(i32, usize, BoxId)> = Vec::new();
            for (idx, &c) in b.children.iter().enumerate() {
                let Some(cb) = tree.boxes.get(c as usize) else {
                    continue;
                };
                if !cb.laid_out {
                    continue;
                }
                if is_stacking(cb) {
                    let zz = cb.style.z_index().unwrap_or(0);
                    if zz < 0 {
                        neg.push((zz, idx, c));
                    } else {
                        positioned.push((zz, idx, c));
                    }
                } else if is_float(cb) {
                    floats.push(c);
                } else if is_inline(cb) {
                    inline.push(c);
                } else {
                    normal_blocks.push(c);
                }
            }
            neg.sort_by_key(|(z, i, _)| (*z, *i));
            positioned.sort_by_key(|(z, i, _)| (*z, *i));

            'buckets: {
                for &(_, _, c) in positioned.iter().rev() {
                    if let Some(n) =
                        hit_test_box(tree, c, clips, child_acc, scroll, point, depth + 1)
                    {
                        hit = Some(n);
                        break 'buckets;
                    }
                }
                for &c in inline.iter().rev() {
                    if let Some(n) =
                        hit_test_box(tree, c, clips, child_acc, scroll, point, depth + 1)
                    {
                        hit = Some(n);
                        break 'buckets;
                    }
                }
                for &c in floats.iter().rev() {
                    if let Some(n) =
                        hit_test_box(tree, c, clips, child_acc, scroll, point, depth + 1)
                    {
                        hit = Some(n);
                        break 'buckets;
                    }
                }
                for &c in normal_blocks.iter().rev() {
                    if let Some(n) =
                        hit_test_box(tree, c, clips, child_acc, scroll, point, depth + 1)
                    {
                        hit = Some(n);
                        break 'buckets;
                    }
                }
                for &(_, _, c) in neg.iter().rev() {
                    if let Some(n) =
                        hit_test_box(tree, c, clips, child_acc, scroll, point, depth + 1)
                    {
                        hit = Some(n);
                        break 'buckets;
                    }
                }
            }
        }
        if pushed_clip {
            clips.pop();
        }
    }

    if hit.is_none()
        && !pointer_none
        && visible
        && matches!(
            b.kind,
            BoxKind::Element | BoxKind::Text | BoxKind::Pseudo(_)
        )
        && b.laid_out
        && clip.is_none_or(|c| c.contains(point))
        && let Some(inverse) = invert_affine(box_acc)
    {
        let local_point = inverse.transform_point(point);
        if b.kind == BoxKind::Text {
            for &i in &b.frag_indices {
                if let Some(f) = tree.fragments.get(i)
                    && f.rect.contains(local_point)
                {
                    hit = Some(f.host);
                    break;
                }
            }
        } else if !b.inline_fragments.is_empty() {
            if b.inline_fragments.iter().any(|r| r.contains(local_point)) {
                hit = Some(b.node);
            }
        } else if b.rect.width > 0.0 && b.rect.height > 0.0 && b.rect.contains(local_point) {
            hit = Some(b.node);
        }
    }

    for frame in popped_clips.into_iter().rev() {
        clips.push(frame);
    }
    hit
}

#[allow(clippy::too_many_arguments)]
fn collect_hit_entries(
    tree: &LayoutTree,
    id: BoxId,
    clips: &mut Vec<HitClip>,
    mut acc: Affine2D,
    scroll: Point,
    out: &mut Vec<HitEntry>,
    depth: u32,
) {
    if depth > 1024 {
        return;
    }
    let Some(b) = tree.boxes.get(id as usize) else {
        return;
    };
    let style = &b.style;

    // Pop clip frames this positioned box escapes (its containing block lies
    // outside them); restore after its subtree. Undo any escaped inner-scroll
    // translations so the box keeps its layout coordinates.
    let mut popped_clips: Vec<HitClip> = Vec::new();
    let mut escape_shift = Point::ZERO;
    if matches!(style.position(), Position::Absolute | Position::Fixed) {
        while let Some(top) = clips.last().copied() {
            if !tree.box_escapes_clip(top.owner, id) {
                break;
            }
            clips.pop();
            if let Some(offset) = top.scroll {
                escape_shift.x += offset.x;
                escape_shift.y += offset.y;
            }
            popped_clips.push(top);
        }
        if escape_shift.x != 0.0 || escape_shift.y != 0.0 {
            acc = acc * Affine2D::translate(escape_shift.x, escape_shift.y);
        }
    }

    // Apply this box's sticky or fixed translation (in content coordinates).
    if let Some(info) = &b.sticky {
        let containing_rect = tree.sticky_containing_rect(info);
        if let Some((port, offset)) = tree.nearest_scrollport(id) {
            let scroll_origin = Point::new(port.x + offset.x, port.y + offset.y);
            let delta = compute_sticky_offset(
                b.rect,
                containing_rect,
                info.insets,
                port.size(),
                scroll_origin,
            );
            acc = Affine2D::translate(delta.x, delta.y) * acc;
        } else {
            let effective = Point::new(scroll.x - acc.e, scroll.y - acc.f);
            let delta = compute_sticky_offset(
                b.rect,
                containing_rect,
                info.insets,
                tree.viewport,
                effective,
            );
            acc = Affine2D::translate(delta.x, delta.y) * acc;
        }
    } else if matches!(style.position(), Position::Fixed) {
        acc = Affine2D::translate(scroll.x, scroll.y);
    }
    let box_acc = match crate::util::transform_matrix(style, b.rect) {
        Some(matrix) => acc * matrix,
        None => acc,
    };
    let inverse = invert_affine(box_acc);
    let clip = active_clip(clips);

    // Own entry (background/border area).
    if matches!(
        b.kind,
        BoxKind::Element | BoxKind::Text | BoxKind::Pseudo(_)
    ) && b.laid_out
    {
        if b.kind == BoxKind::Text {
            let mut host = None;
            let mut has_frag = false;
            for &i in &b.frag_indices {
                if let Some(f) = tree.fragments.get(i) {
                    has_frag = true;
                    if host.is_none() {
                        host = Some(f.host);
                    }
                }
            }
            if has_frag {
                out.push(HitEntry {
                    node: host.unwrap_or(b.node),
                    box_id: id,
                    clip,
                    inverse,
                });
            }
        } else if !b.inline_fragments.is_empty() || (b.rect.width > 0.0 && b.rect.height > 0.0) {
            out.push(HitEntry {
                node: b.node,
                box_id: id,
                clip,
                inverse,
            });
        }
    }

    // Clip applies to descendants for overflow != visible. Scroll containers
    // additionally translate descendants by their inner scroll offset.
    let scroll_offset = tree.inner_scroll_for_box(b);
    let has_scroll = scroll_offset.x != 0.0 || scroll_offset.y != 0.0;
    let pushed_clip = if b.clips {
        let pad = box_acc.transform_rect(b.padding_rect());
        clips.push(HitClip {
            owner: id,
            rect: pad,
            scroll: has_scroll.then_some(scroll_offset),
        });
        true
    } else {
        false
    };
    let child_acc = if has_scroll {
        box_acc * Affine2D::translate(-scroll_offset.x, -scroll_offset.y)
    } else {
        box_acc
    };

    // Partition children into paint-order buckets.
    let parent_flex_grid = matches!(
        b.display,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    );
    let children = &b.children;
    let mut neg: Vec<(i32, usize, BoxId)> = Vec::new();
    let mut normal_blocks: Vec<BoxId> = Vec::new();
    let mut floats: Vec<BoxId> = Vec::new();
    let mut inline: Vec<BoxId> = Vec::new();
    let mut positioned: Vec<(i32, usize, BoxId)> = Vec::new();
    for (idx, &c) in children.iter().enumerate() {
        let Some(cb) = tree.boxes.get(c as usize) else {
            continue;
        };
        if !cb.laid_out {
            continue;
        }
        let pos = cb.style.position();
        let z = cb.style.z_index();
        let opacity = cb.style.opacity();
        let is_positioned = !matches!(pos, Position::Static);
        let z_applies = z.is_some() && (is_positioned || parent_flex_grid);
        let has_transform = cb.style.has_transform();
        let creates_sc = z_applies || has_transform || opacity < 1.0;
        if is_positioned || creates_sc {
            let zz = z.unwrap_or(0);
            if zz < 0 {
                neg.push((zz, idx, c));
            } else {
                positioned.push((zz, idx, c));
            }
        } else if matches!(
            cb.style.float(),
            browser_css::Float::Left | browser_css::Float::Right
        ) {
            floats.push(c);
        } else if matches!(
            cb.display,
            Display::Inline
                | Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::InlineTable
        ) || cb.is_text()
        {
            inline.push(c);
        } else {
            normal_blocks.push(c);
        }
    }
    neg.sort_by_key(|(z, i, _)| (*z, *i));
    positioned.sort_by_key(|(z, i, _)| (*z, *i));

    for (_, _, c) in neg {
        collect_hit_entries(tree, c, clips, child_acc, scroll, out, depth + 1);
    }
    for c in normal_blocks {
        collect_hit_entries(tree, c, clips, child_acc, scroll, out, depth + 1);
    }
    for c in floats {
        collect_hit_entries(tree, c, clips, child_acc, scroll, out, depth + 1);
    }
    for c in inline {
        collect_hit_entries(tree, c, clips, child_acc, scroll, out, depth + 1);
    }
    for (_, _, c) in positioned {
        collect_hit_entries(tree, c, clips, child_acc, scroll, out, depth + 1);
    }
    if pushed_clip {
        clips.pop();
    }
    for frame in popped_clips.into_iter().rev() {
        clips.push(frame);
    }
}

/// Map a root viewport point (logical post-zoom pixels) into the content-box
/// local coordinates (unzoomed CSS px, origin at the child viewport top-left)
/// of a frame element, accounting for ancestor transforms, clips, sticky and
/// fixed translations.
pub(crate) fn frame_local_point(
    tree: &LayoutTree,
    node: NodeId,
    viewport_point: Point,
    scroll: Point,
) -> Option<Point> {
    let zoom = tree.zoom;
    if !viewport_point.x.is_finite() || !viewport_point.y.is_finite() || zoom <= 0.0 {
        return None;
    }
    let scx = if scroll.x.is_finite() { scroll.x } else { 0.0 };
    let scy = if scroll.y.is_finite() { scroll.y } else { 0.0 };
    let point = Point::new(viewport_point.x / zoom + scx, viewport_point.y / zoom + scy);
    let mut entries: Vec<HitEntry> = Vec::new();
    let mut clips: Vec<HitClip> = Vec::new();
    collect_hit_entries(
        tree,
        tree.root,
        &mut clips,
        Affine2D::IDENTITY,
        Point::new(scx, scy),
        &mut entries,
        0,
    );
    let entry = entries.iter().rev().find(|entry| {
        entry.node == node
            && tree.boxes.get(entry.box_id as usize).is_some_and(|b| {
                b.kind == BoxKind::Element
                    && b.tag.as_deref().is_some_and(crate::util::is_frame_tag)
            })
    })?;
    if let Some(clip) = entry.clip
        && !clip.contains(point)
    {
        return None;
    }
    let local = entry.inverse?.transform_point(point);
    let content = tree.boxes.get(entry.box_id as usize)?.content_rect();
    Some(Point::new(local.x - content.x, local.y - content.y))
}

/// Content-box rectangle of a laid-out `<frame>`/`<iframe>` element in
/// unzoomed content CSS pixels.
pub(crate) fn frame_content_rect(tree: &LayoutTree, node: NodeId) -> Option<Rect> {
    let id = tree.primary_box_for_node(node)?;
    let b = tree.boxes.get(id as usize)?;
    if b.laid_out
        && b.kind == BoxKind::Element
        && b.tag.as_deref().is_some_and(crate::util::is_frame_tag)
    {
        return Some(b.content_rect());
    }
    None
}

// ---- Find in page ----

struct FragRef {
    idx: usize,
    char_start: usize,
    char_count: usize,
}

struct Group {
    text: Vec<char>,
    frags: Vec<FragRef>,
    last_y: Option<f32>,
}

fn fold_char(ch: char, case_sensitive: bool) -> char {
    if case_sensitive {
        ch
    } else if ch.is_ascii_uppercase() {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

fn collect_groups(
    tree: &LayoutTree,
    id: BoxId,
    current: &mut Group,
    groups: &mut Vec<Group>,
    depth: u32,
) {
    if depth > 1024 {
        return;
    }
    let Some(b) = tree.boxes.get(id as usize) else {
        return;
    };
    if b.kind == BoxKind::Text {
        for &fi in &b.frag_indices {
            let Some(f) = tree.fragments.get(fi) else {
                continue;
            };
            if !f.visible || f.text.is_empty() {
                continue;
            }
            let chars: Vec<char> = f.text.chars().collect();
            if chars.is_empty() {
                continue;
            }
            let same_line = current.last_y.is_some_and(|y| (y - f.rect.y).abs() < 0.5);
            if !same_line && !current.text.is_empty() {
                let prev_space = current.text.last().is_some_and(|c| c.is_whitespace());
                let next_space = chars[0].is_whitespace();
                if !prev_space && !next_space {
                    current.text.push(' ');
                }
            }
            let char_start = current.text.len();
            current.text.extend(chars.iter().copied());
            current.frags.push(FragRef {
                idx: fi,
                char_start,
                char_count: chars.len(),
            });
            current.last_y = Some(f.rect.y);
        }
        return;
    }
    for &c in &b.children {
        let Some(cb) = tree.boxes.get(c as usize) else {
            continue;
        };
        if !cb.laid_out {
            continue;
        }
        let starts_new_group = cb.kind != BoxKind::Text
            && !cb.is_anonymous()
            && !matches!(cb.display, Display::Inline | Display::Contents);
        if starts_new_group {
            let mut g = Group {
                text: Vec::new(),
                frags: Vec::new(),
                last_y: None,
            };
            collect_groups(tree, c, &mut g, groups, depth + 1);
            if !g.text.is_empty() {
                groups.push(g);
            }
        } else {
            collect_groups(tree, c, current, groups, depth + 1);
        }
    }
}

/// Find occurrences of `query` in visible rendered text.
pub(crate) fn find_matches(tree: &LayoutTree, query: &str, case_sensitive: bool) -> Vec<FindMatch> {
    let q: Vec<char> = query
        .chars()
        .map(|c| fold_char(c, case_sensitive))
        .collect();
    if q.is_empty() {
        return Vec::new();
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut root_group = Group {
        text: Vec::new(),
        frags: Vec::new(),
        last_y: None,
    };
    collect_groups(tree, tree.root, &mut root_group, &mut groups, 0);
    if !root_group.text.is_empty() {
        groups.push(root_group);
    }

    let mut matches = Vec::new();
    for g in &groups {
        let hay: Vec<char> = g
            .text
            .iter()
            .map(|c| fold_char(*c, case_sensitive))
            .collect();
        if hay.len() < q.len() {
            continue;
        }
        let mut pos = 0usize;
        while pos + q.len() <= hay.len() {
            let mut matched = true;
            for k in 0..q.len() {
                if hay[pos + k] != q[k] {
                    matched = false;
                    break;
                }
            }
            if matched {
                let start = pos;
                let end = pos + q.len();
                let mut rects: Vec<Rect> = Vec::new();
                let mut node = None;
                for fr in &g.frags {
                    let fstart = fr.char_start;
                    let fend = fstart + fr.char_count;
                    if fend <= start || fstart >= end {
                        continue;
                    }
                    let Some(f) = tree.fragments.get(fr.idx) else {
                        continue;
                    };
                    if node.is_none() {
                        node = Some(f.node);
                    }
                    let rel0 = start.saturating_sub(fstart).min(fr.char_count);
                    let rel1 = (end - fstart).min(fr.char_count);
                    if rel1 <= rel0 || fr.char_count == 0 {
                        continue;
                    }
                    let total = fr.char_count as f32;
                    let x0 = f.rect.x + f.rect.width * (rel0 as f32 / total);
                    let x1 = f.rect.x + f.rect.width * (rel1 as f32 / total);
                    let r = Rect::new(x0, f.rect.y, (x1 - x0).max(0.0), f.rect.height);
                    if let Some(last) = rects.last_mut()
                        && (last.y - r.y).abs() < 0.5
                        && r.x <= last.right() + 0.5
                    {
                        last.width = (r.right() - last.x).max(last.width);
                        continue;
                    }
                    rects.push(r);
                }
                if let Some(node) = node
                    && !rects.is_empty()
                {
                    matches.push(FindMatch { rects, node });
                }
                pos += q.len();
            } else {
                pos += 1;
            }
        }
    }
    matches
}

// ---- Text selection ----

#[derive(Clone, Debug)]
pub(crate) struct SelectionModel {
    text: Vec<char>,
    segments: Vec<SelectionSegment>,
}

#[derive(Clone, Debug)]
struct SelectionSegment {
    fragment: usize,
    model_start: usize,
    char_count: usize,
}

struct SelectionBuilder {
    model: SelectionModel,
    last_y: Option<f32>,
    after_block: bool,
}

impl SelectionBuilder {
    fn new() -> Self {
        Self {
            model: SelectionModel {
                text: Vec::new(),
                segments: Vec::new(),
            },
            last_y: None,
            after_block: false,
        }
    }

    fn start_block(&mut self) {
        self.after_block = true;
    }

    fn append_fragment(&mut self, index: usize, fragment: &TextFragment) {
        if !fragment.visible || fragment.text.is_empty() {
            return;
        }
        let chars: Vec<char> = fragment.text.chars().collect();
        if chars.is_empty() {
            return;
        }
        let new_line = self.after_block
            || self
                .last_y
                .is_some_and(|y| (y - fragment.rect.y).abs() >= 0.5);
        if new_line && !self.model.text.is_empty() && self.model.text.last() != Some(&'\n') {
            self.model.text.push('\n');
        }
        self.after_block = false;
        let model_start = self.model.text.len();
        self.model.text.extend(chars.iter().copied());
        self.model.segments.push(SelectionSegment {
            fragment: index,
            model_start,
            char_count: chars.len(),
        });
        self.last_y = Some(fragment.rect.y);
    }
}

fn collect_selection_fragments(
    tree: &LayoutTree,
    id: BoxId,
    builder: &mut SelectionBuilder,
    depth: u32,
) {
    if depth > 1024 {
        return;
    }
    let Some(b) = tree.boxes.get(id as usize) else {
        return;
    };
    if b.kind == BoxKind::Text {
        for &fi in &b.frag_indices {
            if let Some(fragment) = tree.fragments.get(fi) {
                builder.append_fragment(fi, fragment);
            }
        }
        return;
    }
    for &child in &b.children {
        let Some(cb) = tree.boxes.get(child as usize) else {
            continue;
        };
        if !cb.laid_out {
            continue;
        }
        let starts_block = cb.kind != BoxKind::Text
            && !cb.is_anonymous()
            && !matches!(cb.display, Display::Inline | Display::Contents);
        if starts_block {
            builder.start_block();
        }
        collect_selection_fragments(tree, child, builder, depth + 1);
        if starts_block {
            builder.start_block();
        }
    }
}

fn selection_model(tree: &LayoutTree) -> &SelectionModel {
    tree.selection_model.get_or_init(|| {
        let mut builder = SelectionBuilder::new();
        collect_selection_fragments(tree, tree.root, &mut builder, 0);
        builder.model
    })
}

impl SelectionModel {
    fn model_position(&self, position: TextPosition) -> Option<usize> {
        let segment = self
            .segments
            .iter()
            .find(|segment| segment.fragment == position.fragment)?;
        Some(segment.model_start + position.offset.min(segment.char_count))
    }

    fn ranges(&self, anchor: TextPosition, focus: TextPosition) -> Vec<SelectionFragmentRange> {
        let (Some(a), Some(b)) = (self.model_position(anchor), self.model_position(focus)) else {
            return Vec::new();
        };
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        if start >= end {
            return Vec::new();
        }
        let mut ranges = Vec::new();
        for segment in &self.segments {
            let seg_start = segment.model_start;
            let seg_end = seg_start + segment.char_count;
            let lo = start.max(seg_start);
            let hi = end.min(seg_end);
            if hi > lo {
                ranges.push(SelectionFragmentRange {
                    fragment: segment.fragment,
                    start: lo - seg_start,
                    end: hi - seg_start,
                });
            }
        }
        ranges
    }
}

pub(crate) fn fragment_range_rect(
    fragment: &TextFragment,
    start: usize,
    end: usize,
) -> Option<Rect> {
    if !fragment.visible || fragment.text.is_empty() {
        return None;
    }
    let rect = fragment.rect;
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return None;
    }
    let count = fragment.text.chars().count();
    if count == 0 {
        return None;
    }
    let start = start.min(count);
    let end = end.min(count);
    if end <= start {
        return None;
    }
    let x0 = rect.x + rect.width * (start as f32 / count as f32);
    let x1 = rect.x + rect.width * (end as f32 / count as f32);
    if !x0.is_finite() || !x1.is_finite() {
        return None;
    }
    Some(Rect::new(x0, rect.y, (x1 - x0).max(0.0), rect.height))
}

pub(crate) fn text_position_at(
    tree: &LayoutTree,
    viewport_point: Point,
    scroll: Point,
) -> Option<TextPosition> {
    if !viewport_point.x.is_finite() || !viewport_point.y.is_finite() {
        return None;
    }
    let zoom = if tree.zoom.is_finite() && tree.zoom > 0.0 {
        tree.zoom
    } else {
        1.0
    };
    let scroll_x = if scroll.x.is_finite() { scroll.x } else { 0.0 };
    let scroll_y = if scroll.y.is_finite() { scroll.y } else { 0.0 };
    let content = Point::new(
        viewport_point.x / zoom + scroll_x,
        viewport_point.y / zoom + scroll_y,
    );
    text_position_at_content(tree, content)
}

/// Spatial index over visible text fragments for nearest-caret lookups.
///
/// Entries are sorted by visual top (`rect.y - inner_scroll_shift.y`) with a
/// prefix maximum of visual bottoms so a query scans outward from the pointer
/// and stops once the vertical distance alone cannot beat the best hit.
/// Tie-breaking matches the original linear scan: smallest squared distance,
/// then lowest fragment index.
#[derive(Clone, Debug)]
pub(crate) struct TextHitIndex {
    revision: u64,
    entries: Vec<TextHitEntry>,
    prefix_max_bottom: Vec<f32>,
}

#[derive(Clone, Copy, Debug)]
struct TextHitEntry {
    fragment: usize,
    rect: Rect,
    shift: Point,
}

impl TextHitIndex {
    fn build(tree: &LayoutTree) -> Self {
        let mut entries: Vec<TextHitEntry> = Vec::new();
        for (fragment, f) in tree.fragments.iter().enumerate() {
            if !f.visible || f.text.is_empty() {
                continue;
            }
            let rect = f.rect;
            if !rect.x.is_finite()
                || !rect.y.is_finite()
                || !rect.width.is_finite()
                || !rect.height.is_finite()
                || rect.width <= 0.0
                || rect.height <= 0.0
            {
                continue;
            }
            let shift = tree
                .fragment_scroll_shifts
                .get(fragment)
                .copied()
                .unwrap_or(Point::ZERO);
            entries.push(TextHitEntry {
                fragment,
                rect,
                shift,
            });
        }
        entries.sort_by(|a, b| {
            let ay = a.rect.y - a.shift.y;
            let by = b.rect.y - b.shift.y;
            ay.total_cmp(&by).then_with(|| a.fragment.cmp(&b.fragment))
        });
        let mut prefix_max_bottom = Vec::with_capacity(entries.len());
        let mut max_bottom = f32::NEG_INFINITY;
        for entry in &entries {
            let bottom = entry.rect.bottom() - entry.shift.y;
            if bottom > max_bottom {
                max_bottom = bottom;
            }
            prefix_max_bottom.push(max_bottom);
        }
        Self {
            revision: tree.scroll_revision,
            entries,
            prefix_max_bottom,
        }
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<TextHitEntry>()
            + self.prefix_max_bottom.capacity() * std::mem::size_of::<f32>()
    }

    fn nearest(&self, tree: &LayoutTree, content_point: Point) -> Option<TextPosition> {
        let x = content_point.x;
        let y = content_point.y;
        let mut lo = 0usize;
        let mut hi = self.entries.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = self.entries[mid];
            let top = entry.rect.y - entry.shift.y;
            if top <= y {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let split = lo;
        let mut best: Option<(f32, usize, Point)> = None;
        let consider = |entry: &TextHitEntry, best: &mut Option<(f32, usize, Point)>| {
            let local = Point::new(x + entry.shift.x, y + entry.shift.y);
            let rect = entry.rect;
            let dx = if local.x < rect.x {
                rect.x - local.x
            } else if local.x > rect.right() {
                local.x - rect.right()
            } else {
                0.0
            };
            let dy = if local.y < rect.y {
                rect.y - local.y
            } else if local.y > rect.bottom() {
                local.y - rect.bottom()
            } else {
                0.0
            };
            let distance = dx * dx + dy * dy;
            let replace = match *best {
                None => true,
                Some((best_distance, best_fragment, _)) => {
                    distance < best_distance
                        || (distance == best_distance && entry.fragment < best_fragment)
                }
            };
            if replace {
                *best = Some((distance, entry.fragment, local));
            }
        };
        // Conservative relative epsilon so floating-point rounding in the
        // visual-rect bounds can never prune a candidate that the exact
        // distance calculation below would have preferred.
        let prune_limit = |distance: f32| distance.sqrt() * (1.0 + 1.0e-5) + 1.0e-3;
        let mut j = split;
        while j > 0 {
            j -= 1;
            if let Some((best_distance, _, _)) = best {
                let limit = prune_limit(best_distance);
                if limit.is_finite() && y - self.prefix_max_bottom[j] > limit {
                    break;
                }
            }
            consider(&self.entries[j], &mut best);
        }
        for entry in self.entries.iter().skip(split) {
            if let Some((best_distance, _, _)) = best {
                let limit = prune_limit(best_distance);
                let top = entry.rect.y - entry.shift.y;
                if limit.is_finite() && top - y > limit {
                    break;
                }
            }
            consider(entry, &mut best);
        }
        let (_, index, local) = best?;
        let fragment = tree.fragments.get(index)?;
        let count = fragment.text.chars().count();
        if count == 0 {
            return None;
        }
        let rect = fragment.rect;
        let offset = if local.x <= rect.x {
            0
        } else if local.x >= rect.right() {
            count
        } else {
            let fraction = (local.x - rect.x) / rect.width;
            ((fraction * count as f32).round() as usize).min(count)
        };
        Some(TextPosition {
            fragment: index,
            offset,
        })
    }
}

pub(crate) fn text_position_at_content(
    tree: &LayoutTree,
    content_point: Point,
) -> Option<TextPosition> {
    if !content_point.x.is_finite() || !content_point.y.is_finite() {
        return None;
    }
    let indexed = match tree.text_hit_index.try_borrow_mut() {
        Ok(mut slot) => {
            if slot
                .as_ref()
                .is_none_or(|index| index.revision != tree.scroll_revision)
            {
                *slot = Some(TextHitIndex::build(tree));
            }
            true
        }
        Err(_) => false,
    };
    if indexed
        && let Ok(slot) = tree.text_hit_index.try_borrow()
        && let Some(index) = slot.as_ref()
    {
        return index.nearest(tree, content_point);
    }
    text_position_at_content_linear(tree, content_point)
}

fn text_position_at_content_linear(
    tree: &LayoutTree,
    content_point: Point,
) -> Option<TextPosition> {
    let mut best: Option<(usize, f32, Point)> = None;
    for (index, fragment) in tree.fragments.iter().enumerate() {
        if !fragment.visible || fragment.text.is_empty() {
            continue;
        }
        let rect = fragment.rect;
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            continue;
        }
        let shift = tree
            .fragment_scroll_shifts
            .get(index)
            .copied()
            .unwrap_or(Point::ZERO);
        let local = Point::new(content_point.x + shift.x, content_point.y + shift.y);
        let dx = if local.x < rect.x {
            rect.x - local.x
        } else if local.x > rect.right() {
            local.x - rect.right()
        } else {
            0.0
        };
        let dy = if local.y < rect.y {
            rect.y - local.y
        } else if local.y > rect.bottom() {
            local.y - rect.bottom()
        } else {
            0.0
        };
        let distance = dx * dx + dy * dy;
        if best.is_none_or(|(_, best_distance, _)| distance < best_distance) {
            best = Some((index, distance, local));
        }
    }
    let (index, _, local) = best?;
    let fragment = tree.fragments.get(index)?;
    let count = fragment.text.chars().count();
    if count == 0 {
        return None;
    }
    let rect = fragment.rect;
    let offset = if local.x <= rect.x {
        0
    } else if local.x >= rect.right() {
        count
    } else {
        let fraction = (local.x - rect.x) / rect.width;
        ((fraction * count as f32).round() as usize).min(count)
    };
    Some(TextPosition {
        fragment: index,
        offset,
    })
}

pub(crate) fn selection_fragments(
    tree: &LayoutTree,
    anchor: TextPosition,
    focus: TextPosition,
) -> Vec<SelectionFragmentRange> {
    selection_model(tree).ranges(anchor, focus)
}

pub(crate) fn selection_rects(
    tree: &LayoutTree,
    anchor: TextPosition,
    focus: TextPosition,
) -> Vec<Rect> {
    let ranges = selection_fragments(tree, anchor, focus);
    let mut rects: Vec<Rect> = Vec::new();
    for range in ranges {
        let Some(fragment) = tree.fragments.get(range.fragment) else {
            continue;
        };
        let Some(rect) = fragment_range_rect(fragment, range.start, range.end) else {
            continue;
        };
        if let Some(last) = rects.last_mut()
            && (last.y - rect.y).abs() < 0.5
            && rect.x <= last.right() + 0.5
        {
            last.width = (rect.right() - last.x).max(last.width);
            continue;
        }
        rects.push(rect);
    }
    rects
}

pub(crate) fn selection_text(
    tree: &LayoutTree,
    anchor: TextPosition,
    focus: TextPosition,
) -> String {
    let model = selection_model(tree);
    let (Some(a), Some(b)) = (model.model_position(anchor), model.model_position(focus)) else {
        return String::new();
    };
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    if start >= end || end > model.text.len() {
        return String::new();
    }
    model.text[start..end].iter().collect()
}

pub(crate) fn select_all_text(tree: &LayoutTree) -> Option<TextSelection> {
    let model = selection_model(tree);
    let first = model.segments.first()?;
    let last = model.segments.last()?;
    Some(TextSelection {
        anchor: TextPosition {
            fragment: first.fragment,
            offset: 0,
        },
        focus: TextPosition {
            fragment: last.fragment,
            offset: last.char_count,
        },
    })
}

// ---- Dumps ----

fn display_name(d: Display) -> &'static str {
    match d {
        Display::Block => "block",
        Display::Inline => "inline",
        Display::InlineBlock => "inline-block",
        Display::Flex => "flex",
        Display::InlineFlex => "inline-flex",
        Display::Grid => "grid",
        Display::InlineGrid => "inline-grid",
        Display::None => "none",
        Display::ListItem => "list-item",
        Display::Table => "table",
        Display::InlineTable => "inline-table",
        Display::TableRow => "table-row",
        Display::TableRowGroup => "table-row-group",
        Display::TableHeaderGroup => "table-header-group",
        Display::TableFooterGroup => "table-footer-group",
        Display::TableCell => "table-cell",
        Display::TableColumn => "table-column",
        Display::TableColumnGroup => "table-column-group",
        Display::TableCaption => "table-caption",
        Display::FlowRoot => "flow-root",
        Display::Contents => "contents",
    }
}

fn safe(v: f32) -> f64 {
    if v.is_finite() {
        (v as f64 * 100.0).round() / 100.0
    } else {
        0.0
    }
}

fn json_box(tree: &LayoutTree, id: BoxId) -> Value {
    let b = &tree.boxes[id as usize];
    let tag = b.tag.clone().unwrap_or_else(|| kind_tag(b));
    let children: Vec<Value> = b.children.iter().map(|&c| json_box(tree, c)).collect();
    let mut obj = serde_json::Map::new();
    obj.insert("node".into(), json!(b.node.raw()));
    obj.insert("tag".into(), json!(tag));
    obj.insert(
        "rect".into(),
        json!([
            safe(b.rect.x),
            safe(b.rect.y),
            safe(b.rect.width),
            safe(b.rect.height)
        ]),
    );
    obj.insert("display".into(), json!(display_name(b.display)));
    if let Some(t) = &b.text {
        obj.insert("text".into(), json!(t));
    }
    obj.insert("children".into(), Value::Array(children));
    Value::Object(obj)
}

fn kind_tag(b: &LayoutBox) -> String {
    match b.kind {
        BoxKind::Element => format!("element#{}", b.node.raw()),
        BoxKind::Text => "#text".to_string(),
        BoxKind::Anonymous => "anonymous".to_string(),
        BoxKind::Pseudo(browser_css::PseudoElement::Before) => "::before".to_string(),
        BoxKind::Pseudo(browser_css::PseudoElement::After) => "::after".to_string(),
    }
}

/// Dump the layout box tree as a deterministic JSON array.
pub(crate) fn dump_json(tree: &LayoutTree) -> String {
    let roots: Vec<Value> = tree
        .boxes
        .get(tree.root as usize)
        .map(|r| r.children.iter().map(|&c| json_box(tree, c)).collect())
        .unwrap_or_default();
    serde_json::to_string(&Value::Array(roots)).unwrap_or_else(|_| "[]".to_string())
}

/// Human-readable indented box tree dump.
pub(crate) fn dump_text(tree: &LayoutTree) -> String {
    let mut out = String::new();
    if let Some(root) = tree.boxes.get(tree.root as usize) {
        for &c in &root.children {
            dump_text_box(tree, c, 0, &mut out);
        }
    }
    out
}

fn dump_text_box(tree: &LayoutTree, id: BoxId, depth: usize, out: &mut String) {
    if depth > 1024 {
        return;
    }
    let Some(b) = tree.boxes.get(id as usize) else {
        return;
    };
    for _ in 0..depth {
        out.push_str("  ");
    }
    let tag = b.tag.clone().unwrap_or_else(|| kind_tag(b));
    out.push_str(&format!(
        "{} node={} [{:.1},{:.1} {:.1}x{:.1}] {}\n",
        tag,
        b.node.raw(),
        b.rect.x,
        b.rect.y,
        b.rect.width,
        b.rect.height,
        display_name(b.display)
    ));
    if let Some(t) = &b.text {
        let preview: String = t.chars().take(40).collect();
        for _ in 0..depth + 1 {
            out.push_str("  ");
        }
        out.push_str(&format!("\"{preview}\"\n"));
    }
    for &c in &b.children {
        dump_text_box(tree, c, depth + 1, out);
    }
}

/// Retained for future diagnostics.
#[allow(dead_code)]
pub(crate) fn _layout_state_marker(_s: &LayoutState<'_>) {}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::{LayoutContext, NoImages};
    use browser_common::Size;
    use browser_css::{MediaContext, Origin, build_document_stylesheets, compute_styles};
    use browser_dom::DomTree;
    use browser_gfx::TextEngine;
    use browser_html::parse_document;

    fn layout_for(html: &str, w: f32, h: f32) -> (DomTree, LayoutTree) {
        let dom = parse_document(html);
        let media = MediaContext {
            viewport_width: w,
            viewport_height: h,
            prefers_dark: false,
            prefers_reduced_motion: false,
        };
        let sheets =
            build_document_stylesheets(&dom, &[(String::new(), Origin::Author)], "", &media);
        let styles = compute_styles(&dom, &sheets, &media);
        let mut text = TextEngine::new();
        let layout = LayoutTree::layout(
            &dom,
            &styles,
            &LayoutContext {
                viewport: Size::new(w, h),
                zoom: 1.0,
                media,
            },
            &mut text,
            &NoImages,
        );
        (dom, layout)
    }

    fn assert_matches_linear(tree: &LayoutTree, label: &str) {
        let mut points: Vec<Point> = Vec::new();
        for yi in -4..=32 {
            let y = yi as f32 * 7.0;
            for xi in -4..=40 {
                points.push(Point::new(xi as f32 * 9.0, y));
            }
        }
        for fragment in tree.text_fragments() {
            let r = fragment.rect;
            for x in [r.x, r.x + r.width * 0.5, r.right()] {
                for y in [r.y, r.y + r.height * 0.5, r.bottom()] {
                    points.push(Point::new(x, y));
                }
            }
        }
        for point in points {
            let indexed = text_position_at_content(tree, point);
            let linear = text_position_at_content_linear(tree, point);
            assert_eq!(indexed, linear, "{label}: mismatch at {point:?}");
        }
    }

    #[test]
    fn text_hit_index_matches_linear_scan_and_rebuilds_on_inner_scroll() {
        let html = r#"<!doctype html><style>
            html, body { margin: 0; padding: 0; }
            body { font-size: 16px; line-height: 22px; }
            #s { width: 220px; height: 90px; overflow: auto; }
            #tall { height: 300px; }
        </style><body>
            <div id="s">
                <p style="margin:0">Alpha beta gamma delta epsilon</p>
                <p style="margin:0">Second line with words that wrap around the container</p>
                <p style="margin:0">Third line</p>
            </div>
            <p style="margin:0">Below scroller text</p>
            <div id="tall"></div>
        </body>"#;
        let (dom, mut tree) = layout_for(html, 320.0, 200.0);
        assert_matches_linear(&tree, "initial");

        let scroller = dom.get_element_by_id("s").unwrap();
        let before = tree.scroll_state_revision();
        tree.set_inner_scroll_offset(scroller, Point::new(0.0, 37.5));
        assert!(tree.scroll_state_revision() > before);
        assert_matches_linear(&tree, "after inner scroll");
        {
            let slot = tree.text_hit_index.borrow();
            let index = slot.as_ref().expect("index built");
            assert_eq!(index.revision, tree.scroll_revision);
        }

        let (_, tree2) = layout_for(html, 200.0, 200.0);
        assert_ne!(tree2.layout_epoch(), tree.layout_epoch());
        assert_matches_linear(&tree2, "narrow layout");
    }
}
