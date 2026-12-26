#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::Size;
use browser_engine::{EngineConfig, PageEngine};
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_net};

/// Inter Regular (SIL Open Font License 1.1) as WOFF1, matching the FreeBSD
/// documentation portal's `@font-face` fallback source.
const INTER_WOFF: &[u8] = include_bytes!("fixtures/Inter-Regular.woff");

fn engine_with_config(config: Config) -> PageEngine {
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config).with_viewport(Size::new(640.0, 240.0));
    PageEngine::new(browser_common::TabId(1), cfg, net, None)
}

fn style_css() -> &'static str {
    "@font-face{font-family:inter;font-style:normal;font-weight:400;\
     src:url(../fonts/Inter-Regular.woff2) format(\"woff2\"),\
     url(../fonts/Inter-Regular.woff?v=4.7.0) format(\"woff\")}\
     body{margin:0;background:#fff;font-family:inter,sans-serif;font-size:32px}\
     #text{margin:0;white-space:nowrap}"
}

fn font_server() -> TestServer {
    TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><html><head><link rel=\"stylesheet\" href=\"css/style.css\"></head>\
             <body><p id=\"text\">Hamburgefonstiv</p></body></html>",
        ),
        "/css/style.css" => TestResponse::bytes(style_css().as_bytes().to_vec(), "text/css"),
        "/fonts/Inter-Regular.woff" => TestResponse::bytes(INTER_WOFF.to_vec(), "font/woff"),
        _ => TestResponse::not_found(),
    })
}

#[test]
fn external_css_woff1_font_changes_rendering_and_is_cached_across_navigations() {
    let server = font_server();

    let mut enabled = engine_with_config(Config::default());
    let events = enabled.navigate(server.url("/page"), None);
    let enabled_frame = last_frame(&events).expect("load frame");
    assert_eq!(
        server.requests_for("/fonts/Inter-Regular.woff").len(),
        1,
        "WOFF1 fallback source should be fetched"
    );
    assert!(
        server.requests_for("/fonts/Inter-Regular.woff2").is_empty(),
        "WOFF2 source must be skipped in favour of the WOFF1 fallback"
    );
    assert!(enabled.web_font_cache_bytes() >= INTER_WOFF.len());
    assert!(enabled.web_font_cache_bytes() <= 8 * 1024 * 1024);

    // Second navigation reuses the registered font without refetching.
    let _ = enabled.navigate(server.url("/page"), None);
    assert_eq!(
        server.requests_for("/fonts/Inter-Regular.woff").len(),
        1,
        "already registered web fonts should not be fetched again"
    );

    let mut disabled_config = Config::default();
    disabled_config.general.load_web_fonts = false;
    let mut disabled = engine_with_config(disabled_config);
    let disabled_events = disabled.navigate(server.url("/page"), None);
    let disabled_frame = last_frame(&disabled_events).expect("load frame");
    assert_eq!(
        server.requests_for("/fonts/Inter-Regular.woff").len(),
        1,
        "load_web_fonts=false must not fetch font files"
    );
    assert_eq!(disabled.web_font_cache_bytes(), 0);
    assert_ne!(
        enabled_frame.pixels, disabled_frame.pixels,
        "web font rendering should differ from the system fallback"
    );
}

#[test]
fn inline_style_font_face_uses_document_base_url() {
    let server = TestServer::start(|request| match request.path() {
        "/docs/page" => TestResponse::html(
            "<!doctype html><html><head><style>\
             @font-face{font-family:'InlineFont';src:url(fonts/Inter-Regular.woff) format('woff')}\
             body{margin:0;font-family:'InlineFont',sans-serif;font-size:28px}\
             </style></head><body><p id=\"text\">Inline font</p></body></html>",
        ),
        "/docs/fonts/Inter-Regular.woff" => TestResponse::bytes(INTER_WOFF.to_vec(), "font/woff"),
        _ => TestResponse::not_found(),
    });

    let mut engine = engine_with_config(Config::default());
    let _ = engine.navigate(server.url("/docs/page"), None);
    assert_eq!(
        server.requests_for("/docs/fonts/Inter-Regular.woff").len(),
        1,
        "inline <style> font URLs resolve against the document base URL"
    );
    assert!(engine.web_font_cache_bytes() >= INTER_WOFF.len());
}

#[test]
fn imported_stylesheet_font_face_resolves_against_import_url() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><html><head><link rel=\"stylesheet\" href=\"css/main.css\"></head>\
             <body><p>Imported font</p></body></html>",
        ),
        "/css/main.css" => TestResponse::bytes(
            b"@import \"nested/fonts.css\"; body{font-family:inter,sans-serif}".to_vec(),
            "text/css",
        ),
        "/css/nested/fonts.css" => TestResponse::bytes(
            b"@font-face{font-family:inter;src:url(../fonts/Inter-Regular.woff) format(\"woff\")}"
                .to_vec(),
            "text/css",
        ),
        "/css/fonts/Inter-Regular.woff" => TestResponse::bytes(INTER_WOFF.to_vec(), "font/woff"),
        _ => TestResponse::not_found(),
    });

    let mut engine = engine_with_config(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    assert_eq!(
        server.requests_for("/css/fonts/Inter-Regular.woff").len(),
        1,
        "font URLs in @import sheets resolve against the imported sheet URL"
    );
    assert!(engine.web_font_cache_bytes() >= INTER_WOFF.len());
}

#[test]
fn zero_web_font_budget_skips_fetching() {
    let server = font_server();
    let mut config = Config::default();
    config.memory.web_font_cache_mb = 0;
    let mut engine = engine_with_config(config);
    let _ = engine.navigate(server.url("/page"), None);
    assert!(server.requests_for("/fonts/Inter-Regular.woff").is_empty());
    assert_eq!(engine.web_font_cache_bytes(), 0);
}
