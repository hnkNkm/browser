//! Engine configuration and per-tab defaults.

use browser_common::Size;
use browser_common::app_info::USER_AGENT;
use browser_storage::Config;

/// Default page content viewport (logical pixels): 1024x768 minus chrome.
pub const DEFAULT_VIEWPORT: Size = Size::new(1024.0, 728.0);
/// Default maximum HTML document size (32 MiB).
pub const DEFAULT_MAX_HTML_BYTES: usize = 32 * 1024 * 1024;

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
        }
    }
}

impl EngineConfig {
    /// Build an engine configuration from the persistent browser config.
    pub fn from_config(config: Config) -> Self {
        Self {
            image_cache_bytes: mib(config.memory.image_cache_mb),
            glyph_cache_bytes: mib(config.memory.glyph_cache_mb),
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
}

/// Convert MiB to bytes, saturating on overflow.
pub(crate) fn mib(megabytes: u64) -> usize {
    usize::try_from(megabytes.saturating_mul(1024 * 1024)).unwrap_or(usize::MAX)
}
