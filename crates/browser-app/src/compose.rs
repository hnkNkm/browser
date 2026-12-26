//! Software frame composition: page frame + chrome overlay into a straight
//! RGBA8 window buffer, plus the softbuffer `0RGB` pixel conversion.

use browser_common::{Color, Rect, RenderedFrame, Size};

/// Maximum physical width/height accepted for a composed window frame.
const MAX_WINDOW_DIMENSION: u32 = 16_384;
/// Maximum physical pixels in a composed window frame (64 MiPixels).
const MAX_WINDOW_PIXELS: usize = 64 * 1024 * 1024;

/// Convert 8-bit RGB channels into softbuffer's `0RGB` `u32` format
/// (bits 16-23 red, 8-15 green, 0-7 blue).
pub fn rgba_to_u32(r: u8, g: u8, b: u8) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// Physical frame dimensions for a logical window size and scale factor.
///
/// Returns `None` when the size is non-finite, non-positive, or exceeds the
/// safety limits (matching [`browser_gfx::MAX_FRAME_DIMENSION`]-style caps).
pub fn physical_size(window_logical: Size, scale: f32) -> Option<(u32, u32)> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    if !window_logical.width.is_finite() || !window_logical.height.is_finite() {
        return None;
    }
    if window_logical.width <= 0.0 || window_logical.height <= 0.0 {
        return None;
    }
    let w = (window_logical.width * scale).ceil();
    let h = (window_logical.height * scale).ceil();
    if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 {
        return None;
    }
    if w > MAX_WINDOW_DIMENSION as f32 || h > MAX_WINDOW_DIMENSION as f32 {
        return None;
    }
    let width = w as u32;
    let height = h as u32;
    let pixels = (width as usize).checked_mul(height as usize)?;
    if pixels > MAX_WINDOW_PIXELS {
        return None;
    }
    Some((width, height))
}

/// Composite the page frame and the chrome overlay into a straight RGBA8
/// window frame of `ceil(window_logical * scale)` physical pixels.
///
/// * The buffer starts filled with opaque `base_bg`.
/// * `page_frame` (straight RGBA8) is blitted at
///   `round(page_rect.origin * scale)` and clipped to the window bounds.
/// * `overlay` (straight RGBA8, normally a full-window transparent chrome
///   frame) is alpha-blended at `(0, 0)` over the result.
///
/// Returns an empty vector for invalid sizes or scales.
pub fn compose_frame(
    window_logical: Size,
    scale: f32,
    page_rect: Rect,
    page_frame: Option<&RenderedFrame>,
    overlay: Option<&RenderedFrame>,
    base_bg: Color,
) -> Vec<u8> {
    let Some((width, height)) = physical_size(window_logical, scale) else {
        return Vec::new();
    };
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return Vec::new();
    };

    let mut out = vec![0u8; byte_len];
    let bg = [base_bg.r, base_bg.g, base_bg.b, 255];
    for pixel in out.chunks_exact_mut(4) {
        pixel.copy_from_slice(&bg);
    }

    if let Some(frame) = page_frame {
        if frame.width > 0 && frame.height > 0 && frame.is_valid() {
            let ox = scaled_offset(page_rect.x, scale);
            let oy = scaled_offset(page_rect.y, scale);
            blit(&mut out, width, height, frame, ox, oy);
        }
    }
    if let Some(frame) = overlay {
        if frame.width > 0 && frame.height > 0 && frame.is_valid() {
            blit(&mut out, width, height, frame, 0, 0);
        }
    }
    out
}

fn scaled_offset(value: f32, scale: f32) -> i64 {
    let scaled = f64::from(value) * f64::from(scale);
    if !scaled.is_finite() {
        return 0;
    }
    scaled.round().clamp(-1.0e9, 1.0e9) as i64
}

fn blit(dst: &mut [u8], dst_w: u32, dst_h: u32, src: &RenderedFrame, ox: i64, oy: i64) {
    let dst_w_i = i64::from(dst_w);
    let dst_h_i = i64::from(dst_h);
    let src_w = src.width as usize;
    let src_h = src.height as usize;
    if src_w == 0 || src_h == 0 {
        return;
    }
    // Clip the source rows to the destination window.
    let y_start = if oy < 0 { (-oy) as usize } else { 0 };
    let y_end = if oy + src_h as i64 > dst_h_i {
        (dst_h_i - oy).max(0) as usize
    } else {
        src_h
    };
    let x_start = if ox < 0 { (-ox) as usize } else { 0 };
    let x_end = if ox + src_w as i64 > dst_w_i {
        (dst_w_i - ox).max(0) as usize
    } else {
        src_w
    };
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    for sy in y_start..y_end {
        let dy = (oy + sy as i64) as usize;
        let src_row = sy * src_w * 4;
        let dst_row = (dy * dst_w as usize) * 4;
        for sx in x_start..x_end {
            let dx = (ox + sx as i64) as usize;
            let s = src_row + sx * 4;
            let d = dst_row + dx * 4;
            let Some(src_px) = src.pixels.get(s..s + 4) else {
                continue;
            };
            let Some(dst_px) = dst.get_mut(d..d + 4) else {
                continue;
            };
            blend_pixel(dst_px, src_px);
        }
    }
}

/// Straight-alpha source-over blend of an RGBA pixel onto an opaque RGBA
/// destination. Uses integer rounding matching [`Color::blend_over`] on an
/// opaque backdrop.
fn blend_pixel(dst: &mut [u8], src: &[u8]) {
    let alpha = src[3];
    if alpha == 0 {
        return;
    }
    if alpha == 255 {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = 255;
        return;
    }
    let sa = u32::from(alpha);
    let inv = 255 - sa;
    for (i, out) in dst.iter_mut().take(3).enumerate() {
        let s = u32::from(src[i]);
        let d = u32::from(*out);
        *out = ((s * sa + d * inv + 127) / 255) as u8;
    }
    dst[3] = 255;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use browser_common::Point;

    fn solid_frame(width: u32, height: u32, color: Color) -> RenderedFrame {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            pixels.extend_from_slice(&color.to_array());
        }
        RenderedFrame::new(width, height, 1.0, pixels)
    }

    fn pixel(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
    }

    #[test]
    fn rgba_to_u32_matches_softbuffer_layout() {
        assert_eq!(rgba_to_u32(0x12, 0x34, 0x56), 0x0012_3456);
        assert_eq!(rgba_to_u32(0xff, 0, 0), 0x00ff_0000);
        assert_eq!(rgba_to_u32(0, 0xff, 0), 0x0000_ff00);
        assert_eq!(rgba_to_u32(0, 0, 0xff), 0x0000_00ff);
    }

    #[test]
    fn physical_size_rounds_up_and_rejects_bad_input() {
        assert_eq!(physical_size(Size::new(10.0, 20.0), 1.0), Some((10, 20)));
        assert_eq!(physical_size(Size::new(10.2, 20.1), 1.5), Some((16, 31)));
        assert_eq!(physical_size(Size::new(0.0, 10.0), 1.0), None);
        assert_eq!(physical_size(Size::new(10.0, 10.0), 0.0), None);
        assert_eq!(physical_size(Size::new(10.0, 10.0), f32::NAN), None);
        assert_eq!(physical_size(Size::new(f32::INFINITY, 10.0), 1.0), None);
        assert_eq!(physical_size(Size::new(100_000.0, 10.0), 1.0), None);
    }

    #[test]
    fn compose_blits_page_at_offset_and_blends_overlay() {
        let page = solid_frame(2, 2, Color::rgb(255, 0, 0));
        let mut overlay = solid_frame(4, 4, Color::TRANSPARENT);
        // Semi-transparent black at (0, 0).
        overlay.pixels[0] = 0;
        overlay.pixels[1] = 0;
        overlay.pixels[2] = 0;
        overlay.pixels[3] = 128;
        // Opaque blue at (3, 3) over the white background.
        let last = 15 * 4;
        overlay.pixels[last..last + 4].copy_from_slice(&[0, 0, 255, 255]);

        let base = Color::WHITE;
        let out = compose_frame(
            Size::new(4.0, 4.0),
            1.0,
            Rect::new(1.0, 1.0, 2.0, 2.0),
            Some(&page),
            Some(&overlay),
            base,
        );
        assert_eq!(out.len(), 4 * 4 * 4);

        // Overlay blended over white at (0,0).
        let blended = pixel(&out, 4, 0, 0);
        let expected = Color::rgba(0, 0, 0, 128).blend_over(Color::WHITE);
        assert_eq!(blended, expected.to_array());

        // Page blitted at (1,1) and (2,2).
        assert_eq!(pixel(&out, 4, 1, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(&out, 4, 2, 2), [255, 0, 0, 255]);
        // Outside the page rect stays white.
        assert_eq!(pixel(&out, 4, 0, 1), [255, 255, 255, 255]);
        assert_eq!(pixel(&out, 4, 1, 0), [255, 255, 255, 255]);
        // Opaque overlay pixel replaces the background.
        assert_eq!(pixel(&out, 4, 3, 3), [0, 0, 255, 255]);
    }

    #[test]
    fn compose_clips_page_frame_and_handles_missing_parts() {
        let page = solid_frame(4, 4, Color::rgb(0, 128, 0));
        // Page placed at (3,3) in a 4x4 window: only (3,3) is visible.
        let out = compose_frame(
            Size::new(4.0, 4.0),
            1.0,
            Rect::new(3.0, 3.0, 4.0, 4.0),
            Some(&page),
            None,
            Color::BLACK,
        );
        assert_eq!(out.len(), 64);
        assert_eq!(pixel(&out, 4, 3, 3), [0, 128, 0, 255]);
        assert_eq!(pixel(&out, 4, 2, 3), [0, 0, 0, 255]);
        assert_eq!(pixel(&out, 4, 3, 2), [0, 0, 0, 255]);

        // Negative offset clips the top/left of the page.
        let out = compose_frame(
            Size::new(4.0, 4.0),
            1.0,
            Rect::new(-2.0, -1.0, 4.0, 4.0),
            Some(&page),
            None,
            Color::BLACK,
        );
        assert_eq!(pixel(&out, 4, 0, 0), [0, 128, 0, 255]);
        assert_eq!(pixel(&out, 4, 1, 2), [0, 128, 0, 255]);
        assert_eq!(pixel(&out, 4, 2, 3), [0, 0, 0, 255]);

        // No page and no overlay: solid base fill.
        let out = compose_frame(
            Size::new(2.0, 1.0),
            2.0,
            Rect::ZERO,
            None,
            None,
            Color::rgb(1, 2, 3),
        );
        assert_eq!(out.len(), 4 * 2 * 4);
        assert!(out.chunks_exact(4).all(|p| p == [1, 2, 3, 255]));

        // Invalid window geometry yields an empty buffer.
        assert!(compose_frame(Size::ZERO, 1.0, Rect::ZERO, None, None, Color::WHITE).is_empty());
        assert!(
            compose_frame(
                Size::new(10.0, 10.0),
                0.0,
                Rect::ZERO,
                None,
                None,
                Color::WHITE
            )
            .is_empty()
        );
    }

    #[test]
    fn compose_scales_page_offset_by_scale_factor() {
        let page = solid_frame(2, 2, Color::rgb(10, 20, 30));
        let out = compose_frame(
            Size::new(4.0, 4.0),
            2.0,
            Rect::new(1.0, 1.0, 2.0, 2.0),
            Some(&page),
            None,
            Color::WHITE,
        );
        assert_eq!(out.len(), 8 * 8 * 4);
        // Offset becomes (2, 2) in physical pixels.
        assert_eq!(pixel(&out, 8, 2, 2), [10, 20, 30, 255]);
        assert_eq!(pixel(&out, 8, 3, 3), [10, 20, 30, 255]);
        assert_eq!(pixel(&out, 8, 1, 1), [255, 255, 255, 255]);
        assert_eq!(pixel(&out, 8, 4, 4), [255, 255, 255, 255]);
    }

    #[test]
    fn chrome_overlay_render_is_transparent_outside_content() {
        use browser_gfx::{DisplayItem, DisplayList, Rasterizer};
        let mut list = DisplayList::new();
        list.push(DisplayItem::FillRect {
            rect: Rect::new(4.0, 4.0, 8.0, 8.0),
            color: Color::WHITE,
            border_radius: browser_common::BorderRadii::ZERO,
        });
        let mut rasterizer = Rasterizer::new();
        let frame = rasterizer.render(
            &list,
            Size::new(32.0, 32.0),
            Point::ZERO,
            1.0,
            Color::TRANSPARENT,
        );
        assert!(frame.is_valid());
        assert_eq!(frame.width, 32);
        assert_eq!(frame.height, 32);
        let alpha_at = |x: u32, y: u32| frame.pixels[((y * 32 + x) * 4 + 3) as usize];
        assert_eq!(alpha_at(0, 0), 0);
        assert_eq!(alpha_at(31, 31), 0);
        assert_eq!(alpha_at(6, 6), 255);
    }
}
