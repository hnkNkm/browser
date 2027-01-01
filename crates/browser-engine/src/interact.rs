//! Command dispatch, pointer/keyboard/text input, focus, scrolling, zoom,
//! resize, find-in-page and memory/visibility handling.

use browser_common::{
    CursorIcon, EngineToUi, FrameId, KeyEvent, MemoryTrimLevel, Modifiers, MouseButton, NodeId,
    Point, Rect, Size, UiToEngine,
};
use browser_css::Cursor as CssCursor;
use browser_dom::{DomTree, FormControlState};
use browser_js::{DomEvent, MouseEventData};
use browser_layout::{TextPosition, TextSelection};
use rustc_hash::FxHashMap;

use crate::forms;
use crate::frames::{FrameLoadState, HitTarget, MAX_FRAME_DEPTH};
use crate::load::web_to_local_blocked;
use crate::page::{HoverStyleChange, PageEngine, PostRequest};
use crate::scrollbar::{ScrollbarDrag, ScrollbarTarget, track_click_scroll};

enum ScrollTarget {
    Container { frame: FrameId, node: NodeId },
    Page(FrameId),
}

#[derive(Default)]
struct FindScrollChanges {
    root_inner_nodes: Vec<NodeId>,
    child_frames: Vec<FrameId>,
}

/// Cleared child-frame selection: frame plus old/new highlight rects (child
/// local coordinates) for partial invalidation.
type ClearedChildSelection = (FrameId, Option<Vec<Rect>>, Option<Vec<Rect>>);

impl FindScrollChanges {
    fn add_root_inner(&mut self, node: NodeId) {
        if !self.root_inner_nodes.contains(&node) {
            self.root_inner_nodes.push(node);
        }
    }

    fn add_child_frame(&mut self, frame: FrameId) {
        if frame != FrameId::ROOT && !self.child_frames.contains(&frame) {
            self.child_frames.push(frame);
        }
    }

    fn merge_reveal(&mut self, reveal: crate::frames::FrameRevealChanges) {
        for node in reveal.root_inner_nodes {
            self.add_root_inner(node);
        }
        for frame in reveal.child_frames {
            self.add_child_frame(frame);
        }
    }
}

fn drop_frame_ready_from(events: &mut Vec<EngineToUi>, start: usize) {
    let mut tail = events.split_off(start);
    tail.retain(|event| !matches!(event, EngineToUi::FrameReady { .. }));
    events.extend(tail);
}

fn has_navigation(events: &[EngineToUi]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
}

impl PageEngine {
    /// Single dispatch entry for every UI command.
    pub fn handle_command(&mut self, cmd: UiToEngine) -> Vec<EngineToUi> {
        let mut events = std::mem::take(&mut self.pending_events);
        let is_scroll = matches!(cmd, UiToEngine::Scroll { .. });
        let mut produced = match cmd {
            UiToEngine::Navigate { url, referrer, .. } => self.navigate(url, referrer),
            UiToEngine::Reload { bypass_cache, .. } => self.reload(bypass_cache),
            UiToEngine::Stop { .. } => {
                if let Some(token) = self.take_cancellation() {
                    token.cancel();
                }
                self.loading = false;
                Vec::new()
            }
            UiToEngine::GoBack { .. } => self.go_back(),
            UiToEngine::GoForward { .. } => self.go_forward(),
            UiToEngine::Resize {
                width,
                height,
                scale_factor,
                ..
            } => self.resize(width, height, scale_factor),
            UiToEngine::Scroll {
                delta_x, delta_y, ..
            } => self.scroll_by(delta_x, delta_y),
            UiToEngine::SetZoom { zoom, .. } => self.set_zoom(zoom),
            UiToEngine::PointerMove { x, y, .. } => self.pointer_move(x, y),
            UiToEngine::PointerDown {
                x,
                y,
                button,
                modifiers,
                ..
            } => self.pointer_down(x, y, button, modifiers),
            UiToEngine::PointerUp {
                x,
                y,
                button,
                modifiers,
                ..
            } => self.pointer_up(x, y, button, modifiers),
            UiToEngine::KeyInput { key, .. } => self.key_input(key),
            UiToEngine::TextInput { text, .. } => self.text_input(&text),
            UiToEngine::FindInPage {
                query,
                case_sensitive,
                ..
            } => self.find_in_page(&query, case_sensitive),
            UiToEngine::FindNext { forward, .. } => self.find_next(forward),
            UiToEngine::ClearFind { .. } => self.clear_find(),
            UiToEngine::SetVisibility { visible, .. } => self.set_visibility(visible),
            UiToEngine::TrimMemory { level, .. } => self.trim_memory(level),
            UiToEngine::SuspendTab { .. } => {
                let snapshot = self.snapshot();
                self.scrollbar_drag = None;
                self.clear_for_suspend();
                self.cached_sheets = None;
                self.cached_style_index = None;
                self.cached_stylesheet_generation = None;
                self.container_sizes.clear();
                self.pending_hover_generation = None;
                self.overlay_display_list = None;
                self.clear_overlay_layer();
                self.frames.clear();
                vec![EngineToUi::TabSuspended {
                    tab_id: self.tab_id,
                    snapshot,
                }]
            }
            UiToEngine::RestoreTab { snapshot, .. } => self.restore_from_snapshot(&snapshot),
            UiToEngine::CloseTab { .. } => {
                self.dispatch_unload_events();
                if let Some(token) = self.take_cancellation() {
                    token.cancel();
                }
                self.js = None;
                self.loading = false;
                self.visible = false;
                self.last_frame = None;
                self.media_reset_document();
                self.clear_streams();
                self.frames.clear();
                self.pending_frame_messages.clear();
                self.pending_frame_navs.clear();
                self.pending_frame_focus.clear();
                self.focused_frame = FrameId::ROOT;
                self.pointer_target = None;
                self.pressed_target = None;
                self.scrollbar_drag = None;
                self.find_match_frames.clear();
                self.scroll_tiles.reset();
                self.frame_pool.clear();
                self.scrollbar_hits_cache = None;
                Vec::new()
            }
            UiToEngine::CaptureSnapshot { .. } => Vec::new(),
            UiToEngine::FileInputResult { path, .. } => self.apply_file_input_result(path),
            UiToEngine::RecycleFrameBuffer { pixels, .. } => {
                self.recycle_frame_buffer(pixels);
                Vec::new()
            }
            UiToEngine::MediaEvent {
                media_id, event, ..
            } => {
                self.handle_media_event(media_id, event);
                Vec::new()
            }
            UiToEngine::StreamWake { .. } => {
                let mut produced = self.run_tick_js(crate::util::unix_now_ms());
                let mut side = Vec::new();
                let _ = self.process_js_side_effects(&mut side);
                produced.append(&mut side);
                produced
            }
        };
        events.append(&mut produced);
        self.flush_scroll_events(&mut events);
        let media_dispatched = self.flush_media(&mut events);
        if media_dispatched {
            let _ = self.process_js_side_effects(&mut events);
            let _ = self.flush_media(&mut events);
        }
        if !is_scroll
            && events
                .iter()
                .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
            && !events
                .iter()
                .any(|event| matches!(event, EngineToUi::FindResults { .. }))
            && let Some(find) = self.find_results_event()
        {
            events.push(find);
        }
        events
    }

    /// Periodic tick driven by the tab worker (~50 ms). Runs JS microtasks and
    /// due timers, processes queued JavaScript navigations and recomputes
    /// style/layout/paint when the DOM changed.
    pub fn tick(&mut self, now_ms: u64) -> Vec<EngineToUi> {
        let mut events = self.tick_inner(now_ms);
        let media_dispatched = self.flush_media(&mut events);
        if media_dispatched {
            let _ = self.process_js_side_effects(&mut events);
            let _ = self.flush_media(&mut events);
        }
        events
    }

    fn tick_inner(&mut self, now_ms: u64) -> Vec<EngineToUi> {
        let mut events = std::mem::take(&mut self.pending_events);
        if self.suspended {
            return events;
        }
        let js_active = self.js.is_some() && self.js_enabled && !self.js_disabled_for_load;
        let has_pending_image_work =
            !self.pending_dynamic_images.is_empty() || !self.pending_dynamic_stylesheets.is_empty();
        if js_active || has_pending_image_work {
            let mut js_events = self.run_tick_js(now_ms);
            events.append(&mut js_events);
            let mut side = Vec::new();
            let navigated = self.process_js_side_effects(&mut side);
            events.append(&mut side);
            if navigated {
                return events;
            }
            if self.js.is_some() && self.js_enabled && !self.js_disabled_for_load {
                let key = self.observer_key();
                if self.last_observer_key != Some(key) {
                    self.notify_js_observers();
                    self.last_observer_key = Some(self.observer_key());
                    let mut observer_side = Vec::new();
                    let navigated = self.process_js_side_effects(&mut observer_side);
                    events.append(&mut observer_side);
                    if navigated {
                        return events;
                    }
                    if !self.pending_dynamic_images.is_empty()
                        || !self.pending_dynamic_stylesheets.is_empty()
                    {
                        let final_url = self.url.clone();
                        events.extend(self.load_dynamic_images(&final_url, None));
                        let mut image_side = Vec::new();
                        let navigated = self.process_js_side_effects(&mut image_side);
                        events.append(&mut image_side);
                        if navigated {
                            return events;
                        }
                    }
                }
            }
        }
        let mut child_js_events = self.run_child_js_tick(now_ms);
        events.append(&mut child_js_events);
        self.flush_scroll_events(&mut events);
        let mut frame_nav_events = self.process_pending_frame_navs();
        events.append(&mut frame_nav_events);
        let mut message_events = self.deliver_pending_frame_messages();
        events.append(&mut message_events);
        self.process_pending_frame_focus();
        // Check lazy-frame loading/trimming before child hover marks a child
        // display list invalid for partial recomposition; otherwise the
        // visible-invalid-child scan would mistake that expected invalidation
        // for a stale frame and reset the whole composition.
        let lazy_frames = self.check_lazy_frames_and_trim();
        let lazy_changed = !lazy_frames.is_empty();
        let child_hover = if self.visible {
            self.process_child_pending_hover()
        } else {
            crate::frames::ChildHoverChanges::default()
        };
        let child_hover_changed = child_hover.changed();
        if self.dom.generation() != self.last_built_generation {
            // Hidden tabs keep JS/DOM state current but defer layout and
            // rasterization until they become visible again.
            if !self.visible {
                return events;
            }
            if self.pending_root_focus_generation().is_some()
                && self.try_finish_root_focus_change(&[], &mut events)
            {
                if let Some(find) = self.find_results_event() {
                    events.push(find);
                }
                return events;
            }
            let pending_hover = self.pending_hover_generation == Some(self.dom.generation());
            let hover_change = if pending_hover {
                Some(self.recompute_hover_styles())
            } else {
                None
            };
            match hover_change {
                Some(HoverStyleChange::Unchanged) => {
                    // Hover flags changed without affecting any computed style.
                    self.last_built_generation = self.dom.generation();
                    self.pending_hover_generation = None;
                    if child_hover_changed || lazy_changed {
                        let mut changes = self.lazy_child_changes(&lazy_frames);
                        if child_hover_changed {
                            changes.extend(child_hover.paint_only.iter().cloned());
                        }
                        if self.find_query.is_empty() && !changes.is_empty() {
                            self.apply_child_rect_composition(&changes, &mut events);
                        } else {
                            self.rebuild_display_list();
                            let frame = self.paint_frame_with_seed(false);
                            events.push(EngineToUi::FrameReady {
                                tab_id: self.tab_id,
                                frame,
                            });
                        }
                        if let Some(find) = self.find_results_event() {
                            events.push(find);
                        }
                    }
                    return events;
                }
                Some(HoverStyleChange::PaintOnly {
                    old,
                    new,
                    full_reset,
                }) => {
                    // Paint-only hover: box styles were updated in place, so
                    // skip layout entirely and only rebuild/paint the display
                    // list, invalidating tiles intersecting the changed bounds.
                    self.last_built_generation = self.dom.generation();
                    self.pending_hover_generation = None;
                    if !self.find_query.is_empty() {
                        self.refresh_find_matches();
                        self.invalidate_child_display_lists();
                    }
                    let mut rects = Vec::new();
                    if let Some(rect) = old {
                        rects.push(rect);
                    }
                    if let Some(rect) = new {
                        rects.push(rect);
                    }
                    let mut changes = self.lazy_child_changes(&lazy_frames);
                    if child_hover_changed {
                        changes.extend(child_hover.paint_only.iter().cloned());
                    }
                    if !full_reset && self.find_query.is_empty() && !changes.is_empty() {
                        self.apply_rect_composition(&rects, &changes, &mut events);
                    } else {
                        let partial = if full_reset || !self.find_query.is_empty() {
                            self.rebuild_display_list();
                            false
                        } else if rects.is_empty() {
                            self.rebuild_display_list_keeping_tiles();
                            true
                        } else {
                            self.rebuild_display_list_after_scroll(&rects, &[])
                        };
                        let frame = if partial {
                            self.paint_scroll_frame()
                        } else {
                            self.paint_frame_with_seed(false)
                        };
                        events.push(EngineToUi::FrameReady {
                            tab_id: self.tab_id,
                            frame,
                        });
                    }
                    if let Some(find) = self.find_results_event() {
                        events.push(find);
                    }
                    return events;
                }
                Some(HoverStyleChange::Layout) => {
                    // Layout-affecting hover styles were already recomputed;
                    // rebuild layout and use bounded partial invalidation.
                    for &frame in &lazy_frames {
                        self.invalidate_child_display_list(frame);
                    }
                    events.extend(self.finish_root_dom_mutation(Some(&[]), true, false, true));
                    if let Some(find) = self.find_results_event() {
                        events.push(find);
                    }
                    return events;
                }
                None => {
                    // Script/root DOM mutation: restyle from cached sheets,
                    // relayout and invalidate only changed visual bounds.
                    for &frame in &lazy_frames {
                        self.invalidate_child_display_list(frame);
                    }
                    events.extend(self.finish_root_dom_mutation(Some(&[]), true, false, false));
                    if let Some(find) = self.find_results_event() {
                        events.push(find);
                    }
                    return events;
                }
            }
        } else if self.visible && (child_hover_changed || lazy_changed) {
            if !self.find_query.is_empty() {
                self.refresh_find_matches();
                self.invalidate_child_display_lists();
            }
            let mut changes = self.lazy_child_changes(&lazy_frames);
            if child_hover_changed {
                changes.extend(child_hover.paint_only.iter().cloned());
            }
            if self.find_query.is_empty() && !changes.is_empty() {
                self.apply_child_rect_composition(&changes, &mut events);
            } else {
                self.rebuild_display_list();
                let frame = self.paint_frame_with_seed(false);
                events.push(EngineToUi::FrameReady {
                    tab_id: self.tab_id,
                    frame,
                });
            }
            if let Some(find) = self.find_results_event() {
                events.push(find);
            }
        }
        events
    }

    // ------------------------------------------------------------------
    // Viewport / scroll / zoom / find
    // ------------------------------------------------------------------

    fn scroll_targets(&self) -> Vec<ScrollTarget> {
        let mut targets = Vec::new();
        let (mut frame, mut entry_node) = match self.pointer_target {
            None => (FrameId::ROOT, None),
            Some(HitTarget::Node(frame, node)) => (frame, Some(node)),
            Some(HitTarget::Frame(parent, owner)) => {
                if let Some(child) = self.frames.child_for_owner(parent, owner) {
                    (child, None)
                } else {
                    (parent, Some(owner))
                }
            }
        };
        let mut guard = 0usize;
        loop {
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                break;
            }
            let layout = if frame == FrameId::ROOT {
                &self.layout
            } else if let Some(doc) = self.frames.get(frame) {
                &doc.layout
            } else {
                break;
            };
            if let Some(node) = entry_node {
                for ancestor in layout.scrollable_ancestors(node) {
                    targets.push(ScrollTarget::Container {
                        frame,
                        node: ancestor,
                    });
                }
            }
            targets.push(ScrollTarget::Page(frame));
            if frame == FrameId::ROOT {
                break;
            }
            let Some(doc) = self.frames.get(frame) else {
                break;
            };
            entry_node = doc.owner_node;
            frame = doc.parent.unwrap_or(FrameId::ROOT);
        }
        targets
    }

    pub(crate) fn scroll_by(&mut self, delta_x: f32, delta_y: f32) -> Vec<EngineToUi> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Vec::new();
        }
        let old_root_scroll = self.scroll;
        let targets = self.scroll_targets();
        let mut remaining_x = delta_x;
        let mut remaining_y = delta_y;
        let mut root_page_changed = false;
        let mut child_page_changed = false;
        let mut root_inner_changed = false;
        let mut child_inner_changed = false;
        let mut changed_inner: Vec<(FrameId, NodeId)> = Vec::new();
        let mut changed_pages: Vec<FrameId> = Vec::new();
        for target in targets {
            if remaining_x == 0.0 && remaining_y == 0.0 {
                break;
            }
            match target {
                ScrollTarget::Container { frame, node } => {
                    if frame == FrameId::ROOT {
                        let max = self.layout.max_inner_scroll(node).unwrap_or(Point::ZERO);
                        let old = self.inner_scroll.get(&node).copied().unwrap_or(Point::ZERO);
                        let nx = (old.x + remaining_x).clamp(0.0, max.x);
                        let ny = (old.y + remaining_y).clamp(0.0, max.y);
                        let ax = nx - old.x;
                        let ay = ny - old.y;
                        if ax != 0.0 || ay != 0.0 {
                            let next = Point::new(nx, ny);
                            self.inner_scroll.insert(node, next);
                            self.layout.set_inner_scroll_offset(node, next);
                            changed_inner.push((FrameId::ROOT, node));
                            root_inner_changed = true;
                        }
                        remaining_x -= ax;
                        remaining_y -= ay;
                    } else {
                        let Some(doc) = self.frames.get_mut(frame) else {
                            break;
                        };
                        let max = doc.layout.max_inner_scroll(node).unwrap_or(Point::ZERO);
                        let old = doc.inner_scroll.get(&node).copied().unwrap_or(Point::ZERO);
                        let nx = (old.x + remaining_x).clamp(0.0, max.x);
                        let ny = (old.y + remaining_y).clamp(0.0, max.y);
                        let ax = nx - old.x;
                        let ay = ny - old.y;
                        if ax != 0.0 || ay != 0.0 {
                            let next = Point::new(nx, ny);
                            doc.inner_scroll.insert(node, next);
                            doc.layout.set_inner_scroll_offset(node, next);
                            changed_inner.push((frame, node));
                            child_inner_changed = true;
                        }
                        remaining_x -= ax;
                        remaining_y -= ay;
                    }
                }
                ScrollTarget::Page(frame) => {
                    if frame == FrameId::ROOT {
                        let max = self.max_scroll();
                        let old = self.scroll;
                        let nx = (old.x + remaining_x).clamp(0.0, max.x);
                        let ny = (old.y + remaining_y).clamp(0.0, max.y);
                        let ax = nx - old.x;
                        let ay = ny - old.y;
                        self.scroll = Point::new(nx, ny);
                        if ax != 0.0 || ay != 0.0 {
                            root_page_changed = true;
                            changed_pages.push(FrameId::ROOT);
                            self.update_history_scroll();
                        }
                        remaining_x -= ax;
                        remaining_y -= ay;
                    } else {
                        let Some(doc) = self.frames.get_mut(frame) else {
                            break;
                        };
                        let max = doc.max_scroll();
                        let old = doc.scroll;
                        let nx = (old.x + remaining_x).clamp(0.0, max.x);
                        let ny = (old.y + remaining_y).clamp(0.0, max.y);
                        let ax = nx - old.x;
                        let ay = ny - old.y;
                        doc.scroll = Point::new(nx, ny);
                        if ax != 0.0 || ay != 0.0 {
                            child_page_changed = true;
                            changed_pages.push(frame);
                        }
                        remaining_x -= ax;
                        remaining_y -= ay;
                    }
                }
            }
        }
        let child_changed = child_page_changed || child_inner_changed;
        if !root_page_changed && !root_inner_changed && !child_changed {
            return Vec::new();
        }
        if child_changed {
            self.sync_current_history_frames();
        }
        self.notify_js_observers();
        let lazy_frames = self.check_lazy_frames_and_trim();
        let lazy_changed = !lazy_frames.is_empty();
        if child_inner_changed {
            let mut tree = std::mem::take(&mut self.frames);
            for &(frame, _) in &changed_inner {
                if frame != FrameId::ROOT
                    && let Some(doc) = tree.get_mut(frame)
                {
                    doc.display_list_valid = false;
                }
            }
            self.frames = tree;
        }
        let rebuild = root_inner_changed || child_changed || lazy_changed;
        // Subpixel wheel deltas can move the logical offset without moving
        // the snapped physical scroll origin. In that case the previous frame
        // is already pixel-identical (tiles, overlays, scrollbars all use the
        // snapped offset), so skip painting while still updating history and
        // dispatching scroll events below. DOM/observer mutations and lazy
        // frame changes must still repaint.
        let snapped_scroll_unchanged = root_page_changed
            && !rebuild
            && self.display_list_valid
            && self.dom.generation() == self.last_built_generation
            && self.snapped_scroll_offset(old_root_scroll)
                == self.snapped_scroll_offset(self.scroll);
        let mut events = if self.dom.generation() != self.last_built_generation {
            for &frame in &lazy_frames {
                self.invalidate_child_display_list(frame);
            }
            self.finish_root_dom_mutation(Some(&[]), false, true, false)
        } else if snapped_scroll_unchanged {
            Vec::new()
        } else {
            let frame = if rebuild {
                let root_nodes: Vec<NodeId> = changed_inner
                    .iter()
                    .filter_map(|&(frame, node)| (frame == FrameId::ROOT).then_some(node))
                    .collect();
                let mut child_frames: Vec<FrameId> = changed_pages
                    .iter()
                    .copied()
                    .filter(|frame| *frame != FrameId::ROOT)
                    .collect();
                for &(frame, _) in &changed_inner {
                    if frame != FrameId::ROOT && !child_frames.contains(&frame) {
                        child_frames.push(frame);
                    }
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
        for (frame_id, node) in changed_inner {
            self.queue_inner_scroll_event(frame_id, node);
        }
        for frame_id in changed_pages {
            self.queue_page_scroll_event(frame_id);
        }
        self.flush_scroll_events(&mut events);
        events
    }

    pub(crate) fn scroll_to(&mut self, x: f32, y: f32) {
        let max = self.max_scroll();
        let x = if x.is_finite() { x } else { self.scroll.x };
        let y = if y.is_finite() { y } else { self.scroll.y };
        let next = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
        if next.x == self.scroll.x && next.y == self.scroll.y {
            return;
        }
        self.scroll = next;
        self.update_history_scroll();
        self.queue_page_scroll_event(FrameId::ROOT);
        self.notify_js_observers();
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32, scale_factor: f32) -> Vec<EngineToUi> {
        let viewport = Size::new(
            (width.max(1) as f32).min(16_384.0),
            (height.max(1) as f32).min(16_384.0),
        );
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor.clamp(0.25, 8.0)
        } else {
            self.scale_factor
        };
        if viewport == self.viewport && (scale - self.scale_factor).abs() <= 1.0e-6 {
            return Vec::new();
        }
        self.viewport = viewport;
        self.scale_factor = scale;
        self.scrollbar_drag = None;
        // Frame dimensions changed: recycled buffers from the old viewport
        // cannot satisfy the new frame size and would otherwise stay retained.
        self.frame_pool.clear();
        if !self.visible {
            // Background tabs must not rasterize 4K frames during a resize or
            // tab activation burst; defer style/layout/paint until shown.
            self.display_list_valid = false;
            self.geometry_dirty = true;
            self.overlay_display_list = None;
            self.clear_overlay_layer();
            self.scroll_tiles.reset();
            self.last_frame = None;
            return Vec::new();
        }
        let before_generation = self.dom.generation();
        let frame = self.relayout_and_paint_with_seed(false);
        self.settle_js_observers(2);
        let frame = if self.dom.generation() != before_generation {
            self.paint_frame()
        } else {
            frame
        };
        // Memory reports are intentionally omitted from resize frames: they
        // scan the DOM/style/layout trees and resize bursts are already
        // coalesced by the worker/app. Load, visibility and trim still report.
        vec![EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        }]
    }

    pub(crate) fn set_zoom(&mut self, zoom: f32) -> Vec<EngineToUi> {
        if !zoom.is_finite() || zoom <= 0.0 {
            return Vec::new();
        }
        let zoom = zoom.clamp(0.25, 5.0);
        if (zoom - self.zoom).abs() < f32::EPSILON {
            return Vec::new();
        }
        self.zoom = zoom;
        self.scrollbar_drag = None;
        let before_generation = self.dom.generation();
        let frame = self.relayout_and_paint_with_seed(false);
        self.settle_js_observers(2);
        let frame = if self.dom.generation() != before_generation {
            self.paint_frame()
        } else {
            frame
        };
        vec![
            EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            },
            self.memory_event(),
        ]
    }

    pub(crate) fn find_counts(&self) -> (usize, usize) {
        let total = self.find_matches.len();
        let current = if total == 0 {
            0
        } else {
            self.find_current.map_or(1, |index| index + 1)
        };
        (current, total)
    }

    pub(crate) fn find_in_page(&mut self, query: &str, case_sensitive: bool) -> Vec<EngineToUi> {
        self.find_query = query.to_string();
        self.find_case_sensitive = case_sensitive;
        self.find_current = None;
        self.refresh_find_matches();
        self.invalidate_child_display_lists();
        if self.dom.generation() != self.last_built_generation {
            self.rebuild_styles();
            self.rebuild_layout();
        }
        self.scroll_current_match_into_view();
        self.invalidate_child_display_lists();
        self.rebuild_display_list();
        let frame = self.paint_frame();
        let (current, total) = self.find_counts();
        vec![
            EngineToUi::FindResults {
                tab_id: self.tab_id,
                current,
                total,
            },
            EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            },
        ]
    }

    pub(crate) fn find_next(&mut self, forward: bool) -> Vec<EngineToUi> {
        if self.find_matches.is_empty() {
            return Vec::new();
        }
        let len = self.find_matches.len();
        let current = self.find_current.unwrap_or(0);
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let old_current = self.find_current;
        self.find_current = Some(next);
        // Only child frames containing the old or new current match change
        // their highlight; other child display lists stay valid so the
        // partial invalidation path can preserve unaffected tiles.
        let mut highlight_frames: Vec<FrameId> = Vec::new();
        for index in [old_current, Some(next)].into_iter().flatten() {
            if let Some(frame) = self.find_match_frames.get(index).copied()
                && frame != FrameId::ROOT
                && !highlight_frames.contains(&frame)
            {
                highlight_frames.push(frame);
            }
        }
        for &frame in &highlight_frames {
            if let Some(doc) = self.frames.get_mut(frame) {
                doc.display_list_valid = false;
            }
        }
        let changes = self.scroll_current_match_into_view();
        if self.dom.generation() != self.last_built_generation {
            self.rebuild_styles();
            self.rebuild_layout();
            self.invalidate_child_display_lists();
            self.rebuild_display_list();
            let frame = self.paint_frame();
            let (current, total) = self.find_counts();
            return vec![
                EngineToUi::FindResults {
                    tab_id: self.tab_id,
                    current,
                    total,
                },
                EngineToUi::FrameReady {
                    tab_id: self.tab_id,
                    frame,
                },
            ];
        }
        let mut rects: Vec<Rect> = Vec::new();
        let mut allowed: Vec<FrameId> = Vec::new();
        let mut full = false;
        for &node in &changes.root_inner_nodes {
            match self.root_inner_scroll_rect(node) {
                Some(rect) => rects.push(rect),
                None => full = true,
            }
        }
        for &frame in highlight_frames.iter().chain(changes.child_frames.iter()) {
            if frame != FrameId::ROOT && !allowed.contains(&frame) {
                allowed.push(frame);
            }
        }
        for &frame in &allowed {
            match self.root_frame_viewport_rect(frame) {
                Some(rect) => rects.push(rect),
                None => full = true,
            }
        }
        for index in [old_current, Some(next)].into_iter().flatten() {
            let owner = self
                .find_match_frames
                .get(index)
                .copied()
                .unwrap_or(FrameId::ROOT);
            if owner != FrameId::ROOT {
                continue;
            }
            let Some(found) = self.find_matches.get(index) else {
                continue;
            };
            for rect in &found.rects {
                match self.layout.visual_rect_for_node_rect(
                    found.node,
                    *rect,
                    browser_layout::VisualViewport::root(self.scroll),
                ) {
                    Some(mapped) => rects.push(mapped),
                    None => full = true,
                }
            }
        }
        let partial = if full {
            self.rebuild_display_list();
            false
        } else {
            self.rebuild_display_list_after_scroll(&rects, &allowed)
        };
        let frame = if partial {
            self.paint_scroll_frame()
        } else {
            self.paint_frame()
        };
        let (current, total) = self.find_counts();
        vec![
            EngineToUi::FindResults {
                tab_id: self.tab_id,
                current,
                total,
            },
            EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            },
        ]
    }

    pub(crate) fn clear_find(&mut self) -> Vec<EngineToUi> {
        self.find_query.clear();
        self.find_case_sensitive = false;
        self.find_matches.clear();
        self.find_match_frames.clear();
        self.find_current = None;
        self.invalidate_child_display_lists();
        self.rebuild_display_list();
        let frame = self.paint_frame();
        vec![
            EngineToUi::FindResults {
                tab_id: self.tab_id,
                current: 0,
                total: 0,
            },
            EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            },
        ]
    }

    fn scroll_current_match_into_view(&mut self) -> FindScrollChanges {
        let mut changes = FindScrollChanges::default();
        let Some(index) = self.find_current else {
            return changes;
        };
        let Some(found) = self.find_matches.get(index) else {
            return changes;
        };
        let mut bbox: Option<Rect> = None;
        for rect in &found.rects {
            bbox = Some(match bbox {
                Some(existing) => existing.union(*rect),
                None => *rect,
            });
        }
        let Some(bbox) = bbox else {
            return changes;
        };
        let frame = self
            .find_match_frames
            .get(index)
            .copied()
            .unwrap_or(FrameId::ROOT);
        if frame == FrameId::ROOT {
            let (updates, visual) = self.layout.scroll_offsets_to_reveal(found.node, bbox);
            for (node, offset) in updates {
                if offset.x == 0.0 && offset.y == 0.0 {
                    self.inner_scroll.remove(&node);
                } else {
                    self.inner_scroll.insert(node, offset);
                }
                self.layout.set_inner_scroll_offset(node, offset);
                self.queue_inner_scroll_event(FrameId::ROOT, node);
                changes.add_root_inner(node);
            }
            let vp = self.layout.viewport();
            let x = visual.x + visual.width / 2.0 - vp.width / 2.0;
            let y = visual.y + visual.height / 2.0 - vp.height / 2.0;
            self.scroll_to(x, y);
            return changes;
        }
        let mut changed = false;
        let mut changed_inner: Vec<NodeId> = Vec::new();
        let mut page_changed = false;
        if let Some(doc) = self.frames.get_mut(frame) {
            let (updates, visual) = doc.layout.scroll_offsets_to_reveal(found.node, bbox);
            if !updates.is_empty() {
                for (node, offset) in updates {
                    if offset.x == 0.0 && offset.y == 0.0 {
                        doc.inner_scroll.remove(&node);
                    } else {
                        doc.inner_scroll.insert(node, offset);
                    }
                    doc.layout.set_inner_scroll_offset(node, offset);
                    changed_inner.push(node);
                }
                doc.display_list_valid = false;
                changed = true;
            }
            let vp = doc.layout.viewport();
            let max = doc.max_scroll();
            let x = (visual.x + visual.width / 2.0 - vp.width / 2.0).clamp(0.0, max.x);
            let y = (visual.y + visual.height / 2.0 - vp.height / 2.0).clamp(0.0, max.y);
            let next = Point::new(x, y);
            if next != doc.scroll {
                doc.scroll = next;
                page_changed = true;
                changed = true;
            }
        }
        for node in changed_inner {
            self.queue_inner_scroll_event(frame, node);
        }
        if page_changed {
            self.queue_page_scroll_event(frame);
        }
        if changed {
            changes.add_child_frame(frame);
        }
        let reveal = self.scroll_frame_into_view(frame);
        changes.merge_reveal(reveal);
        self.sync_current_history_frames();
        changes
    }

    pub(crate) fn set_visibility(&mut self, visible: bool) -> Vec<EngineToUi> {
        if self.visible == visible {
            if !visible
                || (self.display_list_valid && self.dom.generation() == self.last_built_generation)
            {
                return Vec::new();
            }
        } else {
            self.visible = visible;
            self.dispatch_visibility(visible);
        }
        if visible {
            self.pending_hover_generation = None;
            if self.geometry_dirty || self.dom.generation() != self.last_built_generation {
                forms::ensure_form_states(&mut self.dom);
                self.restyle_for_geometry();
                self.rebuild_layout();
                self.rebuild_display_list();
            } else if !self.display_list_valid {
                self.rebuild_display_list();
            }
            let lazy_frames = self.check_lazy_frames_and_trim();
            if !lazy_frames.is_empty() {
                self.rebuild_display_list_for_scroll_changes(&[], &lazy_frames, false);
            }
            self.settle_js_observers(2);
            let frame = self.paint_frame();
            vec![
                EngineToUi::FrameReady {
                    tab_id: self.tab_id,
                    frame,
                },
                self.memory_event(),
            ]
        } else {
            self.scrollbar_drag = None;
            self.rasterizer.trim_memory();
            self.last_frame = None;
            self.scroll_tiles.reset();
            // Keep recycled frame buffers while a tab is merely hidden: the
            // next activation repaint reuses them. Suspend/close/trim still
            // clear the pool.
            self.clear_overlay_layer();
            self.pending_hover_generation = None;
            self.drop_child_display_lists();
            self.display_list = browser_gfx::DisplayList::new();
            self.overlay_display_list = None;
            self.display_list_valid = false;
            vec![self.memory_event()]
        }
    }

    pub(crate) fn trim_memory(&mut self, level: MemoryTrimLevel) -> Vec<EngineToUi> {
        self.rasterizer.trim_memory();
        self.frame_pool.clear();
        match level {
            MemoryTrimLevel::Warm => {
                self.clear_overlay_layer();
                self.drop_child_display_lists();
            }
            MemoryTrimLevel::Cold => {
                if let Some(js) = self.js.as_mut() {
                    js.trigger_gc();
                }
                self.display_list = browser_gfx::DisplayList::new();
                self.overlay_display_list = None;
                self.display_list_valid = false;
                self.last_frame = None;
                self.scroll_tiles.reset();
                self.clear_overlay_layer();
                self.cached_sheets = None;
                self.cached_style_index = None;
                self.cached_stylesheet_generation = None;
                self.container_sizes.clear();
                self.pending_hover_generation = None;
                let mut tree = std::mem::take(&mut self.frames);
                for doc in tree.iter_mut() {
                    if let Some(js) = doc.js.as_mut() {
                        js.trigger_gc();
                    }
                    doc.display_list = std::sync::Arc::new(browser_gfx::DisplayList::new());
                    doc.display_list_valid = false;
                    doc.sheets = None;
                    doc.style_index = None;
                    doc.sheets_generation = None;
                    doc.container_sizes.clear();
                    doc.pending_hover_generation = None;
                }
                self.frames = tree;
            }
        }
        vec![self.memory_event()]
    }

    fn drop_child_display_lists(&mut self) {
        let mut tree = std::mem::take(&mut self.frames);
        for doc in tree.iter_mut() {
            doc.display_list = std::sync::Arc::new(browser_gfx::DisplayList::new());
            doc.display_list_valid = false;
            doc.pending_hover_generation = None;
        }
        self.frames = tree;
    }

    // ------------------------------------------------------------------
    // Pointer input
    // ------------------------------------------------------------------

    fn is_selection_blocked_target_in_frame(&self, frame: FrameId, node: NodeId) -> bool {
        let dom = if frame == FrameId::ROOT {
            &self.dom
        } else {
            let Some(doc) = self.frames.get(frame) else {
                return false;
            };
            &doc.dom
        };
        let mut current = Some(node);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if let Some(tag) = dom.tag_name(id) {
                let tag = tag.to_ascii_lowercase();
                if tag == "a" {
                    if dom.get_attribute(id, "href").is_some() {
                        return true;
                    }
                } else if matches!(
                    tag.as_str(),
                    "input" | "textarea" | "select" | "button" | "option" | "label" | "summary"
                ) {
                    return true;
                }
                if let Some(value) = dom.get_attribute(id, "contenteditable")
                    && !value.eq_ignore_ascii_case("false")
                {
                    return true;
                }
            }
            current = dom.parent(id);
        }
        false
    }

    fn clear_child_selections(&mut self) -> Vec<(FrameId, Option<Vec<Rect>>)> {
        let mut tree = std::mem::take(&mut self.frames);
        let mut cleared = Vec::new();
        for doc in tree.iter_mut() {
            if let Some(selection) = doc.selection.take() {
                let rects = doc
                    .layout
                    .selection_highlight(selection)
                    .and_then(|highlight| {
                        doc.layout.selection_visual_rects(
                            &highlight,
                            browser_layout::VisualViewport::frame(doc.scroll),
                        )
                    });
                doc.display_list_valid = false;
                cleared.push((doc.id, rects));
            }
        }
        self.frames = tree;
        cleared
    }

    fn child_invalidation_changes(
        &self,
        cleared: &[(FrameId, Option<Vec<Rect>>)],
        invalid: &[FrameId],
    ) -> Vec<crate::frames::ChildRectChange> {
        let mut changes: Vec<crate::frames::ChildRectChange> = Vec::new();
        for (frame, rects) in cleared {
            if invalid.contains(frame) {
                changes.push(crate::frames::ChildRectChange {
                    frame: *frame,
                    rects: rects.clone().filter(|rects| !rects.is_empty()),
                });
            }
        }
        for &frame in invalid {
            if !changes.iter().any(|change| change.frame == frame) {
                changes.push(crate::frames::ChildRectChange { frame, rects: None });
            }
        }
        changes
    }

    fn invalid_child_frames(&self) -> Vec<FrameId> {
        self.frames
            .iter()
            .filter(|doc| doc.load == FrameLoadState::Loaded && !doc.display_list_valid)
            .map(|doc| doc.id)
            .collect()
    }

    fn lazy_child_changes(&self, lazy_frames: &[FrameId]) -> Vec<crate::frames::ChildRectChange> {
        lazy_frames
            .iter()
            .copied()
            .filter(|frame| *frame != FrameId::ROOT && self.frames.get(*frame).is_some())
            .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
            .collect()
    }

    fn clear_other_frame_hover(&mut self, new_frame: FrameId) {
        if self.hover_frame == new_frame {
            return;
        }
        let old = self.hover_frame;
        if old == FrameId::ROOT {
            let changed = self.set_hover_flags(&[]);
            if changed {
                self.pending_hover_generation = Some(self.dom.generation());
            }
        } else {
            self.clear_child_hover(old);
        }
        self.hover_frame = new_frame;
    }

    fn repaint_composed(&mut self, events: &mut Vec<EngineToUi>) {
        if !self.visible || has_navigation(events) {
            return;
        }
        self.invalidate_frame_composition();
        self.rebuild_display_list();
        let frame = self.paint_frame_with_seed(false);
        events.push(EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
    }

    /// Handle a pending root-only `:focus` flag transition with paint-only
    /// style updates and partial tile invalidation (plus any invalid child
    /// display lists and optional root invalidation rects such as a cleared
    /// selection). Returns true when handled; false means the caller must
    /// perform a full relayout/paint (layout-affecting `:focus`, unsupported
    /// paint-only update, invalid rects, or other unbuilt DOM mutations).
    fn try_finish_root_focus_change(
        &mut self,
        root_rects: &[Rect],
        events: &mut Vec<EngineToUi>,
    ) -> bool {
        if !self.visible {
            return false;
        }
        let Some(generation) = self.pending_root_focus_generation() else {
            return false;
        };
        if root_rects.iter().any(|rect| {
            !rect.x.is_finite()
                || !rect.y.is_finite()
                || !rect.width.is_finite()
                || !rect.height.is_finite()
                || rect.width <= 0.0
                || rect.height <= 0.0
        }) {
            return false;
        }
        self.pending_focus_generation = None;
        match self.recompute_focus_styles() {
            HoverStyleChange::Unchanged => {
                self.last_built_generation = generation;
                let changes: Vec<crate::frames::ChildRectChange> = self
                    .invalid_child_frames()
                    .into_iter()
                    .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
                    .collect();
                if root_rects.is_empty() && changes.is_empty() {
                    return true;
                }
                self.apply_rect_composition(root_rects, &changes, events);
                true
            }
            HoverStyleChange::PaintOnly {
                old,
                new,
                full_reset,
            } => {
                self.last_built_generation = generation;
                if !self.find_query.is_empty() {
                    self.refresh_find_matches();
                    self.invalidate_child_display_lists();
                }
                let mut rects = root_rects.to_vec();
                if let Some(rect) = old {
                    rects.push(rect);
                }
                if let Some(rect) = new {
                    rects.push(rect);
                }
                let changes: Vec<crate::frames::ChildRectChange> = self
                    .invalid_child_frames()
                    .into_iter()
                    .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
                    .collect();
                if full_reset || !self.find_query.is_empty() {
                    self.rebuild_display_list();
                    let frame = self.paint_frame_with_seed(false);
                    events.push(EngineToUi::FrameReady {
                        tab_id: self.tab_id,
                        frame,
                    });
                } else if rects.is_empty() && changes.is_empty() {
                    self.rebuild_display_list_keeping_tiles();
                    let frame = self.paint_scroll_frame();
                    events.push(EngineToUi::FrameReady {
                        tab_id: self.tab_id,
                        frame,
                    });
                } else if !changes.is_empty() {
                    self.apply_rect_composition(&rects, &changes, events);
                } else {
                    let partial = self.rebuild_display_list_after_scroll(&rects, &[]);
                    let frame = if partial {
                        self.paint_scroll_frame()
                    } else {
                        self.paint_frame_with_seed(false)
                    };
                    events.push(EngineToUi::FrameReady {
                        tab_id: self.tab_id,
                        frame,
                    });
                }
                true
            }
            HoverStyleChange::Layout => {
                // `:focus` changed layout-affecting properties. Rebuild layout
                // and invalidate only the old/new visual bounds of changed
                // boxes when they can be bounded safely; structural, canvas
                // or unresolvable changes fall back to a full reset.
                let layout_rects = self.rebuild_layout_after_style_change();
                if self.dom.generation() != self.last_built_generation {
                    // Frame syncing during the layout rebuild mutated the root
                    // DOM again (for example child script initialization);
                    // fall back to a full relayout/paint.
                    forms::ensure_form_states(&mut self.dom);
                    self.rebuild_styles();
                    self.rebuild_layout();
                    self.rebuild_display_list();
                    let frame = self.paint_frame_with_seed(false);
                    events.push(EngineToUi::FrameReady {
                        tab_id: self.tab_id,
                        frame,
                    });
                    return true;
                }
                let changes: Vec<crate::frames::ChildRectChange> = self
                    .invalid_child_frames()
                    .into_iter()
                    .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
                    .collect();
                if !self.find_query.is_empty() {
                    self.rebuild_display_list();
                    let frame = self.paint_frame_with_seed(false);
                    events.push(EngineToUi::FrameReady {
                        tab_id: self.tab_id,
                        frame,
                    });
                    return true;
                }
                match layout_rects {
                    Some(diff_rects) => {
                        let mut rects = root_rects.to_vec();
                        rects.extend(diff_rects);
                        if rects.is_empty() && changes.is_empty() {
                            self.rebuild_display_list_keeping_tiles();
                            let frame = self.paint_scroll_frame();
                            events.push(EngineToUi::FrameReady {
                                tab_id: self.tab_id,
                                frame,
                            });
                        } else {
                            self.apply_rect_composition(&rects, &changes, events);
                        }
                    }
                    None => {
                        self.rebuild_display_list();
                        let frame = self.paint_frame_with_seed(false);
                        events.push(EngineToUi::FrameReady {
                            tab_id: self.tab_id,
                            frame,
                        });
                    }
                }
                true
            }
        }
    }

    /// Finish a root DOM mutation (script, form state, hover layout change)
    /// with bounded partial display-list/tile invalidation when the visual
    /// layout diff resolves, falling back to a full composition reset when it
    /// cannot (structural DOM changes, canvas commits, >256 changed boxes,
    /// active find/select overlays, invalid rects, hidden tabs or invalid
    /// child state). `root_rects` carries extra root invalidation bounds (for
    /// example a cleared selection); `None` forces the full fallback.
    /// `styles_current` skips the first style pass when the caller already
    /// recomputed styles for this DOM generation (layout-affecting hover).
    pub(crate) fn finish_root_dom_mutation(
        &mut self,
        root_rects: Option<&[Rect]>,
        settle_observers: bool,
        seed_tiles_on_fallback: bool,
        styles_current: bool,
    ) -> Vec<EngineToUi> {
        if !self.visible {
            return Vec::new();
        }
        let mut out_events: Vec<EngineToUi> = Vec::new();
        let rect_valid = |rect: &Rect| {
            rect.x.is_finite()
                && rect.y.is_finite()
                && rect.width.is_finite()
                && rect.height.is_finite()
                && rect.width > 0.0
                && rect.height > 0.0
        };
        let mut full_fallback =
            !self.display_list_valid || !self.find_query.is_empty() || self.open_select().is_some();
        let mut invalid_rects: Vec<Rect> = Vec::new();
        match root_rects {
            Some(rects) if rects.iter().all(rect_valid) => {
                invalid_rects.extend_from_slice(rects);
            }
            _ => full_fallback = true,
        }
        let before_child_epochs: FxHashMap<FrameId, u64> = if full_fallback {
            FxHashMap::default()
        } else {
            self.frames
                .iter()
                .filter(|doc| doc.load == FrameLoadState::Loaded)
                .map(|doc| (doc.id, doc.layout.layout_epoch()))
                .collect()
        };
        if !full_fallback {
            let max_passes = if settle_observers { 3 } else { 1 };
            for pass in 0..max_passes {
                if pass > 0 && self.dom.generation() == self.last_built_generation {
                    break;
                }
                self.pending_hover_generation = None;
                self.pending_focus_generation = None;
                forms::ensure_form_states(&mut self.dom);
                if !(styles_current && pass == 0) {
                    self.restyle_for_dom_mutation();
                }
                match self.rebuild_layout_after_style_change() {
                    Some(diff) => invalid_rects.extend(diff),
                    None => {
                        full_fallback = true;
                        break;
                    }
                }
                if self.dom.generation() != self.last_built_generation
                    || !self.find_query.is_empty()
                    || self.open_select().is_some()
                {
                    full_fallback = true;
                    break;
                }
                if settle_observers && pass + 1 < max_passes {
                    self.notify_js_observers();
                    let scroll_before = self.scroll;
                    let side_start = out_events.len();
                    if self.drain_observer_side_effects(&mut out_events) {
                        return out_events;
                    }
                    // The final partial/full paint below supersedes any
                    // intermediate scroll frame painted while processing
                    // observer side effects.
                    drop_frame_ready_from(&mut out_events, side_start);
                    if !self.display_list_valid || self.scroll != scroll_before {
                        full_fallback = true;
                        break;
                    }
                }
            }
        }
        if full_fallback {
            self.pending_hover_generation = None;
            self.pending_focus_generation = None;
            forms::ensure_form_states(&mut self.dom);
            self.rebuild_styles();
            self.rebuild_layout();
            self.rebuild_display_list();
            if settle_observers {
                self.settle_js_observers(2);
                let side_start = out_events.len();
                if self.drain_observer_side_effects(&mut out_events) {
                    return out_events;
                }
                drop_frame_ready_from(&mut out_events, side_start);
                if self.dom.generation() != self.last_built_generation {
                    forms::ensure_form_states(&mut self.dom);
                    self.rebuild_styles();
                    self.rebuild_layout();
                    self.rebuild_display_list();
                }
            }
            let frame = self.paint_frame_with_seed(seed_tiles_on_fallback);
            out_events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
            return out_events;
        }
        let mut changed_frames: Vec<FrameId> = Vec::new();
        for doc in self.frames.iter() {
            if doc.load != FrameLoadState::Loaded {
                continue;
            }
            let epoch_changed =
                before_child_epochs.get(&doc.id) != Some(&doc.layout.layout_epoch());
            if (!doc.display_list_valid || epoch_changed) && !changed_frames.contains(&doc.id) {
                changed_frames.push(doc.id);
            }
        }
        let changes: Vec<crate::frames::ChildRectChange> = changed_frames
            .into_iter()
            .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
            .collect();
        if invalid_rects.is_empty() && changes.is_empty() {
            self.rebuild_display_list_keeping_tiles();
            let frame = self.paint_scroll_frame();
            out_events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
            out_events
        } else if !changes.is_empty() {
            let mut out = out_events;
            self.apply_rect_composition(&invalid_rects, &changes, &mut out);
            out
        } else {
            let partial = self.rebuild_display_list_after_scroll(&invalid_rects, &[]);
            let frame = if partial {
                self.paint_scroll_frame()
            } else {
                self.paint_frame_with_seed(false)
            };
            out_events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
            out_events
        }
    }

    /// Drain dynamic scripts/images and process title/navigation/scroll side
    /// effects queued by observer callbacks, returning true when a document
    /// navigation replaced the page.
    fn drain_observer_side_effects(&mut self, events: &mut Vec<EngineToUi>) -> bool {
        let final_url = self.url.clone();
        events.extend(self.drain_dynamic_scripts(&final_url, None));
        events.extend(self.load_dynamic_images(&final_url, None));
        self.process_js_side_effects(events)
    }

    fn is_selection_blocked_target(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        let mut guard = 0usize;
        while let Some(id) = current {
            guard += 1;
            if guard > 4096 {
                break;
            }
            if let Some(tag) = self.dom.tag_name(id) {
                let tag = tag.to_ascii_lowercase();
                if tag == "a" {
                    if self.dom.get_attribute(id, "href").is_some() {
                        return true;
                    }
                } else if matches!(
                    tag.as_str(),
                    "input" | "textarea" | "select" | "button" | "option" | "label" | "summary"
                ) {
                    return true;
                }
                if let Some(value) = self.dom.get_attribute(id, "contenteditable")
                    && !value.eq_ignore_ascii_case("false")
                {
                    return true;
                }
            }
            current = self.dom.parent(id);
        }
        false
    }

    fn selection_start_position(&self, x: f32, y: f32) -> Option<TextPosition> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let position = self
            .layout
            .text_position_at(Point::new(x, y), self.scroll)?;
        let rect = self.layout.text_fragment_rect(position.fragment)?;
        let content = Point::new(x / self.zoom + self.scroll.x, y / self.zoom + self.scroll.y);
        if !content.x.is_finite() || !content.y.is_finite() {
            return None;
        }
        let pad_y = (rect.height * 0.5).max(2.0);
        let pad_x = 4.0;
        let near_x = content.x >= rect.x - pad_x && content.x <= rect.right() + pad_x;
        let near_y = content.y >= rect.y - pad_y && content.y <= rect.bottom() + pad_y;
        (near_x && near_y).then_some(position)
    }

    fn notify_selection_changed(&mut self, events: &mut Vec<EngineToUi>) {
        if self.js.is_some() && self.js_enabled && !self.js_disabled_for_load {
            let mut event = DomEvent::new("selectionchange");
            event.cancelable = false;
            let (_, mut side) = self.dispatch_js_event(NodeId::ROOT, &event);
            events.append(&mut side);
        }
    }

    fn repaint_selection(&mut self, events: &mut Vec<EngineToUi>) {
        if !self.visible || has_navigation(events) {
            return;
        }
        if self.dom.generation() != self.last_built_generation {
            // The old/new selection bounds are not available after an
            // unrelated DOM mutation; force the conservative full path.
            events.extend(self.finish_root_dom_mutation(None, false, true, false));
            return;
        }
        self.rebuild_display_list();
        let frame = self.paint_frame_with_seed(false);
        events.push(EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
    }

    /// Visual invalidation rectangles for a root-document selection. `None`
    /// means the bounds could not be resolved and callers must fall back to a
    /// full tile reset.
    fn root_selection_visual_rects(&self, selection: Option<TextSelection>) -> Option<Vec<Rect>> {
        let Some(selection) = selection else {
            return Some(Vec::new());
        };
        let Some(highlight) = self.layout.selection_highlight(selection) else {
            return Some(Vec::new());
        };
        self.layout.selection_visual_rects(
            &highlight,
            browser_layout::VisualViewport::root(self.scroll),
        )
    }

    /// Rebuild the display list and repaint after a root selection change,
    /// invalidating only tiles intersecting the old/new selection bounds.
    fn repaint_selection_change(
        &mut self,
        old: Option<Vec<Rect>>,
        new: Option<Vec<Rect>>,
        events: &mut Vec<EngineToUi>,
    ) {
        if !self.visible || has_navigation(events) {
            return;
        }
        if self.dom.generation() != self.last_built_generation {
            events.extend(self.finish_root_dom_mutation(None, false, true, false));
            return;
        }
        let (Some(old), Some(new)) = (old, new) else {
            self.rebuild_display_list();
            let frame = self.paint_frame_with_seed(false);
            events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
            return;
        };
        let mut rects = old;
        rects.extend(new);
        if rects.is_empty() {
            return;
        }
        let partial = self.rebuild_display_list_after_scroll(&rects, &[]);
        let frame = if partial {
            self.paint_scroll_frame()
        } else {
            self.paint_frame_with_seed(false)
        };
        events.push(EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
    }

    /// Repaint a child-frame selection change through the partial child
    /// display-list/tile invalidation path, mapping old/new child-local
    /// highlight rects into root coordinates so only intersecting root tiles
    /// are invalidated.
    fn repaint_child_selection_rects(
        &mut self,
        frame: FrameId,
        old: Option<Vec<Rect>>,
        new: Option<Vec<Rect>>,
        events: &mut Vec<EngineToUi>,
    ) {
        if !self.visible || has_navigation(events) {
            return;
        }
        if self.dom.generation() != self.last_built_generation {
            events.extend(self.finish_root_dom_mutation(None, false, true, false));
            return;
        }
        let mut rects = Vec::new();
        let mut unresolved = false;
        for part in [old, new] {
            match part {
                Some(list) => rects.extend(list),
                None => unresolved = true,
            }
        }
        let change = crate::frames::ChildRectChange {
            frame,
            rects: if unresolved || rects.is_empty() {
                None
            } else {
                Some(rects)
            },
        };
        self.apply_child_rect_composition(&[change], events);
    }

    /// Repaint after one or more child frames were relayouted (focus, form
    /// state or child selection changes), invalidating only the mapped child
    /// frame viewports when geometry resolves. Falls back to a full
    /// composition reset only when a frame viewport cannot be mapped.
    fn repaint_child_frame_changes(&mut self, frames: &[FrameId], events: &mut Vec<EngineToUi>) {
        if !self.visible || has_navigation(events) {
            return;
        }
        if self.dom.generation() != self.last_built_generation {
            events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
            return;
        }
        let changes: Vec<crate::frames::ChildRectChange> = frames
            .iter()
            .copied()
            .filter(|frame| *frame != FrameId::ROOT && self.frames.get(*frame).is_some())
            .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
            .collect();
        if changes.is_empty() {
            return;
        }
        self.apply_child_rect_composition(&changes, events);
    }

    fn set_selection(
        &mut self,
        next: Option<TextSelection>,
        events: &mut Vec<EngineToUi>,
        repaint: bool,
    ) -> bool {
        if self.selection == next {
            return false;
        }
        let prev = self.selection;
        let old_rects = if repaint && self.dom.generation() == self.last_built_generation {
            self.root_selection_visual_rects(prev)
        } else {
            None
        };
        self.selection = next;
        self.notify_selection_changed(events);
        if repaint {
            if self.dom.generation() == self.last_built_generation {
                let new_rects = self.root_selection_visual_rects(next);
                self.repaint_selection_change(old_rects, new_rects, events);
            } else {
                self.repaint_selection(events);
            }
        }
        true
    }

    pub(crate) fn clear_selection(&mut self, events: &mut Vec<EngineToUi>) {
        self.selection_drag = false;
        self.set_selection(None, events, true);
    }

    pub(crate) fn clear_selection_without_repaint(&mut self, events: &mut Vec<EngineToUi>) {
        self.selection_drag = false;
        self.set_selection(None, events, false);
    }

    fn hover_chain_for(&self, node: NodeId) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = Some(node);
        let mut steps = 0usize;
        let limit = self.dom.len().saturating_add(1);
        while let Some(id) = current {
            if self.dom.node(id).is_none() {
                break;
            }
            if self.dom.is_element(id) {
                chain.push(id);
            }
            current = self.dom.parent(id);
            steps += 1;
            if steps > limit {
                break;
            }
        }
        chain
    }

    fn link_for_node(&self, node: NodeId) -> Option<(NodeId, browser_common::Url)> {
        let anchor = forms::nearest_ancestor(&self.dom, node, |dom, id| {
            dom.tag_name(id)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
        })?;
        let href = self.dom.get_attribute(anchor, "href")?.trim();
        if href.is_empty() || href.to_ascii_lowercase().starts_with("javascript:") {
            return None;
        }
        let target = if href.starts_with('#') {
            self.url.join(href).ok()?
        } else {
            browser_common::Url::parse(href)
                .or_else(|_| self.base_url.join(href))
                .ok()?
        };
        Some((anchor, target))
    }

    fn auto_cursor(&self, hit: Option<NodeId>, x: f32, y: f32) -> CursorIcon {
        let Some(node) = hit else {
            return CursorIcon::Default;
        };
        if self.link_for_node(node).is_some() {
            return CursorIcon::Pointer;
        }
        if let Some(tag) = self.dom.tag_name(node).map(|t| t.to_ascii_lowercase()) {
            match tag.as_str() {
                "textarea" => return CursorIcon::Text,
                "select" | "button" => return CursorIcon::Pointer,
                "input" => {
                    let kind = self
                        .dom
                        .get_attribute(node, "type")
                        .map(|t| t.trim().to_ascii_lowercase())
                        .unwrap_or_else(|| "text".to_string());
                    return match kind.as_str() {
                        "checkbox" | "radio" | "submit" | "button" | "reset" | "image" => {
                            CursorIcon::Pointer
                        }
                        "hidden" => CursorIcon::Default,
                        _ => CursorIcon::Text,
                    };
                }
                _ => {}
            }
        }
        let content = Point::new(x / self.zoom + self.scroll.x, y / self.zoom + self.scroll.y);
        if self.layout.text_fragment_at_content(content) {
            CursorIcon::Text
        } else {
            CursorIcon::Default
        }
    }

    fn cursor_for(&self, hit: Option<NodeId>, x: f32, y: f32) -> CursorIcon {
        let css_cursor = hit
            .and_then(|node| self.styles.get(node))
            .map_or(CssCursor::Auto, |style| style.cursor());
        match css_cursor {
            CssCursor::Auto => self.auto_cursor(hit, x, y),
            CssCursor::Default => CursorIcon::Default,
            CssCursor::Pointer => CursorIcon::Pointer,
            CssCursor::Text | CssCursor::VerticalText => CursorIcon::Text,
            CssCursor::Move => CursorIcon::Move,
            CssCursor::Wait => CursorIcon::Wait,
            CssCursor::Help => CursorIcon::Help,
            CssCursor::Crosshair => CursorIcon::Crosshair,
            CssCursor::NotAllowed => CursorIcon::NotAllowed,
            CssCursor::Grab => CursorIcon::Grab,
            CssCursor::Grabbing => CursorIcon::Grabbing,
            CssCursor::Progress => CursorIcon::Progress,
        }
    }

    fn dispatch_mouse_like_event(
        &mut self,
        target: HitTarget,
        event_type: &str,
        x: f32,
        y: f32,
        button: MouseButton,
        modifiers: Modifiers,
    ) -> Vec<EngineToUi> {
        let HitTarget::Node(frame, node) = target else {
            return Vec::new();
        };
        let (lx, ly) = if frame == FrameId::ROOT {
            (x, y)
        } else {
            match self.point_in_frame(frame, x, y) {
                Some(point) => (point.x, point.y),
                None => return Vec::new(),
            }
        };
        let mut event = DomEvent::new(event_type);
        event.target = node;
        if event_type.ends_with("enter") || event_type.ends_with("leave") {
            event.bubbles = false;
        }
        event.mouse = Some(MouseEventData {
            x: lx,
            y: ly,
            button,
            modifiers,
        });
        if frame == FrameId::ROOT {
            let (_, side) = self.dispatch_js_event(node, &event);
            side
        } else {
            let (_, side) = self.dispatch_child_js_event(frame, node, &event);
            side
        }
    }

    pub(crate) fn pointer_move(&mut self, x: f32, y: f32) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        if let Some(drag) = self.scrollbar_drag {
            if x.is_finite()
                && y.is_finite()
                && let Some(value) = drag.drag_scroll(Point::new(x, y))
            {
                let produced = self.apply_scrollbar_scroll(drag.target, drag.axis, value);
                events.extend(produced);
            }
            return events;
        }
        if self.selection_drag {
            let frame = self.selection_frame;
            if frame == FrameId::ROOT {
                if self.selection.is_none() {
                    self.selection_drag = false;
                    return events;
                }
                let previous = self.selection;
                let mut changed = false;
                if let Some(position) = self.layout.text_position_at(Point::new(x, y), self.scroll)
                    && let Some(selection) = self.selection.as_mut()
                    && selection.focus != position
                {
                    selection.focus = position;
                    changed = true;
                }
                if changed {
                    let old_rects = self.root_selection_visual_rects(previous);
                    self.notify_selection_changed(&mut events);
                    let new_rects = self.root_selection_visual_rects(self.selection);
                    self.repaint_selection_change(old_rects, new_rects, &mut events);
                }
                return events;
            }
            let has_selection = self
                .frames
                .get(frame)
                .is_some_and(|doc| doc.selection.is_some());
            if !has_selection {
                self.selection_drag = false;
                return events;
            }
            let previous = self.frames.get(frame).and_then(|doc| doc.selection);
            let old_rects = self.child_selection_visual_rects(frame, previous);
            let mut changed = false;
            if let Some(local) = self.point_in_frame(frame, x, y)
                && let Some(position) = self.child_selection_position(frame, local)
                && let Some(doc) = self.frames.get_mut(frame)
            {
                if let Some(selection) = doc.selection.as_mut()
                    && selection.focus != position
                {
                    selection.focus = position;
                    changed = true;
                }
                if changed {
                    doc.display_list_valid = false;
                }
            }
            if changed {
                let current = self.frames.get(frame).and_then(|doc| doc.selection);
                let new_rects = self.child_selection_visual_rects(frame, current);
                self.repaint_child_selection_rects(frame, old_rects, new_rects, &mut events);
            }
            return events;
        }
        let previous_target = self.pointer_target;
        let scrollbar = self.scrollbar_hit_at(x, y);
        let target = if scrollbar.is_some() {
            None
        } else {
            self.hit_target(x, y)
        };
        if let Some(hit) = scrollbar {
            // Wheel scrolling over a scrollbar targets the owning container or
            // page, while content hover/hit testing is suppressed.
            self.pointer_target = match hit.target {
                ScrollbarTarget::Container { frame, node } => Some(HitTarget::Node(frame, node)),
                ScrollbarTarget::Page(FrameId::ROOT) => None,
                ScrollbarTarget::Page(frame) => self.frames.get(frame).and_then(|doc| {
                    doc.owner_node
                        .map(|owner| HitTarget::Frame(doc.parent.unwrap_or(FrameId::ROOT), owner))
                }),
            };
        } else {
            self.pointer_target = target;
        }
        if previous_target != target {
            if let Some(old) = previous_target {
                let mut side = self.dispatch_mouse_like_event(
                    old,
                    "mouseout",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
                let mut side = self.dispatch_mouse_like_event(
                    old,
                    "mouseleave",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
                let mut side = self.dispatch_mouse_like_event(
                    old,
                    "pointerout",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
                let mut side = self.dispatch_mouse_like_event(
                    old,
                    "pointerleave",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
            }
            if let Some(new) = target {
                let mut side = self.dispatch_mouse_like_event(
                    new,
                    "mouseover",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
                let mut side = self.dispatch_mouse_like_event(
                    new,
                    "mouseenter",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
                let mut side = self.dispatch_mouse_like_event(
                    new,
                    "pointerover",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
                let mut side = self.dispatch_mouse_like_event(
                    new,
                    "pointerenter",
                    x,
                    y,
                    MouseButton::Left,
                    Modifiers::NONE,
                );
                events.append(&mut side);
            }
        }
        if let Some(new) = target {
            let mut side = self.dispatch_mouse_like_event(
                new,
                "mousemove",
                x,
                y,
                MouseButton::Left,
                Modifiers::NONE,
            );
            events.append(&mut side);
            let mut side = self.dispatch_mouse_like_event(
                new,
                "pointermove",
                x,
                y,
                MouseButton::Left,
                Modifiers::NONE,
            );
            events.append(&mut side);
        }
        let Some(target) = target else {
            let old = self.hover_frame;
            if old == FrameId::ROOT {
                let changed = self.set_hover_flags(&[]);
                if changed {
                    self.pending_hover_generation = Some(self.dom.generation());
                }
            } else {
                self.clear_child_hover(old);
                self.hover_frame = FrameId::ROOT;
            }
            if self.hover_url.is_some() {
                self.hover_url = None;
                events.push(EngineToUi::HoverUrlChanged {
                    tab_id: self.tab_id,
                    url: None,
                });
            }
            if self.cursor != CursorIcon::Default {
                self.cursor = CursorIcon::Default;
                events.push(EngineToUi::CursorChanged {
                    tab_id: self.tab_id,
                    cursor: CursorIcon::Default,
                });
            }
            return events;
        };
        let frame = target.frame_id();
        let node = target.node_id();
        let is_node = matches!(target, HitTarget::Node(..));
        self.clear_other_frame_hover(frame);
        let (hover_url, cursor) = if frame == FrameId::ROOT {
            let chain = self.hover_chain_for(node);
            let changed = self.set_hover_flags(&chain);
            if changed {
                self.pending_hover_generation = Some(self.dom.generation());
            }
            let hover_url = if is_node {
                self.link_for_node(node).map(|(_, url)| url)
            } else {
                None
            };
            let cursor = self.cursor_for(Some(node), x, y);
            (hover_url, cursor)
        } else {
            let local = self
                .point_in_frame(frame, x, y)
                .unwrap_or(Point::new(0.0, 0.0));
            let chain = self.hover_chain_in_frame(frame, node);
            let _ = self.set_child_hover_chain(frame, &chain);
            let hover_url = if is_node {
                self.link_for_node_in_frame(frame, node).map(|(_, url)| url)
            } else {
                None
            };
            let cursor = self.child_cursor_for(frame, Some(node), local);
            (hover_url, cursor)
        };
        if hover_url != self.hover_url {
            self.hover_url = hover_url.clone();
            events.push(EngineToUi::HoverUrlChanged {
                tab_id: self.tab_id,
                url: hover_url,
            });
        }
        if cursor != self.cursor {
            self.cursor = cursor;
            events.push(EngineToUi::CursorChanged {
                tab_id: self.tab_id,
                cursor,
            });
        }
        events
    }

    pub(crate) fn pointer_down(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
        modifiers: Modifiers,
    ) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        // A new press starts a fresh interaction even if a previous release
        // was missed (e.g. the pointer left the window).
        self.scrollbar_drag = None;
        // Native <select> dropdown overlay takes precedence while open.
        if let Some(select) = self.open_select() {
            let content = Point::new(x / self.zoom + self.scroll.x, y / self.zoom + self.scroll.y);
            let rows = self.select_option_rects(select);
            if let Some((index, _)) = rows.into_iter().find(|(_, rect)| rect.contains(content)) {
                self.apply_select_choice(select, index);
                let mut side = self.dispatch_value_change_events(select);
                events.append(&mut side);
                if !has_navigation(&events) {
                    let frame = self.relayout_and_paint();
                    events.push(EngineToUi::FrameReady {
                        tab_id: self.tab_id,
                        frame,
                    });
                }
                self.pressed = None;
                self.swallow_pointer_up = true;
                return events;
            }
            self.set_select_open(select, false);
            let frame = self.relayout_and_paint();
            events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
        }

        self.user_activated = true;
        if let Some(hit) = self.scrollbar_hit_at(x, y) {
            self.pressed = None;
            self.pressed_target = None;
            self.selection_drag = false;
            self.swallow_pointer_up = false;
            let pointer = Point::new(x, y);
            if button == MouseButton::Left && hit.thumb.contains(pointer) {
                self.scrollbar_drag = Some(ScrollbarDrag::from_hit(&hit, pointer, true));
                return events;
            }
            if button == MouseButton::Left {
                let value = track_click_scroll(&hit, pointer);
                self.scrollbar_drag = Some(ScrollbarDrag::from_hit(&hit, pointer, false));
                let produced = self.apply_scrollbar_scroll(hit.target, hit.axis, value);
                events.extend(produced);
                return events;
            }
            // Non-left buttons over a scrollbar are swallowed until release.
            self.scrollbar_drag = Some(ScrollbarDrag::from_hit(&hit, pointer, false));
            return events;
        }
        let target = self.hit_target(x, y);
        self.pointer_target = target;
        self.pressed_target = target;
        if let Some(HitTarget::Node(frame, node)) = target
            && frame != FrameId::ROOT
        {
            let local = self
                .point_in_frame(frame, x, y)
                .unwrap_or(Point::new(0.0, 0.0));
            let mut mousedown = DomEvent::new("mousedown");
            mousedown.target = node;
            mousedown.mouse = Some(MouseEventData {
                x: local.x,
                y: local.y,
                button,
                modifiers,
            });
            let (_prevented, mut side) = self.dispatch_child_js_event(frame, node, &mousedown);
            events.append(&mut side);
            let mut side = self.dispatch_mouse_like_event(
                HitTarget::Node(frame, node),
                "pointerdown",
                x,
                y,
                button,
                modifiers,
            );
            events.append(&mut side);
            if button == MouseButton::Right {
                let mut side = self.dispatch_mouse_like_event(
                    HitTarget::Node(frame, node),
                    "contextmenu",
                    x,
                    y,
                    button,
                    modifiers,
                );
                events.append(&mut side);
            }
            if has_navigation(&events) {
                self.pressed = None;
                self.pressed_target = None;
                return events;
            }
            let mut changed = false;
            let mut cleared_rects: Vec<(FrameId, Option<Vec<Rect>>)> = Vec::new();
            let mut root_selection_cleared = false;
            let mut root_clear_rects: Option<Vec<Rect>> = None;
            if button == MouseButton::Left {
                if self.selection.is_some() {
                    root_clear_rects = self.root_selection_visual_rects(self.selection);
                    self.clear_selection_without_repaint(&mut events);
                    root_selection_cleared = true;
                }
                cleared_rects = self.clear_child_selections();
                if !cleared_rects.is_empty() {
                    changed = true;
                }
                let focus_target = self.frames.get(frame).and_then(|doc| {
                    if forms::is_focusable(&doc.dom, node) {
                        Some(node)
                    } else {
                        forms::nearest_ancestor(&doc.dom, node, forms::is_focusable)
                    }
                });
                if self.set_focus_in_frame(frame, focus_target) {
                    changed = true;
                }
                if !self.is_selection_blocked_target_in_frame(frame, node)
                    && let Some(local) = self.point_in_frame(frame, x, y)
                    && let Some(position) = self.child_selection_position(frame, local)
                {
                    if let Some(doc) = self.frames.get_mut(frame) {
                        doc.selection = Some(TextSelection {
                            anchor: position,
                            focus: position,
                        });
                        doc.display_list_valid = false;
                    }
                    self.selection_drag = true;
                    self.selection_frame = frame;
                    changed = true;
                }
            }
            self.pressed = None;
            let root_dirty = self.dom.generation() != self.last_built_generation;
            if root_dirty {
                let mut rects = Vec::new();
                let mut unresolved = false;
                if root_selection_cleared {
                    match root_clear_rects {
                        Some(list) => rects = list,
                        None => unresolved = true,
                    }
                }
                if unresolved {
                    events.extend(self.finish_root_dom_mutation(None, false, true, false));
                } else if !self.try_finish_root_focus_change(&rects, &mut events) {
                    events.extend(self.finish_root_dom_mutation(Some(&rects), false, true, false));
                }
            } else if changed || root_selection_cleared {
                let invalid = self.invalid_child_frames();
                let changes = self.child_invalidation_changes(&cleared_rects, &invalid);
                let mut root_rects: Vec<Rect> = Vec::new();
                let mut root_unresolved = false;
                if root_selection_cleared {
                    match root_clear_rects {
                        Some(list) => root_rects = list,
                        None => root_unresolved = true,
                    }
                }
                if root_unresolved {
                    self.repaint_composed(&mut events);
                } else if changes.is_empty() && root_rects.is_empty() {
                    if changed && invalid.is_empty() {
                        // Child state changed without resolvable child
                        // invalidation; keep the conservative repaint fallback.
                        self.repaint_composed(&mut events);
                    }
                } else {
                    self.apply_rect_composition(&root_rects, &changes, &mut events);
                }
            }
            return events;
        }
        if let Some(HitTarget::Frame(frame, owner)) = target
            && frame != FrameId::ROOT
        {
            if button == MouseButton::Left {
                let child = self.frames.child_for_owner(frame, owner);
                let cleared_frame = child.unwrap_or(frame);
                let changed = if let Some(child) = child {
                    self.set_focus_in_frame(child, None)
                } else {
                    self.set_focus_in_frame(frame, None)
                };
                if changed {
                    if self.dom.generation() != self.last_built_generation {
                        if !self.try_finish_root_focus_change(&[], &mut events) {
                            events.extend(self.finish_root_dom_mutation(
                                Some(&[]),
                                false,
                                true,
                                false,
                            ));
                        }
                    } else {
                        let invalid = self.invalid_child_frames();
                        if invalid.is_empty() {
                            let change = crate::frames::ChildRectChange {
                                frame: cleared_frame,
                                rects: None,
                            };
                            self.apply_child_rect_composition(&[change], &mut events);
                        } else {
                            self.apply_child_scroll_composition(&invalid, &mut events);
                        }
                    }
                }
            }
            return events;
        }
        let hit = target.map(HitTarget::node_id);
        self.pressed = hit;
        let mut cleared_child = false;
        let mut cleared_child_rects: Vec<(FrameId, Option<Vec<Rect>>)> = Vec::new();
        let mut root_selection_cleared = false;
        let mut root_clear_rects: Option<Vec<Rect>> = None;
        let frame_element_child = match target {
            Some(HitTarget::Frame(FrameId::ROOT, owner)) => {
                self.frames.child_for_owner(FrameId::ROOT, owner)
            }
            _ => None,
        };
        if button == MouseButton::Left {
            if let Some(child) = frame_element_child {
                if self.selection.is_some() {
                    root_clear_rects = self.root_selection_visual_rects(self.selection);
                    self.clear_selection_without_repaint(&mut events);
                    root_selection_cleared = true;
                }
                self.selection_frame = FrameId::ROOT;
                if self.set_focus_in_frame(child, None) {
                    cleared_child = true;
                }
                self.set_focused_node_with_events(None, &mut events);
            } else {
                if self.focused_frame != FrameId::ROOT
                    && self.set_focus_in_frame(FrameId::ROOT, None)
                {
                    // Clearing a previous child frame's focus relayouts that
                    // child; invalidate only its mapped viewport.
                    cleared_child = true;
                }
                self.selection_frame = FrameId::ROOT;
                cleared_child_rects = self.clear_child_selections();
                if !cleared_child_rects.is_empty() {
                    cleared_child = true;
                }
                let focus_target = hit.and_then(|node| {
                    if forms::is_focusable(&self.dom, node) {
                        Some(node)
                    } else {
                        forms::nearest_ancestor(&self.dom, node, forms::is_focusable)
                    }
                });
                self.set_focused_node_with_events(focus_target, &mut events);
            }
        }
        let mut mousedown_prevented = false;
        if let Some(target) = hit {
            let mut event = DomEvent::new("mousedown");
            event.target = target;
            event.mouse = Some(MouseEventData {
                x,
                y,
                button,
                modifiers,
            });
            let (prevented, mut side) = self.dispatch_js_event(target, &event);
            mousedown_prevented = prevented;
            events.append(&mut side);
            let mut side = self.dispatch_mouse_like_event(
                HitTarget::Node(FrameId::ROOT, target),
                "pointerdown",
                x,
                y,
                button,
                modifiers,
            );
            events.append(&mut side);
            if button == MouseButton::Right {
                let mut side = self.dispatch_mouse_like_event(
                    HitTarget::Node(FrameId::ROOT, target),
                    "contextmenu",
                    x,
                    y,
                    button,
                    modifiers,
                );
                events.append(&mut side);
            }
        }
        if has_navigation(&events) {
            self.pressed = None;
            self.selection_drag = false;
            return events;
        }
        if button == MouseButton::Left {
            self.selection_drag = false;
            if !mousedown_prevented {
                let selectable = hit
                    .filter(|node| !self.is_selection_blocked_target(*node))
                    .and_then(|_| self.selection_start_position(x, y));
                if let Some(position) = selectable {
                    self.selection_drag = true;
                    let next = TextSelection {
                        anchor: position,
                        focus: position,
                    };
                    // Repaint so any previous selection highlight is cleared
                    // using its old rects; a collapsed selection has no rects
                    // and emits nothing when there was no previous selection.
                    self.set_selection(Some(next), &mut events, true);
                } else if self.selection.is_some() {
                    self.set_selection(None, &mut events, true);
                }
            }
        }
        if has_navigation(&events) {
            self.pressed = None;
            self.selection_drag = false;
            return events;
        }
        if self.dom.generation() != self.last_built_generation {
            let mut rects = Vec::new();
            let mut unresolved = false;
            if root_selection_cleared {
                match root_clear_rects {
                    Some(list) => rects = list,
                    None => unresolved = true,
                }
            }
            if unresolved {
                events.extend(self.finish_root_dom_mutation(None, false, true, false));
            } else if !self.try_finish_root_focus_change(&rects, &mut events) {
                events.extend(self.finish_root_dom_mutation(Some(&rects), false, true, false));
            }
        } else if cleared_child || root_selection_cleared {
            let invalid = self.invalid_child_frames();
            let changes = self.child_invalidation_changes(&cleared_child_rects, &invalid);
            let mut root_rects: Vec<Rect> = Vec::new();
            let mut root_unresolved = false;
            if root_selection_cleared {
                match root_clear_rects {
                    Some(list) => root_rects = list,
                    None => root_unresolved = true,
                }
            }
            if root_unresolved {
                self.repaint_composed(&mut events);
            } else if changes.is_empty() && root_rects.is_empty() {
                if cleared_child && invalid.is_empty() {
                    self.repaint_composed(&mut events);
                }
            } else {
                self.apply_rect_composition(&root_rects, &changes, &mut events);
            }
        }
        events
    }

    pub(crate) fn pointer_up(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
        modifiers: Modifiers,
    ) -> Vec<EngineToUi> {
        if self.scrollbar_drag.take().is_some() {
            self.pressed = None;
            self.pressed_target = None;
            return Vec::new();
        }
        if self.swallow_pointer_up {
            self.swallow_pointer_up = false;
            self.pressed = None;
            self.pressed_target = None;
            return Vec::new();
        }
        let mut events = Vec::new();
        let pressed = self.pressed.take();
        let pressed_target = self.pressed_target.take();
        let mut selection_cleared = false;
        let mut cleared_child_frame: Option<ClearedChildSelection> = None;
        if self.selection_drag && self.selection_frame != FrameId::ROOT {
            let frame = self.selection_frame;
            self.selection_drag = false;
            let previous = self.frames.get(frame).and_then(|doc| doc.selection);
            let old_rects = self.child_selection_visual_rects(frame, previous);
            if let Some(local) = self.point_in_frame(frame, x, y)
                && let Some(position) = self.child_selection_position(frame, local)
                && let Some(doc) = self.frames.get_mut(frame)
                && let Some(selection) = doc.selection.as_mut()
            {
                selection.focus = position;
            }
            let current = self.frames.get(frame).and_then(|doc| doc.selection);
            let new_rects = self.child_selection_visual_rects(frame, current);
            if current != previous
                && let Some(doc) = self.frames.get_mut(frame)
            {
                doc.display_list_valid = false;
            }
            let collapsed = match current {
                None => true,
                Some(selection) => {
                    selection.anchor == selection.focus
                        || self.frames.get(frame).is_some_and(|doc| {
                            doc.layout
                                .selection_text(selection.anchor, selection.focus)
                                .is_empty()
                        })
                }
            };
            if !collapsed {
                self.repaint_child_selection_rects(frame, old_rects, new_rects, &mut events);
                return events;
            }
            if current.is_some() {
                if let Some(doc) = self.frames.get_mut(frame) {
                    doc.selection = None;
                    doc.display_list_valid = false;
                }
                selection_cleared = true;
                cleared_child_frame = Some((frame, old_rects, new_rects));
            }
        }
        if self.selection_drag {
            self.selection_drag = false;
            let previous = self.selection;
            let old_rects = self.root_selection_visual_rects(previous);
            if let Some(position) = self.layout.text_position_at(Point::new(x, y), self.scroll)
                && let Some(selection) = self.selection.as_mut()
            {
                selection.focus = position;
            }
            if self.selection != previous {
                self.notify_selection_changed(&mut events);
            }
            let collapsed = match self.selection {
                None => true,
                Some(selection) => {
                    selection.anchor == selection.focus
                        || self
                            .layout
                            .selection_text(selection.anchor, selection.focus)
                            .is_empty()
                }
            };
            if !collapsed {
                let new_rects = self.root_selection_visual_rects(self.selection);
                self.repaint_selection_change(old_rects, new_rects, &mut events);
                return events;
            }
            if self.selection.is_some() {
                self.set_selection(None, &mut events, true);
            }
        }
        let target = match self
            .hit_target(x, y)
            .or(pressed_target)
            .or_else(|| pressed.map(|node| HitTarget::Node(FrameId::ROOT, node)))
        {
            Some(target) => target,
            None => {
                if let Some((frame, old, new)) = cleared_child_frame {
                    self.repaint_child_selection_rects(frame, old, new, &mut events);
                } else if selection_cleared {
                    self.repaint_composed(&mut events);
                }
                return events;
            }
        };
        if let HitTarget::Node(frame, node) = target
            && frame != FrameId::ROOT
        {
            let local = self
                .point_in_frame(frame, x, y)
                .unwrap_or(Point::new(0.0, 0.0));
            let mut up = self.dispatch_mouse_like_event(
                HitTarget::Node(frame, node),
                "mouseup",
                x,
                y,
                button,
                modifiers,
            );
            events.append(&mut up);
            let mut up = self.dispatch_mouse_like_event(
                HitTarget::Node(frame, node),
                "pointerup",
                x,
                y,
                button,
                modifiers,
            );
            events.append(&mut up);
            if has_navigation(&events) {
                return events;
            }
            let mut click = DomEvent::click(local.x, local.y, button);
            click.target = node;
            click.mouse = Some(MouseEventData {
                x: local.x,
                y: local.y,
                button,
                modifiers,
            });
            let (prevented, mut side) = self.dispatch_child_js_event(frame, node, &click);
            events.append(&mut side);
            if button != MouseButton::Left {
                let mut aux = self.dispatch_mouse_like_event(
                    HitTarget::Node(frame, node),
                    "auxclick",
                    x,
                    y,
                    button,
                    modifiers,
                );
                events.append(&mut aux);
            }
            if has_navigation(&events) {
                return events;
            }
            let mut produced = if prevented {
                Vec::new()
            } else {
                self.perform_child_click_default(frame, node, button, modifiers, Some((x, y)))
            };
            events.append(&mut produced);
            let dirty = !self.display_list_valid
                || self
                    .frames
                    .get(frame)
                    .is_some_and(|doc| !doc.display_list_valid);
            if !has_navigation(&events) && (dirty || (selection_cleared && produced.is_empty())) {
                if self.dom.generation() != self.last_built_generation {
                    if !self.try_finish_root_focus_change(&[], &mut events) {
                        events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
                    }
                } else if let Some((cleared, old, new)) = cleared_child_frame {
                    self.repaint_child_selection_rects(cleared, old, new, &mut events);
                } else {
                    let invalid = self.invalid_child_frames();
                    if !self.display_list_valid {
                        self.repaint_composed(&mut events);
                    } else if invalid.is_empty() {
                        // The clicked child's display list changed but it is
                        // not a loaded frame (placeholder/loading): map its
                        // viewport rect instead of resetting every root tile.
                        let change = crate::frames::ChildRectChange { frame, rects: None };
                        self.apply_child_rect_composition(&[change], &mut events);
                    } else {
                        let changes: Vec<crate::frames::ChildRectChange> = invalid
                            .into_iter()
                            .map(|frame| crate::frames::ChildRectChange { frame, rects: None })
                            .collect();
                        self.apply_child_rect_composition(&changes, &mut events);
                    }
                }
            }
            return events;
        }
        if let HitTarget::Frame(frame, _) = target
            && frame != FrameId::ROOT
        {
            if let Some((cleared, old, new)) = cleared_child_frame {
                self.repaint_child_selection_rects(cleared, old, new, &mut events);
            } else if selection_cleared {
                self.repaint_composed(&mut events);
            }
            return events;
        }
        let target = target.node_id();
        let mut up = self.dispatch_mouse_like_event(
            HitTarget::Node(FrameId::ROOT, target),
            "mouseup",
            x,
            y,
            button,
            modifiers,
        );
        events.append(&mut up);
        let mut up = self.dispatch_mouse_like_event(
            HitTarget::Node(FrameId::ROOT, target),
            "pointerup",
            x,
            y,
            button,
            modifiers,
        );
        events.append(&mut up);
        if has_navigation(&events) {
            return events;
        }
        let mut click = DomEvent::click(x, y, button);
        click.target = target;
        click.mouse = Some(MouseEventData {
            x,
            y,
            button,
            modifiers,
        });
        let (prevented, mut side) = self.dispatch_js_event(target, &click);
        events.append(&mut side);
        if button != MouseButton::Left {
            let mut aux = self.dispatch_mouse_like_event(
                HitTarget::Node(FrameId::ROOT, target),
                "auxclick",
                x,
                y,
                button,
                modifiers,
            );
            events.append(&mut aux);
        }
        if !prevented && !has_navigation(&events) {
            let mut produced = self.perform_click_default(target, button, modifiers, Some((x, y)));
            events.append(&mut produced);
        }
        if !has_navigation(&events) && self.dom.generation() != self.last_built_generation {
            if !self.try_finish_root_focus_change(&[], &mut events) {
                events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
            }
        } else if !has_navigation(&events) && selection_cleared {
            if let Some((cleared, old, new)) = cleared_child_frame {
                self.repaint_child_selection_rects(cleared, old, new, &mut events);
            } else {
                self.repaint_composed(&mut events);
            }
        }
        events
    }

    fn perform_click_default(
        &mut self,
        target: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
        coords: Option<(f32, f32)>,
    ) -> Vec<EngineToUi> {
        if let Some((_, url)) = self.link_for_node(target) {
            let anchor = forms::nearest_ancestor(&self.dom, target, |dom, id| {
                dom.tag_name(id)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
            });
            let download = anchor.and_then(|node| self.dom.get_attribute(node, "download"));
            if let Some(download) = download {
                let suggested = if download.trim().is_empty() {
                    None
                } else {
                    Some(download.trim().to_string())
                };
                return vec![EngineToUi::StartDownload {
                    tab_id: self.tab_id,
                    url,
                    suggested_filename: suggested,
                }];
            }
            let target_attr = anchor
                .and_then(|node| self.dom.get_attribute(node, "target"))
                .unwrap_or("")
                .trim()
                .to_string();
            let referrer_policy = anchor
                .and_then(|node| self.dom.get_attribute(node, "referrerpolicy"))
                .map(str::to_string);
            let new_tab = button == MouseButton::Middle || modifiers.ctrl || modifiers.meta;
            if new_tab {
                if web_to_local_blocked(&self.url, &url) {
                    return self.navigate(url, Some(self.url.clone()));
                }
                return vec![EngineToUi::OpenNewTab {
                    url,
                    background: true,
                }];
            }
            if button == MouseButton::Left {
                return self.navigate_target(
                    FrameId::ROOT,
                    &target_attr,
                    url,
                    None,
                    referrer_policy,
                    true,
                    false,
                );
            }
            return Vec::new();
        }
        let target_is_control = self.dom.tag_name(target).is_some_and(|tag| {
            matches!(
                tag.to_ascii_lowercase().as_str(),
                "input" | "button" | "select" | "textarea"
            )
        });
        if !target_is_control
            && let Some(label) = forms::nearest_ancestor(&self.dom, target, |dom, id| {
                dom.tag_name(id)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case("label"))
            })
        {
            let label_scope = self.dom.tree_root(label).unwrap_or(NodeId::ROOT);
            let control = self
                .dom
                .get_attribute(label, "for")
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .and_then(|id| self.dom.get_element_by_id_in(label_scope, id))
                .or_else(|| {
                    self.dom.descendants(label).into_iter().find(|node| {
                        self.dom.tag_name(*node).is_some_and(|tag| {
                            matches!(
                                tag.to_ascii_lowercase().as_str(),
                                "input" | "button" | "select" | "textarea"
                            )
                        })
                    })
                });
            if let Some(control) = control {
                return self.activate_control_node(control, button, modifiers, coords);
            }
            return Vec::new();
        }
        self.perform_control_default(target, button, modifiers, coords)
    }

    fn activate_control_node(
        &mut self,
        control: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
        coords: Option<(f32, f32)>,
    ) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        if forms::is_focusable(&self.dom, control) {
            self.set_focused_node_with_events(Some(control), &mut events);
        }
        let mut click = DomEvent::click(
            coords.map_or(0.0, |c| c.0),
            coords.map_or(0.0, |c| c.1),
            button,
        );
        click.target = control;
        click.mouse = Some(MouseEventData {
            x: coords.map_or(0.0, |c| c.0),
            y: coords.map_or(0.0, |c| c.1),
            button,
            modifiers,
        });
        let (prevented, mut side) = self.dispatch_js_event(control, &click);
        events.append(&mut side);
        if prevented || has_navigation(&events) {
            return events;
        }
        let mut produced = self.perform_control_default(control, button, modifiers, coords);
        events.append(&mut produced);
        events
    }

    fn perform_control_default(
        &mut self,
        target: NodeId,
        _button: MouseButton,
        _modifiers: Modifiers,
        coords: Option<(f32, f32)>,
    ) -> Vec<EngineToUi> {
        let Some(tag) = self.dom.tag_name(target).map(|t| t.to_ascii_lowercase()) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        match tag.as_str() {
            "input" => {
                let kind = self
                    .dom
                    .get_attribute(target, "type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "text".to_string());
                match kind.as_str() {
                    "checkbox" => {
                        self.set_focused_node_with_events(Some(target), &mut events);
                        forms::toggle_checkbox(&mut self.dom, target);
                        let mut side = self.dispatch_value_change_events(target);
                        events.append(&mut side);
                        if !has_navigation(&events) {
                            events.extend(self.finish_root_dom_mutation(
                                Some(&[]),
                                false,
                                true,
                                false,
                            ));
                        }
                    }
                    "radio" => {
                        self.set_focused_node_with_events(Some(target), &mut events);
                        forms::select_radio(&mut self.dom, target);
                        let mut side = self.dispatch_value_change_events(target);
                        events.append(&mut side);
                        if !has_navigation(&events) {
                            events.extend(self.finish_root_dom_mutation(
                                Some(&[]),
                                false,
                                true,
                                false,
                            ));
                        }
                    }
                    "submit" | "image" => {
                        if let Some(form) = forms::owning_form(&self.dom, target) {
                            let mut produced = self.interactive_form_submit(form, Some(target));
                            events.append(&mut produced);
                        }
                    }
                    "reset" => {
                        if let Some(form) = forms::owning_form(&self.dom, target) {
                            let mut produced = self.interactive_form_reset(form);
                            events.append(&mut produced);
                        }
                    }
                    "file" => {
                        self.set_focused_node_with_events(Some(target), &mut events);
                        self.pending_file_input = Some(target);
                        events.push(EngineToUi::OpenFileDialog {
                            tab_id: self.tab_id,
                        });
                    }
                    "button" | "hidden" => {}
                    _ => {
                        self.set_focused_node_with_events(Some(target), &mut events);
                        self.set_text_cursor_from_click(target, coords);
                        events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
                    }
                }
            }
            "textarea" => {
                self.set_focused_node_with_events(Some(target), &mut events);
                self.set_text_cursor_from_click(target, coords);
                events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
            }
            "select" => {
                self.set_focused_node_with_events(Some(target), &mut events);
                let open = match self.dom.form_state(target) {
                    Some(FormControlState::Select { is_open, .. }) => !*is_open,
                    _ => true,
                };
                if let Some(previous) = self.open_select()
                    && previous != target
                {
                    self.set_select_open(previous, false);
                }
                self.set_select_open(target, open);
                let frame = self.relayout_and_paint();
                events.push(EngineToUi::FrameReady {
                    tab_id: self.tab_id,
                    frame,
                });
            }
            "button" => {
                self.set_focused_node_with_events(Some(target), &mut events);
                let kind = self
                    .dom
                    .get_attribute(target, "type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "submit".to_string());
                match kind.as_str() {
                    "submit" => {
                        if let Some(form) = forms::owning_form(&self.dom, target) {
                            let mut produced = self.interactive_form_submit(form, Some(target));
                            events.append(&mut produced);
                        }
                    }
                    "reset" => {
                        if let Some(form) = forms::owning_form(&self.dom, target) {
                            let mut produced = self.interactive_form_reset(form);
                            events.append(&mut produced);
                        }
                    }
                    _ => {}
                }
            }
            "video" | "audio" if self.dom.has_attribute(target, "controls") => {
                self.set_focused_node_with_events(Some(target), &mut events);
                self.media_toggle_playback(target);
            }
            _ => {}
        }
        events
    }

    /// Apply a file picker result to the pending `<input type="file">`.
    pub(crate) fn apply_file_input_result(&mut self, path: Option<String>) -> Vec<EngineToUi> {
        let Some(node) = self.pending_file_input.take() else {
            return Vec::new();
        };
        let frame_id = self.pending_file_input_frame;
        self.pending_file_input_frame = FrameId::ROOT;
        let Some(path) = path.filter(|path| !path.is_empty()) else {
            return Vec::new();
        };
        let state = FormControlState::Text {
            value: path,
            cursor: 0,
            selection: None,
            placeholder: String::new(),
            input_type: "file".to_string(),
        };
        if frame_id != FrameId::ROOT {
            let is_file_input = self.frames.get(frame_id).is_some_and(|doc| {
                doc.dom
                    .tag_name(node)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case("input"))
                    && doc
                        .dom
                        .get_attribute(node, "type")
                        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("file"))
            });
            if !is_file_input {
                return Vec::new();
            }
            if let Some(doc) = self.frames.get_mut(frame_id) {
                doc.dom.set_form_state(node, state);
            }
            self.relayout_child_frame(frame_id);
            let mut events = Vec::new();
            self.repaint_child_frame_changes(&[frame_id], &mut events);
            return events;
        }
        let is_file_input = self
            .dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("input"))
            && self
                .dom
                .get_attribute(node, "type")
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("file"));
        if !is_file_input {
            return Vec::new();
        }
        self.dom.set_form_state(node, state);
        let mut events = Vec::new();
        let mut side = self.dispatch_value_change_events(node);
        events.append(&mut side);
        if !has_navigation(&events) {
            events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
        }
        events
    }

    fn perform_child_click_default(
        &mut self,
        frame: FrameId,
        target: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
        coords: Option<(f32, f32)>,
    ) -> Vec<EngineToUi> {
        if let Some((anchor, url)) = self.link_for_node_in_frame(frame, target) {
            let (download, target_attr, referrer_policy) = {
                let Some(doc) = self.frames.get(frame) else {
                    return Vec::new();
                };
                (
                    doc.dom
                        .get_attribute(anchor, "download")
                        .map(str::to_string),
                    doc.dom
                        .get_attribute(anchor, "target")
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                    doc.dom
                        .get_attribute(anchor, "referrerpolicy")
                        .map(str::to_string),
                )
            };
            if let Some(download) = download {
                let suggested = if download.trim().is_empty() {
                    None
                } else {
                    Some(download.trim().to_string())
                };
                return vec![EngineToUi::StartDownload {
                    tab_id: self.tab_id,
                    url,
                    suggested_filename: suggested,
                }];
            }
            let new_tab = button == MouseButton::Middle || modifiers.ctrl || modifiers.meta;
            if new_tab {
                let source_url = self.source_frame_url(frame);
                if web_to_local_blocked(&source_url, &url) {
                    return self.navigate_target(frame, "", url, None, referrer_policy, true, true);
                }
                return vec![EngineToUi::OpenNewTab {
                    url,
                    background: true,
                }];
            }
            if button == MouseButton::Left {
                return self.navigate_target(
                    frame,
                    &target_attr,
                    url,
                    None,
                    referrer_policy,
                    true,
                    false,
                );
            }
            return Vec::new();
        }
        let target_is_control = self.frames.get(frame).is_some_and(|doc| {
            doc.dom.tag_name(target).is_some_and(|tag| {
                matches!(
                    tag.to_ascii_lowercase().as_str(),
                    "input" | "button" | "select" | "textarea"
                )
            })
        });
        if !target_is_control {
            let label_control = self.frames.get(frame).and_then(|doc| {
                let label = forms::nearest_ancestor(&doc.dom, target, |dom, id| {
                    dom.tag_name(id)
                        .is_some_and(|tag| tag.eq_ignore_ascii_case("label"))
                })?;
                let scope = doc.dom.tree_root(label).unwrap_or(NodeId::ROOT);
                doc.dom
                    .get_attribute(label, "for")
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .and_then(|id| doc.dom.get_element_by_id_in(scope, id))
                    .or_else(|| {
                        doc.dom.descendants(label).into_iter().find(|node| {
                            doc.dom.tag_name(*node).is_some_and(|tag| {
                                matches!(
                                    tag.to_ascii_lowercase().as_str(),
                                    "input" | "button" | "select" | "textarea"
                                )
                            })
                        })
                    })
            });
            if let Some(control) = label_control {
                return self.activate_child_control(frame, control, button, modifiers, coords);
            }
            return Vec::new();
        }
        self.perform_child_control_default(frame, target, button, modifiers, coords)
    }

    fn activate_child_control(
        &mut self,
        frame: FrameId,
        control: NodeId,
        button: MouseButton,
        modifiers: Modifiers,
        coords: Option<(f32, f32)>,
    ) -> Vec<EngineToUi> {
        let focusable = self
            .frames
            .get(frame)
            .is_some_and(|doc| forms::is_focusable(&doc.dom, control));
        if focusable {
            let _ = self.set_focus_in_frame(frame, Some(control));
        }
        let mut click = DomEvent::click(
            coords.map_or(0.0, |c| c.0),
            coords.map_or(0.0, |c| c.1),
            button,
        );
        click.target = control;
        click.mouse = Some(MouseEventData {
            x: coords.map_or(0.0, |c| c.0),
            y: coords.map_or(0.0, |c| c.1),
            button,
            modifiers,
        });
        let (prevented, mut side) = self.dispatch_child_js_event(frame, control, &click);
        if prevented {
            return side;
        }
        let mut produced =
            self.perform_child_control_default(frame, control, button, modifiers, coords);
        side.append(&mut produced);
        side
    }

    fn perform_child_control_default(
        &mut self,
        frame: FrameId,
        target: NodeId,
        _button: MouseButton,
        _modifiers: Modifiers,
        coords: Option<(f32, f32)>,
    ) -> Vec<EngineToUi> {
        let Some(tag) = self
            .frames
            .get(frame)
            .and_then(|doc| doc.dom.tag_name(target).map(|t| t.to_ascii_lowercase()))
        else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let mut changed = false;
        let mut submit_form = None;
        let mut open_file = false;
        match tag.as_str() {
            "input" => {
                let kind = self
                    .frames
                    .get(frame)
                    .and_then(|doc| doc.dom.get_attribute(target, "type"))
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "text".to_string());
                match kind.as_str() {
                    "checkbox" => {
                        let _ = self.set_focus_in_frame(frame, Some(target));
                        if let Some(doc) = self.frames.get_mut(frame) {
                            forms::toggle_checkbox(&mut doc.dom, target);
                        }
                        changed = true;
                        let mut side = self.dispatch_child_value_change_events(frame, target);
                        events.append(&mut side);
                    }
                    "radio" => {
                        let _ = self.set_focus_in_frame(frame, Some(target));
                        if let Some(doc) = self.frames.get_mut(frame) {
                            forms::select_radio(&mut doc.dom, target);
                        }
                        changed = true;
                        let mut side = self.dispatch_child_value_change_events(frame, target);
                        events.append(&mut side);
                    }
                    "submit" | "image" => {
                        submit_form = self
                            .frames
                            .get(frame)
                            .and_then(|doc| forms::owning_form(&doc.dom, target));
                    }
                    "reset" => {
                        let form = self
                            .frames
                            .get(frame)
                            .and_then(|doc| forms::owning_form(&doc.dom, target));
                        if let (Some(form), Some(doc)) = (form, self.frames.get_mut(frame)) {
                            forms::reset_form(&mut doc.dom, form);
                            changed = true;
                        }
                    }
                    "file" => {
                        let _ = self.set_focus_in_frame(frame, Some(target));
                        self.pending_file_input = Some(target);
                        self.pending_file_input_frame = frame;
                        open_file = true;
                    }
                    "button" | "hidden" => {}
                    _ => {
                        let _ = self.set_focus_in_frame(frame, Some(target));
                        self.set_child_text_cursor_from_click(frame, target, coords);
                        changed = true;
                    }
                }
            }
            "textarea" => {
                let _ = self.set_focus_in_frame(frame, Some(target));
                self.set_child_text_cursor_from_click(frame, target, coords);
                changed = true;
            }
            "select" => {
                let _ = self.set_focus_in_frame(frame, Some(target));
                changed = true;
                let mut side = self.dispatch_child_value_change_events(frame, target);
                events.append(&mut side);
            }
            "button" => {
                if self.set_focus_in_frame(frame, Some(target)) {
                    changed = true;
                }
                let kind = self
                    .frames
                    .get(frame)
                    .and_then(|doc| doc.dom.get_attribute(target, "type"))
                    .map(|t| t.trim().to_ascii_lowercase())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "submit".to_string());
                match kind.as_str() {
                    "submit" => {
                        submit_form = self
                            .frames
                            .get(frame)
                            .and_then(|doc| forms::owning_form(&doc.dom, target));
                    }
                    "reset" => {
                        let form = self
                            .frames
                            .get(frame)
                            .and_then(|doc| forms::owning_form(&doc.dom, target));
                        if let (Some(form), Some(doc)) = (form, self.frames.get_mut(frame)) {
                            forms::reset_form(&mut doc.dom, form);
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if open_file {
            events.push(EngineToUi::OpenFileDialog {
                tab_id: self.tab_id,
            });
            return events;
        }
        if let Some(form) = submit_form {
            let mut produced = self.form_submit_in_frame(frame, form, Some(target), true);
            events.append(&mut produced);
            return events;
        }
        if changed {
            self.relayout_child_frame(frame);
            self.repaint_child_frame_changes(&[frame], &mut events);
        }
        events
    }

    fn set_child_text_cursor_from_click(
        &mut self,
        frame: FrameId,
        node: NodeId,
        coords: Option<(f32, f32)>,
    ) {
        let Some((x, y)) = coords else {
            return;
        };
        let local_x = self.point_in_frame(frame, x, y).map_or(x, |point| point.x);
        let Some((state, rect, font_size, scroll_x)) = self.frames.get(frame).and_then(|doc| {
            if matches!(
                doc.dom.form_state(node),
                Some(FormControlState::Text { input_type, .. }) if input_type == "file"
            ) {
                return None;
            }
            let state = doc.dom.form_state(node).cloned()?;
            let rect = doc.layout.node_rect(node);
            let font_size = doc
                .styles
                .get(node)
                .map(|style| style.font_size())
                .unwrap_or(16.0);
            Some((state, rect, font_size, doc.scroll.x))
        }) else {
            return;
        };
        let updated = match state {
            FormControlState::Text {
                value,
                placeholder,
                input_type,
                ..
            } => {
                let cursor = cursor_from_x(local_x, 1.0, scroll_x, rect, font_size, &value);
                FormControlState::Text {
                    value,
                    cursor,
                    selection: None,
                    placeholder,
                    input_type,
                }
            }
            FormControlState::TextArea {
                value, scroll_y, ..
            } => {
                let cursor = cursor_from_x(local_x, 1.0, scroll_x, rect, font_size, &value);
                FormControlState::TextArea {
                    value,
                    cursor,
                    selection: None,
                    scroll_y,
                }
            }
            other => other,
        };
        if let Some(doc) = self.frames.get_mut(frame) {
            doc.dom.set_form_state(node, updated);
        }
    }

    pub(crate) fn form_submit_in_frame(
        &mut self,
        frame: FrameId,
        form: NodeId,
        submitter: Option<NodeId>,
        user_activated: bool,
    ) -> Vec<EngineToUi> {
        if !self.sandbox_allows_forms(frame) {
            return Vec::new();
        }
        let (target_attr, submission) = {
            let Some(doc) = self.frames.get(frame) else {
                return Vec::new();
            };
            let target_attr = submitter
                .and_then(|node| doc.dom.get_attribute(node, "formtarget"))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .or_else(|| doc.dom.get_attribute(form, "target"))
                .unwrap_or("")
                .trim()
                .to_string();
            let Some(submission) =
                forms::prepare_form_submission(&doc.dom, form, submitter, &doc.base_url, &doc.url)
            else {
                return Vec::new();
            };
            (target_attr, submission)
        };
        let post = match submission.method {
            forms::FormMethod::Get => None,
            forms::FormMethod::Post => Some(PostRequest {
                body: submission.body.unwrap_or_default(),
                content_type: submission
                    .content_type
                    .unwrap_or_else(|| "application/x-www-form-urlencoded".to_string()),
            }),
        };
        self.navigate_target(
            frame,
            &target_attr,
            submission.url,
            post,
            None,
            user_activated,
            false,
        )
    }

    /// Update root focus and dispatch the matching `blur`/`focusout` and
    /// `focus`/`focusin` events into JavaScript. Native engine focus changes
    /// (clicks, keyboard navigation) must fire these just like browsers do;
    /// `HTMLElement.focus()`/`blur()` from JS dispatch their own events via
    /// the host bridge.
    fn set_focused_node_with_events(
        &mut self,
        target: Option<NodeId>,
        events: &mut Vec<EngineToUi>,
    ) -> bool {
        let previous = self.focused;
        if previous == target || !self.set_focused_node(target) {
            return false;
        }
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return true;
        }
        if let Some(old) = previous {
            let mut blur = DomEvent::new("blur");
            blur.target = old;
            blur.bubbles = false;
            blur.cancelable = false;
            let (_, mut side) = self.dispatch_js_event(old, &blur);
            events.append(&mut side);
            let mut focusout = DomEvent::new("focusout");
            focusout.target = old;
            focusout.bubbles = true;
            focusout.cancelable = false;
            let (_, mut side) = self.dispatch_js_event(old, &focusout);
            events.append(&mut side);
        }
        if let Some(new) = target {
            let mut focus = DomEvent::new("focus");
            focus.target = new;
            focus.bubbles = false;
            focus.cancelable = false;
            let (_, mut side) = self.dispatch_js_event(new, &focus);
            events.append(&mut side);
            let mut focusin = DomEvent::new("focusin");
            focusin.target = new;
            focusin.bubbles = true;
            focusin.cancelable = false;
            let (_, mut side) = self.dispatch_js_event(new, &focusin);
            events.append(&mut side);
        }
        true
    }

    fn set_text_cursor_from_click(&mut self, node: NodeId, coords: Option<(f32, f32)>) {
        if matches!(
            self.dom.form_state(node),
            Some(FormControlState::Text { input_type, .. }) if input_type == "file"
        ) {
            return;
        }
        let Some((x, _)) = coords else {
            return;
        };
        let Some(state) = self.dom.form_state(node).cloned() else {
            return;
        };
        let rect = self.layout.node_rect(node);
        let font_size = self
            .styles
            .get(node)
            .map(|style| style.font_size())
            .unwrap_or(16.0);
        let updated = match state {
            FormControlState::Text {
                value,
                placeholder,
                input_type,
                ..
            } => {
                let cursor = cursor_from_x(x, self.zoom, self.scroll.x, rect, font_size, &value);
                FormControlState::Text {
                    value,
                    cursor,
                    selection: None,
                    placeholder,
                    input_type,
                }
            }
            FormControlState::TextArea {
                value, scroll_y, ..
            } => {
                let cursor = cursor_from_x(x, self.zoom, self.scroll.x, rect, font_size, &value);
                FormControlState::TextArea {
                    value,
                    cursor,
                    selection: None,
                    scroll_y,
                }
            }
            other => other,
        };
        self.dom.set_form_state(node, updated);
    }

    fn set_select_open(&mut self, node: NodeId, open: bool) {
        if let Some(FormControlState::Select {
            selected_index,
            options,
            ..
        }) = self.dom.form_state(node).cloned()
        {
            self.dom.set_form_state(
                node,
                FormControlState::Select {
                    selected_index,
                    is_open: open,
                    options,
                },
            );
        }
    }

    fn apply_select_choice(&mut self, node: NodeId, index: usize) {
        if let Some(FormControlState::Select { options, .. }) = self.dom.form_state(node).cloned() {
            if options.is_empty() {
                return;
            }
            let selected_index = index.min(options.len() - 1);
            let options = options
                .into_iter()
                .enumerate()
                .map(|(i, mut option)| {
                    option.selected = i == selected_index;
                    option
                })
                .collect();
            self.dom.set_form_state(
                node,
                FormControlState::Select {
                    selected_index,
                    is_open: false,
                    options,
                },
            );
        }
    }

    fn dispatch_child_value_change_events(
        &mut self,
        frame: FrameId,
        target: NodeId,
    ) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        for event in [DomEvent::input(), DomEvent::new("change")] {
            let (_, mut side) = self.dispatch_child_js_event(frame, target, &event);
            events.append(&mut side);
            if has_navigation(&events) {
                break;
            }
        }
        events
    }

    fn dispatch_value_change_events(&mut self, target: NodeId) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        for event in [DomEvent::input(), DomEvent::new("change")] {
            let (_, mut side) = self.dispatch_js_event(target, &event);
            events.append(&mut side);
            if has_navigation(&events) {
                break;
            }
        }
        events
    }

    fn interactive_form_submit(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Vec<EngineToUi> {
        let mut event = DomEvent::new("submit");
        event.target = form;
        let (prevented, mut events) = self.dispatch_js_event(form, &event);
        if prevented || has_navigation(&events) {
            return events;
        }
        let mut produced = self.form_submit(form, submitter);
        events.append(&mut produced);
        events
    }

    fn interactive_form_reset(&mut self, form: NodeId) -> Vec<EngineToUi> {
        let mut event = DomEvent::new("reset");
        event.target = form;
        let (prevented, mut events) = self.dispatch_js_event(form, &event);
        if prevented || has_navigation(&events) {
            return events;
        }
        forms::reset_form(&mut self.dom, form);
        events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
        events
    }

    pub(crate) fn form_submit(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Vec<EngineToUi> {
        let target_attr = submitter
            .and_then(|node| self.dom.get_attribute(node, "formtarget"))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| self.dom.get_attribute(form, "target"))
            .unwrap_or("")
            .trim()
            .to_string();
        let Some(submission) =
            forms::prepare_form_submission(&self.dom, form, submitter, &self.base_url, &self.url)
        else {
            return Vec::new();
        };
        let post = match submission.method {
            forms::FormMethod::Get => None,
            forms::FormMethod::Post => Some(PostRequest {
                body: submission.body.unwrap_or_default(),
                content_type: submission
                    .content_type
                    .unwrap_or_else(|| "application/x-www-form-urlencoded".to_string()),
            }),
        };
        self.navigate_target(
            FrameId::ROOT,
            &target_attr,
            submission.url,
            post,
            None,
            true,
            false,
        )
    }

    // ------------------------------------------------------------------
    // Keyboard / text input
    // ------------------------------------------------------------------

    fn is_text_edit_control(&self, node: NodeId) -> bool {
        match self.dom.form_state(node) {
            Some(FormControlState::Text { input_type, .. }) => input_type != "file",
            Some(FormControlState::TextArea { .. }) => true,
            _ => false,
        }
    }

    fn is_activatable(&self, node: NodeId) -> bool {
        let Some(tag) = self.dom.tag_name(node).map(|t| t.to_ascii_lowercase()) else {
            return false;
        };
        match tag.as_str() {
            "a" | "area" => self.dom.has_attribute(node, "href"),
            "button" | "select" => true,
            "input" => {
                let kind = self
                    .dom
                    .get_attribute(node, "type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "text".to_string());
                matches!(
                    kind.as_str(),
                    "checkbox" | "radio" | "submit" | "button" | "reset" | "image"
                )
            }
            _ => false,
        }
    }

    fn is_text_edit_control_in_frame(&self, frame: FrameId, node: NodeId) -> bool {
        let Some(doc) = self.frames.get(frame) else {
            return false;
        };
        match doc.dom.form_state(node) {
            Some(FormControlState::Text { input_type, .. }) => input_type != "file",
            Some(FormControlState::TextArea { .. }) => true,
            _ => false,
        }
    }

    fn is_activatable_in_frame(&self, frame: FrameId, node: NodeId) -> bool {
        let Some(doc) = self.frames.get(frame) else {
            return false;
        };
        let Some(tag) = doc.dom.tag_name(node).map(|t| t.to_ascii_lowercase()) else {
            return false;
        };
        match tag.as_str() {
            "a" | "area" => doc.dom.has_attribute(node, "href"),
            "button" | "select" => true,
            "input" => {
                let kind = doc
                    .dom
                    .get_attribute(node, "type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "text".to_string());
                matches!(
                    kind.as_str(),
                    "checkbox" | "radio" | "submit" | "button" | "reset" | "image"
                )
            }
            _ => false,
        }
    }

    fn collect_focus_sequence(
        &self,
        frame: FrameId,
        dom: &DomTree,
        out: &mut Vec<(FrameId, NodeId)>,
        depth: usize,
    ) {
        if depth > MAX_FRAME_DEPTH + 1 {
            return;
        }
        let descendants = dom.descendants(NodeId::ROOT);
        let order: FxHashMap<NodeId, usize> = descendants
            .iter()
            .enumerate()
            .map(|(index, node)| (*node, index))
            .collect();
        let frame_owners: Vec<NodeId> = descendants
            .iter()
            .copied()
            .filter(|node| {
                dom.tag_name(*node).is_some_and(|tag| {
                    tag.eq_ignore_ascii_case("frame") || tag.eq_ignore_ascii_case("iframe")
                })
            })
            .collect();
        let mut emitted = 0usize;
        let emit_frame = |owner: NodeId, out: &mut Vec<(FrameId, NodeId)>| {
            if let Some(child) = self.frames.child_for_owner(frame, owner)
                && let Some(doc) = self.frames.get(child)
                && doc.load == FrameLoadState::Loaded
            {
                self.collect_focus_sequence(child, &doc.dom, out, depth + 1);
            }
        };
        for node in forms::focusable_elements(dom) {
            let node_pos = order.get(&node).copied().unwrap_or(usize::MAX);
            while emitted < frame_owners.len()
                && order
                    .get(&frame_owners[emitted])
                    .copied()
                    .unwrap_or(usize::MAX)
                    < node_pos
            {
                emit_frame(frame_owners[emitted], out);
                emitted += 1;
            }
            out.push((frame, node));
        }
        while emitted < frame_owners.len() {
            emit_frame(frame_owners[emitted], out);
            emitted += 1;
        }
    }

    fn focus_sequence(&self) -> Vec<(FrameId, NodeId)> {
        let mut out = Vec::new();
        self.collect_focus_sequence(FrameId::ROOT, &self.dom, &mut out, 0);
        out
    }

    fn next_focus_target(&self, backwards: bool) -> Option<(FrameId, NodeId)> {
        let sequence = self.focus_sequence();
        if sequence.is_empty() {
            return None;
        }
        let current_node = if self.focused_frame == FrameId::ROOT {
            self.focused
        } else {
            self.frames
                .get(self.focused_frame)
                .and_then(|doc| doc.focused)
        };
        if let Some(focused) = current_node
            && let Some(position) = sequence
                .iter()
                .position(|target| *target == (self.focused_frame, focused))
        {
            let len = sequence.len();
            let next = if backwards {
                (position + len - 1) % len
            } else {
                (position + 1) % len
            };
            return sequence.get(next).copied();
        }
        if let Some(position) = sequence
            .iter()
            .position(|(frame, _)| *frame == self.focused_frame)
        {
            if backwards {
                let prev = if position == 0 {
                    sequence.len().saturating_sub(1)
                } else {
                    position - 1
                };
                return sequence.get(prev).copied();
            }
            return sequence.get(position).copied();
        }
        if backwards {
            sequence.last().copied()
        } else {
            sequence.first().copied()
        }
    }

    fn activate_focused(&mut self, focus: NodeId, modifiers: Modifiers) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        let mut click = DomEvent::click(0.0, 0.0, MouseButton::Left);
        click.target = focus;
        click.mouse = Some(MouseEventData {
            x: 0.0,
            y: 0.0,
            button: MouseButton::Left,
            modifiers,
        });
        let (prevented, mut side) = self.dispatch_js_event(focus, &click);
        events.append(&mut side);
        if prevented || has_navigation(&events) {
            return events;
        }
        let mut produced = self.perform_click_default(focus, MouseButton::Left, modifiers, None);
        events.append(&mut produced);
        events
    }

    pub(crate) fn key_input(&mut self, key: KeyEvent) -> Vec<EngineToUi> {
        self.user_activated = true;
        if self.focused_frame != FrameId::ROOT {
            return self.child_key_input(key);
        }
        let mut events = Vec::new();
        let target = self.focused.unwrap_or(NodeId::ROOT);
        let mut keydown = DomEvent::keydown(key.clone());
        keydown.target = target;
        let (prevented, mut side) = self.dispatch_js_event(target, &keydown);
        events.append(&mut side);
        if has_navigation(&events) {
            return events;
        }
        let raw_key_name = if !key.key.is_empty() {
            key.key.as_str()
        } else {
            key.code.as_str()
        };
        let key_name = if raw_key_name.eq_ignore_ascii_case("Return") {
            "Enter"
        } else if raw_key_name.eq_ignore_ascii_case("Space")
            || raw_key_name.eq_ignore_ascii_case("Spacebar")
        {
            " "
        } else {
            raw_key_name
        };
        // Printable keys arrive with both KeyInput and TextInput; the keyup
        // for those is dispatched by `text_input` after the value updates.
        let keyup_key = if key.text.is_none() { Some(&key) } else { None };
        if !prevented {
            if key_name.eq_ignore_ascii_case("Escape") && self.selection.is_some() {
                self.clear_selection(&mut events);
                return self.finish_key_input(events, keyup_key);
            }
            if key_name.eq_ignore_ascii_case("Tab") {
                if let Some((frame, node)) = self.next_focus_target(key.modifiers.shift) {
                    if frame == FrameId::ROOT {
                        self.set_focused_node_with_events(Some(node), &mut events);
                    } else {
                        let previous = self.focused_frame;
                        if self.set_focus_in_frame(frame, Some(node)) {
                            if previous == FrameId::ROOT {
                                if self.dom.generation() == self.last_built_generation {
                                    self.repaint_child_frame_changes(&[frame], &mut events);
                                }
                                // Otherwise finish_key_events relayouts/paints
                                // the root after the focus flag changed.
                            } else {
                                self.repaint_child_frame_changes(&[previous, frame], &mut events);
                            }
                        }
                    }
                }
                return self.finish_key_input(events, keyup_key);
            }
            let editing_focus = self
                .focused
                .is_some_and(|node| self.is_text_edit_control(node));
            let primary = key.modifiers.ctrl || key.modifiers.meta;
            let is_shortcut_key = |name: &str, code: &str| {
                key_name.eq_ignore_ascii_case(name) || key.code.eq_ignore_ascii_case(code)
            };
            if primary && !key.modifiers.alt {
                if is_shortcut_key("a", "KeyA")
                    && !editing_focus
                    && let Some(selection) = self.layout.select_all_text()
                {
                    self.set_selection(Some(selection), &mut events, true);
                    return self.finish_key_input(events, keyup_key);
                }
                if is_shortcut_key("c", "KeyC")
                    && let Some(text) = self.selection_text()
                {
                    events.push(EngineToUi::CopyText(text));
                    return self.finish_key_input(events, keyup_key);
                }
            }
            if let Some(focus) = self.focused {
                if editing_focus {
                    if let Some(state) = self.dom.form_state(focus).cloned()
                        && let Some(outcome) = apply_edit_key(state, key_name, key.modifiers)
                    {
                        if outcome.submit {
                            if let Some(form) = forms::owning_form(&self.dom, focus) {
                                let mut produced = self.interactive_form_submit(form, None);
                                events.append(&mut produced);
                            }
                            return self.finish_key_input(events, keyup_key);
                        }
                        self.dom.set_form_state(focus, outcome.state);
                        if outcome.value_changed {
                            let (_, mut side) = self.dispatch_js_event(focus, &DomEvent::input());
                            events.append(&mut side);
                            if has_navigation(&events) {
                                return events;
                            }
                        }
                        return self.finish_key_input(events, keyup_key);
                    }
                } else if (key_name.eq_ignore_ascii_case("Enter") || key_name == " ")
                    && self.is_activatable(focus)
                {
                    let mut produced = self.activate_focused(focus, key.modifiers);
                    events.append(&mut produced);
                    return self.finish_key_input(events, keyup_key);
                }
            }
            if !editing_focus {
                self.handle_scroll_key(key_name, key.modifiers, &mut events);
            }
        }
        self.finish_key_input(events, keyup_key)
    }

    fn child_key_input(&mut self, key: KeyEvent) -> Vec<EngineToUi> {
        let frame = self.focused_frame;
        let mut events = Vec::new();
        let raw_key_name = if !key.key.is_empty() {
            key.key.as_str()
        } else {
            key.code.as_str()
        };
        let key_name = if raw_key_name.eq_ignore_ascii_case("Return") {
            "Enter"
        } else if raw_key_name.eq_ignore_ascii_case("Space")
            || raw_key_name.eq_ignore_ascii_case("Spacebar")
        {
            " "
        } else {
            raw_key_name
        };
        if key_name.eq_ignore_ascii_case("Escape") {
            let previous = self.frames.get(frame).and_then(|doc| doc.selection);
            let old_rects = self.child_selection_visual_rects(frame, previous);
            let had = self
                .frames
                .get_mut(frame)
                .is_some_and(|doc| doc.selection.take().is_some());
            if had {
                if let Some(doc) = self.frames.get_mut(frame) {
                    doc.display_list_valid = false;
                }
                self.repaint_child_selection_rects(frame, old_rects, Some(Vec::new()), &mut events);
            }
            return events;
        }
        if key_name.eq_ignore_ascii_case("Tab") {
            if let Some((target_frame, node)) = self.next_focus_target(key.modifiers.shift) {
                if target_frame == FrameId::ROOT {
                    if self.set_focus_in_frame(FrameId::ROOT, Some(node)) {
                        if self.dom.generation() != self.last_built_generation {
                            if !self.try_finish_root_focus_change(&[], &mut events) {
                                events.extend(self.finish_root_dom_mutation(
                                    Some(&[]),
                                    false,
                                    true,
                                    false,
                                ));
                            }
                        } else {
                            self.repaint_child_frame_changes(&[frame], &mut events);
                        }
                    }
                } else if self.set_focus_in_frame(target_frame, Some(node))
                    && !(self.dom.generation() != self.last_built_generation
                        && self.try_finish_root_focus_change(&[], &mut events))
                {
                    self.repaint_child_frame_changes(&[frame, target_frame], &mut events);
                }
            }
            return events;
        }
        let focus = self.frames.get(frame).and_then(|doc| doc.focused);
        let key_target = focus.unwrap_or(NodeId::ROOT);
        let mut keydown = DomEvent::keydown(key.clone());
        keydown.target = key_target;
        let (keydown_prevented, mut key_side) =
            self.dispatch_child_js_event(frame, key_target, &keydown);
        events.append(&mut key_side);
        if has_navigation(&events) {
            return events;
        }
        let editing_focus =
            focus.is_some_and(|node| self.is_text_edit_control_in_frame(frame, node));
        let primary = key.modifiers.ctrl || key.modifiers.meta;
        let is_shortcut_key = |name: &str, code: &str| {
            key_name.eq_ignore_ascii_case(name) || key.code.eq_ignore_ascii_case(code)
        };
        if keydown_prevented {
            return events;
        }
        if primary && !key.modifiers.alt {
            if is_shortcut_key("a", "KeyA") && !editing_focus {
                let selection = self
                    .frames
                    .get(frame)
                    .and_then(|doc| doc.layout.select_all_text());
                if let Some(selection) = selection {
                    let previous = self.frames.get(frame).and_then(|doc| doc.selection);
                    let old_rects = self.child_selection_visual_rects(frame, previous);
                    let new_rects = self.child_selection_visual_rects(frame, Some(selection));
                    if let Some(doc) = self.frames.get_mut(frame) {
                        doc.selection = Some(selection);
                        doc.display_list_valid = false;
                    }
                    self.repaint_child_selection_rects(frame, old_rects, new_rects, &mut events);
                    return events;
                }
            }
            if is_shortcut_key("c", "KeyC")
                && let Some(text) = self.selection_text_in_frame(frame)
            {
                events.push(EngineToUi::CopyText(text));
                return events;
            }
        }
        if let Some(focus) = focus {
            if editing_focus {
                let state = self
                    .frames
                    .get(frame)
                    .and_then(|doc| doc.dom.form_state(focus).cloned());
                if let Some(state) = state
                    && let Some(outcome) = apply_edit_key(state, key_name, key.modifiers)
                {
                    if outcome.submit {
                        let form = self
                            .frames
                            .get(frame)
                            .and_then(|doc| forms::owning_form(&doc.dom, focus));
                        if let Some(form) = form {
                            let mut produced = self.form_submit_in_frame(frame, form, None, true);
                            events.append(&mut produced);
                        }
                        return events;
                    }
                    if let Some(doc) = self.frames.get_mut(frame) {
                        doc.dom.set_form_state(focus, outcome.state);
                    }
                    self.relayout_child_frame(frame);
                    self.repaint_child_frame_changes(&[frame], &mut events);
                    return events;
                }
            } else if (key_name.eq_ignore_ascii_case("Enter") || key_name == " ")
                && self.is_activatable_in_frame(frame, focus)
            {
                let mut produced = self.perform_child_click_default(
                    frame,
                    focus,
                    MouseButton::Left,
                    key.modifiers,
                    None,
                );
                events.append(&mut produced);
                return events;
            }
        }
        if !editing_focus {
            self.handle_scroll_key(key_name, key.modifiers, &mut events);
        }
        events
    }

    /// Dispatch the `keyup` companion of a handled keydown, then repaint if
    /// the DOM changed.
    fn finish_key_input(
        &mut self,
        mut events: Vec<EngineToUi>,
        key: Option<&KeyEvent>,
    ) -> Vec<EngineToUi> {
        if let Some(key) = key
            && !has_navigation(&events)
        {
            let target = self.focused.unwrap_or(NodeId::ROOT);
            let mut keyup = DomEvent::keyup(key.clone());
            keyup.target = target;
            let (_, mut side) = self.dispatch_js_event(target, &keyup);
            events.append(&mut side);
        }
        self.finish_key_events(events)
    }

    fn finish_key_events(&mut self, mut events: Vec<EngineToUi>) -> Vec<EngineToUi> {
        if !has_navigation(&events)
            && self.dom.generation() != self.last_built_generation
            && !self.try_finish_root_focus_change(&[], &mut events)
        {
            events.extend(self.finish_root_dom_mutation(Some(&[]), false, true, false));
        }
        events
    }

    fn handle_scroll_key(
        &mut self,
        key_name: &str,
        modifiers: Modifiers,
        events: &mut Vec<EngineToUi>,
    ) -> bool {
        let frame = self.focused_frame;
        let (page_height, scroll_y, max_y) = if frame == FrameId::ROOT {
            (
                self.layout.viewport().height.max(1.0) * 0.9,
                self.scroll.y,
                self.max_scroll().y,
            )
        } else {
            let Some(doc) = self.frames.get(frame) else {
                return false;
            };
            (
                doc.layout.viewport().height.max(1.0) * 0.9,
                doc.scroll.y,
                doc.max_scroll().y,
            )
        };
        let delta = if key_name.eq_ignore_ascii_case("ArrowDown") {
            Some((0.0, 40.0))
        } else if key_name.eq_ignore_ascii_case("ArrowUp") {
            Some((0.0, -40.0))
        } else if key_name.eq_ignore_ascii_case("ArrowLeft") {
            Some((-40.0, 0.0))
        } else if key_name.eq_ignore_ascii_case("ArrowRight") {
            Some((40.0, 0.0))
        } else if key_name.eq_ignore_ascii_case("PageDown") {
            Some((0.0, page_height))
        } else if key_name.eq_ignore_ascii_case("PageUp") {
            Some((0.0, -page_height))
        } else if key_name == " " {
            Some((
                0.0,
                if modifiers.shift {
                    -page_height
                } else {
                    page_height
                },
            ))
        } else if key_name.eq_ignore_ascii_case("Home") {
            Some((0.0, -scroll_y))
        } else if key_name.eq_ignore_ascii_case("End") {
            Some((0.0, max_y - scroll_y))
        } else {
            None
        };
        let Some((dx, dy)) = delta else {
            return false;
        };
        let produced = if frame == FrameId::ROOT {
            self.scroll_root_by(dx, dy)
        } else {
            self.scroll_child_by(frame, dx, dy)
        };
        if produced.is_empty() {
            return false;
        }
        events.extend(produced);
        true
    }

    fn scroll_root_by(&mut self, delta_x: f32, delta_y: f32) -> Vec<EngineToUi> {
        let max = self.max_scroll();
        let x = (self.scroll.x + delta_x).clamp(0.0, max.x);
        let y = (self.scroll.y + delta_y).clamp(0.0, max.y);
        let next = Point::new(x, y);
        if next == self.scroll {
            return Vec::new();
        }
        self.scroll = next;
        self.update_history_scroll();
        self.notify_js_observers();
        let lazy_frames = self.check_lazy_frames_and_trim();
        if !lazy_frames.is_empty() {
            self.rebuild_display_list_for_scroll_changes(&[], &lazy_frames, false);
        }
        if self.dom.generation() != self.last_built_generation {
            for &frame in &lazy_frames {
                self.invalidate_child_display_list(frame);
            }
            return self.finish_root_dom_mutation(Some(&[]), false, true, false);
        }
        let frame = self.paint_scroll_frame();
        vec![EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        }]
    }

    fn scroll_child_by(
        &mut self,
        frame_id: FrameId,
        delta_x: f32,
        delta_y: f32,
    ) -> Vec<EngineToUi> {
        let changed = if let Some(doc) = self.frames.get_mut(frame_id) {
            let max = doc.max_scroll();
            let old = doc.scroll;
            let next = Point::new(
                (doc.scroll.x + delta_x).clamp(0.0, max.x),
                (doc.scroll.y + delta_y).clamp(0.0, max.y),
            );
            doc.scroll = next;
            next != old
        } else {
            false
        };
        if !changed {
            return Vec::new();
        }
        self.sync_current_history_frames();
        let lazy_frames = self.check_lazy_frames_and_trim();
        let mut child_frames = vec![frame_id];
        for &frame in &lazy_frames {
            if frame != FrameId::ROOT && !child_frames.contains(&frame) {
                child_frames.push(frame);
            }
        }
        self.rebuild_display_list_for_scroll_changes(&[], &child_frames, false);
        let frame = self.paint_scroll_frame();
        vec![EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        }]
    }

    pub(crate) fn text_input(&mut self, text: &str) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        if text.is_empty() {
            return events;
        }
        if self.focused_frame != FrameId::ROOT {
            let frame = self.focused_frame;
            let focus = self.frames.get(frame).and_then(|doc| doc.focused);
            let target = focus.unwrap_or(NodeId::ROOT);
            let key = synthetic_key_event(text);
            if text != " " {
                let mut keydown = DomEvent::keydown(key.clone());
                keydown.target = target;
                let (prevented, mut side) = self.dispatch_child_js_event(frame, target, &keydown);
                events.append(&mut side);
                if has_navigation(&events) || prevented {
                    return events;
                }
            }
            if let Some(focus) =
                focus.filter(|node| self.is_text_edit_control_in_frame(frame, *node))
            {
                let state = self
                    .frames
                    .get(frame)
                    .and_then(|doc| doc.dom.form_state(focus).cloned());
                if let Some(state) = state
                    && let Some(updated) = apply_text_input(state, text)
                {
                    if let Some(doc) = self.frames.get_mut(frame) {
                        doc.dom.set_form_state(focus, updated);
                    }
                    let mut side = self.dispatch_child_value_change_events(frame, focus);
                    events.append(&mut side);
                    if has_navigation(&events) {
                        return events;
                    }
                    self.relayout_child_frame(frame);
                    self.repaint_child_frame_changes(&[frame], &mut events);
                }
            }
            let mut keyup = DomEvent::keyup(key);
            keyup.target = target;
            let (_, mut side) = self.dispatch_child_js_event(frame, target, &keyup);
            events.append(&mut side);
            return events;
        }
        let focus = self.focused;
        let edit_target = focus.filter(|node| self.is_text_edit_control(*node));
        let target = focus.unwrap_or(NodeId::ROOT);
        let key = synthetic_key_event(text);
        // Printable text arrives as TextInput; synthesize the keydown/keyup
        // pair around the value change. Space is the exception because the
        // app sends KeyInput first, which already dispatched its keydown.
        if text != " " {
            let mut keydown = DomEvent::keydown(key.clone());
            keydown.target = target;
            let (_, mut side) = self.dispatch_js_event(target, &keydown);
            events.append(&mut side);
            if has_navigation(&events) {
                return events;
            }
        }
        if let Some(focus) = edit_target
            && let Some(state) = self.dom.form_state(focus).cloned()
            && let Some(updated) = apply_text_input(state, text)
        {
            self.dom.set_form_state(focus, updated);
            let (_, mut side) = self.dispatch_js_event(focus, &DomEvent::input());
            events.append(&mut side);
            if has_navigation(&events) {
                return events;
            }
        }
        let mut keyup = DomEvent::keyup(key);
        keyup.target = target;
        let (_, mut side) = self.dispatch_js_event(target, &keyup);
        events.append(&mut side);
        if has_navigation(&events) {
            return events;
        }
        self.finish_key_events(events)
    }
}

fn synthetic_key_event(text: &str) -> KeyEvent {
    let code = match text {
        " " => "Space".to_string(),
        s if s.chars().count() == 1 => match s.chars().next() {
            Some(c) if c.is_ascii_alphabetic() => format!("Key{}", c.to_ascii_uppercase()),
            Some(c) if c.is_ascii_digit() => format!("Digit{c}"),
            _ => String::new(),
        },
        _ => String::new(),
    };
    KeyEvent::new(
        code,
        text.to_string(),
        Some(text.to_string()),
        Modifiers::NONE,
    )
}

fn cursor_from_x(
    x: f32,
    zoom: f32,
    scroll_x: f32,
    rect: Option<Rect>,
    font_size: f32,
    value: &str,
) -> usize {
    let Some(rect) = rect else {
        return value.chars().count();
    };
    let content_x = x / zoom + scroll_x;
    let relative = (content_x - rect.x - 4.0).max(0.0);
    let average = (font_size * 0.6).max(1.0);
    let target = (relative / average).round() as usize;
    target.min(value.chars().count())
}

struct EditOutcome {
    state: FormControlState,
    value_changed: bool,
    submit: bool,
}

type BufferEdit = (String, usize, Option<(usize, usize)>, bool, bool);

fn apply_edit_key(
    state: FormControlState,
    key_name: &str,
    _modifiers: Modifiers,
) -> Option<EditOutcome> {
    match state {
        FormControlState::Text {
            value,
            cursor,
            selection,
            placeholder,
            input_type,
        } => {
            let (value, cursor, selection, changed, submit) =
                edit_buffer(value, cursor, selection, key_name, false)?;
            Some(EditOutcome {
                state: FormControlState::Text {
                    value,
                    cursor,
                    selection,
                    placeholder,
                    input_type,
                },
                value_changed: changed,
                submit,
            })
        }
        FormControlState::TextArea {
            value,
            cursor,
            selection,
            scroll_y,
        } => {
            let (value, cursor, selection, changed, submit) =
                edit_buffer(value, cursor, selection, key_name, true)?;
            Some(EditOutcome {
                state: FormControlState::TextArea {
                    value,
                    cursor,
                    selection,
                    scroll_y,
                },
                value_changed: changed,
                submit,
            })
        }
        _ => None,
    }
}

fn edit_buffer(
    value: String,
    cursor: usize,
    selection: Option<(usize, usize)>,
    key_name: &str,
    multiline: bool,
) -> Option<BufferEdit> {
    let mut chars: Vec<char> = value.chars().collect();
    let len = chars.len();
    let mut cursor = cursor.min(len);
    let mut selection = selection.map(|(a, b)| {
        let start = a.min(b).min(len);
        let end = a.max(b).min(len);
        (start, end)
    });
    if key_name.eq_ignore_ascii_case("Backspace") {
        let changed;
        if let Some((start, end)) = selection.take() {
            changed = end > start;
            chars.drain(start..end);
            cursor = start;
        } else if cursor > 0 {
            chars.remove(cursor - 1);
            cursor -= 1;
            changed = true;
        } else {
            changed = false;
        }
        return Some((chars.into_iter().collect(), cursor, None, changed, false));
    }
    if key_name.eq_ignore_ascii_case("Delete") {
        let changed;
        if let Some((start, end)) = selection.take() {
            changed = end > start;
            chars.drain(start..end);
            cursor = start;
        } else if cursor < len {
            chars.remove(cursor);
            changed = true;
        } else {
            changed = false;
        }
        return Some((chars.into_iter().collect(), cursor, None, changed, false));
    }
    if key_name.eq_ignore_ascii_case("ArrowLeft") {
        if let Some((start, _)) = selection.take() {
            cursor = start;
        } else {
            cursor = cursor.saturating_sub(1);
        }
        return Some((chars.into_iter().collect(), cursor, None, false, false));
    }
    if key_name.eq_ignore_ascii_case("ArrowRight") {
        if let Some((_, end)) = selection.take() {
            cursor = end;
        } else {
            cursor = (cursor + 1).min(len);
        }
        return Some((chars.into_iter().collect(), cursor, None, false, false));
    }
    if key_name.eq_ignore_ascii_case("Home") {
        return Some((chars.into_iter().collect(), 0, None, false, false));
    }
    if key_name.eq_ignore_ascii_case("End") {
        return Some((chars.into_iter().collect(), len, None, false, false));
    }
    if key_name.eq_ignore_ascii_case("Enter") {
        if !multiline {
            return Some((chars.into_iter().collect(), cursor, selection, false, true));
        }
        if let Some((start, end)) = selection.take() {
            chars.splice(start..end, ['\n']);
            cursor = start + 1;
        } else {
            chars.insert(cursor, '\n');
            cursor += 1;
        }
        return Some((chars.into_iter().collect(), cursor, None, true, false));
    }
    None
}

fn apply_text_input(state: FormControlState, text: &str) -> Option<FormControlState> {
    match state {
        FormControlState::Text {
            value,
            cursor,
            selection,
            placeholder,
            input_type,
        } => {
            let sanitized: String = text
                .chars()
                .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                .collect();
            let mut chars: Vec<char> = value.chars().collect();
            let len = chars.len();
            let mut cursor = cursor.min(len);
            if let Some((a, b)) = selection {
                let start = a.min(b).min(len);
                let end = a.max(b).min(len);
                chars.drain(start..end);
                cursor = start;
            }
            let inserted: Vec<char> = sanitized.chars().collect();
            let count = inserted.len();
            chars.splice(cursor..cursor, inserted);
            cursor += count;
            Some(FormControlState::Text {
                value: chars.into_iter().collect(),
                cursor,
                selection: None,
                placeholder,
                input_type,
            })
        }
        FormControlState::TextArea {
            value,
            cursor,
            selection,
            scroll_y,
        } => {
            let mut chars: Vec<char> = value.chars().collect();
            let len = chars.len();
            let mut cursor = cursor.min(len);
            if let Some((a, b)) = selection {
                let start = a.min(b).min(len);
                let end = a.max(b).min(len);
                chars.drain(start..end);
                cursor = start;
            }
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            let inserted: Vec<char> = normalized.chars().collect();
            let count = inserted.len();
            chars.splice(cursor..cursor, inserted);
            cursor += count;
            Some(FormControlState::TextArea {
                value: chars.into_iter().collect(),
                cursor,
                selection: None,
                scroll_y,
            })
        }
        _ => None,
    }
}
