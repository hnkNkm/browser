//! Headless integration tests for the graphics layer (no display server,
//! no X11/Wayland, system fonts optional).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::field_reassign_with_default
)]

use std::io::Cursor;
use std::time::Instant;

use browser_common::{
    Affine2D, BorderRadii, Color, CornerRadii, EdgeSizes, ImageId, MemoryUsage, Point, Rect, Size,
};
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, CanvasBackend, DisplayItem, DisplayList, GfxError,
    ImageCache, ImageData, ImageSampling, MaskLayer, Rasterizer, TextDecorations, TextEngine,
    TextStyle, decode_image, decode_svg,
};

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
fn fill_rect_lands_on_expected_pixels() {
    let mut list = DisplayList::new();
    list.push(fill(Rect::new(5.0, 5.0, 10.0, 10.0), Color::rgb(255, 0, 0)));

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!((frame.width, frame.height), (20, 20));
    assert_eq!(pixel(&frame, 10, 10), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 2, 2), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 19, 19), [255, 255, 255, 255]);
}

#[test]
fn scale_factor_and_scroll_are_applied() {
    let mut list = DisplayList::new();
    list.push(fill(Rect::new(0.0, 0.0, 10.0, 10.0), Color::rgb(0, 0, 255)));

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(10.0, 10.0), Point::ZERO, 2.0, Color::WHITE);
    assert_eq!((frame.width, frame.height), (20, 20));
    assert_eq!(frame.scale_factor, 2.0);
    assert_eq!(pixel(&frame, 19, 19), [0, 0, 255, 255]);

    let scrolled = raster.render(
        &list,
        Size::new(10.0, 10.0),
        Point::new(4.0, 3.0),
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&scrolled, 2, 2), [0, 0, 255, 255]);
    assert_eq!(pixel(&scrolled, 7, 7), [255, 255, 255, 255]);
}

#[test]
fn clip_restricts_subsequent_drawing() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(fill(Rect::new(0.0, 0.0, 20.0, 20.0), Color::rgb(0, 0, 255)));
    list.push(DisplayItem::PopClip);
    list.push(fill(Rect::new(12.0, 12.0, 4.0, 4.0), Color::rgb(0, 255, 0)));

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 5, 5), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 17, 17), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 13, 13), [0, 255, 0, 255]);
}

#[test]
fn nested_clip_intersection_and_rounded_clip() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(DisplayItem::PushClip {
        rect: Rect::new(5.0, 5.0, 10.0, 10.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(fill(Rect::new(0.0, 0.0, 20.0, 20.0), Color::rgb(255, 0, 0)));
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopClip);

    let mut combined = list.clone();
    combined.push(DisplayItem::PushClip {
        rect: Rect::new(30.0, 0.0, 10.0, 10.0),
        border_radius: BorderRadii::uniform(5.0),
    });
    combined.push(fill(
        Rect::new(30.0, 0.0, 10.0, 10.0),
        Color::rgb(0, 128, 0),
    ));
    combined.push(DisplayItem::PopClip);

    let mut raster = Rasterizer::new();
    let frame = raster.render(
        &combined,
        Size::new(40.0, 20.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame, 8, 8), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 2, 2), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 19, 19), [255, 255, 255, 255]);
    // Rounded clip: corner outside the circle, centre inside.
    assert_eq!(pixel(&frame, 30, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 35, 5), [0, 128, 0, 255]);
}

#[test]
fn full_viewport_clip_does_not_restrict_drawing() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(fill(
        Rect::new(0.0, 0.0, 20.0, 20.0),
        Color::rgb(10, 20, 30),
    ));
    list.push(DisplayItem::PopClip);

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 0, 0), [10, 20, 30, 255]);
    assert_eq!(pixel(&frame, 19, 19), [10, 20, 30, 255]);
}

#[test]
fn clip_applies_to_text_and_images() {
    let mut raster = Rasterizer::new();
    let has_fonts = raster.text_engine_mut().ensure_fonts_loaded();

    // 2x2 solid red image stretched to 8x8, clipped to the left half.
    let red = decode_image(&make_png(2, 2, [255, 0, 0, 255].repeat(4))).unwrap();
    raster.insert_image(ImageId(42), red);

    let mut list = DisplayList::new();
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 10.0, 40.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(DisplayItem::DrawImage {
        dest: Rect::new(0.0, 0.0, 40.0, 10.0),
        image_id: ImageId(42),
        sampling: ImageSampling::Nearest,
    });
    if has_fonts {
        let mut style = TextStyle::default();
        style.font_size = 24.0;
        list.push(DisplayItem::DrawText {
            origin: Point::new(2.0, 32.0),
            text: "Clipped text".into(),
            style: style.into(),
        });
    }
    list.push(DisplayItem::PopClip);

    let frame = raster.render(&list, Size::new(80.0, 48.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 15, 5), [255, 255, 255, 255]);
    if has_fonts {
        let ink_inside = (0..10u32)
            .flat_map(|x| (16..40u32).map(move |y| (x, y)))
            .filter(|&(x, y)| pixel(&frame, x, y) != [255, 255, 255, 255])
            .count();
        let ink_outside = (10..80u32)
            .flat_map(|x| (16..40u32).map(move |y| (x, y)))
            .filter(|&(x, y)| pixel(&frame, x, y) != [255, 255, 255, 255])
            .count();
        assert!(ink_inside > 0, "text inside clip should be visible");
        assert_eq!(ink_outside, 0, "text outside clip must be masked");
    }
}

#[test]
fn opacity_blends_over_background() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushOpacity { alpha: 0.5 });
    list.push(fill(Rect::new(0.0, 0.0, 10.0, 10.0), Color::BLACK));
    list.push(DisplayItem::PopOpacity);

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(10.0, 10.0), Point::ZERO, 1.0, Color::WHITE);
    let p = pixel(&frame, 5, 5);
    assert_eq!(p[3], 255);
    assert!((126..=129).contains(&p[0]), "expected ~127 gray, got {p:?}");
    assert_eq!(p[0], p[1]);
    assert_eq!(p[1], p[2]);
}

#[test]
fn semi_transparent_rect_over_white_unpremultiplies_correctly() {
    let mut list = DisplayList::new();
    list.push(fill(
        Rect::new(0.0, 0.0, 10.0, 10.0),
        Color::rgba(255, 0, 0, 128),
    ));

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(10.0, 10.0), Point::ZERO, 1.0, Color::WHITE);
    let p = pixel(&frame, 5, 5);
    assert_eq!(p[0], 255, "red channel {p:?}");
    assert!((126..=129).contains(&p[1]), "green channel {p:?}");
    assert!((126..=129).contains(&p[2]), "blue channel {p:?}");
    assert_eq!(p[3], 255);

    // Transparent clear color leaves straight RGBA output.
    let transparent = raster.render(
        &list,
        Size::new(10.0, 10.0),
        Point::ZERO,
        1.0,
        Color::TRANSPARENT,
    );
    let pt = pixel(&transparent, 5, 5);
    assert!((127..=129).contains(&pt[3]), "alpha {pt:?}");
}

#[test]
fn push_transform_translates_and_pops() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushTransform {
        matrix: Affine2D::translate(5.0, 4.0),
    });
    list.push(fill(Rect::new(0.0, 0.0, 5.0, 5.0), Color::rgb(255, 0, 0)));
    list.push(DisplayItem::PopTransform);
    list.push(fill(Rect::new(0.0, 0.0, 3.0, 3.0), Color::rgb(0, 0, 255)));

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 7, 6), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 1, 1), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 15, 15), [255, 255, 255, 255]);
}

#[test]
fn rounded_rect_leaves_corners_transparent() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::FillRect {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        color: Color::rgb(255, 0, 0),
        border_radius: BorderRadii::uniform(10.0),
    });
    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 0, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 19, 19), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 10, 10), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 1), [255, 0, 0, 255]);

    // Asymmetric elliptical radii still produce a valid shape.
    let mut elliptical = DisplayList::new();
    elliptical.push(DisplayItem::FillRect {
        rect: Rect::new(0.0, 0.0, 30.0, 20.0),
        color: Color::rgb(0, 0, 255),
        border_radius: BorderRadii {
            top_left: CornerRadii::new(15.0, 10.0),
            top_right: CornerRadii::new(0.0, 0.0),
            bottom_right: CornerRadii::new(15.0, 10.0),
            bottom_left: CornerRadii::new(0.0, 0.0),
        },
    });
    let frame = raster.render(
        &elliptical,
        Size::new(30.0, 20.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame, 0, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 29, 0), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 15, 10), [0, 0, 255, 255]);
}

#[test]
fn stroke_border_paints_per_edge_colors_and_styles() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::StrokeBorder {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        widths: EdgeSizes::uniform(2.0),
        colors: BorderColors {
            top: Color::rgb(255, 0, 0),
            right: Color::rgb(0, 255, 0),
            bottom: Color::rgb(0, 0, 255),
            left: Color::rgb(0, 0, 0),
        },
        styles: BorderStyles::uniform(BorderLineStyle::Solid),
        radii: BorderRadii::ZERO,
    });

    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 10, 1), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 18), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 18, 10), [0, 255, 0, 255]);
    assert_eq!(pixel(&frame, 1, 10), [0, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 10), [255, 255, 255, 255]);

    // A None-style edge is skipped.
    let mut none_edge = DisplayList::new();
    none_edge.push(DisplayItem::StrokeBorder {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        widths: EdgeSizes::uniform(2.0),
        colors: BorderColors::uniform(Color::rgb(255, 0, 0)),
        styles: BorderStyles {
            top: BorderLineStyle::None,
            right: BorderLineStyle::Solid,
            bottom: BorderLineStyle::Dashed,
            left: BorderLineStyle::Dotted,
        },
        radii: BorderRadii::ZERO,
    });
    let frame = raster.render(
        &none_edge,
        Size::new(20.0, 20.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame, 10, 1), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 18, 10), [255, 0, 0, 255]);
    // Dashed/dotted edges still paint some pixels along their length.
    let bottom_has_ink = (0..20).any(|x| pixel(&frame, x, 18) != [255, 255, 255, 255]);
    let left_has_ink = (0..20).any(|y| pixel(&frame, 1, y) != [255, 255, 255, 255]);
    assert!(bottom_has_ink, "dashed bottom edge should paint");
    assert!(left_has_ink, "dotted left edge should paint");
}

#[test]
fn stroke_border_rounded_outer_corners() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::StrokeBorder {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        widths: EdgeSizes::uniform(4.0),
        colors: BorderColors::uniform(Color::rgb(255, 0, 0)),
        styles: BorderStyles::uniform(BorderLineStyle::Solid),
        radii: BorderRadii::uniform(10.0),
    });
    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(20.0, 20.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 0, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 10, 1), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 10, 10), [255, 255, 255, 255]);
}

#[test]
fn box_shadow_outer_and_inset_are_painted() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::BoxShadow {
        rect: Rect::new(10.0, 10.0, 10.0, 10.0),
        offset: Point::new(4.0, 4.0),
        blur: 2.0,
        spread: 1.0,
        color: Color::rgba(0, 0, 0, 128),
        inset: false,
    });
    let mut raster = Rasterizer::new();
    let frame = raster.render(&list, Size::new(30.0, 30.0), Point::ZERO, 1.0, Color::WHITE);
    let shadow_px = pixel(&frame, 22, 22);
    assert!(
        shadow_px[0] < 200 && shadow_px[0] == shadow_px[1],
        "expected translucent shadow, got {shadow_px:?}"
    );
    // Pixels outside the expanded, offset shadow stay clear.
    assert_eq!(pixel(&frame, 10, 10), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 28, 28), [255, 255, 255, 255]);

    let mut inset_list = DisplayList::new();
    inset_list.push(DisplayItem::BoxShadow {
        rect: Rect::new(5.0, 5.0, 20.0, 20.0),
        offset: Point::ZERO,
        blur: 4.0,
        spread: 0.0,
        color: Color::rgba(0, 0, 0, 128),
        inset: true,
    });
    let frame = raster.render(
        &inset_list,
        Size::new(30.0, 30.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    let edge_px = pixel(&frame, 15, 6);
    assert!(edge_px[0] < 200, "expected inset frame, got {edge_px:?}");
    assert_eq!(pixel(&frame, 15, 15), [255, 255, 255, 255]);
}

#[test]
fn rounded_box_shadow_supports_outer_and_inset_radii() {
    let mut outer_list = DisplayList::new();
    outer_list.push(DisplayItem::BoxShadowRounded {
        rect: Rect::new(10.0, 10.0, 20.0, 20.0),
        offset: Point::ZERO,
        blur: 0.0,
        spread: 0.0,
        color: Color::rgb(0, 0, 0),
        inset: false,
        border_radius: BorderRadii::uniform(10.0),
    });
    let mut raster = Rasterizer::new();
    let frame = raster.render(
        &outer_list,
        Size::new(40.0, 40.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(
        pixel(&frame, 10, 10),
        [255, 255, 255, 255],
        "rounded outer shadow must not paint the clipped corner"
    );
    assert_eq!(pixel(&frame, 20, 20), [0, 0, 0, 255]);

    let mut inset_list = DisplayList::new();
    inset_list.push(DisplayItem::BoxShadowRounded {
        rect: Rect::new(10.0, 10.0, 20.0, 20.0),
        offset: Point::ZERO,
        blur: 4.0,
        spread: 0.0,
        color: Color::rgb(0, 0, 0),
        inset: true,
        border_radius: BorderRadii::uniform(10.0),
    });
    let frame = raster.render(
        &inset_list,
        Size::new(40.0, 40.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(
        pixel(&frame, 11, 11),
        [255, 255, 255, 255],
        "rounded inset shadow must preserve the outer corner"
    );
    assert_eq!(pixel(&frame, 20, 11), [0, 0, 0, 255]);
    assert_eq!(pixel(&frame, 20, 20), [255, 255, 255, 255]);
}

#[test]
fn text_measurement_latin_and_japanese() {
    let mut engine = TextEngine::new();
    let style = TextStyle::default();
    let latin = engine.measure("Hello, browser!", &style);
    assert!(latin.width > 0.0);
    assert!(latin.height > 0.0);
    assert!(latin.ascent > 0.0);
    assert!(latin.descent > 0.0);
    assert!((latin.ascent + latin.descent - latin.height).abs() < 0.05);

    let jp = engine.measure("日本語のテキスト", &style);
    assert!(jp.width > 0.0, "CJK width must be positive");
    assert!(jp.height > 0.0);

    let paragraph = engine.measure_paragraph(
        "The quick brown fox jumps over the lazy dog",
        &style,
        Some(80.0),
    );
    assert!(paragraph.width > 0.0 && paragraph.width <= 81.0);
    assert!(paragraph.height > latin.height);
    assert!(engine.estimated_bytes() > 0);
    engine.trim_memory();
}

#[test]
fn rendered_text_and_baseline_placement() {
    let mut raster = Rasterizer::new();
    let mut style = TextStyle::default();
    style.font_size = 24.0;
    let metrics = raster.text_engine_mut().measure("Hello", &style);
    if !raster.text_engine().has_fonts() {
        // Headless CI without system fonts: measurement fallback is already
        // covered by text_measurement_latin_and_japanese.
        return;
    }
    assert!(metrics.ascent > 0.0);

    let baseline = 40.0f32;
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawText {
        origin: Point::new(5.0, baseline),
        text: "Hello".into(),
        style: style.clone().into(),
    });
    let frame = raster.render(
        &list,
        Size::new(120.0, 60.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut count = 0u32;
    for y in 0..frame.height {
        for x in 0..frame.width {
            if pixel(&frame, x, y) != [255, 255, 255, 255] {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                count += 1;
            }
        }
    }
    assert!(count > 20, "expected visible glyph pixels, got {count}");
    assert!(
        (min_x as f32) >= 3.0 && (min_x as f32) <= 8.0,
        "left edge near origin: {min_x}"
    );
    assert!(
        (min_y as f32) >= baseline - metrics.ascent - 4.0,
        "glyphs too high: min_y={min_y}, ascent={}",
        metrics.ascent
    );
    assert!(
        (max_y as f32) <= baseline + metrics.descent + 4.0,
        "glyphs too low: max_y={max_y}, baseline={baseline}, descent={}",
        metrics.descent
    );
    assert!(
        (max_y as f32) >= baseline - 2.0,
        "glyphs should reach the baseline, max_y={max_y}"
    );
    assert!((max_x as f32) <= 5.0 + metrics.width + 6.0);
    assert!(raster.stats().text_runs >= 1);
    assert!(raster.estimated_bytes() > 0);
}

#[test]
fn renders_japanese_text_when_fonts_available() {
    let mut raster = Rasterizer::new();
    if !raster.text_engine_mut().ensure_fonts_loaded() {
        return;
    }
    let mut style = TextStyle::default();
    style.font_size = 28.0;
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawText {
        origin: Point::new(4.0, 36.0),
        text: "日本語".into(),
        style: style.into(),
    });
    let frame = raster.render(
        &list,
        Size::new(140.0, 60.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    let ink = (0..frame.width)
        .flat_map(|x| (0..frame.height).map(move |y| (x, y)))
        .filter(|&(x, y)| pixel(&frame, x, y) != [255, 255, 255, 255])
        .count();
    assert!(ink > 30, "expected Japanese glyph pixels, got {ink}");

    // High-DPI rendering rasterizes glyphs at physical size and stays crisp.
    let hi_dpi = raster.render(
        &list,
        Size::new(140.0, 60.0),
        Point::ZERO,
        2.0,
        Color::WHITE,
    );
    assert_eq!((hi_dpi.width, hi_dpi.height), (280, 120));
    let hi_ink = hi_dpi
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| **p != [255, 255, 255, 255])
        .count();
    assert!(hi_ink > ink, "2x text should cover more physical pixels");
}

#[test]
fn text_decorations_are_drawn() {
    let mut raster = Rasterizer::new();
    if !raster.text_engine_mut().ensure_fonts_loaded() {
        return;
    }
    let mut style = TextStyle::default();
    style.font_size = 24.0;
    style.decoration =
        TextDecorations::UNDERLINE | TextDecorations::LINE_THROUGH | TextDecorations::OVERLINE;
    let baseline = 40.0f32;
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawText {
        origin: Point::new(5.0, baseline),
        text: "H".into(),
        style: style.into(),
    });
    let frame = raster.render(&list, Size::new(60.0, 60.0), Point::ZERO, 1.0, Color::WHITE);
    // Underline sits below the baseline.
    let below = (0..frame.width)
        .flat_map(|x| (0..frame.height).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            (y as f32) > baseline + 2.0 && pixel(&frame, x, y) != [255, 255, 255, 255]
        })
        .count();
    assert!(below > 0, "underline should paint below the baseline");
    // Overline sits above the glyph top.
    let top_ink = (0..frame.height)
        .any(|y| (0..frame.width).any(|x| pixel(&frame, x, y) != [255, 255, 255, 255]));
    assert!(top_ink);
}

fn make_png(width: u32, height: u32, pixels: Vec<u8>) -> Vec<u8> {
    let img = image::RgbaImage::from_raw(width, height, pixels).unwrap();
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

#[test]
fn decodes_png_and_renders_image() {
    let rgba = vec![
        255, 0, 0, 255, // (0,0) red
        0, 255, 0, 255, // (1,0) green
        0, 0, 255, 255, // (0,1) blue
        255, 255, 255, 255, // (1,1) white
    ];
    let png = make_png(2, 2, rgba.clone());
    let image = decode_image(&png).unwrap();
    assert_eq!((image.width, image.height), (2, 2));
    assert_eq!(image.pixels, rgba);
    assert!(image.is_valid());
    assert!(image.estimated_bytes() >= 16);

    let pixmap = image.to_pixmap().unwrap();
    assert_eq!((pixmap.width(), pixmap.height()), (2, 2));
    let px = pixmap.pixel(0, 0).unwrap();
    assert_eq!(
        [px.red(), px.green(), px.blue(), px.alpha()],
        [255, 0, 0, 255]
    );

    let mut raster = Rasterizer::new();
    raster.insert_encoded_image(ImageId(7), &png).unwrap();
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawImage {
        dest: Rect::new(0.0, 0.0, 4.0, 4.0),
        image_id: ImageId(7),
        sampling: ImageSampling::Nearest,
    });
    let frame = raster.render(&list, Size::new(4.0, 4.0), Point::ZERO, 1.0, Color::BLACK);
    assert_eq!(pixel(&frame, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 2, 0), [0, 255, 0, 255]);
    assert_eq!(pixel(&frame, 0, 2), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 2, 2), [255, 255, 255, 255]);

    // Bilinear 1x1 image is uniform when stretched.
    let one = decode_image(&make_png(1, 1, vec![10, 20, 30, 255])).unwrap();
    raster.insert_image(ImageId(8), one);
    let mut linear_list = DisplayList::new();
    linear_list.push(DisplayItem::DrawImage {
        dest: Rect::new(1.0, 1.0, 6.0, 6.0),
        image_id: ImageId(8),
        sampling: ImageSampling::Linear,
    });
    let frame = raster.render(
        &linear_list,
        Size::new(10.0, 10.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame, 4, 4), [10, 20, 30, 255]);
    assert_eq!(pixel(&frame, 0, 0), [255, 255, 255, 255]);
}

#[test]
fn image_cache_lru_and_oversized_items() {
    let img = |seed: u8| ImageData {
        width: 4,
        height: 4,
        pixels: vec![seed; 4 * 4 * 4],
    };
    let one_size = img(1).estimated_bytes();
    let budget = one_size * 2 + 16;
    let mut cache = ImageCache::new(budget);
    cache.insert(ImageId(1), img(1));
    cache.insert(ImageId(2), img(2));
    assert_eq!(cache.len(), 2);
    // Touch 1 so 2 becomes least recently used.
    assert!(cache.get(ImageId(1)).is_some());
    cache.insert(ImageId(3), img(3));
    assert_eq!(cache.len(), 2);
    assert!(cache.peek(ImageId(2)).is_none(), "id 2 should be evicted");
    assert!(cache.peek(ImageId(1)).is_some());
    assert!(cache.peek(ImageId(3)).is_some());
    assert!(cache.estimated_bytes() >= one_size);

    // Replacing an id refreshes it.
    cache.insert(ImageId(1), img(9));
    assert_eq!(cache.peek(ImageId(1)).unwrap().pixels[0], 9);
    assert!(cache.remove(ImageId(3)).is_some());
    assert_eq!(cache.len(), 1);

    // An item larger than the budget is dropped rather than evicting others.
    let mut tiny = ImageCache::new(8);
    tiny.insert(ImageId(5), img(5));
    assert!(tiny.is_empty());
    assert!(tiny.estimated_bytes() > 0);

    cache.set_budget(0);
    assert!(cache.is_empty());
    cache.clear();
    assert_eq!(cache.len(), 0);

    // Repeated lookups (e.g. DrawImage every frame) must not grow bookkeeping
    // without bound.
    let mut hot = ImageCache::new(1024 * 1024);
    hot.insert(ImageId(1), img(1));
    hot.insert(ImageId(2), img(2));
    for _ in 0..20_000 {
        assert!(hot.get(ImageId(1)).is_some());
        assert!(hot.get(ImageId(2)).is_some());
    }
    assert_eq!(hot.len(), 2);
    assert!(
        hot.estimated_bytes() < 32 * 1024,
        "recency queue should stay compact: {} bytes",
        hot.estimated_bytes()
    );
}

#[test]
fn decodes_jpeg_gif_and_webp() {
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let rgba_img = image::RgbaImage::from_raw(2, 2, rgba).unwrap();

    let mut jpeg = Vec::new();
    image::DynamicImage::ImageRgb8(image::DynamicImage::ImageRgba8(rgba_img.clone()).to_rgb8())
        .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
        .unwrap();
    let decoded_jpeg = decode_image(&jpeg).unwrap();
    assert_eq!((decoded_jpeg.width, decoded_jpeg.height), (2, 2));
    assert_eq!(decoded_jpeg.pixels.len(), 16);

    // Minimal GIF89a: 1x1 transparent/black pixel.
    const GIF_1X1: &[u8] = &[
        71, 73, 70, 56, 57, 97, 1, 0, 1, 0, 128, 0, 0, 0, 0, 0, 255, 255, 255, 33, 249, 4, 1, 0, 0,
        0, 0, 44, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 1, 68, 0, 59,
    ];
    let decoded_gif = decode_image(GIF_1X1).unwrap();
    assert_eq!((decoded_gif.width, decoded_gif.height), (1, 1));
    assert_eq!(decoded_gif.pixels.len(), 4);

    // WebP encoding support depends on the encoder; verify decoding when the
    // image crate can produce a WebP sample.
    let mut webp = Vec::new();
    if image::DynamicImage::ImageRgba8(rgba_img)
        .write_to(&mut Cursor::new(&mut webp), image::ImageFormat::WebP)
        .is_ok()
    {
        let decoded_webp = decode_image(&webp).unwrap();
        assert_eq!((decoded_webp.width, decoded_webp.height), (2, 2));
        assert_eq!(decoded_webp.pixels.len(), 16);
    }
}

#[test]
fn rejects_oversized_image_header_before_decode() {
    // Craft a valid PNG signature + IHDR declaring 20000x20000.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
                crc = (crc >> 1) ^ mask;
            }
        }
        !crc
    }
    // Start from a valid 1x1 PNG and patch the IHDR dimensions + CRC so the
    // rest of the stream stays structurally valid.
    let mut png = make_png(1, 1, vec![0, 0, 0, 255]);
    png[16..20].copy_from_slice(&20_000u32.to_be_bytes());
    png[20..24].copy_from_slice(&20_000u32.to_be_bytes());
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());

    let err = decode_image(&png).unwrap_err();
    assert!(matches!(err, GfxError::TooLarge(_)), "got {err:?}");

    // Invalid and truncated bytes return errors instead of panicking.
    assert!(decode_image(&[]).is_err());
    assert!(decode_image(b"definitely not an image").is_err());
    assert!(decode_image(&png[..12]).is_err());
    assert!(decode_image(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0]).is_err());
}

#[cfg(feature = "svg")]
#[test]
fn decodes_simple_svg() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
    let image = decode_svg(svg, None, None).unwrap();
    assert_eq!((image.width, image.height), (10, 10));
    assert_eq!(&image.pixels[0..4], &[255, 0, 0, 255]);

    let small = decode_svg(svg, Some(5), Some(5)).unwrap();
    assert_eq!((small.width, small.height), (5, 5));
    assert!(decode_svg(b"<not-svg", None, None).is_err());
    // Intrinsic size above the dimension limit needs explicit downscaling.
    let huge = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20000" height="20000"><rect width="1" height="1" fill="red"/></svg>"##;
    assert!(matches!(
        decode_svg(huge, None, None),
        Err(GfxError::TooLarge(_))
    ));
    let scaled = decode_svg(huge, Some(16), Some(16)).unwrap();
    assert_eq!((scaled.width, scaled.height), (16, 16));
}

#[test]
fn push_mask_alpha_masks_fill_and_clips_to_mask_rect() {
    let mut raster = Rasterizer::new();
    // 2x2 alpha mask: left column opaque, right column transparent.
    let mask = ImageData {
        width: 2,
        height: 2,
        pixels: vec![
            0, 0, 0, 255, 0, 0, 0, 0, //
            0, 0, 0, 255, 0, 0, 0, 0,
        ],
    };
    raster.insert_image(ImageId(9), mask);
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushMask {
        rect: Rect::new(0.0, 0.0, 4.0, 4.0),
        layers: vec![MaskLayer {
            image_id: ImageId(9),
            tiles: vec![Rect::new(0.0, 0.0, 4.0, 4.0)],
            sampling: ImageSampling::Nearest,
        }],
    });
    // Larger than the mask rect: the mask clips drawing to its rect.
    list.push(fill(Rect::new(0.0, 0.0, 8.0, 8.0), Color::rgb(255, 0, 0)));
    list.push(DisplayItem::PopMask);
    let frame = raster.render(&list, Size::new(8.0, 8.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 1, 3), [255, 0, 0, 255]);
    assert_eq!(pixel(&frame, 3, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 3, 3), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 6, 0), [255, 255, 255, 255]);

    // Empty mask tiles mask the element completely (failed/unresolved URL).
    let mut empty = DisplayList::new();
    empty.push(DisplayItem::PushMask {
        rect: Rect::new(0.0, 0.0, 4.0, 4.0),
        layers: vec![MaskLayer {
            image_id: ImageId(0),
            tiles: Vec::new(),
            sampling: ImageSampling::Nearest,
        }],
    });
    empty.push(fill(Rect::new(0.0, 0.0, 4.0, 4.0), Color::rgb(255, 0, 0)));
    empty.push(DisplayItem::PopMask);
    let frame = raster.render(&empty, Size::new(4.0, 4.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 1, 1), [255, 255, 255, 255]);
}

#[cfg(feature = "svg")]
#[test]
fn svg_text_renders_with_system_fonts() {
    let mut db = resvg::usvg::fontdb::Database::new();
    db.load_system_fonts();
    if db.is_empty() {
        // Headless CI hosts without fonts still exercise parsing; hosts with
        // fonts verify that <text> produces visible pixels.
        return;
    }
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="140" height="48"><rect width="140" height="48" fill="#ffffff"/><text x="4" y="36" font-family="sans-serif, Arial" font-size="32" fill="#000000">BLOOD</text></svg>"##;
    let image = decode_svg(svg, None, None).unwrap();
    assert_eq!((image.width, image.height), (140, 48));
    let dark = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] < 128 && p[1] < 128 && p[2] < 128 && p[3] > 200)
        .count();
    assert!(
        dark > 40,
        "SVG <text> rendered no visible glyph pixels: {dark}"
    );

    // Wordmark-like markup: no font-family, currentColor fill, and textLength.
    let wordmark = br##"<svg xmlns="http://www.w3.org/2000/svg" width="140" height="48" viewBox="0 0 1000 400"><text x="0" y="350" textLength="1000" lengthAdjust="spacingAndGlyphs" font-size="404" fill="currentColor">BLOOD</text></svg>"##;
    let image = decode_svg(wordmark, None, None).unwrap();
    let dark = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] < 128 && p[1] < 128 && p[2] < 128 && p[3] > 200)
        .count();
    assert!(
        dark > 40,
        "wordmark-style SVG <text> rendered no visible glyph pixels: {dark}"
    );

    // Engine injects the computed CSS color into the root style attribute;
    // currentColor text must resolve that color rather than defaulting black.
    let colored = br##"<svg xmlns="http://www.w3.org/2000/svg" width="140" height="48" viewBox="0 0 1000 400" style="aspect-ratio:969.97 / 347.19;color:#dc1f3a"><text x="0" y="350" textLength="1000" lengthAdjust="spacingAndGlyphs" font-size="404" fill="currentColor">BLOOD</text></svg>"##;
    let image = decode_svg(colored, None, None).unwrap();
    let red = image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 160 && p[1] < 80 && p[2] < 100 && p[3] > 200)
        .count();
    assert!(
        red > 40,
        "SVG currentColor text did not inherit root style color: {red} red pixels"
    );
}

#[cfg(feature = "svg")]
#[test]
fn svg_does_not_load_external_file_hrefs() {
    // Write a green PNG and reference it via a local path. Untrusted SVG must
    // not read host files, so the <image> is skipped and the output stays
    // fully transparent.
    let png = make_png(2, 2, [0, 255, 0, 255].repeat(4));
    let path = std::env::temp_dir().join(format!(
        "browser-gfx-svg-href-{}-{}.png",
        std::process::id(),
        line!()
    ));
    std::fs::write(&path, &png).unwrap();
    let href = path.to_string_lossy().replace('&', "&amp;");
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"><image href=\"{href}\" width=\"4\" height=\"4\"/></svg>"
    );
    let result = decode_svg(svg.as_bytes(), None, None);
    let _ = std::fs::remove_file(&path);
    let image = result.unwrap();
    assert_eq!((image.width, image.height), (4, 4));
    assert!(
        image.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
        "external SVG href must not be loaded"
    );
}

#[cfg(not(feature = "svg"))]
#[test]
fn svg_disabled_returns_unsupported() {
    let err = decode_svg(b"<svg/>", None, None).unwrap_err();
    assert!(matches!(err, GfxError::Unsupported(_)));
}

#[test]
fn render_to_png_produces_valid_signature() {
    let mut list = DisplayList::new();
    list.push(fill(Rect::new(0.0, 0.0, 4.0, 4.0), Color::rgb(12, 34, 56)));
    let mut raster = Rasterizer::new();
    let png = raster
        .render_to_png(&list, Size::new(8.0, 8.0), Point::ZERO, 1.0, Color::WHITE)
        .unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.len() > 20);

    // Empty/invalid viewport yields a rasterization error, not a panic.
    assert!(
        raster
            .render_to_png(&list, Size::ZERO, Point::ZERO, 1.0, Color::WHITE)
            .is_err()
    );
}

#[test]
fn tiles_render_correct_subregions() {
    let mut list = DisplayList::new();
    list.push(fill(Rect::new(5.0, 5.0, 5.0, 5.0), Color::rgb(255, 0, 0)));
    let mut raster = Rasterizer::new();
    let tile00 = raster.render_tile(&list, 0, 0, 8, 1.0, Point::ZERO);
    assert_eq!((tile00.width, tile00.height), (8, 8));
    assert_eq!(pixel(&tile00, 6, 6), [255, 0, 0, 255]);
    assert_eq!(pixel(&tile00, 1, 1), [255, 255, 255, 255]);

    let tile10 = raster.render_tile(&list, 1, 0, 8, 1.0, Point::ZERO);
    assert_eq!(pixel(&tile10, 0, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&tile10, 3, 5), [255, 255, 255, 255]);
    assert!(raster.stats().tiles_rendered >= 2);

    let far = raster.render_tile(&list, 100_000_000, 0, 8, 1.0, Point::ZERO);
    assert_eq!((far.width, far.height), (8, 8));
    assert_eq!(pixel(&far, 0, 0), [255, 255, 255, 255]);
}

#[test]
fn degenerate_inputs_do_not_panic() {
    let mut list = DisplayList::new();
    let nan = f32::NAN;
    let inf = f32::INFINITY;
    list.push(fill(Rect::new(nan, 0.0, 10.0, 10.0), Color::BLACK));
    list.push(fill(Rect::new(0.0, inf, 10.0, 10.0), Color::BLACK));
    list.push(fill(Rect::new(0.0, 0.0, -5.0, 10.0), Color::BLACK));
    list.push(fill(Rect::new(0.0, 0.0, 0.0, 0.0), Color::BLACK));
    list.push(DisplayItem::PushClip {
        rect: Rect::new(nan, nan, nan, nan),
        border_radius: BorderRadii::uniform(nan),
    });
    list.push(DisplayItem::PushOpacity { alpha: nan });
    list.push(DisplayItem::PushTransform {
        matrix: Affine2D::new(nan, nan, nan, nan, nan, nan),
    });
    list.push(DisplayItem::StrokeBorder {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        widths: EdgeSizes::new(nan, -1.0, inf, 0.0),
        colors: BorderColors::uniform(Color::BLACK),
        styles: BorderStyles::uniform(BorderLineStyle::Dashed),
        radii: BorderRadii::uniform(nan),
    });
    list.push(DisplayItem::BoxShadow {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        offset: Point::new(nan, inf),
        blur: nan,
        spread: inf,
        color: Color::rgba(0, 0, 0, 128),
        inset: false,
    });
    list.push(DisplayItem::DrawText {
        origin: Point::new(nan, nan),
        text: "bad origin".into(),
        style: TextStyle::default().into(),
    });
    let mut bad_style = TextStyle::default();
    bad_style.font_size = nan;
    list.push(DisplayItem::DrawText {
        origin: Point::ZERO,
        text: "bad size".into(),
        style: bad_style.into(),
    });
    list.push(DisplayItem::DrawText {
        origin: Point::new(1.0, 20.0),
        text: String::new().into(),
        style: TextStyle::default().into(),
    });
    list.push(DisplayItem::DrawImage {
        dest: Rect::new(0.0, 0.0, -1.0, 10.0),
        image_id: ImageId(999),
        sampling: ImageSampling::Linear,
    });
    list.push(DisplayItem::DrawImage {
        dest: Rect::new(0.0, 0.0, 10.0, 10.0),
        image_id: ImageId(999),
        sampling: ImageSampling::Nearest,
    });
    list.push(DisplayItem::PopTransform);
    list.push(DisplayItem::PopOpacity);
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopTransform);
    list.push(DisplayItem::PopOpacity);

    let mut raster = Rasterizer::new();
    let frame = raster.render(
        &list,
        Size::new(40.0, 40.0),
        Point::new(nan, inf),
        nan,
        Color::WHITE,
    );
    assert!(frame.is_valid());
    assert_eq!((frame.width, frame.height), (40, 40));

    // Invalid viewports / oversized frames return valid blank frames.
    let empty = raster.render(&list, Size::new(nan, 10.0), Point::ZERO, 1.0, Color::WHITE);
    assert!(empty.is_valid());
    assert_eq!((empty.width, empty.height), (0, 0));
    let huge = raster.render(
        &list,
        Size::new(100_000.0, 100_000.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert!(huge.is_valid());
    assert_eq!((huge.width, huge.height), (0, 0));
    let zero_tile = raster.render_tile(&list, 0, 0, 0, 1.0, Point::ZERO);
    assert_eq!((zero_tile.width, zero_tile.height), (0, 0));
}

#[test]
fn glyph_cache_budget_and_trim_memory() {
    let mut raster = Rasterizer::with_limits(1024 * 1024, 1);
    if !raster.text_engine_mut().ensure_fonts_loaded() {
        return;
    }
    let mut list = DisplayList::new();
    let mut style = TextStyle::default();
    style.font_size = 32.0;
    list.push(DisplayItem::DrawText {
        origin: Point::new(2.0, 40.0),
        text: "WWWWWW".into(),
        style: style.into(),
    });
    let frame = raster.render(
        &list,
        Size::new(200.0, 60.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert!(frame.is_valid());
    // Budget of 1 byte forces the glyph cache to be flushed.
    assert!(raster.glyph_cache_bytes() <= 1);
    assert!(raster.stats().glyph_cache_evictions >= 1);
    assert!(raster.estimated_bytes() > 0);

    let _ = raster.render(
        &list,
        Size::new(200.0, 60.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    raster.trim_memory();
    assert_eq!(raster.glyph_cache_bytes(), 0);
    assert_eq!(raster.stats().last_frame_bytes, 0);
}

#[test]
fn canvas_backend_trait_is_object_safe() {
    let mut backend: Box<dyn CanvasBackend> = Box::new(Rasterizer::new());
    let mut list = DisplayList::new();
    list.push(fill(Rect::new(0.0, 0.0, 4.0, 4.0), Color::rgb(1, 2, 3)));
    let frame = backend.render(&list, Size::new(4.0, 4.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 1, 1), [1, 2, 3, 255]);
    backend.trim_memory();
}

#[test]
fn offscreen_text_and_primitives_are_culled() {
    let mut raster = Rasterizer::new();
    let mut style = TextStyle::default();
    style.font_size = 20.0;
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawText {
        origin: Point::new(100_000.0, 100_000.0),
        text: "offscreen".into(),
        style: style.clone().into(),
    });
    list.push(DisplayItem::DrawText {
        origin: Point::new(-100_000.0, 10.0),
        text: "offscreen left".into(),
        style: style.clone().into(),
    });
    list.push(fill(
        Rect::new(100_000.0, 100_000.0, 10.0, 10.0),
        Color::rgb(255, 0, 0),
    ));
    list.push(DisplayItem::DrawImage {
        dest: Rect::new(100_000.0, 100_000.0, 10.0, 10.0),
        image_id: ImageId(1234),
        sampling: ImageSampling::Nearest,
    });
    list.push(fill(
        Rect::new(10.0, 10.0, 10.0, 10.0),
        Color::rgb(0, 255, 0),
    ));
    let frame = raster.render(&list, Size::new(50.0, 50.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 15, 15), [0, 255, 0, 255]);
    assert_eq!(pixel(&frame, 2, 2), [255, 255, 255, 255]);
    let stats = raster.stats();
    assert_eq!(stats.text_runs, 0, "offscreen text should be culled");
    assert_eq!(stats.images_drawn, 0, "offscreen image should be culled");
}

#[test]
fn rasterizer_initializes_fonts_lazily() {
    let mut raster = Rasterizer::new();
    assert!(!raster.text_engine().fonts_loaded());
    assert!(!raster.text_engine().has_fonts());
    assert_eq!(raster.text_engine().face_count(), 0);
    assert!(
        raster.estimated_bytes() < 64 * 1024,
        "fresh rasterizer should be small: {} bytes",
        raster.estimated_bytes()
    );

    // Drawing only primitives never touches fonts.
    let mut primitives = DisplayList::new();
    primitives.push(fill(Rect::new(0.0, 0.0, 10.0, 10.0), Color::rgb(1, 2, 3)));
    raster.render(
        &primitives,
        Size::new(20.0, 20.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert!(!raster.text_engine().fonts_loaded());

    // Empty text also never initializes fonts.
    let mut empty_text = DisplayList::new();
    empty_text.push(DisplayItem::DrawText {
        origin: Point::new(2.0, 12.0),
        text: String::new().into(),
        style: TextStyle::default().into(),
    });
    raster.render(
        &empty_text,
        Size::new(20.0, 20.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert!(!raster.text_engine().fonts_loaded());

    // Non-empty visible text initializes fonts.
    let mut style = TextStyle::default();
    style.font_size = 16.0;
    let mut text_list = DisplayList::new();
    text_list.push(DisplayItem::DrawText {
        origin: Point::new(2.0, 16.0),
        text: "Hi".into(),
        style: style.into(),
    });
    let frame = raster.render(
        &text_list,
        Size::new(40.0, 24.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert!(frame.is_valid());
    assert!(raster.text_engine().fonts_loaded());
    if raster.text_engine().has_fonts() {
        assert!(raster.text_engine().face_count() > 0);
        assert!(raster.stats().text_runs >= 1);
    }

    // trim_memory on a fresh, never-initialized engine keeps fonts lazy.
    let mut fresh = Rasterizer::new();
    fresh.trim_memory();
    assert!(!fresh.text_engine().fonts_loaded());
    assert!(!fresh.text_engine().has_fonts());
}

#[test]
fn frame_dimension_cap_accepts_16k_axis_and_enforces_pixel_limit() {
    assert_eq!(browser_gfx::MAX_FRAME_DIMENSION, 16_384);
    let list = DisplayList::new();
    let mut raster = Rasterizer::new();
    for (w, h, ok) in [
        (8192.0, 1.0, true),
        (8193.0, 1.0, true),
        (16_384.0, 1.0, true),
        (16_385.0, 1.0, false),
        (1.0, 16_384.0, true),
        (1.0, 16_385.0, false),
    ] {
        let frame = raster.render(&list, Size::new(w, h), Point::ZERO, 1.0, Color::WHITE);
        assert!(frame.is_valid(), "size {w}x{h} must produce a valid frame");
        if ok {
            assert_eq!((frame.width, frame.height), (w as u32, h as u32));
        } else {
            assert_eq!((frame.width, frame.height), (0, 0), "size {w}x{h}");
        }
    }

    // Dimensions fit but total pixels exceed the 64 MiPixel safety cap.
    let huge = raster.render(
        &list,
        Size::new(16_384.0, 16_384.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!((huge.width, huge.height), (0, 0));

    // Tiles obey both the dimension and pixel caps without allocating.
    let tile = raster.render_tile(&list, 0, 0, 8193, 1.0, Point::ZERO);
    assert_eq!((tile.width, tile.height), (0, 0));
    let tile = raster.render_tile(&list, 0, 0, 16_385, 1.0, Point::ZERO);
    assert_eq!((tile.width, tile.height), (0, 0));
}

#[test]
fn rectangular_clips_use_scissor_and_skip_offscreen_clips() {
    let mut raster = Rasterizer::new();
    let mut offscreen = DisplayList::new();
    offscreen.push(DisplayItem::PushClip {
        rect: Rect::new(1000.0, 1000.0, 20.0, 20.0),
        border_radius: BorderRadii::uniform(4.0),
    });
    offscreen.push(fill(Rect::new(0.0, 0.0, 20.0, 20.0), Color::rgb(255, 0, 0)));
    offscreen.push(DisplayItem::PopClip);
    let frame = raster.render(
        &offscreen,
        Size::new(20.0, 20.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame, 5, 5), [255, 255, 255, 255]);
    let stats = raster.stats();
    assert_eq!(stats.clip_masks_allocated, 0);
    assert_eq!(stats.clip_mask_bytes_allocated, 0);

    let mut cards = DisplayList::new();
    for i in 0..200u32 {
        let x = (i % 20) as f32 * 10.0;
        let y = (i / 20) as f32 * 10.0;
        cards.push(DisplayItem::PushClip {
            rect: Rect::new(x, y, 8.0, 8.0),
            border_radius: BorderRadii::ZERO,
        });
        cards.push(fill(Rect::new(x, y, 10.0, 10.0), Color::rgb(0, 128, 0)));
        cards.push(DisplayItem::PopClip);
    }
    let before = raster.stats();
    let frame = raster.render(
        &cards,
        Size::new(200.0, 100.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    let after = raster.stats();
    assert_eq!(after.clip_masks_allocated, before.clip_masks_allocated);
    assert_eq!(
        after.clip_mask_bytes_allocated,
        before.clip_mask_bytes_allocated
    );
    assert_eq!(pixel(&frame, 5, 5), [0, 128, 0, 255]);
    assert_eq!(pixel(&frame, 9, 5), [255, 255, 255, 255]);
}

#[test]
fn rounded_clip_is_bounded_and_handles_transform() {
    let mut raster = Rasterizer::new();
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushTransform {
        matrix: Affine2D::scale(2.0, 2.0),
    });
    list.push(DisplayItem::PushClip {
        rect: Rect::new(5.0, 5.0, 10.0, 10.0),
        border_radius: BorderRadii::uniform(5.0),
    });
    list.push(fill(Rect::new(0.0, 0.0, 40.0, 40.0), Color::rgb(0, 0, 255)));
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopTransform);

    let frame = raster.render(&list, Size::new(80.0, 80.0), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(pixel(&frame, 20, 20), [0, 0, 255, 255]);
    assert_eq!(pixel(&frame, 8, 20), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 11, 11), [255, 255, 255, 255]);
    let stats = raster.stats();
    assert_eq!(stats.clip_masks_allocated, 1);
    // Transformed clip bbox is 20x20, not the 80x80 viewport.
    assert_eq!(stats.clip_mask_bytes_allocated, 20 * 20);
}

#[test]
fn nested_rounded_clips_with_opacity_blend_inside_clip() {
    let mut raster = Rasterizer::new();
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushOpacity { alpha: 0.5 });
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 30.0, 30.0),
        border_radius: BorderRadii::uniform(8.0),
    });
    list.push(DisplayItem::PushClip {
        rect: Rect::new(0.0, 0.0, 10.0, 30.0),
        border_radius: BorderRadii::ZERO,
    });
    list.push(fill(Rect::new(0.0, 0.0, 40.0, 40.0), Color::BLACK));
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::PopOpacity);

    let frame = raster.render(&list, Size::new(40.0, 40.0), Point::ZERO, 1.0, Color::WHITE);
    let inside = pixel(&frame, 5, 15);
    assert!((126..=129).contains(&inside[0]), "inside {inside:?}");
    assert_eq!(inside[0], inside[1]);
    assert_eq!(inside[1], inside[2]);
    assert_eq!(pixel(&frame, 1, 1), [255, 255, 255, 255]);
    assert_eq!(pixel(&frame, 15, 15), [255, 255, 255, 255]);
    let stats = raster.stats();
    assert_eq!(stats.clip_masks_allocated, 1);
    assert_eq!(stats.clip_mask_bytes_allocated, 30 * 30);
}

#[test]
fn text_shaping_cache_reuses_runs_across_frames() {
    let mut raster = Rasterizer::new();
    if !raster.text_engine_mut().ensure_fonts_loaded() {
        return;
    }
    let mut style = TextStyle::default();
    style.font_size = 20.0;
    let mut list = DisplayList::new();
    list.push(DisplayItem::DrawText {
        origin: Point::new(4.0, 30.0),
        text: "Cache this shaped run".into(),
        style: style.clone().into(),
    });
    let viewport = Size::new(300.0, 48.0);
    let frame1 = raster.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
    let stats1 = raster.stats();
    assert_eq!(stats1.text_shapes, 1);
    assert_eq!(stats1.text_shape_cache_hits, 0);

    let frame2 = raster.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
    let stats2 = raster.stats();
    assert_eq!(stats2.text_shapes, 1, "second frame must reuse shaped runs");
    assert_eq!(stats2.text_shape_cache_hits, 1);
    assert_eq!(frame1.pixels, frame2.pixels);

    style.font_size = 28.0;
    let mut changed = DisplayList::new();
    changed.push(DisplayItem::DrawText {
        origin: Point::new(4.0, 34.0),
        text: "Cache this shaped run".into(),
        style: style.clone().into(),
    });
    let frame3 = raster.render(&changed, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert_ne!(frame3.pixels, frame2.pixels);
    let stats3 = raster.stats();
    assert_eq!(stats3.text_shapes, 2);
    assert_eq!(stats3.text_shape_cache_hits, 1);

    // Changing scale still rasterizes glyphs at the new physical size while
    // reusing the logical shaping result.
    let frame4 = raster.render(&changed, viewport, Point::ZERO, 2.0, Color::WHITE);
    assert_eq!((frame4.width, frame4.height), (600, 96));
    let stats4 = raster.stats();
    assert_eq!(stats4.text_shapes, 2);
    assert_eq!(stats4.text_shape_cache_hits, 2);

    // Letter spacing is part of the shaping key.
    style.letter_spacing = 4.0;
    let mut spaced = DisplayList::new();
    spaced.push(DisplayItem::DrawText {
        origin: Point::new(4.0, 34.0),
        text: "Cache this shaped run".into(),
        style: style.into(),
    });
    let frame5 = raster.render(&spaced, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert_ne!(frame5.pixels, frame3.pixels);
    assert_eq!(raster.stats().text_shapes, 3);

    // Clearing caches forces a fresh shaping pass.
    raster.text_engine_mut().clear_caches();
    let _ = raster.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(raster.stats().text_shapes, 4);
}

fn solid_image(width: u32, height: u32, color: [u8; 4]) -> ImageData {
    ImageData {
        width,
        height,
        pixels: color.repeat((width * height) as usize),
    }
}

fn patterned_image() -> ImageData {
    let mut pixels = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u32 {
        for x in 0..4u32 {
            pixels.extend_from_slice(&[(x * 60) as u8, (y * 60) as u8, ((x + y) * 30) as u8, 255]);
        }
    }
    ImageData {
        width: 4,
        height: 4,
        pixels,
    }
}

#[test]
fn scaled_image_cache_reuses_and_matches_uncached_render() {
    let mut list = DisplayList::new();
    list.push(DisplayItem::PushTransform {
        matrix: Affine2D::scale(1.5, 1.5),
    });
    list.push(DisplayItem::DrawImage {
        dest: Rect::new(3.0, 2.0, 20.0, 16.0),
        image_id: ImageId(1),
        sampling: ImageSampling::Linear,
    });
    list.push(DisplayItem::PopTransform);
    let viewport = Size::new(64.0, 48.0);

    let mut cached = Rasterizer::new();
    cached.insert_image(ImageId(1), patterned_image());
    let frame1 = cached.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert!(cached.stats().scaled_image_cache_misses >= 1);
    assert_eq!(cached.scaled_image_cache_len(), 1);
    let frame2 = cached.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert!(cached.stats().scaled_image_cache_hits >= 1);
    assert_eq!(frame1.pixels, frame2.pixels);

    // Integer scroll translation reuses the cached scaled image.
    let hits_before = cached.stats().scaled_image_cache_hits;
    let scrolled = cached.render(&list, viewport, Point::new(2.0, 1.0), 1.0, Color::WHITE);
    let scrolled_again = cached.render(&list, viewport, Point::new(2.0, 1.0), 1.0, Color::WHITE);
    assert!(cached.stats().scaled_image_cache_hits > hits_before);
    assert_eq!(scrolled.pixels, scrolled_again.pixels);

    // Reference with caching disabled still samples directly.
    let mut uncached = Rasterizer::new();
    uncached.set_scaled_image_cache_budget(0);
    uncached.insert_image(ImageId(1), patterned_image());
    let reference = uncached.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(uncached.scaled_image_cache_len(), 0);
    assert_frames_close(&frame1, &reference, 1);
}

fn assert_frames_close(
    a: &browser_common::RenderedFrame,
    b: &browser_common::RenderedFrame,
    max_diff: u8,
) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    for (index, (&left, &right)) in a.pixels.iter().zip(b.pixels.iter()).enumerate() {
        let diff = left.abs_diff(right);
        assert!(
            diff <= max_diff,
            "pixel byte {index} differs: {left} vs {right}"
        );
    }
}

#[test]
fn scaled_image_cache_eviction_and_replacement() {
    let make_list = |id: u64| {
        let mut list = DisplayList::new();
        list.push(DisplayItem::DrawImage {
            dest: Rect::new(0.0, 0.0, 16.0, 16.0),
            image_id: ImageId(id),
            sampling: ImageSampling::Nearest,
        });
        list
    };
    let mut raster = Rasterizer::new();
    raster.insert_image(ImageId(1), solid_image(2, 2, [255, 0, 0, 255]));
    raster.insert_image(ImageId(2), solid_image(2, 2, [0, 255, 0, 255]));
    // Fits one 16x16 scaled RGBA8 entry (about 1.1 KiB).
    raster.set_scaled_image_cache_budget(1500);

    let frame1 = raster.render(
        &make_list(1),
        Size::new(16.0, 16.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame1, 8, 8), [255, 0, 0, 255]);
    assert_eq!(raster.scaled_image_cache_len(), 1);

    let frame2 = raster.render(
        &make_list(2),
        Size::new(16.0, 16.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame2, 8, 8), [0, 255, 0, 255]);
    assert_eq!(raster.scaled_image_cache_len(), 1);
    assert!(raster.stats().scaled_image_cache_misses >= 2);

    // The evicted first image misses and renders correctly again.
    let frame1_again = raster.render(
        &make_list(1),
        Size::new(16.0, 16.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame1_again, 8, 8), [255, 0, 0, 255]);
    assert_eq!(raster.scaled_image_cache_len(), 1);

    // Replacing an image with the same id invalidates derived pixels.
    raster.insert_image(ImageId(1), solid_image(2, 2, [0, 0, 255, 255]));
    assert_eq!(raster.scaled_image_cache_len(), 0);
    let frame_replaced = raster.render(
        &make_list(1),
        Size::new(16.0, 16.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame_replaced, 8, 8), [0, 0, 255, 255]);

    // A zero budget disables caching but keeps rendering correct.
    raster.set_scaled_image_cache_budget(0);
    assert_eq!(raster.scaled_image_cache_len(), 0);
    let frame_uncached = raster.render(
        &make_list(1),
        Size::new(16.0, 16.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    assert_eq!(pixel(&frame_uncached, 8, 8), [0, 0, 255, 255]);
    assert_eq!(raster.scaled_image_cache_len(), 0);
}

#[test]
fn scaled_image_cache_handles_sampling_and_non_axis_transforms() {
    let viewport = Size::new(48.0, 48.0);
    let mut cached = Rasterizer::new();
    cached.insert_image(ImageId(1), patterned_image());
    let mut uncached = Rasterizer::new();
    uncached.set_scaled_image_cache_budget(0);
    uncached.insert_image(ImageId(1), patterned_image());

    for sampling in [ImageSampling::Nearest, ImageSampling::Linear] {
        let mut list = DisplayList::new();
        list.push(DisplayItem::DrawImage {
            dest: Rect::new(4.5, 3.25, 20.0, 16.0),
            image_id: ImageId(1),
            sampling,
        });
        let frame = cached.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
        let reference = uncached.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
        assert_frames_close(&frame, &reference, 1);
    }
    assert_eq!(cached.scaled_image_cache_len(), 2);

    // Rotated transforms bypass the cache and match direct sampling.
    let mut rotated = DisplayList::new();
    rotated.push(DisplayItem::PushTransform {
        matrix: Affine2D::rotate(0.35),
    });
    rotated.push(DisplayItem::DrawImage {
        dest: Rect::new(8.0, 6.0, 20.0, 12.0),
        image_id: ImageId(1),
        sampling: ImageSampling::Nearest,
    });
    rotated.push(DisplayItem::PopTransform);
    let frame = cached.render(&rotated, viewport, Point::ZERO, 1.0, Color::WHITE);
    let reference = uncached.render(&rotated, viewport, Point::ZERO, 1.0, Color::WHITE);
    assert_eq!(frame.pixels, reference.pixels);
    assert_eq!(cached.scaled_image_cache_len(), 2);
}

#[test]
fn render_region_pixels_matches_full_render_crop() {
    let mut list = DisplayList::new();
    list.push(fill(
        Rect::new(0.0, 0.0, 128.0, 96.0),
        Color::rgb(240, 240, 240),
    ));
    list.push(DisplayItem::PushClip {
        rect: Rect::new(10.5, 12.25, 70.0, 60.0),
        border_radius: BorderRadii::uniform(8.0),
    });
    list.push(fill(
        Rect::new(0.0, 0.0, 100.0, 100.0),
        Color::rgba(200, 30, 40, 180),
    ));
    list.push(DisplayItem::PopClip);
    list.push(DisplayItem::FillRect {
        rect: Rect::new(20.0, 20.0, 200.0, 150.0),
        color: Color::rgba(20, 120, 200, 220),
        border_radius: BorderRadii::uniform(16.0),
    });
    list.push(DisplayItem::FillRect {
        rect: Rect::new(42.0, 28.0, 56.0, 38.0),
        color: Color::rgba(30, 180, 90, 200),
        border_radius: BorderRadii::uniform(10.0),
    });
    list.push(fill(
        Rect::new(5.25, 5.75, 140.0, 100.0),
        Color::rgba(90, 40, 160, 120),
    ));
    list.push(DisplayItem::StrokeBorder {
        rect: Rect::new(30.5, 25.25, 80.0, 50.0),
        widths: EdgeSizes::uniform(3.0),
        colors: BorderColors::uniform(Color::rgba(250, 200, 20, 230)),
        styles: BorderStyles::uniform(BorderLineStyle::Solid),
        radii: BorderRadii::uniform(12.0),
    });
    list.push(DisplayItem::PushTransform {
        matrix: Affine2D::rotate(0.25),
    });
    list.push(DisplayItem::FillRect {
        rect: Rect::new(60.0, 50.0, 40.0, 24.0),
        color: Color::rgba(10, 220, 220, 200),
        border_radius: BorderRadii::uniform(8.0),
    });
    list.push(DisplayItem::PopTransform);
    list.push(DisplayItem::BoxShadow {
        rect: Rect::new(40.0, 40.0, 30.0, 30.0),
        offset: Point::new(2.0, 3.0),
        blur: 8.0,
        spread: 0.0,
        color: Color::rgba(0, 0, 0, 90),
        inset: false,
    });
    let mut style = TextStyle::default();
    style.font_size = 16.0;
    style.color = Color::BLACK;
    list.push(DisplayItem::DrawText {
        origin: Point::new(18.0, 70.0),
        text: "Region crop".into(),
        style: style.into(),
    });
    let viewport = Size::new(128.0, 96.0);
    let mut raster = Rasterizer::new();
    for scale in [1.0f32, 2.0] {
        for scroll in [Point::ZERO, Point::new(3.0, 2.0)] {
            for clear in [Color::WHITE, Color::TRANSPARENT] {
                let full = raster.render(&list, viewport, scroll, scale, clear);
                let (fw, fh) = (full.width, full.height);
                let regions = [
                    ((0, 0), (fw, fh)),
                    ((fw / 4, fh / 5), (fw / 2, fh / 2)),
                    ((fw - 10, fh - 8), (10, 8)),
                    ((3, 7), (17, 13)),
                ];
                for (origin, size) in regions {
                    let region =
                        raster.render_region_pixels(&list, origin, size, scroll, scale, clear);
                    assert_eq!((region.width, region.height), size);
                    assert!(region.is_valid());
                    for row in 0..size.1 {
                        for col in 0..size.0 {
                            let full_px = pixel(&full, origin.0 + col, origin.1 + row);
                            let region_px = pixel(&region, col, row);
                            assert_eq!(
                                region_px, full_px,
                                "scale {scale} scroll {scroll:?} clear {clear:?} origin {origin:?} at ({col},{row})"
                            );
                        }
                    }
                }
            }
        }
    }
    let empty = raster.render_region_pixels(&list, (0, 0), (0, 10), Point::ZERO, 1.0, Color::WHITE);
    assert_eq!((empty.width, empty.height), (0, 0));
}

#[test]
fn text_rendering_is_translation_invariant_across_region_origins() {
    let mut list = DisplayList::new();
    let mut style = TextStyle::default();
    style.font_size = 16.0;
    style.color = Color::rgb(6, 69, 173);
    list.push(DisplayItem::DrawText {
        origin: Point::new(20.0, 163.09615),
        text: "This translation may be out of date. To help with the translations please access the link.".to_string().into(),
        style: style.clone().into(),
    });
    let mut raster = Rasterizer::new();
    let full = raster.render(
        &list,
        Size::new(320.0, 200.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    let scrolled = raster.render(
        &list,
        Size::new(320.0, 80.0),
        Point::new(0.0, 120.0),
        1.0,
        Color::WHITE,
    );
    let mut mismatches = 0;
    for y in 0..80u32 {
        for x in 0..320u32 {
            if pixel(&full, x, y + 120) != pixel(&scrolled, x, y) {
                if mismatches < 5 {
                    eprintln!(
                        "text mismatch at ({x},{y}): full={:?} scrolled={:?}",
                        pixel(&full, x, y + 120),
                        pixel(&scrolled, x, y)
                    );
                }
                mismatches += 1;
            }
        }
    }
    assert_eq!(
        mismatches, 0,
        "text rendering must be translation invariant"
    );
}

#[test]
fn performance_sanity_800x600_many_items() {
    let mut list = DisplayList::with_capacity(160);
    for i in 0..100u32 {
        let x = (i % 10) as f32 * 75.0;
        let y = (i / 10) as f32 * 55.0;
        list.push(fill(
            Rect::new(x, y, 70.0, 50.0),
            Color::rgba((i * 17) as u8, 80, 200, 200),
        ));
    }
    let mut style = TextStyle::default();
    style.font_size = 14.0;
    style.color = Color::BLACK;
    for i in 0..20u32 {
        list.push(DisplayItem::DrawText {
            origin: Point::new(10.0 + (i % 4) as f32 * 190.0, 30.0 + (i / 4) as f32 * 110.0),
            text: format!("Rendering item {i} — 日本語").into(),
            style: style.clone().into(),
        });
    }
    let mut raster = Rasterizer::new();
    let start = Instant::now();
    let frame = raster.render(
        &list,
        Size::new(800.0, 600.0),
        Point::ZERO,
        1.0,
        Color::WHITE,
    );
    let elapsed = start.elapsed();
    assert!(frame.is_valid());
    assert_eq!((frame.width, frame.height), (800, 600));
    eprintln!("800x600 render with 100 rects + 20 text items: {elapsed:?}");
}
