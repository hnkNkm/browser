#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{BorderRadii, Color, NodeId, Point, Rect, Size};
use browser_gfx::{DisplayItem, DisplayList, Rasterizer, StickyInsets};

fn pixel(frame: &browser_common::RenderedFrame, x: u32, y: u32) -> [u8; 4] {
    assert!(frame.is_valid(), "frame buffer length mismatch");
    let idx = ((y * frame.width + x) * 4) as usize;
    [
        frame.pixels[idx],
        frame.pixels[idx + 1],
        frame.pixels[idx + 2],
        frame.pixels[idx + 3],
    ]
}

fn fill(rect: Rect, color: Color) -> DisplayItem {
    DisplayItem::FillRect {
        rect,
        color,
        border_radius: BorderRadii::ZERO,
    }
}

#[test]
fn draw_frame_is_a_rasterizer_no_op() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawFrame {
        node: NodeId(3),
        content_rect: Rect::new(2.0, 2.0, 8.0, 8.0),
    });
    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(12.0, 12.0), Point::ZERO, 1.0, Color::WHITE);
    for y in 0..12 {
        for x in 0..12 {
            assert_eq!(pixel(&frame, x, y), [255, 255, 255, 255]);
        }
    }
}

#[test]
fn push_viewport_translates_and_nested_clips_intersect() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(10.0, 10.0, 50.0, 50.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(DisplayItem::PushViewport {
        viewport: Size::new(50.0, 50.0),
        scroll: Point::new(5.0, 10.0),
    });
    list.push(DisplayItem::PushTransform {
        matrix: browser_common::Affine2D::translate(10.0, 10.0),
    });
    list.push(fill(Rect::new(0.0, 0.0, 20.0, 20.0), Color::rgb(255, 0, 0)));
    list.push(DisplayItem::PopTransform);
    list.push(DisplayItem::PopViewport);
    list.push(DisplayItem::PopClip);

    let mut raster = Rasterizer::new();
    let frame = raster.render(
        &list,
        Size::new(100.0, 100.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    // Child (0,0) lands at (10-5, 10-10) = (5,0); clipped to x >= 10, y >= 10.
    assert_eq!(pixel(&frame, 12, 12), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 24, 19), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 8, 12), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 12, 8), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 30, 15), [255, 255, 255, 255]);

    // Nested viewport scrolls compose in their local coordinate systems.
    let mut nested = DisplayList::new();
    nested.push(DisplayItem::PushViewport {
        viewport: Size::new(80.0, 80.0),
        scroll: Point::new(5.0, 0.0),
    });
    nested.push(DisplayItem::PushTransform {
        matrix: browser_common::Affine2D::translate(20.0, 10.0),
    });
    nested.push(DisplayItem::PushViewport {
        viewport: Size::new(40.0, 40.0),
        scroll: Point::new(3.0, 2.0),
    });
    nested.push(fill(Rect::new(0.0, 0.0, 10.0, 10.0), Color::rgb(0, 0, 255)));
    nested.push(DisplayItem::PopViewport);
    nested.push(DisplayItem::PopTransform);
    nested.push(DisplayItem::PopViewport);
    let frame = raster.render(
        &nested,
        Size::new(100.0, 100.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    // (20 - 5 - 3, 10 - 2) = (12, 8), size 10x10.
    assert_eq!(pixel(&frame, 15, 10), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 10, 10), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 23, 10), [255, 255, 255, 255]);
}

#[test]
fn child_fixed_cancels_only_child_viewport_scroll() {
    let mut list = DisplayList::new();
    // Root scroll (20, 0) moves the frame content rect from x=50 to x=30.
    list.push(DisplayItem::PushClip {
        rect: Rect::new(50.0, 10.0, 50.0, 50.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(DisplayItem::PushViewport {
        viewport: Size::new(50.0, 50.0),
        scroll: Point::new(5.0, 0.0),
    });
    list.push(DisplayItem::PushTransform {
        matrix: browser_common::Affine2D::translate(50.0, 10.0),
    });
    // Normal-flow content is shifted left by the child scroll (5).
    list.push(fill(Rect::new(10.0, 10.0, 5.0, 5.0), Color::rgb(255, 0, 0)));
    list.push(DisplayItem::PushFixed);
    // Fixed content ignores the child scroll only; it still follows root scroll.
    list.push(fill(Rect::new(0.0, 0.0, 5.0, 5.0), Color::rgb(0, 255, 0)));
    list.push(DisplayItem::PopFixed);
    list.push(DisplayItem::PopTransform);
    list.push(DisplayItem::PopViewport);
    list.push(DisplayItem::PopClip);

    let mut raster = Rasterizer::new();
    let frame = raster.render(
        &list,
        Size::new(100.0, 100.0),
        Point::new(20.0, 0.0),
        1.0,
        Color::WHITE,
    );
    // Normal content: 50 + 10 - 5 - 20 = 35..40, y 20..25.
    assert_eq!(pixel(&frame, 37, 22), [255, 0, 0, 255]);
    // Fixed content: 50 + 0 - 20 = 30..35, y 10..15.
    assert_eq!(pixel(&frame, 32, 12), [0, 255, 0, 255]);
    // Not shifted by the child scroll (would be 25..30) or by canceling root
    // scroll (would be 45..50).
    assert_eq!(pixel(&frame, 27, 12), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 47, 12), [255, 255, 255, 255]);
}

#[test]
fn child_sticky_uses_child_viewport_scroll_and_size() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(50.0, 10.0, 50.0, 50.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(DisplayItem::PushViewport {
        viewport: Size::new(50.0, 50.0),
        scroll: Point::new(0.0, 30.0),
    });
    list.push(DisplayItem::PushTransform {
        matrix: browser_common::Affine2D::translate(50.0, 10.0),
    });
    list.push(DisplayItem::PushSticky {
        normal_rect: Rect::new(0.0, 20.0, 50.0, 10.0),
        containing_rect: Rect::new(0.0, 0.0, 50.0, 50.0),
        insets: StickyInsets {
            top: Some(0.0),
            right: None,
            bottom: None,
            left: None,
        },
        viewport: Size::new(50.0, 50.0),
    });
    list.push(fill(
        Rect::new(0.0, 20.0, 50.0, 10.0),
        Color::rgb(0, 0, 255),
    ));
    list.push(DisplayItem::PopSticky);
    list.push(DisplayItem::PopTransform);
    list.push(DisplayItem::PopViewport);
    list.push(DisplayItem::PopClip);

    let mut raster = Rasterizer::new();
    let frame = raster.render(
        &list,
        Size::new(100.0, 100.0),
        Point::new(20.0, 0.0),
        1.0,
        Color::WHITE,
    );
    // Child scroll 30 moves normal y=20 above the child viewport; sticky top:0
    // translates it back down by +10 so it sits at the child viewport top.
    assert_eq!(pixel(&frame, 55, 12), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 55, 8), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 55, 22), [255, 255, 255, 255]);
}

#[test]
fn static_pass_skips_child_fixed_sticky_and_matches_overlay_layer() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(DisplayItem::PushViewport {
        viewport: Size::new(100.0, 100.0),
        scroll: Point::ZERO,
    });
    list.push(fill(Rect::new(0.0, 0.0, 10.0, 10.0), Color::rgb(255, 0, 0)));
    list.push(DisplayItem::PushFixed);
    list.push(fill(
        Rect::new(20.0, 0.0, 10.0, 10.0),
        Color::rgb(0, 255, 0),
    ));
    list.push(DisplayItem::PopFixed);
    list.push(DisplayItem::PushSticky {
        normal_rect: Rect::new(40.0, 0.0, 10.0, 10.0),
        containing_rect: Rect::new(0.0, 0.0, 100.0, 100.0),
        insets: StickyInsets {
            top: Some(0.0),
            right: None,
            bottom: None,
            left: None,
        },
        viewport: Size::new(100.0, 100.0),
    });
    list.push(fill(
        Rect::new(40.0, 0.0, 10.0, 10.0),
        Color::rgb(0, 0, 255),
    ));
    list.push(DisplayItem::PopSticky);
    list.push(DisplayItem::PopViewport);
    list.push(DisplayItem::PopClip);

    let mut raster = Rasterizer::new();
    let full = raster.render(
        &list,
        Size::new(100.0, 100.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&full, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&full, 25, 5), [0, 255, 0, 255]);
    assert_eq!(pixel(&full, 45, 5), [0, 0, 255, 255]);

    let mut static_frame = raster.render_static_region_pixels(
        &list,
        (0, 0),
        (100, 100),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&static_frame, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&static_frame, 25, 5), [255, 255, 255, 255]);
    assert_eq!(pixel(&static_frame, 45, 5), [255, 255, 255, 255]);

    let bounds = raster
        .overlay_content_bounds(&list, Size::new(100.0, 100.0), Point::ZERO, 1.0)
        .unwrap();
    assert_eq!(bounds.len(), 2, "expected one bound per fixed/sticky scope");

    let layer = raster
        .render_overlay_layer(&list, Size::new(100.0, 100.0), Point::ZERO, 1.0)
        .unwrap();
    assert!(raster.composite_overlay_layer(&mut static_frame, &layer));
    for y in 0..100 {
        for x in 0..100 {
            assert_eq!(
                pixel(&static_frame, x, y),
                pixel(&full, x, y),
                "static + overlay parity mismatch at ({x}, {y})"
            );
        }
    }

    // The same parity holds when the parent viewport is scrolled.
    for scroll in [Point::ZERO, Point::new(20.0, 0.0)] {
        let full = raster.render(&list, Size::new(100.0, 100.0), scroll, 1.0, Color::WHITE);
        let mut static_frame = raster.render_static_region_pixels(
            &list,
            (0, 0),
            (100, 100),
            scroll,
            1.0,
            Color::WHITE,
        );
        let bounds = raster
            .overlay_content_bounds(&list, Size::new(100.0, 100.0), scroll, 1.0)
            .unwrap();
        assert_eq!(bounds.len(), 2);
        let layer = raster
            .render_overlay_layer(&list, Size::new(100.0, 100.0), scroll, 1.0)
            .unwrap();
        assert!(raster.composite_overlay_layer(&mut static_frame, &layer));
        for y in 0..100 {
            for x in 0..100 {
                assert_eq!(
                    pixel(&static_frame, x, y),
                    pixel(&full, x, y),
                    "scrolled static + overlay parity mismatch at ({x}, {y}) scroll={scroll:?}"
                );
            }
        }
    }
}
