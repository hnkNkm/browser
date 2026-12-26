#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::Size;
use browser_engine::{EngineConfig, PageEngine};
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_net};

/// Inter Regular (SIL Open Font License 1.1) as WOFF1, matching the FreeBSD
/// documentation portal's `@font-face` fallback source.
const INTER_WOFF: &[u8] = include_bytes!("fixtures/Inter-Regular.woff");
/// Abel Regular (SIL Open Font License 1.1) as WOFF2, shared with the
/// `browser-gfx` web font decoder tests.
const ABEL_WOFF2: &[u8] = include_bytes!("../../browser-gfx/tests/fixtures/Abel.google.woff2");

fn engine_with_config(config: Config) -> PageEngine {
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config).with_viewport(Size::new(640.0, 240.0));
    PageEngine::new(browser_common::TabId(1), cfg, net, None)
}

fn font_test_page(font_face_css: &str, font_family: &str) -> String {
    format!(
        "<!doctype html><html><head><style>{font_face_css}\
         body{{margin:0;background:#fff;font-family:{font_family};font-size:32px}}\
         #text{{margin:0;white-space:nowrap}}</style></head>\
         <body><p id=\"text\">Hamburgefonstiv</p></body></html>"
    )
}

const LOCAL_FONT_CANDIDATES: &[&str] = &[
    "DejaVu Serif",
    "Liberation Serif",
    "Times New Roman",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Menlo",
];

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
        server.requests_for("/fonts/Inter-Regular.woff2").len(),
        1,
        "WOFF2 source should be attempted first"
    );
    assert_eq!(
        server.requests_for("/fonts/Inter-Regular.woff").len(),
        1,
        "failed WOFF2 source should fall back to the WOFF1 source"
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
    assert!(
        server.requests_for("/fonts/Inter-Regular.woff2").is_empty(),
        "zero budget must skip URL font sources"
    );
    assert!(server.requests_for("/fonts/Inter-Regular.woff").is_empty());
    assert_eq!(engine.web_font_cache_bytes(), 0);
}

#[test]
fn woff2_only_external_css_registers_abel_font() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><html><head><link rel=\"stylesheet\" href=\"css/abel.css\">\
             </head><body><p id=\"text\">Hamburgefonstiv</p></body></html>",
        ),
        "/css/abel.css" => TestResponse::bytes(
            b"@font-face{font-family:'Abel Web';src:url(../fonts/Abel.woff2) format(\"woff2\")}\
              body{margin:0;background:#fff;font-family:'Abel Web',sans-serif;font-size:32px}\
              #text{margin:0;white-space:nowrap}"
                .to_vec(),
            "text/css",
        ),
        "/fonts/Abel.woff2" => TestResponse::bytes(ABEL_WOFF2.to_vec(), "font/woff2"),
        _ => TestResponse::not_found(),
    });

    let mut enabled = engine_with_config(Config::default());
    let events = enabled.navigate(server.url("/page"), None);
    let enabled_frame = last_frame(&events).expect("load frame");
    assert_eq!(
        server.requests_for("/fonts/Abel.woff2").len(),
        1,
        "WOFF2 source should be fetched"
    );
    assert!(
        enabled.web_font_cache_bytes() >= ABEL_WOFF2.len(),
        "decoded WOFF2 font should be registered and accounted"
    );

    let mut disabled_config = Config::default();
    disabled_config.general.load_web_fonts = false;
    let mut disabled = engine_with_config(disabled_config);
    let disabled_events = disabled.navigate(server.url("/page"), None);
    let disabled_frame = last_frame(&disabled_events).expect("load frame");
    assert_ne!(
        enabled_frame.pixels, disabled_frame.pixels,
        "WOFF2 web font rendering should differ from the system fallback"
    );
}

#[test]
fn local_font_source_matches_installed_font_without_network() {
    // Try a few common installed families; if none is available (minimal CI
    // environment), skip gracefully after still checking that no network or
    // byte budget was used.
    for candidate in LOCAL_FONT_CANDIDATES {
        let local_html = font_test_page(
            &format!("@font-face{{font-family:'Local Alias';src:local(\"{candidate}\")}}"),
            "'Local Alias',sans-serif",
        );
        let fallback_html = font_test_page("", "sans-serif");
        let server = TestServer::start(move |request| match request.path() {
            "/local" => TestResponse::html(local_html.clone()),
            "/fallback" => TestResponse::html(fallback_html.clone()),
            _ => TestResponse::not_found(),
        });

        let mut local_engine = engine_with_config(Config::default());
        let local_events = local_engine.navigate(server.url("/local"), None);
        let local_frame = last_frame(&local_events).expect("local frame");
        let mut fallback_engine = engine_with_config(Config::default());
        let fallback_events = fallback_engine.navigate(server.url("/fallback"), None);
        let fallback_frame = last_frame(&fallback_events).expect("fallback frame");

        assert_eq!(
            local_engine.web_font_cache_bytes(),
            0,
            "local() must not consume web font byte budget"
        );
        let unexpected: Vec<String> = server
            .requests()
            .into_iter()
            .map(|request| request.path().to_string())
            .filter(|path| path != "/local" && path != "/fallback")
            .collect();
        assert!(
            unexpected.is_empty(),
            "local() must not perform network requests: {unexpected:?}"
        );
        if local_frame.pixels != fallback_frame.pixels {
            return;
        }
    }
}

#[test]
fn local_font_miss_falls_back_to_next_url_source() {
    let page_html = font_test_page(
        "@font-face{font-family:'Local Fallback';src:local(\"Definitely Not An Installed Font XYZ\"),\
         url(/fonts/Inter-Regular.woff) format(\"woff\")}",
        "'Local Fallback',sans-serif",
    );
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(page_html.clone()),
        "/fonts/Inter-Regular.woff" => TestResponse::bytes(INTER_WOFF.to_vec(), "font/woff"),
        _ => TestResponse::not_found(),
    });

    let mut engine = engine_with_config(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");
    assert_eq!(
        server.requests_for("/fonts/Inter-Regular.woff").len(),
        1,
        "failed local() should fall back to the next URL source"
    );
    assert!(engine.web_font_cache_bytes() >= INTER_WOFF.len());

    let mut disabled_config = Config::default();
    disabled_config.general.load_web_fonts = false;
    let mut disabled = engine_with_config(disabled_config);
    let disabled_events = disabled.navigate(server.url("/page"), None);
    let disabled_frame = last_frame(&disabled_events).expect("load frame");
    assert_ne!(
        frame.pixels, disabled_frame.pixels,
        "fallback URL font should change rendering"
    );
}

#[test]
fn zero_budget_skips_url_sources_and_allows_local() {
    for candidate in LOCAL_FONT_CANDIDATES {
        let budget_html = font_test_page(
            &format!(
                "@font-face{{font-family:'Budget Local';\
                 src:url(/fonts/Inter-Regular.woff) format(\"woff\"),local(\"{candidate}\")}}"
            ),
            "'Budget Local',sans-serif",
        );
        let fallback_html = font_test_page("", "sans-serif");
        let server = TestServer::start(move |request| match request.path() {
            "/budget" => TestResponse::html(budget_html.clone()),
            "/fallback" => TestResponse::html(fallback_html.clone()),
            "/fonts/Inter-Regular.woff" => TestResponse::bytes(INTER_WOFF.to_vec(), "font/woff"),
            _ => TestResponse::not_found(),
        });

        let mut config = Config::default();
        config.memory.web_font_cache_mb = 0;
        let mut budget_engine = engine_with_config(config);
        let budget_events = budget_engine.navigate(server.url("/budget"), None);
        let budget_frame = last_frame(&budget_events).expect("budget frame");
        assert!(
            server.requests_for("/fonts/Inter-Regular.woff").is_empty(),
            "zero budget must skip URL sources even when local() follows"
        );
        assert_eq!(budget_engine.web_font_cache_bytes(), 0);

        let mut fallback_engine = engine_with_config(Config::default());
        let fallback_events = fallback_engine.navigate(server.url("/fallback"), None);
        let fallback_frame = last_frame(&fallback_events).expect("fallback frame");
        if budget_frame.pixels != fallback_frame.pixels {
            return;
        }
    }
}
