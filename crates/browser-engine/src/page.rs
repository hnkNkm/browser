//! Per-tab page engine state, layout/paint helpers and accessors.
//!
//! [`PageEngine`] is **not `Send`**: it owns a `Box<dyn JsEngine>` whose
//! QuickJS backend is single-threaded. Each tab lives on its own worker thread
//! ([`crate::TabWorker`]) or on the caller's thread (headless helpers/tests).

use std::sync::{Arc, Mutex};

use browser_common::{
    Color, CursorIcon, MemoryUsage, NodeId, Point, RenderedFrame, SecurityState, Size, TabId,
    TabMemoryStats, Url,
};
use browser_css::{MediaContext, Origin, StyleTree};
use browser_dom::{DomTree, NodeFlags};
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, Rasterizer, TextStyle,
};
use browser_js::JsEngine;
use browser_layout::{FindHighlight, FindMatch, LayoutContext, LayoutTree};
use browser_net::{CspPolicy, NetClient};
use browser_storage::Storage;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::config::EngineConfig;
use crate::forms;
use crate::js_host::NavRequest;
use crate::util::about_blank_url;

/// Height of one row in the native `<select>` dropdown overlay (unzoomed CSS
/// pixels). Option rows start at the select's bottom edge.
pub const SELECT_OPTION_HEIGHT: f32 = 24.0;

/// Internal mode of a document load.
#[derive(Debug, Clone)]
pub(crate) enum LoadMode {
    /// Normal navigation that pushes a new session history entry.
    Normal,
    /// Reload: keep the history stack/index.
    Reload,
    /// Back/forward navigation to `index`, restoring `scroll`.
    History { index: usize, scroll: Point },
    /// Snapshot restoration (history/scroll/zoom applied afterwards).
    Restore,
}

/// POST payload attached to a document navigation.
#[derive(Debug, Clone)]
pub(crate) struct PostRequest {
    pub body: Vec<u8>,
    pub content_type: String,
}

/// Per-tab page lifecycle orchestrator.
pub struct PageEngine {
    pub(crate) tab_id: TabId,
    pub(crate) cfg: EngineConfig,
    pub(crate) net: NetClient,
    pub(crate) storage: Option<Arc<Mutex<Storage>>>,
    pub(crate) rasterizer: Rasterizer,

    // Document state
    pub(crate) url: Url,
    pub(crate) base_url: Url,
    pub(crate) has_base_element: bool,
    pub(crate) title: String,
    pub(crate) favicon_png: Option<Vec<u8>>,
    pub(crate) security: SecurityState,
    pub(crate) dom: DomTree,
    pub(crate) styles: StyleTree,
    pub(crate) layout: LayoutTree,
    pub(crate) display_list: DisplayList,
    pub(crate) display_list_valid: bool,
    pub(crate) images: FxHashMap<NodeId, (browser_common::ImageId, Size)>,
    pub(crate) next_image_id: u64,
    pub(crate) csp: Option<CspPolicy>,
    pub(crate) external_css: Vec<(String, Origin)>,
    pub(crate) blocker_css: String,
    pub(crate) blocked_count: u32,
    pub(crate) last_emitted_blocked: u32,

    // Viewport / presentation
    pub(crate) viewport: Size,
    pub(crate) scale_factor: f32,
    pub(crate) zoom: f32,
    pub(crate) scroll: Point,
    pub(crate) visible: bool,
    pub(crate) last_frame: Option<RenderedFrame>,

    // Navigation / history
    pub(crate) loading: bool,
    pub(crate) cancellation: Option<browser_net::CancellationToken>,
    pub(crate) history: Vec<browser_common::SessionHistoryEntry>,
    pub(crate) history_index: usize,

    // Interaction
    pub(crate) hover_chain: Vec<NodeId>,
    pub(crate) hover_url: Option<Url>,
    pub(crate) cursor: CursorIcon,
    pub(crate) focused: Option<NodeId>,
    pub(crate) pressed: Option<NodeId>,
    pub(crate) swallow_pointer_up: bool,

    // Find in page
    pub(crate) find_query: String,
    pub(crate) find_case_sensitive: bool,
    pub(crate) find_matches: Vec<FindMatch>,
    pub(crate) find_current: Option<usize>,

    // JavaScript
    pub(crate) js: Option<Box<dyn JsEngine>>,
    pub(crate) js_enabled: bool,
    pub(crate) js_disabled_for_load: bool,
    pub(crate) last_built_generation: u64,
    pub(crate) timer_origin: Option<u64>,
    pub(crate) local_storage: FxHashMap<String, FxHashMap<String, String>>,
    pub(crate) pending_js_nav: Vec<NavRequest>,
    pub(crate) pending_js_title: Option<String>,

    // Site policy overrides (in-memory, mirrored to storage when available)
    pub(crate) site_blocker: FxHashMap<String, bool>,
    pub(crate) site_js: FxHashMap<String, bool>,
    pub(crate) applied_blocker: FxHashSet<String>,

    // Lifecycle
    pub(crate) pending_events: Vec<browser_common::EngineToUi>,
    pub(crate) suspended: bool,
}

impl PageEngine {
    /// Create a tab engine in the `about:blank` state. No navigation is
    /// started automatically; call [`PageEngine::navigate`] or send
    /// [`browser_common::UiToEngine::Navigate`].
    pub fn new(
        tab_id: TabId,
        cfg: EngineConfig,
        net: NetClient,
        storage: Option<Arc<Mutex<Storage>>>,
    ) -> Self {
        let scale_factor = if cfg.scale_factor.is_finite() && cfg.scale_factor > 0.0 {
            cfg.scale_factor.clamp(0.25, 8.0)
        } else {
            1.0
        };
        let viewport = sanitize_viewport(cfg.viewport);
        let zoom = sanitize_zoom(cfg.zoom);
        let mut rasterizer = Rasterizer::with_limits(cfg.image_cache_bytes, cfg.glyph_cache_bytes);
        let blank = about_blank_url();
        let dom = DomTree::new();
        let media = MediaContext {
            viewport_width: (viewport.width / zoom).max(1.0),
            viewport_height: (viewport.height / zoom).max(1.0),
            prefers_dark: cfg.prefers_dark,
            prefers_reduced_motion: false,
        };
        let styles = browser_css::compute_styles(&dom, &[], &media);
        let layout = LayoutTree::layout(
            &dom,
            &styles,
            &LayoutContext {
                viewport,
                zoom,
                media,
            },
            rasterizer.text_engine_mut(),
            &browser_layout::NoImages,
        );
        let mut engine = Self {
            tab_id,
            cfg,
            net,
            storage,
            rasterizer,
            url: blank.clone(),
            base_url: blank,
            has_base_element: false,
            title: String::new(),
            favicon_png: None,
            security: SecurityState::Internal,
            dom,
            styles,
            layout,
            display_list: DisplayList::new(),
            display_list_valid: false,
            images: FxHashMap::default(),
            next_image_id: 1,
            csp: None,
            external_css: Vec::new(),
            blocker_css: String::new(),
            blocked_count: 0,
            last_emitted_blocked: 0,
            viewport,
            scale_factor,
            zoom,
            scroll: Point::ZERO,
            visible: true,
            last_frame: None,
            loading: false,
            cancellation: None,
            history: Vec::new(),
            history_index: 0,
            hover_chain: Vec::new(),
            hover_url: None,
            cursor: CursorIcon::Default,
            focused: None,
            pressed: None,
            swallow_pointer_up: false,
            find_query: String::new(),
            find_case_sensitive: false,
            find_matches: Vec::new(),
            find_current: None,
            js: None,
            js_enabled: false,
            js_disabled_for_load: false,
            last_built_generation: 0,
            timer_origin: None,
            local_storage: FxHashMap::default(),
            pending_js_nav: Vec::new(),
            pending_js_title: None,
            site_blocker: FxHashMap::default(),
            site_js: FxHashMap::default(),
            applied_blocker: FxHashSet::default(),
            pending_events: Vec::new(),
            suspended: false,
        };
        engine.last_built_generation = engine.dom.generation();
        engine.rebuild_styles();
        engine.rebuild_layout();
        engine.rebuild_display_list();
        engine
    }

    /// Tab identifier.
    pub fn tab_id(&self) -> TabId {
        self.tab_id
    }

    /// Current document URL.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Current document base URL (first `<base href>`, or document URL).
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Current document title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Transport security classification of the current document.
    pub fn security(&self) -> SecurityState {
        self.security
    }

    /// Logical viewport size in pixels.
    pub fn viewport(&self) -> Size {
        self.viewport
    }

    /// Device scale factor.
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Current page zoom factor.
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Current scroll offset in unzoomed content CSS pixels.
    pub fn scroll(&self) -> Point {
        self.scroll
    }

    /// Laid-out content size in unzoomed CSS pixels.
    pub fn content_size(&self) -> Size {
        self.layout.content_size()
    }

    /// Current layout tree.
    pub fn layout(&self) -> &LayoutTree {
        &self.layout
    }

    /// Current DOM tree.
    pub fn dom(&self) -> &DomTree {
        &self.dom
    }

    /// Current computed style tree.
    pub fn styles(&self) -> &StyleTree {
        &self.styles
    }

    /// Current display list (empty after `TrimMemory(Cold)` until the next
    /// paint rebuilds it).
    pub fn display_list(&self) -> &DisplayList {
        &self.display_list
    }

    /// Number of resources blocked on the current page.
    pub fn blocked_count(&self) -> u32 {
        self.blocked_count
    }

    /// Whether a document load is in progress.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Last rendered frame, if any.
    pub fn last_frame(&self) -> Option<&RenderedFrame> {
        self.last_frame.as_ref()
    }

    /// Whether scripts are allowed (and not disabled by a watchdog) for the
    /// current document.
    pub fn js_enabled_for_current(&self) -> bool {
        self.js_enabled && !self.js_disabled_for_load
    }

    /// Serialized HTML of the current DOM (`--dump-dom`).
    pub fn dump_dom(&self) -> String {
        self.dom.to_html()
    }

    /// JSON dump of the layout tree (`--dump-layout`).
    pub fn dump_layout(&self) -> String {
        self.layout.dump_json()
    }

    /// PNG-encode the current viewport (re-renders the current display list).
    pub fn render_png(&mut self) -> Result<Vec<u8>, String> {
        self.ensure_display_list();
        let scroll = Point::new(self.scroll.x * self.zoom, self.scroll.y * self.zoom);
        self.rasterizer
            .render_to_png(
                &self.display_list,
                self.viewport,
                scroll,
                self.scale_factor,
                self.clear_color(),
            )
            .map_err(|error| error.to_string())
    }

    /// Per-tab memory breakdown.
    pub fn memory_stats(&self) -> TabMemoryStats {
        let dom_bytes = self.dom.estimated_bytes();
        let style_bytes = self.styles.estimated_bytes();
        let layout_bytes = MemoryUsage::estimated_bytes(&self.layout);
        let display_list_bytes = self.display_list.estimated_bytes();
        let image_bytes = self.rasterizer.stats().image_cache_bytes;
        let js_bytes = self
            .js
            .as_ref()
            .map_or(0, |engine| engine.memory_usage_bytes());
        let frame_bytes = self
            .last_frame
            .as_ref()
            .map_or(0, MemoryUsage::estimated_bytes);
        let css_bytes: usize = self
            .external_css
            .iter()
            .map(|(css, _)| css.len())
            .sum::<usize>()
            .saturating_add(self.blocker_css.len());
        let local_storage_bytes: usize = self
            .local_storage
            .values()
            .flat_map(|map| map.iter())
            .map(|(key, value)| key.len() + value.len() + 48)
            .sum();
        let other_bytes = frame_bytes
            .saturating_add(css_bytes)
            .saturating_add(local_storage_bytes)
            .saturating_add(self.rasterizer.stats().glyph_cache_bytes);
        TabMemoryStats {
            dom_bytes,
            style_bytes,
            layout_bytes,
            display_list_bytes,
            image_bytes,
            js_bytes,
            other_bytes,
        }
    }

    /// Take events buffered by helpers that cannot return a vector
    /// (`set_host_js_enabled` / `set_host_blocker_enabled`). `handle_command`
    /// and `tick` drain this automatically.
    pub fn take_pending_events(&mut self) -> Vec<browser_common::EngineToUi> {
        std::mem::take(&mut self.pending_events)
    }

    // ------------------------------------------------------------------
    // Rendering helpers
    // ------------------------------------------------------------------

    pub(crate) fn clear_color(&self) -> Color {
        if self.cfg.prefers_dark {
            Color::hex(0x121212)
        } else {
            Color::WHITE
        }
    }

    pub(crate) fn media_context(&self) -> MediaContext {
        MediaContext {
            viewport_width: (self.viewport.width / self.zoom).max(1.0),
            viewport_height: (self.viewport.height / self.zoom).max(1.0),
            prefers_dark: self.cfg.prefers_dark,
            prefers_reduced_motion: false,
        }
    }

    pub(crate) fn max_scroll(&self) -> Point {
        let vp = self.layout.viewport();
        let content = self.layout.content_size();
        Point::new(
            (content.width - vp.width).max(0.0),
            (content.height - vp.height).max(0.0),
        )
    }

    pub(crate) fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        let x = if self.scroll.x.is_finite() {
            self.scroll.x
        } else {
            0.0
        };
        let y = if self.scroll.y.is_finite() {
            self.scroll.y
        } else {
            0.0
        };
        self.scroll = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
        self.update_history_scroll();
    }

    pub(crate) fn update_history_scroll(&mut self) {
        if !self.history.is_empty() {
            if let Some(entry) = self.history.get_mut(self.history_index) {
                entry.scroll_x = self.scroll.x;
                entry.scroll_y = self.scroll.y;
            }
        }
    }

    pub(crate) fn rebuild_styles(&mut self) {
        let media = self.media_context();
        let sheets = browser_css::build_document_stylesheets(
            &self.dom,
            &self.external_css,
            &self.blocker_css,
            &media,
        );
        self.styles = browser_css::compute_styles(&self.dom, &sheets, &media);
    }

    pub(crate) fn rebuild_layout(&mut self) {
        self.clamp_scroll();
        let ctx = LayoutContext {
            viewport: self.viewport,
            zoom: self.zoom,
            media: self.media_context(),
        };
        let layout = {
            let images = &self.images;
            LayoutTree::layout(
                &self.dom,
                &self.styles,
                &ctx,
                self.rasterizer.text_engine_mut(),
                &|node| images.get(&node).copied(),
            )
        };
        self.layout = layout;
        self.clamp_scroll();
        self.refresh_find_matches();
        self.display_list_valid = false;
        self.last_built_generation = self.dom.generation();
    }

    pub(crate) fn refresh_find_matches(&mut self) {
        if self.find_query.is_empty() {
            self.find_matches.clear();
            self.find_current = None;
            return;
        }
        self.find_matches = self
            .layout
            .find_matches(&self.find_query, self.find_case_sensitive);
        if self.find_matches.is_empty() {
            self.find_current = None;
        } else {
            let index = self
                .find_current
                .unwrap_or(0)
                .min(self.find_matches.len().saturating_sub(1));
            self.find_current = Some(index);
        }
    }

    pub(crate) fn find_highlight(&self) -> Option<FindHighlight> {
        if self.find_matches.is_empty() {
            return None;
        }
        Some(FindHighlight {
            matches: self.find_matches.clone(),
            current: self.find_current,
        })
    }

    pub(crate) fn open_select(&self) -> Option<NodeId> {
        for node in forms::form_controls_in_order(&self.dom) {
            if self
                .dom
                .tag_name(node)
                .is_some_and(|t| t.eq_ignore_ascii_case("select"))
                && matches!(
                    self.dom.form_state(node),
                    Some(browser_dom::FormControlState::Select { is_open: true, .. })
                )
            {
                return Some(node);
            }
        }
        None
    }

    pub(crate) fn select_option_rects(&self, select: NodeId) -> Vec<(usize, browser_common::Rect)> {
        let Some(rect) = self.layout.node_rect(select) else {
            return Vec::new();
        };
        let count = match self.dom.form_state(select) {
            Some(browser_dom::FormControlState::Select { options, .. }) => options.len(),
            _ => 0,
        };
        let width = rect.width.max(120.0);
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let y = rect.bottom() + index as f32 * SELECT_OPTION_HEIGHT;
            out.push((
                index,
                browser_common::Rect::new(rect.x, y, width, SELECT_OPTION_HEIGHT),
            ));
        }
        out
    }

    pub(crate) fn append_select_overlay(&self, list: &mut DisplayList) {
        let Some(select) = self.open_select() else {
            return;
        };
        let rows = self.select_option_rects(select);
        if rows.is_empty() {
            return;
        }
        let Some(options) = self.dom.form_state(select).and_then(|state| match state {
            browser_dom::FormControlState::Select {
                selected_index,
                options,
                ..
            } => Some((*selected_index, options.clone())),
            _ => None,
        }) else {
            return;
        };
        let (selected_index, options) = options;
        let zoom = self.zoom;
        if (zoom - 1.0).abs() > f32::EPSILON {
            list.push(DisplayItem::PushTransform {
                matrix: browser_common::Affine2D::scale(zoom, zoom),
            });
        }
        let min_x = rows.iter().map(|(_, r)| r.x).fold(f32::INFINITY, f32::min);
        let min_y = rows.iter().map(|(_, r)| r.y).fold(f32::INFINITY, f32::min);
        let max_x = rows
            .iter()
            .map(|(_, r)| r.right())
            .fold(f32::NEG_INFINITY, f32::max);
        let max_y = rows
            .iter()
            .map(|(_, r)| r.bottom())
            .fold(f32::NEG_INFINITY, f32::max);
        if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
            list.push(DisplayItem::FillRect {
                rect: browser_common::Rect::new(
                    min_x - 1.0,
                    min_y - 1.0,
                    (max_x - min_x) + 2.0,
                    (max_y - min_y) + 2.0,
                ),
                color: Color::rgb(150, 150, 150),
                border_radius: browser_common::BorderRadii::ZERO,
            });
            list.push(DisplayItem::StrokeBorder {
                rect: browser_common::Rect::new(
                    min_x - 1.0,
                    min_y - 1.0,
                    (max_x - min_x) + 2.0,
                    (max_y - min_y) + 2.0,
                ),
                widths: browser_common::EdgeSizes::uniform(1.0),
                colors: BorderColors::uniform(Color::rgb(120, 120, 120)),
                styles: BorderStyles::uniform(BorderLineStyle::Solid),
                radii: browser_common::BorderRadii::ZERO,
            });
        }
        for (index, rect) in rows {
            let selected = index == selected_index;
            list.push(DisplayItem::FillRect {
                rect,
                color: if selected {
                    Color::rgb(208, 228, 255)
                } else {
                    Color::WHITE
                },
                border_radius: browser_common::BorderRadii::ZERO,
            });
            let label = options
                .get(index)
                .map(|option| {
                    if option.label.is_empty() {
                        option.value.clone()
                    } else {
                        option.label.clone()
                    }
                })
                .unwrap_or_default();
            let style = TextStyle {
                font_size: 14.0,
                color: Color::BLACK,
                ..TextStyle::default()
            };
            list.push(DisplayItem::DrawText {
                origin: Point::new(rect.x + 4.0, rect.y + 17.0),
                text: label,
                style,
            });
        }
        if (zoom - 1.0).abs() > f32::EPSILON {
            list.push(DisplayItem::PopTransform);
        }
    }

    pub(crate) fn rebuild_display_list(&mut self) {
        let highlight = self.find_highlight();
        let mut list = self
            .layout
            .build_display_list(&self.dom, &self.styles, highlight.as_ref());
        self.append_select_overlay(&mut list);
        self.display_list = list;
        self.display_list_valid = true;
    }

    pub(crate) fn ensure_display_list(&mut self) {
        if !self.display_list_valid {
            self.rebuild_display_list();
        }
    }

    pub(crate) fn paint_frame(&mut self) -> RenderedFrame {
        self.ensure_display_list();
        let scroll = Point::new(self.scroll.x * self.zoom, self.scroll.y * self.zoom);
        let frame = self.rasterizer.render(
            &self.display_list,
            self.viewport,
            scroll,
            self.scale_factor,
            self.clear_color(),
        );
        self.last_frame = Some(frame.clone());
        frame
    }

    pub(crate) fn relayout_and_paint(&mut self) -> RenderedFrame {
        forms::ensure_form_states(&mut self.dom);
        self.rebuild_styles();
        self.rebuild_layout();
        self.rebuild_display_list();
        self.paint_frame()
    }

    pub(crate) fn memory_event(&self) -> browser_common::EngineToUi {
        browser_common::EngineToUi::MemoryReport {
            tab_id: self.tab_id,
            stats: self.memory_stats(),
        }
    }

    pub(crate) fn blocked_event_if_changed(
        &mut self,
        events: &mut Vec<browser_common::EngineToUi>,
    ) {
        if self.last_emitted_blocked != self.blocked_count {
            self.last_emitted_blocked = self.blocked_count;
            events.push(browser_common::EngineToUi::BlockedCountChanged {
                tab_id: self.tab_id,
                count: self.blocked_count,
            });
        }
    }

    pub(crate) fn set_hover_flags(&mut self, chain: &[NodeId]) -> bool {
        let mut changed = false;
        for id in &self.hover_chain {
            if !chain.contains(id) {
                if let Some(node) = self.dom.node_mut(*id) {
                    if node.flags.contains(NodeFlags::IS_HOVERED) {
                        node.flags.set_hovered(false);
                        changed = true;
                    }
                }
            }
        }
        for id in chain {
            if !self.hover_chain.contains(id) {
                if let Some(node) = self.dom.node_mut(*id) {
                    if !node.flags.contains(NodeFlags::IS_HOVERED) {
                        node.flags.set_hovered(true);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.dom.bump_generation();
        }
        self.hover_chain = chain.to_vec();
        changed
    }

    pub(crate) fn set_focused_node(&mut self, target: Option<NodeId>) -> bool {
        let previous = self.focused;
        if previous == target {
            return false;
        }
        if let Some(old) = previous {
            if let Some(node) = self.dom.node_mut(old) {
                node.flags.set_focused(false);
            }
        }
        if let Some(new) = target {
            if let Some(node) = self.dom.node_mut(new) {
                node.flags.set_focused(true);
            }
        }
        self.focused = target;
        self.dom.bump_generation();
        true
    }

    pub(crate) fn current_host(&self) -> String {
        crate::util::normalize_host(self.url.host_str().unwrap_or(""))
    }

    pub(crate) fn persist_site_blocker(&self, host: &str, override_value: Option<bool>) {
        if let Some(storage) = &self.storage {
            let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Err(error) = guard.set_blocker_enabled(host, override_value) {
                tracing::warn!(%error, host, "failed to persist blocker site setting");
            }
        }
    }

    pub(crate) fn persist_site_js(&self, host: &str, override_value: Option<bool>) {
        if let Some(storage) = &self.storage {
            let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Err(error) = guard.set_js_enabled(host, override_value) {
                tracing::warn!(%error, host, "failed to persist JS site setting");
            }
        }
    }

    pub(crate) fn record_visit(&self, url: &Url, title: &str) {
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        if let Some(storage) = &self.storage {
            let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Err(error) = guard.record_visit(url.as_str(), title) {
                tracing::warn!(%error, "failed to record history visit");
            }
        }
    }
}

pub(crate) fn sanitize_viewport(viewport: Size) -> Size {
    let width = if viewport.width.is_finite() && viewport.width >= 1.0 {
        viewport.width.min(16_384.0)
    } else {
        crate::config::DEFAULT_VIEWPORT.width
    };
    let height = if viewport.height.is_finite() && viewport.height >= 1.0 {
        viewport.height.min(16_384.0)
    } else {
        crate::config::DEFAULT_VIEWPORT.height
    };
    Size::new(width, height)
}

pub(crate) fn sanitize_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom.clamp(0.25, 5.0)
    } else {
        1.0
    }
}
