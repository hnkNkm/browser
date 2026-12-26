#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{
    Color, EngineToUi, MemoryTrimLevel, Point, RenderedFrame, Size, TabId, UiToEngine,
};
use browser_engine::PageEngine;
use browser_gfx::Rasterizer;
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_engine};

fn tab() -> TabId {
    TabId(1)
}

fn scroll_page_html() -> String {
    let mut html = String::from(
        "<!doctype html><title>ScrollPerf</title><style>\
html,body{margin:0;padding:0}\
body{width:2200px;background:#ffffff}\
.row{height:80px;border-bottom:2px solid #222222;border-radius:12px}\
.text{width:900px;height:120px;background:#888888;font-size:20px;color:#000000;border-radius:8px}\
</style>",
    );
    let colors = [
        "#ff0000", "#00ff00", "#0000ff", "#ffff00", "#ff00ff", "#00ffff",
    ];
    for i in 0..60 {
        let width = 800 + (i % 4) * 400;
        let color = colors[i % colors.len()];
        html.push_str(&format!(
            "<div class=\"row\" style=\"width:{width}px;background:{color}\"></div>"
        ));
        if i % 6 == 3 {
            html.push_str(&format!(
                "<p class=\"text\">scrollable text content row {i} with enough words to wrap across lines</p>"
            ));
        }
    }
    html
}

fn page_server() -> TestServer {
    let html = scroll_page_html();
    TestServer::start(move |request| match request.path() {
        "/scroll" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    })
}

fn load_scroll_page(server: &TestServer) -> PageEngine {
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/scroll"), None);
    assert!(last_frame(&events).is_some(), "load must emit a frame");
    engine
}

fn reference_frame(engine: &PageEngine) -> RenderedFrame {
    let mut raster = Rasterizer::new();
    let scroll = Point::new(
        engine.scroll().x * engine.zoom(),
        engine.scroll().y * engine.zoom(),
    );
    raster.render(
        engine.display_list(),
        engine.viewport(),
        scroll,
        engine.scale_factor(),
        Color::WHITE,
    )
}

fn assert_matches_reference(engine: &PageEngine, frame: &RenderedFrame, label: &str) {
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
            "{label}: incremental frame differs from full render at byte {:?} (scroll {:?}, zoom {}, scale {})",
            mismatch,
            engine.scroll(),
            engine.zoom(),
            engine.scale_factor()
        );
    }
}

fn scroll_by(engine: &mut PageEngine, delta_x: f32, delta_y: f32) -> Vec<EngineToUi> {
    engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x,
        delta_y,
    })
}

#[test]
fn incremental_scroll_matches_full_render_across_directions_and_deltas() {
    let server = page_server();
    let mut engine = load_scroll_page(&server);
    let content = engine.content_size();
    let viewport = engine.layout().viewport();
    assert!(
        content.height > viewport.height + 1000.0,
        "content {} viewport {}",
        content.height,
        viewport.height
    );
    assert!(
        content.width > viewport.width + 200.0,
        "content {} viewport {}",
        content.width,
        viewport.width
    );

    let steps: &[(f32, f32)] = &[
        (0.0, 40.0),
        (0.0, 40.0),
        (0.0, 120.0),
        (0.0, -80.0),
        (50.0, 0.0),
        (0.0, 40.0),
        (-20.0, 60.0),
        (0.0, 1500.0),
        (0.0, 40.0),
        (900.0, 0.0),
        (-300.0, -200.0),
        (0.0, 400.0),
    ];
    for (index, &(dx, dy)) in steps.iter().enumerate() {
        let events = scroll_by(&mut engine, dx, dy);
        let frame = last_frame(&events).expect("scroll frame");
        assert_matches_reference(&engine, &frame, &format!("step {index} ({dx},{dy})"));
    }

    // Fractional physical scroll deltas fall back to a full render and remain
    // pixel-correct.
    let events = scroll_by(&mut engine, 0.5, 0.75);
    let frame = last_frame(&events).expect("fractional scroll frame");
    assert_matches_reference(&engine, &frame, "fractional delta");
    let events = scroll_by(&mut engine, 0.0, 0.25);
    let frame = last_frame(&events).expect("second fractional scroll frame");
    assert_matches_reference(&engine, &frame, "second fractional delta");
}

#[test]
fn scroll_noop_returns_no_event() {
    let server = page_server();
    let mut engine = load_scroll_page(&server);

    // Already at the top: scrolling up or zero does not change the offset.
    assert!(scroll_by(&mut engine, 0.0, 0.0).is_empty());
    assert!(scroll_by(&mut engine, 0.0, -40.0).is_empty());
    assert_eq!(engine.scroll().y, 0.0);

    let events = scroll_by(&mut engine, 0.0, 40.0);
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 40.0);

    // Jump to the bottom boundary; a further downward scroll is a no-op.
    let events = scroll_by(&mut engine, 0.0, 1.0e9);
    assert!(last_frame(&events).is_some());
    let max = engine.scroll();
    assert!(max.y > 1000.0);
    assert!(scroll_by(&mut engine, 0.0, 40.0).is_empty());
    assert_eq!(engine.scroll(), max);
    assert!(scroll_by(&mut engine, 0.0, 0.0).is_empty());

    // Moving away from the boundary emits a frame again.
    let events = scroll_by(&mut engine, 0.0, -40.0);
    let frame = last_frame(&events).expect("scroll away from bottom");
    assert_matches_reference(&engine, &frame, "scroll away from bottom");
}

#[test]
fn incremental_scroll_invalidates_on_resize_zoom_find_and_trim() {
    let server = page_server();
    let mut engine = load_scroll_page(&server);

    let events = scroll_by(&mut engine, 0.0, 80.0);
    let frame = last_frame(&events).expect("initial scroll");
    assert_matches_reference(&engine, &frame, "initial scroll");

    // Resize with a new scale factor changes viewport and physical size.
    let events = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 700,
        height: 500,
        scale_factor: 1.5,
    });
    let frame = last_frame(&events).expect("resize frame");
    assert_matches_reference(&engine, &frame, "resize");
    let events = scroll_by(&mut engine, 0.0, 40.0);
    let frame = last_frame(&events).expect("scroll after resize");
    assert_matches_reference(&engine, &frame, "scroll after resize");

    // Zoom relayouts and changes the display list transform.
    let events = engine.handle_command(UiToEngine::SetZoom {
        tab_id: tab(),
        zoom: 1.5,
    });
    let frame = last_frame(&events).expect("zoom frame");
    assert_matches_reference(&engine, &frame, "zoom");
    let events = scroll_by(&mut engine, 0.0, 40.0);
    let frame = last_frame(&events).expect("scroll after zoom");
    assert_matches_reference(&engine, &frame, "scroll after zoom");

    // Find-in-page rebuilds the display list (highlights) and scrolls.
    let events = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "scrollable".to_string(),
        case_sensitive: false,
    });
    let frame = last_frame(&events).expect("find frame");
    assert_matches_reference(&engine, &frame, "find");
    let events = scroll_by(&mut engine, 0.0, 60.0);
    let frame = last_frame(&events).expect("scroll after find");
    assert_matches_reference(&engine, &frame, "scroll after find");

    // Cold trim drops the display list; the next scroll rebuilds both list
    // and tiles.
    let events = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: MemoryTrimLevel::Cold,
    });
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::MemoryReport { .. }))
    );
    let events = scroll_by(&mut engine, 0.0, 40.0);
    let frame = last_frame(&events).expect("scroll after trim");
    assert_matches_reference(&engine, &frame, "scroll after trim");
}

#[test]
fn scroll_tile_cache_stays_within_viewport_and_reports_memory() {
    let server = page_server();
    let mut engine = load_scroll_page(&server);
    let before = engine.memory_stats().total_bytes();
    for _ in 0..12 {
        let events = scroll_by(&mut engine, 0.0, 40.0);
        assert!(last_frame(&events).is_some());
    }
    let after = engine.memory_stats().total_bytes();
    assert!(
        after >= before,
        "tile cache should be accounted in memory stats: {before} -> {after}"
    );
    // The cache budget is bounded and does not grow without bound across a
    // long scroll.
    let mut max_other = engine.memory_stats().other_bytes;
    for _ in 0..200 {
        let events = scroll_by(&mut engine, 0.0, 100.0);
        if let Some(frame) = last_frame(&events) {
            assert_matches_reference(&engine, &frame, "long scroll");
        }
        max_other = max_other.max(engine.memory_stats().other_bytes);
    }
    assert!(
        max_other < 80 * 1024 * 1024,
        "scroll tile cache exceeded expected bound: {max_other}"
    );
    assert_eq!(engine.viewport(), Size::new(1024.0, 728.0));
}
