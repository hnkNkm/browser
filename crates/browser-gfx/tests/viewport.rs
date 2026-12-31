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
fn translucent_overlay_layer_caches_opaque_parts_and_direct_regions_with_parity() {
    let viewport = Size::new(240.0, 180.0);
    let mut list = DisplayList::new();
    // Moving content behind the overlay.
    list.push(fill(
        Rect::new(0.0, 0.0, 240.0, 600.0),
        Color::rgb(230, 240, 250),
    ));
    for i in 0..12 {
        list.push(fill(
            Rect::new(0.0, i as f32 * 48.0, 240.0, 20.0),
            Color::rgb(40 + i * 12, 80, 160),
        ));
    }
    // Fixed header with an opaque body and translucent shadow.
    list.push(DisplayItem::PushFixed);
    list.push(DisplayItem::BoxShadow {
        rect: Rect::new(10.0, 8.0, 220.0, 36.0),
        offset: Point::new(0.0, 3.0),
        blur: 8.0,
        spread: 0.0,
        color: Color::rgba(0, 0, 0, 100),
        inset: false,
    });
    list.push(fill(
        Rect::new(10.0, 8.0, 220.0, 36.0),
        Color::rgb(40, 40, 40),
    ));
    list.push(fill(
        Rect::new(20.0, 16.0, 80.0, 12.0),
        Color::rgba(255, 255, 255, 140),
    ));
    list.push(DisplayItem::PopFixed);
    // Fixed translucent panel under an opacity group.
    list.push(DisplayItem::PushFixed);
    list.push(DisplayItem::PushOpacity { alpha: 0.7 });
    list.push(fill(
        Rect::new(150.0, 120.0, 70.0, 40.0),
        Color::rgba(200, 40, 40, 180),
    ));
    list.push(DisplayItem::PopOpacity);
    list.push(DisplayItem::PopFixed);
    // Fragmented translucent overlay content exercises the single-direct-crop
    // fallback when the decomposition exceeds its rectangle cap.
    list.push(DisplayItem::PushFixed);
    for i in 0..80u32 {
        let x = 8.0 + (i % 10) as f32 * 14.0;
        let y = 140.0 + (i / 10) as f32 * 4.0;
        list.push(fill(
            Rect::new(x, y, 6.0, 2.0),
            Color::rgba(20, 120, 60, 120),
        ));
    }
    list.push(DisplayItem::PopFixed);

    let mut raster = Rasterizer::new();
    for scroll in [Point::ZERO, Point::new(7.0, 23.0), Point::new(13.0, 61.0)] {
        let full = raster.render(&list, viewport, scroll, 1.0, Color::WHITE);
        let mut static_frame = raster.render_static_region_pixels(
            &list,
            (0, 0),
            (240, 180),
            scroll,
            1.0,
            Color::WHITE,
        );
        let layer = raster
            .render_overlay_layer(&list, viewport, scroll, 1.0)
            .expect("overlay layer");
        assert!(raster.composite_overlay_layer_with_list(
            &mut static_frame,
            &layer,
            &list,
            viewport,
            scroll,
            1.0,
        ));
        for y in 0..180 {
            for x in 0..240 {
                assert_eq!(
                    pixel(&static_frame, x, y),
                    pixel(&full, x, y),
                    "translucent overlay parity mismatch at ({x},{y}) scroll={scroll:?}"
                );
            }
        }
    }
}

#[test]
fn static_region_render_into_matches_fresh_render_with_stale_buffer() {
    let mut list = DisplayList::new();
    list.push(fill(
        Rect::new(0.0, 0.0, 160.0, 220.0),
        Color::rgb(240, 244, 250),
    ));
    list.push(DisplayItem::FillRect {
        rect: Rect::new(12.0, 20.0, 90.0, 70.0),
        color: Color::rgba(40, 120, 200, 160),
        border_radius: BorderRadii::uniform(10.0),
    });
    list.push(DisplayItem::PushSticky {
        normal_rect: Rect::new(10.0, 120.0, 80.0, 24.0),
        containing_rect: Rect::new(0.0, 0.0, 160.0, 220.0),
        insets: StickyInsets {
            top: Some(0.0),
            right: None,
            bottom: None,
            left: None,
        },
        viewport: Size::new(160.0, 120.0),
    });
    list.push(fill(
        Rect::new(10.0, 120.0, 80.0, 24.0),
        Color::rgb(200, 30, 30),
    ));
    list.push(DisplayItem::PopSticky);
    list.push(DisplayItem::PushFixed);
    list.push(fill(
        Rect::new(120.0, 96.0, 30.0, 18.0),
        Color::rgba(20, 160, 60, 200),
    ));
    list.push(DisplayItem::PopFixed);

    let mut raster = Rasterizer::new();
    let origin = (4u32, 6u32);
    let size = (150u32, 90u32);
    let scroll = Point::new(0.0, 35.0);
    let fresh = raster.render_static_region_pixels(&list, origin, size, scroll, 1.0, Color::WHITE);
    let mut stale = vec![0xAAu8; size.0 as usize * size.1 as usize * 4];
    let reused = raster.render_static_region_pixels_into(
        &list,
        origin,
        size,
        scroll,
        1.0,
        Color::WHITE,
        std::mem::take(&mut stale),
    );
    assert_eq!(reused.width, fresh.width);
    assert_eq!(reused.height, fresh.height);
    assert_eq!(reused.pixels, fresh.pixels);

    // A mismatched buffer is rejected instead of producing a corrupt frame.
    let short = vec![0u8; 16];
    let rejected = raster.render_static_region_pixels_into(
        &list,
        origin,
        size,
        scroll,
        1.0,
        Color::WHITE,
        short,
    );
    assert_eq!(rejected.width, 0);
    assert_eq!(rejected.height, 0);
}

#[test]
fn overlay_bounds_signature_ignore_offscreen_sticky_motion() {
    let mut list = DisplayList::new();
    list.push(fill(
        Rect::new(0.0, 0.0, 100.0, 1000.0),
        Color::rgb(245, 245, 245),
    ));
    list.push(DisplayItem::PushSticky {
        normal_rect: Rect::new(10.0, 500.0, 40.0, 20.0),
        containing_rect: Rect::new(0.0, 0.0, 100.0, 1000.0),
        insets: StickyInsets {
            top: Some(0.0),
            right: None,
            bottom: None,
            left: None,
        },
        viewport: Size::new(100.0, 100.0),
    });
    list.push(fill(
        Rect::new(10.0, 500.0, 40.0, 20.0),
        Color::rgb(200, 20, 20),
    ));
    list.push(DisplayItem::PopSticky);

    let mut raster = Rasterizer::new();
    let viewport = Size::new(100.0, 100.0);
    // The sticky box is below the viewport while scrolling 0..=300: its raw
    // content position moves, but it contributes no overlay pixels, so both
    // bounds and signature must stay empty/stable.
    for scroll in [Point::ZERO, Point::new(0.0, 100.0), Point::new(0.0, 300.0)] {
        let (bounds, signature) = raster
            .overlay_content_bounds_with_signature(&list, viewport, scroll, 1.0)
            .unwrap();
        assert!(
            bounds.is_empty(),
            "offscreen sticky has no bounds: {bounds:?}"
        );
        assert!(
            signature.is_empty(),
            "offscreen sticky must not churn signature: {signature:?}"
        );
    }
    // Once it enters the viewport, bounds and signature appear and the
    // scrolled overlay still matches a full render.
    let scroll = Point::new(0.0, 450.0);
    let (bounds, signature) = raster
        .overlay_content_bounds_with_signature(&list, viewport, scroll, 1.0)
        .unwrap();
    assert_eq!(bounds.len(), 1);
    assert_eq!(signature.len(), 1);
    let full = raster.render(&list, viewport, scroll, 1.0, Color::WHITE);
    let mut static_frame =
        raster.render_static_region_pixels(&list, (0, 0), (100, 100), scroll, 1.0, Color::WHITE);
    let layer = raster
        .render_overlay_layer_with_bounds(&list, viewport, scroll, 1.0, bounds)
        .unwrap();
    assert!(raster.composite_overlay_layer_with_list(
        &mut static_frame,
        &layer,
        &list,
        viewport,
        scroll,
        1.0,
    ));
    for y in 0..100 {
        for x in 0..100 {
            assert_eq!(
                pixel(&static_frame, x, y),
                pixel(&full, x, y),
                "offscreen sticky parity at ({x},{y})"
            );
        }
    }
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
