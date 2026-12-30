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
        panic!(
            "{label}: frame differs from full render at byte {mismatch:?} (scroll {:?})",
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
