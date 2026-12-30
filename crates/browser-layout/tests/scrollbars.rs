#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{Point, Rect, Size};
use browser_css::{Origin, StyleTree, build_document_stylesheets, compute_styles};
use browser_dom::DomTree;
use browser_gfx::{
    DisplayItem, SCROLLBAR_MIN_THUMB, SCROLLBAR_THICKNESS, ScrollbarAxis, TextEngine,
};
use browser_html::parse_document;
use browser_layout::{
    LayoutContext, LayoutTree, NoImages, ScrollbarGeometry, ScrollbarOwner, ScrollbarSnapshot,
};

struct Fixture {
    dom: DomTree,
    styles: StyleTree,
    layout: LayoutTree,
}

fn make_full(html: &str, css: &str, w: f32, h: f32, zoom: f32) -> Fixture {
    let dom = parse_document(html);
    let media = browser_css::MediaContext {
        viewport_width: w / zoom,
        viewport_height: h / zoom,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let sheets = build_document_stylesheets(&dom, &[(css.to_string(), Origin::Author)], "", &media);
    let styles = compute_styles(&dom, &sheets, &media);
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(w, h),
        zoom,
        media,
    };
    let layout = LayoutTree::layout(&dom, &styles, &ctx, &mut text, &NoImages);
    Fixture {
        dom,
        styles,
        layout,
    }
}

fn make(html: &str, css: &str, w: f32, h: f32) -> Fixture {
    make_full(html, css, w, h, 1.0)
}

fn html_doc(body: &str, css: &str, w: f32, h: f32) -> Fixture {
    let html = format!("<!DOCTYPE html><html><body id=\"page\">{body}</body></html>");
    let full_css = format!("html, body {{ margin: 0; padding: 0; }} {css}");
    make(&html, &full_css, w, h)
}

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() < 0.6, "expected {b}, got {a}");
}

fn rect_approx(r: Rect, x: f32, y: f32, w: f32, h: f32) {
    approx(r.x, x);
    approx(r.y, y);
    approx(r.width, w);
    approx(r.height, h);
}

fn find_geometry(
    snapshot: &ScrollbarSnapshot,
    owner: ScrollbarOwner,
    axis: ScrollbarAxis,
) -> Option<&ScrollbarGeometry> {
    snapshot
        .scrollbars
        .iter()
        .find(|geometry| geometry.owner == owner && geometry.axis == axis)
}

#[test]
fn inner_vertical_thumb_geometry_scales_with_scroll() {
    let f = html_doc(
        r#"<div id="s"><div id="c"></div></div>"#,
        r#"
        #s { width: 200px; height: 100px; overflow: auto; }
        #c { height: 400px; }
        "#,
        600.0,
        400.0,
    );
    let scroller = f.dom.get_element_by_id("s").unwrap();
    let snapshot = f.layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("vertical inner scrollbar");
    // Track sits on the right edge of the padding box, full height (no
    // horizontal overflow).
    rect_approx(
        vertical.track,
        200.0 - SCROLLBAR_THICKNESS,
        0.0,
        SCROLLBAR_THICKNESS,
        100.0,
    );
    // port 100, content 400 -> thumb = 100 * (100 / 400) = 25px.
    approx(vertical.port, 100.0);
    approx(vertical.max_scroll, 300.0);
    approx(vertical.thumb.height, 25.0);
    approx(vertical.thumb.y, 0.0);

    let mut layout = f.layout;
    layout.set_inner_scroll_offset(scroller, Point::new(0.0, 150.0));
    let snapshot = layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("vertical inner scrollbar");
    approx(vertical.scroll, 150.0);
    approx(vertical.thumb.y, 37.5);

    layout.set_inner_scroll_offset(scroller, Point::new(0.0, 300.0));
    let snapshot = layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("vertical inner scrollbar");
    approx(vertical.thumb.y, 75.0);
}

#[test]
fn thumb_length_clamps_to_minimum_and_overflow_scroll_shows_when_fitting() {
    let f = html_doc(
        r#"<div id="tiny"><div style="height:10000px"></div></div>
           <div id="always"><div style="height:10px"></div></div>"#,
        r#"
        #tiny { width: 120px; height: 100px; overflow: auto; }
        #always { width: 120px; height: 100px; overflow: scroll; }
        "#,
        600.0,
        400.0,
    );
    let tiny = f.dom.get_element_by_id("tiny").unwrap();
    let always = f.dom.get_element_by_id("always").unwrap();
    let snapshot = f.layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(tiny),
        ScrollbarAxis::Vertical,
    )
    .expect("tiny scrollbar");
    approx(vertical.thumb.height, SCROLLBAR_MIN_THUMB);

    let always_vertical = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(always),
        ScrollbarAxis::Vertical,
    )
    .expect("overflow: scroll scrollbar");
    approx(always_vertical.max_scroll, 0.0);
    approx(always_vertical.thumb.height, always_vertical.track.height);
    approx(always_vertical.thumb.y, always_vertical.track.y);
}

#[test]
fn auto_hides_when_content_fits() {
    let f = html_doc(
        r#"<div id="fit"><div style="height:20px"></div></div>"#,
        r#"#fit { width: 100px; height: 50px; overflow: auto; }"#,
        400.0,
        300.0,
    );
    let fit = f.dom.get_element_by_id("fit").unwrap();
    let snapshot = f.layout.scrollbar_snapshot(Point::ZERO);
    assert!(
        find_geometry(
            &snapshot,
            ScrollbarOwner::Container(fit),
            ScrollbarAxis::Vertical
        )
        .is_none(),
        "overflow:auto must hide scrollbars when content fits"
    );
}

#[test]
fn horizontal_and_vertical_tracks_trim_corner_and_track_scroll() {
    let f = html_doc(
        r#"<div id="s"><div id="c"></div></div>"#,
        r#"
        #s { width: 200px; height: 100px; overflow: auto; }
        #c { width: 500px; height: 400px; }
        "#,
        600.0,
        400.0,
    );
    let scroller = f.dom.get_element_by_id("s").unwrap();
    let mut layout = f.layout;
    let snapshot = layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .expect("vertical");
    let horizontal = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Horizontal,
    )
    .expect("horizontal");
    // Corner is trimmed from both tracks.
    rect_approx(
        vertical.track,
        200.0 - SCROLLBAR_THICKNESS,
        0.0,
        SCROLLBAR_THICKNESS,
        100.0 - SCROLLBAR_THICKNESS,
    );
    rect_approx(
        horizontal.track,
        0.0,
        100.0 - SCROLLBAR_THICKNESS,
        200.0 - SCROLLBAR_THICKNESS,
        SCROLLBAR_THICKNESS,
    );
    approx(vertical.max_scroll, 300.0);
    approx(horizontal.max_scroll, 300.0);
    let horizontal_track_width = 200.0 - SCROLLBAR_THICKNESS;
    let horizontal_thumb_width = horizontal_track_width * (200.0 / 500.0);
    approx(horizontal.thumb.width, horizontal_thumb_width);

    layout.set_inner_scroll_offset(scroller, Point::new(150.0, 0.0));
    let snapshot = layout.scrollbar_snapshot(Point::ZERO);
    let horizontal = find_geometry(
        &snapshot,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Horizontal,
    )
    .expect("horizontal");
    approx(horizontal.scroll, 150.0);
    approx(
        horizontal.thumb.x,
        (150.0 / 300.0) * (horizontal_track_width - horizontal_thumb_width),
    );
}

#[test]
fn root_page_scrollbars_are_viewport_fixed_and_hidden_when_fitting() {
    let tall = html_doc(
        r#"<div id="tall"></div>"#,
        r#"#tall { width: 500px; height: 1000px; }"#,
        300.0,
        200.0,
    );
    let snapshot = tall.layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(&snapshot, ScrollbarOwner::Page, ScrollbarAxis::Vertical)
        .expect("page vertical scrollbar");
    let horizontal = find_geometry(&snapshot, ScrollbarOwner::Page, ScrollbarAxis::Horizontal)
        .expect("page horizontal scrollbar");
    rect_approx(
        vertical.track,
        300.0 - SCROLLBAR_THICKNESS,
        0.0,
        SCROLLBAR_THICKNESS,
        200.0 - SCROLLBAR_THICKNESS,
    );
    rect_approx(
        horizontal.track,
        0.0,
        200.0 - SCROLLBAR_THICKNESS,
        300.0 - SCROLLBAR_THICKNESS,
        SCROLLBAR_THICKNESS,
    );
    approx(vertical.max_scroll, 800.0);
    approx(horizontal.max_scroll, 200.0);
    approx(vertical.thumb.height, (200.0 / 1000.0) * 192.0);

    let scrolled = tall.layout.scrollbar_snapshot(Point::new(100.0, 400.0));
    let vertical_scrolled =
        find_geometry(&scrolled, ScrollbarOwner::Page, ScrollbarAxis::Vertical).unwrap();
    let horizontal_scrolled =
        find_geometry(&scrolled, ScrollbarOwner::Page, ScrollbarAxis::Horizontal).unwrap();
    // Tracks stay pinned to the viewport while the thumb moves.
    rect_approx(
        vertical_scrolled.track,
        vertical.track.x,
        0.0,
        vertical.track.width,
        vertical.track.height,
    );
    rect_approx(
        horizontal_scrolled.track,
        0.0,
        horizontal.track.y,
        horizontal.track.width,
        horizontal.track.height,
    );
    assert!(vertical_scrolled.thumb.y > vertical.thumb.y);
    assert!(horizontal_scrolled.thumb.x > horizontal.thumb.x);
    approx(
        vertical_scrolled.thumb.y,
        (400.0 / 800.0) * (vertical.track.height - vertical.thumb.height),
    );

    let fits = html_doc(
        r#"<div style="width:100px;height:50px"></div>"#,
        "",
        300.0,
        200.0,
    );
    let snapshot = fits.layout.scrollbar_snapshot(Point::ZERO);
    assert!(
        snapshot
            .scrollbars
            .iter()
            .all(|geometry| geometry.owner != ScrollbarOwner::Page),
        "page scrollbars must be hidden when content fits"
    );
}

#[test]
fn inner_scrollbar_moves_with_page_scroll_while_page_scrollbar_stays_fixed() {
    let f = html_doc(
        r#"<div id="top"></div><div id="s"><div style="height:600px"></div></div><div id="tail"></div>"#,
        r#"
        #top { height: 80px; }
        #s { width: 200px; height: 100px; overflow: auto; }
        #tail { height: 1200px; }
        "#,
        400.0,
        300.0,
    );
    let scroller = f.dom.get_element_by_id("s").unwrap();
    let before = f.layout.scrollbar_snapshot(Point::ZERO);
    let after = f.layout.scrollbar_snapshot(Point::new(0.0, 100.0));
    let inner_before = find_geometry(
        &before,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .unwrap();
    let inner_after = find_geometry(
        &after,
        ScrollbarOwner::Container(scroller),
        ScrollbarAxis::Vertical,
    )
    .unwrap();
    approx(inner_before.track.y, 80.0);
    approx(inner_after.track.y, -20.0);
    let page_before =
        find_geometry(&before, ScrollbarOwner::Page, ScrollbarAxis::Vertical).unwrap();
    let page_after = find_geometry(&after, ScrollbarOwner::Page, ScrollbarAxis::Vertical).unwrap();
    approx(page_before.track.y, 0.0);
    approx(page_after.track.y, 0.0);
    approx(page_before.track.x, page_after.track.x);
}

#[test]
fn zoom_scales_scrollbar_geometry_in_logical_pixels() {
    let html = r#"<!DOCTYPE html><html><body style="margin:0"><div style="height:1000px"></div></body></html>"#;
    let f = make_full(
        html,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        2.0,
    );
    let snapshot = f.layout.scrollbar_snapshot(Point::ZERO);
    let vertical = find_geometry(&snapshot, ScrollbarOwner::Page, ScrollbarAxis::Vertical)
        .expect("page vertical scrollbar");
    rect_approx(
        vertical.track,
        400.0 - SCROLLBAR_THICKNESS * 2.0,
        0.0,
        SCROLLBAR_THICKNESS * 2.0,
        300.0,
    );
    // Layout viewport is 200x150 CSS px; content 1000 CSS px -> max 850.
    approx(vertical.max_scroll, 850.0);
    approx(vertical.port, 150.0);
    // Thumb metrics are computed in CSS pixels (150px track, 150px port,
    // 850px max) and then scaled by zoom 2: 150 * (150 / 1000) = 22.5 CSS px.
    approx(vertical.thumb.height, 45.0);
}

#[test]
fn display_list_emits_inner_and_viewport_scrollbars() {
    let f = html_doc(
        r#"<div id="s"><div style="height:600px"></div></div><div id="tall"></div>"#,
        r#"
        #s { width: 200px; height: 100px; overflow: auto; }
        #tall { height: 1200px; }
        "#,
        400.0,
        300.0,
    );
    let scroller = f.dom.get_element_by_id("s").unwrap();
    let list = f.layout.build_display_list(&f.dom, &f.styles, None);
    let inner: Vec<_> = list
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::Scrollbar {
                axis: ScrollbarAxis::Vertical,
                track,
                port,
                max_scroll,
                scroll,
            } => Some((*track, *port, *max_scroll, *scroll)),
            _ => None,
        })
        .collect();
    assert_eq!(inner.len(), 1, "one vertical inner scrollbar");
    let (track, port, max_scroll, scroll) = inner[0];
    rect_approx(
        track,
        200.0 - SCROLLBAR_THICKNESS,
        0.0,
        SCROLLBAR_THICKNESS,
        100.0,
    );
    approx(port, 100.0);
    approx(max_scroll, 500.0);
    approx(scroll, 0.0);

    let page_scrollbars = list
        .items()
        .iter()
        .filter(|item| matches!(item, DisplayItem::ViewportScrollbar { .. }))
        .count();
    assert_eq!(page_scrollbars, 1, "root page vertical scrollbar");

    let fit = html_doc(
        r#"<div id="s"><div style="height:20px"></div></div>"#,
        r#"#s { width: 100px; height: 50px; overflow: auto; }"#,
        400.0,
        300.0,
    );
    let fit_list = fit.layout.build_display_list(&fit.dom, &fit.styles, None);
    assert!(
        fit_list.items().iter().all(|item| !matches!(
            item,
            DisplayItem::Scrollbar { .. } | DisplayItem::ViewportScrollbar { .. }
        )),
        "content that fits must not emit scrollbar items"
    );
    let _ = scroller;
}
