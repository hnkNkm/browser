#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{Color, Modifiers, MouseButton, Point, Rect, TabId, UiToEngine};
use browser_gfx::{Rasterizer, ScrollbarAxis};
use browser_layout::{LayoutTree, ScrollbarGeometry, ScrollbarOwner};
use browser_storage::Config;
use support::{TestResponse, TestServer, last_frame, make_engine, pixel};

fn tab() -> TabId {
    TabId(1)
}

fn serve_html(html: String) -> TestServer {
    TestServer::start(move |request| match request.path() {
        "/page" => TestResponse::html(html.clone()),
        _ => TestResponse::not_found(),
    })
}

fn find_geometry(
    tree: &LayoutTree,
    page_scroll: Point,
    owner: ScrollbarOwner,
    axis: ScrollbarAxis,
) -> Option<ScrollbarGeometry> {
    tree.scrollbar_snapshot(page_scroll)
        .scrollbars
        .into_iter()
        .find(|geometry| geometry.owner == owner && geometry.axis == axis)
}

fn brightness(px: [u8; 4]) -> u32 {
    u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2])
}

fn rect_center(rect: Rect) -> (f32, f32) {
    (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
}

fn pointer_down(
    engine: &mut browser_engine::PageEngine,
    x: f32,
    y: f32,
) -> Vec<browser_common::EngineToUi> {
    engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    })
}

fn pointer_move(
    engine: &mut browser_engine::PageEngine,
    x: f32,
    y: f32,
) -> Vec<browser_common::EngineToUi> {
    engine.handle_command(UiToEngine::PointerMove {
        tab_id: tab(),
        x,
        y,
    })
}

fn pointer_up(
    engine: &mut browser_engine::PageEngine,
    x: f32,
    y: f32,
) -> Vec<browser_common::EngineToUi> {
    engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    })
}

fn inner_scroll_html() -> String {
    r##"<!doctype html><title>InnerScrollbar</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#scroller{width:200px;height:150px;overflow:auto;background:#ffffff}
#content{height:600px;background:#ffffff}
#fit{width:100px;height:50px;overflow:auto;background:#ffffff}
#always{width:100px;height:50px;overflow:scroll;background:#ffffff}
#tall{height:1500px}
</style><body>
<div id="scroller"><div id="content"></div></div>
<div id="fit"><div style="height:20px"></div></div>
<div id="always"><div style="height:20px"></div></div>
<div id="tall"></div>
</body>"##
        .to_string()
}

#[test]
fn paints_root_and_inner_scrollbars_with_track_and_thumb() {
    let server = serve_html(inner_scroll_html());
    let mut engine = make_engine(Config::default());
    let load = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&load).expect("load frame");
    let viewport = engine.viewport();

    // Root page vertical scrollbar: right edge, track + thumb.
    let page = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .expect("page vertical scrollbar");
    let track_px = pixel(
        &frame,
        (page.track.x + page.track.width / 2.0) as u32,
        (page.track.bottom() - 4.0) as u32,
    );
    let thumb_px = pixel(
        &frame,
        (page.thumb.x + page.thumb.width / 2.0) as u32,
        (page.thumb.y + page.thumb.height / 2.0) as u32,
    );
    assert_ne!(track_px, [255, 255, 255, 255], "track must be painted");
    assert!(
        brightness(thumb_px) < brightness(track_px),
        "thumb must be darker than track: {thumb_px:?} vs {track_px:?}"
    );
    assert!(
        page.track.right() <= viewport.width + 0.01 && page.track.x >= viewport.width - 16.0,
        "page scrollbar must sit at the viewport right edge"
    );

    // Inner container vertical scrollbar inside its padding box.
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let inner = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("inner vertical scrollbar");
    let inner_track_px = pixel(
        &frame,
        (inner.track.x + inner.track.width / 2.0) as u32,
        (inner.track.bottom() - 3.0) as u32,
    );
    let inner_thumb_px = pixel(
        &frame,
        (inner.thumb.x + inner.thumb.width / 2.0) as u32,
        (inner.thumb.y + inner.thumb.height / 2.0) as u32,
    );
    assert_ne!(inner_track_px, [255, 255, 255, 255]);
    assert!(brightness(inner_thumb_px) < brightness(inner_track_px));
    assert!(inner.track.x >= 0.0 && inner.track.right() <= 200.0);
    assert!(inner.track.y >= 0.0 && inner.track.bottom() <= 150.0);

    // overflow:auto hides when content fits; overflow:scroll keeps a full thumb.
    let fit = engine.dom().get_element_by_id("fit").unwrap();
    assert!(
        find_geometry(
            engine.layout(),
            engine.scroll(),
            ScrollbarOwner::Container(fit),
            ScrollbarAxis::Vertical
        )
        .is_none(),
        "overflow:auto must not paint a scrollbar when content fits"
    );
    let always = engine.dom().get_element_by_id("always").unwrap();
    let always_geom = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(always),
        ScrollbarAxis::Vertical,
    )
    .expect("overflow:scroll scrollbar");
    assert_eq!(always_geom.thumb.height, always_geom.track.height);
    let always_px = pixel(
        &frame,
        (always_geom.track.x + always_geom.track.width / 2.0) as u32,
        (always_geom.track.y + always_geom.track.height / 2.0) as u32,
    );
    assert_ne!(always_px, [255, 255, 255, 255]);

    // Scroll the page: the root thumb moves while its track stays pinned; the
    // inner scrollbar moves with page content.
    let inner_before = inner.track.y;
    let events = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 100.0,
    });
    let scrolled_frame = last_frame(&events).expect("scroll frame");
    let page_after = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .unwrap();
    assert!(page_after.thumb.y > page.thumb.y);
    assert!((page_after.track.x - page.track.x).abs() < 0.01);
    let inner_after = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .unwrap();
    assert!((inner_after.track.y - (inner_before - 100.0)).abs() < 0.6);
    let moved_thumb_px = pixel(
        &scrolled_frame,
        (page_after.thumb.x + page_after.thumb.width / 2.0) as u32,
        (page_after.thumb.y + page_after.thumb.height / 2.0) as u32,
    );
    assert_ne!(moved_thumb_px, [255, 255, 255, 255]);
    assert!(brightness(moved_thumb_px) < brightness(track_px));
}

#[test]
fn drag_inner_scrollbar_updates_offset_clamps_and_releases() {
    let server = serve_html(inner_scroll_html());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let geometry = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("inner scrollbar");
    let (gx, gy) = rect_center(geometry.thumb);
    let down = pointer_down(&mut engine, gx, gy);
    assert!(last_frame(&down).is_none());
    assert_eq!(engine.inner_scroll(scroller), Point::ZERO);

    // Thumb travel is 112.5px for max scroll 450; moving down 30px scrolls 120.
    let events = pointer_move(&mut engine, gx, gy + 30.0);
    let frame = last_frame(&events).expect("drag frame");
    assert!(frame.is_valid());
    let offset = engine.inner_scroll(scroller);
    assert!((offset.y - 120.0).abs() < 0.5, "offset {offset:?}");
    assert_eq!(offset.x, 0.0);
    assert_eq!(engine.scroll().y, 0.0);

    // Dragging beyond the track clamps to the maximum.
    let events = pointer_move(&mut engine, gx, 500.0);
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, 450.0);

    // Pointer-up ends the drag even far outside the viewport.
    let _ = pointer_up(&mut engine, 900.0, 700.0);
    let before = engine.inner_scroll(scroller);
    let _ = pointer_move(&mut engine, gx, 10.0);
    assert_eq!(engine.inner_scroll(scroller), before);
}

#[test]
fn track_click_pages_inner_and_horizontal_scrollbars() {
    let html = r##"<!doctype html><title>TrackClick</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#scroller{width:200px;height:150px;overflow:auto;background:#ffffff}
#content{height:600px}
#hscroll{width:200px;height:80px;overflow:auto;background:#ffffff}
#wide{width:800px;height:20px}
</style><body>
<div id="scroller"><div id="content"></div></div>
<div id="hscroll"><div id="wide"></div></div>
</body>"##
        .to_string();
    let server = serve_html(html);
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let vertical = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("vertical scrollbar");
    // Click below the thumb: pages down by one viewport height (150).
    let (cx, _) = rect_center(vertical.track);
    let events = pointer_down(&mut engine, cx, vertical.track.bottom() - 4.0);
    assert!(last_frame(&events).is_some());
    assert!((engine.inner_scroll(scroller).y - 150.0).abs() < 0.01);
    let _ = pointer_up(&mut engine, cx, vertical.track.bottom() - 4.0);
    // Click above the thumb: pages back up.
    let events = pointer_down(&mut engine, cx, vertical.track.y + 2.0);
    assert!(last_frame(&events).is_some());
    assert_eq!(engine.inner_scroll(scroller).y, 0.0);
    let _ = pointer_up(&mut engine, cx, vertical.track.y + 2.0);

    // Horizontal scrollbar: drag thumb then click the track.
    let hscroll = engine.dom().get_element_by_id("hscroll").unwrap();
    let horizontal = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(hscroll),
        ScrollbarAxis::Horizontal,
    )
    .expect("horizontal scrollbar");
    let (hx, hy) = rect_center(horizontal.thumb);
    let _ = pointer_down(&mut engine, hx, hy);
    let events = pointer_move(&mut engine, hx + 30.0, hy);
    assert!(last_frame(&events).is_some());
    let offset = engine.inner_scroll(hscroll);
    // port 200, max 600, track 200, thumb 50, travel 150 -> 30/150*600 = 120.
    assert!((offset.x - 120.0).abs() < 0.5, "offset {offset:?}");
    let _ = pointer_up(&mut engine, hx + 30.0, hy);
    let horizontal = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(hscroll),
        ScrollbarAxis::Horizontal,
    )
    .unwrap();
    let (_, cy) = rect_center(horizontal.track);
    let events = pointer_down(&mut engine, horizontal.track.right() - 4.0, cy);
    assert!(last_frame(&events).is_some());
    assert!((engine.inner_scroll(hscroll).x - 320.0).abs() < 0.01);
    let _ = pointer_up(&mut engine, horizontal.track.right() - 4.0, cy);
}

#[test]
fn drag_root_page_scrollbar_vertical_and_horizontal() {
    let html = r##"<!doctype html><title>PageDrag</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#tall{width:1600px;height:1600px;background:#ffffff}
</style><body><div id="tall"></div></body>"##
        .to_string();
    let server = serve_html(html);
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let vertical = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .expect("page vertical scrollbar");
    let (vx, vy) = rect_center(vertical.thumb);
    let _ = pointer_down(&mut engine, vx, vy);
    let events = pointer_move(&mut engine, vx, vy + 100.0);
    assert!(last_frame(&events).is_some());
    let scroll = engine.scroll();
    let max = engine.layout().content_size();
    let vp = engine.layout().viewport();
    let max_y = max.height - vp.height;
    let travel = vertical.track.height - vertical.thumb.height;
    let expected = (100.0 / travel) * max_y;
    assert!(
        (scroll.y - expected).abs() < 0.5,
        "scroll {scroll:?} expected {expected}"
    );
    assert_eq!(scroll.x, 0.0);
    let _ = pointer_up(&mut engine, vx, vy + 100.0);

    let horizontal = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Horizontal,
    )
    .expect("page horizontal scrollbar");
    let (hx, hy) = rect_center(horizontal.thumb);
    let _ = pointer_down(&mut engine, hx, hy);
    let events = pointer_move(&mut engine, hx + 100.0, hy);
    assert!(last_frame(&events).is_some());
    assert!(engine.scroll().x > 0.0);
    let _ = pointer_up(&mut engine, hx + 100.0, hy);
}

#[test]
fn child_frame_scrollbars_paint_and_drag() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}iframe{display:block;width:220px;height:160px;border:0}</style>\
             <iframe name=\"child\" src=\"/child\"></iframe>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #scroller{width:180px;height:100px;overflow:auto;background:#fff}#content{height:400px}\
             #tall{height:900px}</style>\
             <div id=\"scroller\"><div id=\"content\"></div></div><div id=\"tall\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let load = engine.navigate(server.url("/page"), None);
    let frame = last_frame(&load).expect("load frame");
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let doc = engine.frame_document(child_id).unwrap();
    let scroller = doc.dom.get_element_by_id("scroller").unwrap();
    let inner = find_geometry(
        &doc.layout,
        doc.scroll,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("child inner scrollbar");
    // Child frame is at the viewport origin, so child-local coordinates match
    // root viewport logical coordinates.
    let (gx, gy) = rect_center(inner.thumb);
    let px = pixel(&frame, gx as u32, gy as u32);
    assert_ne!(px, [255, 255, 255, 255], "child inner scrollbar painted");

    let _ = pointer_down(&mut engine, gx, gy);
    let events = pointer_move(&mut engine, gx, gy + 20.0);
    assert!(last_frame(&events).is_some());
    let doc = engine.frame_document(child_id).unwrap();
    let offset = doc
        .inner_scroll
        .get(&scroller)
        .copied()
        .unwrap_or(Point::ZERO);
    assert!(offset.y > 0.0, "child inner offset {offset:?}");
    let _ = pointer_up(&mut engine, gx, gy + 20.0);

    // Child page scrollbar: fixed to the child viewport (220x160).
    let doc = engine.frame_document(child_id).unwrap();
    let page_scrollbar = find_geometry(
        &doc.layout,
        doc.scroll,
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .expect("child page scrollbar");
    let (px_x, px_y) = rect_center(page_scrollbar.thumb);
    let _ = pointer_down(&mut engine, px_x, px_y);
    let events = pointer_move(&mut engine, px_x, px_y + 30.0);
    assert!(last_frame(&events).is_some());
    let doc = engine.frame_document(child_id).unwrap();
    assert!(doc.scroll.y > 0.0, "child page scroll {:?}", doc.scroll);
    let _ = pointer_up(&mut engine, px_x, px_y + 30.0);
}

#[cfg(feature = "js-engine")]
#[test]
fn scrollbar_drags_dispatch_scroll_events() {
    use browser_storage::JsMode;

    let html = r##"<!doctype html><title>ScrollbarEvents</title><style>
html,body{margin:0;padding:0;background:#ffffff}
#scroller{width:200px;height:150px;overflow:auto;background:#ffffff}
#content{height:600px}
#tall{height:1500px}
</style><body>
<div id="scroller"><div id="content"></div></div>
<div id="tall"></div>
<p id="out">none</p>
<script type="module">
const out = document.getElementById('out');
const scroller = document.getElementById('scroller');
let inner = 0, page = 0, doc = 0;
function render() {
  out.textContent = 'inner:' + inner + ':' + Math.round(scroller.scrollTop) +
    '|page:' + page + '|doc:' + doc + '|y:' + Math.round(scrollY);
}
scroller.addEventListener('scroll', function () { inner++; render(); });
window.addEventListener('scroll', function (e) {
  if (e.target !== document) return;
  page++;
  render();
});
document.addEventListener('scroll', function (e) {
  if (e.target !== document) return;
  doc++;
  render();
});
</script>
</body>"##
        .to_string();
    let server = serve_html(html);
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    config.javascript.max_execution_ms = 200;
    let mut engine = make_engine(config);
    let _ = engine.navigate(server.url("/page"), None);
    let out = engine.dom().get_element_by_id("out").unwrap();
    assert_eq!(engine.dom().text_content(out), "none");

    let scroller = engine.dom().get_element_by_id("scroller").unwrap();
    let inner = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("inner scrollbar");
    let (gx, gy) = rect_center(inner.thumb);
    let _ = pointer_down(&mut engine, gx, gy);
    let events = pointer_move(&mut engine, gx, gy + 30.0);
    assert!(last_frame(&events).is_some());
    let text = engine.dom().text_content(out);
    assert!(
        text.contains("inner:1:") && !text.contains("inner:0"),
        "inner scroll event missing: {text}"
    );

    let page = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .expect("page scrollbar");
    let (px, py) = rect_center(page.thumb);
    let _ = pointer_down(&mut engine, px, py);
    let events = pointer_move(&mut engine, px, py + 80.0);
    assert!(last_frame(&events).is_some());
    let text = engine.dom().text_content(out);
    assert!(
        text.contains("page:1") && text.contains("doc:1"),
        "page scroll events missing: {text}"
    );
    assert!(engine.scroll().y > 0.0);
    let _ = pointer_up(&mut engine, px, py + 80.0);
}

#[test]
fn scrollbar_snapshot_fast_path_for_plain_page() {
    let server = serve_html(
        "<!doctype html><style>html,body{margin:0}</style><body><p>plain page</p></body>"
            .to_string(),
    );
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    assert!(
        !engine.layout().has_scroll_snapshot(),
        "plain fitting page needs no scrollbar snapshot walk"
    );
    let snapshot = engine.layout().scrollbar_snapshot(engine.scroll());
    assert!(snapshot.scrollbars.is_empty());
    assert!(snapshot.frames.is_empty());
    let events = pointer_move(&mut engine, 10.0, 10.0);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, browser_common::EngineToUi::FrameReady { .. }))
    );
}

#[test]
fn scrollbar_hits_cache_refreshes_after_inner_and_page_scroll() {
    let server = serve_html(inner_scroll_html());
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();

    // Inner scrollbar drag: build the hit cache at the initial thumb position.
    let inner = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("inner scrollbar");
    let (gx, gy) = rect_center(inner.thumb);
    let _ = pointer_down(&mut engine, gx, gy);
    let events = pointer_move(&mut engine, gx, gy + 30.0);
    assert!(last_frame(&events).is_some());
    let first_offset = engine.inner_scroll(scroller);
    assert!(first_offset.y > 0.0);
    let _ = pointer_up(&mut engine, gx, gy + 30.0);

    // Fresh thumb center after the inner scroll changed must still be a drag
    // target (a stale cache would see the old thumb and page the track).
    let moved = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .unwrap();
    assert!(moved.thumb.y > inner.thumb.y + 10.0);
    let (nx, ny) = rect_center(moved.thumb);
    assert!(
        !inner.thumb.contains(Point::new(nx, ny)),
        "test setup: new thumb center must leave the old thumb"
    );
    let down = pointer_down(&mut engine, nx, ny);
    assert!(
        last_frame(&down).is_none(),
        "new thumb center must start a drag, not a track click: {down:?}"
    );
    let events = pointer_move(&mut engine, nx, ny + 10.0);
    assert!(last_frame(&events).is_some());
    let second_offset = engine.inner_scroll(scroller);
    let delta = second_offset.y - first_offset.y;
    assert!(
        (delta - 40.0).abs() < 1.5,
        "inner drag delta {delta} should be thumb-relative, not a 150px track page"
    );
    let _ = pointer_up(&mut engine, nx, ny + 10.0);

    // Scroll the page far enough that the root thumb center leaves its old
    // rect; the cached hit geometry must refresh for the new page scroll.
    let page = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .expect("page scrollbar");
    let _ = pointer_move(&mut engine, 900.0, 700.0);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 600.0,
    });
    assert!(last_frame(&scrolled).is_some());
    assert!(engine.scroll().y > 500.0);
    let page_after = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Page,
        ScrollbarAxis::Vertical,
    )
    .unwrap();
    assert!(page_after.thumb.y > page.thumb.y + 100.0);
    let (px, py) = rect_center(page_after.thumb);
    assert!(
        !page.thumb.contains(Point::new(px, py)),
        "test setup: new page thumb center must leave the old thumb"
    );
    let down = pointer_down(&mut engine, px, py);
    assert!(
        last_frame(&down).is_none(),
        "new page thumb center must start a drag, not page the track: {down:?}"
    );
    let before_drag = engine.scroll().y;
    let events = pointer_move(&mut engine, px, py + 10.0);
    assert!(last_frame(&events).is_some());
    let page_delta = engine.scroll().y - before_drag;
    assert!(
        page_delta > 0.0 && page_delta < 100.0,
        "page drag delta {page_delta} should be thumb-relative, not a 728px page jump"
    );
    let _ = pointer_up(&mut engine, px, py + 10.0);
}

#[test]
fn scrollbar_hits_cache_refreshes_for_child_frame_scrolls() {
    let server = TestServer::start(|request| match request.path() {
        "/page" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #spacer{height:80px}iframe{display:block;width:220px;height:160px;border:0}\
             #tall{height:1200px}</style>\
             <div id=\"spacer\"></div><iframe name=\"child\" src=\"/child\"></iframe>\
             <div id=\"tall\"></div>",
        ),
        "/child" => TestResponse::html(
            "<!doctype html><style>html,body{margin:0;padding:0;background:#fff}\
             #scroller{width:180px;height:100px;overflow:auto;background:#fff}\
             #content{height:400px}#tall{height:900px}</style>\
             <div id=\"scroller\"><div id=\"content\"></div></div><div id=\"tall\"></div>",
        ),
        _ => TestResponse::not_found(),
    });
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let child_id = engine
        .frames()
        .document_order()
        .into_iter()
        .find(|id| engine.frame_document(*id).unwrap().name == "child")
        .expect("child frame");
    let scroller = engine
        .frame_document(child_id)
        .unwrap()
        .dom
        .get_element_by_id("scroller")
        .unwrap();
    let owner = engine.frame_document(child_id).unwrap().owner_node.unwrap();

    let child_inner_thumb = |engine: &browser_engine::PageEngine| -> Rect {
        let doc = engine.frame_document(child_id).expect("child doc");
        let geometry = find_geometry(
            &doc.layout,
            doc.scroll,
            ScrollbarOwner::Container(scroller),
            ScrollbarAxis::Vertical,
        )
        .expect("child inner scrollbar");
        let frame_rect = engine
            .layout()
            .frame_content_rect(owner)
            .expect("frame rect");
        let zoom = engine.zoom();
        let page_scroll = engine.scroll();
        Rect::new(
            (frame_rect.x + geometry.thumb.x - page_scroll.x) * zoom,
            (frame_rect.y + geometry.thumb.y - page_scroll.y) * zoom,
            geometry.thumb.width * zoom,
            geometry.thumb.height * zoom,
        )
    };
    let child_inner_offset = |engine: &browser_engine::PageEngine| -> f32 {
        engine
            .frame_document(child_id)
            .and_then(|doc| doc.inner_scroll.get(&scroller).copied())
            .map_or(0.0, |point| point.y)
    };

    // 1. Drag the child inner thumb; this populates the hit cache.
    let thumb = child_inner_thumb(&engine);
    let (tx, ty) = rect_center(thumb);
    let _ = pointer_down(&mut engine, tx, ty);
    let events = pointer_move(&mut engine, tx, ty + 30.0);
    assert!(last_frame(&events).is_some());
    let offset_first = child_inner_offset(&engine);
    assert!(offset_first > 0.0);
    let _ = pointer_up(&mut engine, tx, ty + 30.0);

    // 2. Child inner scroll changed: the fresh thumb center must drag.
    let moved_thumb = child_inner_thumb(&engine);
    assert!(moved_thumb.y > thumb.y + 10.0);
    let (mx, my) = rect_center(moved_thumb);
    let down = pointer_down(&mut engine, mx, my);
    assert!(
        last_frame(&down).is_none(),
        "child thumb must start a drag after inner scroll: {down:?}"
    );
    let events = pointer_move(&mut engine, mx, my + 10.0);
    assert!(last_frame(&events).is_some());
    let offset_second = child_inner_offset(&engine);
    let delta = offset_second - offset_first;
    assert!(
        (delta - 40.0).abs() < 1.5,
        "child inner drag delta {delta} should be thumb-relative"
    );
    let _ = pointer_up(&mut engine, mx, my + 10.0);

    // 3. Root page scroll moves the child frame up; cached child hits must be
    // remapped into the new root coordinates.
    let _ = pointer_move(&mut engine, 200.0, 500.0);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 60.0,
    });
    assert!(last_frame(&scrolled).is_some());
    assert!(engine.scroll().y > 0.0);
    let moved_again = child_inner_thumb(&engine);
    assert!(
        moved_again.y < moved_thumb.y - 30.0,
        "child frame moved up with root page scroll"
    );
    let (nx, ny) = rect_center(moved_again);
    let down = pointer_down(&mut engine, nx, ny);
    assert!(
        last_frame(&down).is_none(),
        "child thumb after root scroll must drag: {down:?}"
    );
    let events = pointer_move(&mut engine, nx, ny + 10.0);
    assert!(last_frame(&events).is_some());
    assert!(child_inner_offset(&engine) > offset_second);
    let _ = pointer_up(&mut engine, nx, ny + 10.0);
}

#[test]
fn inner_scrollbar_drag_preserves_unaffected_tiles() {
    let html = r##"<!doctype html><title>InnerDragTiles</title><style>
html,body{margin:0;padding:0;background:#fff}
#spacer{height:220px}
#scroller{width:160px;height:90px;overflow:auto;background:#fff}
#content{height:600px;background:#eef3f8}
#tall{height:1600px;background:#fff}
</style><body><div id="spacer"></div>
<div id="scroller"><div id="content"></div></div><div id="tall"></div></body>"##
        .to_string();
    let server = serve_html(html);
    let mut engine = make_engine(Config::default());
    let _ = engine.navigate(server.url("/page"), None);
    let scroller = engine.dom().get_element_by_id("scroller").unwrap();

    let _ = pointer_move(&mut engine, 900.0, 600.0);
    let _ = engine.tick(1_000);
    let scrolled = engine.handle_command(UiToEngine::Scroll {
        tab_id: tab(),
        delta_x: 0.0,
        delta_y: 200.0,
    });
    assert!(last_frame(&scrolled).is_some());
    let before = engine.scroll_tile_stats();
    assert!(
        before.tile_frames > 0,
        "page scroll should use the tile cache: {before:?}"
    );

    let geometry = find_geometry(
        engine.layout(),
        engine.scroll(),
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("inner scrollbar");
    let (gx, gy) = rect_center(geometry.thumb);
    let _ = pointer_down(&mut engine, gx, gy);
    let events = pointer_move(&mut engine, gx, gy + 30.0);
    let frame = last_frame(&events).expect("inner drag frame");
    assert!(engine.inner_scroll(scroller).y > 0.0);
    let reference = full_render(&engine);
    assert_eq!(
        frame.pixels, reference.pixels,
        "inner scrollbar drag frame must match full render"
    );
    let after = engine.scroll_tile_stats();
    assert_eq!(after.fallback_frames, before.fallback_frames);
    assert_eq!(after.tile_frames, before.tile_frames + 1);
    assert!(
        after.tile_hits > before.tile_hits,
        "unaffected tiles must stay cached after inner drag: before {before:?} after {after:?}"
    );
    let rendered = after.tiles_rendered - before.tiles_rendered;
    assert!(
        (1..=3).contains(&rendered),
        "inner drag should only re-render the scroller tiles, got {rendered}"
    );
    let _ = pointer_up(&mut engine, gx, gy + 30.0);
}

fn full_render(engine: &browser_engine::PageEngine) -> browser_common::RenderedFrame {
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
