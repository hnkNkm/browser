//! Per-tab page engine state, layout/paint helpers and accessors.
//!
//! [`PageEngine`] is **not `Send`**: it owns a `Box<dyn JsEngine>` whose
//! QuickJS backend is single-threaded. Each tab lives on its own worker thread
//! ([`crate::TabWorker`]) or on the caller's thread (headless helpers/tests).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use browser_common::{
    Color, CursorIcon, MemoryUsage, NodeId, Point, RenderedFrame, SecurityState, Size, TabId,
    TabMemoryStats, Url,
};
use browser_css::{MediaContext, Origin, StyleTree};
use browser_dom::{DomTree, NodeFlags};
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, MAX_FRAME_DIMENSION,
    MAX_FRAME_PIXELS, Rasterizer, TextStyle,
};
use browser_js::JsEngine;
use browser_layout::{FindHighlight, FindMatch, LayoutContext, LayoutTree};
use browser_net::{CancellationToken, CspPolicy, NetClient};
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

/// Physical pixel width of one content-anchored scroll tile.
const SCROLL_TILE_WIDTH: u32 = 256;
/// Physical pixel height of one content-anchored scroll tile.
const SCROLL_TILE_HEIGHT: u32 = 128;
/// Bytes retained by one fully cached scroll tile.
const SCROLL_TILE_BYTES: usize = (SCROLL_TILE_WIDTH as usize) * (SCROLL_TILE_HEIGHT as usize) * 4;
/// Upper bound for retained scroll tile pixels (32 MiB).
const SCROLL_TILE_CACHE_BUDGET: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct TileCacheKey {
    generation: u64,
    viewport_width: u32,
    viewport_height: u32,
    scale_bits: u32,
    zoom_bits: u32,
}

struct TileEntry {
    frame: RenderedFrame,
    generation: u64,
}

/// Content-anchored physical-pixel tile cache used for incremental scroll
/// frames. Tiles are rendered with translation `-tile_origin`, so a frame at
/// any integer physical scroll translation can be assembled by copying tiles
/// without re-rasterizing visible content.
#[derive(Default)]
pub(crate) struct ScrollTileCache {
    key: Option<TileCacheKey>,
    tiles: FxHashMap<(i32, i32), TileEntry>,
    order: VecDeque<((i32, i32), u64)>,
    next_generation: u64,
    bytes: usize,
}

impl ScrollTileCache {
    pub(crate) fn reset(&mut self) {
        self.tiles.clear();
        self.order.clear();
        self.bytes = 0;
        self.key = None;
    }

    fn prepare(&mut self, key: TileCacheKey) {
        if self.key != Some(key) {
            self.reset();
            self.key = Some(key);
        }
    }

    fn touch(&mut self, coord: (i32, i32)) -> bool {
        if !self.tiles.contains_key(&coord) {
            return false;
        }
        self.compact_order_if_needed();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let Some(entry) = self.tiles.get_mut(&coord) else {
            return false;
        };
        entry.generation = generation;
        self.order.push_back((coord, generation));
        true
    }

    fn peek(&self, coord: (i32, i32)) -> Option<&RenderedFrame> {
        self.tiles.get(&coord).map(|entry| &entry.frame)
    }

    fn insert(&mut self, coord: (i32, i32), frame: RenderedFrame) {
        let bytes = frame.byte_len();
        if bytes == 0 || bytes > SCROLL_TILE_CACHE_BUDGET {
            return;
        }
        if let Some(old) = self.tiles.remove(&coord) {
            self.bytes = self.bytes.saturating_sub(old.frame.byte_len());
        }
        self.evict_until(SCROLL_TILE_CACHE_BUDGET.saturating_sub(bytes));
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.bytes = self.bytes.saturating_add(bytes);
        self.tiles.insert(coord, TileEntry { frame, generation });
        self.order.push_back((coord, generation));
        self.compact_order_if_needed();
    }

    fn evict_until(&mut self, target_bytes: usize) {
        while self.bytes > target_bytes {
            let Some((coord, generation)) = self.order.pop_front() else {
                break;
            };
            if self
                .tiles
                .get(&coord)
                .is_some_and(|entry| entry.generation == generation)
            {
                if let Some(removed) = self.tiles.remove(&coord) {
                    self.bytes = self.bytes.saturating_sub(removed.frame.byte_len());
                }
            }
        }
    }

    fn compact_order_if_needed(&mut self) {
        let limit = self.tiles.len().saturating_mul(4).saturating_add(64);
        if self.order.len() <= limit {
            return;
        }
        let mut live: Vec<((i32, i32), u64)> = self
            .tiles
            .iter()
            .map(|(coord, entry)| (*coord, entry.generation))
            .collect();
        live.sort_unstable_by_key(|&(_, generation)| generation);
        self.order.clear();
        self.order.extend(live);
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.bytes)
            .saturating_add(
                self.tiles
                    .capacity()
                    .saturating_mul(std::mem::size_of::<((i32, i32), TileEntry)>()),
            )
            .saturating_add(
                self.order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<((i32, i32), u64)>()),
            )
    }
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
    pub(crate) display_list_generation: u64,
    pub(crate) scroll_tiles: ScrollTileCache,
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
    /// Optional shared cancellation slot owned by the worker thread so the UI
    /// can abort an in-flight fetch without waiting for command dispatch.
    pub(crate) cancel_handle: Option<Arc<Mutex<Option<CancellationToken>>>>,
    pub(crate) history: Vec<browser_common::SessionHistoryEntry>,
    pub(crate) history_index: usize,

    // Interaction
    pub(crate) hover_chain: Vec<NodeId>,
    pub(crate) hover_url: Option<Url>,
    pub(crate) cursor: CursorIcon,
    pub(crate) focused: Option<NodeId>,
    pub(crate) pressed: Option<NodeId>,
    pub(crate) swallow_pointer_up: bool,
    /// File input awaiting a picker result from the UI.
    pub(crate) pending_file_input: Option<NodeId>,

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
            display_list_generation: 0,
            scroll_tiles: ScrollTileCache::default(),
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
            cancel_handle: None,
            history: Vec::new(),
            history_index: 0,
            hover_chain: Vec::new(),
            hover_url: None,
            cursor: CursorIcon::Default,
            focused: None,
            pressed: None,
            swallow_pointer_up: false,
            pending_file_input: None,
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

    /// Last frame retained from a non-scroll paint (navigation, relayout,
    /// resize, zoom, find, input), if any.
    ///
    /// Scroll frames are streamed through [`PageEngine::paint_scroll_frame`]
    /// and intentionally not copied into this slot, so scrolling never retains
    /// a duplicate full-frame buffer.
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
        let tile_bytes = self.scroll_tiles.estimated_bytes();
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
            .saturating_add(tile_bytes)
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

    /// Share a cancellation slot with the owning worker so the UI can cancel
    /// the active fetch immediately.
    pub(crate) fn set_cancel_handle(&mut self, handle: Arc<Mutex<Option<CancellationToken>>>) {
        self.cancel_handle = Some(handle);
    }

    /// Install (or clear) the current navigation cancellation token in both
    /// the engine and the shared worker slot.
    pub(crate) fn set_cancellation(&mut self, token: Option<CancellationToken>) {
        if let Some(handle) = &self.cancel_handle {
            *handle.lock().unwrap_or_else(|poison| poison.into_inner()) = token.clone();
        }
        self.cancellation = token;
    }

    /// Take and clear the current cancellation token from both places.
    pub(crate) fn take_cancellation(&mut self) -> Option<CancellationToken> {
        if let Some(handle) = &self.cancel_handle {
            *handle.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        }
        self.cancellation.take()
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

    /// `FindResults` event for an active find query, if any.
    pub(crate) fn find_results_event(&self) -> Option<browser_common::EngineToUi> {
        if self.find_query.is_empty() {
            return None;
        }
        let (current, total) = self.find_counts();
        Some(browser_common::EngineToUi::FindResults {
            tab_id: self.tab_id,
            current,
            total,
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
        self.display_list_generation = self.display_list_generation.wrapping_add(1);
    }

    pub(crate) fn ensure_display_list(&mut self) {
        if !self.display_list_valid {
            self.rebuild_display_list();
        }
    }

    /// Render the viewport for non-scroll paints (navigation, relayout,
    /// resize, zoom, find, input) and retain a copy in `last_frame`.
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

    /// Render a scroll frame using the content-anchored tile cache.
    ///
    /// Does not copy the frame into `last_frame`. Falls back to a full
    /// viewport render for fractional physical scroll translations or when the
    /// viewport needs more tiles than the cache budget allows.
    pub(crate) fn paint_scroll_frame(&mut self) -> RenderedFrame {
        self.ensure_display_list();
        let scroll = Point::new(self.scroll.x * self.zoom, self.scroll.y * self.zoom);
        if let Some(frame) = self.render_scroll_tiles(scroll) {
            return frame;
        }
        self.rasterizer.render(
            &self.display_list,
            self.viewport,
            scroll,
            self.scale_factor,
            self.clear_color(),
        )
    }

    fn render_scroll_tiles(&mut self, scroll: Point) -> Option<RenderedFrame> {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let e_x = -(scroll.x * scale);
        let e_y = -(scroll.y * scale);
        if !e_x.is_finite() || !e_y.is_finite() {
            return None;
        }
        let rounded_x = e_x.round();
        let rounded_y = e_y.round();
        if (e_x - rounded_x).abs() > 1.0e-3 || (e_y - rounded_y).abs() > 1.0e-3 {
            return None;
        }
        let shift_x = -rounded_x as i64;
        let shift_y = -rounded_y as i64;

        let phys_w = self.viewport.width * scale;
        let phys_h = self.viewport.height * scale;
        if !phys_w.is_finite() || !phys_h.is_finite() {
            return None;
        }
        let width_f = phys_w.ceil();
        let height_f = phys_h.ceil();
        if width_f < 1.0
            || height_f < 1.0
            || width_f > MAX_FRAME_DIMENSION as f32
            || height_f > MAX_FRAME_DIMENSION as f32
        {
            return None;
        }
        let width = width_f as u32;
        let height = height_f as u32;
        let pixel_count = (width as usize).checked_mul(height as usize)?;
        if pixel_count > MAX_FRAME_PIXELS {
            return None;
        }

        let tile_w = i64::from(SCROLL_TILE_WIDTH);
        let tile_h = i64::from(SCROLL_TILE_HEIGHT);
        let tx0 = shift_x.div_euclid(tile_w) as i32;
        let tx1 = (shift_x + i64::from(width) - 1).div_euclid(tile_w) as i32;
        let ty0 = shift_y.div_euclid(tile_h) as i32;
        let ty1 = (shift_y + i64::from(height) - 1).div_euclid(tile_h) as i32;
        if tx0 < 0 || ty0 < 0 {
            return None;
        }
        let cols = (tx1 - tx0 + 1) as usize;
        let rows = (ty1 - ty0 + 1) as usize;
        let needed = cols.checked_mul(rows)?.checked_mul(SCROLL_TILE_BYTES)?;
        if needed > SCROLL_TILE_CACHE_BUDGET {
            return None;
        }

        self.scroll_tiles.prepare(TileCacheKey {
            generation: self.display_list_generation,
            viewport_width: self.viewport.width.to_bits(),
            viewport_height: self.viewport.height.to_bits(),
            scale_bits: scale.to_bits(),
            zoom_bits: self.zoom.to_bits(),
        });
        let clear = self.clear_color();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if self.scroll_tiles.touch((tx, ty)) {
                    continue;
                }
                let origin_x = (i64::from(tx) * tile_w) as u32;
                let origin_y = (i64::from(ty) * tile_h) as u32;
                let frame = self.rasterizer.render_region_pixels(
                    &self.display_list,
                    (origin_x, origin_y),
                    (SCROLL_TILE_WIDTH, SCROLL_TILE_HEIGHT),
                    Point::ZERO,
                    scale,
                    clear,
                );
                if frame.width != SCROLL_TILE_WIDTH
                    || frame.height != SCROLL_TILE_HEIGHT
                    || !frame.is_valid()
                {
                    return None;
                }
                self.scroll_tiles.insert((tx, ty), frame);
            }
        }

        let byte_len = pixel_count.checked_mul(4)?;
        let mut pixels: Vec<u8> = Vec::with_capacity(byte_len);
        let tile_row_bytes = SCROLL_TILE_WIDTH as usize * 4;
        for y in 0..height {
            let content_y = shift_y + i64::from(y);
            let ty = content_y.div_euclid(tile_h) as i32;
            let ly = (content_y - i64::from(ty) * tile_h) as usize;
            let mut x = 0u32;
            while x < width {
                let content_x = shift_x + i64::from(x);
                let tx = content_x.div_euclid(tile_w) as i32;
                let lx = (content_x - i64::from(tx) * tile_w) as usize;
                let run = (SCROLL_TILE_WIDTH as usize - lx).min((width - x) as usize);
                let frame = self.scroll_tiles.peek((tx, ty))?;
                let start = ly * tile_row_bytes + lx * 4;
                pixels.extend_from_slice(&frame.pixels[start..start + run * 4]);
                x += run as u32;
            }
        }
        if pixels.len() != byte_len {
            return None;
        }
        Some(RenderedFrame::new(width, height, scale, pixels))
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
        if !matches!(url.scheme(), "http" | "https" | "file") {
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
