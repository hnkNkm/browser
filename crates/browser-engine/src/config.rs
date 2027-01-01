//! Engine configuration and per-tab defaults.

use browser_common::app_info::USER_AGENT;
use browser_common::{MediaCapabilities, Size};
use browser_storage::Config;

/// Default page content viewport (logical pixels): 1024x768 minus chrome.
pub const DEFAULT_VIEWPORT: Size = Size::new(1024.0, 728.0);
/// Default maximum HTML document size (32 MiB).
pub const DEFAULT_MAX_HTML_BYTES: usize = 32 * 1024 * 1024;
/// Default maximum number of child frames per tab.
pub const DEFAULT_MAX_FRAME_COUNT: usize = 16;
/// Hard cap on child frames per tab.
pub const HARD_MAX_FRAME_COUNT: usize = 32;
/// Default maximum frame nesting depth (`root = 0`).
pub const DEFAULT_MAX_FRAME_DEPTH: usize = 8;
/// Default per-frame HTML size cap (8 MiB).
pub const DEFAULT_MAX_FRAME_HTML_BYTES: usize = 8 * 1024 * 1024;
/// Default `srcdoc` size cap (1 MiB).
pub const DEFAULT_MAX_FRAME_SRCDOC_BYTES: usize = 1024 * 1024;
/// Default aggregate child HTML budget (16 MiB).
pub const DEFAULT_MAX_FRAME_TOTAL_HTML_BYTES: usize = 16 * 1024 * 1024;
/// Default per-frame DOM node cap.
pub const DEFAULT_MAX_FRAME_DOM_NODES: usize = 100_000;
/// Default aggregate child DOM node budget.
pub const DEFAULT_MAX_FRAME_TOTAL_DOM_NODES: usize = 250_000;
/// Default per-frame layout box cap.
pub const DEFAULT_MAX_FRAME_LAYOUT_BOXES: usize = 100_000;
/// Default aggregate child layout box budget.
pub const DEFAULT_MAX_FRAME_TOTAL_LAYOUT_BOXES: usize = 250_000;
/// Default per-frame display list item cap.
pub const DEFAULT_MAX_FRAME_DISPLAY_ITEMS: usize = 100_000;
/// Default aggregate expanded display list item budget.
pub const DEFAULT_MAX_FRAME_TOTAL_DISPLAY_ITEMS: usize = 250_000;
/// Default eager child frame load deadline (8 seconds).
pub const DEFAULT_FRAME_LOAD_DEADLINE_MS: u64 = 8_000;
/// Default offscreen child display-list trim interval (10 seconds).
pub const DEFAULT_OFFSCREEN_FRAME_TRIM_MS: u64 = 10_000;
/// Default per-child-frame JavaScript heap limit (0 = unlimited).
pub const DEFAULT_FRAME_JS_MAX_HEAP_BYTES: usize = 0;
/// Default aggregate child-frame JavaScript pool (16 MiB).
pub const DEFAULT_FRAME_JS_POOL_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum number of child frames with an active JS realm.
pub const DEFAULT_MAX_FRAME_JS_FRAMES: usize = 4;

/// Configuration for one [`crate::PageEngine`].
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Persistent browser configuration (site policy, JavaScript limits, ...).
    pub config: Config,
    /// Page content area in logical (device-independent) pixels.
    pub viewport: Size,
    /// Physical pixels per logical pixel (HiDPI factor).
    pub scale_factor: f32,
    /// Page zoom factor (`1.0` = 100%).
    pub zoom: f32,
    /// User-Agent string recorded for this tab.
    pub user_agent: String,
    /// Whether the UI theme prefers dark colors.
    pub prefers_dark: bool,
    /// Decoded-image cache budget in bytes.
    pub image_cache_bytes: usize,
    /// Glyph cache budget in bytes.
    pub glyph_cache_bytes: usize,
    /// Maximum accepted HTML document size in bytes.
    pub max_html_bytes: usize,
    /// Maximum number of child frames per tab (clamped to 1..=32).
    pub max_frame_count: usize,
    /// Maximum frame nesting depth (`root = 0`, clamped to 0..=8).
    pub max_frame_depth: usize,
    /// Maximum decoded HTML bytes per child frame (clamped to 8 MiB).
    pub max_frame_html_bytes: usize,
    /// Maximum `srcdoc` attribute size in bytes (clamped to 1 MiB).
    pub max_frame_srcdoc_bytes: usize,
    /// Aggregate decoded HTML budget across child frames.
    pub max_frame_total_html_bytes: usize,
    /// Maximum DOM nodes per child frame.
    pub max_frame_dom_nodes: usize,
    /// Aggregate DOM node budget across child frames.
    pub max_frame_total_dom_nodes: usize,
    /// Maximum layout boxes per child frame.
    pub max_frame_layout_boxes: usize,
    /// Aggregate layout box budget across child frames.
    pub max_frame_total_layout_boxes: usize,
    /// Maximum display list items per child frame.
    pub max_frame_display_items: usize,
    /// Aggregate expanded display list item budget.
    pub max_frame_total_display_items: usize,
    /// Eager child frame load deadline in milliseconds.
    pub frame_load_deadline_ms: u64,
    /// Offscreen child display-list trim interval in milliseconds.
    pub offscreen_frame_trim_ms: u64,
    /// Per-child-frame JavaScript heap limit in bytes (`0` = unlimited;
    /// positive values are clamped to 4..=8 MiB).
    pub frame_js_max_heap_bytes: usize,
    /// Aggregate child-frame JavaScript heap pool in bytes.
    pub frame_js_pool_bytes: usize,
    /// Maximum number of child frames with an active JavaScript realm.
    pub max_frame_js_frames: usize,
    /// Whether navigation/state changes rasterize a frame and emit
    /// `FrameReady`. Disabled for headless dumps/render so the caller can
    /// rasterize at most once on demand.
    pub paint_on_load: bool,
    /// Codec/container capabilities of the platform media backend (ADR-0009).
    /// `MediaCapabilities::NONE` (the default) makes `canPlayType()` return
    /// `""` and `<video>`/`<audio>` report `MEDIA_ERR_SRC_NOT_SUPPORTED`
    /// instead of pretending playback works without a backend.
    pub media_capabilities: MediaCapabilities,
}

impl Default for EngineConfig {
    fn default() -> Self {
        let config = Config::default();
        Self {
            image_cache_bytes: mib(config.memory.image_cache_mb),
            glyph_cache_bytes: mib(config.memory.glyph_cache_mb),
            config,
            viewport: DEFAULT_VIEWPORT,
            scale_factor: 1.0,
            zoom: 1.0,
            user_agent: USER_AGENT.to_string(),
            prefers_dark: false,
            max_html_bytes: DEFAULT_MAX_HTML_BYTES,
            max_frame_count: DEFAULT_MAX_FRAME_COUNT,
            max_frame_depth: DEFAULT_MAX_FRAME_DEPTH,
            max_frame_html_bytes: DEFAULT_MAX_FRAME_HTML_BYTES,
            max_frame_srcdoc_bytes: DEFAULT_MAX_FRAME_SRCDOC_BYTES,
            max_frame_total_html_bytes: DEFAULT_MAX_FRAME_TOTAL_HTML_BYTES,
            max_frame_dom_nodes: DEFAULT_MAX_FRAME_DOM_NODES,
            max_frame_total_dom_nodes: DEFAULT_MAX_FRAME_TOTAL_DOM_NODES,
            max_frame_layout_boxes: DEFAULT_MAX_FRAME_LAYOUT_BOXES,
            max_frame_total_layout_boxes: DEFAULT_MAX_FRAME_TOTAL_LAYOUT_BOXES,
            max_frame_display_items: DEFAULT_MAX_FRAME_DISPLAY_ITEMS,
            max_frame_total_display_items: DEFAULT_MAX_FRAME_TOTAL_DISPLAY_ITEMS,
            frame_load_deadline_ms: DEFAULT_FRAME_LOAD_DEADLINE_MS,
            offscreen_frame_trim_ms: DEFAULT_OFFSCREEN_FRAME_TRIM_MS,
            frame_js_max_heap_bytes: DEFAULT_FRAME_JS_MAX_HEAP_BYTES,
            frame_js_pool_bytes: DEFAULT_FRAME_JS_POOL_BYTES,
            max_frame_js_frames: DEFAULT_MAX_FRAME_JS_FRAMES,
            paint_on_load: true,
            media_capabilities: MediaCapabilities::NONE,
        }
    }
}

impl EngineConfig {
    /// Build an engine configuration from the persistent browser config.
    pub fn from_config(config: Config) -> Self {
        let frame_js_max_heap_bytes = if config.javascript.frame_max_heap_mb == 0 {
            0
        } else {
            mib(config.javascript.frame_max_heap_mb.clamp(4, 8))
        };
        let user_agent = if config.general.user_agent.trim().is_empty() {
            USER_AGENT.to_string()
        } else {
            config.general.user_agent.trim().to_string()
        };
        Self {
            image_cache_bytes: mib(config.memory.image_cache_mb),
            glyph_cache_bytes: mib(config.memory.glyph_cache_mb),
            frame_js_max_heap_bytes,
            user_agent,
            config,
            ..Self::default()
        }
    }

    /// Builder-style override of the content viewport (logical pixels).
    pub fn with_viewport(mut self, viewport: Size) -> Self {
        self.viewport = viewport;
        self
    }

    /// Builder-style override of the device scale factor.
    pub fn with_scale_factor(mut self, scale_factor: f32) -> Self {
        self.scale_factor = scale_factor;
        self
    }

    /// Builder-style override of the page zoom factor.
    pub fn with_zoom(mut self, zoom: f32) -> Self {
        self.zoom = zoom;
        self
    }

    /// Builder-style override of the platform media capabilities.
    pub fn with_media_capabilities(mut self, capabilities: MediaCapabilities) -> Self {
        self.media_capabilities = capabilities;
        self
    }

    /// Builder-style override of load-time rasterization.
    pub fn with_paint_on_load(mut self, paint_on_load: bool) -> Self {
        self.paint_on_load = paint_on_load;
        self
    }

    /// Builder-style override of the User-Agent string.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Builder-style override of the preferred color scheme.
    pub fn with_prefers_dark(mut self, prefers_dark: bool) -> Self {
        self.prefers_dark = prefers_dark;
        self
    }

    /// Builder-style override of the image cache budget in bytes.
    pub fn with_image_cache_bytes(mut self, bytes: usize) -> Self {
        self.image_cache_bytes = bytes;
        self
    }

    /// Builder-style override of the glyph cache budget in bytes.
    pub fn with_glyph_cache_bytes(mut self, bytes: usize) -> Self {
        self.glyph_cache_bytes = bytes;
        self
    }

    /// Builder-style override of the maximum HTML document size in bytes.
    pub fn with_max_html_bytes(mut self, bytes: usize) -> Self {
        self.max_html_bytes = bytes;
        self
    }

    /// Builder-style override of the maximum number of child frames.
    pub fn with_max_frame_count(mut self, count: usize) -> Self {
        self.max_frame_count = count;
        self
    }

    /// Builder-style override of the maximum frame nesting depth.
    pub fn with_max_frame_depth(mut self, depth: usize) -> Self {
        self.max_frame_depth = depth;
        self
    }

    /// Builder-style override of the per-frame HTML size cap.
    pub fn with_max_frame_html_bytes(mut self, bytes: usize) -> Self {
        self.max_frame_html_bytes = bytes;
        self
    }

    /// Builder-style override of the `srcdoc` size cap.
    pub fn with_max_frame_srcdoc_bytes(mut self, bytes: usize) -> Self {
        self.max_frame_srcdoc_bytes = bytes;
        self
    }

    /// Builder-style override of the aggregate child HTML budget.
    pub fn with_max_frame_total_html_bytes(mut self, bytes: usize) -> Self {
        self.max_frame_total_html_bytes = bytes;
        self
    }

    /// Builder-style override of the per-frame DOM node cap.
    pub fn with_max_frame_dom_nodes(mut self, nodes: usize) -> Self {
        self.max_frame_dom_nodes = nodes;
        self
    }

    /// Builder-style override of the aggregate child DOM node budget.
    pub fn with_max_frame_total_dom_nodes(mut self, nodes: usize) -> Self {
        self.max_frame_total_dom_nodes = nodes;
        self
    }

    /// Builder-style override of the per-frame layout box cap.
    pub fn with_max_frame_layout_boxes(mut self, boxes: usize) -> Self {
        self.max_frame_layout_boxes = boxes;
        self
    }

    /// Builder-style override of the aggregate child layout box budget.
    pub fn with_max_frame_total_layout_boxes(mut self, boxes: usize) -> Self {
        self.max_frame_total_layout_boxes = boxes;
        self
    }

    /// Builder-style override of the per-frame display list item cap.
    pub fn with_max_frame_display_items(mut self, items: usize) -> Self {
        self.max_frame_display_items = items;
        self
    }

    /// Builder-style override of the aggregate expanded display list budget.
    pub fn with_max_frame_total_display_items(mut self, items: usize) -> Self {
        self.max_frame_total_display_items = items;
        self
    }

    /// Builder-style override of the eager child frame load deadline (ms).
    pub fn with_frame_load_deadline_ms(mut self, ms: u64) -> Self {
        self.frame_load_deadline_ms = ms;
        self
    }

    /// Builder-style override of the offscreen child display-list trim interval.
    pub fn with_offscreen_frame_trim_ms(mut self, ms: u64) -> Self {
        self.offscreen_frame_trim_ms = ms;
        self
    }

    /// Builder-style override of the per-child-frame JavaScript heap limit.
    pub fn with_frame_js_max_heap_bytes(mut self, bytes: usize) -> Self {
        self.frame_js_max_heap_bytes = bytes;
        self
    }

    /// Builder-style override of the aggregate child-frame JavaScript pool.
    pub fn with_frame_js_pool_bytes(mut self, bytes: usize) -> Self {
        self.frame_js_pool_bytes = bytes;
        self
    }

    /// Builder-style override of the maximum child frames with JS realms.
    pub fn with_max_frame_js_frames(mut self, count: usize) -> Self {
        self.max_frame_js_frames = count;
        self
    }
}

/// Convert MiB to bytes, saturating on overflow.
pub(crate) fn mib(megabytes: u64) -> usize {
    usize::try_from(megabytes.saturating_mul(1024 * 1024)).unwrap_or(usize::MAX)
}
