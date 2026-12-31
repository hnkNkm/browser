#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{
    Color, EngineToUi, FrameId, KeyEvent, Modifiers, MouseButton, Point, Size, TabId, UiToEngine,
};
use browser_engine::{EngineConfig, PageEngine};
use browser_gfx::Rasterizer;
use browser_storage::Config;
use support::{TestResponse, TestServer, fixture_path, last_frame, make_net, pixel};

fn tab() -> TabId {
    TabId(1)
}

fn make_engine(viewport: Size, scale: f32) -> PageEngine {
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(viewport)
        .with_scale_factor(scale);
    PageEngine::new(TabId(1), cfg, net, None)
}

fn data_server(html: &str) -> TestServer {
    let html = html.to_string();
    TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    })
}

fn reference_frame(engine: &PageEngine) -> browser_common::RenderedFrame {
    let scale = engine.scale_factor();
    let zoom = engine.zoom();
    let scroll = engine.scroll();
    let phys_x = (scroll.x * zoom * scale).round();
    let phys_y = (scroll.y * zoom * scale).round();
    let snapped = Point::new(phys_x / scale, phys_y / scale);
    let mut raster = Rasterizer::new();
    raster.render(
        engine.display_list(),
        engine.viewport(),
        snapped,
        scale,
        Color::WHITE,
    )
}

fn node_center(engine: &PageEngine, id: &str) -> (f32, f32) {
    let node = engine.dom().get_element_by_id(id).expect("element id");
    let rect = engine.layout().node_rect(node).expect("element rect");
    let zoom = engine.zoom();
    let scroll = engine.scroll();
    (
        (rect.x + rect.width / 2.0 - scroll.x) * zoom,
        (rect.y + rect.height / 2.0 - scroll.y) * zoom,
    )
}

#[test]
fn rendered_page_frames_are_always_opaque() {
    let server = data_server(
        "<!doctype html><title>Opaque</title><body style=\"margin:0;background:#ffffff\">\
         <div style=\"width:120px;height:80px;background:rgba(10,20,30,0.5);opacity:0.5\">a</div>\
         <div style=\"width:120px;height:80px;background:#336699\">b</div>\
         <div style=\"width:120px;height:900px;background:#eeeeee\"></div></body>",
    );
    let mut engine = make_engine(Size::new(200.0, 150.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&load).expect("load frame");
    assert!(
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255),
        "load frame must be opaque for the compose fast path"
    );
    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    let frame = last_frame(&scroll).expect("scroll frame");
    assert!(
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255),
        "scroll tile frame must be opaque"
    );
    let resize = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 240,
        height: 180,
        scale_factor: 1.5,
    });
    let frame = last_frame(&resize).expect("resize frame");
    assert!(
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255),
        "resize frame must be opaque"
    );
}

#[test]
fn resize_unchanged_is_noop_and_changed_emits_single_frame() {
    let server = data_server(
        "<!doctype html><title>Resize</title><body style=\"margin:0\">\
         <div style=\"width:100px;height:80px;background:#336699\"></div></body>",
    );
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());

    let same = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 400,
        height: 300,
        scale_factor: 1.0,
    });
    assert!(
        same.is_empty(),
        "unchanged resize must not repaint: {same:?}"
    );

    let changed = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 500,
        height: 320,
        scale_factor: 1.0,
    });
    let frames: Vec<_> = changed
        .iter()
        .filter_map(|event| match event {
            EngineToUi::FrameReady { frame, .. } => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1, "changed resize emits one frame");
    assert_eq!((frames[0].width, frames[0].height), (500, 320));
    assert!(
        !changed
            .iter()
            .any(|event| matches!(event, EngineToUi::MemoryReport { .. })),
        "resize bursts skip expensive memory reports"
    );

    let duplicate = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 500,
        height: 320,
        scale_factor: 1.0,
    });
    assert!(
        duplicate.is_empty(),
        "duplicate resize must be a no-op: {duplicate:?}"
    );

    let scaled = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 500,
        height: 320,
        scale_factor: 2.0,
    });
    let frame = last_frame(&scaled).expect("scale-change frame");
    assert_eq!((frame.width, frame.height), (1000, 640));
}

#[test]
fn invisible_tab_tick_defers_paint_until_visible() {
    let server = data_server(
        "<!doctype html><title>Hidden</title><body style=\"margin:0\">\
         <div id=\"x\" style=\"width:160px;height:120px;background:#88aa44\">hidden</div></body>",
    );
    let mut engine = make_engine(Size::new(240.0, 180.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());

    let hide = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    assert!(
        !hide
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    let hide_again = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    assert!(hide_again.is_empty(), "redundant hide should be a no-op");

    let (x, y) = node_center(&engine, "x");
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover is coalesced into tick"
    );
    let tick = engine.tick(1_000);
    assert!(
        !tick
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hidden tab must not rasterize on tick: {tick:?}"
    );

    let show = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });
    let frame = last_frame(&show).expect("visible tab repaints");
    assert!(frame.is_valid());
    assert_eq!((frame.width, frame.height), (240, 180));

    let show_again = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });
    assert!(
        show_again.is_empty(),
        "already-visible tab must not relayout/repaint: {show_again:?}"
    );
}

#[test]
fn sticky_overlay_scroll_frames_match_full_render_and_reuse_cache() {
    let mut main = String::from("<main>");
    for i in 0..10 {
        main.push_str(&format!(
            "<div class=\"box\" style=\"background:{};height:110px\">row {i}</div>",
            if i % 2 == 0 { "#ddeeff" } else { "#ffeecc" }
        ));
    }
    main.push_str("</main>");
    let html = format!(
        "<!doctype html><title>StickyOverlay</title><style>\
         html,body{{margin:0;padding:0}}\
         header{{position:sticky;top:0;height:48px;background:#cc3344;z-index:10}}\
         header a{{color:#ffffff;font-size:18px}}\
         aside{{position:sticky;top:24px;width:90px;height:140px;background:#22aa66;z-index:5;color:#ffffff}}\
         main{{margin-left:90px;height:1100px;background:#eef2f7}}\
         .box{{border-bottom:3px solid #333333;border-radius:12px}}\
         </style><body><header><a id=\"nav\" href=\"#x\">Sticky header link</a></header>\
         <aside id=\"side\">side</aside>{main}</body>"
    );
    let server = data_server(&html);
    let mut engine = make_engine(Size::new(360.0, 300.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let steps = [
        (0.0, 40.0),
        (0.0, 40.0),
        (0.0, 120.0),
        (25.0, 60.0),
        (0.4, 0.6),
        (0.0, 700.0),
        (0.0, 2000.0),
    ];
    for (index, &(dx, dy)) in steps.iter().enumerate() {
        let events = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: dx,
            delta_y: dy,
        });
        let frame = last_frame(&events).expect("sticky scroll frame");
        let reference = reference_frame(&engine);
        assert_eq!(
            frame.pixels,
            reference.pixels,
            "sticky overlay scroll step {index} ({dx},{dy}) differs at scroll {:?}",
            engine.scroll()
        );
    }
    let stats = engine.scroll_tile_stats();
    assert_eq!(stats.fallback_frames, 0, "sticky scroll must stay on tiles");
    assert!(
        stats.overlay_cache_hits > 0,
        "stuck overlay layer should be reused: {stats:?}"
    );
}

#[test]
fn hidden_tab_resize_defers_work_and_paints_once_when_shown() {
    let server = data_server(
        "<!doctype html><title>HiddenResize</title><body style=\"margin:0\">\
         <div style=\"width:180px;height:140px;background:#4488cc\"></div></body>",
    );
    let mut engine = make_engine(Size::new(240.0, 180.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let _ = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    let resized = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 320,
        height: 240,
        scale_factor: 1.5,
    });
    assert!(
        !resized
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hidden tab resize must not rasterize: {resized:?}"
    );
    let show = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });
    let frames: Vec<_> = show
        .iter()
        .filter_map(|event| match event {
            EngineToUi::FrameReady { frame, .. } => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1, "show must paint exactly once");
    assert_eq!((frames[0].width, frames[0].height), (480, 360));
    assert!((frames[0].scale_factor - 1.5).abs() < f32::EPSILON);
}

#[test]
fn hover_without_style_change_skips_relayout_and_style_change_paints_on_tick() {
    // No :hover rules: hover flags change but computed styles do not, so tick
    // skips layout and rasterization entirely.
    let plain_server = data_server(
        "<!doctype html><title>Plain</title><body style=\"margin:0\">\
         <div id=\"x\" style=\"width:160px;height:120px;background:#eeeeee\">plain</div></body>",
    );
    let mut plain = make_engine(Size::new(240.0, 180.0), 1.0);
    let load = plain.navigate(plain_server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let (x, y) = node_center(&plain, "x");
    let moved = plain.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    let tick = plain.tick(1_000);
    assert!(
        !tick
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover without style change must not relayout/paint: {tick:?}"
    );

    // :hover changes background only; pointer_move coalesces and the next tick
    // relayouts and emits the updated frame.
    let styled_server = data_server(
        "<!doctype html><title>Hover</title><style>\
         #x{width:160px;height:120px;background:#eeeeee}\
         #x:hover{background:#ff0000}\
         </style><body style=\"margin:0\"><div id=\"x\">hover</div></body>",
    );
    let mut styled = make_engine(Size::new(240.0, 180.0), 1.0);
    let load = styled.navigate(styled_server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    let (x, y) = node_center(&styled, "x");
    let before = pixel(&initial, x as u32, y as u32);
    assert!(
        before[0] > 200 && before[1] > 200,
        "initial gray: {before:?}"
    );

    let moved = styled.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover paint is deferred to tick"
    );
    let tick = styled.tick(1_000);
    let frame = last_frame(&tick).expect("hover tick frame");
    let after = pixel(&frame, x as u32, y as u32);
    assert!(
        after[0] > 200 && after[1] < 80 && after[2] < 80,
        "hover style should turn the box red: {after:?}"
    );
}

#[test]
fn hover_submenu_escapes_header_overflow_clip_and_stays_clickable() {
    let server = data_server(
        "<!doctype html><title>Submenu</title><style>\
        html,body{margin:0;padding:0}\
        #page-content{height:300px;background:#0000cc}\
        header{position:sticky;top:0;z-index:9999;height:60px;padding:0;background:#cc0000}\
        header ul{margin:0;padding:0;list-style:none;overflow:hidden;height:40px}\
        .menu-item-description{display:block;height:40px;line-height:40px;color:#fff}\
        .sub-menu{visibility:hidden;position:absolute;top:50px;left:20px;width:150px;height:80px;padding:0;margin:0;list-style:none;background:#00cc00;z-index:999}\
        .sub-menu li,.sub-menu a{display:block;height:80px;margin:0;padding:0}\
        .menu-item-description:hover + .sub-menu,.sub-menu:hover{visibility:visible}\
        </style><body>\
        <header><div><ul><li><label id=\"about\" class=\"menu-item-description\">About</label>\
        <ul id=\"submenu\" class=\"sub-menu\"><li><a id=\"sub-link\" href=\"#history\">History</a></li></ul>\
        </li></ul></div></header>\
        <div id=\"page-content\"></div></body>",
    );
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&load).expect("load frame");
    assert_eq!(
        pixel(&frame, 50, 80),
        [0, 0, 0xcc, 255],
        "hidden submenu leaves page content visible"
    );

    let (ax, ay) = node_center(&engine, "about");
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: ax,
        y: ay,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover paint is deferred to tick"
    );
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("hover tick frame");
    assert_eq!(
        pixel(&frame, 50, 80),
        [0, 0xcc, 0, 255],
        "hover submenu must paint above page content"
    );
    assert_eq!(
        pixel(&frame, 50, 20),
        [0xcc, 0, 0, 255],
        "header stays painted at the top"
    );

    // Move onto the submenu: `.sub-menu:hover` keeps it visible and clickable.
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 50.0,
        y: 80.0,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    let tick = engine.tick(2_000);
    if let Some(frame) = last_frame(&tick) {
        assert_eq!(pixel(&frame, 50, 80), [0, 0xcc, 0, 255]);
    }

    let mut click = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 50.0,
        y: 80.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    click.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 50.0,
        y: 80.0,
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
        "submenu link should navigate: {click:?}"
    );
    assert_eq!(engine.url().fragment(), Some("history"));
}

#[test]
fn checked_menu_slides_in_with_transform_and_links_stay_clickable() {
    let server = data_server(
        "<!doctype html><title>Menu</title><style>\
        html,body{margin:0;padding:0}\
        main{display:flex;width:400px}\
        #menu{flex:0 0 120px;visibility:hidden;margin-inline-start:-120px;z-index:1}\
        #menu-content{width:120px;height:200px;position:sticky;top:0;overflow-y:auto;background:#ffffff}\
        #link{display:block;height:40px;background:#00cc00}\
        #book{flex:1;height:300px;background:#eeeeee}\
        #overlay{display:none}\
        #menu-control:checked ~ main #menu{visibility:initial}\
        #menu-control:checked ~ main #menu-content{transform:translateX(120px)}\
        #menu-control:checked ~ main #overlay{display:block;position:absolute;top:0;bottom:0;left:0;right:0}\
        </style><body>\
        <input id=\"menu-control\" type=\"checkbox\" style=\"display:none\">\
        <main><aside id=\"menu\"><div id=\"menu-content\"><a id=\"link\" href=\"#history\">History</a></div></aside>\
        <div id=\"book\"><label id=\"open\" for=\"menu-control\" style=\"display:block;width:80px;height:20px\">Menu</label>\
        <label id=\"overlay\" for=\"menu-control\"></label></div></main></body>",
    );
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&load).expect("load frame");
    assert_eq!(
        pixel(&frame, 60, 30),
        [0xee, 0xee, 0xee, 255],
        "hidden offscreen menu leaves the page visible"
    );
    let link_node = engine.dom().get_element_by_id("link").unwrap();
    let link_rect = engine.layout().node_rect(link_node).unwrap();
    assert_eq!((link_rect.x, link_rect.width), (-120.0, 120.0));

    let (ox, oy) = node_center(&engine, "open");
    let mut click = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: ox,
        y: oy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    click.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: ox,
        y: oy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let frame = last_frame(&click).expect("menu toggle frame");
    assert_eq!(
        pixel(&frame, 60, 30),
        [0, 0xcc, 0, 255],
        "translateX(120px) must slide the sidebar into view above the overlay"
    );
    // Layout geometry is untouched by the visual transform.
    let link_rect_after = engine.layout().node_rect(link_node).unwrap();
    assert_eq!((link_rect_after.x, link_rect_after.width), (-120.0, 120.0));

    // Click the visually shifted link (not the overlay covering the page).
    let mut nav = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 60.0,
        y: 30.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    nav.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 60.0,
        y: 30.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    assert!(
        nav.iter().any(|event| matches!(
            event,
            EngineToUi::LoadFinished {
                same_document: true,
                ..
            }
        )),
        "transformed sidebar link must be clickable above the overlay: {nav:?}"
    );
    assert_eq!(engine.url().fragment(), Some("history"));
}

#[test]
fn hover_combinators_inheritance_and_has_recompute_on_tick() {
    let server = data_server(
        r#"<!doctype html><title>Hover combinators</title><style>
            html, body { margin: 0; padding: 0; background: #fff; }
            #a { width: 120px; height: 60px; background: #eeeeee; }
            #b { width: 120px; height: 20px; background: rgb(1, 2, 3); }
            #c { width: 120px; height: 20px; background: rgb(4, 5, 6); }
            #d { width: 120px; height: 20px; background: rgb(7, 8, 9); }
            .card { width: 120px; height: 30px; background: rgb(10, 11, 12); }
            #a:hover { color: rgb(11, 22, 33); }
            #a:hover > #b { background: rgb(255, 0, 0); }
            #a:hover + #c { background: rgb(0, 255, 0); }
            #a:hover ~ #d { background: rgb(0, 0, 255); }
            .card:has(.icon:hover) { background: rgb(255, 255, 0); }
        </style>
        <div id="a"><div id="b"></div></div><div id="c"></div><div id="d"></div>
        <div class="card" id="card"><span class="icon" id="icon">i</span></div>"#,
    );
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let b = engine.dom().get_element_by_id("b").unwrap();
    let c = engine.dom().get_element_by_id("c").unwrap();
    let d = engine.dom().get_element_by_id("d").unwrap();
    let card = engine.dom().get_element_by_id("card").unwrap();

    let (ax, ay) = node_center(&engine, "a");
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: ax,
        y: ay,
    });
    let tick = engine.tick(1_000);
    assert!(
        tick.iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover style change must paint on tick: {tick:?}"
    );
    assert_eq!(
        engine.styles().get(b).unwrap().background_color(),
        Color::rgb(255, 0, 0)
    );
    assert_eq!(
        engine.styles().get(c).unwrap().background_color(),
        Color::rgb(0, 255, 0)
    );
    assert_eq!(
        engine.styles().get(d).unwrap().background_color(),
        Color::rgb(0, 0, 255)
    );
    assert_eq!(
        engine.styles().get(b).unwrap().color(),
        Color::rgb(11, 22, 33)
    );
    assert_eq!(
        engine.styles().get(card).unwrap().background_color(),
        Color::rgb(10, 11, 12)
    );

    let (ix, iy) = node_center(&engine, "icon");
    let icon = engine.dom().get_element_by_id("icon").unwrap();
    assert_eq!(
        engine.layout().hit_test(Point::new(ix, iy), Point::ZERO),
        Some(icon),
        "icon hit test at ({ix}, {iy})"
    );
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: ix,
        y: iy,
    });
    let tick = engine.tick(2_000);
    assert!(
        tick.iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover transfer must paint on tick: {tick:?}"
    );
    assert_eq!(
        engine.styles().get(b).unwrap().background_color(),
        Color::rgb(1, 2, 3)
    );
    assert_eq!(
        engine.styles().get(c).unwrap().background_color(),
        Color::rgb(4, 5, 6)
    );
    assert_eq!(
        engine.styles().get(d).unwrap().background_color(),
        Color::rgb(7, 8, 9)
    );
    assert_eq!(
        engine.styles().get(card).unwrap().background_color(),
        Color::rgb(255, 255, 0),
        ":has() hover must trigger recomputation"
    );

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 390.0,
        y: 290.0,
    });
    let _ = engine.tick(3_000);
    assert_eq!(
        engine.styles().get(card).unwrap().background_color(),
        Color::rgb(10, 11, 12)
    );
}

#[test]
fn hover_burst_coalesces_into_one_tick_and_skips_tile_seeding() {
    let server = data_server(
        "<!doctype html><title>HoverBurst</title><style>\
         html,body{margin:0;padding:0}\
         #a{width:120px;height:60px;background:#eeeeee}\
         #b{width:120px;height:60px;background:#dddddd}\
         #a:hover{background:#ff0000}\
         #b:hover{background:#00ff00}\
         #tall{height:1200px;background:#ffffff}\
         </style><body><div id=\"a\"></div><div id=\"b\"></div><div id=\"tall\"></div></body>",
    );
    // Viewport larger than one 256x128 tile so the full paint seeds tiles.
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let seeded = engine.scroll_tile_stats();
    assert!(
        seeded.tiles_seeded > 0,
        "load should seed tiles: {seeded:?}"
    );
    let epoch_before = engine.layout().layout_epoch();

    // Hover over a node matching no :hover rule: flags change but computed
    // styles do not, so no relayout/paint happens.
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 230.0,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    let tick = engine.tick(1_000);
    assert!(
        !tick
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "non-matching hover must not repaint: {tick:?}"
    );
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "non-matching hover must not relayout"
    );
    assert_eq!(engine.scroll_tile_stats().tiles_seeded, seeded.tiles_seeded);

    // Burst of pointer moves: each command only updates flags; a single tick
    // coalesces the whole burst into one style/layout/paint pass.
    let (ax, ay) = node_center(&engine, "a");
    let (bx, by) = node_center(&engine, "b");
    for (x, y) in [(ax, ay), (bx, by), (ax, ay)] {
        let events = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x,
            y,
        });
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
            "pointer moves coalesce into tick"
        );
    }
    let tick = engine.tick(2_000);
    let frame_count = tick
        .iter()
        .filter(|event| matches!(event, EngineToUi::FrameReady { .. }))
        .count();
    assert_eq!(
        frame_count, 1,
        "burst must coalesce into one repaint: {tick:?}"
    );
    let frame = last_frame(&tick).expect("hover frame");
    assert_eq!(
        pixel(&frame, ax as u32, ay as u32),
        [255, 0, 0, 255],
        "hovered A must be red"
    );
    assert_eq!(
        pixel(&frame, bx as u32, by as u32),
        [0xdd, 0xdd, 0xdd, 255],
        "B must stay gray"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, seeded.tiles_seeded,
        "hover repaint must not seed scroll tiles: {after:?}"
    );
}

#[test]
fn selection_drag_across_lines_and_after_layout_change() {
    let server = data_server(
        "<!doctype html><title>Selection</title><style>\
         html,body{margin:0;padding:0}\
         #a,#b{font-size:24px;line-height:32px;padding:4px 8px}\
         </style><body><div id=\"a\">Alpha beta</div><div id=\"b\">Gamma delta</div></body>",
    );
    let mut engine = make_engine(Size::new(300.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let metrics = |engine: &PageEngine, needle: &str| -> (f32, f32, f32, f32, usize) {
        let fragment = engine
            .layout()
            .text_fragments()
            .iter()
            .find(|fragment| fragment.text.contains(needle))
            .unwrap();
        (
            fragment.rect.x,
            fragment.rect.y,
            fragment.rect.width,
            fragment.rect.height,
            fragment.text.chars().count(),
        )
    };
    let (ax, ay, aw, ah, acount) = metrics(&engine, "Alpha");
    let (bx, by, bw, bh, bcount) = metrics(&engine, "Gamma");
    let start = (ax + aw * (0.1 / acount as f32), ay + ah * 0.5);
    let end = (bx + bw * (5.2 / bcount as f32), by + bh * 0.5);
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    assert!(last_frame(&moved).is_some(), "selection drag repaints");
    assert_eq!(engine.selected_text().as_deref(), Some("Alpha beta\nGamma"));
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });

    // Relayout (narrower viewport reflows/wraps text) must not leave a stale
    // spatial index; the next drag must select the new geometry.
    let resize = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 140,
        height: 240,
        scale_factor: 1.0,
    });
    assert!(last_frame(&resize).is_some());
    let (ax2, ay2, aw2, ah2, acount2) = metrics(&engine, "Alpha");
    let (gx2, gy2, gw2, gh2, gcount2) = metrics(&engine, "Gamma");
    let start2 = (ax2 + aw2 * (0.1 / acount2 as f32), ay2 + ah2 * 0.5);
    let end2 = (gx2 + gw2 * (5.2 / gcount2 as f32), gy2 + gh2 * 0.5);
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start2.0,
        y: start2.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end2.0,
        y: end2.1,
    });
    assert!(last_frame(&moved).is_some());
    let fragments = engine.layout().text_fragments();
    let alpha_idx = fragments
        .iter()
        .position(|fragment| fragment.text.contains("Alpha"))
        .unwrap();
    let gamma_idx = fragments
        .iter()
        .position(|fragment| fragment.text.contains("Gamma"))
        .unwrap();
    let expected = engine.layout().selection_text(
        browser_layout::TextPosition {
            fragment: alpha_idx,
            offset: 0,
        },
        browser_layout::TextPosition {
            fragment: gamma_idx,
            offset: 5,
        },
    );
    assert!(!expected.is_empty());
    assert_eq!(engine.selected_text().as_deref(), Some(expected.as_str()));
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end2.0,
        y: end2.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
}

#[test]
fn selection_drag_after_inner_scroll_uses_fresh_text_index() {
    let server = data_server(
        "<!doctype html><title>InnerSelection</title><style>\
         html,body{margin:0;padding:0}\
         #scroller{width:240px;height:90px;overflow:auto}\
         #a,#b{font-size:24px;line-height:32px;padding:4px 8px}\
         #tall{height:400px}\
         </style><body><div id=\"scroller\"><div id=\"a\">Alpha beta</div>\
         <div id=\"b\">Gamma delta</div><div id=\"tall\"></div></div></body>",
    );
    let mut engine = make_engine(Size::new(300.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();

    let drag_across = |engine: &mut PageEngine| -> Option<String> {
        let fragments = engine.layout().text_fragments();
        let alpha_idx = fragments
            .iter()
            .position(|fragment| fragment.text.contains("Alpha"))
            .unwrap();
        let gamma_idx = fragments
            .iter()
            .position(|fragment| fragment.text.contains("Gamma"))
            .unwrap();
        let alpha = fragments[alpha_idx].clone();
        let gamma = fragments[gamma_idx].clone();
        let av = engine
            .layout()
            .text_fragment_rect(alpha_idx)
            .expect("alpha visual rect");
        let gv = engine
            .layout()
            .text_fragment_rect(gamma_idx)
            .expect("gamma visual rect");
        let acount = alpha.text.chars().count();
        let gcount = gamma.text.chars().count();
        let start = (
            av.x + av.width * (0.1 / acount as f32),
            av.y + av.height * 0.5,
        );
        let end = (
            gv.x + gv.width * (5.2 / gcount as f32),
            gv.y + gv.height * 0.5,
        );
        let _ = engine.handle_command(UiToEngine::PointerDown {
            tab_id: tab(),
            x: start.0,
            y: start.1,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
        });
        let moved = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: end.0,
            y: end.1,
        });
        assert!(last_frame(&moved).is_some(), "selection drag repaints");
        let _ = engine.handle_command(UiToEngine::PointerUp {
            tab_id: tab(),
            x: end.0,
            y: end.1,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
        });
        engine.selected_text()
    };

    assert_eq!(
        drag_across(&mut engine).as_deref(),
        Some("Alpha beta\nGamma")
    );

    // Scroll the inner container: fragment visual rects shift, so the cached
    // spatial index must be rebuilt for the new scroll revision.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 120.0,
        y: 50.0,
    });
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 10.0,
    });
    assert!(last_frame(&scrolled).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, 10.0);

    assert_eq!(
        drag_across(&mut engine).as_deref(),
        Some("Alpha beta\nGamma")
    );
}

fn assert_matches_reference(
    engine: &PageEngine,
    frame: &browser_common::RenderedFrame,
    label: &str,
) {
    let reference = reference_frame(engine);
    assert_eq!(
        (frame.width, frame.height),
        (reference.width, reference.height),
        "{label}: dimensions differ"
    );
    if frame.pixels != reference.pixels {
        let mismatch = frame
            .pixels
            .iter()
            .zip(reference.pixels.iter())
            .position(|(a, b)| a != b);
        let byte = mismatch.unwrap_or(0);
        let pixel_index = byte / 4;
        let x = pixel_index % frame.width.max(1) as usize;
        let y = pixel_index / frame.width.max(1) as usize;
        let at = |pixels: &[u8]| -> [u8; 4] {
            let start = pixel_index * 4;
            pixels
                .get(start..start + 4)
                .map(|slice| [slice[0], slice[1], slice[2], slice[3]])
                .unwrap_or([0; 4])
        };
        panic!(
            "{label}: frame differs from full render at byte {mismatch:?} ({x},{y}) got {:?} want {:?} (scroll {:?})",
            at(&frame.pixels),
            at(&reference.pixels),
            engine.scroll()
        );
    }
}

#[test]
fn inner_scroll_wheel_preserves_unaffected_tiles_and_overlay_parity() {
    let rows = (0..16)
        .map(|index| {
            let color = if index % 2 == 0 { "#336699" } else { "#cc8844" };
            format!("<div style=\"height:30px;background:{color}\"></div>")
        })
        .collect::<String>();
    let html = format!(
        "<!doctype html><title>InnerTiles</title><style>\
         html,body{{margin:0;padding:0;background:#fff}}\
         #spacer{{height:220px}}\
         #scroller{{width:160px;height:90px;overflow:auto;background:#fff}}\
         #content{{height:480px}}\
         #sticky{{position:sticky;top:0;height:20px;background:#00ff00}}\
         #esc{{position:absolute;left:300px;top:250px;width:40px;height:40px;background:#ff00ff}}\
         #fixed{{position:fixed;left:350px;top:10px;width:30px;height:30px;background:#0000ff}}\
         #tall{{height:1600px;background:#fff}}\
         </style><body><div id=\"spacer\"></div>\
         <div id=\"scroller\"><div id=\"sticky\"></div><div id=\"content\">{rows}</div>\
         <div id=\"esc\"></div></div><div id=\"tall\"></div><div id=\"fixed\"></div></body>"
    );
    let server = data_server(&html);
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();

    // Populate the content-anchored tile cache at a non-zero page scroll.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 390.0,
        y: 290.0,
    });
    let _ = engine.tick(1_000);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 180.0,
    });
    let before_frame = last_frame(&scrolled).expect("page scroll frame");
    assert_eq_pixels(&before_frame, &reference_frame(&engine), "page scroll");

    let before = engine.scroll_tile_stats();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 80.0,
        y: 80.0,
    });
    let _ = engine.tick(2_000);
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    assert_eq!(engine.inner_scroll(scroller).y, 60.0);
    let frame = last_frame(&events).expect("inner scroll frame");
    assert_matches_reference(&engine, &frame, "inner scroll");
    assert_eq!(pixel(&frame, 365, 25), [0, 0, 255, 255], "fixed stays put");
    assert_eq!(
        pixel(&frame, 80, 45),
        [0, 255, 0, 255],
        "sticky stays at scroller top"
    );
    assert_eq!(
        pixel(&frame, 320, 90),
        [255, 0, 255, 255],
        "absolute descendant escaping the scroller clip keeps its root position"
    );

    let after = engine.scroll_tile_stats();
    assert_eq!(after.fallback_frames, before.fallback_frames);
    assert_eq!(after.tile_frames, before.tile_frames + 1);
    assert!(
        after.tile_hits > before.tile_hits,
        "tiles outside the scroller must stay cached: before {before:?} after {after:?}"
    );
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=3).contains(&rendered),
        "only tiles intersecting the scroller should re-render, got {rendered}: {after:?}"
    );
}

#[test]
fn recycled_frame_buffers_are_reused_for_scroll_hover_and_selection() {
    let server = data_server(
        "<!doctype html><title>FramePool</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #x{width:200px;height:60px;background:#eeeeee}\
         #x:hover{background:#cc8844}\
         #text{font-size:20px;line-height:28px;padding:4px 8px;width:280px}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"x\"></div>\
         <div id=\"text\">Alpha beta gamma delta epsilon zeta eta theta \
         iota kappa lambda mu nu xi omicron pi rho sigma tau</div>\
         <div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let load_frame = last_frame(&load).expect("load frame");
    let frame_bytes = load_frame.pixels.len();

    // Invalid buffers are dropped without triggering a repaint.
    let rejected = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: vec![0u8; 6],
    });
    assert!(rejected.is_empty());
    let empty = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: Vec::new(),
    });
    assert!(empty.is_empty());
    let stats = engine.frame_pool_stats();
    assert_eq!(stats.rejected, 2);
    assert_eq!(stats.buffered, 0);

    // Recycle a sentinel-filled full-frame buffer; the next scroll tile
    // assembly must reuse it and overwrite every byte.
    let mut sentinel = load_frame.pixels;
    sentinel.fill(0xEE);
    let recycled = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: sentinel,
    });
    assert!(recycled.is_empty(), "recycling must not emit events");
    let stats = engine.frame_pool_stats();
    assert_eq!(stats.buffered, 1);
    assert_eq!(stats.buffered_bytes, frame_bytes);
    let reused_before_scroll = stats.reused;

    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 20.0,
    });
    let scroll_frame = last_frame(&scroll).expect("scroll frame");
    assert_eq!(
        engine.frame_pool_stats().reused,
        reused_before_scroll + 1,
        "scroll frame should reuse the recycled buffer"
    );
    assert_eq!(engine.frame_pool_stats().buffered, 0);
    assert_matches_reference(&engine, &scroll_frame, "recycled scroll frame");
    assert_eq!(engine.scroll_tile_stats().fallback_frames, 0);

    // Recycle a sentinel-filled scroll frame, then trigger a paint-only hover
    // repaint; it must reuse the buffer and match a fresh render.
    let mut sentinel = scroll_frame.pixels;
    sentinel.fill(0xEE);
    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: sentinel,
    });
    let (x, y) = node_center(&engine, "x");
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    let hover_tick = engine.tick(1_000);
    let hover_frame = last_frame(&hover_tick).expect("hover frame");
    assert_eq!(
        engine.frame_pool_stats().reused,
        reused_before_scroll + 2,
        "hover repaint should reuse the recycled buffer"
    );
    assert_matches_reference(&engine, &hover_frame, "recycled hover frame");

    // Recycle a sentinel-filled hover frame, then drag a text selection; the
    // partial selection repaint must reuse the buffer without stale pixels.
    let mut sentinel = hover_frame.pixels;
    sentinel.fill(0xEE);
    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: sentinel,
    });
    let fragments = engine.layout().text_fragments().to_vec();
    let alpha = fragments
        .iter()
        .find(|fragment| fragment.text.contains("Alpha"))
        .expect("Alpha fragment");
    let sigma = fragments
        .iter()
        .find(|fragment| fragment.text.contains("sigma"))
        .expect("sigma fragment");
    let scroll_y = engine.scroll().y;
    let start = (
        alpha.rect.x + alpha.rect.width * 0.1,
        alpha.rect.y + alpha.rect.height * 0.5 - scroll_y,
    );
    let end = (
        sigma.rect.x + sigma.rect.width * 0.85,
        sigma.rect.y + sigma.rect.height * 0.5 - scroll_y,
    );
    let down = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    if let Some(frame) = last_frame(&down) {
        let mut pixels = frame.pixels;
        pixels.fill(0xEE);
        let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
            tab_id: tab(),
            pixels,
        });
    }
    let reused_before_selection = engine.frame_pool_stats().reused;
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let selection_frame = last_frame(&moved).expect("selection frame");
    assert!(
        engine.selected_text().is_some(),
        "selection drag should select text"
    );
    assert_eq!(
        engine.frame_pool_stats().reused,
        reused_before_selection + 1,
        "selection repaint should reuse the recycled buffer"
    );
    assert_matches_reference(&engine, &selection_frame, "recycled selection frame");
    assert!(engine.frame_pool_stats().buffered <= browser_engine::FRAME_BUFFER_POOL_MAX_BUFFERS);
    assert!(
        engine.frame_pool_stats().buffered_bytes <= browser_engine::FRAME_BUFFER_POOL_MAX_BYTES
    );
}

fn child_frame_id_by_name(engine: &PageEngine, name: &str) -> FrameId {
    engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == name)
        .expect("child frame by name")
}

#[test]
fn hover_sticky_header_transform_opacity_partial_and_overlay_cache() {
    let server = data_server(
        "<!doctype html><title>HoverStickyTransform</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #h{position:sticky;top:0;height:40px;background:#eeeeee;transform:translateX(0px)}\
         #h:hover{transform:translateX(8px);opacity:0.7;background:#ff0000}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"h\"></div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    // Populate tiles at a far scroll offset, then pin the sticky header.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1100.0,
    });
    let before = last_frame(&up).expect("scroll to sticky");
    assert_eq!(pixel(&before, 20, 20), [0xee, 0xee, 0xee, 255]);
    let stats_before = engine.scroll_tile_stats();
    let epoch = engine.layout().layout_epoch();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("sticky transform hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "sticky transform/opacity hover must not relayout"
    );
    assert_matches_reference(&engine, &frame, "sticky transform/opacity hover");
    assert_ne!(
        pixel(&frame, 20, 20),
        [0xee, 0xee, 0xee, 255],
        "sticky header hover paint must update"
    );
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, stats_before.tiles_seeded,
        "hover repaint must not seed tiles"
    );
    assert!(
        after_hover.overlay_cache_misses > stats_before.overlay_cache_misses,
        "hover rebuild must invalidate the cached overlay layer: {stats_before:?} -> {after_hover:?}"
    );

    // Hover off is partial too and restores the original opaque paint.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 230.0,
    });
    let off_tick = engine.tick(2_000);
    let off_frame = last_frame(&off_tick).expect("sticky hover off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &off_frame, "sticky hover off");
    assert_eq!(pixel(&off_frame, 20, 20), [0xee, 0xee, 0xee, 255]);

    // A small scroll keeps the opaque sticky content at the same viewport
    // position and reuses the overlay layer rebuilt on hover-off.
    let after_off = engine.scroll_tile_stats();
    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 5.0,
    });
    let scroll_frame = last_frame(&scroll).expect("scroll after sticky hover off");
    assert_matches_reference(&engine, &scroll_frame, "scroll after sticky hover off");
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.overlay_cache_hits > after_off.overlay_cache_hits,
        "opaque overlay layer must be reused after hover-off: {after_off:?} -> {after_scroll:?}"
    );

    // Offscreen tiles cached before the hover remain reusable.
    let after_scroll_base = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1095.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll down after sticky hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_scroll_base.tile_hits,
        "sticky hover must preserve offscreen tiles: {after_scroll_base:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_scroll_base.tiles_rendered;
    assert!(
        rendered <= 8,
        "sticky hover should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn hover_fixed_child_at_nonzero_scroll_partial_and_parity() {
    let server = data_server(
        "<!doctype html><title>HoverFixedChild</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #p{position:absolute;left:20px;top:20px;width:140px;height:90px;\
            background:#00aa00;transform:translateX(0px)}\
         #f{position:fixed;left:10px;top:10px;width:60px;height:40px;\
            background:#ffcc00;transform:translate(0px,0px)}\
         #f:hover{transform:translate(6px,4px);opacity:0.8;background:#ff00ff}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"p\"><div id=\"f\"></div></div>\
         <div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -900.0,
    });
    assert!(last_frame(&up).is_some());
    assert_eq!(engine.scroll().y, 300.0);
    let seeded = engine.scroll_tile_stats();
    let epoch = engine.layout().layout_epoch();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 30.0,
        y: 25.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("fixed child hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "fixed child hover must not relayout"
    );
    assert_matches_reference(&engine, &frame, "fixed child hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, seeded.tiles_seeded,
        "fixed child hover must not seed tiles"
    );
    assert!(
        after_hover.overlay_cache_misses > seeded.overlay_cache_misses,
        "fixed child hover rebuild must invalidate the overlay layer: {seeded:?} -> {after_hover:?}"
    );

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 230.0,
    });
    let off_tick = engine.tick(2_000);
    let off_frame = last_frame(&off_tick).expect("fixed child hover off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &off_frame, "fixed child hover off");

    let after_off = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 900.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after fixed child hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_off.tile_hits,
        "fixed child hover must preserve offscreen tiles: {after_off:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_off.tiles_rendered;
    assert!(
        rendered <= 8,
        "fixed child hover should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn hover_rotated_skewed_escaping_absolute_in_scrolled_clip_partial() {
    let server = data_server(
        "<!doctype html><title>HoverClipEscape</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #wrap{position:relative;width:280px;height:180px;margin:20px;\
               transform:rotate(6deg) skewX(3deg);background:#dddddd}\
         #scroller{width:200px;height:100px;overflow:auto;background:#eeeeee}\
         #inner{height:500px;background:#ccddee}\
         #esc{position:absolute;left:200px;top:20px;width:50px;height:30px;\
              background:#ff0000;transform:translateX(0px)}\
         #esc:hover{transform:translateX(6px);opacity:0.8;background:#00ff00}\
         #tall{height:2200px;background:#ffffff}\
         </style><body><div id=\"wrap\"><div id=\"scroller\"><div id=\"inner\"></div>\
         <div id=\"esc\"></div></div></div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    // Populate offscreen root tiles before scrolling the inner container.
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

    // Hover the scroller area (no matching hover rule) and scroll it.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 60.0,
        y: 60.0,
    });
    let _ = engine.tick(500);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 80.0,
    });
    assert!(last_frame(&scrolled).is_some());
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    assert_eq!(engine.inner_scroll(scroller).y, 80.0);

    let esc = engine.dom().get_element_by_id("esc").unwrap();
    let esc_rect = engine.layout().node_rect(esc).unwrap();
    let matrix = engine
        .layout()
        .node_visual_matrix(esc, browser_layout::VisualViewport::root(engine.scroll()))
        .expect("escaped absolute visual matrix");
    let center = matrix.transform_point(Point::new(
        esc_rect.x + esc_rect.width * 0.5,
        esc_rect.y + esc_rect.height * 0.5,
    ));
    let viewport = Point::new(
        (center.x - engine.scroll().x) * engine.zoom(),
        (center.y - engine.scroll().y) * engine.zoom(),
    );
    let before_hover = engine.scroll_tile_stats();
    let epoch = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: viewport.x,
        y: viewport.y,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("clip-escape hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "clip-escape hover must not relayout"
    );
    assert_matches_reference(&engine, &frame, "clip-escape rotated hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before_hover.tiles_seeded,
        "clip-escape hover must not seed tiles"
    );

    // Move off the escaping absolute (partial hover-off), then verify that
    // offscreen root tiles survive: the invalidation bounds were resolved
    // through the rotated ancestor and the escaped inner-scroll clip.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let off_tick = engine.tick(1_500);
    let off_frame = last_frame(&off_tick).expect("clip-escape hover off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &off_frame, "clip-escape hover off");
    let after_off = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after clip-escape hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_off.tile_hits,
        "clip-escape hover must preserve offscreen tiles: {after_off:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_off.tiles_rendered;
    assert!(
        rendered <= 8,
        "clip-escape hover should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn hover_large_8k_box_subtree_partial_preserves_offscreen_tiles() {
    let mut html = String::from(
        "<!doctype html><title>HoverLargeSubtree</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #wrap{width:300px;height:40px;background:#eeeeee;opacity:1;font-size:0;line-height:1px}\
         #wrap:hover{opacity:0.8;background:#ff0000}\
         .b{display:inline-block;width:1px;height:1px;background:#000000}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"wrap\">",
    );
    for _ in 0..8000 {
        html.push_str("<span class=\"b\"></span>");
    }
    html.push_str("</div><div id=\"tall\"></div></body>");
    let server = data_server(&html);
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    assert!(
        engine.layout().box_count() >= 8000,
        "test fixture must exceed the old 4096-box subtree cap: {}",
        engine.layout().box_count()
    );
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
    let epoch = engine.layout().layout_epoch();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 10.0,
        y: 10.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("large subtree hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "large subtree opacity hover must not relayout"
    );
    assert_matches_reference(&engine, &frame, "large 8k-box subtree hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "large subtree hover must not seed tiles"
    );
    assert_eq!(
        after_hover.fallback_frames, before.fallback_frames,
        "large subtree hover must stay on the tile path"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after large subtree hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "large subtree hover must preserve offscreen tiles: {after_hover:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_hover.tiles_rendered;
    assert!(
        rendered <= 8,
        "large subtree hover should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn child_hover_and_selection_inside_sticky_or_fixed_parent_preserve_tiles() {
    for (label, parent_css) in [
        ("sticky", "#h{position:sticky;top:0;"),
        ("fixed", "#h{position:fixed;left:0;top:0;"),
    ] {
        let page_html = format!(
            "<!doctype html><style>html,body{{margin:0;padding:0;background:#fff}}\
             {parent_css}width:280px;height:130px;background:#eeeeee}}\
             iframe{{display:block;width:240px;height:110px;border:0}}\
             #tall{{height:2400px;background:#fff}}</style>\
             <body><div id=\"h\"><iframe name=\"child\" src=\"/child\"></iframe></div>\
             <div id=\"tall\"></div></body>"
        );
        let server = TestServer::start(move |request| match request.path() {
            "/page" => TestResponse::html(page_html.clone()),
            "/child" => TestResponse::html(
                "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
                 #link{display:block;width:180px;height:40px;background:#00ff00}\
                 #link:hover{background:#ff0000}\
                 #text{font-size:18px;line-height:24px;width:220px}</style>\
                 <body><a id=\"link\" href=\"/next\">link</a>\
                 <div id=\"text\">Child alpha beta gamma delta</div>\
                 <div style=\"height:700px\"></div></body>",
            ),
            "/next" => TestResponse::html("<!doctype html><p>next</p>"),
            _ => TestResponse::not_found(),
        });
        let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
        assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
        let child_id = child_frame_id_by_name(&engine, "child");
        let down = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: 1200.0,
        });
        assert!(last_frame(&down).is_some());
        let up = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: -1100.0,
        });
        assert!(last_frame(&up).is_some());
        assert_eq!(engine.scroll().y, 100.0);
        let before_hover = engine.scroll_tile_stats();
        let root_epoch = engine.layout().layout_epoch();
        let child_epoch = engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch();

        let link = engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .get_element_by_id("link")
            .unwrap();
        let link_rect = engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .node_rect(link)
            .unwrap();
        let (hx, hy) = child_point_to_root_viewport(
            &engine,
            child_id,
            Point::new(
                link_rect.x + link_rect.width * 0.5,
                link_rect.y + link_rect.height * 0.5,
            ),
        );
        let _ = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: hx,
            y: hy,
        });
        let tick = engine.tick(1_000);
        let frame = last_frame(&tick).expect("child hover in parent overlay frame");
        assert_eq!(engine.layout().layout_epoch(), root_epoch, "{label}");
        assert_eq!(
            engine
                .frame_document(child_id)
                .unwrap()
                .layout
                .layout_epoch(),
            child_epoch,
            "{label}: child hover must not relayout child"
        );
        assert_matches_reference(&engine, &frame, &format!("{label} parent child hover"));
        let after_hover = engine.scroll_tile_stats();
        assert_eq!(
            after_hover.tiles_seeded, before_hover.tiles_seeded,
            "{label}: child hover must not seed tiles"
        );

        // Hover off, then verify offscreen tiles survive.
        let _ = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: 310.0,
            y: 230.0,
        });
        let off = engine.tick(1_500);
        let off_frame = last_frame(&off).expect("child hover off frame");
        assert_matches_reference(&engine, &off_frame, &format!("{label} hover off"));
        let after_off = engine.scroll_tile_stats();
        let down_again = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: 1100.0,
        });
        assert_matches_reference(
            &engine,
            &last_frame(&down_again).unwrap(),
            &format!("{label} scroll after hover"),
        );
        let after_down = engine.scroll_tile_stats();
        assert!(
            after_down.tile_hits > after_off.tile_hits,
            "{label}: child hover in overlay parent must preserve offscreen tiles: {after_off:?} -> {after_down:?}"
        );
        let rendered = after_down.tiles_rendered - after_off.tiles_rendered;
        assert!(
            rendered <= 8,
            "{label}: child hover should not re-render offscreen tiles, got {rendered}"
        );

        // Return to the sticky/fixed header and drag a selection in the child.
        let back = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: -1100.0,
        });
        assert!(last_frame(&back).is_some());
        let fragments = engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .text_fragments()
            .to_vec();
        let alpha = fragments
            .iter()
            .find(|f| f.text.contains("alpha"))
            .expect("alpha fragment");
        let delta = fragments
            .iter()
            .find(|f| f.text.contains("delta"))
            .expect("delta fragment");
        let start = child_point_to_root_viewport(
            &engine,
            child_id,
            Point::new(
                alpha.rect.x + alpha.rect.width * 0.1,
                alpha.rect.y + alpha.rect.height * 0.5,
            ),
        );
        let end = child_point_to_root_viewport(
            &engine,
            child_id,
            Point::new(
                delta.rect.x + delta.rect.width * 0.85,
                delta.rect.y + delta.rect.height * 0.5,
            ),
        );
        let _ = engine.handle_command(UiToEngine::PointerDown {
            tab_id: tab(),
            x: start.0,
            y: start.1,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
        });
        let before_sel = engine.scroll_tile_stats();
        let moved = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: end.0,
            y: end.1,
        });
        let sel_frame = last_frame(&moved).expect("child selection in overlay parent");
        assert_eq!(engine.layout().layout_epoch(), root_epoch, "{label}");
        assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
        assert_matches_reference(
            &engine,
            &sel_frame,
            &format!("{label} parent child selection"),
        );
        let after_sel = engine.scroll_tile_stats();
        let _ = engine.handle_command(UiToEngine::PointerUp {
            tab_id: tab(),
            x: end.0,
            y: end.1,
            button: MouseButton::Left,
            modifiers: Modifiers::NONE,
        });
        let _ = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: 310.0,
            y: 230.0,
        });
        let _ = engine.tick(2_000);
        let before_sel_scroll = engine.scroll_tile_stats();
        let down_sel = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: 1100.0,
        });
        assert_matches_reference(
            &engine,
            &last_frame(&down_sel).unwrap(),
            &format!("{label} scroll after child selection"),
        );
        let after_sel_down = engine.scroll_tile_stats();
        assert!(
            after_sel_down.tile_hits > before_sel_scroll.tile_hits,
            "{label}: child selection in overlay parent must preserve offscreen tiles: {before_sel_scroll:?} -> {after_sel_down:?}"
        );
        let rendered = after_sel_down.tiles_rendered - before_sel_scroll.tiles_rendered;
        assert!(
            rendered <= 8,
            "{label}: child selection should not re-render offscreen tiles, got {rendered}"
        );
        let _ = (before_sel, after_sel);
    }
}

#[test]
fn child_hover_layout_change_preserves_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:120px}iframe{display:block;width:240px;height:160px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <div id=\"spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #link{display:block;width:100px;height:50px;background:#00ff00}\
             #link:hover{width:190px;height:80px;background:#ff0000}</style>\
             <a id=\"link\" href=\"/next\">link</a>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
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
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();

    let link = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let link_rect = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .node_rect(link)
        .unwrap();
    let (hx, hy) = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            link_rect.x + link_rect.width * 0.5,
            link_rect.y + link_rect.height * 0.5,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: hx,
        y: hy,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("child layout hover frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_ne!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch,
        "width/height hover must relayout the child"
    );
    assert_matches_reference(&engine, &frame, "child layout-changing hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "child layout hover must not seed root tiles"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after child layout hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "child layout hover must preserve root tiles outside the frame: {after_hover:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_hover.tiles_rendered;
    assert!(
        rendered <= 8,
        "child layout hover should not re-render offscreen root tiles, got {rendered}"
    );
}

#[test]
fn child_wheel_scroll_under_root_transform_preserves_root_tiles() {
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
             #ctall{height:1200px;background:#ccddee}</style><body><div id=\"ctall\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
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
    // Pointer over the child frame so the wheel targets the child page.
    let (px, py) = child_point_to_root_viewport(&engine, child_id, Point::new(60.0, 80.0));
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: px,
        y: py,
    });
    let _ = engine.tick(500);
    let before = engine.scroll_tile_stats();
    let root_epoch = engine.layout().layout_epoch();
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 90.0,
    });
    let frame = last_frame(&scrolled).expect("child page scroll frame");
    assert_eq!(engine.frame_document(child_id).unwrap().scroll.y, 90.0);
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_matches_reference(&engine, &frame, "child scroll under root transform");
    let after_scroll = engine.scroll_tile_stats();
    assert_eq!(
        after_scroll.fallback_frames, before.fallback_frames,
        "child scroll under root transform must stay on the tile path"
    );

    // Offscreen root tiles outside the transformed iframe stay cached.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let _ = engine.tick(1_000);
    let after_retarget = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "root scroll after transformed child scroll",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_retarget.tile_hits,
        "child scroll under root transform must preserve offscreen root tiles: {after_retarget:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_retarget.tiles_rendered;
    assert!(
        rendered <= 8,
        "child scroll under root transform should not re-render offscreen root tiles, got {rendered}"
    );
}

#[test]
fn zoomed_root_child_hover_and_selection_preserve_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:120px;height:70px;border:0}\
             #tall{height:1200px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #link{display:block;width:90px;height:24px;background:#00ff00}\
             #link:hover{background:#ff0000}\
             #text{font-size:12px;line-height:16px;width:110px}</style>\
             <a id=\"link\" href=\"/next\">link</a>\
             <div id=\"text\">alpha beta gamma</div>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let config = Config::default();
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(Size::new(320.0, 240.0))
        .with_scale_factor(1.0)
        .with_zoom(2.0);
    let mut engine = PageEngine::new(TabId(1), cfg, net, None);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 600.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -600.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let root_epoch = engine.layout().layout_epoch();
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();

    let link = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let link_rect = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .node_rect(link)
        .unwrap();
    let (hx, hy) = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            link_rect.x + link_rect.width * 0.5,
            link_rect.y + link_rect.height * 0.5,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: hx,
        y: hy,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("zoomed child hover frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch
    );
    assert_matches_reference(&engine, &frame, "zoomed child hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(after_hover.tiles_seeded, before.tiles_seeded);

    // Selection drag inside the child at 200% zoom.
    let fragments = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .text_fragments()
        .to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("alpha"))
        .expect("alpha fragment");
    let gamma = fragments
        .iter()
        .find(|f| f.text.contains("gamma"))
        .expect("gamma fragment");
    let start = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            alpha.rect.x + alpha.rect.width * 0.1,
            alpha.rect.y + alpha.rect.height * 0.5,
        ),
    );
    let end = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            gamma.rect.x + gamma.rect.width * 0.85,
            gamma.rect.y + gamma.rect.height * 0.5,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let sel_frame = last_frame(&moved).expect("zoomed child selection frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
    assert_matches_reference(&engine, &sel_frame, "zoomed child selection");

    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 220.0,
    });
    let _ = engine.tick(2_000);
    let before_scroll = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 600.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after zoomed child selection",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > before_scroll.tile_hits,
        "zoomed child hover/selection must preserve offscreen root tiles: {before_scroll:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - before_scroll.tiles_rendered;
    assert!(
        rendered <= 8,
        "zoomed child hover/selection should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn hidden_tab_retains_frame_pool_until_suspend_close_or_trim() {
    let server = data_server(
        "<!doctype html><style>html,body{margin:0;background:#ffffff}\
         #x{height:80px;background:#eeeeee}</style><body><div id=\"x\"></div></body>",
    );
    let mut engine = make_engine(Size::new(200.0, 150.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let frame_bytes = last_frame(&load).expect("load frame").pixels.len();

    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: vec![0xEEu8; frame_bytes],
    });
    assert_eq!(engine.frame_pool_stats().buffered, 1);

    let hide = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: false,
    });
    assert!(!hide.is_empty(), "hidden visibility reports memory");
    let stats = engine.frame_pool_stats();
    assert_eq!(stats.buffered, 1, "hidden tab must retain pooled buffers");
    assert_eq!(stats.buffered_bytes, frame_bytes);
    assert!(engine.memory_stats().other_bytes >= frame_bytes);

    let reused_before = stats.reused;
    let show = engine.handle_command(UiToEngine::SetVisibility {
        tab_id: tab(),
        visible: true,
    });
    let frame = last_frame(&show).expect("show frame");
    assert_matches_reference(&engine, &frame, "hidden tab show frame");
    let stats = engine.frame_pool_stats();
    assert_eq!(
        stats.reused,
        reused_before + 1,
        "show repaint must reuse the retained hidden-tab buffer"
    );

    // A viewport resize invalidates old-size buffers and clears the pool.
    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: vec![0u8; frame_bytes],
    });
    assert_eq!(engine.frame_pool_stats().buffered, 1);
    let _ = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 220,
        height: 160,
        scale_factor: 1.0,
    });
    assert_eq!(
        engine.frame_pool_stats().buffered,
        0,
        "resize clears stale frame buffers"
    );

    // Trim, suspend and close still clear the pool.
    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: vec![0u8; frame_bytes],
    });
    assert_eq!(engine.frame_pool_stats().buffered, 1);
    let _ = engine.handle_command(UiToEngine::TrimMemory {
        tab_id: tab(),
        level: browser_common::MemoryTrimLevel::Warm,
    });
    assert_eq!(engine.frame_pool_stats().buffered, 0, "trim clears pool");

    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: vec![0u8; frame_bytes],
    });
    assert_eq!(engine.frame_pool_stats().buffered, 1);
    let _ = engine.handle_command(UiToEngine::SuspendTab { tab_id: tab() });
    assert_eq!(engine.frame_pool_stats().buffered, 0, "suspend clears pool");

    let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
        tab_id: tab(),
        pixels: vec![0u8; frame_bytes],
    });
    assert_eq!(engine.frame_pool_stats().buffered, 1);
    let _ = engine.handle_command(UiToEngine::CloseTab { tab_id: tab() });
    assert_eq!(engine.frame_pool_stats().buffered, 0, "close clears pool");
}

fn select_root_text(engine: &mut PageEngine, alpha: &str, omega: &str) {
    let fragments = engine.layout().text_fragments().to_vec();
    let start_frag = fragments
        .iter()
        .find(|f| f.text.contains(alpha))
        .expect("selection start fragment");
    let end_frag = fragments
        .iter()
        .find(|f| f.text.contains(omega))
        .expect("selection end fragment");
    let start = Point::new(
        start_frag.rect.x + start_frag.rect.width * 0.1,
        start_frag.rect.y + start_frag.rect.height * 0.5,
    );
    let end = Point::new(
        end_frag.rect.x + end_frag.rect.width * 0.85,
        end_frag.rect.y + end_frag.rect.height * 0.5,
    );
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.x,
        y: start.y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.x,
        y: end.y,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.x,
        y: end.y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
}

#[test]
fn root_selection_clear_and_replace_preserve_tiles_and_parity() {
    let server = data_server(
        "<!doctype html><title>SelectionClearPaths</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #text{font-size:20px;line-height:28px;padding:4px 8px;width:280px}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"text\">Alpha beta gamma delta epsilon zeta eta theta \
         iota kappa lambda mu nu xi omicron pi rho sigma tau</div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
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
    let epoch = engine.layout().layout_epoch();

    select_root_text(&mut engine, "Alpha", "sigma");
    assert!(engine.selected_text().is_some());

    // Escape clears the selection using the old highlight rects.
    let cleared = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Escape", "Escape", None, Modifiers::NONE),
    });
    let frame = last_frame(&cleared).expect("escape selection clear frame");
    assert_eq!(engine.selected_text(), None);
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &frame, "escape selection clear");
    let after_escape = engine.scroll_tile_stats();

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after escape clear",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_escape.tile_hits,
        "escape selection clear must preserve offscreen tiles: {after_escape:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_escape.tiles_rendered;
    assert!(
        rendered <= 8,
        "escape selection clear should not re-render offscreen tiles, got {rendered}"
    );
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });

    // Replacing a selection by pointer-down on selectable text clears the old
    // highlight with its old rects instead of leaving stale pixels.
    select_root_text(&mut engine, "Alpha", "sigma");
    assert!(engine.selected_text().is_some());
    let fragments = engine.layout().text_fragments().to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("Alpha"))
        .expect("Alpha fragment");
    let replace_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: alpha.rect.x + alpha.rect.width * 0.2,
        y: alpha.rect.y + alpha.rect.height * 0.5,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let replace_frame = last_frame(&replace_events).expect("selection replace frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &replace_frame, "selection replace pointer down");
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: alpha.rect.x + alpha.rect.width * 0.2,
        y: alpha.rect.y + alpha.rect.height * 0.5,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let after_replace = engine.scroll_tile_stats();
    let down_replace = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_replace).unwrap(),
        "scroll after selection replace",
    );
    let after_replace_down = engine.scroll_tile_stats();
    assert!(
        after_replace_down.tile_hits > after_replace.tile_hits,
        "selection replace must preserve offscreen tiles: {after_replace:?} -> {after_replace_down:?}"
    );
    let rendered = after_replace_down.tiles_rendered - after_replace.tiles_rendered;
    assert!(
        rendered <= 8,
        "selection replace should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn root_selection_clear_on_child_click_preserves_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #text{font-size:20px;line-height:28px;padding:4px 8px;width:280px}\
             iframe{display:block;width:240px;height:140px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <div id=\"text\">Root alpha beta gamma delta</div>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #box{width:200px;height:100px;background:#ccddee}</style>\
             <body><div id=\"box\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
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
    let epoch = engine.layout().layout_epoch();
    select_root_text(&mut engine, "Root", "delta");
    assert!(engine.selected_text().is_some());

    // Clicking a non-text area inside the child clears the root selection and
    // focuses the child; both old root highlight rects and the child viewport
    // are invalidated partially.
    let (cx, cy) = child_point_to_root_viewport(&engine, child_id, Point::new(100.0, 70.0));
    let down_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: cx,
        y: cy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let up_events = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: cx,
        y: cy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let frame = last_frame(&down_events)
        .or_else(|| last_frame(&up_events))
        .expect("root selection clear on child click frame");
    assert_eq!(engine.selected_text(), None);
    assert_eq!(engine.focused_frame(), child_id);
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &frame, "root selection clear on child click");
    let after_click = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after root selection clear on child click",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_click.tile_hits,
        "root selection clear on child click must preserve offscreen tiles: {after_click:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_click.tiles_rendered;
    assert!(
        rendered <= 8,
        "root selection clear on child click should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn child_selection_clear_via_root_click_preserves_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:140px;border:0}\
             #roottext{font-size:20px;line-height:28px;padding:4px 8px;width:280px}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"roottext\">Root alpha beta gamma delta</div><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #text{font-size:18px;line-height:26px;padding:4px;width:250px}</style>\
             <div id=\"text\">Child alpha beta gamma delta epsilon zeta eta theta</div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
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

    let fragments = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .text_fragments()
        .to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("alpha"))
        .expect("alpha fragment");
    let theta = fragments
        .iter()
        .find(|f| f.text.contains("theta"))
        .expect("theta fragment");
    let start = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            alpha.rect.x + alpha.rect.width * 0.1,
            alpha.rect.y + alpha.rect.height * 0.5,
        ),
    );
    let end = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            theta.rect.x + theta.rect.width * 0.85,
            theta.rect.y + theta.rect.height * 0.5,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    assert!(engine.frame_document(child_id).unwrap().selection.is_some());

    // Click root text to clear the child selection and focus root.
    let root_text = engine.dom().get_element_by_id("roottext").unwrap();
    let root_rect = engine.layout().node_rect(root_text).unwrap();
    let click_x = root_rect.x + 20.0;
    let click_y = root_rect.y + 12.0;
    let down_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: click_x,
        y: click_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let up_events = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: click_x,
        y: click_y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let frame = last_frame(&down_events)
        .or_else(|| last_frame(&up_events))
        .expect("child selection clear frame");
    assert!(engine.frame_document(child_id).unwrap().selection.is_none());
    assert_eq!(engine.focused_frame(), FrameId::ROOT);
    assert_matches_reference(&engine, &frame, "child selection clear via root click");
    let after_clear = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after child selection clear",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_clear.tile_hits,
        "child selection clear must preserve offscreen tiles: {after_clear:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_clear.tiles_rendered;
    assert!(
        rendered <= 8,
        "child selection clear should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn child_selection_clear_clipped_out_keeps_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:260px;height:100px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #text{font-size:18px;line-height:24px;padding:4px;width:240px}\
             #ctall{height:1200px;background:#ddeeff}</style>\
             <div id=\"text\">Child alpha beta gamma delta</div><div id=\"ctall\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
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

    let fragments = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .text_fragments()
        .to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("alpha"))
        .expect("alpha fragment");
    let delta = fragments
        .iter()
        .find(|f| f.text.contains("delta"))
        .expect("delta fragment");
    let start = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            alpha.rect.x + alpha.rect.width * 0.1,
            alpha.rect.y + alpha.rect.height * 0.5,
        ),
    );
    let end = child_point_to_root_viewport(
        &engine,
        child_id,
        Point::new(
            delta.rect.x + delta.rect.width * 0.85,
            delta.rect.y + delta.rect.height * 0.5,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    assert!(engine.frame_document(child_id).unwrap().selection.is_some());

    // Scroll the child page so the selection highlight is clipped out of the
    // child viewport.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: start.0,
        y: start.1,
    });
    let _ = engine.tick(1_000);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 300.0,
    });
    assert!(last_frame(&scrolled).is_some());
    assert_eq!(engine.frame_document(child_id).unwrap().scroll.y, 300.0);
    // Refresh root paints at scroll 0 so every visible tile is cached before
    // measuring the clipped-out selection clear.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let _ = engine.tick(1_500);
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1.0,
    });
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1.0,
    });
    assert_eq!(engine.scroll().y, 0.0);
    let before_clear = engine.scroll_tile_stats();

    let cleared = engine.handle_command(UiToEngine::KeyInput {
        tab_id: tab(),
        key: KeyEvent::new("Escape", "Escape", None, Modifiers::NONE),
    });
    let frame = last_frame(&cleared).expect("clipped child selection clear frame");
    assert!(engine.frame_document(child_id).unwrap().selection.is_none());
    assert_matches_reference(&engine, &frame, "clipped child selection clear");
    let after_clear = engine.scroll_tile_stats();
    assert_eq!(
        after_clear.tiles_rendered, before_clear.tiles_rendered,
        "clipped-out child selection clear must not re-render any tiles: {before_clear:?} -> {after_clear:?}"
    );
    assert!(
        after_clear.tile_hits > before_clear.tile_hits,
        "clipped-out child selection clear should reuse cached tiles: {before_clear:?} -> {after_clear:?}"
    );
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let _ = engine.tick(2_000);
    let after_off = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after clipped child selection clear",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_off.tile_hits,
        "clipped child selection clear must preserve offscreen tiles: {after_off:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_off.tiles_rendered;
    assert!(
        rendered <= 8,
        "clipped child selection clear should not re-render offscreen tiles, got {rendered}"
    );
}

#[test]
fn child_form_edits_preserve_root_tiles_and_parity() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:280px;height:160px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #field{display:block;width:140px;height:24px}\
             #agree{display:block;width:20px;height:20px}\
             #choice{display:block;width:120px;height:22px}</style>\
             <body><input id=\"field\"><input id=\"agree\" type=\"checkbox\">\
             <select id=\"choice\"><option>one</option><option>two</option></select>\
             <div style=\"height:800px\"></div></body>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = child_frame_id_by_name(&engine, "child");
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

    let child_point = |engine: &PageEngine, id: &str| -> (f32, f32) {
        let node = engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .get_element_by_id(id)
            .unwrap();
        let rect = engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .node_rect(node)
            .unwrap();
        child_point_to_root_viewport(
            engine,
            child_id,
            Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
        )
    };

    // Text input: click, focus and type.
    let (fx, fy) = child_point(&engine, "field");
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: fx,
        y: fy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: fx,
        y: fy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let typed = engine.handle_command(UiToEngine::TextInput {
        tab_id: tab(),
        text: "hello".to_string(),
    });
    let frame = last_frame(&typed).expect("child text input frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    let field = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("field")
        .unwrap();
    assert!(matches!(
        engine.frame_document(child_id).unwrap().dom.form_state(field),
        Some(browser_dom::FormControlState::Text { value, .. }) if value == "hello"
    ));
    assert_matches_reference(&engine, &frame, "child text input");
    let after_text = engine.scroll_tile_stats();

    // Checkbox toggle.
    let (ax, ay) = child_point(&engine, "agree");
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: ax,
        y: ay,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let checked = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: ax,
        y: ay,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let frame = last_frame(&checked).expect("child checkbox frame");
    let agree = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("agree")
        .unwrap();
    assert!(matches!(
        engine
            .frame_document(child_id)
            .unwrap()
            .dom
            .form_state(agree),
        Some(browser_dom::FormControlState::Checkbox { checked: true })
    ));
    assert_matches_reference(&engine, &frame, "child checkbox");
    let after_checkbox = engine.scroll_tile_stats();
    assert!(
        after_checkbox.tiles_rendered - after_text.tiles_rendered <= 12,
        "child text/checkbox edits should invalidate bounded tiles: {after_text:?} -> {after_checkbox:?}"
    );

    // Select focus/click.
    let (sx, sy) = child_point(&engine, "choice");
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: sx,
        y: sy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let select_events = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: sx,
        y: sy,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    if let Some(frame) = last_frame(&select_events) {
        assert_matches_reference(&engine, &frame, "child select click");
    }
    let after_select = engine.scroll_tile_stats();
    assert_eq!(engine.layout().layout_epoch(), root_epoch);

    // Retarget the pointer to the root page so the wheel scrolls the root.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let _ = engine.tick(1_000);

    // Offscreen root tiles survive every child form edit.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after child form edits",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_select.tile_hits,
        "child form edits must preserve offscreen tiles: {after_select:?} -> {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_select.tiles_rendered;
    assert!(
        rendered <= 8,
        "child form edits should not re-render offscreen tiles, got {rendered}"
    );
}

fn assert_eq_pixels(
    frame: &browser_common::RenderedFrame,
    reference: &browser_common::RenderedFrame,
    label: &str,
) {
    assert_eq!(
        (frame.width, frame.height),
        (reference.width, reference.height),
        "{label}"
    );
    if frame.pixels != reference.pixels {
        let mismatch = frame
            .pixels
            .iter()
            .zip(reference.pixels.iter())
            .position(|(a, b)| a != b);
        panic!("{label}: frame differs from full render at byte {mismatch:?}");
    }
}

#[test]
fn nested_inner_scrolls_preserve_unaffected_tiles() {
    let nested_rows = (0..15)
        .map(|index| {
            let color = if index % 2 == 0 { "#228844" } else { "#884422" };
            format!("<div style=\"height:20px;background:{color}\"></div>")
        })
        .collect::<String>();
    let html = format!(
        "<!doctype html><title>NestedTiles</title><style>\
         html,body{{margin:0;padding:0;background:#fff}}\
         #spacer{{height:120px}}\
         #outer{{width:300px;height:200px;overflow:auto;background:#fff}}\
         #nested{{width:150px;height:80px;overflow:auto;margin-left:20px;margin-top:60px;background:#eee}}\
         #outer-content{{height:600px;background:#ddeeff}}\
         #tall{{height:1600px;background:#fff}}\
         </style><body><div id=\"spacer\"></div><div id=\"outer\">\
         <div id=\"nested\"><div id=\"nested-content\">{nested_rows}</div></div>\
         <div id=\"outer-content\"></div></div><div id=\"tall\"></div></body>"
    );
    let server = data_server(&html);
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let outer = engine.dom().get_element_by_id("outer").unwrap();
    let nested = engine.dom().get_element_by_id("nested").unwrap();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 390.0,
        y: 290.0,
    });
    let _ = engine.tick(1_000);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    let frame = last_frame(&scrolled).expect("page scroll frame");
    assert_eq_pixels(&frame, &reference_frame(&engine), "page scroll");

    let before_nested = engine.scroll_tile_stats();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 80.0,
        y: 120.0,
    });
    let _ = engine.tick(2_000);
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 40.0,
    });
    assert_eq!(engine.inner_scroll(nested).y, 40.0);
    assert_eq!(engine.inner_scroll(outer).y, 0.0);
    let frame = last_frame(&events).expect("nested scroll frame");
    assert_matches_reference(&engine, &frame, "nested inner scroll");
    let after_nested = engine.scroll_tile_stats();
    assert_eq!(after_nested.fallback_frames, before_nested.fallback_frames);
    assert!(after_nested.tile_hits > before_nested.tile_hits);
    let rendered = after_nested.tiles_rendered - before_nested.tiles_rendered;
    assert!(
        (1..=3).contains(&rendered),
        "nested scroll should only re-render its tiles, got {rendered}"
    );

    let before_outer = engine.scroll_tile_stats();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 280.0,
        y: 120.0,
    });
    let _ = engine.tick(3_000);
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 30.0,
    });
    assert_eq!(engine.inner_scroll(outer).y, 30.0);
    assert_eq!(engine.inner_scroll(nested).y, 40.0);
    let frame = last_frame(&events).expect("outer scroll frame");
    assert_matches_reference(&engine, &frame, "outer inner scroll with nested offset");
    let after_outer = engine.scroll_tile_stats();
    assert!(after_outer.tile_hits > before_outer.tile_hits);
    let rendered = after_outer.tiles_rendered - before_outer.tiles_rendered;
    assert!(
        rendered < 8,
        "outer scroll must keep some visible tiles cached, rendered {rendered}"
    );
}

#[test]
fn child_frame_scroll_preserves_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:220px}iframe{display:block;margin-left:20px;width:200px;height:120px;border:0}\
             #tall{height:1600px;background:#fff}</style>\
             <div id=\"spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #inner{width:160px;height:60px;overflow:auto;background:#eee}\
             #inner-content{height:300px;background:#ccddee}#child-tall{height:1000px;background:#ffeecc}</style>\
             <div id=\"inner\"><div id=\"inner-content\"></div></div><div id=\"child-tall\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let inner = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("inner")
        .unwrap();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 390.0,
        y: 290.0,
    });
    let _ = engine.tick(1_000);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 150.0,
    });
    let frame = last_frame(&scrolled).expect("page scroll frame");
    assert_eq_pixels(&frame, &reference_frame(&engine), "page scroll");

    // Child inner scroll: only tiles intersecting the iframe rect invalidate.
    let before_inner = engine.scroll_tile_stats();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 70.0,
        y: 100.0,
    });
    let _ = engine.tick(2_000);
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 30.0,
    });
    let child_inner = engine
        .frame_document(child_id)
        .unwrap()
        .inner_scroll
        .get(&inner)
        .copied()
        .unwrap_or(Point::ZERO);
    assert_eq!(child_inner.y, 30.0);
    let frame = last_frame(&events).expect("child inner scroll frame");
    assert_matches_reference(&engine, &frame, "child inner scroll");
    let after_inner = engine.scroll_tile_stats();
    assert_eq!(after_inner.fallback_frames, before_inner.fallback_frames);
    assert!(after_inner.tile_hits > before_inner.tile_hits);
    let rendered = after_inner.tiles_rendered - before_inner.tiles_rendered;
    assert!(
        (1..=3).contains(&rendered),
        "child inner scroll should only re-render iframe tiles, got {rendered}"
    );

    // Child page scroll: still only the iframe rect invalidates.
    let before_page = engine.scroll_tile_stats();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 120.0,
        y: 170.0,
    });
    let _ = engine.tick(3_000);
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 40.0,
    });
    let child_page = engine.frame_document(child_id).unwrap().scroll;
    assert_eq!(child_page.y, 40.0);
    let frame = last_frame(&events).expect("child page scroll frame");
    assert_matches_reference(&engine, &frame, "child page scroll");
    let after_page = engine.scroll_tile_stats();
    assert!(after_page.tile_hits > before_page.tile_hits);
    let rendered = after_page.tiles_rendered - before_page.tiles_rendered;
    assert!(
        (0..=3).contains(&rendered),
        "child page scroll should only re-render iframe tiles, got {rendered}"
    );
}

#[test]
fn child_frame_sticky_overlay_renders_through_sublist() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;margin:20px;width:240px;height:180px;border:0}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #header{position:sticky;top:0;height:30px;background:#cc0000}\
             #content{height:800px;background:#ddeeff}</style>\
             <div id=\"header\"></div><div id=\"content\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(400.0, 300.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let doc = engine.frame_document(child_id).unwrap();
    let sub = engine
        .display_list()
        .items()
        .iter()
        .find_map(|item| match item {
            browser_gfx::DisplayItem::SubList(sub) => Some(sub.clone()),
            _ => None,
        })
        .expect("child frame content wrapped in SubList");
    assert!(
        std::sync::Arc::ptr_eq(&sub, &doc.display_list),
        "leaf child display list must be reused via Arc without cloning items"
    );

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 100.0,
        y: 100.0,
    });
    let _ = engine.tick(1_000);
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    let frame = last_frame(&events).expect("child scroll frame");
    assert_eq!(engine.frame_document(child_id).unwrap().scroll.y, 100.0);
    assert_matches_reference(&engine, &frame, "child sticky scroll");
    assert_eq!(
        pixel(&frame, 100, 35),
        [0xcc, 0, 0, 255],
        "sticky header stays pinned to the child frame top"
    );
}

#[test]
fn hover_paint_only_skips_relayout_updates_text_and_invalidates_tiles() {
    let server = data_server(
        "<!doctype html><title>HoverPaintOnly</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #x{width:180px;height:100px;background:#eeeeee;color:#000000;font-size:20px}\
         #x:hover{background:#ff0000;color:#0000ff}\
         #tall{height:1200px;background:#ffffff}\
         </style><body><div id=\"x\"><span style=\"display:contents\">hover text</span></div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(pixel(&initial, 10, 10), [0xee, 0xee, 0xee, 255]);
    let seeded = engine.scroll_tile_stats();
    assert!(seeded.tiles_seeded > 0, "load must seed tiles: {seeded:?}");
    let epoch_before = engine.layout().layout_epoch();
    let text_color = |engine: &PageEngine| -> Option<Color> {
        engine
            .layout()
            .text_fragments()
            .iter()
            .find(|fragment| fragment.text.contains("hover"))
            .map(|fragment| fragment.style.color)
    };
    assert_eq!(text_color(&engine), Some(Color::rgb(0, 0, 0)));

    let (x, y) = node_center(&engine, "x");
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "hover paint is deferred to tick"
    );
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("hover tick frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "paint-only hover must not relayout"
    );
    assert_eq!(pixel(&frame, 10, 10), [255, 0, 0, 255]);
    assert_eq!(
        text_color(&engine),
        Some(Color::rgb(0, 0, 255)),
        "inherited hover color must refresh text fragment styles"
    );
    assert_matches_reference(&engine, &frame, "paint-only hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, seeded.tiles_seeded,
        "hover repaint must not seed tiles"
    );

    // The changed tile is invalidated and re-rendered, while the next scroll
    // still hits cached tiles and matches a full render.
    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1.0,
    });
    let scroll_frame = last_frame(&scroll).expect("scroll after hover");
    assert_matches_reference(&engine, &scroll_frame, "scroll after paint-only hover");
    let after_scroll = engine.scroll_tile_stats();
    assert_eq!(
        after_scroll.fallback_frames, after_hover.fallback_frames,
        "paint-only hover must stay on the tile path"
    );
    assert!(
        after_scroll.tile_hits > after_hover.tile_hits,
        "scroll after paint-only hover should reuse cached tiles: before {after_hover:?} after {after_scroll:?}"
    );

    // Hovering away restores the original paint without relayout.
    let off = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 230.0,
    });
    assert!(
        !off.iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. }))
    );
    let tick = engine.tick(2_000);
    let frame = last_frame(&tick).expect("hover-off tick frame");
    assert_eq!(engine.layout().layout_epoch(), epoch_before);
    assert_eq!(pixel(&frame, 10, 10), [0xee, 0xee, 0xee, 255]);
    assert_eq!(text_color(&engine), Some(Color::rgb(0, 0, 0)));
    assert_matches_reference(&engine, &frame, "hover off");
}

#[test]
fn hover_paint_only_preserves_offscreen_tiles_and_matches_full_render() {
    let server = data_server(
        "<!doctype html><title>HoverOffscreen</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #x{width:180px;height:100px;background:#eeeeee;color:#000000}\
         #x:hover{background:#ff0000;color:#0000ff}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"x\">hover link</div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());

    // Populate tiles far below the hovered node, then return to the top.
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
    let epoch_before = engine.layout().layout_epoch();

    let (x, y) = node_center(&engine, "x");
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("hover frame");
    assert_eq!(engine.layout().layout_epoch(), epoch_before);
    assert_eq!(pixel(&frame, 120, 60), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &frame, "offscreen hover partial");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "hover must not seed tiles"
    );

    // Offscreen tiles from the earlier scroll are still cached: jumping back
    // down reuses them instead of re-rasterizing the whole viewport.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll back down");
    assert_matches_reference(&engine, &down_frame, "scroll back down after hover");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "offscreen tiles must remain cached after partial hover: before {after_hover:?} after {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_hover.tiles_rendered;
    assert!(
        rendered <= 8,
        "partial hover should preserve offscreen tiles; re-rendered {rendered} tiles: {after_down:?}"
    );
}

#[test]
fn hover_layout_affecting_width_relayouts_and_updates_hit_test() {
    let server = data_server(
        "<!doctype html><title>HoverLayout</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #x{position:absolute;left:0;top:0;display:block;width:80px;height:60px;\
            background:#eeeeee;cursor:default}\
         #y{position:absolute;left:100px;top:0;display:block;width:80px;height:60px;\
            background:#0000ff;cursor:crosshair}\
         #x:hover{width:200px;background:#ff0000;cursor:pointer}\
         </style><body><a id=\"y\" href=\"/other\">y</a><a id=\"x\" href=\"/next\">x</a></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(pixel(&initial, 120, 30), [0, 0, 255, 255]);
    let epoch_before = engine.layout().layout_epoch();

    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 40.0,
        y: 30.0,
    });
    assert!(
        moved
            .iter()
            .any(|event| matches!(event, EngineToUi::HoverUrlChanged { url: Some(_), .. })),
        "hovering the link should report its URL: {moved:?}"
    );
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("layout hover frame");
    assert_ne!(
        engine.layout().layout_epoch(),
        epoch_before,
        "width-changing hover must relayout"
    );
    let x_node = engine.dom().get_element_by_id("x").unwrap();
    let rect = engine.layout().node_rect(x_node).expect("x rect");
    assert!(
        (rect.width - 200.0).abs() < 0.5,
        "hover width should relayout: {}",
        rect.width
    );
    assert_eq!(pixel(&frame, 120, 30), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &frame, "layout-affecting hover");

    // The expanded box now covers (120, 30) and wins hit testing over #y.
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 120.0,
        y: 30.0,
    });
    assert!(
        moved.iter().any(|event| matches!(
            event,
            EngineToUi::CursorChanged {
                cursor: browser_common::CursorIcon::Pointer,
                ..
            }
        )),
        "hit testing must use the relayouted expanded hover box: {moved:?}"
    );
    assert!(
        !moved.iter().any(|event| matches!(
            event,
            EngineToUi::CursorChanged {
                cursor: browser_common::CursorIcon::Crosshair,
                ..
            }
        )),
        "the covered box must not win hit testing: {moved:?}"
    );
    let hover_url = moved.iter().find_map(|event| match event {
        EngineToUi::HoverUrlChanged { url, .. } => Some(url.clone()),
        _ => None,
    });
    if let Some(url) = hover_url {
        assert_eq!(
            url,
            Some(server.url("/next")),
            "expanded hover box should remain the hover target"
        );
    }
}

#[test]
fn hover_paint_only_sticky_overlay_matches_full_render() {
    let server = data_server(
        "<!doctype html><title>HoverSticky</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #h{position:sticky;top:0;height:40px;background:#eeeeee}\
         #h:hover{background:#ff0000}\
         #tall{height:1000px;background:#ffffff}\
         </style><body><div id=\"h\"></div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert!(last_frame(&scrolled).is_some());
    let seeded = engine.scroll_tile_stats();
    let epoch_before = engine.layout().layout_epoch();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("sticky hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "sticky paint-only hover must not relayout"
    );
    assert_eq!(pixel(&frame, 20, 20), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &frame, "sticky paint-only hover");
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, seeded.tiles_seeded,
        "sticky hover repaint must not seed tiles"
    );
}

#[test]
fn hover_paint_only_huge_subtree_and_body_canvas_match_full_render() {
    let mut html = String::from(
        "<!doctype html><title>HugeHover</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #wrap{color:#000000;font-size:14px}\
         #wrap:hover{color:#ff0000}\
         </style><body><div id=\"wrap\">",
    );
    for i in 0..120 {
        html.push_str(&format!("<div>line {i}</div>"));
    }
    html.push_str("</div></body>");
    let server = data_server(&html);
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let epoch_before = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 50.0,
        y: 80.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("huge subtree hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "huge paint-only subtree hover must not relayout"
    );
    assert_matches_reference(&engine, &frame, "huge subtree hover");
    assert!(
        engine
            .layout()
            .text_fragments()
            .iter()
            .any(|fragment| fragment.text.contains("line 0")
                && fragment.style.color == Color::rgb(255, 0, 0)),
        "inherited hover color should update text fragments"
    );

    // Body canvas background changes use the conservative full tile reset but
    // still skip layout.
    let body_server = data_server(
        "<!doctype html><title>BodyHover</title><style>\
         html,body{margin:0;padding:0}\
         body{background:#ffffff}\
         body:hover{background:#ff0000}\
         </style><body><div style=\"height:40px\">x</div></body>",
    );
    let mut body_engine = make_engine(Size::new(200.0, 150.0), 1.0);
    let _ = body_engine.navigate(body_server.url("/page"), None);
    let body_epoch = body_engine.layout().layout_epoch();
    let _ = body_engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 50.0,
        y: 20.0,
    });
    let body_tick = body_engine.tick(1_000);
    let body_frame = last_frame(&body_tick).expect("body hover frame");
    assert_eq!(
        body_engine.layout().layout_epoch(),
        body_epoch,
        "body canvas hover must not relayout"
    );
    assert_eq!(pixel(&body_frame, 100, 120), [255, 0, 0, 255]);
    assert_matches_reference(&body_engine, &body_frame, "body canvas hover");
}

#[test]
fn child_hover_paint_only_preserves_root_tiles_and_matches_full_render() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:120px}iframe{display:block;width:240px;height:160px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <div id=\"spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #link{display:block;width:180px;height:80px;background:#00ff00}\
             #link:hover{background:#ff0000}</style>\
             <a id=\"link\" href=\"/next\">link</a>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert!(last_frame(&load).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let link = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let frame_rect = engine.layout().frame_content_rect(owner).unwrap();
    let link_rect = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .node_rect(link)
        .unwrap();
    let px = frame_rect.x + link_rect.x + 150.0;
    let py = frame_rect.y + link_rect.y + 60.0;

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
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();

    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: px,
        y: py,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "child hover coalesces into tick"
    );
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("child hover tick frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        root_epoch,
        "child paint-only hover must not relayout root"
    );
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch,
        "child paint-only hover must not relayout child"
    );
    assert_eq!(pixel(&frame, px as u32, py as u32), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &frame, "child hover partial");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "child hover repaint must not seed tiles"
    );

    // Move the pointer off the child frame (hover-off is also paint-only),
    // then scroll the root page; offscreen root tiles remain cached.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 20.0,
    });
    let off_tick = engine.tick(1_500);
    let off_frame = last_frame(&off_tick).expect("child hover off frame");
    assert_eq!(pixel(&off_frame, px as u32, py as u32), [0, 255, 0, 255]);
    assert_matches_reference(&engine, &off_frame, "child hover off partial");
    let after_off = engine.scroll_tile_stats();
    assert_eq!(
        after_off.tiles_seeded, before.tiles_seeded,
        "child hover-off repaint must not seed tiles"
    );
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll down after child hover");
    assert_matches_reference(&engine, &down_frame, "scroll down after child hover");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_off.tile_hits,
        "child hover must preserve root tiles: before {after_off:?} after {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_off.tiles_rendered;
    assert!(
        rendered <= 8,
        "child hover should only re-render child frame tiles, got {rendered}: {after_down:?}"
    );
}

#[test]
fn selection_drag_partial_preserves_tiles_and_clear_matches_full_render() {
    let server = data_server(
        "<!doctype html><title>SelectionPartial</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #text{font-size:20px;line-height:28px;padding:4px 8px;width:280px}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"text\">Alpha beta gamma delta epsilon zeta eta theta \
         iota kappa lambda mu nu xi omicron pi rho sigma tau</div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    // Populate offscreen tiles before selecting.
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
    let epoch_before = engine.layout().layout_epoch();

    let fragments = engine.layout().text_fragments().to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("Alpha"))
        .expect("Alpha fragment");
    let sigma = fragments
        .iter()
        .find(|f| f.text.contains("sigma"))
        .expect("sigma fragment");
    let start = (
        alpha.rect.x + alpha.rect.width * 0.1,
        alpha.rect.y + alpha.rect.height * 0.5,
    );
    let end = (
        sigma.rect.x + sigma.rect.width * 0.85,
        sigma.rect.y + sigma.rect.height * 0.5,
    );
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let drag_frame = last_frame(&moved).expect("selection drag frame");
    let selected = engine.selected_text().expect("selection text");
    assert!(
        selected.contains('\n'),
        "selection should span multiple lines: {selected:?}"
    );
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "selection drag must not relayout"
    );
    assert_matches_reference(&engine, &drag_frame, "selection drag partial");
    let after_drag = engine.scroll_tile_stats();

    // Clearing the selection invalidates the old highlight tiles.
    let cleared_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 300.0,
        y: 220.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let cleared_frame = last_frame(&cleared_events).expect("selection clear frame");
    assert_eq!(engine.selected_text(), None);
    assert_ne!(
        cleared_frame.pixels, drag_frame.pixels,
        "clearing selection must repaint the old highlight"
    );
    assert_matches_reference(&engine, &cleared_frame, "selection clear partial");
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 300.0,
        y: 220.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let after_clear = engine.scroll_tile_stats();
    assert_eq!(
        after_clear.tiles_seeded, after_drag.tiles_seeded,
        "selection drag/clear must not seed tiles"
    );

    // Offscreen tiles remain cached after drag and clear.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll down after selection clear");
    assert_matches_reference(&engine, &down_frame, "scroll down after selection clear");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_clear.tile_hits,
        "selection drag/clear must preserve offscreen tiles: before {after_clear:?} after {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_clear.tiles_rendered;
    assert!(
        rendered <= 8,
        "selection drag/clear should only re-render selection tiles, got {rendered}: {after_down:?}"
    );
}

#[test]
fn selection_drag_in_inner_scroll_container_matches_full_render() {
    let server = data_server(
        "<!doctype html><title>SelectionInner</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #scroller{width:240px;height:110px;overflow:auto;background:#ffffff}\
         #content{height:600px;padding:4px}\
         #sp{height:70px}\
         #text{font-size:18px;line-height:24px}\
         #tall{height:2400px;background:#ffffff}\
         </style><body><div id=\"scroller\"><div id=\"content\"><div id=\"sp\"></div>\
         <div id=\"text\">Alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu</div>\
         </div></div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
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

    // Scroll the inner container down 60px so the text is visible.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 50.0,
        y: 50.0,
    });
    let _ = engine.tick(1_000);
    let inner_scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    assert!(last_frame(&inner_scroll).is_some());
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    assert_eq!(engine.inner_scroll(scroller).y, 60.0);

    let fragments = engine.layout().text_fragments().to_vec();
    let alpha_idx = fragments
        .iter()
        .position(|f| f.text.contains("Alpha"))
        .expect("Alpha fragment");
    let kappa_idx = fragments
        .iter()
        .position(|f| f.text.contains("kappa"))
        .expect("kappa fragment");
    let alpha = engine
        .layout()
        .text_fragment_rect(alpha_idx)
        .expect("alpha visual rect");
    let kappa = engine
        .layout()
        .text_fragment_rect(kappa_idx)
        .expect("kappa visual rect");
    let start = (alpha.x + alpha.width * 0.1, alpha.y + alpha.height * 0.5);
    let end = (kappa.x + kappa.width * 0.85, kappa.y + kappa.height * 0.5);
    let epoch_before = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let frame = last_frame(&moved).expect("inner selection drag frame");
    assert_eq!(engine.layout().layout_epoch(), epoch_before);
    assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
    assert_matches_reference(&engine, &frame, "inner-scroll selection drag");
    let up_events = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    if let Some(up_frame) = last_frame(&up_events) {
        assert_matches_reference(&engine, &up_frame, "inner selection pointer up");
    }
    let after_drag = engine.scroll_tile_stats();

    // Move the pointer off the scroller so the wheel targets the root page.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 200.0,
    });
    let _ = engine.tick(2_000);
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll down after inner selection");
    assert_matches_reference(&engine, &down_frame, "scroll after inner selection");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_drag.tile_hits,
        "inner selection must preserve offscreen root tiles: before {after_drag:?} after {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_drag.tiles_rendered;
    assert!(
        rendered <= 8,
        "inner selection should only re-render scroller tiles, got {rendered}: {after_down:?}"
    );
}

#[test]
fn selection_drag_in_transformed_subtree_matches_full_render() {
    let server = data_server(
        "<!doctype html><title>SelectionTransform</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #text{transform:translate(10px,20px);font-size:20px;line-height:28px;width:260px}\
         </style><body><div id=\"text\">Alpha beta gamma delta epsilon zeta eta theta</div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let fragments = engine.layout().text_fragments().to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("Alpha"))
        .expect("Alpha fragment");
    let theta = fragments
        .iter()
        .find(|f| f.text.contains("theta"))
        .expect("theta fragment");
    let start = (
        alpha.rect.x + 10.0 + alpha.rect.width * 0.1,
        alpha.rect.y + 20.0 + alpha.rect.height * 0.5,
    );
    let end = (
        theta.rect.x + 10.0 + theta.rect.width * 0.85,
        theta.rect.y + 20.0 + theta.rect.height * 0.5,
    );
    let epoch_before = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let frame = last_frame(&moved).expect("transformed selection frame");
    assert_eq!(engine.layout().layout_epoch(), epoch_before);
    assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
    assert_matches_reference(&engine, &frame, "transformed selection drag");
}

#[test]
fn child_frame_selection_drag_partial_preserves_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:80px}iframe{display:block;width:260px;height:160px;border:0}\
             #tall{height:2200px;background:#fff}</style>\
             <div id=\"spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #text{font-size:18px;line-height:26px;padding:4px;width:250px}</style>\
             <div id=\"text\">Child alpha beta gamma delta epsilon zeta eta theta iota kappa</div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let frame_rect = engine.layout().frame_content_rect(owner).unwrap();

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
    let root_epoch = engine.layout().layout_epoch();
    let before = engine.scroll_tile_stats();

    let doc = engine.frame_document(child_id).unwrap();
    let fragments = doc.layout.text_fragments().to_vec();
    let child_frag = fragments
        .iter()
        .find(|f| f.text.contains("Child"))
        .expect("child text fragment");
    let kappa = fragments
        .iter()
        .find(|f| f.text.contains("kappa"))
        .expect("kappa fragment");
    let start = (
        frame_rect.x + child_frag.rect.x + child_frag.rect.width * 0.1,
        frame_rect.y + child_frag.rect.y + child_frag.rect.height * 0.5,
    );
    let end = (
        frame_rect.x + kappa.rect.x + kappa.rect.width * 0.85,
        frame_rect.y + kappa.rect.y + kappa.rect.height * 0.5,
    );
    let down_events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    assert!(
        last_frame(&down_events).is_some(),
        "child selection start should repaint via partial path"
    );
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let frame = last_frame(&moved).expect("child selection drag frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch,
        "child selection drag must not relayout child"
    );
    assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
    assert_matches_reference(&engine, &frame, "child selection drag partial");
    let up_events = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    if let Some(up_frame) = last_frame(&up_events) {
        assert_matches_reference(&engine, &up_frame, "child selection pointer up");
    }
    let after_drag = engine.scroll_tile_stats();
    assert_eq!(
        after_drag.tiles_seeded, before.tiles_seeded,
        "child selection drag must not seed tiles"
    );

    // Retarget the pointer to the root so the wheel scrolls the root page.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 20.0,
    });
    let _ = engine.tick(2_000);
    // Root tiles outside the child frame stay cached.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll down after child selection");
    assert_matches_reference(&engine, &down_frame, "scroll down after child selection");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_drag.tile_hits,
        "child selection must preserve root tiles: before {after_drag:?} after {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_drag.tiles_rendered;
    assert!(
        rendered <= 8,
        "child selection should only re-render child frame tiles, got {rendered}: {after_down:?}"
    );

    // Clearing the child selection by clicking the root also uses the partial
    // path and removes the old highlight.
    let up_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up_again).is_some());
    let cleared = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 300.0,
        y: 30.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let cleared_frame = last_frame(&cleared).expect("child selection clear frame");
    assert_eq!(engine.selected_text(), None);
    assert_matches_reference(&engine, &cleared_frame, "child selection clear partial");
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 300.0,
        y: 30.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
}

#[test]
fn hover_opacity_and_z_index_paint_only_preserve_tiles_and_match_full_render() {
    // z-index change reorders overlapping stacking contexts without relayout.
    let z_server = data_server(
        "<!doctype html><title>HoverZ</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #a{position:relative;width:200px;height:120px;background:#00ff00;z-index:1}\
         #b{position:absolute;left:60px;top:20px;width:200px;height:120px;background:#0000ff;z-index:2}\
         #a:hover{background:#ff0000;z-index:3}\
         #tall{height:2000px;background:#eeeeee}\
         </style><body><div id=\"a\">a</div><div id=\"b\">b</div><div id=\"tall\"></div></body>",
    );
    let mut z_engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&z_engine.navigate(z_server.url("/page"), None)).is_some());
    let down = z_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = z_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let epoch = z_engine.layout().layout_epoch();
    let before = z_engine.scroll_tile_stats();
    assert_eq!(pixel(&last_frame(&up).unwrap(), 100, 60), [0, 0, 255, 255]);
    let _ = z_engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 60.0,
    });
    let tick = z_engine.tick(1_000);
    let frame = last_frame(&tick).expect("z-index hover frame");
    assert_eq!(
        z_engine.layout().layout_epoch(),
        epoch,
        "z-index hover must not relayout"
    );
    assert_eq!(pixel(&frame, 100, 60), [255, 0, 0, 255]);
    assert_matches_reference(&z_engine, &frame, "z-index hover partial");
    let after_hover = z_engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "z-index hover must not seed tiles"
    );
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "z-index hover should only invalidate the changed box tiles, got {rendered}: {after_hover:?}"
    );
    let down_again = z_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after z-index hover");
    assert_matches_reference(&z_engine, &down_frame, "scroll after z-index hover");
    let after_down = z_engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "z-index hover must preserve offscreen tiles: before {after_hover:?} after {after_down:?}"
    );

    // Opacity changes compositing for the subtree without relayout.
    let opacity_server = data_server(
        "<!doctype html><title>HoverOpacity</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #box{width:120px;height:80px;background:#ff0000;opacity:1}\
         #box:hover{opacity:0.5}\
         #tall{height:2000px;background:#eeeeee}\
         </style><body><div id=\"box\">box</div><div id=\"tall\"></div></body>",
    );
    let mut o_engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = o_engine.navigate(opacity_server.url("/page"), None);
    assert_eq!(
        pixel(&last_frame(&load).unwrap(), 100, 70),
        [255, 0, 0, 255]
    );
    let down = o_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = o_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let epoch = o_engine.layout().layout_epoch();
    let before = o_engine.scroll_tile_stats();
    let _ = o_engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 60.0,
        y: 40.0,
    });
    let tick = o_engine.tick(1_000);
    let frame = last_frame(&tick).expect("opacity hover frame");
    assert_eq!(
        o_engine.layout().layout_epoch(),
        epoch,
        "opacity hover must not relayout"
    );
    assert_ne!(pixel(&frame, 100, 70), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 100, 70)[3], 255);
    assert_matches_reference(&o_engine, &frame, "opacity hover partial");
    let after_hover = o_engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "opacity hover must not seed tiles"
    );
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "opacity hover should only invalidate the changed box tiles, got {rendered}: {after_hover:?}"
    );
}

#[test]
fn hover_transform_paint_only_updates_hit_testing_overlay_and_pixels() {
    let server = data_server(
        "<!doctype html><title>HoverTransform</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #t{position:fixed;left:20px;top:20px;width:100px;height:60px;background:#00ff00;\
            transform:translateX(0px)}\
         #t:hover{transform:translateX(120px);background:#ff0000}\
         #tall{height:1200px;background:#eeeeee}\
         </style><body><div id=\"t\">t</div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert_eq!(pixel(&last_frame(&load).unwrap(), 70, 50), [0, 255, 0, 255]);
    let t_node = engine.dom().get_element_by_id("t").unwrap();
    assert_eq!(
        engine.hit_target(70.0, 50.0).map(|hit| hit.node_id()),
        Some(t_node)
    );
    let epoch = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 70.0,
        y: 50.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("transform hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "transform hover must not relayout"
    );
    assert_eq!(
        engine.hit_target(190.0, 50.0).map(|hit| hit.node_id()),
        Some(t_node),
        "hit testing must apply the updated transform"
    );
    assert_ne!(
        engine.hit_target(70.0, 50.0).map(|hit| hit.node_id()),
        Some(t_node),
        "old transformed position must no longer hit the moved fixed box"
    );
    assert_eq!(pixel(&frame, 190, 50), [255, 0, 0, 255]);
    assert_ne!(pixel(&frame, 70, 50), [0, 255, 0, 255]);
    assert_matches_reference(&engine, &frame, "transform hover partial");

    // Fixed overlay layer must be invalidated/repainted while scrolling.
    let scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    let scroll_frame = last_frame(&scroll).expect("scroll after transform hover");
    assert_eq!(pixel(&scroll_frame, 190, 50), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &scroll_frame, "scroll after transform hover");

    // Moving off restores the transform and hit target without relayout.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 70.0,
        y: 50.0,
    });
    let off = engine.tick(1_500);
    let off_frame = last_frame(&off).expect("transform hover-off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(pixel(&off_frame, 70, 50), [0, 255, 0, 255]);
    assert_eq!(
        engine.hit_target(70.0, 50.0).map(|hit| hit.node_id()),
        Some(t_node)
    );
    assert_matches_reference(&engine, &off_frame, "transform hover-off partial");
}

#[test]
fn hover_background_image_url_paint_only_resolves_loaded_images() {
    let png = std::fs::read(fixture_path("red.png")).expect("red.png fixture");
    let page = "<!doctype html><title>HoverBackgroundUrl</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #a{position:absolute;left:0;top:0;width:40px;height:40px;\
            background-image:url(/red.png);background-size:40px 40px;\
            background-repeat:no-repeat}\
         #b{position:absolute;left:60px;top:0;width:80px;height:80px;\
            background-color:#00ff00;background-size:80px 80px;\
            background-repeat:no-repeat;background-position:0 0}\
         #b:hover{background-image:url(/red.png)}\
         #c{position:absolute;left:160px;top:0;width:80px;height:80px;\
            background-color:#00ff00;background-size:80px 80px;\
            background-repeat:no-repeat;background-position:0 0}\
         #c:hover{background-image:url(/missing.png)}\
         #tall{height:2200px;background:#eeeeee}\
         </style><body><div id=\"a\"></div><div id=\"b\"></div>\
         <div id=\"c\"></div><div id=\"tall\"></div></body>";
    let full = page.replace(
        "#b:hover{background-image:url(/red.png)}",
        "#b{background-image:url(/red.png)}",
    );
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(page.to_string()),
        "/full" => TestResponse::html(full.to_string()),
        "/red.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(pixel(&initial, 20, 20), [255, 0, 0, 255]);
    assert_eq!(pixel(&initial, 100, 40), [0, 255, 0, 255]);
    let mut reference_engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let full_load = reference_engine.navigate(server.url("/full"), None);
    let full_frame = last_frame(&full_load).expect("full reference frame");
    assert_eq!(pixel(&full_frame, 100, 40), [255, 0, 0, 255]);

    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1000.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1000.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let epoch = engine.layout().layout_epoch();

    // Hover over #b: its :hover background-image references an image already
    // loaded for #a, so paint-only hover resolves it without relayout.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 100.0,
        y: 40.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("background url hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "background-image URL hover must not relayout"
    );
    assert_eq!(pixel(&frame, 100, 40), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels, full_frame.pixels,
        "hover background-image URL frame must match a full relayout render"
    );
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(after_hover.tiles_seeded, before.tiles_seeded);
    assert!(
        after_hover.tiles_rendered - before.tiles_rendered <= 2,
        "background url hover should invalidate only changed box tiles: {after_hover:?}"
    );

    // Hovering off clears the image again without relayout.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 220.0,
    });
    let off = engine.tick(2_000);
    let off_frame = last_frame(&off).expect("background url hover-off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(pixel(&off_frame, 100, 40), [0, 255, 0, 255]);
    assert_eq!(
        off_frame.pixels, initial.pixels,
        "hover-off must restore the initial frame pixels"
    );

    // A hover URL that was never loaded (for example only present in a
    // :hover rule) must not trigger network fetch on hover; it renders the
    // same as a relayout would (no image) and stays paint-only.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 200.0,
        y: 40.0,
    });
    let unloaded = engine.tick(3_000);
    let unloaded_frame = last_frame(&unloaded).expect("unloaded background url hover frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(pixel(&unloaded_frame, 200, 40), [0, 255, 0, 255]);
    assert_eq!(
        unloaded_frame.pixels, initial.pixels,
        "unloaded hover background URL must render like no image"
    );

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1000.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after background url hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "background url hover must preserve offscreen tiles: {after_hover:?} -> {after_down:?}"
    );
}

#[test]
fn hover_transform_paint_only_preserves_offscreen_tiles_and_hit_testing() {
    let server = data_server(
        "<!doctype html><title>HoverTransformTiles</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #x{position:absolute;left:20px;top:20px;width:100px;height:60px;\
            background:#00ff00;color:#000000;transform:translateX(0px)}\
         #x:hover{transform:translateX(140px) scale(1.1);background:#ff0000}\
         #tall{height:2400px;background:#eeeeee}\
         </style><body><div id=\"x\">x</div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    assert_eq!(pixel(&last_frame(&load).unwrap(), 60, 50), [0, 255, 0, 255]);

    // Populate tiles far below the hovered node, then return to the top.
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
    let epoch = engine.layout().layout_epoch();
    let x_node = engine.dom().get_element_by_id("x").unwrap();
    assert_eq!(
        engine.hit_target(60.0, 50.0).map(|hit| hit.node_id()),
        Some(x_node)
    );

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 60.0,
        y: 50.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("transform hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "transform hover must not relayout"
    );
    assert_eq!(
        engine.hit_target(210.0, 50.0).map(|hit| hit.node_id()),
        Some(x_node),
        "hit testing must follow the new translated/scaled transform"
    );
    assert_ne!(
        engine.hit_target(60.0, 50.0).map(|hit| hit.node_id()),
        Some(x_node),
        "old transformed position must no longer hit the moved box"
    );
    assert_eq!(pixel(&frame, 210, 50), [255, 0, 0, 255]);
    assert_matches_reference(&engine, &frame, "transform hover partial");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "transform hover must not seed tiles"
    );
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 4,
        "transform hover should only invalidate old/new bounds tiles, got {rendered}: {after_hover:?}"
    );

    // Offscreen tiles from the earlier scroll remain cached.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll down after transform hover");
    assert_matches_reference(&engine, &down_frame, "scroll down after transform hover");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "offscreen tiles must remain cached after transform hover: before {after_hover:?} after {after_down:?}"
    );
    let rendered = after_down.tiles_rendered - after_hover.tiles_rendered;
    assert!(
        rendered <= 8,
        "transform hover should preserve offscreen tiles; re-rendered {rendered}: {after_down:?}"
    );
    let up_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&up_again).unwrap(),
        "scroll up after transform hover",
    );

    // Hover-off restores the old transform via the partial path too.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 230.0,
    });
    let off = engine.tick(2_000);
    let off_frame = last_frame(&off).expect("transform hover-off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(pixel(&off_frame, 60, 50), [0, 255, 0, 255]);
    assert_eq!(
        engine.hit_target(60.0, 50.0).map(|hit| hit.node_id()),
        Some(x_node)
    );
    assert_matches_reference(&engine, &off_frame, "transform hover-off partial");
    let after_off = engine.scroll_tile_stats();
    let rendered = after_off.tiles_rendered - after_down.tiles_rendered;
    assert!(
        rendered <= 4,
        "transform hover-off should only re-render old/new bounds tiles, got {rendered}: {after_off:?}"
    );
}

#[test]
fn hover_nested_transform_bounds_match_full_render() {
    // A child box inside a rotated/scaled ancestor changes its own transform:
    // old/new bounds must compose ancestor and own transforms.
    let server = data_server(
        "<!doctype html><title>HoverNestedTransform</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #wrap{position:absolute;left:40px;top:30px;width:200px;height:120px;\
               transform:rotate(10deg) scale(1.1);background:#dddddd}\
         #child{position:absolute;left:20px;top:10px;width:70px;height:40px;\
                background:#0000ff;color:#ffffff;transform:translateX(0px);\
                box-shadow:4px 4px 4px #000000}\
         #child:hover{transform:scale(1.15);background:#ff0000}\
         #tall{height:2200px;background:#eeeeee}\
         </style><body><div id=\"wrap\"><div id=\"child\">c</div></div>\
         <div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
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
    let epoch = engine.layout().layout_epoch();
    let child_node = engine.dom().get_element_by_id("child").unwrap();
    // Hit a point inside the child (mapped through the ancestor transform).
    let hit = engine
        .layout()
        .hit_test(Point::new(75.0, 65.0), Point::ZERO);
    assert_eq!(hit, Some(child_node), "initial transformed child hit");

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 75.0,
        y: 65.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("nested transform hover frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(
        engine.hit_target(75.0, 65.0).map(|hit| hit.node_id()),
        Some(child_node),
        "hover target remains the child while pointer stays over it"
    );
    assert_matches_reference(&engine, &frame, "nested transform hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(after_hover.tiles_seeded, before.tiles_seeded);
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 6,
        "nested transform hover should invalidate bounded tiles, got {rendered}: {after_hover:?}"
    );
    // Offscreen tiles remain cached.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "nested transform hover scroll",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(after_down.tile_hits > after_hover.tile_hits);
    assert!(after_down.tiles_rendered - after_hover.tiles_rendered <= 8);

    // Hover a parent whose transform change moves a shadowed subtree.
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 220.0,
    });
    let _ = engine.tick(2_000);
    let wrap_hover = data_server(
        "<!doctype html><title>HoverParentTransform</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #wrap{position:absolute;left:30px;top:30px;width:150px;height:90px;\
               background:#00aa00;transform:translateX(0px)}\
         #wrap:hover{transform:translateX(70px)}\
         #child{width:60px;height:30px;background:#0000ff;box-shadow:4px 4px 6px #000000}\
         #tall{height:2200px;background:#eeeeee}\
         </style><body><div id=\"wrap\"><div id=\"child\">c</div></div>\
         <div id=\"tall\"></div></body>",
    );
    let mut parent_engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&parent_engine.navigate(wrap_hover.url("/page"), None)).is_some());
    let down = parent_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert!(last_frame(&down).is_some());
    let up = parent_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });
    assert!(last_frame(&up).is_some());
    let before = parent_engine.scroll_tile_stats();
    let epoch = parent_engine.layout().layout_epoch();
    let _ = parent_engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 60.0,
        y: 60.0,
    });
    let tick = parent_engine.tick(1_000);
    let frame = last_frame(&tick).expect("parent transform hover frame");
    assert_eq!(parent_engine.layout().layout_epoch(), epoch);
    let moved_wrap = parent_engine.dom().get_element_by_id("wrap").unwrap();
    assert_eq!(
        parent_engine
            .hit_target(130.0, 60.0)
            .map(|hit| hit.node_id()),
        Some(moved_wrap),
        "parent transform hover moves the wrap under the pointer"
    );
    assert_matches_reference(&parent_engine, &frame, "parent transform hover");
    let after_hover = parent_engine.scroll_tile_stats();
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 4,
        "parent transform hover should invalidate old/new subtree tiles, got {rendered}: {after_hover:?}"
    );
    let down_again = parent_engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &parent_engine,
        &last_frame(&down_again).unwrap(),
        "parent transform hover scroll",
    );
    assert!(parent_engine.scroll_tile_stats().tile_hits > after_hover.tile_hits);
}

#[test]
fn hover_transform_with_fixed_or_sticky_descendant_partial_matches_full() {
    for (label, descendant_css) in [
        (
            "fixed",
            "#f{position:fixed;left:0;top:0;width:20px;height:20px;background:#ff0000}",
        ),
        (
            "sticky",
            "#f{position:sticky;top:0;width:20px;height:20px;background:#ff0000}",
        ),
    ] {
        let html = format!(
            "<!doctype html><title>HoverTransformFallback</title><style>\
             html,body{{margin:0;padding:0;background:#ffffff}}\
             #p{{position:absolute;left:20px;top:20px;width:120px;height:80px;\
                 background:#00ff00;transform:translateX(0px)}}\
             #p:hover{{transform:translateX(50px);background:#0000ff}}\
             {descendant_css}\
             #tall{{height:2400px;background:#eeeeee}}\
             </style><body><div id=\"p\"><div id=\"f\"></div></div>\
             <div id=\"tall\"></div></body>"
        );
        let server = data_server(&html);
        let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
        assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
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
        let epoch = engine.layout().layout_epoch();
        let _ = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: 60.0,
            y: 60.0,
        });
        let tick = engine.tick(1_000);
        let frame = last_frame(&tick).expect("fallback hover frame");
        assert_eq!(
            engine.layout().layout_epoch(),
            epoch,
            "{label}: fallback hover must still skip layout"
        );
        assert_matches_reference(&engine, &frame, label);
        let after_hover = engine.scroll_tile_stats();
        assert_eq!(
            after_hover.tiles_seeded, before.tiles_seeded,
            "{label}: fallback hover must not seed tiles"
        );
        // Offscreen tiles cached earlier must survive: the changed bounds
        // include the sticky/fixed visual translation instead of forcing a
        // full tile reset.
        let down_again = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: 1200.0,
        });
        assert_matches_reference(
            &engine,
            &last_frame(&down_again).unwrap(),
            &format!("{label} partial scroll"),
        );
        let after_down = engine.scroll_tile_stats();
        assert!(
            after_down.tile_hits > after_hover.tile_hits,
            "{label}: fixed/sticky descendant hover must preserve offscreen tiles: before {after_hover:?} after {after_down:?}"
        );
        let rendered = after_down.tiles_rendered - after_hover.tiles_rendered;
        assert!(
            rendered <= 8,
            "{label}: partial hover should not re-render offscreen tiles, got {rendered}"
        );
    }
}

#[test]
fn hover_transform_on_html_or_body_falls_back_full_without_relayout() {
    for selector in ["body", "html"] {
        let html = format!(
            "<!doctype html><title>HoverCanvasTransform</title><style>\
             html,body{{margin:0;padding:0;background:#ffffff}}\
             {selector}{{transform:translateX(0px)}}\
             {selector}:hover{{transform:translateX(12px)}}\
             #box{{width:120px;height:60px;background:#00aa00}}\
             #tall{{height:2200px;background:#eeeeee}}\
             </style><body><div id=\"box\"></div><div id=\"tall\"></div></body>"
        );
        let server = data_server(&html);
        let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
        assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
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
        let epoch = engine.layout().layout_epoch();
        let _ = engine.handle_command(UiToEngine::PointerMove {
            tab_id: tab(),
            x: 30.0,
            y: 20.0,
        });
        let tick = engine.tick(1_000);
        let frame = last_frame(&tick).expect("canvas transform hover frame");
        assert_eq!(
            engine.layout().layout_epoch(),
            epoch,
            "{selector}: canvas transform hover must still skip layout"
        );
        assert_matches_reference(&engine, &frame, selector);
        let after_hover = engine.scroll_tile_stats();
        assert_eq!(after_hover.tiles_seeded, before.tiles_seeded);
        let down_again = engine.handle_command(UiToEngine::Scroll {
            tab_id: tab(),
            delta_x: 0.0,
            delta_y: 1200.0,
        });
        assert_matches_reference(
            &engine,
            &last_frame(&down_again).unwrap(),
            &format!("{selector} canvas transform scroll"),
        );
        let after_down = engine.scroll_tile_stats();
        assert_eq!(
            after_down.tile_hits, after_hover.tile_hits,
            "{selector}: canvas transform hover must reset cached tiles"
        );
        assert!(after_down.tiles_rendered - after_hover.tiles_rendered >= 4);
    }
}

fn child_point_to_root_viewport(engine: &PageEngine, frame: FrameId, point: Point) -> (f32, f32) {
    let mut current = frame;
    let mut mapped = point;
    loop {
        let doc = engine.frame_document(current).expect("frame doc");
        let owner = doc.owner_node.expect("owner");
        let parent = doc.parent.unwrap_or(FrameId::ROOT);
        mapped = Point::new(mapped.x - doc.scroll.x, mapped.y - doc.scroll.y);
        let (parent_layout, viewport) = if parent == FrameId::ROOT {
            (
                engine.layout(),
                browser_layout::VisualViewport::root(engine.scroll()),
            )
        } else {
            let parent_doc = engine.frame_document(parent).expect("parent doc");
            (
                &parent_doc.layout,
                browser_layout::VisualViewport::frame(parent_doc.scroll),
            )
        };
        let matrix = parent_layout
            .frame_content_matrix(owner, viewport)
            .expect("frame content matrix");
        mapped = matrix.transform_point(mapped);
        if parent == FrameId::ROOT {
            let scroll = engine.scroll();
            let zoom = engine.zoom();
            return ((mapped.x - scroll.x) * zoom, (mapped.y - scroll.y) * zoom);
        }
        current = parent;
    }
}

#[test]
fn nested_transformed_child_hover_and_selection_preserve_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #wrap{width:300px;transform:translate(20px,10px) rotate(4deg)}\
             iframe{display:block;width:280px;height:180px;border:0}\
             #tall{height:2400px;background:#fff}</style>\
             <div id=\"wrap\"><iframe name=\"outer\" src=\"/outer\"></iframe></div>\
             <div id=\"tall\"></div>",
        ),
        "/outer" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#eeeeee}\
             iframe{display:block;width:240px;height:120px;border:0;\
                    transform:translate(10px,8px)}\
             #otall{height:600px}</style>\
             <iframe name=\"inner\" src=\"/inner\"></iframe><div id=\"otall\"></div>",
        ),
        "/inner" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #link{display:block;width:100px;height:40px;background:#00ff00}\
             #link:hover{background:#ff0000}\
             #text{font-size:18px;line-height:26px;width:220px}</style>\
             <a id=\"link\" href=\"/next\">link</a>\
             <div id=\"text\">Child alpha beta gamma delta</div>\
             <div style=\"height:700px\"></div>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let outer_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "outer")
        .unwrap();
    let inner_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "inner")
        .unwrap();
    assert_eq!(engine.frames().parent_of(inner_id), Some(outer_id));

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
    assert_matches_reference(
        &engine,
        &last_frame(&up).unwrap(),
        "pre-hover transformed tiles",
    );
    let before = engine.scroll_tile_stats();
    let root_epoch = engine.layout().layout_epoch();
    let outer_epoch = engine
        .frame_document(outer_id)
        .unwrap()
        .layout
        .layout_epoch();
    let inner_epoch = engine
        .frame_document(inner_id)
        .unwrap()
        .layout
        .layout_epoch();

    // Hover the inner link: child-local rects map through both transformed
    // frames into root coordinates for partial tile invalidation.
    let link_node = engine
        .frame_document(inner_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let link_rect = engine
        .frame_document(inner_id)
        .unwrap()
        .layout
        .node_rect(link_node)
        .unwrap();
    let (hx, hy) = child_point_to_root_viewport(
        &engine,
        inner_id,
        Point::new(
            link_rect.x + link_rect.width / 2.0,
            link_rect.y + link_rect.height / 2.0,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: hx,
        y: hy,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("transformed child hover frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine
            .frame_document(outer_id)
            .unwrap()
            .layout
            .layout_epoch(),
        outer_epoch
    );
    assert_eq!(
        engine
            .frame_document(inner_id)
            .unwrap()
            .layout
            .layout_epoch(),
        inner_epoch
    );
    assert_matches_reference(&engine, &frame, "transformed child hover");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(after_hover.tiles_seeded, before.tiles_seeded);
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 10,
        "transformed child hover should invalidate bounded tiles, got {rendered}: {after_hover:?}"
    );
    // Move off the child frame (hover-off partial) so the wheel scrolls root.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let off = engine.tick(2_000);
    let off_frame = last_frame(&off).expect("transformed child hover-off frame");
    assert_matches_reference(&engine, &off_frame, "transformed child hover-off");
    let after_off = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after transformed child hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_off.tile_hits,
        "transformed child hover must preserve offscreen root tiles: {after_off:?} -> {after_down:?}"
    );
    assert!(
        after_down.tiles_rendered - after_off.tiles_rendered <= 8,
        "transformed child hover should not re-render root tiles"
    );
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1200.0,
    });

    // Selection drag inside the nested transformed frame maps through the same
    // transform chain and keeps offscreen root tiles cached.
    let fragments = engine
        .frame_document(inner_id)
        .unwrap()
        .layout
        .text_fragments()
        .to_vec();
    let alpha = fragments
        .iter()
        .find(|f| f.text.contains("alpha"))
        .expect("alpha fragment");
    let delta = fragments
        .iter()
        .find(|f| f.text.contains("delta"))
        .expect("delta fragment");
    let start = child_point_to_root_viewport(
        &engine,
        inner_id,
        Point::new(
            alpha.rect.x + alpha.rect.width * 0.1,
            alpha.rect.y + alpha.rect.height * 0.5,
        ),
    );
    let end = child_point_to_root_viewport(
        &engine,
        inner_id,
        Point::new(
            delta.rect.x + delta.rect.width * 0.85,
            delta.rect.y + delta.rect.height * 0.5,
        ),
    );
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let before_sel = engine.scroll_tile_stats();
    let inner_epoch_after_down = engine
        .frame_document(inner_id)
        .unwrap()
        .layout
        .layout_epoch();
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let frame = last_frame(&moved).expect("transformed child selection frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine
            .frame_document(inner_id)
            .unwrap()
            .layout
            .layout_epoch(),
        inner_epoch_after_down,
        "selection drag must not relayout the inner frame"
    );
    assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
    assert_matches_reference(&engine, &frame, "transformed child selection");
    let after_sel = engine.scroll_tile_stats();
    let rendered = after_sel.tiles_rendered - before_sel.tiles_rendered;
    assert!(
        rendered <= 10,
        "transformed child selection should invalidate bounded tiles, got {rendered}: {after_sel:?}"
    );
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: end.0,
        y: end.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 310.0,
        y: 230.0,
    });
    let _ = engine.tick(3_000);
    let before_sel_scroll = engine.scroll_tile_stats();
    let down_sel = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_sel).unwrap(),
        "scroll after transformed child selection",
    );
    let after_down_sel = engine.scroll_tile_stats();
    assert!(
        after_down_sel.tile_hits > before_sel_scroll.tile_hits,
        "transformed child selection must preserve offscreen root tiles: {before_sel_scroll:?} -> {after_down_sel:?}"
    );
    assert!(
        after_down_sel.tiles_rendered - before_sel_scroll.tiles_rendered <= 8,
        "transformed child selection should not re-render root tiles"
    );
}

#[test]
fn nested_child_hover_rect_partial_accounts_for_frame_scroll_and_clipping() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;border:0}#outer{width:280px;height:180px}\
             #tall{height:2000px;background:#eeeeee}</style>\
             <iframe id=\"outer\" name=\"outer\" src=\"/outer\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/outer" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;border:0}#inner{width:240px;height:120px}\
             #otall{height:800px;background:#dddddd}</style>\
             <iframe id=\"inner\" name=\"inner\" src=\"/inner\"></iframe>\
             <div id=\"otall\"></div>",
        ),
        "/inner" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:100px}#link{display:block;width:40px;height:30px;background:#00ff00}\
             #link:hover{background:#ff0000}#itall{height:600px;background:#cccccc}</style>\
             <div id=\"spacer\"></div><a id=\"link\" href=\"/next\">x</a>\
             <div id=\"itall\"></div>",
        ),
        "/next" => TestResponse::html("<!doctype html><p>next</p>"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let frame_by_name = |engine: &PageEngine, name: &str| {
        engine
            .frames()
            .document_order()
            .into_iter()
            .find(|id| engine.frame_document(*id).unwrap().name == name)
            .expect("frame by name")
    };
    let outer_id = frame_by_name(&engine, "outer");
    let inner_id = frame_by_name(&engine, "inner");
    let outer_owner = engine.frame_document(outer_id).unwrap().owner_node.unwrap();
    let outer_rect = engine.layout().frame_content_rect(outer_owner).unwrap();
    let inner_owner = engine
        .frame_document(outer_id)
        .unwrap()
        .dom
        .get_element_by_id("inner")
        .unwrap();
    let inner_rect = engine
        .frame_document(outer_id)
        .unwrap()
        .layout
        .frame_content_rect(inner_owner)
        .unwrap();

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

    // Scroll the outer frame (pointer outside the inner frame).
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: outer_rect.x + 260.0,
        y: outer_rect.y + 160.0,
    });
    let outer_scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 30.0,
    });
    assert!(last_frame(&outer_scroll).is_some());
    assert!((engine.frame_document(outer_id).unwrap().scroll.y - 30.0).abs() < 0.1);
    // Scroll the inner frame from a point inside it but outside the link.
    let inner_point_x = outer_rect.x + inner_rect.x + 200.0;
    let inner_point_y = outer_rect.y + inner_rect.y + 110.0 - 30.0;
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: inner_point_x,
        y: inner_point_y,
    });
    let inner_scroll = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 40.0,
    });
    assert!(last_frame(&inner_scroll).is_some());
    assert!((engine.frame_document(inner_id).unwrap().scroll.y - 40.0).abs() < 0.1);

    let link = engine
        .frame_document(inner_id)
        .unwrap()
        .dom
        .get_element_by_id("link")
        .unwrap();
    let link_rect = engine
        .frame_document(inner_id)
        .unwrap()
        .layout
        .node_rect(link)
        .unwrap();
    let outer_doc = engine.frame_document(outer_id).unwrap();
    let outer_scroll_y = outer_doc.scroll.y;
    let inner_scroll_y = engine.frame_document(inner_id).unwrap().scroll.y;
    let root_x = outer_rect.x + inner_rect.x + link_rect.x + link_rect.width / 2.0;
    let root_y = outer_rect.y + inner_rect.y + link_rect.y + link_rect.height / 2.0
        - inner_scroll_y
        - outer_scroll_y;

    let root_epoch = engine.layout().layout_epoch();
    let outer_epoch = engine
        .frame_document(outer_id)
        .unwrap()
        .layout
        .layout_epoch();
    let inner_epoch = engine
        .frame_document(inner_id)
        .unwrap()
        .layout
        .layout_epoch();
    let before = engine.scroll_tile_stats();
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: root_x,
        y: root_y,
    });
    assert!(
        !moved
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "nested child hover coalesces into tick"
    );
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("nested child hover frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine
            .frame_document(outer_id)
            .unwrap()
            .layout
            .layout_epoch(),
        outer_epoch
    );
    assert_eq!(
        engine
            .frame_document(inner_id)
            .unwrap()
            .layout
            .layout_epoch(),
        inner_epoch
    );
    assert_eq!(
        pixel(&frame, root_x as u32, root_y as u32),
        [255, 0, 0, 255]
    );
    assert_matches_reference(&engine, &frame, "nested child hover partial");
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(
        after_hover.tiles_seeded, before.tiles_seeded,
        "nested child hover must not seed tiles"
    );
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "nested child hover should invalidate only mapped link tiles, got {rendered}: {after_hover:?}"
    );

    // Hover-off and root scrolling keep offscreen tiles cached.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 20.0,
    });
    let off = engine.tick(1_500);
    let off_frame = last_frame(&off).expect("nested child hover-off frame");
    assert_eq!(
        pixel(&off_frame, root_x as u32, root_y as u32),
        [0, 255, 0, 255]
    );
    assert_matches_reference(&engine, &off_frame, "nested child hover-off partial");
    let after_off = engine.scroll_tile_stats();
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after nested child hover");
    assert_matches_reference(&engine, &down_frame, "scroll after nested child hover");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_off.tile_hits,
        "nested child hover must preserve offscreen root tiles: before {after_off:?} after {after_down:?}"
    );
}

#[test]
fn child_selection_rect_partial_invalidates_only_mapped_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;border:0}#child{width:420px;height:300px}\
             #tall{height:2000px;background:#ffffff}</style>\
             <iframe id=\"child\" name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #text{font-size:16px;line-height:22px;padding:4px;width:380px}</style>\
             <div id=\"text\">Alpha beta gamma delta epsilon zeta eta theta iota kappa</div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(512.0, 384.0), 1.0);
    assert!(last_frame(&engine.navigate(server.url("/page"), None)).is_some());
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let frame_rect = engine.layout().frame_content_rect(owner).unwrap();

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

    let doc = engine.frame_document(child_id).unwrap();
    let fragment = doc
        .layout
        .text_fragments()
        .iter()
        .find(|fragment| fragment.text.contains("Alpha"))
        .expect("Alpha fragment");
    let start = (
        frame_rect.x + fragment.rect.x + fragment.rect.width * 0.05,
        frame_rect.y + fragment.rect.y + fragment.rect.height * 0.5,
    );
    let end = (
        frame_rect.x + fragment.rect.x + fragment.rect.width * 0.35,
        frame_rect.y + fragment.rect.y + fragment.rect.height * 0.5,
    );
    let root_epoch = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: start.0,
        y: start.1,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let child_epoch = engine
        .frame_document(child_id)
        .unwrap()
        .layout
        .layout_epoch();
    let before_drag = engine.scroll_tile_stats();
    let moved = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: end.0,
        y: end.1,
    });
    let frame = last_frame(&moved).expect("child selection drag frame");
    assert_eq!(engine.layout().layout_epoch(), root_epoch);
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .layout
            .layout_epoch(),
        child_epoch
    );
    assert!(engine.selected_text().is_some_and(|text| !text.is_empty()));
    assert_matches_reference(&engine, &frame, "child selection rect drag partial");
    let after_drag = engine.scroll_tile_stats();
    assert_eq!(
        after_drag.tiles_seeded, before_drag.tiles_seeded,
        "child selection drag must not seed tiles"
    );
    let rendered = after_drag.tiles_rendered - before_drag.tiles_rendered;
    assert!(
        rendered <= 2,
        "child selection drag should invalidate only mapped highlight tiles, got {rendered}: {after_drag:?}"
    );

    // Clicking the root clears the child selection via mapped old rects.
    let cleared = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 500.0,
        y: 350.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let cleared_frame = last_frame(&cleared).expect("child selection clear frame");
    assert_eq!(engine.selected_text(), None);
    assert_matches_reference(
        &engine,
        &cleared_frame,
        "child selection rect clear partial",
    );
    let after_clear = engine.scroll_tile_stats();
    let cleared_rendered = after_clear.tiles_rendered - after_drag.tiles_rendered;
    assert!(
        cleared_rendered <= 2,
        "child selection clear should invalidate only mapped highlight tiles, got {cleared_rendered}: {after_clear:?}"
    );
    let _ = engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 500.0,
        y: 350.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after child selection clear");
    assert_matches_reference(&engine, &down_frame, "scroll after child selection clear");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_clear.tile_hits,
        "child selection clear must preserve offscreen tiles: before {after_clear:?} after {after_down:?}"
    );
}

#[test]
fn focus_ring_paint_only_preserves_offscreen_tiles_and_parity() {
    let server = data_server(
        "<!doctype html><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #a{position:absolute;left:20px;top:20px;width:100px;height:60px;background:#00ff00}\
         #a:focus{background:#ff0000;outline:4px solid #0000ff}\
         #b{position:absolute;left:160px;top:20px;width:100px;height:60px;background:#00ff00}\
         #b:focus{background:#ffff00;outline:4px solid #0000ff}\
         #tall{position:absolute;left:0;top:300px;width:320px;height:2200px;background:#eeeeee}\
         </style><body>\
         <div id=\"a\" tabindex=\"0\"></div><div id=\"b\" tabindex=\"0\"></div>\
         <div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(pixel(&initial, 60, 50), [0, 255, 0, 255]);

    // Populate offscreen tiles, then return to the top.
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
    let epoch = engine.layout().layout_epoch();

    // Focus #a: paint-only background + outline update, no relayout.
    let mut focus_a = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 60.0,
        y: 50.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    focus_a.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 60.0,
        y: 50.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let frame_a = last_frame(&focus_a).expect("focus frame for #a");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "paint-only :focus must not relayout"
    );
    assert_matches_reference(&engine, &frame_a, "focus ring on #a");
    assert_eq!(pixel(&frame_a, 60, 50), [255, 0, 0, 255]);
    assert_eq!(
        pixel(&frame_a, 17, 50),
        [0, 0, 255, 255],
        "focus outline must paint outside the border box"
    );
    let after_a = engine.scroll_tile_stats();
    assert_eq!(
        after_a.tiles_seeded, before.tiles_seeded,
        "partial focus repaint must not seed tiles"
    );
    let rendered = after_a.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "focus style should only re-render the focus box tile, got {rendered}"
    );

    // Move focus to #b: #a's ring is removed and #b's is added.
    let mut focus_b = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 210.0,
        y: 50.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    focus_b.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 210.0,
        y: 50.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let frame_b = last_frame(&focus_b).expect("focus frame for #b");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &frame_b, "focus ring transition to #b");
    assert_eq!(pixel(&frame_b, 210, 50), [255, 255, 0, 255]);
    assert_eq!(pixel(&frame_b, 60, 50), [0, 255, 0, 255]);
    assert_eq!(
        pixel(&frame_b, 17, 50),
        [255, 255, 255, 255],
        "old focus outline must be cleared"
    );
    let after_b = engine.scroll_tile_stats();
    let rendered_b = after_b.tiles_rendered - after_a.tiles_rendered;
    assert!(
        rendered_b <= 4,
        "focus transition should only re-render the two focus boxes, got {rendered_b}"
    );

    // Clicking blank page space clears focus with the same paint-only path.
    let mut blur = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 300.0,
        y: 200.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    blur.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 300.0,
        y: 200.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let blur_frame = last_frame(&blur).expect("blur frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_matches_reference(&engine, &blur_frame, "focus clear");
    assert_eq!(pixel(&blur_frame, 210, 50), [0, 255, 0, 255]);
    let after_blur = engine.scroll_tile_stats();

    // Offscreen tiles survive the focus transitions.
    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after focus changes");
    assert_matches_reference(&engine, &down_frame, "scroll after focus changes");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_blur.tile_hits,
        "focus changes must preserve offscreen tiles: {after_blur:?} -> {after_down:?}"
    );
    let rendered_after = after_down.tiles_rendered - after_blur.tiles_rendered;
    assert!(
        rendered_after <= 8,
        "focus changes should not re-render offscreen tiles, got {rendered_after}"
    );
}

#[test]
fn hover_background_image_url_is_prefetched_at_load_without_hover_fetch() {
    let png = std::fs::read(fixture_path("red.png")).expect("red.png fixture");
    let page = "<!doctype html><title>HoverBackgroundPrefetch</title><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #b{position:absolute;left:0;top:0;width:80px;height:80px;\
            background-color:#00ff00;background-size:80px 80px;\
            background-repeat:no-repeat;background-position:0 0}\
         #b:hover{background-image:url(/hover.png)}\
         #tall{position:absolute;left:0;top:120px;width:320px;height:2200px;background:#eeeeee}\
         </style><body><div id=\"b\"></div><div id=\"tall\"></div></body>";
    let full = page.replace(
        "#b:hover{background-image:url(/hover.png)}",
        "#b{background-image:url(/hover.png)}",
    );
    let server = TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(page.to_string()),
        "/full" => TestResponse::html(full.to_string()),
        "/hover.png" => TestResponse::bytes(png.clone(), "image/png"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(
        server.requests_for("/hover.png").len(),
        1,
        "hover-only background-image URL must be prefetched at page load"
    );
    assert_eq!(pixel(&initial, 40, 40), [0, 255, 0, 255]);
    let mut reference_engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let full_load = reference_engine.navigate(server.url("/full"), None);
    let full_frame = last_frame(&full_load).expect("full reference frame");
    assert_eq!(pixel(&full_frame, 40, 40), [255, 0, 0, 255]);

    // Populate offscreen tiles, then return to the top.
    let down = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1000.0,
    });
    assert!(last_frame(&down).is_some());
    let up = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -1000.0,
    });
    assert!(last_frame(&up).is_some());
    let before = engine.scroll_tile_stats();
    let epoch = engine.layout().layout_epoch();
    let requests_before = server.requests_for("/hover.png").len();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 40.0,
        y: 40.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("prefetched background url hover frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch,
        "prefetched hover background-image must not relayout"
    );
    assert_eq!(pixel(&frame, 40, 40), [255, 0, 0, 255]);
    assert_eq!(
        frame.pixels, full_frame.pixels,
        "prefetched hover background must match a full relayout render"
    );
    assert_eq!(
        server.requests_for("/hover.png").len(),
        requests_before,
        "hovering must not trigger a network fetch"
    );
    let after_hover = engine.scroll_tile_stats();
    assert_eq!(after_hover.tiles_seeded, before.tiles_seeded);
    let rendered = after_hover.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "hover background url should only invalidate the changed box tile, got {rendered}"
    );

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 300.0,
        y: 220.0,
    });
    let off = engine.tick(2_000);
    let off_frame = last_frame(&off).expect("hover-off frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(pixel(&off_frame, 40, 40), [0, 255, 0, 255]);
    assert_eq!(off_frame.pixels, initial.pixels);

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1000.0,
    });
    assert_matches_reference(
        &engine,
        &last_frame(&down_again).unwrap(),
        "scroll after prefetched background hover",
    );
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_hover.tile_hits,
        "prefetched background hover must preserve offscreen tiles: {after_hover:?} -> {after_down:?}"
    );
}

#[test]
fn hover_background_image_prefetch_respects_csp_and_does_not_fetch_on_hover() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #b{position:absolute;left:0;top:0;width:80px;height:80px;background:#00ff00}\
             #b:hover{background-image:url(/blocked.png)}\
             </style><body><div id=\"b\"></div></body>",
        )
        .with_header("Content-Security-Policy", "img-src 'none'"),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Size::new(200.0, 150.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert!(
        server.requests_for("/blocked.png").is_empty(),
        "CSP-blocked hover background URL must not be fetched"
    );
    let epoch = engine.layout().layout_epoch();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 40.0,
        y: 40.0,
    });
    let tick = engine.tick(1_000);
    let frame = last_frame(&tick).expect("hover frame");
    assert_eq!(engine.layout().layout_epoch(), epoch);
    assert_eq!(pixel(&frame, 40, 40), [0, 255, 0, 255]);
    assert_eq!(frame.pixels, initial.pixels);
    assert!(
        server.requests_for("/blocked.png").is_empty(),
        "hover must not fetch CSP-blocked background URL"
    );
}

#[test]
fn focus_layout_change_preserves_offscreen_tiles_and_parity() {
    let server = data_server(
        "<!doctype html><style>\
         html,body{margin:0;padding:0;background:#ffffff}\
         #x{position:absolute;left:20px;top:20px;width:80px;height:60px;background:#00ff00}\
         #x:focus{width:200px;background:#ff0000}\
         #tall{position:absolute;left:0;top:300px;width:320px;height:2200px;background:#eeeeee}\
         </style><body><div id=\"x\" tabindex=\"0\"></div><div id=\"tall\"></div></body>",
    );
    let mut engine = make_engine(Size::new(320.0, 240.0), 1.0);
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(pixel(&initial, 150, 50), [255, 255, 255, 255]);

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
    let epoch = engine.layout().layout_epoch();

    let mut focus = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 60.0,
        y: 50.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    focus.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 60.0,
        y: 50.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let frame = last_frame(&focus).expect("focus layout frame");
    assert_ne!(
        engine.layout().layout_epoch(),
        epoch,
        "layout-affecting :focus must relayout"
    );
    assert_matches_reference(&engine, &frame, "layout-affecting focus");
    assert_eq!(pixel(&frame, 60, 50), [255, 0, 0, 255]);
    assert_eq!(
        pixel(&frame, 150, 50),
        [255, 0, 0, 255],
        "focused width should expand the box"
    );
    let after_focus = engine.scroll_tile_stats();
    assert_eq!(after_focus.tiles_seeded, before.tiles_seeded);
    let rendered = after_focus.tiles_rendered - before.tiles_rendered;
    assert!(
        rendered <= 2,
        "bounded focus layout change should only re-render the changed box tile, got {rendered}"
    );

    // Blurring shrinks the box back with the same bounded invalidation.
    let mut blur = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x: 300.0,
        y: 200.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    blur.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x: 300.0,
        y: 200.0,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    let blur_frame = last_frame(&blur).expect("blur layout frame");
    assert_matches_reference(&engine, &blur_frame, "layout-affecting blur");
    assert_eq!(pixel(&blur_frame, 150, 50), [255, 255, 255, 255]);
    let after_blur = engine.scroll_tile_stats();

    let down_again = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1200.0,
    });
    let down_frame = last_frame(&down_again).expect("scroll after focus layout");
    assert_matches_reference(&engine, &down_frame, "scroll after focus layout");
    let after_down = engine.scroll_tile_stats();
    assert!(
        after_down.tile_hits > after_blur.tile_hits,
        "focus layout change must preserve offscreen tiles: {after_blur:?} -> {after_down:?}"
    );
    let rendered_after = after_down.tiles_rendered - after_blur.tiles_rendered;
    assert!(
        rendered_after <= 8,
        "focus layout change should not re-render offscreen tiles, got {rendered_after}"
    );
}
