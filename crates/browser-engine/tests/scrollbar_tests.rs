#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{Modifiers, MouseButton, Point, Rect, TabId, UiToEngine};
use browser_gfx::ScrollbarAxis;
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
