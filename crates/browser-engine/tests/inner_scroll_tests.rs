#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{Color, FrameId, NodeId, Point, TabId, UiToEngine};
use browser_engine::HitTarget;
use browser_gfx::Rasterizer;
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_engine, pixel};

fn reference_frame(engine: &browser_engine::PageEngine) -> browser_common::RenderedFrame {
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

fn tab() -> TabId {
    TabId(1)
}

fn page_server(html: String) -> TestServer {
    TestServer::start(move |request| match request.path() {
        "/page" | "/other" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    })
}

fn match_bbox(
    layout: &browser_layout::LayoutTree,
    query: &str,
    index: usize,
) -> browser_common::Rect {
    let matches = layout.find_matches(query, false);
    matches[index]
        .rects
        .iter()
        .copied()
        .reduce(|a, b| a.union(b))
        .expect("match rects")
}

fn frame_id_by_name(engine: &browser_engine::PageEngine, name: &str) -> FrameId {
    engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == name)
        .unwrap()
}

fn scroll_page_html() -> String {
    r##"<!doctype html><title>InnerScroll</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#scroller{width:200px;height:150px;overflow:auto;background:#eeeeee}
#content{height:600px}
#red{height:100px;background:#ff0000}
#blue{height:100px;background:#0000ff}
#green{height:100px;background:#00ff00}
#target{height:50px;background:#ffff00}
#page-spacer{height:1200px}
</style><body>
<div id="scroller"><div id="content">
<div id="red"></div><div id="blue"></div><div id="green"></div><div id="target"></div>
</div></div>
<div id="page-spacer"></div>
</body>"##
        .to_string()
}

#[test]
fn wheel_scrolls_inner_container_clamps_chains_and_paints() {
    let server = page_server(scroll_page_html());
    let mut engine = make_engine(Config::default());
    let load = engine.navigate(server.url("/page"), None);
    let initial = last_frame(&load).expect("load frame");
    assert_eq!(pixel(&initial, 50, 50), [255, 0, 0, 255]);

    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let target = engine.dom().get_element_by_id("target").unwrap();
    let max = engine
        .layout()
        .max_inner_scroll(scroller)
        .expect("scroll container");
    assert!(max.y > 400.0);
    assert_eq!(engine.inner_scroll(scroller), Point::ZERO);

    // Pointer over the inner container: wheel scrolls it, not the page.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 50.0,
        y: 50.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    let frame = last_frame(&events).expect("inner scroll frame");
    assert_eq!(engine.inner_scroll(scroller).y, 100.0);
    assert_eq!(engine.scroll().y, 0.0);
    // The display list must be rebuilt and the visible frame repainted:
    // blue is now at the top of the container instead of red.
    assert_eq!(pixel(&frame, 50, 50), [0, 0, 255, 255]);

    // Clamp to the inner extent, then chain the remainder to the page.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 400.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, max.y);
    assert!((engine.scroll().y - 50.0).abs() < 0.01);

    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, max.y);
    assert!((engine.scroll().y - 150.0).abs() < 0.01);

    // Scrolling up consumes the inner container first.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -200.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, max.y - 200.0);
    assert!((engine.scroll().y - 150.0).abs() < 0.01);

    // Pointer outside the container scrolls the page only.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 500.0,
        y: 400.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -150.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.scroll().y, 0.0);
    assert_eq!(engine.inner_scroll(scroller).y, max.y - 200.0);

    // Hit testing after inner scrolling resolves the scrolled target.
    let inner_y = engine.inner_scroll(scroller).y;
    let target_rect = engine.layout().node_rect(target).unwrap();
    let hit_x = target_rect.x + target_rect.width / 2.0;
    let hit_y = target_rect.y + target_rect.height / 2.0 - inner_y;
    assert_eq!(
        engine.hit_target(hit_x, hit_y),
        Some(HitTarget::Node(FrameId::ROOT, target))
    );

    // Inner scroll offsets persist across relayout/resize.
    let resize = engine.handle_command(UiToEngine::Resize {
        tab_id: tab(),
        width: 900,
        height: 650,
        scale_factor: 1.0,
    });
    assert!(last_frame(&resize).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, inner_y);

    // Full navigation resets inner scroll offsets.
    let _ = engine.navigate(server.url("/other"), None);
    let new_scroller = engine.dom().get_element_by_id("scroller").unwrap();
    assert_eq!(engine.inner_scroll(new_scroller), Point::ZERO);
}

#[test]
fn wheel_scroll_chains_nested_scroll_containers_then_page() {
    let html = r##"<!doctype html><title>NestedScroll</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#outer{width:300px;height:200px;overflow:auto;background:#eeeeee}
#outer-spacer{height:100px}
#inner{width:200px;height:100px;overflow:auto;background:#dddddd}
#inner-content{height:400px}
#outer-tail{height:500px}
#page-spacer{height:2000px}
</style><body>
<div id="outer">
<div id="outer-spacer"></div>
<div id="inner"><div id="inner-content"></div></div>
<div id="outer-tail"></div>
</div>
<div id="page-spacer"></div>
</body>"##;
    let server = page_server(html.to_string());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let outer = engine.dom().get_element_by_id("outer").unwrap();
    let inner = engine.dom().get_element_by_id("inner").unwrap();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 50.0,
        y: 150.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1000.0,
    });
    assert!(last_frame(&events).is_some());
    // inner max = 300, outer max = 500, remainder 200 goes to the page.
    assert_eq!(engine.inner_scroll(inner).y, 300.0);
    assert_eq!(engine.inner_scroll(outer).y, 500.0);
    assert!((engine.scroll().y - 200.0).abs() < 0.01);

    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: -100.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(inner).y, 200.0);
    assert_eq!(engine.inner_scroll(outer).y, 500.0);
    assert!((engine.scroll().y - 200.0).abs() < 0.01);
}

#[test]
fn wheel_scrolls_inner_container_inside_child_frame() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}iframe{display:block;width:200px;height:150px;border:0}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#scroller{width:150px;height:80px;overflow:auto}#content{height:300px}#red{height:100px;background:#ff0000}#target{height:40px;background:#00ff00}</style>\
             <div id=\"scroller\"><div id=\"content\"><div id=\"red\"></div><div id=\"target\"></div></div></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = frame_id_by_name(&engine, "child");
    let scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("scroller")
        .unwrap();
    let target: NodeId = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("target")
        .unwrap();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert!(last_frame(&events).is_some());
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.inner_scroll
            .get(&scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        100.0
    );
    assert_eq!(engine.scroll().y, 0.0);

    // Hit testing inside the child accounts for its inner scroll offset.
    assert_eq!(
        engine.hit_target(20.0, 20.0),
        Some(HitTarget::Node(child_id, target))
    );

    // Clamp the child inner container; remainder chains out of the frame.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 1000.0,
    });
    assert!(last_frame(&events).is_some());
    let doc = engine.frame_document(child_id).unwrap();
    assert_eq!(
        doc.inner_scroll
            .get(&scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        220.0
    );
}

#[test]
fn wheel_scrolls_inner_container_horizontally() {
    let html = r##"<!doctype html><title>HorizontalScroll</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#hscroll{width:100px;height:50px;overflow:auto;background:#eeeeee}
#wide{width:300px;height:20px;background:#336699}
</style><body><div id="hscroll"><div id="wide"></div></div></body>"##;
    let server = page_server(html.to_string());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let hscroll = engine.dom().get_element_by_id("hscroll").unwrap();
    let max = engine
        .layout()
        .max_inner_scroll(hscroll)
        .expect("horizontal scroll container");
    assert!((max.x - 200.0).abs() < 0.5);
    assert_eq!(max.y, 0.0);

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 60.0,
        delta_y: 0.0,
    });
    let frame = last_frame(&events).expect("horizontal inner scroll frame");
    assert!(frame.is_valid());
    assert!((engine.inner_scroll(hscroll).x - 60.0).abs() < 0.01);
    assert_eq!(engine.inner_scroll(hscroll).y, 0.0);
    assert_eq!(engine.scroll().x, 0.0);

    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 1000.0,
        delta_y: 0.0,
    });
    assert!(last_frame(&events).is_some());
    assert!((engine.inner_scroll(hscroll).x - 200.0).abs() < 0.01);
}

#[test]
fn find_next_and_previous_scroll_inner_containers_into_view() {
    let html = r##"<!doctype html><title>FindInner</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#s1,#s2{width:200px;height:100px;overflow:auto;background:#eeeeee}
#c1,#c2{height:500px}
#sp1{height:250px}
#sp2{height:300px}
#m1,#m2{height:30px;background:#ffff00}
</style><body>
<div id="s1"><div id="c1"><div id="sp1"></div><div id="m1">needle one</div><div style="height:220px"></div></div></div>
<div id="s2"><div id="c2"><div id="sp2"></div><div id="m2">needle two</div><div style="height:170px"></div></div></div>
</body>"##;
    let server = page_server(html.to_string());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let s1 = engine.dom().get_element_by_id("s1").unwrap();
    let s2 = engine.dom().get_element_by_id("s2").unwrap();

    let find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "needle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&find).is_some());
    assert!(engine.inner_scroll(s1).y > 0.0);
    assert_eq!(engine.inner_scroll(s2).y, 0.0);
    let s1_rect = engine.layout().node_rect(s1).unwrap();
    let m1_rect = match_bbox(engine.layout(), "needle", 0);
    let offset = engine.inner_scroll(s1).y;
    assert!(m1_rect.y - offset >= s1_rect.y - 0.5);
    assert!(m1_rect.bottom() - offset <= s1_rect.bottom() + 0.5);

    let next = engine.handle_command(UiToEngine::FindNext { forward: true });
    assert!(last_frame(&next).is_some());
    assert!(engine.inner_scroll(s2).y > 0.0);
    let s2_rect = engine.layout().node_rect(s2).unwrap();
    let m2_rect = match_bbox(engine.layout(), "needle", 1);
    let offset = engine.inner_scroll(s2).y;
    assert!(m2_rect.y - offset >= s2_rect.y - 0.5);
    assert!(m2_rect.bottom() - offset <= s2_rect.bottom() + 0.5);

    let prev = engine.handle_command(UiToEngine::FindNext { forward: false });
    assert!(last_frame(&prev).is_some());
    assert!(engine.inner_scroll(s1).y > 0.0);
}

#[test]
fn find_scrolls_nested_inner_containers_with_outer_already_scrolled() {
    let html = r##"<!doctype html><title>NestedFind</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#outer{width:240px;height:200px;overflow:auto;background:#eeeeee}
#outer-content{height:900px}
#outer-top{height:400px}
#inner{width:200px;height:100px;overflow:auto;background:#dddddd}
#inner-content{height:600px}
#inner-top{height:300px}
#marker{height:30px;background:#ffff00}
#inner-tail{height:270px}
#outer-tail{height:200px}
</style><body>
<div id="outer"><div id="outer-content">
<div id="outer-top"></div>
<div id="inner"><div id="inner-content">
<div id="inner-top"></div><div id="marker">nestedneedle</div><div id="inner-tail"></div>
</div></div>
<div id="outer-tail"></div>
</div></div>
</body>"##;
    let server = page_server(html.to_string());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let outer = engine.dom().get_element_by_id("outer").unwrap();
    let inner = engine.dom().get_element_by_id("inner").unwrap();

    // Scroll the outer container first so the inner container is still below
    // the outer scrollport and both containers need adjustment.
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 150.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(outer).y, 150.0);
    assert_eq!(engine.inner_scroll(inner).y, 0.0);

    let find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "nestedneedle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&find).is_some());

    let outer_offset = engine.inner_scroll(outer).y;
    let inner_offset = engine.inner_scroll(inner).y;
    assert!(outer_offset > 150.0, "outer offset {outer_offset}");
    assert!(inner_offset > 0.0, "inner offset {inner_offset}");
    let outer_rect = engine.layout().node_rect(outer).unwrap();
    let inner_rect = engine.layout().node_rect(inner).unwrap();
    let match_rect = match_bbox(engine.layout(), "nestedneedle", 0);

    // Match visible within the inner container's padding box.
    let in_inner_top = match_rect.y - inner_offset;
    let in_inner_bottom = match_rect.bottom() - inner_offset;
    assert!(in_inner_top >= inner_rect.y - 0.5);
    assert!(in_inner_bottom <= inner_rect.bottom() + 0.5);

    // Match visible within the outer container's padding box after both
    // container offsets are applied.
    let in_outer_top = match_rect.y - inner_offset - outer_offset;
    let in_outer_bottom = match_rect.bottom() - inner_offset - outer_offset;
    assert!(in_outer_top >= outer_rect.y - 0.5);
    assert!(in_outer_bottom <= outer_rect.bottom() + 0.5);
}

#[test]
fn find_scrolls_parent_and_child_frame_inner_containers() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0}#parent{width:300px;height:200px;overflow:auto;background:#eeeeee}#parent-content{height:700px}#parent-spacer{height:320px}#frame-wrap{height:160px}iframe{display:block;width:260px;height:150px;border:0}</style>\
             <div id=\"parent\"><div id=\"parent-content\"><div id=\"parent-spacer\"></div><div id=\"frame-wrap\"><iframe name=\"child\" src=\"/child\"></iframe></div><div style=\"height:200px\"></div></div></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0}#child-scroll{width:200px;height:80px;overflow:auto;background:#dddddd}#child-content{height:500px}#child-spacer{height:240px}#child-marker{height:30px;background:#ffff00}</style>\
             <div id=\"child-scroll\"><div id=\"child-content\"><div id=\"child-spacer\"></div><div id=\"child-marker\">childneedle</div><div style=\"height:230px\"></div></div></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let parent_scroll = engine.dom().get_element_by_id("parent").unwrap();
    let child_id = frame_id_by_name(&engine, "child");
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();
    let child_scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("child-scroll")
        .unwrap();
    assert_eq!(engine.inner_scroll(parent_scroll), Point::ZERO);
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .inner_scroll
            .get(&child_scroller)
            .copied()
            .unwrap_or(Point::ZERO),
        Point::ZERO
    );

    let events = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "childneedle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&events).is_some());

    let parent_offset = engine.inner_scroll(parent_scroll).y;
    assert!(parent_offset > 0.0, "parent inner offset {parent_offset}");
    let parent_rect = engine.layout().node_rect(parent_scroll).unwrap();
    let frame_rect = engine.layout().frame_content_rect(owner).unwrap();
    assert!(frame_rect.y - parent_offset >= parent_rect.y - 0.5);
    assert!(frame_rect.bottom() - parent_offset <= parent_rect.bottom() + 0.5);

    let doc = engine.frame_document(child_id).unwrap();
    let child_offset = doc
        .inner_scroll
        .get(&child_scroller)
        .copied()
        .unwrap_or(Point::ZERO)
        .y;
    assert!(child_offset > 0.0, "child inner offset {child_offset}");
    let scroller_rect = doc.layout.node_rect(child_scroller).unwrap();
    let marker_rect = match_bbox(&doc.layout, "childneedle", 0);
    assert!(marker_rect.y - child_offset >= scroller_rect.y - 0.5);
    assert!(marker_rect.bottom() - child_offset <= scroller_rect.bottom() + 0.5);
}

#[test]
fn find_next_auto_scroll_preserves_unaffected_root_tiles() {
    let html = r##"<!doctype html><title>FindTiles</title><style>
html,body{margin:0;padding:0;background:#ffffff}
.s{display:inline-block;vertical-align:top;width:180px;height:80px;overflow:auto;background:#eeeeee}
.c{height:420px}
.sp{height:150px}
.m{height:30px;background:#ffff00}
#tall{height:1600px;background:#ffffff}
</style><body>
<div class="s"><div class="c"><div class="sp"></div><div class="m">needle one</div><div style="height:240px"></div></div></div>
<div class="s"><div class="c"><div class="sp"></div><div class="m">needle two</div><div style="height:240px"></div></div></div>
<div id="tall"></div>
</body>"##;
    let server = page_server(html.to_string());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "needle".to_string(),
        case_sensitive: false,
    });
    let find_frame = last_frame(&find).expect("find frame");
    assert_eq!(find_frame.pixels, reference_frame(&engine).pixels);
    let before = engine.scroll_tile_stats();
    let epoch_before = engine.layout().layout_epoch();

    let next = engine.handle_command(UiToEngine::FindNext { forward: true });
    let frame = last_frame(&next).expect("find next frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "find auto-scroll must not relayout"
    );
    assert_eq!(
        frame.pixels,
        reference_frame(&engine).pixels,
        "find next frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(
        after.tiles_seeded, before.tiles_seeded,
        "partial find auto-scroll must not seed tiles"
    );
    assert_eq!(after.fallback_frames, before.fallback_frames);

    // Unaffected root tiles stay cached for the next page scroll.
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 40.0,
    });
    let scroll_frame = last_frame(&events).expect("scroll after find");
    assert_eq!(
        scroll_frame.pixels,
        reference_frame(&engine).pixels,
        "scroll after find must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "find auto-scroll must preserve unaffected root tiles: after {after:?} scroll {after_scroll:?}"
    );
}

#[test]
fn find_next_into_child_frame_preserves_unaffected_root_tiles() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             iframe{display:block;width:260px;height:160px;border:0}\
             #tall{height:1600px;background:#fff}</style>\
             <div id=\"rootneedle\">needle root</div>\
             <iframe name=\"child\" src=\"/child\"></iframe><div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #scroller{width:200px;height:90px;overflow:auto;background:#fff}\
             #content{height:500px}#sp{height:200px}#mark{height:30px;background:#ffff00}</style>\
             <div id=\"scroller\"><div id=\"content\"><div id=\"sp\"></div>\
             <div id=\"mark\">needle child</div><div style=\"height:240px\"></div></div></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let find = engine.handle_command(UiToEngine::FindInPage {
        tab_id: tab(),
        query: "needle".to_string(),
        case_sensitive: false,
    });
    assert!(last_frame(&find).is_some());
    let before = engine.scroll_tile_stats();
    let epoch_before = engine.layout().layout_epoch();

    let next = engine.handle_command(UiToEngine::FindNext { forward: true });
    let frame = last_frame(&next).expect("child find next frame");
    assert_eq!(
        engine.layout().layout_epoch(),
        epoch_before,
        "child find auto-scroll must not relayout root"
    );
    assert_eq!(
        frame.pixels,
        reference_frame(&engine).pixels,
        "child find next frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(after.tiles_seeded, before.tiles_seeded);
    assert_eq!(after.fallback_frames, before.fallback_frames);

    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 40.0,
    });
    let scroll_frame = last_frame(&events).expect("scroll after child find");
    assert_eq!(
        scroll_frame.pixels,
        reference_frame(&engine).pixels,
        "scroll after child find must match full render"
    );
    let after_scroll = engine.scroll_tile_stats();
    assert!(
        after_scroll.tile_hits > after.tile_hits,
        "child find auto-scroll must preserve unaffected root tiles: after {after:?} scroll {after_scroll:?}"
    );
}

#[test]
fn snapshot_roundtrip_restores_root_and_child_inner_scroll() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#root-scroll{width:200px;height:100px;overflow:auto}#root-content{height:500px}iframe{display:block;width:200px;height:150px;border:0}</style>\
             <div id=\"root-scroll\"><div id=\"root-content\"></div></div><iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#child-scroll{width:150px;height:80px;overflow:auto}#child-content{height:300px}</style>\
             <div id=\"child-scroll\"><div id=\"child-content\"></div></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let root_scroller = engine.dom().get_element_by_id("root-scroll").unwrap();
    let child_id = frame_id_by_name(&engine, "child");
    let child_scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("child-scroll")
        .unwrap();

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(root_scroller).y, 100.0);

    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 150.0,
    });
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert!(last_frame(&events).is_some());
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .inner_scroll
            .get(&child_scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        100.0
    );

    let snapshot = engine.snapshot();
    assert_eq!(snapshot.inner_scroll.len(), 1);
    assert_eq!(snapshot.inner_scroll[0].node, root_scroller);
    assert_eq!(snapshot.inner_scroll[0].y, 100.0);
    let child_entry = snapshot
        .frames
        .iter()
        .find(|entry| entry.name == "child")
        .unwrap();
    assert_eq!(child_entry.inner_scroll.len(), 1);
    assert_eq!(child_entry.inner_scroll[0].y, 100.0);

    let json = serde_json::to_string(&snapshot).unwrap();
    let decoded: browser_common::TabSnapshot = serde_json::from_str(&json).unwrap();
    let mut restored = make_engine(Config::default());
    let events = restored.restore_from_snapshot(&decoded);
    assert!(last_frame(&events).is_some());

    let restored_scroller = restored.dom().get_element_by_id("root-scroll").unwrap();
    assert_eq!(restored.inner_scroll(restored_scroller).y, 100.0);
    let restored_child = frame_id_by_name(&restored, "child");
    let restored_doc = restored.frame_document(restored_child).unwrap();
    let restored_child_scroller = restored_doc.dom.get_element_by_id("child-scroll").unwrap();
    assert_eq!(
        restored_doc
            .inner_scroll
            .get(&restored_child_scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        100.0
    );
    assert_eq!(
        restored_doc.layout.inner_scroll(restored_child_scroller).y,
        100.0
    );
}

#[test]
fn history_back_restores_root_and_child_inner_scroll() {
    let server = TestServer::start(|request| match request.path() {
        "/a" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#root-scroll{width:200px;height:100px;overflow:auto}#root-content{height:500px}iframe{display:block;width:200px;height:150px;border:0}</style>\
             <div id=\"root-scroll\"><div id=\"root-content\"></div></div><iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/b" => TestResponse::html("<!doctype html><title>B</title><p>other page</p>"),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0}#child-scroll{width:150px;height:80px;overflow:auto}#child-content{height:300px}</style>\
             <div id=\"child-scroll\"><div id=\"child-content\"></div></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/a"), None);
    let root_scroller = engine.dom().get_element_by_id("root-scroll").unwrap();
    let child_id = frame_id_by_name(&engine, "child");
    let child_scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("child-scroll")
        .unwrap();
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 20.0,
    });
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    let _ = engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x: 20.0,
        y: 150.0,
    });
    let _ = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    assert_eq!(engine.inner_scroll(root_scroller).y, 100.0);
    assert_eq!(
        engine
            .frame_document(child_id)
            .unwrap()
            .inner_scroll
            .get(&child_scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        100.0
    );

    let _ = engine.navigate(server.url("/b"), None);
    let back = engine.handle_command(UiToEngine::GoBack { tab_id: tab() });
    assert!(last_frame(&back).is_some());
    let root_scroller = engine.dom().get_element_by_id("root-scroll").unwrap();
    assert_eq!(engine.inner_scroll(root_scroller).y, 100.0);
    let child_id = frame_id_by_name(&engine, "child");
    let doc = engine.frame_document(child_id).unwrap();
    let child_scroller = doc.dom.get_element_by_id("child-scroll").unwrap();
    assert_eq!(
        doc.inner_scroll
            .get(&child_scroller)
            .copied()
            .unwrap_or(Point::ZERO)
            .y,
        100.0
    );
}
