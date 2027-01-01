#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;

use browser_common::{
    Color, EngineToUi, FrameId, KeyEvent, MemoryTrimLevel, MemoryUsage, Modifiers, MouseButton,
    NodeId, Point, Size, TabId, UiToEngine,
};
use browser_engine::{EngineConfig, PageEngine};
use browser_gfx::{DisplayItem, DisplayList, Rasterizer};
use browser_net::NetClient;
use browser_storage::Config;
use support::{TestResponse, TestServer, has_event, last_frame, make_engine, pixel};

fn tab() -> TabId {
    TabId(1)
}

fn make_engine_with_config(config: Config, cfg: EngineConfig) -> PageEngine {
    let net = NetClient::new(browser_net::NetConfig::from_config(&config).with_caches_disabled())
        .unwrap();
    PageEngine::new(TabId(1), cfg, net, None)
}

fn click_at(
    engine: &mut PageEngine,
    x: f32,
    y: f32,
    button: MouseButton,
    modifiers: Modifiers,
) -> Vec<EngineToUi> {
    let mut events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x,
        y,
        button,
        modifiers,
    });
    events.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x,
        y,
        button,
        modifiers,
    }));
    events
}

fn child_center(engine: &PageEngine, frame: FrameId, node: NodeId) -> (f32, f32) {
    let doc = engine.frame_document(frame).unwrap();
    let rect = doc.layout.node_rect(node).unwrap();
    // Map child content coords to root viewport coords for a direct child.
    let parent_rect = engine
        .layout()
        .frame_content_rect(doc.owner_node.unwrap())
        .unwrap();
    let x = parent_rect.x + rect.x + rect.width / 2.0 - doc.scroll.x;
    let y = parent_rect.y + rect.y + rect.height / 2.0 - doc.scroll.y;
    (x * engine.zoom(), y * engine.zoom())
}

fn frame_id_by_name(engine: &PageEngine, name: &str) -> FrameId {
    engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == name)
        .unwrap()
}

#[test]
fn shift_jis_frameset_loads_layouts_composes_and_navigates_child() {
    let menu = b"<!doctype html><meta charset=\"shift_jis\"><style>body{margin:0;background:#ff0000}</style><a id=\"go\" href=\"top2.htm\" target=\"right\" style=\"display:block;width:100%;height:100px\">".to_vec();
    let mut menu_html = menu;
    menu_html.extend_from_slice(&[0x83, 0x81, 0x83, 0x6a, 0x83, 0x85, 0x81, 0x5b]);
    menu_html.extend_from_slice(b"</a>");
    let top = b"<!doctype html><meta charset=\"shift_jis\"><style>body{margin:0;background:#0000ff}</style><p id=\"hello\">".to_vec();
    let mut top_html = top;
    top_html.extend_from_slice(&[0x96, 0x7b, 0x95, 0xb6]);
    top_html.extend_from_slice(b"</p>");
    let index = b"<!doctype html><meta charset=\"shift_jis\"><title>".to_vec();
    let mut index_html = index;
    index_html.extend_from_slice(&[0x83, 0x81, 0x83, 0x6a, 0x83, 0x85, 0x81, 0x5b]);
    index_html.extend_from_slice(
        b"</title><frameset cols=\"18,82\"><frame src=\"menu.htm\" name=\"left\"><frame src=\"top.htm\" name=\"right\"></frameset>",
    );

    let server = TestServer::start(move |request| match request.path() {
        "/index" => TestResponse::bytes(index_html.clone(), "text/html"),
        "/menu.htm" => TestResponse::bytes(menu_html.clone(), "text/html"),
        "/top.htm" => TestResponse::bytes(top_html.clone(), "text/html"),
        "/top2.htm" => TestResponse::html(
            "<!doctype html><style>body{margin:0;background:#00ff00}</style><p id=\"changed\">changed</p>",
        ),
        _ => TestResponse::not_found(),
    });

    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/index"), None);
    let finished = has_event(&events, |event| match event {
        EngineToUi::LoadFinished { .. } => Some(()),
        _ => None,
    });
    assert!(finished.is_some(), "root load finished");
    assert_eq!(engine.frame_count(), 2);
    let left_id = frame_id_by_name(&engine, "left");
    let right_id = frame_id_by_name(&engine, "right");
    let left = engine.frame_document(left_id).unwrap();
    let right = engine.frame_document(right_id).unwrap();
    assert!(left.is_loaded(), "left loaded: {:?}", left.load);
    assert!(right.is_loaded(), "right loaded: {:?}", right.load);
    assert!(left.title.is_empty());
    assert!(right.dom.get_element_by_id("hello").is_some());
    let left_rect = engine
        .layout()
        .frame_content_rect(left.owner_node.unwrap())
        .unwrap();
    let right_rect = engine
        .layout()
        .frame_content_rect(right.owner_node.unwrap())
        .unwrap();
    assert!(
        (left_rect.width - 182.14).abs() < 1.0,
        "left width {}",
        left_rect.width
    );
    assert!(
        (right_rect.width - 836.86).abs() < 1.0,
        "right width {}",
        right_rect.width
    );
    assert_eq!(left.viewport, left_rect.size());
    assert_eq!(right.viewport, right_rect.size());
    assert_eq!(
        server.requests_for("/menu.htm")[0].header("referer"),
        Some(server.url("/index").as_str())
    );
    assert_eq_accept_html(server.requests_for("/menu.htm")[0].header("accept"));

    // Composed frame pixels: left red, right blue.
    let frame = last_frame(&events).unwrap();
    let left_px = pixel(&frame, (left_rect.x + left_rect.width / 2.0) as u32, 50);
    assert_eq!(left_px, [255, 0, 0, 255], "left frame background");
    let right_px = pixel(
        &frame,
        (right_rect.x + right_rect.width / 2.0) as u32,
        (right_rect.height - 20.0) as u32,
    );
    assert_eq!(right_px, [0, 0, 255, 255], "right frame background");

    // Click the left link targeting the right frame.
    let go = left.dom.get_element_by_id("go").unwrap();
    let (x, y) = child_center(&engine, left_id, go);
    let history_before = engine.snapshot().history_stack.len();
    let click = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        click
            .iter()
            .any(|e| matches!(e, EngineToUi::FrameReady { .. })),
        "child navigation emits composed frame"
    );
    assert_eq_history_unchanged(&engine, history_before);
    let right = engine.frame_document(right_id).unwrap();
    assert!(
        right.url.as_str().ends_with("/top2.htm"),
        "right url {}",
        right.url
    );
    assert!(right.dom.get_element_by_id("changed").is_some());
    let left = engine.frame_document(left_id).unwrap();
    assert!(left.url.as_str().ends_with("/menu.htm"), "left unchanged");
    let frame = last_frame(&click).unwrap();
    let left_px = pixel(&frame, (left_rect.x + left_rect.width / 2.0) as u32, 50);
    assert_eq!(left_px, [255, 0, 0, 255]);
    let right_px = pixel(
        &frame,
        (right_rect.x + right_rect.width / 2.0) as u32,
        (right_rect.height - 20.0) as u32,
    );
    assert_eq!(right_px, [0, 255, 0, 255], "right frame updated");

    let stats = engine.memory_stats();
    assert_eq!(stats.frame_count, 2);
    assert!(stats.frame_overhead_bytes > 0);
}

fn assert_eq_accept_html(accept: Option<&str>) {
    assert!(
        accept.is_some_and(|value| value.contains("text/html")),
        "frame Accept header should be HTML: {accept:?}"
    );
}

fn assert_eq_history_unchanged(engine: &PageEngine, len: usize) {
    assert_eq!(engine.snapshot().history_stack.len(), len);
}

#[test]
fn iframe_default_size_srcdoc_about_blank_and_nested_frameset() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe id=\"plain\" src=\"/child\"></iframe>\
             <iframe id=\"sd\" srcdoc=\"<p id='inside'>hello srcdoc</p>\"></iframe>\
             <iframe id=\"blank\"></iframe>\
             <iframe id=\"nested\" src=\"/nested\"></iframe>",
        ),
        "/child" => TestResponse::html("<!doctype html><title>Child</title><p>child</p>"),
        "/nested" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <frameset rows=\"50%,50%\"><frame src=\"/a\" name=\"top\"><frame src=\"/b\" name=\"bottom\"></frameset>",
        ),
        "/a" => TestResponse::html("<!doctype html><p>a</p>"),
        "/b" => TestResponse::html("<!doctype html><p>b</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.frame_count(), 6);

    let doc_for = |id: &str| {
        let root_node = engine.dom().get_element_by_id(id).unwrap();
        let frame_id = engine
            .frames()
            .root_children_by_node()
            .get(&root_node)
            .copied()
            .unwrap();
        engine.frame_document(frame_id).unwrap().id
    };
    let plain_id = doc_for("plain");
    let plain = engine.frame_document(plain_id).unwrap();
    assert!(plain.is_loaded());
    assert_eq!(plain.kind, browser_engine::FrameKind::Iframe);
    assert_eq!(plain.viewport, Size::new(300.0, 150.0));
    assert_eq!(plain.title, "Child");
    let plain_owner = engine.dom().get_element_by_id("plain").unwrap();
    let plain_rect = engine.layout().frame_content_rect(plain_owner).unwrap();
    assert!(
        (plain_rect.width - 300.0).abs() < 0.5,
        "iframe content width {}",
        plain_rect.width
    );
    assert!(
        (plain_rect.height - 150.0).abs() < 0.5,
        "iframe content height {}",
        plain_rect.height
    );

    let sd_id = doc_for("sd");
    let sd = engine.frame_document(sd_id).unwrap();
    assert!(sd.is_loaded(), "srcdoc state {:?}", sd.load);
    assert_eq!(sd.kind, browser_engine::FrameKind::Srcdoc);
    assert_eq!(sd.url.as_str(), "about:srcdoc");
    assert_eq!(sd.base_url, server.url("/page"));
    assert_eq!(
        sd.origin,
        browser_engine::FrameOrigin::from_url(&server.url("/page"))
    );
    assert!(sd.dom.get_element_by_id("inside").is_some());

    let blank_id = doc_for("blank");
    let blank = engine.frame_document(blank_id).unwrap();
    assert!(blank.is_loaded());
    assert_eq!(blank.kind, browser_engine::FrameKind::AboutBlank);
    assert_eq!(
        blank.origin,
        browser_engine::FrameOrigin::from_url(&server.url("/page"))
    );

    let nested_id = doc_for("nested");
    let nested = engine.frame_document(nested_id).unwrap();
    assert!(nested.is_loaded());
    assert_eq!(nested.child_order.len(), 2);
    assert_eq!(engine.frames().depth(nested_id), 1);
    for child in &nested.child_order {
        let doc = engine.frame_document(*child).unwrap();
        assert!(doc.is_loaded(), "nested child {:?}", doc.load);
        assert_eq!(engine.frames().depth(*child), 2);
        assert_eq!(doc.parent, Some(nested_id));
    }
    let child_names: Vec<String> = nested
        .child_order
        .iter()
        .map(|id| engine.frame_document(*id).unwrap().name.clone())
        .collect();
    assert_eq_strings(&child_names, &["top", "bottom"]);
}

fn assert_eq_strings(actual: &[String], expected: &[&str]) {
    let actual: Vec<&str> = actual.iter().map(String::as_str).collect();
    assert_eq!(actual, expected);
}

#[test]
fn lazy_iframe_fetch_gating_and_scroll_load() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <div style=\"height:2000px\">spacer</div>\
             <iframe loading=\"lazy\" src=\"/lazy\" style=\"width:120px;height:80px\"></iframe>",
        ),
        "/lazy" => TestResponse::html("<!doctype html><p>lazy loaded</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&events).is_some());
    assert!(
        server.requests_for("/lazy").is_empty(),
        "lazy frame must not fetch initially"
    );
    let frame_id = engine.frames().root_children()[0];
    assert_eq!(
        engine.frame_document(frame_id).unwrap().load,
        browser_engine::FrameLoadState::LazyDeferred
    );
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1500.0,
    });
    assert_eq!(
        server.requests_for("/lazy").len(),
        1,
        "scrolling near lazy frame loads it"
    );
    let doc = engine.frame_document(frame_id).unwrap();
    assert!(doc.is_loaded(), "lazy frame state {:?}", doc.load);
    assert!(
        doc.dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .any(|n| doc.dom.text_content(n).contains("lazy loaded"))
    );
    let frame = last_frame(&scrolled).unwrap();
    assert!(frame.is_valid());
}

#[test]
fn csp_frame_src_child_src_and_frame_ancestors_xfo() {
    let server = TestServer::start(|request| match request.path() {
        "/frame-src-block" => {
            TestResponse::html("<!doctype html><iframe src=\"/blocked-frame\"></iframe>")
                .with_header("Content-Security-Policy", "frame-src 'none'")
        }
        "/child-src-block" => {
            TestResponse::html("<!doctype html><iframe src=\"/blocked-child\"></iframe>")
                .with_header("Content-Security-Policy", "child-src 'none'")
        }
        "/default-src-block" => {
            TestResponse::html("<!doctype html><iframe src=\"/blocked-default\"></iframe>")
                .with_header("Content-Security-Policy", "default-src 'none'")
        }
        "/frame-src-allow" => {
            TestResponse::html("<!doctype html><iframe src=\"/allowed-frame\"></iframe>")
                .with_header(
                    "Content-Security-Policy",
                    "frame-src 'self'; child-src 'none'; default-src 'none'",
                )
        }
        "/allowed-frame" => TestResponse::html("<!doctype html><p>allowed</p>"),
        "/embed-deny" => TestResponse::html("<!doctype html><iframe src=\"/xfo-deny\"></iframe>"),
        "/xfo-deny" => TestResponse::html("<!doctype html><p>denied</p>")
            .with_header("X-Frame-Options", "DENY"),
        "/embed-same" => TestResponse::html("<!doctype html><iframe src=\"/xfo-same\"></iframe>"),
        "/xfo-same" => TestResponse::html("<!doctype html><p>same origin</p>")
            .with_header("X-Frame-Options", "SAMEORIGIN"),
        "/embed-ancestors-none" => {
            TestResponse::html("<!doctype html><iframe src=\"/ancestors-none\"></iframe>")
        }
        "/ancestors-none" => TestResponse::html("<!doctype html><p>none</p>")
            .with_header("Content-Security-Policy", "frame-ancestors 'none'"),
        "/embed-ancestors-self" => {
            TestResponse::html("<!doctype html><iframe src=\"/ancestors-self\"></iframe>")
        }
        "/ancestors-self" => TestResponse::html("<!doctype html><p>self</p>")
            .with_header("Content-Security-Policy", "frame-ancestors 'self'"),
        "/embed-attachment" => {
            TestResponse::html("<!doctype html><iframe src=\"/attachment\"></iframe>")
        }
        "/attachment" => TestResponse::html("<!doctype html><p>attachment</p>")
            .with_header("Content-Disposition", "attachment; filename=\"x.html\""),
        "/blocked-frame" | "/blocked-child" | "/blocked-default" => {
            TestResponse::html("<!doctype html><p>should not load</p>")
        }
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let failures = |engine: &mut PageEngine, path: &str| {
        let _ = engine.navigate(server.url(path), None);
        let id = engine.frames().root_children()[0];
        engine.frame_document(id).unwrap().failure()
    };
    assert_eq!(
        failures(&mut engine, "/frame-src-block"),
        Some(browser_engine::FrameFailure::Csp)
    );
    assert_eq!(
        failures(&mut engine, "/child-src-block"),
        Some(browser_engine::FrameFailure::Csp)
    );
    assert_eq!(
        failures(&mut engine, "/default-src-block"),
        Some(browser_engine::FrameFailure::Csp)
    );
    assert!(server.requests_for("/blocked-frame").is_empty());
    assert!(server.requests_for("/blocked-child").is_empty());
    assert!(server.requests_for("/blocked-default").is_empty());
    let _ = engine.navigate(server.url("/frame-src-allow"), None);
    let id = engine.frames().root_children()[0];
    assert!(engine.frame_document(id).unwrap().is_loaded());

    assert_eq!(
        failures(&mut engine, "/embed-deny"),
        Some(browser_engine::FrameFailure::XFrameOptions)
    );
    assert!(failures(&mut engine, "/embed-same").is_none());
    assert_eq!(
        failures(&mut engine, "/embed-ancestors-none"),
        Some(browser_engine::FrameFailure::Csp)
    );
    assert!(failures(&mut engine, "/embed-ancestors-self").is_none());
    assert_eq!(
        failures(&mut engine, "/embed-attachment"),
        Some(browser_engine::FrameFailure::Unsupported)
    );

    // Cross-origin XFO SAMEORIGIN / frame-ancestors 'self' must fail, including
    // through a same-origin direct parent when the root ancestor differs.
    let cross = TestServer::start(|request| match request.path() {
        "/xfo-same" => TestResponse::html("<!doctype html><p>cross same</p>")
            .with_header("X-Frame-Options", "SAMEORIGIN"),
        "/ancestors-self" => TestResponse::html("<!doctype html><p>cross self</p>")
            .with_header("Content-Security-Policy", "frame-ancestors 'self'"),
        "/parent" => TestResponse::html("<!doctype html><iframe src=\"/grandchild-xfo\"></iframe>"),
        "/grandchild-xfo" => TestResponse::html("<!doctype html><p>grandchild</p>")
            .with_header("X-Frame-Options", "SAMEORIGIN"),
        _ => TestResponse::not_found(),
    });
    let embed_cross = format!(
        "<!doctype html><iframe src=\"{}\"></iframe>",
        cross.url("/xfo-same")
    );
    let embed_cross_anc = format!(
        "<!doctype html><iframe src=\"{}\"></iframe>",
        cross.url("/ancestors-self")
    );
    let embed_nested = format!(
        "<!doctype html><iframe src=\"{}\"></iframe>",
        cross.url("/parent")
    );
    let root_server = TestServer::start(move |request| match request.path() {
        "/xfo" => TestResponse::html(embed_cross.clone()),
        "/anc" => TestResponse::html(embed_cross_anc.clone()),
        "/nested" => TestResponse::html(embed_nested.clone()),
        _ => TestResponse::not_found(),
    });
    let _ = engine.navigate(root_server.url("/xfo"), None);
    let id = engine.frames().root_children()[0];
    assert_eq!(
        engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::XFrameOptions)
    );
    let _ = engine.navigate(root_server.url("/anc"), None);
    let id = engine.frames().root_children()[0];
    assert_eq!(
        engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::Csp)
    );
    let _ = engine.navigate(root_server.url("/nested"), None);
    let parent_id = engine.frames().root_children()[0];
    let grandchild_id = engine.frame_document(parent_id).unwrap().child_order[0];
    assert_eq!(
        engine.frame_document(grandchild_id).unwrap().failure(),
        Some(browser_engine::FrameFailure::XFrameOptions),
        "all ancestors must satisfy XFO SAMEORIGIN"
    );
}

#[test]
fn sandbox_blocks_forms_and_top_navigation_until_allowed() {
    let server = TestServer::start(|request| match request.path() {
        "/page-blocked" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style><iframe sandbox src=\"/sandbox-form\"></iframe>",
        ),
        "/page-allowed" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe sandbox=\"allow-forms allow-top-navigation-by-user-activation allow-same-origin\" src=\"/sandbox-form\"></iframe>",
        ),
        "/page-top" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe sandbox=\"allow-top-navigation-by-user-activation\" src=\"/sandbox-top\"></iframe>",
        ),
        "/sandbox-top" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><a id=\"top\" href=\"/top\" target=\"_top\" style=\"display:block;width:100px;height:30px\">top</a></body>",
        ),
        "/sandbox-form" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <form action=\"/submitted\" method=\"get\"><input name=\"q\" value=\"1\">\
             <button id=\"btn\" type=\"submit\" style=\"display:block;width:100px;height:30px\">go</button></form>\
             <a id=\"top\" href=\"/top\" target=\"_top\" style=\"display:block;width:100px;height:30px\">top</a></body>",
        ),
        "/submitted" => TestResponse::html("<!doctype html><p>submitted</p>"),
        "/top" => TestResponse::html("<!doctype html><title>Top</title><p>top</p>"),
        _ => TestResponse::not_found(),
    });

    let mut blocked = make_engine(Config::default());
    let _ = blocked.navigate(server.url("/page-blocked"), None);
    let frame_id = blocked.frames().root_children()[0];
    assert_eq!(
        blocked.frame_document(frame_id).unwrap().origin,
        browser_engine::FrameOrigin::Opaque
    );
    let btn = blocked
        .frame_document(frame_id)
        .unwrap()
        .dom
        .get_element_by_id("btn")
        .unwrap();
    let (x, y) = child_center(&blocked, frame_id, btn);
    let events = click_at(&mut blocked, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert!(
        server.requests_for("/submitted").is_empty(),
        "sandboxed form must be rejected"
    );
    assert_eq!(
        blocked.frame_document(frame_id).unwrap().url,
        server.url("/sandbox-form")
    );
    let top = blocked
        .frame_document(frame_id)
        .unwrap()
        .dom
        .get_element_by_id("top")
        .unwrap();
    let (x, y) = child_center(&blocked, frame_id, top);
    let _ = click_at(&mut blocked, x, y, MouseButton::Left, Modifiers::NONE);
    assert_eq!(
        blocked.url(),
        &server.url("/page-blocked"),
        "sandboxed _top must be blocked"
    );
    assert_eq!(
        blocked.frame_document(frame_id).unwrap().url,
        server.url("/sandbox-form")
    );

    let mut allowed = make_engine(Config::default());
    let _ = allowed.navigate(server.url("/page-allowed"), None);
    let frame_id = allowed.frames().root_children()[0];
    assert_eq!(
        allowed.frame_document(frame_id).unwrap().origin,
        browser_engine::FrameOrigin::from_url(&server.url("/page-allowed"))
    );
    let btn = allowed
        .frame_document(frame_id)
        .unwrap()
        .dom
        .get_element_by_id("btn")
        .unwrap();
    let (x, y) = child_center(&allowed, frame_id, btn);
    let events = click_at(&mut allowed, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::FrameReady { .. })),
        "allowed form submits in child"
    );
    assert_eq!(server.requests_for("/submitted").len(), 1);
    assert!(
        allowed
            .frame_document(frame_id)
            .unwrap()
            .url
            .as_str()
            .contains("/submitted?q=1")
    );
    assert_eq!(allowed.url(), &server.url("/page-allowed"));

    let mut top_allowed = make_engine(Config::default());
    let _ = top_allowed.navigate(server.url("/page-top"), None);
    let frame_id = top_allowed.frames().root_children()[0];
    let top = top_allowed
        .frame_document(frame_id)
        .unwrap()
        .dom
        .get_element_by_id("top")
        .unwrap();
    let (x, y) = child_center(&top_allowed, frame_id, top);
    let events = click_at(&mut top_allowed, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert_eq!(top_allowed.url(), &server.url("/top"));
}

#[test]
fn frame_limits_render_placeholders() {
    let server = TestServer::start(|request| match request.path() {
        "/count" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:100px;height:50px}</style>\
             <iframe src=\"/c1\"></iframe><iframe src=\"/c2\"></iframe><iframe src=\"/c3\"></iframe>",
        ),
        "/c1" | "/c2" | "/c3" => TestResponse::html("<!doctype html><p>child</p>"),
        "/depth0" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:200px;height:100px}</style><iframe src=\"/d1\"></iframe>",
        ),
        "/d1" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{width:150px;height:80px}</style><iframe src=\"/d2\"></iframe>",
        ),
        "/d2" => TestResponse::html("<!doctype html><iframe src=\"/d3\"></iframe>"),
        "/d3" => TestResponse::html("<!doctype html><p>too deep</p>"),
        "/big" => TestResponse::html(format!("<!doctype html><p>{}</p>", "x".repeat(400))),
        "/nodes" => TestResponse::html(format!(
            "<!doctype html><body>{}</body>",
            "<span>x</span>".repeat(30)
        )),
        "/boxes" => TestResponse::html(format!(
            "<!doctype html><body>{}</body>",
            "<div>x</div>".repeat(12)
        )),
        "/items" => TestResponse::html(
            "<!doctype html><body style=\"background:#eee\">\
             <div style=\"width:20px;height:20px;background:#f00\">a</div>\
             <div style=\"width:20px;height:20px;background:#0f0\">b</div></body>",
        ),
        "/srcdoc" => TestResponse::html(
            "<!doctype html><iframe srcdoc=\"<p>1234567890123456789012345678901234567890</p>\"></iframe>",
        ),
        "/placeholder" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style><iframe src=\"/denied\" style=\"display:block;width:200px;height:100px\"></iframe>",
        ),
        "/denied" => {
            TestResponse::html("<!doctype html><p>no</p>").with_header("X-Frame-Options", "DENY")
        }
        "/aggregate" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:100px;height:50px}</style>\
             <iframe src=\"/agg1\"></iframe><iframe src=\"/agg2\"></iframe>",
        ),
        "/agg1" => TestResponse::html(format!("<!doctype html><p>{}</p>", "a".repeat(50))),
        "/agg2" => TestResponse::html(format!("<!doctype html><p>{}</p>", "b".repeat(50))),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();

    let mut count_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_count(2),
    );
    let _ = count_engine.navigate(server.url("/count"), None);
    assert_eq!(count_engine.frame_count(), 3);
    let ids = count_engine.frames().root_children().to_vec();
    assert!(count_engine.frame_document(ids[0]).unwrap().is_loaded());
    assert!(count_engine.frame_document(ids[1]).unwrap().is_loaded());
    assert_eq!(
        count_engine.frame_document(ids[2]).unwrap().failure(),
        Some(browser_engine::FrameFailure::CountCap)
    );
    assert!(server.requests_for("/c3").is_empty());

    let mut depth_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_depth(2),
    );
    let _ = depth_engine.navigate(server.url("/depth0"), None);
    let d1 = depth_engine.frames().root_children()[0];
    let d2 = depth_engine.frame_document(d1).unwrap().child_order[0];
    let d3 = depth_engine.frame_document(d2).unwrap().child_order[0];
    assert!(depth_engine.frame_document(d1).unwrap().is_loaded());
    assert!(depth_engine.frame_document(d2).unwrap().is_loaded());
    assert_eq!(
        depth_engine.frame_document(d3).unwrap().failure(),
        Some(browser_engine::FrameFailure::DepthCap)
    );
    assert!(server.requests_for("/d3").is_empty());

    let mut html_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_html_bytes(64),
    );
    let _ = html_engine.navigate(server.url("/placeholder"), None);
    let id = html_engine.frames().root_children()[0];
    assert_eq!(
        html_engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::XFrameOptions)
    );
    // Placeholder pixel inside failed frame content area.
    let events = html_engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 1024,
        height: 728,
        scale_factor: 1.0,
    });
    let _ = events;
    let frame = last_frame(&events);
    if let Some(frame) = frame {
        let owner = html_engine.dom().get_element_by_id("no_such_id");
        assert!(owner.is_none());
        let doc_owner = html_engine.frame_document(id).unwrap().owner_node.unwrap();
        let rect = html_engine.layout().frame_content_rect(doc_owner).unwrap();
        let px = pixel(
            &frame,
            (rect.right() - 4.0) as u32,
            (rect.bottom() - 4.0) as u32,
        );
        assert_eq!(px, [240, 240, 240, 255], "placeholder fill");
    }
    let _ = html_engine.navigate(server.url("/big"), None);
    // /big has no iframe; test big child via a wrapper page.
    let big_page = TestServer::start(|request| match request.path() {
        "/wrap" => TestResponse::html("<!doctype html><iframe src=\"/big\"></iframe>"),
        "/big" => TestResponse::html(format!("<!doctype html><p>{}</p>", "x".repeat(400))),
        _ => TestResponse::not_found(),
    });
    let _ = html_engine.navigate(big_page.url("/wrap"), None);
    let id = html_engine.frames().root_children()[0];
    assert_eq!(
        html_engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::TooLarge)
    );

    let mut srcdoc_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_srcdoc_bytes(16),
    );
    let _ = srcdoc_engine.navigate(server.url("/srcdoc"), None);
    let id = srcdoc_engine.frames().root_children()[0];
    assert_eq!(
        srcdoc_engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::TooLarge)
    );

    let mut node_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_dom_nodes(12),
    );
    let wrap_nodes = TestServer::start(|request| match request.path() {
        "/wrap" => TestResponse::html("<!doctype html><iframe src=\"/nodes\"></iframe>"),
        "/nodes" => TestResponse::html(format!(
            "<!doctype html><body>{}</body>",
            "<span>x</span>".repeat(30)
        )),
        _ => TestResponse::not_found(),
    });
    let _ = node_engine.navigate(wrap_nodes.url("/wrap"), None);
    let id = node_engine.frames().root_children()[0];
    assert_eq!(
        node_engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::NodeCap)
    );

    let mut box_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_layout_boxes(6),
    );
    let wrap_boxes = TestServer::start(|request| match request.path() {
        "/wrap" => TestResponse::html("<!doctype html><iframe src=\"/boxes\"></iframe>"),
        "/boxes" => TestResponse::html(format!(
            "<!doctype html><body>{}</body>",
            "<div>x</div>".repeat(12)
        )),
        _ => TestResponse::not_found(),
    });
    let _ = box_engine.navigate(wrap_boxes.url("/wrap"), None);
    let id = box_engine.frames().root_children()[0];
    assert_eq!(
        box_engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::BoxCap)
    );

    let mut item_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone()).with_max_frame_display_items(3),
    );
    let wrap_items = TestServer::start(|request| match request.path() {
        "/wrap" => TestResponse::html("<!doctype html><iframe src=\"/items\"></iframe>"),
        "/items" => TestResponse::html(
            "<!doctype html><body style=\"background:#eee\">\
             <div style=\"width:20px;height:20px;background:#f00\">a</div>\
             <div style=\"width:20px;height:20px;background:#0f0\">b</div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let _ = item_engine.navigate(wrap_items.url("/wrap"), None);
    let id = item_engine.frames().root_children()[0];
    assert_eq!(
        item_engine.frame_document(id).unwrap().failure(),
        Some(browser_engine::FrameFailure::TooLarge)
    );

    let mut agg_engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config.clone())
            .with_max_frame_html_bytes(200)
            .with_max_frame_total_html_bytes(80),
    );
    let _ = agg_engine.navigate(server.url("/aggregate"), None);
    let ids = agg_engine.frames().root_children().to_vec();
    assert!(agg_engine.frame_document(ids[0]).unwrap().is_loaded());
    assert_eq!(
        agg_engine.frame_document(ids[1]).unwrap().failure(),
        Some(browser_engine::FrameFailure::TooLarge)
    );
}

#[test]
fn frame_trim_visibility_suspend_restore_and_memory_stats() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:300px;height:150px}</style>\
             <iframe name=\"tall\" src=\"/tall\"></iframe><iframe name=\"short\" src=\"/short\"></iframe>",
        ),
        "/tall" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><div style=\"height:1000px;background:#00ff00\">tall</div></body>",
        ),
        "/short" => TestResponse::html("<!doctype html><p>short</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&events).is_some());
    let tall_id = frame_id_by_name(&engine, "tall");
    let short_id = frame_id_by_name(&engine, "short");
    let stats = engine.memory_stats();
    assert_eq!(stats.frame_count, 2);
    assert!(stats.frame_overhead_bytes > 0);
    assert!(stats.dom_bytes > engine.dom().estimated_bytes());
    assert!(stats.layout_bytes > engine.layout().estimated_bytes());
    assert!(stats.display_list_bytes > engine.display_list().estimated_bytes());
    assert!(engine.frame_document(tall_id).unwrap().display_list_valid);
    assert!(
        !engine
            .frame_document(short_id)
            .unwrap()
            .display_list
            .is_empty()
    );

    // Warm trim drops child display lists only.
    let warm = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: MemoryTrimLevel::Warm,
    });
    assert!(
        warm.iter()
            .any(|e| matches!(e, EngineToUi::MemoryReport { .. }))
    );
    let doc = engine.frame_document(tall_id).unwrap();
    assert!(doc.display_list.is_empty());
    assert!(!doc.display_list_valid);
    assert!(doc.is_loaded());
    assert!(!doc.dom.is_empty());
    assert!(doc.layout.box_count() > 0);

    // Cold trim additionally drops child sheets/style indexes and root list.
    let cold = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: MemoryTrimLevel::Cold,
    });
    assert!(
        cold.iter()
            .any(|e| matches!(e, EngineToUi::MemoryReport { .. }))
    );
    let doc = engine.frame_document(tall_id).unwrap();
    assert!(doc.sheets.is_none());
    assert!(doc.style_index.is_none());
    assert!(doc.container_sizes.is_empty());
    assert!(doc.display_list.is_empty());
    assert!(!doc.dom.is_empty());
    assert!(doc.layout.box_count() > 0);
    assert!(engine.display_list().is_empty());

    // Showing rebuilds child styles/display lists and paints.
    let _ = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    let show = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });
    assert!(last_frame(&show).is_some());
    let doc = engine.frame_document(tall_id).unwrap();
    assert!(doc.display_list_valid);
    assert!(doc.sheets.is_some());
    assert!(!doc.display_list.is_empty());
    assert!(last_frame(&show).unwrap().pixels.iter().any(|b| *b != 255));

    // Hide drops child display lists immediately.
    let _ = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    assert!(
        engine
            .frame_document(tall_id)
            .unwrap()
            .display_list
            .is_empty()
    );
    let _ = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });

    // Scroll the tall child, then suspend/restore: frame URL + scroll restore.
    let (x, y) = {
        let owner = engine.frame_document(tall_id).unwrap().owner_node.unwrap();
        let rect = engine.layout().frame_content_rect(owner).unwrap();
        (rect.x + 100.0, rect.y + 80.0)
    };
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 120.0,
    });
    assert!((engine.frame_document(tall_id).unwrap().scroll.y - 120.0).abs() < 0.01);

    let suspended = engine.handle_command(UiToEngine::SuspendTab { tab_id: tab() });
    let snapshot = has_event(&suspended, |event| match event {
        EngineToUi::TabSuspended { snapshot, .. } => Some(snapshot.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq_strings(
        &snapshot
            .frames
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>(),
        &["tall", "short"],
    );
    let tall_entry = snapshot.frames.iter().find(|e| e.name == "tall").unwrap();
    assert!(tall_entry.url.as_str().ends_with("/tall"));
    assert!((tall_entry.scroll_y - 120.0).abs() < 0.01);
    assert!(snapshot.estimated_bytes() < 200 * 1024);
    assert_eq!(engine.frame_count(), 0);

    let restored = engine.handle_command(UiToEngine::RestoreTab {
        tab_id: tab(),
        snapshot,
    });
    assert!(last_frame(&restored).is_some());
    assert_eq!(engine.frame_count(), 2);
    let tall_id = frame_id_by_name(&engine, "tall");
    let doc = engine.frame_document(tall_id).unwrap();
    assert!(doc.is_loaded(), "restored tall frame {:?}", doc.load);
    assert!(doc.url.as_str().ends_with("/tall"));
    assert!(
        (doc.scroll.y - 120.0).abs() < 0.01,
        "restored scroll {}",
        doc.scroll.y
    );
    assert_eq!(engine.memory_stats().frame_count, 2);
}

#[test]
fn frame_interaction_hit_hover_wheel_find_selection_copy() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:300px;height:150px}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>\
             <p id=\"roottext\">shared root</p><div style=\"height:1500px\">tail</div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>body{margin:0}#ctext{display:inline-block}</style>\
             <a id=\"link\" href=\"/next\" style=\"display:block;width:120px;height:30px\">link text</a>\
             <p id=\"ctext\">shared childneedle</p>\
             <div style=\"height:1000px\"></div>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let child_owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let child_rect = engine.layout().frame_content_rect(child_owner).unwrap();

    // Hit testing maps into child frame coordinates.
    let hit = engine
        .hit_target(child_rect.x + 20.0, child_rect.y + 15.0)
        .unwrap();
    assert_eq!(hit.frame_id(), child_id);
    assert_eq!(
        hit.node_id(),
        engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .get_element_by_id("link")
            .unwrap()
    );

    // Hover over child link reports URL and pointer cursor.
    let link = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let (lx, ly) = child_center(&engine, child_id, link);
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: lx,
        y: ly,
    });
    let hover_url = has_event(&moved, |event| match event {
        EngineToUi::HoverUrlChanged { url, .. } => Some(url.clone()),
        _ => None,
    });
    assert_eq!(hover_url, Some(Some(server.url("/next"))));
    let cursor = has_event(&moved, |event| match event {
        EngineToUi::CursorChanged { cursor, .. } => Some(*cursor),
        _ => None,
    });
    assert_eq!(cursor, Some(browser_common::CursorIcon::Pointer));

    // Hover over child text uses text cursor.
    let ctext = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("ctext")
        .unwrap();
    let (tx, ty) = child_center(&engine, child_id, ctext);
    let moved_text = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: tx,
        y: ty,
    });
    let cursor = has_event(&moved_text, |event| match event {
        EngineToUi::CursorChanged { cursor, .. } => Some(*cursor),
        _ => None,
    });
    assert_eq!(cursor, Some(browser_common::CursorIcon::Text));

    // Wheel chains child first, then remainder to root.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: child_rect.x + 50.0,
        y: child_rect.y + 100.0,
    });
    let scroll1 = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 200.0,
    });
    assert!(last_frame(&scroll1).is_some());
    assert!((engine.frame_document(child_id).unwrap().scroll.y - 200.0).abs() < 0.1);
    assert_eq!(engine.scroll().y, 0.0);
    let scroll2 = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 2000.0,
    });
    assert!(last_frame(&scroll2).is_some());
    let child_scroll = engine.frame_document(child_id).unwrap().scroll.y;
    assert!(child_scroll > 200.0);
    assert!(engine.scroll().y > 0.0, "remainder chains to root");

    // Find across root and child frames.
    let find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "shared".to_string(),
        case_sensitive: false,
    });
    assert_eq!(find_results(&find), Some((1, 2)));
    let next = engine.handle_command(UiToEngine::FindNext { forward: true });
    assert_eq!(find_results(&next), Some((2, 2)));
    // Current match is in the child; scrolling into view resets child scroll.
    assert!(engine.frame_document(child_id).unwrap().scroll.y < 100.0);
    let wrap = engine.handle_command(UiToEngine::FindNext { forward: true });
    assert_eq!(find_results(&wrap), Some((1, 2)));
    let child_find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "childneedle".to_string(),
        case_sensitive: false,
    });
    assert_eq!(find_results(&child_find), Some((1, 1)));
    let clear = engine.handle_command(UiToEngine::ClearFind { tab_id: tab() });
    assert_eq!(find_results(&clear), Some((0, 0)));

    // Clicking child text focuses the child frame; Ctrl+A/C act on child.
    let (tx, ty) = child_center(&engine, child_id, ctext);
    let _ = click_at(&mut engine, tx, ty, MouseButton::Left, Modifiers::NONE);
    assert_eq!(engine.focused_frame(), child_id);
    let ctrl = Modifiers::new(false, true, false, false);
    let select_all = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("a", "a", None, ctrl),
    });
    assert!(last_frame(&select_all).is_some());
    assert!(engine.frame_document(child_id).unwrap().selection.is_some());
    let copy = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("c", "c", None, ctrl),
    });
    let copied = has_event(&copy, |event| match event {
        EngineToUi::CopyText(text) => Some(text.clone()),
        _ => None,
    })
    .unwrap();
    assert!(copied.contains("childneedle"), "copied: {copied:?}");
    assert!(engine.selected_text().is_some());

    // Clicking root clears the child selection and focuses root.
    let root_text = engine.dom().get_element_by_id("roottext").unwrap();
    let root_rect = engine.layout().node_rect(root_text).unwrap();
    let _ = click_at(
        &mut engine,
        root_rect.x + 10.0,
        root_rect.y + 8.0,
        MouseButton::Left,
        Modifiers::NONE,
    );
    assert_eq!(engine.focused_frame(), FrameId::ROOT);
    assert!(engine.frame_document(child_id).unwrap().selection.is_none());
    assert!(engine.selected_text().is_none());
}

fn find_results(events: &[EngineToUi]) -> Option<(usize, usize)> {
    has_event(events, |event| match event {
        EngineToUi::FindResults { current, total, .. } => Some((*current, *total)),
        _ => None,
    })
}

#[test]
fn target_resolution_self_named_blank_unknown_parent_top() {
    let server = TestServer::start(|request| match request.path() {
        "/t" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:300px;height:120px}</style>\
             <iframe name=\"main\" src=\"/m\"></iframe><iframe name=\"other\" src=\"/o\"></iframe>",
        ),
        "/m" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <a id=\"self\" href=\"/m2\" style=\"display:block;width:120px;height:20px\">self</a>\
             <a id=\"named\" href=\"/o2\" target=\"other\" style=\"display:block;width:120px;height:20px\">named</a>\
             <a id=\"blank\" href=\"/b\" target=\"_blank\" style=\"display:block;width:120px;height:20px\">blank</a>\
             <a id=\"unknown\" href=\"/u\" target=\"missing\" style=\"display:block;width:120px;height:20px\">unknown</a>\
             </body>",
        ),
        "/m2" => TestResponse::html("<!doctype html><p>m2</p>"),
        "/o" => TestResponse::html("<!doctype html><p>o</p>"),
        "/o2" => TestResponse::html("<!doctype html><p>o2</p>"),
        "/b" | "/u" => TestResponse::html("<!doctype html><p>new tab</p>"),
        "/p" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style><iframe name=\"child\" src=\"/c\"></iframe>",
        ),
        "/c" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <a id=\"parent\" href=\"/parent-target\" target=\"_parent\" style=\"display:block;width:120px;height:30px\">parent</a>\
             <a id=\"top\" href=\"/top-target\" target=\"_top\" style=\"display:block;width:120px;height:30px\">top</a></body>",
        ),
        "/parent-target" => {
            TestResponse::html("<!doctype html><title>Parent Target</title><p>parent target</p>")
        }
        "/top-target" => {
            TestResponse::html("<!doctype html><title>Top Target</title><p>top target</p>")
        }
        _ => TestResponse::not_found(),
    });

    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/t"), None);
    let main_id = frame_id_by_name(&engine, "main");
    let other_id = frame_id_by_name(&engine, "other");
    let history_len = engine.snapshot().history_stack.len();

    let click_child = |engine: &mut PageEngine, frame_id: FrameId, id: &str| {
        let node = engine
            .frame_document(frame_id)
            .unwrap()
            .dom
            .get_element_by_id(id)
            .unwrap();
        let (x, y) = child_center(engine, frame_id, node);
        click_at(engine, x, y, MouseButton::Left, Modifiers::NONE)
    };

    let _ = click_child(&mut engine, main_id, "named");
    assert!(
        engine
            .frame_document(other_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/o2")
    );
    assert!(
        engine
            .frame_document(main_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/m")
    );
    assert_eq!(engine.snapshot().history_stack.len(), history_len);

    let blank = click_child(&mut engine, main_id, "blank");
    let opened = has_event(&blank, |event| match event {
        EngineToUi::OpenNewTab { url, background } => Some((url.clone(), *background)),
        _ => None,
    });
    assert_eq!(opened, Some((server.url("/b"), false)));
    let unknown = click_child(&mut engine, main_id, "unknown");
    let opened = has_event(&unknown, |event| match event {
        EngineToUi::OpenNewTab { url, background } => Some((url.clone(), *background)),
        _ => None,
    });
    assert_eq!(opened, Some((server.url("/u"), false)));
    assert_eq!(engine.snapshot().history_stack.len(), history_len);

    let _ = click_child(&mut engine, main_id, "self");
    assert!(
        engine
            .frame_document(main_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/m2")
    );
    assert!(
        engine
            .frame_document(other_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/o2")
    );
    assert_eq!(engine.snapshot().history_stack.len(), history_len);

    let mut parent_engine = make_engine(Config::default());
    let _ = parent_engine.navigate(server.url("/p"), None);
    let child_id = frame_id_by_name(&parent_engine, "child");
    let events = click_child(&mut parent_engine, child_id, "parent");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert_eq!(parent_engine.url(), &server.url("/parent-target"));
    assert_eq!(parent_engine.frame_count(), 0);
    assert_eq!(parent_engine.snapshot().history_stack.len(), 2);

    let mut top_engine = make_engine(Config::default());
    let _ = top_engine.navigate(server.url("/p"), None);
    let child_id = frame_id_by_name(&top_engine, "child");
    let events = click_child(&mut top_engine, child_id, "top");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert_eq!(top_engine.url(), &server.url("/top-target"));
    assert_eq!(top_engine.frame_count(), 0);
}

#[test]
fn history_back_forward_restores_frame_map_and_scroll() {
    let server = TestServer::start(|request| match request.path() {
        "/h1" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style><iframe name=\"main\" src=\"/f1\" style=\"width:300px;height:150px\"></iframe>",
        ),
        "/f1" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><a id=\"go\" href=\"/f2\" style=\"display:block;width:150px;height:30px\">go</a></body>",
        ),
        "/f2" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><div style=\"height:1000px;background:#00ff00\">f2</div></body>",
        ),
        "/other" => TestResponse::html("<!doctype html><title>Other</title><p>other</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/h1"), None);
    let main_id = frame_id_by_name(&engine, "main");
    let go = engine
        .frame_document(main_id)
        .unwrap()
        .dom
        .get_element_by_id("go")
        .unwrap();
    let (x, y) = child_center(&engine, main_id, go);
    let _ = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        engine
            .frame_document(main_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/f2")
    );
    assert_eq!(engine.snapshot().history_stack.len(), 1);
    let entry = engine.snapshot();
    let frame_entry = entry.frames.iter().find(|e| e.name == "main").unwrap();
    assert!(frame_entry.url.as_str().ends_with("/f2"));

    // Scroll child, then navigate root elsewhere and go back.
    let owner = engine.frame_document(main_id).unwrap().owner_node.unwrap();
    let rect = engine.layout().frame_content_rect(owner).unwrap();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: rect.x + 50.0,
        y: rect.y + 50.0,
    });
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 90.0,
    });
    assert!((engine.frame_document(main_id).unwrap().scroll.y - 90.0).abs() < 0.01);

    let _ = engine.navigate(server.url("/other"), None);
    assert_eq!(engine.frame_count(), 0);
    assert_eq!(engine.snapshot().history_stack.len(), 2);
    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(last_frame(&back).is_some());
    assert_eq!(engine.url(), &server.url("/h1"));
    assert_eq!(engine.frame_count(), 1);
    let main_id = frame_id_by_name(&engine, "main");
    let doc = engine.frame_document(main_id).unwrap();
    assert!(doc.is_loaded(), "restored frame {:?}", doc.load);
    assert!(
        doc.url.as_str().ends_with("/f2"),
        "restored frame url {}",
        doc.url
    );
    assert!(
        (doc.scroll.y - 90.0).abs() < 0.01,
        "restored frame scroll {}",
        doc.scroll.y
    );

    let forward = engine.handle_command(UiToEngine::GoForward { tab_id: tab() });
    assert!(last_frame(&forward).is_some());
    assert_eq!(engine.url(), &server.url("/other"));
    assert_eq!(engine.frame_count(), 0);
    let back_again = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(last_frame(&back_again).is_some());
    let main_id = frame_id_by_name(&engine, "main");
    assert!(
        engine
            .frame_document(main_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/f2")
    );
}

#[test]
fn child_hover_style_coalesces_into_tick() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:300px;height:150px}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>body{margin:0}#link{display:block;width:120px;height:40px;background:#00ff00}#link:hover{background:#ff0000}</style>\
             <a id=\"link\" href=\"/next\">hover</a>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let link = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let (x, y) = child_center(&engine, child_id, link);
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    assert!(
        !moved
            .iter()
            .any(|e| matches!(e, EngineToUi::FrameReady { .. })),
        "hover coalesces into tick"
    );
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("hover tick repaints composed frame");
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let rect = engine.layout().frame_content_rect(owner).unwrap();
    // Sample the link's bottom-right background away from the glyphs.
    let px = pixel(&frame, (rect.x + 100.0) as u32, (rect.y + 30.0) as u32);
    assert_eq!(px, [255, 0, 0, 255], "hovered child style painted");
}

#[test]
fn lazy_iframe_near_viewport_loads_on_initial_load() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe loading=\"lazy\" src=\"/near\" style=\"width:120px;height:80px\"></iframe>",
        ),
        "/near" => TestResponse::html("<!doctype html><p>near</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    assert_eq!(server.requests_for("/near").len(), 1);
    let id = engine.frames().root_children()[0];
    assert!(engine.frame_document(id).unwrap().is_loaded());
}

#[test]
fn resize_and_zoom_propagate_child_viewport() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:50%;height:100px}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><div style=\"width:100%;height:50px;background:#00ff00\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let initial = engine.frame_document(child_id).unwrap().viewport;
    assert!(
        initial.width > 400.0,
        "initial child viewport {}",
        initial.width
    );

    let resized = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 600,
        height: 500,
        scale_factor: 1.0,
    });
    assert!(last_frame(&resized).is_some());
    let after_resize = engine.frame_document(child_id).unwrap().viewport;
    assert!(
        after_resize.width < initial.width,
        "{} -> {}",
        initial.width,
        after_resize.width
    );
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.is_loaded());
    assert!((doc.layout.viewport().width - after_resize.width).abs() < 0.5);

    let zoomed = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: 0.5,
    });
    assert!(last_frame(&zoomed).is_some());
    let after_zoom = engine.frame_document(child_id).unwrap().viewport;
    assert!(
        after_zoom.width > after_resize.width * 1.5,
        "zoom child viewport {}",
        after_zoom.width
    );
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.display_list_valid);
    assert!(!doc.display_list.is_empty());
}

#[test]
fn root_dump_and_layout_include_frames() {
    let server = TestServer::start(|request| match request.path() {
        "/index" => TestResponse::html(
            "<!doctype html><title>Frames</title><frameset cols=\"50%,50%\"><frame src=\"/a\" name=\"left\"><frame src=\"/b\" name=\"right\"></frameset>",
        ),
        "/a" | "/b" => TestResponse::html("<!doctype html><p>frame</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/index"), None);
    let dom = engine.dump_dom();
    assert!(dom.contains("<frameset"), "{dom}");
    assert!(dom.contains("<frame"), "{dom}");
    let layout: serde_json::Value = serde_json::from_str(&engine.dump_layout()).unwrap();
    let text = layout.to_string();
    assert!(text.contains("\"frameset\""), "{text}");
    assert!(text.contains("\"frame\""), "{text}");
    let png = engine.render_png().unwrap();
    assert!(!png.is_empty());
}

#[test]
fn child_form_input_checkbox_and_submit_work() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:320px;height:200px}</style>\
             <iframe name=\"child\" src=\"/form\"></iframe>",
        ),
        "/form" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <form action=\"/posted\" method=\"post\">\
             <input id=\"name\" name=\"name\" style=\"display:block;width:120px;height:24px\">\
             <input id=\"agree\" type=\"checkbox\" style=\"display:block;width:20px;height:20px\">\
             <button id=\"send\" type=\"submit\" style=\"display:block;width:80px;height:24px\">send</button>\
             </form></body>",
        ),
        "/posted" => TestResponse::html("<!doctype html><p id=\"posted\">posted</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let name = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("name")
        .unwrap();
    let (x, y) = child_center(&engine, child_id, name);
    let _ = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert_eq!(engine.focused_frame(), child_id);
    let _ = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: "alice".to_string(),
    });
    assert!(matches!(
        engine.frame_document(child_id).unwrap().dom.form_state(name),
        Some(browser_dom::FormControlState::Text { value, .. }) if value == "alice"
    ));

    let agree = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("agree")
        .unwrap();
    let (ax, ay) = child_center(&engine, child_id, agree);
    let _ = click_at(&mut engine, ax, ay, MouseButton::Left, Modifiers::NONE);
    assert!(matches!(
        engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .form_state(agree),
        Some(browser_dom::FormControlState::Checkbox { checked: true })
    ));

    let send = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("send")
        .unwrap();
    let (sx, sy) = child_center(&engine, child_id, send);
    let events = click_at(&mut engine, sx, sy, MouseButton::Left, Modifiers::NONE);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::FrameReady { .. }))
    );
    let posted = server.requests_for("/posted");
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].method, "POST");
    assert!(posted[0].body_string().contains("name=alice"));
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.is_loaded());
    assert!(doc.dom.get_element_by_id("posted").is_some());
    assert_eq!(engine.url(), &server.url("/page"));
}

#[cfg(feature = "js-engine")]
#[test]
fn dynamic_iframe_dom_mutation_syncs_on_tick() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><script>\
             setTimeout(function(){var f=document.createElement('iframe');f.id='dyn';f.src='/dyn';f.style.width='200px';f.style.height='100px';document.body.appendChild(f);},0);\
             </script></body>",
        ),
        "/dyn" => TestResponse::html("<!doctype html><p id=\"dyn-content\">dynamic frame</p>"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    assert_eq!(engine.frame_count(), 0);
    let tick = engine.tick(100);
    assert!(last_frame(&tick).is_some());
    assert_eq!(engine.frame_count(), 1);
    assert_eq!(server.requests_for("/dyn").len(), 1);
    let id = engine.frames().root_children()[0];
    let doc = engine.frame_document(id).unwrap();
    assert!(doc.is_loaded());
    assert!(doc.dom.get_element_by_id("dyn-content").is_some());
}

#[test]
fn self_referential_iframe_stops_at_depth_cap() {
    let server = TestServer::start(|request| match request.path() {
        "/self" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{width:150px;height:80px}</style>\
             <iframe src=\"/self\"></iframe>",
        ),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let mut engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config).with_max_frame_depth(3),
    );
    let events = engine.navigate(server.url("/self"), None);
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.frame_count(), 4);
    let order = engine.frames().document_order();
    for id in &order[..3] {
        assert!(
            engine.frame_document(*id).unwrap().is_loaded(),
            "depth chain loaded"
        );
    }
    assert_eq!(
        engine.frame_document(order[3]).unwrap().failure(),
        Some(browser_engine::FrameFailure::DepthCap)
    );
}

#[test]
fn invalid_shift_jis_child_and_oversized_srcdoc_do_not_panic() {
    let mut bad = b"<!doctype html><meta charset=\"shift_jis\"><p>".to_vec();
    bad.extend_from_slice(&[0x82, 0xff, 0x00, 0x83]);
    bad.extend_from_slice(b"</p>");
    let huge_srcdoc = "x".repeat(1024 * 1024 + 1);
    let page = format!(
        "<!doctype html><iframe src=\"/bad\"></iframe><iframe srcdoc=\"{huge_srcdoc}\"></iframe>"
    );
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(page.clone()),
        "/bad" => TestResponse::bytes(bad.clone(), "text/html"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.frame_count(), 2);
    let ids = engine.frames().root_children().to_vec();
    assert!(engine.frame_document(ids[0]).unwrap().is_loaded());
    assert_eq!(
        engine.frame_document(ids[1]).unwrap().failure(),
        Some(browser_engine::FrameFailure::TooLarge)
    );
}

#[test]
fn child_form_post_and_allow_forms_flag() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe name=\"child\" src=\"/form\" style=\"width:320px;height:160px\"></iframe>",
        ),
        "/form" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <form action=\"/submit\" method=\"post\"><input id=\"q\" name=\"q\" value=\"hello\">\
             <button id=\"send\" type=\"submit\" style=\"display:block;width:80px;height:24px\">go</button></form></body>",
        ),
        "/submit" => TestResponse::html("<!doctype html><p id=\"done\">done</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let send = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("send")
        .unwrap();
    let (x, y) = child_center(&engine, child_id, send);
    let events = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::FrameReady { .. }))
    );
    let posted = server.requests_for("/submit");
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].method, "POST");
    assert!(posted[0].body_string().contains("q=hello"));
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .get_element_by_id("done")
            .is_some()
    );
}

#[test]
fn child_body_background_attribute_loads_and_paints() {
    let png = std::fs::read(support::fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe name=\"child\" src=\"/child\" style=\"display:block;width:200px;height:120px\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body background=\"/bg.png\" style=\"margin:0;background-repeat:no-repeat;background-size:100% 100%\"><p>bg</p></body>",
        ),
        "/bg.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut mut_engine = make_engine(Config::default());
    let events = mut_engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&mut_engine, "child");
    let doc = mut_engine.frame_document(child_id).unwrap();
    assert!(doc.is_loaded());
    assert!(doc.url_images.contains_key(server.url("/bg.png").as_str()));
    let frame = last_frame(&events).unwrap();
    let owner = doc.owner_node.unwrap();
    let rect = mut_engine.layout().frame_content_rect(owner).unwrap();
    let px = pixel(
        &frame,
        (rect.right() - 8.0) as u32,
        (rect.bottom() - 8.0) as u32,
    );
    assert_eq!(
        px,
        [255, 0, 0, 255],
        "child body background attribute painted"
    );
}

#[test]
fn child_frame_referrer_policy_subset() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe src=\"/default\"></iframe>\
             <iframe src=\"/none\" referrerpolicy=\"no-referrer\"></iframe>\
             <iframe src=\"/origin\" referrerpolicy=\"origin\"></iframe>",
        ),
        "/default" | "/none" | "/origin" => TestResponse::html("<!doctype html><p>ok</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let default_req = &server.requests_for("/default")[0];
    assert_eq!(
        default_req.header("referer"),
        Some(server.url("/page").as_str())
    );
    let none_req = &server.requests_for("/none")[0];
    assert!(
        none_req.header("referer").is_none(),
        "no-referrer must omit Referer"
    );
    let origin_req = &server.requests_for("/origin")[0];
    let expected_origin = format!("http://{}/", server.url("/").host_str().unwrap());
    // Include the port when present in the server URL.
    let url_text = server.url("/page");
    let authority = url_text
        .as_str()
        .strip_prefix("http://")
        .unwrap()
        .split('/')
        .next()
        .unwrap();
    let expected = format!("http://{authority}/");
    let _ = expected_origin;
    assert_eq!(origin_req.header("referer"), Some(expected.as_str()));
}

#[test]
fn offscreen_child_display_list_trims_after_ten_seconds_and_rebuilds() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:200px;height:100px}</style>\
             <div style=\"height:2000px\"></div><iframe name=\"far\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><div style=\"width:80px;height:40px;background:#00ff00\">far</div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let mut engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config).with_offscreen_frame_trim_ms(0),
    );
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "far");
    assert!(engine.frame_document(child_id).unwrap().display_list_valid);
    let tick = engine.tick(1_000);
    assert!(tick.is_empty() || last_frame(&tick).is_some());
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .display_list
            .is_empty()
    );
    assert!(!engine.frame_document(child_id).unwrap().display_list_valid);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1500.0,
    });
    assert!(last_frame(&scrolled).is_some());
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.display_list_valid);
    assert!(!doc.display_list.is_empty());
}

#[test]
fn tab_focus_moves_between_root_and_child_in_document_order() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}iframe{display:block;width:200px;height:80px}</style>\
             <input id=\"a\"><iframe name=\"child\" src=\"/child\"></iframe><input id=\"c\">",
        ),
        "/child" => {
            TestResponse::html("<!doctype html><body style=\"margin:0\"><input id=\"b\"></body>")
        }
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let a = engine.dom().get_element_by_id("a").unwrap();
    let c = engine.dom().get_element_by_id("c").unwrap();
    let b = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("b")
        .unwrap();
    let tab = |engine: &mut PageEngine, shift: bool| {
        engine.handle_command(UiToEngine::KeyInput {
            tab_id: tab(),
            key: KeyEvent::new(
                "Tab",
                "Tab",
                None,
                Modifiers::new(shift, false, false, false),
            ),
        })
    };
    let _ = tab(&mut engine, false);
    assert_eq!(engine.focused_frame(), FrameId::ROOT);
    assert!(engine.dom().flags(a).unwrap().focused());
    let _ = tab(&mut engine, false);
    assert_eq!(engine.focused_frame(), child_id);
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .flags(b)
            .unwrap()
            .focused()
    );
    let _ = tab(&mut engine, false);
    assert_eq!(engine.focused_frame(), FrameId::ROOT);
    assert!(engine.dom().flags(c).unwrap().focused());
    let _ = tab(&mut engine, true);
    assert_eq!(engine.focused_frame(), child_id);
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .flags(b)
            .unwrap()
            .focused()
    );
    let _ = tab(&mut engine, true);
    assert_eq!(engine.focused_frame(), FrameId::ROOT);
    assert!(engine.dom().flags(a).unwrap().focused());
}

#[test]
fn pointer_events_none_frame_does_not_route_to_child() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>body{margin:0}</style>\
             <iframe id=\"f\" src=\"/child\" style=\"display:block;width:200px;height:100px;pointer-events:none\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><a href=\"/next\" style=\"display:block;width:200px;height:100px\">link</a></body>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let rect = engine.layout().frame_content_rect(owner).unwrap();
    let hit = engine.hit_target(rect.x + 50.0, rect.y + 50.0);
    assert!(hit.is_none_or(|target| target.frame_id() != child_id));
    let events = click_at(
        &mut engine,
        rect.x + 50.0,
        rect.y + 50.0,
        MouseButton::Left,
        Modifiers::NONE,
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. }))
    );
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .url
            .as_str()
            .ends_with("/child")
    );
    assert!(server.requests_for("/next").is_empty());
}

#[cfg(feature = "js-engine")]
#[test]
fn same_origin_child_js_runs_cross_frame_dom_and_postmessage() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><title>Parent</title><body style=\"margin:0\">\
             <p id=\"parent-msg\">parent</p><p id=\"loaded\">pending</p>\
             <iframe id=\"f\" name=\"child\" src=\"/child\" style=\"width:300px;height:150px\"></iframe>\
             <script>\
             window.addEventListener('message', function(e){ document.getElementById('parent-msg').textContent = 'parent:' + e.data; });\
             window.addEventListener('load', function(){ var c = document.getElementById('f').contentDocument; var w = document.getElementById('f').contentWindow; document.getElementById('loaded').textContent = c ? c.getElementById('child-msg').textContent + ':' + (w.document === c) + ':' + window.frames.length : 'none'; });\
             </script></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><p id=\"child-msg\">child</p><script>\
             document.getElementById('child-msg').textContent = 'child-js';\
             parent.document.getElementById('parent-msg').setAttribute('data-child', 'yes');\
             parent.document.title = 'ChildSetTitle';\
             parent.postMessage('hello-from-child', '*');\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let events = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&events).is_some());
    let child_id = frame_id_by_name(&engine, "child");
    let child = engine.frame_document(child_id).unwrap();
    assert!(child.js_enabled, "child js enabled");
    assert!(child.js.is_some(), "child realm created");
    assert_eq!(
        child
            .dom
            .get_element_by_id("child-msg")
            .and_then(|id| child.dom.get_attribute(id, "id")),
        Some("child-msg")
    );
    assert_eq!(
        child
            .dom
            .text_content(child.dom.get_element_by_id("child-msg").unwrap()),
        "child-js"
    );
    let parent_msg = engine.dom().get_element_by_id("parent-msg").unwrap();
    assert_eq!(
        engine.dom().get_attribute(parent_msg, "data-child"),
        Some("yes")
    );
    assert_eq!(
        engine.dom().text_content(parent_msg),
        "parent:hello-from-child"
    );
    let loaded = engine.dom().get_element_by_id("loaded").unwrap();
    assert_eq!(engine.dom().text_content(loaded), "child-js:true:1");
    assert_eq!(engine.title(), "ChildSetTitle");
    // Subsequent tick remains stable.
    let _ = engine.tick(100);
}

#[cfg(feature = "js-engine")]
#[test]
fn cross_origin_frame_dom_denied_and_postmessage_origin_checked() {
    use browser_storage::JsMode;
    let child_server = TestServer::start(|request| match request.path() {
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"child\">child</p><script>\
             var err = 'none'; try { var d = parent.document; err = 'leak'; } catch (e) { err = e.name; }\
             parent.postMessage('good:' + err, '*');\
             parent.postMessage('bad', 'http://example.invalid');\
             </script></body>",
        ),
        "/next" => TestResponse::html("<!doctype html><body><p id=\"next\">next</p></body>"),
        _ => TestResponse::not_found(),
    });
    let child_url = child_server.url("/child");
    let child_origin = {
        let raw = child_url.as_str();
        let authority = raw
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        format!("http://{authority}")
    };
    let page = format!(
        "<!doctype html><body style=\"margin:0\">\
         <p id=\"result\">pending</p><p id=\"msg\">none</p>\
         <iframe id=\"f\" src=\"{}\" style=\"width:200px;height:100px\"></iframe>\
         <script>\
         window.addEventListener('message', function(e){{ document.getElementById('msg').textContent = e.data + '|' + e.origin; }});\
         window.addEventListener('load', function(){{ var f = document.getElementById('f'); var doc = 'x'; try {{ doc = f.contentDocument === null ? 'null' : 'leak'; }} catch (e) {{ doc = e.name; }} var win = 'x'; try {{ var d = f.contentWindow.document; win = 'leak'; }} catch (e) {{ win = e.name; }} var loc = 'x'; try {{ loc = f.contentWindow.location.href; }} catch (e) {{ loc = e.name; }} document.getElementById('result').textContent = doc + ':' + win + ':' + loc; f.contentWindow.location = '/next'; }});\
         </script></body>",
        child_url.as_str()
    );
    let parent_server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(page.clone()),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(parent_server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let child = engine.frame_document(child_id).unwrap();
    assert!(child.js_enabled && child.js.is_some());
    let result = engine.dom().get_element_by_id("result").unwrap();
    assert_eq!(
        engine.dom().text_content(result),
        "null:SecurityError:SecurityError"
    );
    let child = engine.frame_document(child_id).unwrap();
    assert!(
        child.url.as_str().ends_with("/next"),
        "cross-origin location write navigates: {}",
        child.url
    );
    assert!(child.dom.get_element_by_id("next").is_some());
    let msg = engine.dom().get_element_by_id("msg").unwrap();
    assert_eq!(
        engine.dom().text_content(msg),
        format!("good:SecurityError|{child_origin}")
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn sandbox_without_scripts_static_and_allow_scripts_opaque_origin() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <p id=\"msgs\"></p>\
             <iframe id=\"static\" sandbox=\"\" src=\"/child\" style=\"width:200px;height:100px\"></iframe>\
             <iframe id=\"scripts\" sandbox=\"allow-scripts\" src=\"/child\" style=\"width:200px;height:100px\"></iframe>\
             <iframe id=\"same\" sandbox=\"allow-scripts allow-same-origin\" src=\"/child\" style=\"width:200px;height:100px\"></iframe>\
             <script>window.addEventListener('message', function(e){ var p=document.getElementById('msgs'); p.textContent = (p.textContent ? p.textContent + ';' : '') + e.data + '|' + e.origin; });</script>\
             </body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"msg\">orig</p><noscript><p id=\"nojs\">nojs</p></noscript>\
             <script>\
             document.getElementById('msg').textContent = 'ran';\
             var err = 'none'; try { parent.document; err = 'leak'; } catch (e) { err = e.name; }\
             var cookie = document.cookie; document.cookie = 'a=b';\
             try { localStorage.setItem('k', 'v'); } catch (e) {}\
             var stored = localStorage.getItem('k');\
             parent.postMessage(err + ':' + cookie + ':' + stored, '*');\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let ids = engine.frames().root_children().to_vec();
    assert_eq!(ids.len(), 3);
    let static_doc = engine.frame_document(ids[0]).unwrap();
    assert!(!static_doc.js_enabled);
    assert!(static_doc.js.is_none());
    assert_eq!(
        static_doc
            .dom
            .text_content(static_doc.dom.get_element_by_id("msg").unwrap()),
        "orig"
    );
    assert!(static_doc.dom.get_element_by_id("nojs").is_some());
    let scripts_doc = engine.frame_document(ids[1]).unwrap();
    assert!(scripts_doc.js_enabled && scripts_doc.js.is_some());
    assert_eq!(
        scripts_doc
            .dom
            .text_content(scripts_doc.dom.get_element_by_id("msg").unwrap()),
        "ran"
    );
    assert_eq!(scripts_doc.origin, browser_engine::FrameOrigin::Opaque);
    let same_doc = engine.frame_document(ids[2]).unwrap();
    assert!(same_doc.js_enabled && same_doc.js.is_some());
    assert!(matches!(
        same_doc.origin,
        browser_engine::FrameOrigin::Tuple(_)
    ));
    // Messages arrive asynchronously; deliver on tick.
    let _ = engine.tick(50);
    let msgs = engine.dom().get_element_by_id("msgs").unwrap();
    let text = engine.dom().text_content(msgs);
    let origin = {
        let raw = server.url("/").as_str().to_string();
        let authority = raw
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        format!("http://{authority}")
    };
    assert!(
        text.contains("SecurityError::null|null"),
        "opaque frame denied parent DOM/storage/cookie: {text}"
    );
    assert!(
        text.contains(&format!("leak::v|{origin}")),
        "allow-same-origin frame accesses parent and storage: {text}"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn fifth_js_frame_is_static() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <iframe src=\"/child\" style=\"width:50px;height:50px\"></iframe>\
             <iframe src=\"/child\" style=\"width:50px;height:50px\"></iframe>\
             <iframe src=\"/child\" style=\"width:50px;height:50px\"></iframe>\
             <iframe src=\"/child\" style=\"width:50px;height:50px\"></iframe>\
             <iframe src=\"/child\" style=\"width:50px;height:50px\"></iframe>\
             </body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"msg\">orig</p><script>document.getElementById('msg').textContent='ran';</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let ids = engine.frames().root_children().to_vec();
    assert_eq!(ids.len(), 5);
    let mut realms = 0;
    for id in &ids {
        let doc = engine.frame_document(*id).unwrap();
        if doc.js_enabled {
            realms += 1;
            assert!(doc.js.is_some());
            assert_eq!(
                doc.dom
                    .text_content(doc.dom.get_element_by_id("msg").unwrap()),
                "ran"
            );
        }
    }
    assert_eq!(realms, 4);
    let last = engine.frame_document(ids[4]).unwrap();
    assert!(!last.js_enabled);
    assert!(last.js.is_none());
    assert_eq!(
        last.dom
            .text_content(last.dom.get_element_by_id("msg").unwrap()),
        "orig"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_timeout_disables_realm_after_three_timeouts() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"msg\">start</p>\
             <script>while (true) {}</script>\
             <script>while (true) {}</script>\
             <script>while (true) {}</script>\
             <script>document.getElementById('msg').textContent = 'after';</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.js_disabled_for_load, "child JS disabled after timeouts");
    assert!(doc.js.is_none(), "child realm dropped");
    assert!(doc.js_timeout_count >= 3);
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("msg").unwrap()),
        "start"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_timer_and_postmessage_deliver_on_tick() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <p id=\"from-child\">none</p><p id=\"from-parent\">none</p>\
             <iframe id=\"f\" src=\"/child\" style=\"width:200px;height:100px\"></iframe>\
             <script>\
             window.addEventListener('message', function(e){ document.getElementById('from-child').textContent = e.data + ':' + (e.source === document.getElementById('f').contentWindow); });\
             window.addEventListener('load', function(){ document.getElementById('f').contentWindow.postMessage('parent-hello', '*'); });\
             </script></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"got\">none</p><script>\
             window.addEventListener('message', function(e){ document.getElementById('got').textContent = e.data + ':' + (e.source === parent); });\
             setTimeout(function(){ parent.postMessage('timer-hello', '*'); }, 20);\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    // Parent load listener posted to child; deliver on tick.
    let _ = engine.tick(100);
    let child = engine.frame_document(child_id).unwrap();
    assert_eq!(
        child
            .dom
            .text_content(child.dom.get_element_by_id("got").unwrap()),
        "parent-hello:true"
    );
    let _ = engine.tick(200);
    let from_child = engine.dom().get_element_by_id("from-child").unwrap();
    assert_eq!(engine.dom().text_content(from_child), "timer-hello:true");
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_dynamic_nested_iframe_syncs_and_click_listener_runs() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><p id=\"root-out\">none</p><iframe id=\"f\" src=\"/child\" style=\"display:block;width:300px;height:150px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><p id=\"out\">none</p>\
             <button id=\"btn\" style=\"display:block;width:100px;height:40px\">go</button>\
             <script>\
             document.getElementById('btn').addEventListener('click', function(){ document.getElementById('out').textContent = 'clicked'; parent.document.getElementById('root-out').textContent = 'from-child-click'; parent.postMessage('clicked', '*'); });\
             setTimeout(function(){ var f = document.createElement('iframe'); f.src = '/nested'; f.style.width='100px'; f.style.height='50px'; document.body.appendChild(f); }, 0);\
             </script></body>",
        ),
        "/nested" => TestResponse::html("<!doctype html><p id=\"nested\">nested</p>"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    // Click child button and verify child listener runs.
    let btn = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("btn")
        .unwrap();
    let (x, y) = child_center(&engine, child_id, btn);
    let _ = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    let child = engine.frame_document(child_id).unwrap();
    assert_eq!(
        child
            .dom
            .text_content(child.dom.get_element_by_id("out").unwrap()),
        "clicked"
    );
    // Tick runs child timer creating nested iframe; root resync loads it.
    let _ = engine.tick(100);
    assert_eq!(engine.frames().depth(child_id), 1);
    let nested = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| *id != child_id)
        .expect("nested frame loaded");
    assert_eq!(engine.frames().parent_of(nested), Some(child_id));
    let nested_doc = engine.frame_document(nested).unwrap();
    assert!(nested_doc.is_loaded());
    assert!(nested_doc.dom.get_element_by_id("nested").is_some());
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_location_navigation_and_history_map() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe name=\"child\" src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"first\">first</p><script>location.href = '/next';</script></body>",
        ),
        "/next" => TestResponse::html(
            "<!doctype html><body><p id=\"second\">second</p><script>document.getElementById('second').textContent='next-js';</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.url.as_str().ends_with("/next"), "url {}", doc.url);
    assert!(doc.dom.get_element_by_id("second").is_some());
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("second").unwrap()),
        "next-js"
    );
    assert_eq!(engine.snapshot().history_stack.len(), 1);
    let entry = engine.snapshot().history_stack[0].frames.clone();
    assert!(entry.iter().any(|f| f.url.as_str().ends_with("/next")));
}

#[cfg(feature = "js-engine")]
#[test]
fn child_window_parent_top_frames_and_frame_element() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><title>ParentTitle</title><body style=\"margin:0\">\
             <p id=\"p\">parent-text</p>\
             <iframe id=\"f\" name=\"child\" src=\"/child\" style=\"width:200px;height:100px\"></iframe>\
             <p id=\"result\">pending</p>\
             <script>window.addEventListener('load', function(){ var c=document.getElementById('f').contentWindow; document.getElementById('result').textContent = c.document.title + '|' + c.name; });</script>\
             </body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>ChildTitle</title><body><script>\
             var out = [];\
             out.push(window.parent === window.top ? 'same' : 'diff');\
             out.push(window.frameElement && window.frameElement.id === 'f' ? 'fe' : 'nofe');\
             out.push(parent.document.getElementById('p').textContent);\
             out.push(parent.document.title);\
             out.push(String(parent.frames.length));\
             out.push(parent.frames[0].location.pathname);\
             out.push(parent.frames['child'].location.pathname);\
             out.push(parent.frames[0] === window ? 'same-win' : 'diff-win');\
             parent.document.getElementById('p').textContent = out.join('|');\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let p = engine.dom().get_element_by_id("p").unwrap();
    assert_eq!(
        engine.dom().text_content(p),
        "same|fe|parent-text|ParentTitle|1|/child|/child|same-win"
    );
    let result = engine.dom().get_element_by_id("result").unwrap();
    assert_eq!(engine.dom().text_content(result), "ChildTitle|child");
}

#[cfg(feature = "js-engine")]
#[test]
fn parent_script_mutates_child_dom_with_remote_proxies() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <iframe id=\"f\" name=\"child\" src=\"/child\" style=\"display:block;width:240px;height:140px\"></iframe>\
             <script>window.addEventListener('load', function(){\
               var f=document.getElementById('f'); var c=f.contentDocument; var w=f.contentWindow;\
               var d=c.createElement('div'); d.id='added'; d.textContent='added-text'; d.style.color='#ff0000'; c.body.appendChild(d);\
               c.getElementById('child-msg').innerHTML='<span id=\"inner\">inner</span>';\
               c.body.classList.add('remote-class');\
               w.document.title='RemoteTitle';\
             });</script></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><title>Child</title><body style=\"margin:0\"><p id=\"child-msg\">child</p></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let child = engine.frame_document(child_id).unwrap();
    let added = child
        .dom
        .get_element_by_id("added")
        .expect("remote create/append");
    assert_eq!(child.dom.text_content(added), "added-text");
    assert_eq!(
        child.dom.get_attribute(added, "style"),
        Some("color: #ff0000")
    );
    assert!(child.dom.get_element_by_id("inner").is_some());
    assert_eq!(
        child
            .dom
            .get_attribute(child.dom.get_element_by_id("child-msg").unwrap(), "id"),
        Some("child-msg")
    );
    assert!(
        child
            .dom
            .text_content(child.dom.get_element_by_id("child-msg").unwrap())
            .contains("inner")
    );
    let body = child.dom.get_element_by_id("body");
    // body may not have an id; query body instead via tag.
    let body_id = child
        .dom
        .descendants(NodeId::ROOT)
        .into_iter()
        .find(|id| {
            child
                .dom
                .tag_name(*id)
                .is_some_and(|t| t.eq_ignore_ascii_case("body"))
        })
        .unwrap();
    let _ = body;
    assert_eq!(
        child.dom.get_attribute(body_id, "class"),
        Some("remote-class")
    );
    assert_eq!(child.title, "RemoteTitle");
    // Remote mutation should be reflected in child layout/display list after composition.
    assert!(child.layout.node_rect(added).is_some());
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_oom_disables_child_realm_only() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe>\
             <p id=\"root\">root</p><script>document.getElementById('root').textContent='root-js';</script></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"child\">before</p><script>var buf = new ArrayBuffer(12 * 1024 * 1024); document.getElementById('child').textContent='after';</script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    // Child heaps are unlimited by default; opt into the explicit 4 MiB cap
    // to exercise per-realm OOM isolation.
    config.javascript.frame_max_heap_mb = 4;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let child = engine.frame_document(child_id).unwrap();
    assert!(
        child.js_disabled_for_load || child.js.is_none(),
        "child realm dropped on OOM"
    );
    assert_eq!(
        child
            .dom
            .text_content(child.dom.get_element_by_id("child").unwrap()),
        "before"
    );
    let root = engine.dom().get_element_by_id("root").unwrap();
    assert_eq!(engine.dom().text_content(root), "root-js");
}

#[cfg(feature = "js-engine")]
#[test]
fn child_detached_preloader_and_visible_image_load_and_paint() {
    use browser_storage::JsMode;
    let png = std::fs::read(support::fixture_path("red.png")).unwrap();
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}</style>\
             <iframe name=\"child\" src=\"/child\" style=\"display:block;width:200px;height:100px;border:0\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}</style><body>\
             <img id=\"v\" width=\"20\" height=\"20\"><p id=\"out\">idle</p><script>\
             var pre = new Image();\
             pre.onload = function() {\
               document.getElementById('v').src = pre.src;\
               document.getElementById('out').textContent = 'loaded:' + pre.naturalWidth;\
             };\
             pre.src = '/red.png';\
             </script></body>",
        ),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let events = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let child = engine.frame_document(child_id).unwrap();
    let out = child.dom.get_element_by_id("out").unwrap();
    assert_eq!(child.dom.text_content(out), "loaded:2");
    assert!(!server.requests_for("/red.png").is_empty());
    let frame = last_frame(&events).unwrap();
    assert_eq!(
        pixel(&frame, 5, 5),
        [255, 0, 0, 255],
        "child detached preloader and visible image must paint"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn root_js_heap_is_reduced_while_child_realm_active() {
    use browser_storage::JsMode;
    let alloc_script = "<p id=\"res\">pending</p><script>\
         window.addEventListener('load', function(){\
           try { var buf = new ArrayBuffer(20 * 1024 * 1024); document.getElementById('res').textContent = 'allocated'; }\
           catch (e) { document.getElementById('res').textContent = 'oom'; }\
         });</script>";
    let noframe = format!("<!doctype html><body>{alloc_script}</body>");
    let withframe = format!(
        "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe>{alloc_script}</body>"
    );
    let server = TestServer::start(move |request| match request.path() {
        "/noframe" => TestResponse::html(noframe.clone()),
        "/withframe" => TestResponse::html(withframe.clone()),
        "/child" => TestResponse::html("<!doctype html><p>child</p>"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    // This test exercises the dynamic root/child pool split independently of
    // the default heap size.
    config.javascript.max_heap_mb = 32;
    let mut plain = make_engine(config.clone());
    let _ = plain.navigate(server.url("/noframe"), None);
    let plain_res = plain.dom().get_element_by_id("res").unwrap();
    assert_eq!(plain.dom().text_content(plain_res), "allocated");
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/withframe"), None);
    let res = engine.dom().get_element_by_id("res").unwrap();
    assert_ne!(engine.dom().text_content(res), "allocated");
}

#[cfg(feature = "js-engine")]
#[test]
fn child_external_defer_dynamic_scripts_and_csp() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><iframe id=\"f\" src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"out\">start</p>\
             <script src=\"/a.js\"></script>\
             <script defer src=\"/b.js\"></script>\
             <script>setTimeout(function(){ var s=document.createElement('script'); s.textContent=\"document.getElementById('out').textContent += ':dyn'\"; document.body.appendChild(s); }, 0);</script>\
             </body>",
        ),
        "/a.js" => TestResponse::bytes(
            b"document.getElementById('out').textContent = 'a';".to_vec(),
            "text/javascript",
        ),
        "/b.js" => TestResponse::bytes(
            b"document.getElementById('out').textContent += ':b';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config.clone());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("out").unwrap()),
        "a:b"
    );
    let _ = engine.tick(100);
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("out").unwrap()),
        "a:b:dyn"
    );

    // CSP script-src blocks external child scripts.
    let server = TestServer::start(|request| {
        match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"out\">start</p><script src=\"/blocked.js\"></script></body>",
        )
        .with_header("content-security-policy", "script-src 'none'"),
        "/blocked.js" => TestResponse::bytes(
            b"document.getElementById('out').textContent = 'ran';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("out").unwrap()),
        "start"
    );
    assert!(server.requests_for("/blocked.js").is_empty());
}

#[cfg(feature = "js-engine")]
#[test]
fn srcdoc_child_js_inherits_origin_and_base_url() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <p id=\"msg\">none</p>\
             <iframe id=\"f\" srcdoc=\"<p id='x'>orig</p><script>document.getElementById('x').textContent='srcdoc-js'; parent.postMessage(location.origin + '|' + document.baseURI, '*');</script>\" style=\"width:200px;height:100px\"></iframe>\
             <script>window.addEventListener('message', function(e){ document.getElementById('msg').textContent = e.data; });</script>\
             </body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let child = engine.frame_document(child_id).unwrap();
    assert!(child.js_enabled && child.js.is_some());
    assert_eq!(child.kind, browser_engine::FrameKind::Srcdoc);
    assert_eq!(child.url.as_str(), "about:srcdoc");
    assert!(matches!(
        child.origin,
        browser_engine::FrameOrigin::Tuple(_)
    ));
    assert_eq!(
        child
            .dom
            .text_content(child.dom.get_element_by_id("x").unwrap()),
        "srcdoc-js"
    );
    let msg = engine.dom().get_element_by_id("msg").unwrap();
    let text = engine.dom().text_content(msg);
    assert!(text.starts_with("http://"), "origin in message: {text}");
    assert!(text.ends_with("/page"), "base URI inherits parent: {text}");
}

#[cfg(feature = "js-engine")]
#[test]
fn child_module_scripts_load_imports() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"out\">start</p><script type=\"module\" src=\"/mod.js\"></script></body>",
        ),
        "/mod.js" => TestResponse::bytes(
            b"import { msg } from './dep.js'; document.getElementById('out').textContent = msg;"
                .to_vec(),
            "text/javascript",
        ),
        "/dep.js" => TestResponse::bytes(
            b"export const msg = 'module-ok';".to_vec(),
            "text/javascript",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("out").unwrap()),
        "module-ok"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn child_fetch_and_promise_microtasks_update_dom() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><p id=\"out\">none</p><script>\
             fetch('/data.txt').then(function(r){ return r.text(); }).then(function(t){ document.getElementById('out').textContent = t.trim(); });\
             </script></body>",
        ),
        "/data.txt" => TestResponse::bytes(b"fetched-data\n".to_vec(), "text/plain"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("out").unwrap()),
        "fetched-data"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn sandbox_child_js_top_navigation_requires_flag_and_activation() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <iframe id=\"blocked\" sandbox=\"allow-scripts\" src=\"/child\" style=\"display:block;width:200px;height:100px\"></iframe>\
             <iframe id=\"allowed\" sandbox=\"allow-scripts allow-top-navigation-by-user-activation\" src=\"/child\" style=\"display:block;width:200px;height:100px\"></iframe>\
             </body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><button id=\"b\" style=\"display:block;width:100px;height:40px\">go</button>\
             <script>document.getElementById('b').addEventListener('click', function(){ top.location.href = '/top'; });</script></body>",
        ),
        "/top" => TestResponse::html("<!doctype html><p id=\"top\">top</p>"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let ids = engine.frames().root_children().to_vec();
    assert_eq!(ids.len(), 2);
    let blocked_btn = engine
        .frame_document(ids[0])
        .unwrap()
        .dom
        .get_element_by_id("b")
        .unwrap();
    let (x, y) = child_center(&engine, ids[0], blocked_btn);
    let _ = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(engine.url().as_str().ends_with("/page"), "blocked top nav");
    let allowed_btn = engine
        .frame_document(ids[1])
        .unwrap()
        .dom
        .get_element_by_id("b")
        .unwrap();
    let (x, y) = child_center(&engine, ids[1], allowed_btn);
    let events = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineToUi::LoadStarted { .. })
                || matches!(e, EngineToUi::LoadFinished { .. }))
    );
    assert!(
        engine.url().as_str().ends_with("/top"),
        "allowed top nav: {}",
        engine.url()
    );
    assert!(engine.dom().get_element_by_id("top").is_some());
}

#[cfg(feature = "js-engine")]
#[test]
fn child_input_dispatches_input_events() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\"><iframe id=\"f\" src=\"/child\" style=\"display:block;width:240px;height:120px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body style=\"margin:0\">\
             <input id=\"i\" style=\"display:block;width:120px;height:30px\">\
             <p id=\"out\">none</p>\
             <script>document.getElementById('i').addEventListener('input', function(){ document.getElementById('out').textContent = document.getElementById('i').value; });</script>\
             </body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine.frames().root_children()[0];
    let input = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("i")
        .unwrap();
    let (x, y) = child_center(&engine, child_id, input);
    let _ = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    let _ = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: "abc".to_string(),
    });
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.dom
            .text_content(doc.dom.get_element_by_id("out").unwrap()),
        "abc"
    );
}

fn display_list_contains_arc(list: &DisplayList, target: &Arc<DisplayList>) -> bool {
    list.items().iter().any(|item| match item {
        DisplayItem::SubList(sub) => {
            Arc::ptr_eq(sub, target) || display_list_contains_arc(sub, target)
        }
        _ => false,
    })
}

fn display_list_has_sticky(list: &DisplayList) -> bool {
    list.items().iter().any(|item| match item {
        DisplayItem::PushSticky { .. } => true,
        DisplayItem::SubList(sub) => display_list_has_sticky(sub),
        _ => false,
    })
}

#[test]
fn nested_frames_compress_display_lists_render_hit_and_compose_sticky_overlay() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:300px;height:220px;border:0}</style>\
             <iframe name=\"mid\" src=\"/mid\"></iframe>",
        ),
        "/mid" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#eeeeee}\
             iframe{display:block;margin-left:40px;margin-top:30px;width:200px;height:120px;border:0}\
             #midsticky{position:sticky;top:0;height:20px;background:#cc00cc}\
             #midtall{height:500px}</style>\
             <div id=\"midsticky\"></div>\
             <iframe name=\"leaf\" src=\"/leaf\"></iframe><div id=\"midtall\"></div>",
        ),
        "/leaf" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#ffffff}\
             #header{position:sticky;top:0;height:24px;background:#cc0000}\
             #link{display:block;height:60px;background:#00ff00;color:#ffffff}\
             #tall{height:400px;background:#00ff00}</style>\
             <div id=\"header\"></div><a id=\"link\" href=\"/next\">leaf link</a>\
             <div id=\"tall\"></div>",
        ),
        "/next" => TestResponse::html("<!doctype html><p id=\"next\">next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    let mid_id = frame_id_by_name(&engine, "mid");
    let leaf_id = frame_id_by_name(&engine, "leaf");
    assert_eq!(engine.frames().parent_of(leaf_id), Some(mid_id));

    // Non-leaf frame own items are compressed into SubList segments and the
    // composed root list embeds those segments via Arc without item cloning.
    let mid_doc = engine.frame_document(mid_id).unwrap();
    let mid_segments: Vec<Arc<DisplayList>> = mid_doc
        .display_list
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::SubList(sub) => Some(sub.clone()),
            _ => None,
        })
        .collect();
    assert!(
        mid_doc
            .display_list
            .items()
            .iter()
            .any(|item| matches!(item, DisplayItem::DrawFrame { .. })),
        "mid frame owns a nested DrawFrame"
    );
    assert!(
        !mid_segments.is_empty(),
        "non-leaf frame own items must be compressed into SubList segments"
    );
    assert!(
        mid_segments
            .iter()
            .any(|segment| display_list_contains_arc(engine.display_list(), segment)),
        "root composition must reuse non-leaf frame segments via Arc"
    );
    assert!(
        display_list_has_sticky(engine.display_list()),
        "nested sticky overlay must remain reachable through compressed SubLists"
    );

    // Nested rendering: mid sticky header purple, leaf sticky header red, leaf
    // link green.
    assert_eq!(pixel(&initial, 10, 10), [0xcc, 0, 0xcc, 255]);
    assert_eq!(pixel(&initial, 50, 60), [0xcc, 0, 0, 255]);
    assert_eq!(pixel(&initial, 50, 100), [0, 255, 0, 255]);

    // Nested hit testing maps root coordinates into the leaf frame.
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 90.0,
        y: 80.0,
    });
    let hover_url = has_event(&moved, |event| match event {
        EngineToUi::HoverUrlChanged { url, .. } => Some(url.clone()),
        _ => None,
    });
    assert_eq!(hover_url, Some(Some(server.url("/next"))));

    // Wheel over the leaf scrolls the leaf; its sticky header stays pinned
    // through the nested overlay composition.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    let frame = last_frame(&scrolled).expect("nested scroll frame");
    let leaf_scroll = engine.frame_document(leaf_id).unwrap().scroll.y;
    assert!(leaf_scroll > 0.0, "leaf frame should scroll: {leaf_scroll}");
    assert_eq!(
        pixel(&frame, 50, 60),
        [0xcc, 0, 0, 255],
        "nested sticky header must stay pinned after leaf scroll"
    );
    assert_eq!(
        pixel(&frame, 50, 100),
        [0, 255, 0, 255],
        "leaf content below the sticky header stays green"
    );

    // Wheel over the non-leaf mid frame scrolls it; the mid sticky header is
    // painted from a compressed SubList segment and must stay pinned.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 270.0,
        y: 100.0,
    });
    let _ = engine.tick(2_000);
    let mid_scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    let mid_frame = last_frame(&mid_scroll).expect("mid scroll frame");
    let mid_scrolled = engine.frame_document(mid_id).unwrap().scroll.y;
    assert!(
        mid_scrolled > 0.0,
        "mid frame should scroll: {mid_scrolled}"
    );
    assert_eq!(
        pixel(&mid_frame, 10, 10),
        [0xcc, 0, 0xcc, 255],
        "sticky header inside a compressed non-leaf frame segment must stay pinned"
    );
}

fn frame_matches_full_render(engine: &PageEngine, frame: &browser_common::RenderedFrame) -> bool {
    let scale = engine.scale_factor();
    let zoom = engine.zoom();
    let scroll = engine.scroll();
    let phys_x = (scroll.x * zoom * scale).round();
    let phys_y = (scroll.y * zoom * scale).round();
    let snapped = Point::new(phys_x / scale, phys_y / scale);
    let mut raster = Rasterizer::new();
    let reference = raster.render(
        engine.display_list(),
        engine.viewport(),
        snapped,
        scale,
        Color::WHITE,
    );
    frame.pixels == reference.pixels
}

fn nested_frame_point_to_root_viewport(
    engine: &PageEngine,
    frame: FrameId,
    point: Point,
) -> (f32, f32) {
    let mut current = frame;
    let mut mapped = point;
    loop {
        let doc = engine.frame_document(current).unwrap();
        let owner = doc.owner_node.unwrap();
        let parent = doc.parent.unwrap_or(FrameId::ROOT);
        mapped = Point::new(mapped.x - doc.scroll.x, mapped.y - doc.scroll.y);
        let (parent_layout, viewport) = if parent == FrameId::ROOT {
            (
                engine.layout(),
                browser_layout::VisualViewport::root(engine.scroll()),
            )
        } else {
            let parent_doc = engine.frame_document(parent).unwrap();
            (
                &parent_doc.layout,
                browser_layout::VisualViewport::frame(parent_doc.scroll),
            )
        };
        mapped = parent_layout
            .frame_content_matrix(owner, viewport)
            .unwrap()
            .transform_point(mapped);
        if parent == FrameId::ROOT {
            let scroll = engine.scroll();
            let zoom = engine.zoom();
            return ((mapped.x - scroll.x) * zoom, (mapped.y - scroll.y) * zoom);
        }
        current = parent;
    }
}

#[test]
fn nested_frames_inside_open_scopes_compress_and_render_identically() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:320px;height:240px;border:0}</style>\
             <iframe name=\"mid\" src=\"/mid\"></iframe>",
        ),
        "/mid" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#ddd}\
             #scoped{width:260px;height:140px;overflow:hidden;\
                     transform:translate(12px,8px);opacity:0.95;background:#eeeeee}\
             #sticky{position:sticky;top:0;height:22px;background:#cc00cc}\
             #sticky iframe{display:block;width:120px;height:18px;border:0}\
             #scoped>iframe{display:block;width:200px;height:90px;border:0;margin:4px}\
             #fixed{position:fixed;left:270px;top:8px;width:36px;height:36px}\
             #fixed iframe{display:block;width:36px;height:36px;border:0}\
             #tall{height:500px}</style>\
             <div id=\"scoped\"><div id=\"sticky\">\
             <iframe name=\"stickyleaf\" src=\"/stickyleaf\"></iframe></div>\
             <iframe name=\"leaf\" src=\"/leaf\"></iframe></div>\
             <div id=\"fixed\"><iframe name=\"fixedleaf\" src=\"/fixedleaf\"></iframe></div>\
             <div id=\"tall\"></div>",
        ),
        "/leaf" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #l{display:block;width:80px;height:30px;background:#00ff00}\
             #red{width:120px;height:40px;background:#ff0000}\
             #text{font-size:14px;color:#000}</style>\
             <a id=\"l\" href=\"/next\">l</a><div id=\"red\"></div>\
             <div id=\"text\">leaf text</div>",
        ),
        "/stickyleaf" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#ffee00}\
             </style>sticky",
        ),
        "/fixedleaf" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#0000ff}\
             </style>fixed",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let load = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&load).expect("load frame");
    let mid_id = frame_id_by_name(&engine, "mid");
    let leaf_id = frame_id_by_name(&engine, "leaf");
    let sticky_id = frame_id_by_name(&engine, "stickyleaf");
    let fixed_id = frame_id_by_name(&engine, "fixedleaf");
    assert_eq!(engine.frames().parent_of(leaf_id), Some(mid_id));

    // The mid frame's own display list has DrawFrames inside open clip,
    // transform, opacity, sticky and fixed scopes; compression must split it
    // into balanced SubList segments and keep every frame wrapped.
    let mid_doc = engine.frame_document(mid_id).unwrap();
    let mid_segments: Vec<Arc<DisplayList>> = mid_doc
        .display_list
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::SubList(sub) => Some(sub.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !mid_segments.is_empty(),
        "mid frame inside open scopes must still be compressed"
    );
    assert!(
        mid_doc
            .display_list
            .items()
            .iter()
            .any(|item| matches!(item, DisplayItem::DrawFrame { .. })),
        "mid frame owns nested DrawFrames"
    );
    assert!(
        mid_doc
            .display_list
            .items()
            .iter()
            .any(|item| matches!(item, DisplayItem::PushOpacity { .. })),
        "opacity scope wraps a nested frame"
    );
    assert!(
        mid_segments
            .iter()
            .any(|segment| display_list_contains_arc(engine.display_list(), segment)),
        "root composition must reuse compressed mid segments via Arc"
    );
    let leaf_doc = engine.frame_document(leaf_id).unwrap();
    assert!(
        display_list_contains_arc(engine.display_list(), &leaf_doc.display_list),
        "leaf frame display list must be embedded via Arc"
    );
    assert!(display_list_has_sticky(engine.display_list()));
    let _ = (sticky_id, fixed_id);

    assert!(
        frame_matches_full_render(&engine, &frame),
        "compressed open-scope frame composition must match full render"
    );

    // Hit testing through the scoped/compressed nested frame still resolves
    // the leaf link.
    let leaf_node = engine
        .frame_document(leaf_id)
        .unwrap()
        .dom
        .get_element_by_id("l")
        .unwrap();
    let leaf_rect = engine
        .frame_document(leaf_id)
        .unwrap()
        .layout
        .node_rect(leaf_node)
        .unwrap();
    let (x, y) = nested_frame_point_to_root_viewport(
        &engine,
        leaf_id,
        Point::new(
            leaf_rect.x + leaf_rect.width / 2.0,
            leaf_rect.y + leaf_rect.height / 2.0,
        ),
    );
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    let hover_url = has_event(&moved, |event| match event {
        EngineToUi::HoverUrlChanged { url, .. } => Some(url.clone()),
        _ => None,
    });
    assert_eq!(hover_url, Some(Some(server.url("/next"))));

    // Scrolling the mid frame keeps the sticky overlay and compressed child
    // frames pixel-identical to a full render.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 40.0,
        y: 200.0,
    });
    let _ = engine.tick(2_000);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 80.0,
    });
    let scroll_frame = last_frame(&scrolled).expect("scoped mid scroll frame");
    assert!(
        frame_matches_full_render(&engine, &scroll_frame),
        "scrolled open-scope frame composition must match full render"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn child_script_top_location_navigates_root() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><body><iframe src=\"/child\" style=\"width:200px;height:100px\"></iframe></body>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><body><script>top.location.href = '/top';</script></body>",
        ),
        "/top" => TestResponse::html("<!doctype html><p id=\"top\">top</p>"),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    let events = engine.navigate(server.url("/page"), None);
    assert!(
        engine.url().as_str().ends_with("/top"),
        "url {}",
        engine.url()
    );
    assert!(engine.dom().get_element_by_id("top").is_some());
    let finished = has_event(&events, |event| match event {
        EngineToUi::LoadFinished { final_url, .. } if final_url.as_str().ends_with("/top") => {
            Some(())
        }
        _ => None,
    });
    assert!(finished.is_some(), "top navigation events delivered");
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_scroll_under_root_transform_preserves_root_tiles() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #wrap{width:300px;transform:rotate(3deg) translate(8px,6px)}\
             iframe{display:block;width:240px;height:150px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <div id=\"wrap\"><iframe name=\"child\" src=\"/child\"></iframe></div>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #scroller{width:200px;height:80px;overflow:auto;background:#eeeeee}\
             #scroller-inner{height:400px;background:#ccddee}\
             #ctall{height:1200px;background:#ddccff}</style>\
             <body><div id=\"scroller\"><div id=\"scroller-inner\"></div></div>\
             <div id=\"ctall\"></div><script>\
             setTimeout(function(){\
               document.getElementById('scroller').scrollTop = 60;\
               document.documentElement.scrollTop = 120;\
             }, 10);\
             </script></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = frame_id_by_name(&engine, "child");

    // Populate offscreen root tiles.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let root_epoch = engine.layout().layout_epoch();

    // First tick establishes the child timer origin; the second fires the
    // 10 ms scroll timer.
    let _ = engine.tick(100);
    let tick = engine.tick(200);
    let frame = last_frame(&tick).expect("child JS scroll frame");
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(doc.scroll.y, 120.0, "child document JS scroll applied");
    let scroller = doc.dom.get_element_by_id("scroller").unwrap();
    assert_eq!(
        doc.inner_scroll
            .get(&scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        60.0,
        "child inner-container JS scroll applied"
    );
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert!(
        frame_matches_full_render(&engine, &frame),
        "child JS scroll under root transform must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.fallback_frames, before.fallback_frames,
        "child JS scroll under root transform must stay on the tile path"
    );

    // Offscreen root tiles outside the transformed iframe stay cached.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("root scroll after child JS scroll");
    assert!(
        frame_matches_full_render(&engine, &down_frame),
        "root scroll after child JS scroll must match full render"
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after.tile_hits,
        "child JS scroll under root transform must preserve offscreen root tiles: {after:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after.tiles_rendered;
    assert!(
        rendered <= 8,
        "child JS scroll under root transform should not re-render offscreen root tiles, got {rendered}"
    );
}

#[cfg(feature = "js-engine")]
#[test]
fn child_js_focus_change_preserves_root_tiles_and_parity() {
    use browser_storage::JsMode;
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe id=\"f\" name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>\
             <script>\
             setTimeout(function(){\
               var f = document.getElementById('f');\
               var c = f && f.contentDocument;\
               if (c) { var el = c.getElementById('field'); if (el) el.focus(); }\
             }, 10);\
             </script>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #field{display:block;width:140px;height:24px}\
             #ctall{height:800px}</style>\
             <body><input id=\"field\"><div id=\"ctall\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let mut engine = make_engine(config);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = frame_id_by_name(&engine, "child");
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let root_epoch = engine.layout().layout_epoch();
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();

    // First tick establishes the child timer origin; the second fires the
    // 10 ms focus timer.
    let _ = engine.tick(100);
    let _ = engine.tick(200);
    let field = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("field")
        .unwrap();
    assert_eq!(engine.focused_frame(), child_id);
    assert_eq!(
        engine.frame_document(child_id).unwrap().focused,
        Some(field),
        "child JS focus must apply"
    );
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_ne!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch,
        "child focus change relayouts the child"
    );

    // A root scroll paint after the focus change must match a full render.
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1.0,
    });
    let frame = last_frame(&scrolled).expect("paint after child JS focus");
    assert!(
        frame_matches_full_render(&engine, &frame),
        "child JS focus change must match full render"
    );
    let after_focus = engine.scroll_tile_stats();

    // Offscreen root tiles survive the focus change.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1199.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after child JS focus");
    assert!(
        frame_matches_full_render(&engine, &down_frame),
        "scroll after child JS focus must match full render"
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_focus.tile_hits,
        "child JS focus change must preserve offscreen tiles: {after_focus:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_focus.tiles_rendered;
    assert!(
        rendered <= 8,
        "child JS focus change should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn child_navigation_preserves_offscreen_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:260px;height:120px;border:0}\
             #tall{height:2400px;background:#eeeeee}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#00ff00}</style>\
             <a id=\"go\" href=\"/next\" style=\"display:block;width:260px;height:120px\">go</a>",
        ),
        "/next" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#ff0000}</style>\
             <div style=\"width:260px;height:120px\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let mut engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config).with_viewport(Size::new(320.0, 240.0)),
    );
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let child_id = frame_id_by_name(&engine, "child");
    let root_epoch = engine.layout().layout_epoch();

    // Populate offscreen root tiles, then return to the top.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(frame_matches_full_render(
        &engine,
        &last_frame(&down).unwrap()
    ));
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(frame_matches_full_render(
        &engine,
        &last_frame(&up).unwrap()
    ));

    let before = engine.scroll_tile_stats();
    let go = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("go")
        .unwrap();
    let (x, y) = child_center(&engine, child_id, go);
    let click = click_at(&mut engine, x, y, MouseButton::Left, Modifiers::NONE);
    assert!(
        click
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "child navigation must emit a composed frame"
    );
    let doc = engine.frame_document(child_id).unwrap();
    assert!(
        doc.url.as_str().ends_with("/next"),
        "child should navigate to /next, got {}",
        doc.url
    );
    assert_eq!(
        engine.layout().layout_epoch(),
        root_epoch,
        "child navigation must not relayout the root document"
    );
    let frame = last_frame(&click).expect("child navigation frame");
    assert!(
        frame_matches_full_render(&engine, &frame),
        "child navigation frame must match a full render"
    );
    assert_eq!(
        pixel(&frame, 100, 60),
        [255, 0, 0, 255],
        "navigated child content should be painted"
    );
    let after_nav = engine.scroll_tile_stats();
    assert_eq!(
        after_nav.tiles_seeded, before.tiles_seeded,
        "partial child navigation must not seed tiles"
    );

    // Offscreen root tiles outside the child viewport survive navigation.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1199.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after child navigation");
    assert!(
        frame_matches_full_render(&engine, &down_frame),
        "scroll after child navigation must match full render"
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_nav.tile_hits,
        "child navigation must preserve offscreen tiles: {after_nav:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_nav.tiles_rendered;
    assert!(
        rendered <= 8,
        "child navigation should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn lazy_frame_load_preserves_offscreen_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:200px;height:100px;border:0}\
             #spacer{height:2000px;background:#eeeeee}#tall{height:2200px;background:#eeeeee}\
             </style><div id=\"spacer\"></div>\
             <iframe name=\"lazy\" loading=\"lazy\" src=\"/lazy\"></iframe><div id=\"tall\"></div>",
        ),
        "/lazy" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#00ff00}</style>\
             <div style=\"width:200px;height:100px;background:#00ff00\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let mut engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config).with_viewport(Size::new(320.0, 240.0)),
    );
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let child_id = frame_id_by_name(&engine, "lazy");
    assert_eq!(
        engine.frame_document(child_id).unwrap().load,
        browser_engine::FrameLoadState::LazyDeferred
    );
    let root_epoch = engine.layout().layout_epoch();

    let far = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(frame_matches_full_render(
        &engine,
        &last_frame(&far).unwrap()
    ));
    assert!(
        server.requests_for("/lazy").is_empty(),
        "lazy frame must not fetch before it is near the viewport"
    );
    let back = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(frame_matches_full_render(
        &engine,
        &last_frame(&back).unwrap()
    ));

    // Scrolling near the lazy frame loads it; the frame viewport is partially
    // invalidated while offscreen root tiles stay cached.
    let near = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1800.0,
    });
    let near_frame = last_frame(&near).expect("lazy load scroll frame");
    assert_eq!(server.requests_for("/lazy").len(), 1);
    assert!(engine.frame_document(child_id).unwrap().is_loaded());
    assert_eq!(
        engine.layout().layout_epoch(),
        root_epoch,
        "lazy frame load must not relayout the root document"
    );
    assert!(
        frame_matches_full_render(&engine, &near_frame),
        "lazy frame load frame must match a full render"
    );
    assert_eq!(
        pixel(&near_frame, 50, 220),
        [0, 255, 0, 255],
        "lazy frame content should paint once loaded"
    );
    let after_load = engine.scroll_tile_stats();

    let back_near = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -600.0,
    });
    let back_frame = last_frame(&back_near).expect("scroll after lazy load");
    assert!(
        frame_matches_full_render(&engine, &back_frame),
        "scroll after lazy load must match full render"
    );
    let after_back = engine.scroll_tile_stats();
    assert!(
        after_back.tile_hits > after_load.tile_hits,
        "lazy load must preserve offscreen tiles: {after_load:?} -> {after_back:?}"
    );
    let rendered = after_back.tiles_rendered - after_load.tiles_rendered;
    assert!(
        rendered <= 8,
        "lazy load should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn offscreen_child_trim_rebuild_preserves_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:200px;height:100px;border:0}\
             #spacer{height:2000px;background:#eeeeee}#tall{height:2200px;background:#eeeeee}\
             </style><div id=\"spacer\"></div>\
             <iframe name=\"far\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#00ff00}</style>\
             <div style=\"width:200px;height:100px;background:#00ff00\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let mut engine = make_engine_with_config(
        config.clone(),
        EngineConfig::from_config(config)
            .with_viewport(Size::new(320.0, 240.0))
            .with_offscreen_frame_trim_ms(0),
    );
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let child_id = frame_id_by_name(&engine, "far");
    assert!(engine.frame_document(child_id).unwrap().display_list_valid);

    let tick = engine.tick(1_000);
    assert!(tick.is_empty() || last_frame(&tick).is_some());
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .display_list
            .is_empty(),
        "offscreen child display list should be trimmed"
    );
    assert!(!engine.frame_document(child_id).unwrap().display_list_valid);

    // Populate offscreen root tiles while the child stays trimmed/offscreen.
    let far = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let far_frame = last_frame(&far).expect("scroll while child trimmed");
    assert!(frame_matches_full_render(&engine, &far_frame));
    assert!(
        engine
            .frame_document(child_id)
            .unwrap()
            .display_list
            .is_empty(),
        "offscreen child must stay trimmed"
    );
    let back = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(frame_matches_full_render(
        &engine,
        &last_frame(&back).unwrap()
    ));

    // Scrolling the trimmed child into view rebuilds its display list and
    // invalidates only the mapped child viewport tiles.
    let near = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1800.0,
    });
    let near_frame = last_frame(&near).expect("trim rebuild scroll frame");
    assert!(
        engine.frame_document(child_id).unwrap().display_list_valid,
        "visible child display list must rebuild"
    );
    assert!(
        frame_matches_full_render(&engine, &near_frame),
        "trim rebuild frame must match a full render"
    );
    assert_eq!(
        pixel(&near_frame, 50, 220),
        [0, 255, 0, 255],
        "rebuilt child content should paint"
    );
    let after_rebuild = engine.scroll_tile_stats();

    let back_near = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -600.0,
    });
    let back_frame = last_frame(&back_near).expect("scroll after trim rebuild");
    assert!(
        frame_matches_full_render(&engine, &back_frame),
        "scroll after trim rebuild must match full render"
    );
    let after_back = engine.scroll_tile_stats();
    assert!(
        after_back.tile_hits > after_rebuild.tile_hits,
        "trim rebuild must preserve offscreen tiles: {after_rebuild:?} -> {after_back:?}"
    );
    let rendered = after_back.tiles_rendered - after_rebuild.tiles_rendered;
    assert!(
        rendered <= 8,
        "trim rebuild should not re-render offscreen tiles, got {rendered}"
    );
}
