//! Scrollbar hit testing and drag interaction.
//!
//! Geometry comes from [`browser_layout::LayoutTree::scrollbar_snapshot`] so
//! painting (display-list scrollbar items) and interaction resolve the same
//! tracks/thumbs. Child-frame scrollbars are mapped into root viewport logical
//! pixels using the frame content transforms from the parent layout.

use browser_common::{Affine2D, EngineToUi, FrameId, NodeId, Point, Rect};
use browser_gfx::ScrollbarAxis;
use browser_layout::{ScrollbarGeometry, ScrollbarOwner, ScrollbarSnapshot};

use crate::frames::FrameLoadState;
use crate::page::PageEngine;

/// Which scroll offset a scrollbar controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollbarTarget {
    /// Page (viewport) scroll of a document.
    Page(FrameId),
    /// Inner scroll container in a document.
    Container {
        /// Document owning the container.
        frame: FrameId,
        /// Scroll container DOM node.
        node: NodeId,
    },
}

/// One resolved scrollbar hit region in root viewport logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollbarHit {
    pub target: ScrollbarTarget,
    pub axis: ScrollbarAxis,
    pub track: Rect,
    pub thumb: Rect,
    pub clip: Rect,
    pub max_scroll: f32,
    pub port: f32,
    pub scroll: f32,
}

/// One frame's inputs that determine its resolved scrollbar geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameScrollKey {
    frame: FrameId,
    layout_epoch: u64,
    scroll_x_bits: u32,
    scroll_y_bits: u32,
    scroll_revision: u64,
    loaded: bool,
    owner: Option<NodeId>,
}

/// Cached root-viewport scrollbar hits plus the inputs that produced them.
#[derive(Clone, Debug)]
pub(crate) struct ScrollbarHitsCache {
    root: FrameScrollKey,
    children: Vec<FrameScrollKey>,
    hits: Vec<ScrollbarHit>,
}

/// Active scrollbar pointer interaction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScrollbarDrag {
    pub target: ScrollbarTarget,
    pub axis: ScrollbarAxis,
    /// Pointer offset from the thumb start along the axis at pointer down.
    pub grab_offset: f32,
    /// Full track start along the axis in root logical pixels.
    pub track_start: f32,
    /// Full track length along the axis in root logical pixels.
    pub track_len: f32,
    /// Thumb length along the axis in root logical pixels.
    pub thumb_len: f32,
    pub max_scroll: f32,
    /// True while dragging the thumb; false after a track click (swallow
    /// subsequent pointer events until release).
    pub dragging: bool,
}

impl ScrollbarDrag {
    pub(crate) fn from_hit(hit: &ScrollbarHit, pointer: Point, dragging: bool) -> Self {
        let axis = hit.axis;
        let thumb_start = axis.rect_start(hit.thumb);
        let grab_offset = if dragging {
            (axis.axis_coord(pointer) - thumb_start).clamp(0.0, axis.track_len(hit.thumb))
        } else {
            0.0
        };
        Self {
            target: hit.target,
            axis,
            grab_offset,
            track_start: axis.rect_start(hit.track),
            track_len: axis.track_len(hit.track),
            thumb_len: axis.track_len(hit.thumb),
            max_scroll: hit.max_scroll,
            dragging,
        }
    }

    /// Scroll offset implied by `pointer` while dragging the thumb.
    pub(crate) fn drag_scroll(&self, pointer: Point) -> Option<f32> {
        if !self.dragging {
            return None;
        }
        let travel = (self.track_len - self.thumb_len).max(0.0);
        if travel <= 0.0 || self.max_scroll <= 0.0 {
            return Some(0.0);
        }
        let along = self.axis.axis_coord(pointer);
        let new_start =
            (along - self.grab_offset).clamp(self.track_start, self.track_start + travel);
        let value = (new_start - self.track_start) / travel * self.max_scroll;
        Some(value.clamp(0.0, self.max_scroll))
    }
}

/// Scroll offset after clicking the track at `pointer` (pages toward click).
pub(crate) fn track_click_scroll(hit: &ScrollbarHit, pointer: Point) -> f32 {
    let axis = hit.axis;
    let along = axis.axis_coord(pointer);
    let thumb_start = axis.rect_start(hit.thumb);
    let thumb_end = thumb_start + axis.track_len(hit.thumb);
    if along < thumb_start {
        (hit.scroll - hit.port).max(0.0)
    } else if along > thumb_end {
        (hit.scroll + hit.port).min(hit.max_scroll.max(0.0))
    } else {
        hit.scroll
    }
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 > x0 && y1 > y0 {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

fn map_geometry(
    geometry: ScrollbarGeometry,
    frame: FrameId,
    transform: Affine2D,
    parent_clip: Rect,
) -> Option<ScrollbarHit> {
    let track = transform.transform_rect(geometry.track);
    let thumb = transform.transform_rect(geometry.thumb);
    let clip = intersect(parent_clip, transform.transform_rect(geometry.clip))?;
    intersect(track, clip)?;
    let target = match geometry.owner {
        ScrollbarOwner::Page => ScrollbarTarget::Page(frame),
        ScrollbarOwner::Container(node) => ScrollbarTarget::Container { frame, node },
    };
    Some(ScrollbarHit {
        target,
        axis: geometry.axis,
        track,
        thumb,
        clip,
        max_scroll: geometry.max_scroll,
        port: geometry.port,
        scroll: geometry.scroll,
    })
}

impl PageEngine {
    /// All visible scrollbars in root viewport logical pixels, in approximate
    /// paint order (deepest child scrollbars first, root page scrollbars last).
    pub(crate) fn scrollbar_hits(&self) -> Vec<ScrollbarHit> {
        let root_snapshot = self.layout.scrollbar_snapshot(self.scroll);
        let viewport = self.layout.logical_viewport();
        let root_clip = Rect::new(0.0, 0.0, viewport.width.max(0.0), viewport.height.max(0.0));
        let mut out = Vec::new();
        self.collect_scrollbar_hits(
            FrameId::ROOT,
            &root_snapshot,
            Affine2D::IDENTITY,
            root_clip,
            &mut out,
        );
        out
    }

    fn collect_scrollbar_hits(
        &self,
        frame: FrameId,
        snapshot: &ScrollbarSnapshot,
        to_root: Affine2D,
        clip: Rect,
        out: &mut Vec<ScrollbarHit>,
    ) {
        let children: &[FrameId] = if frame == FrameId::ROOT {
            self.frames.root_children()
        } else {
            self.frames
                .get(frame)
                .map(|doc| doc.child_order.as_slice())
                .unwrap_or(&[])
        };
        for &child_id in children {
            let Some(doc) = self.frames.get(child_id) else {
                continue;
            };
            if doc.load != FrameLoadState::Loaded {
                continue;
            }
            let Some(owner) = doc.owner_node else {
                continue;
            };
            let Some(frame_viewport) = snapshot.frames.get(&owner) else {
                continue;
            };
            let child_to_root = to_root * frame_viewport.transform;
            let Some(child_clip) = intersect(clip, to_root.transform_rect(frame_viewport.clip))
            else {
                continue;
            };
            let child_snapshot = doc.layout.scrollbar_snapshot(doc.scroll);
            self.collect_scrollbar_hits(child_id, &child_snapshot, child_to_root, child_clip, out);
        }
        for &geometry in &snapshot.scrollbars {
            if let Some(hit) = map_geometry(geometry, frame, to_root, clip) {
                out.push(hit);
            }
        }
    }

    fn scrollbar_root_key(&self) -> FrameScrollKey {
        FrameScrollKey {
            frame: FrameId::ROOT,
            layout_epoch: self.layout.layout_epoch(),
            scroll_x_bits: self.scroll.x.to_bits(),
            scroll_y_bits: self.scroll.y.to_bits(),
            scroll_revision: self.layout.scroll_state_revision(),
            loaded: true,
            owner: None,
        }
    }

    fn scrollbar_child_key(
        &self,
        frame: FrameId,
        doc: &crate::frames::FrameDocument,
    ) -> FrameScrollKey {
        FrameScrollKey {
            frame,
            layout_epoch: doc.layout.layout_epoch(),
            scroll_x_bits: doc.scroll.x.to_bits(),
            scroll_y_bits: doc.scroll.y.to_bits(),
            scroll_revision: doc.layout.scroll_state_revision(),
            loaded: doc.load == FrameLoadState::Loaded,
            owner: doc.owner_node,
        }
    }

    fn push_scrollbar_frame_keys(&self, frame: FrameId, out: &mut Vec<FrameScrollKey>) {
        let children: &[FrameId] = if frame == FrameId::ROOT {
            self.frames.root_children()
        } else {
            self.frames
                .get(frame)
                .map(|doc| doc.child_order.as_slice())
                .unwrap_or(&[])
        };
        for &child_id in children {
            let Some(doc) = self.frames.get(child_id) else {
                continue;
            };
            out.push(self.scrollbar_child_key(child_id, doc));
            self.push_scrollbar_frame_keys(child_id, out);
        }
    }

    /// Compare the cached per-frame keys with the current frame tree without
    /// allocating; returns false as soon as any layout/scroll/load input
    /// differs or the tree shape changed.
    fn scrollbar_children_match(
        &self,
        frame: FrameId,
        cache: &ScrollbarHitsCache,
        index: &mut usize,
    ) -> bool {
        let children: &[FrameId] = if frame == FrameId::ROOT {
            self.frames.root_children()
        } else {
            match self.frames.get(frame) {
                Some(doc) => doc.child_order.as_slice(),
                None => return false,
            }
        };
        for &child_id in children {
            let Some(doc) = self.frames.get(child_id) else {
                continue;
            };
            let Some(cached) = cache.children.get(*index) else {
                return false;
            };
            if *cached != self.scrollbar_child_key(child_id, doc) {
                return false;
            }
            *index += 1;
            if !self.scrollbar_children_match(child_id, cache, index) {
                return false;
            }
        }
        true
    }

    fn scrollbar_cache_matches(&self, cache: &ScrollbarHitsCache) -> bool {
        if cache.root != self.scrollbar_root_key() {
            return false;
        }
        let mut index = 0usize;
        self.scrollbar_children_match(FrameId::ROOT, cache, &mut index)
            && index == cache.children.len()
    }

    fn ensure_scrollbar_hits_cache(&mut self) {
        if let Some(cache) = self.scrollbar_hits_cache.as_ref()
            && self.scrollbar_cache_matches(cache)
        {
            return;
        }
        let root = self.scrollbar_root_key();
        let mut children = Vec::new();
        self.push_scrollbar_frame_keys(FrameId::ROOT, &mut children);
        let hits = self.scrollbar_hits();
        self.scrollbar_hits_cache = Some(ScrollbarHitsCache {
            root,
            children,
            hits,
        });
    }

    /// Topmost scrollbar under root viewport logical point `(x, y)`.
    pub(crate) fn scrollbar_hit_at(&mut self, x: f32, y: f32) -> Option<ScrollbarHit> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.ensure_scrollbar_hits_cache();
        let point = Point::new(x, y);
        self.scrollbar_hits_cache.as_ref().and_then(|cache| {
            cache
                .hits
                .iter()
                .rev()
                .find(|hit| hit.clip.contains(point) && hit.track.contains(point))
                .copied()
        })
    }

    /// Directly set one scrollbar-controlled offset and repaint.
    ///
    /// Returns an empty vector when the offset is unchanged or the target no
    /// longer exists; otherwise queues the matching scroll event and returns
    /// the repainted frame.
    pub(crate) fn apply_scrollbar_scroll(
        &mut self,
        target: ScrollbarTarget,
        axis: ScrollbarAxis,
        value: f32,
    ) -> Vec<EngineToUi> {
        if !value.is_finite() {
            return Vec::new();
        }
        let value = value.max(0.0);
        let mut root_page_changed = false;
        let mut root_inner_changed = false;
        let mut child_changed = false;
        let mut changed_inner: Option<(FrameId, NodeId)> = None;
        let mut changed_page: Option<FrameId> = None;
        match target {
            ScrollbarTarget::Page(frame) => {
                if frame == FrameId::ROOT {
                    let max = self.max_scroll();
                    let old = self.scroll;
                    let next = axis
                        .with_scroll_component(old, value.clamp(0.0, axis.scroll_component(max)));
                    if next != old {
                        self.scroll = next;
                        self.update_history_scroll();
                        root_page_changed = true;
                        changed_page = Some(FrameId::ROOT);
                    }
                } else if let Some(doc) = self.frames.get_mut(frame) {
                    let max = doc.max_scroll();
                    let old = doc.scroll;
                    let next = axis
                        .with_scroll_component(old, value.clamp(0.0, axis.scroll_component(max)));
                    if next != old {
                        doc.scroll = next;
                        child_changed = true;
                        changed_page = Some(frame);
                    }
                }
            }
            ScrollbarTarget::Container { frame, node } => {
                if frame == FrameId::ROOT {
                    let Some(max) = self.layout.max_inner_scroll(node) else {
                        return Vec::new();
                    };
                    let old = self.inner_scroll.get(&node).copied().unwrap_or(Point::ZERO);
                    let next = axis
                        .with_scroll_component(old, value.clamp(0.0, axis.scroll_component(max)));
                    if next != old {
                        self.inner_scroll.insert(node, next);
                        self.layout.set_inner_scroll_offset(node, next);
                        root_inner_changed = true;
                        changed_inner = Some((FrameId::ROOT, node));
                    }
                } else if let Some(doc) = self.frames.get_mut(frame) {
                    let Some(max) = doc.layout.max_inner_scroll(node) else {
                        return Vec::new();
                    };
                    let old = doc.inner_scroll.get(&node).copied().unwrap_or(Point::ZERO);
                    let next = axis
                        .with_scroll_component(old, value.clamp(0.0, axis.scroll_component(max)));
                    if next != old {
                        doc.inner_scroll.insert(node, next);
                        doc.layout.set_inner_scroll_offset(node, next);
                        child_changed = true;
                        changed_inner = Some((frame, node));
                    }
                }
            }
        }
        if !root_page_changed && !root_inner_changed && !child_changed {
            return Vec::new();
        }
        if child_changed {
            self.sync_current_history_frames();
        }
        self.notify_js_observers();
        let lazy_frames = self.check_lazy_frames_and_trim();
        let lazy_changed = !lazy_frames.is_empty();
        if let Some((frame, _)) = changed_inner
            && frame != FrameId::ROOT
            && let Some(doc) = self.frames.get_mut(frame)
        {
            doc.display_list_valid = false;
        }
        let rebuild = root_inner_changed || child_changed || lazy_changed;
        let events = if self.dom.generation() != self.last_built_generation {
            for &frame in &lazy_frames {
                self.invalidate_child_display_list(frame);
            }
            self.finish_root_dom_mutation(Some(&[]), false, true, false)
        } else {
            let frame = if rebuild {
                let mut root_nodes: Vec<NodeId> = Vec::new();
                let mut child_frames: Vec<FrameId> = Vec::new();
                if let Some((frame, node)) = changed_inner {
                    if frame == FrameId::ROOT {
                        root_nodes.push(node);
                    } else {
                        child_frames.push(frame);
                    }
                }
                if let Some(frame) = changed_page
                    && frame != FrameId::ROOT
                    && !child_frames.contains(&frame)
                {
                    child_frames.push(frame);
                }
                for &frame in &lazy_frames {
                    if frame != FrameId::ROOT && !child_frames.contains(&frame) {
                        child_frames.push(frame);
                    }
                }
                self.rebuild_display_list_for_scroll_changes(&root_nodes, &child_frames, false);
                self.paint_scroll_frame()
            } else {
                self.paint_scroll_frame()
            };
            vec![EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            }]
        };
        if let Some((frame_id, node)) = changed_inner {
            self.queue_inner_scroll_event(frame_id, node);
        }
        if let Some(frame_id) = changed_page {
            self.queue_page_scroll_event(frame_id);
        }
        events
    }
}
