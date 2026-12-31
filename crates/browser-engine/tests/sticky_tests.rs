#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{
    Color, EngineToUi, Modifiers, MouseButton, Point, RenderedFrame, Size, TabId, UiToEngine,
};
use browser_engine::{EngineConfig, PageEngine};
use browser_gfx::Rasterizer;
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_net, pixel};

fn tab() -> TabId {
    TabId(1)
}

fn sticky_page_html() -> String {
    r##"<!doctype html><title>Sticky</title><style>
html,body{margin:0;padding:0;background:#ffffff}
body{display:flex;flex-direction:column}
#header{position:sticky;top:0;z-index:100;height:40px;background:#cc0000}
#main{display:flex;flex-direction:row;align-items:flex-start}
#side{flex:0 0 120px;height:500px;padding-top:110px;background:#ffffff}
#side-inner{position:sticky;top:100px;height:60px;background:#00aa00}
#content{flex:1 0 160px;height:1600px;background:#eeeeee}
#target-spacer{height:900px}
#target{margin:0;height:40px}
#toc-wrap{flex:0 0 120px;height:600px;padding-top:110px;background:#ffffff}
#toc{position:sticky;top:100px;height:150px;background:#0000cc}
#toc-link{display:block;height:30px}
#to-top{position:fixed;right:10px;bottom:15px;width:40px;height:20px;background:#ff00ff}
</style></head><body>
<header id="header"><a id="home-link" href="#top"></a></header>
<div id="main">
  <aside id="side"><div id="side-inner"></div></aside>
  <div id="content"><div id="target-spacer"></div><h2 id="target"></h2></div>
  <aside id="toc-wrap"><div id="toc"><a id="toc-link" href="#target"></a></div></aside>
</div>
<a id="to-top" href="#top"></a>
</body></html>"##
        .to_string()
}

fn sticky_server() -> TestServer {
    let html = sticky_page_html();
    TestServer::start(move |request| match request.path() {
        "/sticky" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    })
}

fn make_engine(viewport: Size, scale: f32, zoom: f32) -> PageEngine {
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(viewport)
        .with_scale_factor(scale)
        .with_zoom(zoom);
    PageEngine::new(TabId(1), cfg, net, None)
}

fn scroll_by(engine: &mut PageEngine, dy: f32) -> Vec<EngineToUi> {
    engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: dy,
    })
}

fn snapped_scroll(engine: &PageEngine) -> Point {
    let scale = if engine.scale_factor().is_finite() && engine.scale_factor() > 0.0 {
        engine.scale_factor()
    } else {
        1.0
    };
    let zoom = engine.zoom();
    let phys_x = (engine.scroll().x * zoom * scale).round();
    let phys_y = (engine.scroll().y * zoom * scale).round();
    Point::new(phys_x / scale, phys_y / scale)
}

fn reference_frame(engine: &PageEngine) -> RenderedFrame {
    let mut raster = Rasterizer::new();
    raster.render(
        engine.display_list(),
        engine.viewport(),
        snapped_scroll(engine),
        engine.scale_factor(),
        Color::WHITE,
    )
}

fn assert_frames_equal(engine: &PageEngine, frame: &RenderedFrame, label: &str) {
    let reference = reference_frame(engine);
    assert_eq!(
        (frame.width, frame.height),
        (reference.width, reference.height),
        "{label}: frame dimensions differ"
    );
    assert!(frame.is_valid(), "{label}: invalid frame");
    if frame.pixels != reference.pixels {
        let mismatch = frame
            .pixels
            .iter()
            .zip(reference.pixels.iter())
            .position(|(a, b)| a != b);
        panic!(
            "{label}: frame differs from full render at byte {mismatch:?} (scroll {:?}, zoom {}, scale {})",
            engine.scroll(),
            engine.zoom(),
            engine.scale_factor()
        );
    }
}

#[test]
fn sticky_header_sidebar_and_toc_stay_fixed_and_clickable_while_scrolling() {
    let server = sticky_server();
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0, 1.0);
    let events = engine.navigate(server.url("/sticky"), None);
    let frame = last_frame(&events).expect("load frame");

    // Normal-flow layout positions.
    let hdr_node = engine.dom().get_element_by_id("header").unwrap();
    let side_node = engine.dom().get_element_by_id("side-inner").unwrap();
    let toc_node = engine.dom().get_element_by_id("toc").unwrap();
    let hdr_rect = engine.layout().node_rect(hdr_node).unwrap();
    let side_rect = engine.layout().node_rect(side_node).unwrap();
    let toc_rect = engine.layout().node_rect(toc_node).unwrap();
    assert_eq!((hdr_rect.y, hdr_rect.height), (0.0, 40.0));
    assert_eq!((side_rect.y, side_rect.height), (150.0, 60.0));
    assert_eq!((toc_rect.y, toc_rect.height), (150.0, 150.0));
    let sticky = engine.layout().sticky_boxes();
    let side_meta = sticky.iter().find(|s| s.node == side_node).unwrap();
    assert_eq!(side_meta.insets.top, Some(100.0));
    assert_eq!(side_meta.containing_rect.y, 150.0);
    assert_eq!(side_meta.containing_rect.height, 500.0);
    assert!(engine.layout().has_overlay());

    // At scroll 0 the sticky boxes render at their normal-flow positions and
    // the fixed box renders at the viewport corner.
    assert_eq!(pixel(&frame, 200, 20), [0xcc, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 160), [0, 0xaa, 0, 255]);
    assert_eq!(pixel(&frame, 330, 160), [0, 0, 0xcc, 255]);
    assert_eq!(pixel(&frame, 370, 275), [0xff, 0, 0xff, 255]);

    // Scroll 100px through the tile cache: sticky boxes move to their sticky
    // positions while the fixed box stays put and tiles do not duplicate the
    // overlay at the normal-flow position.
    let events = scroll_by(&mut engine, 100.0);
    let frame = last_frame(&events).expect("scroll frame");
    let stats = engine.scroll_tile_stats();
    assert_eq!(stats.tile_frames, 1);
    assert_eq!(stats.fallback_frames, 0);
    assert_eq!(stats.tiles_seeded, 0);
    assert!(stats.tiles_rendered > 0);
    assert_frames_equal(&engine, &frame, "scroll 100");
    assert_eq!(pixel(&frame, 200, 20), [0xcc, 0, 0, 255]);
    // Sidebar visual viewport y = 100..160; its normal-flow position would be
    // viewport y = 50..110, so y = 60 must not contain a duplicate.
    assert_eq!(pixel(&frame, 10, 120), [0, 0xaa, 0, 255]);
    assert_eq!(pixel(&frame, 10, 60), [255, 255, 255, 255]);
    // TOC visual viewport y = 100..250; no duplicate at normal-flow y = 50.
    assert_eq!(pixel(&frame, 330, 120), [0, 0, 0xcc, 255]);
    assert_eq!(pixel(&frame, 330, 60), [255, 255, 255, 255]);
    // Fixed `.to-top` remains at the viewport bottom-right.
    assert_eq!(pixel(&frame, 370, 275), [0xff, 0, 0xff, 255]);

    // Scroll to 500px: the sidebar's containing block bottom clamps its sticky
    // offset to 440, moving it up to viewport y = 90..150.
    let events = scroll_by(&mut engine, 400.0);
    let frame = last_frame(&events).expect("scroll 500 frame");
    assert_eq!(engine.scroll().y, 500.0);
    assert_eq!(engine.scroll_tile_stats().fallback_frames, 0);
    assert_frames_equal(&engine, &frame, "scroll 500");
    assert_eq!(pixel(&frame, 10, 95), [0, 0xaa, 0, 255]);
    assert_ne!(pixel(&frame, 10, 155), [0, 0xaa, 0, 255]);
    assert_eq!(pixel(&frame, 200, 20), [0xcc, 0, 0, 255]);
    assert_eq!(pixel(&frame, 370, 275), [0xff, 0, 0xff, 255]);

    // Click the sticky TOC link at its visual (sticky) position while scrolled.
    // Its normal-flow position is off-screen above the viewport.
    // Stay clear of the overlay page scrollbar on the right edge.
    let mut click = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 380.0,
        y: 115.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    click.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 380.0,
        y: 115.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    assert!(
        click.iter().any(|event| matches!(
            event,
            EngineToUi::LoadFinished {
                same_document: true,
                ..
            }
        )),
        "sticky TOC click must navigate the fragment: {click:?}"
    );
    assert_eq!(engine.url().fragment(), Some("target"));
    // Anchor scroll offsets by the sticky header height (40): target y 940 - 40.
    assert_eq!(engine.scroll().y, 900.0);
    let frame = last_frame(&click).expect("fragment frame");
    assert_eq!(pixel(&frame, 200, 20), [0xcc, 0, 0, 255]);
    assert_eq!(pixel(&frame, 130, 50), [0xee, 0xee, 0xee, 255]);
}

#[test]
fn initial_fragment_scroll_lands_below_sticky_header() {
    let server = sticky_server();
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0, 1.0);
    let mut url = server.url("/sticky");
    url.set_fragment(Some("target"));
    let events = engine.navigate(url, None);
    let frame = last_frame(&events).expect("fragment load frame");
    assert_eq!(engine.scroll().y, 900.0);
    assert_eq!(pixel(&frame, 200, 20), [0xcc, 0, 0, 255]);
    assert_eq!(pixel(&frame, 130, 50), [0xee, 0xee, 0xee, 255]);
}

#[test]
fn cached_sticky_overlay_with_text_and_translucency_matches_full_render() {
    let html = r##"<!doctype html><title>Sticky Text</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#header{position:sticky;top:0;height:48px;background:#b41e1e;color:#ffffff;font-size:18px}
#side{position:fixed;right:12px;bottom:12px;width:120px;height:40px;background:transparent;color:#000000;font-size:14px}
#content{height:1800px;background:#f2f2f2}
</style></head><body>
<div id="header">Sticky header text overlay</div>
<div id="side">fixed text</div>
<div id="content">static content</div>
</body></html>"##
        .to_string();
    let server = TestServer::start(move |request| match request.path() {
        "/sticky-text" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(420.0, 280.0), 1.0, 1.0);
    let events = engine.navigate(server.url("/sticky-text"), None);
    assert!(last_frame(&events).is_some());
    for (index, dy) in [60.0_f32, 80.0, 120.0, 200.0, -90.0]
        .into_iter()
        .enumerate()
    {
        let events = scroll_by(&mut engine, dy);
        let frame = last_frame(&events).expect("scroll frame");
        let stats = engine.scroll_tile_stats();
        assert_eq!(stats.fallback_frames, 0, "step {index}");
        assert_frames_equal(&engine, &frame, &format!("sticky text step {index}"));
    }
    let stats = engine.scroll_tile_stats();
    assert!(
        stats.overlay_cache_hits > 0,
        "stuck overlay should reuse cached layer: {stats:?}"
    );
}

#[test]
fn translucent_sticky_overlay_caches_direct_regions_with_exact_parity() {
    let html = r##"<!doctype html><title>Sticky Translucent</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#header{position:sticky;top:0;height:48px;background:rgba(180,30,30,0.65);color:#ffffff;font-size:18px}
#side{position:fixed;right:12px;bottom:12px;width:120px;height:40px;background:rgba(20,80,200,0.45);color:#000000;font-size:14px;opacity:0.8}
#content{height:1800px;background:#f2f2f2}
</style></head><body>
<div id="header">Sticky header text overlay</div>
<div id="side">fixed text</div>
<div id="content">static content</div>
</body></html>"##
        .to_string();
    let server = TestServer::start(move |request| match request.path() {
        "/sticky-translucent" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(420.0, 280.0), 1.0, 1.0);
    let events = engine.navigate(server.url("/sticky-translucent"), None);
    assert!(last_frame(&events).is_some());
    for (index, dy) in [60.0_f32, 80.0, 120.0, 200.0].into_iter().enumerate() {
        let events = scroll_by(&mut engine, dy);
        let frame = last_frame(&events).expect("scroll frame");
        let stats = engine.scroll_tile_stats();
        assert_eq!(stats.fallback_frames, 0, "step {index}");
        assert_frames_equal(&engine, &frame, &format!("translucent sticky step {index}"));
    }
    let stats = engine.scroll_tile_stats();
    assert!(
        stats.overlay_cache_hits > 0,
        "stuck translucent overlay should reuse cached opaque parts/direct rects: {stats:?}"
    );
    assert_eq!(
        stats.overlay_cache_misses, 1,
        "translucent overlay layer should be built once while stuck: {stats:?}"
    );
}

#[test]
fn offscreen_sticky_motion_keeps_overlay_cache_hits_and_parity() {
    let html = r##"<!doctype html><title>Offscreen Sticky</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#content{height:2000px;background:#f4f4f4}
#late{position:sticky;top:0;height:40px;background:#00aa00}
#tail{height:400px;background:#dddddd}
</style></head><body>
<div id="content"></div>
<div id="late"></div>
<div id="tail"></div>
</body></html>"##
        .to_string();
    let server = TestServer::start(move |request| match request.path() {
        "/offscreen-sticky" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0, 1.0);
    let events = engine.navigate(server.url("/offscreen-sticky"), None);
    assert!(last_frame(&events).is_some());
    assert!(engine.layout().has_overlay());

    // The sticky box's normal position is y = 2000, below the 300 px viewport
    // for the first 10 scroll steps (scroll 1000 -> visual y = 1000). Its raw
    // bounds move with content, but it renders no overlay pixels, so the
    // cached empty overlay layer must be reused after the first frame.
    for (index, dy) in [100.0_f32; 10].into_iter().enumerate() {
        let events = scroll_by(&mut engine, dy);
        let frame = last_frame(&events).expect("scroll frame");
        let stats = engine.scroll_tile_stats();
        assert_eq!(stats.fallback_frames, 0, "step {index}");
        assert_frames_equal(&engine, &frame, &format!("offscreen sticky step {index}"));
    }
    let stats = engine.scroll_tile_stats();
    assert_eq!(
        stats.overlay_cache_misses, 1,
        "offscreen sticky must not invalidate the cached overlay layer: {stats:?}"
    );
    assert!(
        stats.overlay_cache_hits >= 8,
        "offscreen sticky frames should hit the overlay cache: {stats:?}"
    );

    // Scrolling it into the viewport changes the bounds/signature and renders
    // the sticky overlay with exact parity.
    let events = scroll_by(&mut engine, 900.0);
    let frame = last_frame(&events).expect("visible sticky frame");
    let stats = engine.scroll_tile_stats();
    assert!(
        stats.overlay_cache_misses >= 2,
        "sticky entering the viewport must rebuild the overlay layer: {stats:?}"
    );
    assert_frames_equal(&engine, &frame, "visible sticky");
    // Scroll 1900: normal-flow position 2000 minus scroll 1900 -> y 100..140.
    assert_eq!(pixel(&frame, 200, 120), [0, 0xaa, 0, 255]);
    // Scroll 2000: sticky offset reaches zero and pins at viewport y 0..40.
    let events = scroll_by(&mut engine, 100.0);
    let frame = last_frame(&events).expect("stuck sticky frame");
    assert_frames_equal(&engine, &frame, "stuck sticky");
    assert_eq!(pixel(&frame, 200, 20), [0, 0xaa, 0, 255]);
}

#[test]
fn sticky_overlay_renders_at_4k_physical_frame() {
    let server = sticky_server();
    // 1920x1080 at scale 2 -> 3840x2160 physical pixels.
    let mut engine = make_engine(Size::new(1920.0, 1080.0), 2.0, 1.0);
    let events = engine.navigate(server.url("/sticky"), None);
    assert!(last_frame(&events).is_some());
    let events = scroll_by(&mut engine, 300.0);
    let frame = last_frame(&events).expect("4K scroll frame");
    assert_eq!((frame.width, frame.height), (3840, 2160));
    let stats = engine.scroll_tile_stats();
    assert_eq!(stats.fallback_frames, 0);
    assert_eq!(stats.tile_frames, 1);
    assert_frames_equal(&engine, &frame, "4K scroll 300");
    // Header spans the full 1920 CSS px width and stays at viewport top.
    assert_eq!(pixel(&frame, 1920, 20), [0xcc, 0, 0, 255]);
    // Sidebar sticks at CSS y = 100..160 -> physical y = 200..320.
    assert_eq!(pixel(&frame, 20, 240), [0, 0xaa, 0, 255]);
    // No duplicate at the normal-flow position (CSS y = 50 -> physical 100).
    assert_eq!(pixel(&frame, 20, 120), [255, 255, 255, 255]);
    // Fixed box remains at the viewport bottom-right (CSS 1870..1910,
    // 1045..1065 -> physical 3740..3820, 2090..2130).
    assert_eq!(pixel(&frame, 3780, 2110), [0xff, 0, 0xff, 255]);
}

#[test]
fn sticky_overlay_scroll_tiles_match_full_render_across_scales_and_zoom() {
    let server = sticky_server();
    let configs = [
        (Size::new(400.0, 300.0), 1.0_f32, 1.0_f32),
        (Size::new(400.0, 300.0), 2.0, 1.0),
        (Size::new(800.0, 600.0), 1.0, 2.0),
    ];
    let steps = [100.0_f32, 200.0, 300.0, -150.0, 400.0];
    for (viewport, scale, zoom) in configs {
        let mut engine = make_engine(viewport, scale, zoom);
        let events = engine.navigate(server.url("/sticky"), None);
        let frame = last_frame(&events).expect("load frame");
        let factor = zoom * scale;
        let header_y = (10.0 * factor) as u32;
        let header_x = (frame.width / 2).max(1);
        assert_eq!(
            pixel(&frame, header_x, header_y),
            [0xcc, 0, 0, 255],
            "load header at scale {scale} zoom {zoom}"
        );
        for (index, &dy) in steps.iter().enumerate() {
            let events = scroll_by(&mut engine, dy);
            let frame = last_frame(&events).expect("scroll frame");
            let stats = engine.scroll_tile_stats();
            assert_eq!(
                stats.fallback_frames, 0,
                "scale {scale} zoom {zoom} step {index}: tile fallback"
            );
            assert_eq!(
                stats.tile_frames as usize,
                index + 1,
                "scale {scale} zoom {zoom} step {index}: tile frames"
            );
            assert_frames_equal(
                &engine,
                &frame,
                &format!("scale {scale} zoom {zoom} step {index} dy {dy}"),
            );
            assert_eq!(
                pixel(&frame, header_x, header_y),
                [0xcc, 0, 0, 255],
                "scale {scale} zoom {zoom} step {index}: header must stay at top"
            );
            if engine.scroll().y >= 100.0 && engine.scroll().y < 300.0 {
                let sx = (10.0 * factor) as u32;
                let sy = (120.0 * factor) as u32;
                assert_eq!(
                    pixel(&frame, sx, sy),
                    [0, 0xaa, 0, 255],
                    "scale {scale} zoom {zoom} step {index}: sidebar must stay stuck"
                );
            }
        }
    }
}
