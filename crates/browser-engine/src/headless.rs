//! Headless helpers for `--dump-dom`, `--dump-layout` and `--headless-render`.
//!
//! Each helper builds a standalone [`PageEngine`] (not `Send`; intended for a
//! CLI main thread), loads the requested input and returns the snapshot.

use std::path::Path;

use browser_common::url::normalize_user_input;
use browser_common::{Size, TabId, Url};
use browser_net::{NetClient, NetConfig};
use browser_storage::Config;

use crate::config::{DEFAULT_VIEWPORT, EngineConfig};
use crate::page::PageEngine;

/// Options for headless rendering and dumps.
#[derive(Debug, Clone)]
pub struct HeadlessOptions {
    /// Logical viewport size in pixels.
    pub viewport: Size,
    /// Device scale factor.
    pub scale_factor: f32,
    /// Page zoom factor.
    pub zoom: f32,
    /// Browser configuration (JavaScript policy, blocker, caches, ...).
    pub config: Config,
    /// Enable the on-disk HTTP cache (off by default for deterministic CLI
    /// output).
    pub use_disk_cache: bool,
}

impl Default for HeadlessOptions {
    fn default() -> Self {
        Self {
            viewport: DEFAULT_VIEWPORT,
            scale_factor: 1.0,
            zoom: 1.0,
            config: Config::default(),
            use_disk_cache: false,
        }
    }
}

/// Resolve CLI input into a URL: existing file paths become `file://` URLs,
/// supported scheme URLs parse as-is, and everything else goes through the
/// omnibox rules (`normalize_user_input`). Path-like inputs that do not name
/// an existing file return an error instead of falling back to a web search.
pub fn resolve_input(input: &str) -> Result<Url, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(normalize_user_input(
            "",
            &Config::default().general.search_engine_url,
        ));
    }
    let path = Path::new(trimmed);
    if path.is_file() {
        let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        return Url::from_file_path(&absolute)
            .map_err(|()| format!("invalid file path: {trimmed}"));
    }
    if let Ok(url) = Url::parse(trimmed) {
        if matches!(url.scheme(), "http" | "https" | "file" | "about" | "data") {
            return Ok(url);
        }
    }
    if looks_like_local_path(trimmed) {
        if path.exists() {
            return Err(format!("local path is not a file: {trimmed}"));
        }
        return Err(format!("local file not found: {trimmed}"));
    }
    Ok(normalize_user_input(
        trimmed,
        &Config::default().general.search_engine_url,
    ))
}

/// Whether `input` is explicitly path-like (absolute Unix paths, `./`, `../`,
/// `~/`, Windows drive-prefixed or UNC/backslash paths) rather than free-form
/// text or a host name.
fn looks_like_local_path(input: &str) -> bool {
    if input == "."
        || input == ".."
        || input == "~"
        || input.starts_with('/')
        || input.starts_with("./")
        || input.starts_with("../")
        || input.starts_with("~/")
        || input.starts_with("~\\")
        || input.starts_with(".\\")
        || input.starts_with("..\\")
        || input.starts_with('\\')
    {
        return true;
    }
    let bytes = input.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || !bytes[2].is_ascii_whitespace())
}

/// Build a headless engine and synchronously load `input`.
pub fn load_page(input: &str, opts: &HeadlessOptions) -> Result<PageEngine, String> {
    let url = resolve_input(input)?;
    let mut net_cfg = NetConfig::from_config(&opts.config);
    if !opts.use_disk_cache {
        net_cfg = net_cfg.with_cache_dir(None);
    }
    let net = NetClient::new(net_cfg).map_err(|error| error.to_string())?;
    let engine_cfg = EngineConfig::from_config(opts.config.clone())
        .with_viewport(opts.viewport)
        .with_scale_factor(opts.scale_factor)
        .with_zoom(opts.zoom);
    let mut engine = PageEngine::new(TabId(1), engine_cfg, net, None);
    let _events = engine.navigate(url, None);
    Ok(engine)
}

/// Load `input` and return serialized HTML (`--dump-dom`).
pub fn dump_dom(input: &str, opts: &HeadlessOptions) -> Result<String, String> {
    let engine = load_page(input, opts)?;
    Ok(engine.dump_dom())
}

/// Load `input` and return the layout JSON dump (`--dump-layout`).
pub fn dump_layout(input: &str, opts: &HeadlessOptions) -> Result<String, String> {
    let engine = load_page(input, opts)?;
    Ok(engine.dump_layout())
}

/// Load `input` and render it to PNG bytes (`--headless-render`).
pub fn render_png(input: &str, opts: &HeadlessOptions) -> Result<Vec<u8>, String> {
    let mut engine = load_page(input, opts)?;
    engine.render_png()
}
