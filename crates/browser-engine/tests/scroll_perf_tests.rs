#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{
    Color, EngineToUi, MemoryTrimLevel, Point, RenderedFrame, Size, TabId, UiToEngine,
};
use browser_engine::{EngineConfig, PageEngine};
use browser_gfx::{DisplayItem, ImageData, Rasterizer};
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_engine, make_net, pixel};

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

fn make_engine_with_viewport(viewport: Size, scale: f32) -> PageEngine {
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(viewport)
        .with_scale_factor(scale);
    PageEngine::new(TabId(1), cfg, net, None)
}

/// Post-zoom scroll offset that makes the rasterizer's physical translation
/// equal to the nearest integer physical pixel (the tile cache snapping policy).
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
    reference_frame_with_images(engine, false)
}

fn reference_frame_with_images(engine: &PageEngine, insert_red_image: bool) -> RenderedFrame {
    let mut raster = Rasterizer::new();
    if insert_red_image {
        for item in engine.display_list().items() {
            if let DisplayItem::DrawImage { image_id, .. } = item {
                raster.insert_image(
                    *image_id,
                    ImageData {
                        width: 2,
                        height: 2,
                        pixels: vec![
                            255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
                        ],
                    },
                );
            }
        }
    }
    raster.render(
        engine.display_list(),
        engine.viewport(),
        snapped_scroll(engine),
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

    // Fractional physical scroll deltas snap to the nearest physical pixel
    // and stay on the tile path instead of falling back to a full render.
    let before_fractional = engine.scroll_tile_stats();
    let events = scroll_by(&mut engine, 0.5, 0.75);
    let frame = last_frame(&events).expect("fractional scroll frame");
    assert_matches_reference(&engine, &frame, "fractional delta");
    let before_second_y = engine.scroll().y;
    let events = scroll_by(&mut engine, 0.0, 0.25);
    assert!(
        last_frame(&events).is_none(),
        "subpixel delta that keeps the snapped physical offset must not repaint"
    );
    assert_eq!(engine.scroll().y, before_second_y + 0.25);
    let after_fractional = engine.scroll_tile_stats();
    assert_eq!(
        after_fractional.fallback_frames, before_fractional.fallback_frames,
        "fractional scroll must not fall back to full render"
    );
    assert!(after_fractional.tile_frames > before_fractional.tile_frames);
}

#[test]
fn subpixel_scroll_skips_repaint_until_snapped_offset_changes() {
    let server = page_server();
    let mut engine = load_scroll_page(&server);
    let events = scroll_by(&mut engine, 0.0, 40.0);
    assert!(last_frame(&events).is_some());
    let base_scroll = engine.scroll();
    let base_stats = engine.scroll_tile_stats();

    // +0.25 CSS px at scale 1 / zoom 1 rounds to the same physical pixel.
    let events = scroll_by(&mut engine, 0.0, 0.25);
    assert!(
        last_frame(&events).is_none(),
        "unchanged snapped offset must not emit FrameReady"
    );
    assert_eq!(engine.scroll().y, base_scroll.y + 0.25);
    assert_eq!(
        engine.scroll_tile_stats().frames,
        base_stats.frames,
        "skipped repaint must not count a scroll frame"
    );

    // Crossing the rounding boundary emits a pixel-identical frame.
    let events = scroll_by(&mut engine, 0.0, 0.25);
    let frame = last_frame(&events).expect("snapped offset change emits a frame");
    assert_matches_reference(&engine, &frame, "snapped boundary crossing");
    assert_eq!(engine.scroll_tile_stats().frames, base_stats.frames + 1);

    // Horizontal subpixel no-op behaves the same way.
    let base_scroll = engine.scroll();
    let events = scroll_by(&mut engine, 0.25, 0.0);
    assert!(last_frame(&events).is_none());
    assert_eq!(engine.scroll().x, base_scroll.x + 0.25);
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

fn rich_scroll_html() -> String {
    let mut html = String::from(
        "<!doctype html><title>Strip Correctness</title><style>\
html,body{margin:0;padding:0}\
body{width:1800px;background:#ffffff}\
.row{height:90px;border-bottom:2px solid #222222;border-radius:14px}\
.clip{width:260px;height:130px;overflow:hidden;border-radius:36px;background:#ddeeff;border:6px solid #224466}\
.clip p{margin:8px;font-size:18px;color:#111111}\
.clip img{display:block;width:72px;height:72px;margin-left:20px}\
</style>",
    );
    let colors = ["#ff0000", "#00aa00", "#0000ff", "#dddd00", "#aa00aa"];
    for i in 0..40 {
        let width = 900 + (i % 5) * 140;
        let color = colors[i % colors.len()];
        html.push_str(&format!(
            "<div class=\"row\" style=\"width:{width}px;background:{color}\"></div>"
        ));
        if i % 5 == 2 {
            html.push_str(
                "<div class=\"clip\"><p>clipped rounded text block with enough words to wrap across lines</p>\
                 <img src=\"/red.png\"></div>",
            );
        }
    }
    html
}

fn rich_page_server() -> TestServer {
    let html = rich_scroll_html();
    let red_png = std::fs::read(support::fixture_path("red.png")).unwrap();
    TestServer::start(move |request| match request.path() {
        "/strip" => TestResponse::html(html.clone()),
        "/red.png" => TestResponse::bytes(red_png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    })
}

#[test]
fn strip_tile_assembly_matches_full_render_with_clips_text_images_and_scales() {
    let server = rich_page_server();
    let steps: &[(f32, f32)] = &[
        (0.0, 50.0),
        (0.0, 90.0),
        (140.0, 0.0),
        (0.0, 220.0),
        (-60.0, 0.0),
        (0.0, -150.0),
        (80.0, 60.0),
    ];
    for scale in [1.0_f32, 1.5, 2.0] {
        let mut engine = make_engine_with_viewport(Size::new(520.0, 380.0), scale);
        let events = engine.navigate(server.url("/strip"), None);
        assert!(
            last_frame(&events).is_some(),
            "scale {scale}: load must emit a frame"
        );
        assert!(
            engine
                .display_list()
                .items()
                .iter()
                .any(|item| matches!(item, DisplayItem::DrawImage { .. })),
            "scale {scale}: test page must contain a loaded image"
        );
        for (index, &(dx, dy)) in steps.iter().enumerate() {
            let events = scroll_by(&mut engine, dx, dy);
            let frame = last_frame(&events).expect("strip scroll frame");
            let reference = reference_frame_with_images(&engine, true);
            assert_eq!(
                (frame.width, frame.height),
                (reference.width, reference.height),
                "scale {scale} step {index}: dimensions"
            );
            assert!(
                frame.is_valid(),
                "scale {scale} step {index}: invalid frame"
            );
            if frame.pixels != reference.pixels {
                let mismatch = frame
                    .pixels
                    .iter()
                    .zip(reference.pixels.iter())
                    .position(|(a, b)| a != b);
                panic!(
                    "scale {scale} step {index} ({dx},{dy}): strip frame differs from full render at byte {mismatch:?} (scroll {:?})",
                    engine.scroll()
                );
            }
        }
    }
}

#[test]
fn scroll_tile_cache_uses_adaptive_budget_and_strip_path_at_4k() {
    let server = page_server();
    let mut engine = make_engine_with_viewport(Size::new(3840.0, 2160.0), 1.0);
    let events = engine.navigate(server.url("/scroll"), None);
    assert!(last_frame(&events).is_some(), "4K load must emit a frame");
    let seeded = engine.scroll_tile_stats();
    assert!(
        seeded.tiles_seeded > 0,
        "full 4K paint should seed fully covered tiles: {seeded:?}"
    );

    // Cold trim drops the display list and tile cache; the next scroll must
    // rasterize the whole visible tile grid as bounded strips/regions rather
    // than once per tile, and must not hit the old 32 MiB budget cliff.
    let _ = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: MemoryTrimLevel::Cold,
    });
    let before = engine.scroll_tile_stats();
    let events = scroll_by(&mut engine, 0.0, 40.0);
    let frame = last_frame(&events).expect("4K cold scroll frame");
    assert!(frame.is_valid());
    assert_eq!((frame.width, frame.height), (3840, 2160));
    let cold = engine.scroll_tile_stats();
    assert_eq!(cold.tile_frames, before.tile_frames + 1);
    assert_eq!(cold.fallback_frames, before.fallback_frames);
    assert_eq!(cold.fallback_budget, before.fallback_budget);
    assert_eq!(cold.fallback_invalid, before.fallback_invalid);
    assert!(cold.last_budget_bytes >= cold.last_required_bytes);
    assert!(
        cold.last_budget_bytes >= 64 * 1024 * 1024,
        "adaptive budget should exceed the old 32 MiB cliff: {}",
        cold.last_budget_bytes
    );
    assert!(
        cold.last_required_bytes > 32 * 1024 * 1024,
        "4K visible grid should need more than 32 MiB at some offsets: {}",
        cold.last_required_bytes
    );
    let cold_strips = cold.strip_renders - before.strip_renders;
    assert!(
        (1..=2).contains(&cold_strips),
        "cold 4K grid should be rendered in 1-2 regions, got {cold_strips}"
    );
    assert!(
        cold.tiles_rendered - before.tiles_rendered >= 255,
        "cold 4K grid should populate all visible tiles: {}",
        cold.tiles_rendered - before.tiles_rendered
    );

    // Warm scroll reuses cached tiles and only rasterizes newly exposed rows.
    let events = scroll_by(&mut engine, 0.0, 40.0);
    let frame = last_frame(&events).expect("4K warm scroll frame");
    assert!(frame.is_valid());
    let warm = engine.scroll_tile_stats();
    assert_eq!(warm.tile_frames, cold.tile_frames + 1);
    assert_eq!(warm.fallback_frames, cold.fallback_frames);
    assert!(warm.tile_hits > cold.tile_hits);
    assert!(
        warm.tiles_rendered - cold.tiles_rendered < 64,
        "warm scroll should render only newly exposed strips: {}",
        warm.tiles_rendered - cold.tiles_rendered
    );
}

#[test]
fn hover_at_4k_does_not_relayout_or_seed_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/hover" => TestResponse::html(
            "<!doctype html><title>Hover4K</title><style>\
             html,body{margin:0;padding:0;background:#ffffff}\
             #x{width:300px;height:200px;background:#eeeeee}\
             #x:hover{background:#ff0000}\
             #tall{height:4000px;background:#ffffff}\
             </style><body><div id=\"x\"></div><div id=\"tall\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine_with_viewport(Size::new(3840.0, 2160.0), 1.0);
    let load = engine.navigate(server.url("/hover"), None);
    let initial = last_frame(&load).expect("4K load frame");
    let seeded = engine.scroll_tile_stats();
    assert!(
        seeded.tiles_seeded > 0,
        "4K load should seed tiles: {seeded:?}"
    );
    let epoch_before = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 150.0,
        y: 100.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("4K hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "paint-only 4K hover must not relayout"
    );
    assert_eq!(pixel(&frame, 150, 100), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &frame, "4K hover");
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, seeded.tiles_seeded,
        "4K hover repaint must not seed scroll tiles"
    );
    assert_eq!(pixel(&initial, 150, 100), [0xee, 0xee, 0xee, 255]);
}
