#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{Color, EngineToUi, Modifiers, MouseButton, Point, Size, TabId, UiToEngine};
use browser_engine::{EngineConfig, PageEngine};
use browser_gfx::Rasterizer;
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_net, pixel};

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
