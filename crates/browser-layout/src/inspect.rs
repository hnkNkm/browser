//! Hit testing, find-in-page and layout dumps.

use browser_common::{Affine2D, NodeId, Point, Rect};
use browser_css::{Display, PointerEvents, Position, Visibility};
use browser_gfx::compute_sticky_offset;
use serde_json::{Value, json};

use crate::boxtree::{BoxId, BoxKind, LayoutBox};
use crate::state::LayoutState;
use crate::{FindMatch, LayoutTree};

#[derive(Clone)]
struct HitEntry {
    node: NodeId,
    rects: Vec<Rect>,
    clip: Option<Rect>,
    inverse: Option<Affine2D>,
    pointer_none: bool,
    visible: bool,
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

/// Reverse paint-order hit testing.
pub(crate) fn hit_test(tree: &LayoutTree, viewport_point: Point, scroll: Point) -> Option<NodeId> {
    let zoom = tree.zoom;
    if !viewport_point.x.is_finite() || !viewport_point.y.is_finite() {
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
    for e in entries.iter().rev() {
        if e.pointer_none || !e.visible {
            continue;
        }
        if let Some(c) = e.clip {
            if !c.contains(point) {
                continue;
            }
        }
        let Some(inverse) = e.inverse else {
            continue;
        };
        let local_point = inverse.transform_point(point);
        if !e.rects.iter().any(|r| r.contains(local_point)) {
            continue;
        }
        if e.node == NodeId::ROOT {
            return None;
        }
        return Some(e.node);
    }
    None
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
    let visible = matches!(style.visibility(), Visibility::Visible);
    let pointer_none = matches!(style.pointer_events(), PointerEvents::None);

    // Apply this box's sticky or fixed translation (in content coordinates).
    if let Some(info) = &b.sticky {
        let containing_rect = tree.sticky_containing_rect(info);
        let effective = Point::new(scroll.x - acc.e, scroll.y - acc.f);
        let delta = compute_sticky_offset(
            b.rect,
            containing_rect,
            info.insets,
            tree.viewport,
            effective,
        );
        acc = Affine2D::translate(delta.x, delta.y) * acc;
    } else if matches!(style.position(), Position::Fixed) {
        acc = Affine2D::translate(scroll.x, scroll.y);
    }
    let box_acc = match crate::util::transform_matrix(style, b.rect) {
        Some(matrix) => acc * matrix,
        None => acc,
    };
    let inverse = invert_affine(box_acc);

    // Pop clip frames this positioned box escapes (its containing block lies
    // outside them); restore after its subtree.
    let mut popped_clips: Vec<HitClip> = Vec::new();
    if matches!(style.position(), Position::Absolute | Position::Fixed) {
        while let Some(top) = clips.last().copied() {
            if !tree.box_escapes_clip(top.owner, id) {
                break;
            }
            clips.pop();
            popped_clips.push(top);
        }
    }
    let clip = active_clip(clips);

    // Own entry (background/border area).
    if matches!(
        b.kind,
        BoxKind::Element | BoxKind::Text | BoxKind::Pseudo(_)
    ) && b.laid_out
    {
        if b.kind == BoxKind::Text {
            let mut rects = Vec::new();
            let mut host = None;
            for &i in &b.frag_indices {
                if let Some(f) = tree.fragments.get(i) {
                    rects.push(f.rect);
                    if host.is_none() {
                        host = Some(f.host);
                    }
                }
            }
            if !rects.is_empty() {
                out.push(HitEntry {
                    node: host.unwrap_or(b.node),
                    rects,
                    clip,
                    inverse,
                    pointer_none,
                    visible,
                });
            }
        } else {
            let rects: Vec<Rect> = if !b.inline_fragments.is_empty() {
                b.inline_fragments.clone()
            } else if b.rect.width > 0.0 && b.rect.height > 0.0 {
                vec![b.rect]
            } else {
                Vec::new()
            };
            if !rects.is_empty() {
                out.push(HitEntry {
                    node: b.node,
                    rects,
                    clip,
                    inverse,
                    pointer_none,
                    visible,
                });
            }
        }
    }

    // Clip applies to descendants for overflow != visible.
    let pushed_clip = if b.clips {
        let pad = box_acc.transform_rect(b.padding_rect());
        clips.push(HitClip {
            owner: id,
            rect: pad,
        });
        true
    } else {
        false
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
        collect_hit_entries(tree, c, clips, box_acc, scroll, out, depth + 1);
    }
    for c in normal_blocks {
        collect_hit_entries(tree, c, clips, box_acc, scroll, out, depth + 1);
    }
    for c in floats {
        collect_hit_entries(tree, c, clips, box_acc, scroll, out, depth + 1);
    }
    for c in inline {
        collect_hit_entries(tree, c, clips, box_acc, scroll, out, depth + 1);
    }
    for (_, _, c) in positioned {
        collect_hit_entries(tree, c, clips, box_acc, scroll, out, depth + 1);
    }
    if pushed_clip {
        clips.pop();
    }
    for frame in popped_clips.into_iter().rev() {
        clips.push(frame);
    }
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
                    if let Some(last) = rects.last_mut() {
                        if (last.y - r.y).abs() < 0.5 && r.x <= last.right() + 0.5 {
                            last.width = (r.right() - last.x).max(last.width);
                            continue;
                        }
                    }
                    rects.push(r);
                }
                if let Some(node) = node {
                    if !rects.is_empty() {
                        matches.push(FindMatch { rects, node });
                    }
                }
                pos += q.len();
            } else {
                pos += 1;
            }
        }
    }
    matches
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
