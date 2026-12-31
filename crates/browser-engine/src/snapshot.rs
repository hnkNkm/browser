//! Tab suspend snapshot capture, restoration and heavy-state release.

use browser_common::{EngineToUi, FrameId, Point, SessionHistoryEntry, TabSnapshot};
use browser_css::MediaContext;
use browser_dom::DomTree;
use browser_layout::{LayoutContext, LayoutTree, NoImages};

use crate::forms;
use crate::page::{LoadMode, PageEngine, sanitize_zoom};
use crate::util::unix_now_ms;

impl PageEngine {
    /// Capture a lightweight, serializable snapshot of the tab.
    pub fn snapshot(&self) -> TabSnapshot {
        let history_index = if self.history.is_empty() {
            0
        } else {
            self.history_index.min(self.history.len() - 1)
        };
        let current_frames = self.frames.history_entries();
        let inner_scroll = crate::page::inner_scroll_entries(&self.inner_scroll);
        let mut history_stack = self.history.clone();
        if let Some(entry) = history_stack.get_mut(history_index) {
            entry.frames = current_frames.clone();
            entry.inner_scroll = inner_scroll.clone();
        }
        TabSnapshot {
            tab_id: self.tab_id,
            url: self.url.clone(),
            title: self.title.clone(),
            favicon_png: self.favicon_png.clone(),
            scroll_x: self.scroll.x,
            scroll_y: self.scroll.y,
            zoom: self.zoom,
            history_stack,
            history_index,
            frames: current_frames,
            inner_scroll,
            form_drafts: forms::collect_form_drafts(&self.dom),
            suspended_at: unix_now_ms(),
        }
    }

    /// Rehydrate the tab from `snapshot`: reload the URL, restore zoom, scroll,
    /// history stack and non-password form drafts, then repaint.
    pub fn restore_from_snapshot(&mut self, snapshot: &TabSnapshot) -> Vec<EngineToUi> {
        self.zoom = sanitize_zoom(snapshot.zoom);
        let mut events =
            self.navigate_internal(snapshot.url.clone(), None, false, None, LoadMode::Restore);
        let load_failed = events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFailed { .. }));

        if !snapshot.title.is_empty() && (load_failed || self.title != snapshot.title) {
            self.title = snapshot.title.clone();
            if !self.history.is_empty() {
                // History is replaced below; emit the title for the UI.
            }
            events.push(EngineToUi::TitleChanged {
                tab_id: self.tab_id,
                title: self.title.clone(),
            });
        }

        self.history = snapshot.history_stack.clone();
        if self.history.is_empty() {
            self.history.push(
                SessionHistoryEntry::new(self.url.clone(), self.title.clone(), 0.0, 0.0)
                    .with_frames(self.frames.history_entries()),
            );
        }
        self.history_index = snapshot
            .history_index
            .min(self.history.len().saturating_sub(1));
        let max_document_id = self
            .history
            .iter()
            .map(|entry| entry.document_id)
            .max()
            .unwrap_or(0);
        self.next_document_id = max_document_id.saturating_add(1).max(1);
        let restored_document_id = self.allocate_document_id();
        if let Some(entry) = self.history.get_mut(self.history_index) {
            entry.document_id = restored_document_id;
        }

        self.zoom = sanitize_zoom(snapshot.zoom);
        let old_scroll = self.scroll;
        self.scroll = Point::new(snapshot.scroll_x, snapshot.scroll_y);
        forms::apply_form_drafts(&mut self.dom, &snapshot.form_drafts);
        forms::ensure_form_states(&mut self.dom);
        self.rebuild_styles();
        self.rebuild_layout();
        if self.scroll != old_scroll {
            self.queue_page_scroll_event(FrameId::ROOT);
        }
        self.inner_scroll =
            crate::page::restore_inner_scroll(&self.dom, &mut self.layout, &snapshot.inner_scroll);
        self.restore_frame_history(&snapshot.frames);
        self.sync_current_history_frames();
        let mut frame_messages = self.deliver_pending_frame_messages();
        events.append(&mut frame_messages);
        let mut frame_navs = self.process_pending_frame_navs();
        events.append(&mut frame_navs);
        self.process_pending_frame_focus();
        if self.dom.generation() != self.last_built_generation {
            forms::ensure_form_states(&mut self.dom);
            self.rebuild_styles();
            self.rebuild_layout();
        }
        self.rebuild_display_list();
        let frame = self.paint_frame();
        self.last_built_generation = self.dom.generation();
        self.suspended = false;

        events.push(EngineToUi::HistoryStateChanged {
            tab_id: self.tab_id,
            can_go_back: self.history_index > 0,
            can_go_forward: self.history_index + 1 < self.history.len(),
        });
        events.push(self.memory_event());
        events.push(EngineToUi::FrameReady {
            tab_id: self.tab_id,
            frame,
        });
        self.flush_scroll_events(&mut events);
        events
    }

    /// Release heavy document state after a suspend snapshot has been taken.
    pub(crate) fn clear_for_suspend(&mut self) {
        if let Some(token) = self.take_cancellation() {
            token.cancel();
        }
        self.js = None;
        self.js_enabled = false;
        self.current_script = None;
        self.selection = None;
        self.selection_drag = false;
        self.scrollbar_drag = None;
        self.scrollbar_hits_cache = None;
        self.loading_history_state = None;
        self.loading = false;
        self.suspended = true;
        self.frames.clear();
        self.pending_frame_messages.clear();
        self.pending_frame_navs.clear();
        self.pending_frame_focus.clear();
        self.child_js_init_guard = false;
        self.child_js_init_depth = 0;
        self.focused_frame = browser_common::FrameId::ROOT;
        self.hover_frame = browser_common::FrameId::ROOT;
        self.selection_frame = browser_common::FrameId::ROOT;
        self.pointer_target = None;
        self.pressed_target = None;
        self.pending_file_input_frame = browser_common::FrameId::ROOT;
        self.user_activated = false;
        self.dom = DomTree::new();
        self.external_css.clear();
        self.adopted_stylesheets.clear();
        self.document_font_faces.clear();
        self.blocker_css.clear();
        self.csp = None;
        self.images.clear();
        self.image_states.clear();
        self.media_reset_document();
        self.clear_streams();
        self.url_images.clear();
        self.failed_background_urls.clear();
        self.next_image_id = 1;
        self.favicon_png = None;
        self.display_list = browser_gfx::DisplayList::new();
        self.display_list_valid = false;
        self.last_frame = None;
        self.hover_chain.clear();
        self.hover_url = None;
        self.cursor = browser_common::CursorIcon::Default;
        self.focused = None;
        self.pressed = None;
        self.find_query.clear();
        self.find_case_sensitive = false;
        self.find_matches.clear();
        self.find_match_frames.clear();
        self.find_current = None;
        self.scroll = Point::ZERO;
        self.inner_scroll.clear();
        self.pending_inner_scroll_events.clear();
        self.pending_page_scroll_events.clear();

        let media = MediaContext {
            viewport_width: (self.viewport.width / self.zoom).max(1.0),
            viewport_height: (self.viewport.height / self.zoom).max(1.0),
            prefers_dark: self.cfg.prefers_dark,
            prefers_reduced_motion: false,
        };
        self.styles = browser_css::compute_styles(&self.dom, &[], &media);
        self.layout = LayoutTree::layout(
            &self.dom,
            &self.styles,
            &LayoutContext {
                viewport: self.viewport,
                zoom: self.zoom,
                media,
            },
            self.rasterizer.text_engine_mut(),
            &NoImages,
        );
        self.rasterizer.trim_memory();
        self.frame_pool.clear();
        self.last_built_generation = self.dom.generation();
    }
}
