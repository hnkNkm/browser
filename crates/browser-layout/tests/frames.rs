#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{ImageId, NodeId, Point, Rect, Size};
use browser_css::{Origin, StyleTree, build_document_stylesheets, compute_styles};
use browser_dom::DomTree;
use browser_gfx::{DisplayItem, TextEngine};
use browser_html::parse_document;
use browser_layout::{ImageResolver, LayoutContext, LayoutTree, NoImages};

fn layout_dom(
    dom: &DomTree,
    css: &str,
    w: f32,
    h: f32,
    zoom: f32,
    images: &dyn ImageResolver,
) -> (StyleTree, LayoutTree) {
    let media = browser_css::MediaContext {
        viewport_width: w / zoom,
        viewport_height: h / zoom,
        prefers_dark: false,
        prefers_reduced_motion: false,
    };
    let sheets = build_document_stylesheets(dom, &[(css.to_string(), Origin::Author)], "", &media);
    let styles = compute_styles(dom, &sheets, &media);
    let mut text = TextEngine::new();
    let ctx = LayoutContext {
        viewport: Size::new(w, h),
        zoom,
        media,
    };
    let layout = LayoutTree::layout(dom, &styles, &ctx, &mut text, images);
    (styles, layout)
}

fn add(dom: &mut DomTree, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let id = dom.create_element(tag);
    for (name, value) in attrs {
        dom.set_attribute(id, name, value);
    }
    dom.append_child(parent, id);
    id
}

fn manual_doc(
    css: &str,
    w: f32,
    h: f32,
    zoom: f32,
    build: impl FnOnce(&mut DomTree) -> Vec<NodeId>,
) -> (DomTree, StyleTree, LayoutTree, Vec<NodeId>) {
    let mut dom = DomTree::new();
    let nodes = build(&mut dom);
    let (styles, layout) = layout_dom(&dom, css, w, h, zoom, &NoImages);
    (dom, styles, layout, nodes)
}

fn frame_rects_for_cols(cols: &str, w: f32, h: f32) -> Vec<Rect> {
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", w, h, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("cols", cols), ("frameborder", "0")],
        );
        let mut nodes = vec![html, fs];
        for _ in 0..cols.split(',').count() {
            nodes.push(add(dom, fs, "frame", &[("frameborder", "0")]));
        }
        nodes
    });
    nodes[2..]
        .iter()
        .filter_map(|&n| layout.frame_content_rect(n))
        .collect()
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

#[test]
fn frameset_cols_px_percent_star_and_single_axis() {
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 300.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("cols", "100, 50%, *"), ("frameborder", "0")],
        );
        let a = add(dom, fs, "frame", &[("frameborder", "0")]);
        let b = add(dom, fs, "frame", &[("frameborder", "0")]);
        let c = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a, b, c]
    });
    let fs = layout.node_rect(nodes[1]).unwrap();
    rect_approx(fs, 0.0, 0.0, 400.0, 300.0);
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        100.0,
        300.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        100.0,
        0.0,
        200.0,
        300.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[4]).unwrap(),
        300.0,
        0.0,
        100.0,
        300.0,
    );

    // Only `rows`: single full-width column.
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 300.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("rows", "100, *"), ("frameborder", "0")],
        );
        let a = add(dom, fs, "frame", &[("frameborder", "0")]);
        let b = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a, b]
    });
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        400.0,
        100.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        0.0,
        100.0,
        400.0,
        200.0,
    );

    // Neither rows nor cols: one 100% cell.
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 300.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(dom, html, "frameset", &[("frameborder", "0")]);
        let a = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a]
    });
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        400.0,
        300.0,
    );
}

#[test]
fn frameset_bare_numeric_tracks_match_chrome_percent_like_sizing() {
    // Chrome parses bare numbers as absolute lengths, then redistributes
    // leftover space proportionally over fixed tracks, so `18,82` fills as
    // 18% / 82% (the actual abehiroshi frameset markup).
    let rects = frame_rects_for_cols("18,82", 1280.0, 800.0);
    assert_eq!(rects.len(), 2);
    rect_approx(rects[0], 0.0, 0.0, 230.4, 800.0);
    rect_approx(rects[1], 230.4, 0.0, 1049.6, 800.0);

    let rects = frame_rects_for_cols("18,82", 1000.0, 500.0);
    rect_approx(rects[0], 0.0, 0.0, 180.0, 500.0);
    rect_approx(rects[1], 180.0, 0.0, 820.0, 500.0);

    // Explicit percentages behave the same as the bare legacy form.
    let rects = frame_rects_for_cols("18%,82%", 1280.0, 800.0);
    rect_approx(rects[0], 0.0, 0.0, 230.4, 800.0);
    rect_approx(rects[1], 230.4, 0.0, 1049.6, 800.0);

    // Mixed lists match Chrome: bare/px-prefixed numbers are fixed 100px,
    // `50%` is 50% of available, and `*` takes the remainder.
    for cols in ["100, 50%, *", "100px, 50%, *"] {
        let rects = frame_rects_for_cols(cols, 1280.0, 800.0);
        assert_eq!(rects.len(), 3, "cols={cols}");
        rect_approx(rects[0], 0.0, 0.0, 100.0, 800.0);
        rect_approx(rects[1], 100.0, 0.0, 640.0, 800.0);
        rect_approx(rects[2], 740.0, 0.0, 540.0, 800.0);
    }

    // Percentage tracks absorb leftover space proportionally (25%+25% => 50/50).
    let rects = frame_rects_for_cols("25%, 25%", 1280.0, 800.0);
    rect_approx(rects[0], 0.0, 0.0, 640.0, 800.0);
    rect_approx(rects[1], 640.0, 0.0, 640.0, 800.0);
}

#[test]
fn frameset_2d_grid_row_major_weighted_star_and_extra_ignored() {
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 300.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[
                ("rows", "50%, *"),
                ("cols", "100, 2*"),
                ("frameborder", "0"),
            ],
        );
        let a = add(dom, fs, "frame", &[("frameborder", "0")]);
        let b = add(dom, fs, "frame", &[("frameborder", "0")]);
        let c = add(dom, fs, "frame", &[("frameborder", "0")]);
        let d = add(dom, fs, "frame", &[("frameborder", "0")]);
        let extra = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a, b, c, d, extra]
    });
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        100.0,
        150.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        100.0,
        0.0,
        300.0,
        150.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[4]).unwrap(),
        0.0,
        150.0,
        100.0,
        150.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[5]).unwrap(),
        100.0,
        150.0,
        300.0,
        150.0,
    );
    assert!(
        layout.frame_content_rect(nodes[6]).is_none(),
        "children beyond the grid cells must be ignored"
    );

    // Weighted stars and invalid/empty tracks default to weight 1.
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 100.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("cols", "1*, 3*"), ("frameborder", "0")],
        );
        let a = add(dom, fs, "frame", &[("frameborder", "0")]);
        let b = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a, b]
    });
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        100.0,
        100.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        100.0,
        0.0,
        300.0,
        100.0,
    );

    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 300.0, 100.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("cols", "bogus, , *"), ("frameborder", "0")],
        );
        let a = add(dom, fs, "frame", &[("frameborder", "0")]);
        let b = add(dom, fs, "frame", &[("frameborder", "0")]);
        let c = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a, b, c]
    });
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        100.0,
        100.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        100.0,
        0.0,
        100.0,
        100.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[4]).unwrap(),
        200.0,
        0.0,
        100.0,
        100.0,
    );
}

#[test]
fn frameset_borders_spacing_and_frame_frameborder() {
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 200.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("cols", "50%, 50%"), ("framespacing", "2")],
        );
        let a = add(dom, fs, "frame", &[]);
        let b = add(dom, fs, "frame", &[("frameborder", "0")]);
        vec![html, fs, a, b]
    });
    // Default border 1 + framespacing 2 = 3px between the two columns.
    let cell_w = (400.0 - 3.0) / 2.0;
    let a = layout.frame_content_rect(nodes[2]).unwrap();
    // Default frame border is 1px inset on each side.
    rect_approx(a, 1.0, 1.0, cell_w - 2.0, 198.0);
    let b = layout.frame_content_rect(nodes[3]).unwrap();
    rect_approx(b, cell_w + 3.0, 0.0, cell_w, 200.0);

    // frameset frameborder=0 removes both spacing and default frame border.
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 200.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let fs = add(
            dom,
            html,
            "frameset",
            &[("cols", "50%, 50%"), ("frameborder", "0")],
        );
        let a = add(dom, fs, "frame", &[]);
        let b = add(dom, fs, "frame", &[]);
        vec![html, fs, a, b]
    });
    rect_approx(
        layout.frame_content_rect(nodes[2]).unwrap(),
        0.0,
        0.0,
        200.0,
        200.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        200.0,
        0.0,
        200.0,
        200.0,
    );
}

#[test]
fn parsed_frameset_document_fills_viewport_and_sizes_frames() {
    let dom = parse_document(
        "<!DOCTYPE html><html><head><title>frames</title></head><frameset cols=\"18,82\"><frame src=\"menu.htm\" name=\"left\"><frame src=\"top.htm\" name=\"right\"></frameset></html>",
    );
    let (_, layout) = layout_dom(&dom, "html { margin: 0; }", 1000.0, 500.0, 1.0, &NoImages);
    let html = dom
        .children(NodeId::ROOT)
        .into_iter()
        .find(|&n| dom.tag_name(n) == Some("html"))
        .unwrap();
    let frameset = dom
        .element_children(html)
        .into_iter()
        .find(|&n| dom.tag_name(n) == Some("frameset"))
        .unwrap();
    rect_approx(layout.node_rect(frameset).unwrap(), 0.0, 0.0, 1000.0, 500.0);
    let frames = dom.element_children(frameset);
    assert_eq!(frames.len(), 2);
    // Default frameset border 1px between columns + default 1px frame border.
    let left_cell = (1000.0 - 1.0) * 0.18;
    let right_cell = (1000.0 - 1.0) * 0.82;
    rect_approx(
        layout.frame_content_rect(frames[0]).unwrap(),
        1.0,
        1.0,
        left_cell - 2.0,
        498.0,
    );
    rect_approx(
        layout.frame_content_rect(frames[1]).unwrap(),
        left_cell + 2.0,
        1.0,
        right_cell - 2.0,
        498.0,
    );
    assert_eq!(
        layout.node_content_rect(frames[0]),
        layout.frame_content_rect(frames[0])
    );
    assert_eq!(
        layout.hit_test(Point::new(10.0, 10.0), Point::ZERO),
        Some(frames[0])
    );
    assert_eq!(
        layout.hit_test(Point::new(500.0, 10.0), Point::ZERO),
        Some(frames[1])
    );
}

#[test]
fn nested_frameset_recurses_within_its_cell() {
    let (_, _, layout, nodes) = manual_doc("html { margin: 0; }", 400.0, 300.0, 1.0, |dom| {
        let html = add(dom, NodeId::ROOT, "html", &[]);
        let outer = add(
            dom,
            html,
            "frameset",
            &[("cols", "50%, 50%"), ("frameborder", "0")],
        );
        let inner = add(
            dom,
            outer,
            "frameset",
            &[("rows", "30%, 70%"), ("frameborder", "0")],
        );
        let left_top = add(dom, inner, "frame", &[("frameborder", "0")]);
        let left_bottom = add(dom, inner, "frame", &[("frameborder", "0")]);
        let right = add(dom, outer, "frame", &[("frameborder", "0")]);
        vec![html, outer, inner, left_top, left_bottom, right]
    });
    rect_approx(layout.node_rect(nodes[2]).unwrap(), 0.0, 0.0, 200.0, 300.0);
    rect_approx(
        layout.frame_content_rect(nodes[3]).unwrap(),
        0.0,
        0.0,
        200.0,
        90.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[4]).unwrap(),
        0.0,
        90.0,
        200.0,
        210.0,
    );
    rect_approx(
        layout.frame_content_rect(nodes[5]).unwrap(),
        200.0,
        0.0,
        200.0,
        300.0,
    );
}

#[test]
fn iframe_default_size_leaf_fallback_excluded_and_draw_frame_emitted() {
    let dom = parse_document(
        "<!DOCTYPE html><html><body><iframe id=\"f\" src=\"child.htm\">fallback text</iframe></body></html>",
    );
    let (styles, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; } iframe { border: 0; }",
        800.0,
        600.0,
        1.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    let rect = layout.node_rect(frame).unwrap();
    rect_approx(rect, 0.0, 0.0, 300.0, 150.0);
    let content = layout.frame_content_rect(frame).unwrap();
    rect_approx(content, 0.0, 0.0, 300.0, 150.0);
    assert!(
        layout.text_fragments().is_empty(),
        "iframe fallback text must not be laid out"
    );
    let fallback_text = dom
        .element_children(frame)
        .into_iter()
        .next()
        .or_else(|| dom.children(frame).into_iter().next());
    if let Some(text_node) = fallback_text {
        assert!(layout.node_rect(text_node).is_none());
    }
    assert_eq!(
        layout.hit_test(Point::new(10.0, 10.0), Point::ZERO),
        Some(frame)
    );
    let dl = layout.build_display_list(&dom, &styles, None);
    let mut found = false;
    for item in dl.items() {
        if let DisplayItem::DrawFrame { node, content_rect } = item
            && *node == frame
        {
            found = true;
            rect_approx(*content_rect, 0.0, 0.0, 300.0, 150.0);
        }
    }
    assert!(found, "iframe must emit DisplayItem::DrawFrame");

    // CSS width/height sizing still applies.
    let dom = parse_document(
        "<!DOCTYPE html><html><body><iframe id=\"f\" style=\"width: 120px; height: 80px; border: 0\"></iframe></body></html>",
    );
    let (_, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    rect_approx(
        layout.frame_content_rect(frame).unwrap(),
        0.0,
        0.0,
        120.0,
        80.0,
    );

    // HTML width/height presentational hints apply to iframe sizing.
    let dom = parse_document(
        "<!DOCTYPE html><html><body><iframe id=\"f\" width=\"200\" height=\"100\" style=\"border: 0\"></iframe></body></html>",
    );
    let (_, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    rect_approx(
        layout.frame_content_rect(frame).unwrap(),
        0.0,
        0.0,
        200.0,
        100.0,
    );
}

#[test]
fn frame_local_point_inverts_zoom_scroll_transform_clip_and_sticky() {
    let dom = parse_document(
        "<!DOCTYPE html><html><body style=\"margin:0\"><iframe id=\"f\" style=\"position:absolute;left:20px;top:30px;width:100px;height:80px;border:0\"></iframe></body></html>",
    );
    let (_, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        2.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    let local = layout
        .frame_local_point(frame, Point::new(50.0, 56.0), Point::new(5.0, 7.0))
        .unwrap();
    approx(local.x, 10.0);
    approx(local.y, 5.0);

    // Ancestor CSS transform is inverted.
    let dom = parse_document(
        "<!DOCTYPE html><html><body style=\"margin:0\"><div style=\"transform: translate(10px, 20px)\"><iframe id=\"f\" style=\"display:block;width:100px;height:80px;border:0\"></iframe></div></body></html>",
    );
    let (_, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    let local = layout
        .frame_local_point(frame, Point::new(15.0, 25.0), Point::ZERO)
        .unwrap();
    approx(local.x, 5.0);
    approx(local.y, 5.0);

    // Ancestor overflow clip rejects points outside the clip.
    let dom = parse_document(
        "<!DOCTYPE html><html><body style=\"margin:0\"><div style=\"width:50px;height:50px;overflow:hidden\"><iframe id=\"f\" style=\"display:block;width:100px;height:100px;border:0\"></iframe></div></body></html>",
    );
    let (_, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    assert!(
        layout
            .frame_local_point(frame, Point::new(60.0, 10.0), Point::ZERO)
            .is_none()
    );
    let local = layout
        .frame_local_point(frame, Point::new(10.0, 10.0), Point::ZERO)
        .unwrap();
    approx(local.x, 10.0);
    approx(local.y, 10.0);

    // Sticky translation is applied before mapping into frame-local coords.
    let dom = parse_document(
        "<!DOCTYPE html><html><body style=\"margin:0;height:1000px\"><iframe id=\"f\" style=\"position:sticky;top:0;display:block;width:100px;height:80px;border:0;margin-top:100px\"></iframe></body></html>",
    );
    let (_, layout) = layout_dom(
        &dom,
        "html, body { margin: 0; padding: 0; }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let frame = dom.get_element_by_id("f").unwrap();
    let local = layout
        .frame_local_point(frame, Point::new(10.0, 10.0), Point::new(0.0, 150.0))
        .unwrap();
    approx(local.x, 10.0);
    approx(local.y, 10.0);
}

struct BgResolver;

impl ImageResolver for BgResolver {
    fn image(&self, _node: NodeId) -> Option<(ImageId, Size)> {
        None
    }

    fn background_image(
        &self,
        _node: NodeId,
        url: &str,
        _base: Option<&str>,
    ) -> Option<(ImageId, Size)> {
        (url == "bg.png").then_some((ImageId(9), Size::new(10.0, 10.0)))
    }
}

#[test]
fn body_background_propagates_to_canvas_when_html_is_transparent() {
    let dom = parse_document(
        "<!DOCTYPE html><html><body id=\"b\"><div style=\"height:40px\"></div></body></html>",
    );
    let (styles, layout) = layout_dom(
        &dom,
        "html { margin: 0; } body { margin: 0; height: 40px; background-color: rgb(255, 0, 0); }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let dl = layout.build_display_list(&dom, &styles, None);
    let reds: Vec<Rect> = dl
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::FillRect { rect, color, .. }
                if *color == browser_common::Color::rgb(255, 0, 0) =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        reds.len(),
        1,
        "body background must be painted once on the canvas"
    );
    rect_approx(reds[0], 0.0, 0.0, 400.0, 300.0);

    // Background image on body propagates with the canvas size.
    let dom = parse_document(
        "<!DOCTYPE html><html><body id=\"b\"><div style=\"height:40px\"></div></body></html>",
    );
    let (styles, layout) = layout_dom(
        &dom,
        "html { margin: 0; } body { margin: 0; height: 40px; background-image: url(bg.png); background-repeat: no-repeat; background-size: 400px 300px; }",
        400.0,
        300.0,
        1.0,
        &BgResolver,
    );
    let dl = layout.build_display_list(&dom, &styles, None);
    let draws: Vec<Rect> = dl
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::DrawImage { dest, image_id, .. } if *image_id == ImageId(9) => Some(*dest),
            _ => None,
        })
        .collect();
    assert_eq!(draws.len(), 1);
    rect_approx(draws[0], 0.0, 0.0, 400.0, 300.0);

    // The legacy `<body background=...>` presentational hint also propagates.
    let dom = parse_document(
        "<!DOCTYPE html><html><body background=\"bg.png\" style=\"margin:0;height:40px;background-size:400px 300px;background-repeat:no-repeat\"></body></html>",
    );
    let (styles, layout) = layout_dom(&dom, "html { margin: 0; }", 400.0, 300.0, 1.0, &BgResolver);
    let dl = layout.build_display_list(&dom, &styles, None);
    let draws: Vec<Rect> = dl
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::DrawImage { dest, image_id, .. } if *image_id == ImageId(9) => Some(*dest),
            _ => None,
        })
        .collect();
    assert_eq!(draws.len(), 1);
    rect_approx(draws[0], 0.0, 0.0, 400.0, 300.0);

    // An opaque html background suppresses body propagation.
    let dom = parse_document(
        "<!DOCTYPE html><html><body id=\"b\"><div style=\"height:40px\"></div></body></html>",
    );
    let (styles, layout) = layout_dom(
        &dom,
        "html { margin: 0; background-color: rgb(0, 0, 255); } body { margin: 0; height: 40px; background-color: rgb(255, 0, 0); }",
        400.0,
        300.0,
        1.0,
        &NoImages,
    );
    let dl = layout.build_display_list(&dom, &styles, None);
    let reds: Vec<Rect> = dl
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::FillRect { rect, color, .. }
                if *color == browser_common::Color::rgb(255, 0, 0) =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(reds.len(), 1);
    rect_approx(reds[0], 0.0, 0.0, 400.0, 40.0);
}

#[test]
fn frame_content_matrix_resolves_sticky_and_fixed_ancestors() {
    use browser_layout::VisualViewport;

    // Sticky header containing a frame: pinned at top while scrolling.
    let (_, _, layout, nodes) = manual_doc(
        "html,body{margin:0} #h{position:sticky;top:0;height:100px} \
         iframe{display:block;width:100px;height:50px;border:0} #tall{height:500px}",
        200.0,
        100.0,
        1.0,
        |dom| {
            let html = add(dom, NodeId::ROOT, "html", &[]);
            let body = add(dom, html, "body", &[]);
            let h = add(dom, body, "div", &[("id", "h")]);
            let frame = add(dom, h, "iframe", &[]);
            let tall = add(dom, body, "div", &[("id", "tall")]);
            vec![html, body, h, frame, tall]
        },
    );
    let sticky = nodes[2];
    let frame = nodes[3];
    let at_zero = layout
        .frame_content_matrix(frame, VisualViewport::root(Point::ZERO))
        .expect("frame matrix at scroll 0");
    let origin = at_zero.transform_point(Point::new(0.0, 0.0));
    assert!(origin.x.abs() < 0.01 && origin.y.abs() < 0.01, "{origin:?}");
    let scrolled = layout
        .frame_content_matrix(frame, VisualViewport::root(Point::new(0.0, 100.0)))
        .expect("sticky ancestor frame matrix");
    let origin = scrolled.transform_point(Point::new(0.0, 0.0));
    assert!(
        (origin.x).abs() < 0.01 && (origin.y - 100.0).abs() < 0.01,
        "sticky header translation must map the frame: {origin:?}"
    );
    let bounds = layout
        .node_visual_bounds(sticky, VisualViewport::root(Point::new(0.0, 100.0)))
        .expect("sticky visual bounds");
    assert!((bounds.y - 100.0).abs() < 0.01, "{bounds:?}");

    // Fixed header: viewport-anchored at content y = scroll + top.
    let (_, _, layout, nodes) = manual_doc(
        "html,body{margin:0} #f{position:fixed;left:10px;top:20px;width:100px;height:50px} \
         iframe{display:block;width:100px;height:50px;border:0}",
        200.0,
        100.0,
        1.0,
        |dom| {
            let html = add(dom, NodeId::ROOT, "html", &[]);
            let body = add(dom, html, "body", &[]);
            let f = add(dom, body, "div", &[("id", "f")]);
            let frame = add(dom, f, "iframe", &[]);
            vec![html, body, f, frame]
        },
    );
    let frame = nodes[3];
    let matrix = layout
        .frame_content_matrix(frame, VisualViewport::root(Point::new(0.0, 80.0)))
        .expect("fixed ancestor frame matrix");
    let origin = matrix.transform_point(Point::new(0.0, 0.0));
    assert!(
        (origin.x - 10.0).abs() < 0.01 && (origin.y - 100.0).abs() < 0.01,
        "fixed translation must include viewport scroll: {origin:?}"
    );

    // Framed layouts use the frame's own viewport scroll state for sticky and
    // fixed offsets (matching the rasterizer's PushViewport scope).
    let (_, _, layout, nodes) = manual_doc(
        "html,body{margin:0} #h{position:sticky;top:0;height:40px} \
         iframe{display:block;width:100px;height:50px;border:0} #tall{height:400px}",
        200.0,
        100.0,
        1.0,
        |dom| {
            let html = add(dom, NodeId::ROOT, "html", &[]);
            let body = add(dom, html, "body", &[]);
            let h = add(dom, body, "div", &[("id", "h")]);
            let frame = add(dom, h, "iframe", &[]);
            let tall = add(dom, body, "div", &[("id", "tall")]);
            vec![html, body, h, frame, tall]
        },
    );
    let frame = nodes[3];
    let matrix = layout
        .frame_content_matrix(frame, VisualViewport::frame(Point::new(0.0, 30.0)))
        .expect("framed sticky frame matrix");
    let origin = matrix.transform_point(Point::new(0.0, 0.0));
    assert!(
        (origin.y - 30.0).abs() < 0.01,
        "framed sticky offset uses frame viewport scroll: {origin:?}"
    );
}

#[test]
fn visual_bounds_resolve_rotated_escaping_absolute_in_scrolled_clip() {
    use browser_layout::VisualViewport;

    let (_, _, mut layout, nodes) = manual_doc(
        "html,body{margin:0} \
         #wrap{position:relative;width:280px;height:180px;transform:rotate(10deg) skewX(5deg)} \
         #scroller{width:200px;height:100px;overflow:auto} \
         #inner{height:400px} \
         #esc{position:absolute;left:30px;top:20px;width:40px;height:30px}",
        320.0,
        240.0,
        1.0,
        |dom| {
            let html = add(dom, NodeId::ROOT, "html", &[]);
            let body = add(dom, html, "body", &[]);
            let wrap = add(dom, body, "div", &[("id", "wrap")]);
            let scroller = add(dom, wrap, "div", &[("id", "scroller")]);
            let inner = add(dom, scroller, "div", &[("id", "inner")]);
            let esc = add(dom, scroller, "div", &[("id", "esc")]);
            vec![html, body, wrap, scroller, inner, esc]
        },
    );
    let wrap = nodes[2];
    let scroller = nodes[3];
    let esc = nodes[5];
    layout.set_inner_scroll_offset(scroller, Point::new(0.0, 60.0));
    assert!((layout.inner_scroll(scroller).y - 60.0).abs() < 0.01);

    let viewport = VisualViewport::root(Point::ZERO);
    let wrap_matrix = layout
        .node_visual_matrix(wrap, viewport)
        .expect("wrap transform matrix");
    let esc_rect = layout.node_rect(esc).expect("esc rect");
    let expected = wrap_matrix.transform_rect(esc_rect);
    let actual = layout
        .node_visual_bounds(esc, viewport)
        .expect("escaped absolute in rotated scrolled clip must resolve");
    assert!(
        (actual.x - expected.x).abs() < 0.01
            && (actual.y - expected.y).abs() < 0.01
            && (actual.width - expected.width).abs() < 0.01
            && (actual.height - expected.height).abs() < 0.01,
        "expected {expected:?}, got {actual:?}"
    );
}
