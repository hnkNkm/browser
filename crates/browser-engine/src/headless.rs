//! Headless helpers for `--dump-dom`, `--dump-layout` and `--headless-render`.
//!
//! Each helper builds a standalone [`PageEngine`] (not `Send`; intended for a
//! CLI main thread), loads the requested input and returns the snapshot.

use std::path::Path;

use browser_common::url::{looks_like_local_path, normalize_user_input};
use browser_common::{Size, TabId, Url};
use browser_net::{NetClient, NetConfig};
use browser_storage::Config;

use crate::config::{DEFAULT_VIEWPORT, EngineConfig};
use crate::page::PageEngine;

/// Bounded virtual-time window used to settle timers, promises and dynamic
/// scripts after a headless navigation.
const HEADLESS_SETTLE_MS: u64 = 2_000;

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
    if let Ok(url) = Url::parse(trimmed)
        && matches!(url.scheme(), "http" | "https" | "file" | "about" | "data")
    {
        return Ok(url);
    }
    let (path_part, fragment) = match trimmed.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (trimmed, None),
    };
    let path = Path::new(path_part);
    if path.is_file() {
        let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut url =
            Url::from_file_path(&absolute).map_err(|()| format!("invalid file path: {trimmed}"))?;
        if let Some(fragment) = fragment {
            url.set_fragment(Some(fragment));
        }
        return Ok(url);
    }
    if looks_like_local_path(path_part) {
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

fn load_page_with_paint(
    input: &str,
    opts: &HeadlessOptions,
    paint_on_load: bool,
) -> Result<PageEngine, String> {
    let url = resolve_input(input)?;
    let mut net_cfg = NetConfig::from_config(&opts.config);
    if !opts.use_disk_cache {
        net_cfg = net_cfg.with_cache_dir(None);
    }
    let net = NetClient::new(net_cfg).map_err(|error| error.to_string())?;
    let engine_cfg = EngineConfig::from_config(opts.config.clone())
        .with_viewport(opts.viewport)
        .with_scale_factor(opts.scale_factor)
        .with_zoom(opts.zoom)
        .with_paint_on_load(paint_on_load);
    let mut engine = PageEngine::new(TabId(1), engine_cfg, net, None);
    let _events = engine.navigate(url, None);
    engine.settle_js(HEADLESS_SETTLE_MS);
    Ok(engine)
}

/// Build a headless engine and synchronously load `input` (paints the first
/// frame like a normal tab).
pub fn load_page(input: &str, opts: &HeadlessOptions) -> Result<PageEngine, String> {
    load_page_with_paint(input, opts, true)
}

/// Load `input` and return serialized HTML (`--dump-dom`).
pub fn dump_dom(input: &str, opts: &HeadlessOptions) -> Result<String, String> {
    let engine = load_page_with_paint(input, opts, false)?;
    Ok(engine.dump_dom())
}

/// Load `input` and return the layout JSON dump (`--dump-layout`).
pub fn dump_layout(input: &str, opts: &HeadlessOptions) -> Result<String, String> {
    let engine = load_page_with_paint(input, opts, false)?;
    Ok(engine.dump_layout())
}

/// Load `input` and render it to PNG bytes (`--headless-render`).
pub fn render_png(input: &str, opts: &HeadlessOptions) -> Result<Vec<u8>, String> {
    let mut engine = load_page_with_paint(input, opts, false)?;
    engine.render_png()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_html(label: &str, html: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "browser-headless-{label}-{}-{nanos}.html",
            std::process::id()
        ));
        std::fs::write(&path, html).unwrap();
        path
    }

    #[test]
    fn headless_dumps_do_not_paint_and_render_paints_once() {
        let path = temp_html(
            "paint",
            "<!doctype html><title>Paint</title><body style=\"margin:0\">\
             <div style=\"height:4000px;background:#336699\">content</div></body>",
        );
        let input = path.to_string_lossy().into_owned();
        let opts = HeadlessOptions {
            viewport: Size::new(320.0, 240.0),
            ..HeadlessOptions::default()
        };

        let dump_engine = load_page_with_paint(&input, &opts, false).unwrap();
        assert_eq!(
            dump_engine.rasterizer.stats().frames_rendered,
            0,
            "headless dump load must not rasterize"
        );
        assert_eq!(dump_engine.scroll_tile_stats().tiles_seeded, 0);

        let painted = load_page_with_paint(&input, &opts, true).unwrap();
        assert!(
            painted.rasterizer.stats().frames_rendered >= 1,
            "default load still paints"
        );
        assert_eq!(painted.dump_dom(), dump_engine.dump_dom());
        assert_eq!(painted.dump_layout(), dump_engine.dump_layout());

        let mut render_engine = load_page_with_paint(&input, &opts, false).unwrap();
        let png = render_engine.render_png().unwrap();
        assert_eq!(
            render_engine.rasterizer.stats().frames_rendered,
            1,
            "headless render must rasterize exactly once"
        );
        assert_eq!(png, render_png(&input, &opts).unwrap());
        assert_eq!(dump_dom(&input, &opts).unwrap(), dump_engine.dump_dom());
        assert_eq!(
            dump_layout(&input, &opts).unwrap(),
            dump_engine.dump_layout()
        );
        let _ = std::fs::remove_file(&path);
    }
}
