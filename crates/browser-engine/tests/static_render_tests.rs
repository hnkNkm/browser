#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{EngineToUi, TabId, UiToEngine};
use browser_gfx::DisplayItem;
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_engine, pixel};

#[test]
fn inline_svg_background_svg_and_gradient_render() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><style>
                html, body { margin: 0; padding: 0; background: #fff; }
                #svg { display: block; width: 40px; height: 40px; color: #ff0000; }
                #bg {
                    display: block; width: 60px; height: 60px;
                    background-image: url(bg.svg);
                    background-repeat: no-repeat;
                    background-position: 10px 10px;
                    background-size: 20px 20px;
                }
                #grad {
                    display: block; width: 100px; height: 20px;
                    background-image: linear-gradient(to right, #00ff00, #0000ff);
                }
                #rad {
                    display: block; width: 60px; height: 60px;
                    background-image: radial-gradient(circle, #ff0000, #0000ff);
                }
                #radell {
                    display: block; width: 60px; height: 60px;
                    background-image: radial-gradient(ellipse 40px 10px at center, #ff0000, #0000ff);
                }
                #svg2 { display: block; width: 40px; height: auto; color: #00ff00; }
                #rep {
                    display: block; width: 80px; height: 10px;
                    background-image: repeating-linear-gradient(to right, #ff0000 0px, #0000ff 20px);
                }
                #rrep {
                    display: block; width: 80px; height: 80px;
                    background-image: repeating-radial-gradient(circle, #ff0000 0px, #0000ff 10px);
                }
            </style>
            <svg id="svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="currentColor"/></svg>
            <div id="bg"></div><div id="grad"></div><div id="rad"></div><div id="radell"></div>
            <svg id="svg2" width="10" height="20"><rect width="10" height="20" fill="currentColor"/></svg>
            <div id="rep"></div><div id="rrep"></div>"#,
        ),
        "/bg.svg" => TestResponse::bytes(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##.to_vec(),
            "image/svg+xml",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");

    assert_eq!(
        pixel(&frame, 20, 20),
        [255, 0, 0, 255],
        "inline SVG root currentColor must resolve to the computed color"
    );
    assert_eq!(
        pixel(&frame, 15, 55),
        [255, 0, 0, 255],
        "CSS url() background SVG must be fetched and painted"
    );
    assert!(
        !server.requests_for("/bg.svg").is_empty(),
        "background image URL must be requested"
    );
    let left = pixel(&frame, 10, 105);
    let right = pixel(&frame, 90, 105);
    assert!(
        left[1] > left[2],
        "left side of gradient should be green-dominant: {left:?}"
    );
    assert!(
        right[2] > right[1],
        "right side of gradient should be blue-dominant: {right:?}"
    );
    let center = pixel(&frame, 30, 150);
    let corner = pixel(&frame, 2, 122);
    assert!(
        center[0] > center[2],
        "radial gradient center should be red-dominant: {center:?}"
    );
    assert!(
        corner[2] > corner[0],
        "radial gradient corner should be blue-dominant: {corner:?}"
    );
    let ellipse_vertical = pixel(&frame, 30, 218);
    assert!(
        ellipse_vertical[2] > ellipse_vertical[0],
        "elliptical radial gradient must use the smaller vertical radius: {ellipse_vertical:?}"
    );
    assert!(
        engine
            .display_list()
            .items()
            .iter()
            .any(|item| matches!(item, DisplayItem::FillGradient { .. })),
        "gradient must produce a FillGradient display item"
    );
    let svg2 = engine
        .dom()
        .get_element_by_id("svg2")
        .expect("svg2 element");
    let rect = engine.layout().node_rect(svg2).expect("svg2 rect");
    assert!((rect.width - 40.0).abs() < 0.5, "svg2 width: {rect:?}");
    assert!(
        (rect.height - 80.0).abs() < 0.5,
        "svg2 auto height should preserve intrinsic 1:2 ratio: {rect:?}"
    );
    let rep_start = pixel(&frame, 2, 325);
    let rep_end = pixel(&frame, 18, 325);
    let rep_next = pixel(&frame, 22, 325);
    assert!(
        rep_start[0] > rep_start[2],
        "repeating gradient period should start red: {rep_start:?}"
    );
    assert!(
        rep_end[2] > rep_end[0],
        "repeating gradient period should end blue: {rep_end:?}"
    );
    assert!(
        rep_next[0] > rep_next[2],
        "repeating gradient should restart red after 20px: {rep_next:?}"
    );
    let rrep_start = pixel(&frame, 42, 370);
    let rrep_end = pixel(&frame, 48, 370);
    let rrep_next = pixel(&frame, 52, 370);
    assert!(
        rrep_start[0] > rrep_start[2],
        "repeating radial gradient should start red: {rrep_start:?}"
    );
    assert!(
        rrep_end[2] > rrep_end[0],
        "repeating radial gradient should end blue: {rrep_end:?}"
    );
    assert!(
        rrep_next[0] > rrep_next[2],
        "repeating radial gradient should restart red after 10px: {rrep_next:?}"
    );
}

#[test]
fn imported_stylesheet_background_resolves_relative_to_import_url() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><link rel="stylesheet" href="/style.css">
            <style>
                html, body { margin: 0; padding: 0; background: #fff; }
                #bg {
                    display: block; width: 40px; height: 40px;
                    background-repeat: no-repeat;
                    background-size: 20px 20px;
                }
            </style>
            <div id="bg"></div>"#,
        ),
        "/style.css" => TestResponse::bytes(
            b"@import url(\"/css/imported.css\");\n".to_vec(),
            "text/css",
        ),
        "/css/imported.css" => TestResponse::bytes(
            b"#bg { background-image: url(bg.svg); }\n".to_vec(),
            "text/css",
        ),
        "/css/bg.svg" => TestResponse::bytes(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##.to_vec(),
            "image/svg+xml",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");
    assert_eq!(
        pixel(&frame, 15, 15),
        [255, 0, 0, 255],
        "background URL must resolve against the imported stylesheet base"
    );
    assert!(
        !server.requests_for("/css/bg.svg").is_empty(),
        "imported stylesheet relative background must be requested at /css/bg.svg"
    );
}

#[test]
fn container_queries_and_units_converge_and_update_on_resize() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><style>
                html, body { margin: 0; padding: 0; background: #fff; }
                #wrap { container-type: inline-size; width: 100%; height: 120px; }
                #child { width: 50cqw; height: 40px; background: #ff0000; }
                #fixed { container-type: inline-size; width: 300px; height: 20px; }
                #unit { width: 50cqw; height: 10px; }
                @container (min-width: 700px) { #child { background: #00ff00; } }
            </style><div id="wrap"><div id="child"></div></div>
            <div id="fixed"><div id="unit"></div></div>"#,
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");
    let child = engine.dom().get_element_by_id("child").expect("child");
    let rect = engine.layout().node_rect(child).expect("child rect");
    assert!((rect.width - 512.0).abs() < 1.0, "50cqw of 1024: {rect:?}");
    let unit = engine.dom().get_element_by_id("unit").expect("unit");
    let unit_rect = engine.layout().node_rect(unit).expect("unit rect");
    assert!(
        (unit_rect.width - 150.0).abs() < 1.0,
        "50cqw of fixed 300px container: {unit_rect:?}"
    );
    assert_eq!(pixel(&frame, 10, 10), [0, 255, 0, 255]);

    let events = engine.handle_command(UiToEngine::Resize {
        tab_id: TabId(1),
        width: 400,
        height: 300,
        scale_factor: 1.0,
    });
    let frame = last_frame(&events).expect("resize frame");
    let rect = engine
        .layout()
        .node_rect(child)
        .expect("child rect after resize");
    assert!((rect.width - 200.0).abs() < 1.0, "50cqw of 400: {rect:?}");
    assert_eq!(pixel(&frame, 10, 10), [255, 0, 0, 255]);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
        "resize must repaint"
    );
}

#[test]
fn color_mix_and_property_registration_render() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><style>
                @property --accent {
                    syntax: "<color>";
                    inherits: false;
                    initial-value: rgb(255, 0, 0);
                }
                html, body { margin: 0; padding: 0; background: #fff; }
                #a, #b, #c { display: block; width: 40px; height: 40px; }
                #a { background: var(--accent); }
                #p { --accent: rgb(0, 0, 255); }
                #p #b { background: var(--accent); }
                #c { --accent: rgb(0, 0, 255); background: color-mix(in srgb, var(--accent), white); }
            </style>
            <div id="a"></div><div id="p"><div id="b"></div></div><div id="c"></div>"#,
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");
    assert_eq!(pixel(&frame, 10, 10), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 50), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 90), [128, 128, 255, 255]);
}

#[test]
fn css_mask_image_renders_icon_shape_not_solid_square() {
    let server = TestServer::start(|request| {
        match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><style>
                html, body { margin: 0; padding: 0; background: #fff; }
                .icon {
                    display: block;
                    width: 24px;
                    height: 24px;
                    color: #0f0f0f;
                    background-color: currentcolor;
                    -webkit-mask: url(menu.svg) no-repeat center / cover;
                    mask: url(menu.svg) no-repeat center / cover;
                }
                #blue { width: 32px; height: 32px; color: #065fd4; }
                #longhand {
                    width: 24px;
                    height: 24px;
                    color: #ff0000;
                    background-color: currentcolor;
                    -webkit-mask-image: url(menu.svg);
                    mask-image: url(menu.svg);
                    mask-repeat: no-repeat;
                    mask-position: center;
                    mask-size: cover;
                }
            </style>
            <div id="black" class="icon"></div>
            <div id="blue" class="icon"></div>
            <div id="longhand" class="icon"></div>"#,
        ),
        // YouTube-style mask SVG: currentColor paths on a transparent canvas.
        "/menu.svg" => TestResponse::bytes(
            br##"<svg xmlns="http://www.w3.org/2000/svg" fill="currentColor" height="24" viewBox="0 0 24 24" width="24"><path d="M20 5H4a1 1 0 000 2h16a1 1 0 100-2Zm0 6H4a1 1 0 000 2h16a1 1 0 100-2Zm0 6H4a1 1 0 000 2h16a1 1 0 100-2Z"/></svg>"##.to_vec(),
            "image/svg+xml",
        ),
        _ => TestResponse::not_found(),
    }
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");
    assert!(
        !server.requests_for("/menu.svg").is_empty(),
        "CSS mask URL must be fetched"
    );

    // Three horizontal bars, not a filled square.
    assert_eq!(
        pixel(&frame, 12, 6),
        [15, 15, 15, 255],
        "first mask bar must paint with currentColor"
    );
    assert_eq!(pixel(&frame, 12, 12), [15, 15, 15, 255]);
    assert_eq!(pixel(&frame, 12, 18), [15, 15, 15, 255]);
    assert_eq!(
        pixel(&frame, 2, 2),
        [255, 255, 255, 255],
        "masked-out corner must stay transparent (not a solid square)"
    );
    assert_eq!(pixel(&frame, 2, 12), [255, 255, 255, 255]);

    // Blue icon at y=24..56 (32x32 mask scaled by cover).
    assert_eq!(pixel(&frame, 16, 32), [6, 95, 212, 255]);
    assert_eq!(pixel(&frame, 1, 25), [255, 255, 255, 255]);

    // Longhand mask properties on the red icon at y=56..80.
    assert_eq!(pixel(&frame, 12, 62), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 2, 58), [255, 255, 255, 255]);
}

#[test]
fn inline_svg_uses_content_box_and_css_fill() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            r##"<!doctype html><style>
                html, body { margin: 0; padding: 0; background: #fff; }
                #menu {
                    display: block;
                    width: 40px;
                    height: 40px;
                    padding: 8px;
                    box-sizing: border-box;
                    color: #606060;
                    fill: currentColor;
                }
                #red { display: block; width: 10px; height: 10px; }
            </style>
            <svg id="menu" preserveAspectRatio="xMidYMid meet">
                <g viewBox="0 0 24 24"><path d="M21,6H3V5h18V6z M21,11H3v1h18V11z M21,17H3v1h18V17z"/></g>
            </svg>
            <svg id="red" width="10" height="10" fill="#ff0000"><rect width="10" height="10"/></svg>"##,
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");

    // Border box is 40px with 8px padding: the 24x24 path coordinates must
    // map 1:1 into the content box (x=8..32) instead of being shrunk into
    // the padded border box.
    assert_eq!(
        pixel(&frame, 15, 13),
        [96, 96, 96, 255],
        "CSS fill: currentColor must color the inline SVG path"
    );
    assert_eq!(pixel(&frame, 15, 19), [96, 96, 96, 255]);
    assert_eq!(pixel(&frame, 15, 25), [96, 96, 96, 255]);
    assert_eq!(pixel(&frame, 9, 9), [255, 255, 255, 255]);

    // Root presentation `fill` attributes must not be overridden by the
    // default CSS fill.
    assert_eq!(pixel(&frame, 3, 43), [255, 0, 0, 255]);
}

#[test]
fn individual_transforms_paint_and_hit_test_in_engine() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            r#"<!doctype html><style>
                html, body { margin: 0; padding: 0; background: #fff; }
                #box { width: 40px; height: 40px; background: #ff0000; translate: 60px 20px; }
            </style><div id="box"></div>"#,
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let events = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&events).expect("load frame");
    assert_eq!(pixel(&frame, 5, 5), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 70, 30), [255, 0, 0, 255]);
    let box_node = engine.dom().get_element_by_id("box").expect("box");
    let hit = engine.layout().hit_test(
        browser_common::Point::new(70.0, 30.0),
        browser_common::Point::ZERO,
    );
    assert_eq!(hit, Some(box_node));
}
