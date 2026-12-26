//! Software frame composition: page frame + chrome overlay into a straight
//! RGBA8 window buffer or directly into softbuffer's `0RGB` `u32` buffer.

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

/// A rendered chrome overlay region in physical pixels.
///
/// `pixels` holds straight RGBA8 pixels (`width * height * 4` bytes). The app
/// renders only occupied chrome regions (top bars, panels, status) and caches
/// them across page scrolls instead of rasterizing a full-window transparent
/// overlay every frame.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayRegion {
    /// Left edge in physical window pixels.
    pub x: u32,
    /// Top edge in physical window pixels.
    pub y: u32,
    /// Region width in physical pixels.
    pub width: u32,
    /// Region height in physical pixels.
    pub height: u32,
    /// Straight RGBA8 pixels, row-major.
    pub pixels: Vec<u8>,
}

impl OverlayRegion {
    /// Number of bytes a valid region of `width * height` pixels requires.
    pub fn byte_len(width: u32, height: u32) -> usize {
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4)
    }

    /// Whether `pixels` matches the region dimensions.
    pub fn is_valid(&self) -> bool {
        self.pixels.len() == Self::byte_len(self.width, self.height)
    }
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
    let w = (window_logical.width * scale).round();
    let h = (window_logical.height * scale).round();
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
/// window frame of `round(window_logical * scale)` physical pixels.
///
/// * The buffer starts filled with opaque `base_bg`.
/// * `page_frame` (straight RGBA8) is blitted at
///   `round(page_rect.origin * scale)` and clipped to the window bounds.
/// * `overlay` (straight RGBA8, normally a full-window transparent chrome
///   frame) is alpha-blended at `(0, 0)` over the result.
///
/// Returns an empty vector for invalid sizes or scales.
#[allow(dead_code)]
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

/// Composite the page frame and cached chrome overlay regions directly into
/// softbuffer's `0RGB` `u32` buffer.
///
/// `out` must have exactly `round(window_logical * scale)` physical pixels.
/// The buffer starts filled with opaque `base_bg` only where the page frame
/// does not cover it; opaque page pixels are copied with a fast row path and
/// only non-transparent overlay pixels are alpha-blended. Returns `false`
/// when the window geometry is invalid or `out` has the wrong length.
pub fn compose_into_u32(
    out: &mut [u32],
    window_logical: Size,
    scale: f32,
    page_rect: Rect,
    page_frame: Option<&RenderedFrame>,
    overlay: &[OverlayRegion],
    base_bg: Color,
) -> bool {
    let Some((width, height)) = physical_size(window_logical, scale) else {
        return false;
    };
    if (width as usize).checked_mul(height as usize) != Some(out.len()) {
        return false;
    }
    let bg = rgba_to_u32(base_bg.r, base_bg.g, base_bg.b);
    let stride = width as usize;

    let page_blit = page_frame.and_then(|frame| {
        if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
            return None;
        }
        let ox = scaled_offset(page_rect.x, scale);
        let oy = scaled_offset(page_rect.y, scale);
        clipped_blit(width, height, frame.width, frame.height, ox, oy).map(|blit| (blit, frame))
    });

    match page_blit {
        Some((blit, frame)) => {
            // Fill only the area the page frame does not overwrite.
            for (row_index, row) in out.chunks_exact_mut(stride).enumerate() {
                if row_index < blit.dst_y0 || row_index >= blit.dst_y1 {
                    row.fill(bg);
                } else {
                    if blit.dst_x0 > 0 {
                        row[..blit.dst_x0].fill(bg);
                    }
                    if blit.dst_x1 < stride {
                        row[blit.dst_x1..].fill(bg);
                    }
                }
            }
            let src_stride = frame.width as usize;
            let copy_w = blit.dst_x1 - blit.dst_x0;
            for dst_y in blit.dst_y0..blit.dst_y1 {
                let src_y = blit.src_y0 + (dst_y - blit.dst_y0);
                let src_row = &frame.pixels[src_y * src_stride * 4..(src_y + 1) * src_stride * 4];
                let src_start = blit.src_x0 * 4;
                let src_span = &src_row[src_start..src_start + copy_w * 4];
                let dst_row = &mut out[dst_y * stride + blit.dst_x0..dst_y * stride + blit.dst_x1];
                for (dst_px, src) in dst_row.iter_mut().zip(src_span.chunks_exact(4)) {
                    match src[3] {
                        255 => *dst_px = rgba_to_u32(src[0], src[1], src[2]),
                        0 => {}
                        alpha => *dst_px = blend_u32(*dst_px, src[0], src[1], src[2], alpha),
                    }
                }
            }
        }
        None => out.fill(bg),
    }

    for region in overlay {
        blend_overlay_region(out, width, height, region);
    }
    true
}

#[derive(Clone, Copy)]
struct Blit {
    dst_x0: usize,
    dst_y0: usize,
    dst_x1: usize,
    dst_y1: usize,
    src_x0: usize,
    src_y0: usize,
}

fn clipped_blit(dst_w: u32, dst_h: u32, src_w: u32, src_h: u32, ox: i64, oy: i64) -> Option<Blit> {
    let dst_w_i = i64::from(dst_w);
    let dst_h_i = i64::from(dst_h);
    let src_w_i = i64::from(src_w);
    let src_h_i = i64::from(src_h);
    let src_x0 = if ox < 0 { -ox } else { 0 };
    let src_x1 = (dst_w_i - ox).min(src_w_i).max(0);
    let src_y0 = if oy < 0 { -oy } else { 0 };
    let src_y1 = (dst_h_i - oy).min(src_h_i).max(0);
    if src_x0 >= src_x1 || src_y0 >= src_y1 {
        return None;
    }
    let dst_x0 = ox + src_x0;
    let dst_y0 = oy + src_y0;
    if dst_x0 < 0 || dst_y0 < 0 {
        return None;
    }
    let width = src_x1 - src_x0;
    let height = src_y1 - src_y0;
    Some(Blit {
        dst_x0: dst_x0 as usize,
        dst_y0: dst_y0 as usize,
        dst_x1: (dst_x0 + width) as usize,
        dst_y1: (dst_y0 + height) as usize,
        src_x0: src_x0 as usize,
        src_y0: src_y0 as usize,
    })
}

fn blend_overlay_region(out: &mut [u32], width: u32, height: u32, region: &OverlayRegion) {
    if region.width == 0 || region.height == 0 || !region.is_valid() {
        return;
    }
    let x0 = region.x as usize;
    let y0 = region.y as usize;
    let dst_w = width as usize;
    let dst_h = height as usize;
    if x0 >= dst_w || y0 >= dst_h {
        return;
    }
    let region_w = region.width as usize;
    let copy_w = region_w.min(dst_w - x0);
    let copy_h = (region.height as usize).min(dst_h - y0);
    for row in 0..copy_h {
        let src_start = row * region_w * 4;
        let dst_start = (y0 + row) * dst_w + x0;
        let src_row = &region.pixels[src_start..src_start + copy_w * 4];
        let dst_row = &mut out[dst_start..dst_start + copy_w];
        for (dst_px, src) in dst_row.iter_mut().zip(src_row.chunks_exact(4)) {
            match src[3] {
                0 => {}
                255 => *dst_px = rgba_to_u32(src[0], src[1], src[2]),
                alpha => *dst_px = blend_u32(*dst_px, src[0], src[1], src[2], alpha),
            }
        }
    }
}

fn blend_u32(dst: u32, r: u8, g: u8, b: u8, alpha: u8) -> u32 {
    let sa = u32::from(alpha);
    let inv = 255 - sa;
    let blend = |src: u8, dst: u32| -> u32 { (u32::from(src) * sa + dst * inv + 127) / 255 };
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    (blend(r, dr) << 16) | (blend(g, dg) << 8) | blend(b, db)
}

fn scaled_offset(value: f32, scale: f32) -> i64 {
    let scaled = f64::from(value) * f64::from(scale);
    if !scaled.is_finite() {
        return 0;
    }
    scaled.round().clamp(-1.0e9, 1.0e9) as i64
}

#[allow(dead_code)]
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
#[allow(dead_code)]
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

    fn overlay_region_from_frame(frame: &RenderedFrame) -> OverlayRegion {
        OverlayRegion {
            x: 0,
            y: 0,
            width: frame.width,
            height: frame.height,
            pixels: frame.pixels.clone(),
        }
    }

    #[test]
    fn compose_into_u32_matches_compose_frame() {
        let page = solid_frame(3, 3, Color::rgb(255, 0, 0));
        let mut overlay = solid_frame(4, 4, Color::TRANSPARENT);
        overlay.pixels[0..4].copy_from_slice(&[0, 0, 0, 128]);
        overlay.pixels[15 * 4..16 * 4].copy_from_slice(&[0, 0, 255, 255]);
        overlay.pixels[5 * 4..6 * 4].copy_from_slice(&[10, 200, 30, 64]);
        let region = overlay_region_from_frame(&overlay);
        let base = Color::rgb(20, 30, 40);
        let logical = Size::new(4.0, 4.0);
        let rect = Rect::new(1.0, 1.0, 3.0, 3.0);
        let reference = compose_frame(logical, 1.0, rect, Some(&page), Some(&overlay), base);
        let mut out = vec![0u32; 16];
        assert!(compose_into_u32(
            &mut out,
            logical,
            1.0,
            rect,
            Some(&page),
            &[region],
            base,
        ));
        for (index, px) in reference.chunks_exact(4).enumerate() {
            let expected = rgba_to_u32(px[0], px[1], px[2]);
            assert_eq!(out[index], expected, "pixel {index}");
        }
    }

    #[test]
    fn compose_into_u32_rejects_mismatched_buffers() {
        let mut out = vec![0u32; 3];
        assert!(!compose_into_u32(
            &mut out,
            Size::new(2.0, 2.0),
            1.0,
            Rect::ZERO,
            None,
            &[],
            Color::WHITE,
        ));
        assert!(!compose_into_u32(
            &mut out,
            Size::ZERO,
            1.0,
            Rect::ZERO,
            None,
            &[],
            Color::WHITE,
        ));
    }

    #[test]
    fn compose_into_u32_handles_overlay_regions_and_offsets() {
        let page = solid_frame(2, 2, Color::rgb(10, 20, 30));
        let patch = OverlayRegion {
            x: 2,
            y: 1,
            width: 2,
            height: 1,
            pixels: vec![0, 0, 0, 0, 255, 0, 0, 255],
        };
        let mut out = vec![0u32; 4 * 4];
        assert!(compose_into_u32(
            &mut out,
            Size::new(4.0, 4.0),
            1.0,
            Rect::new(-1.0, -1.0, 2.0, 2.0),
            Some(&page),
            &[patch],
            Color::rgb(1, 2, 3),
        ));
        // Page offset (-1,-1) with a 2x2 frame: only (0,0) is visible.
        assert_eq!(out[0], rgba_to_u32(10, 20, 30));
        // Background elsewhere.
        assert_eq!(out[1], rgba_to_u32(1, 2, 3));
        // Transparent patch pixel leaves the background unchanged; opaque
        // patch pixel replaces it.
        assert_eq!(out[4 + 2], rgba_to_u32(1, 2, 3));
        assert_eq!(out[4 + 3], rgba_to_u32(255, 0, 0));
    }

    #[test]
    fn rgba_to_u32_matches_softbuffer_layout() {
        assert_eq!(rgba_to_u32(0x12, 0x34, 0x56), 0x0012_3456);
        assert_eq!(rgba_to_u32(0xff, 0, 0), 0x00ff_0000);
        assert_eq!(rgba_to_u32(0, 0xff, 0), 0x0000_ff00);
        assert_eq!(rgba_to_u32(0, 0, 0xff), 0x0000_00ff);
    }

    #[test]
    fn physical_size_rounds_like_winit_and_rejects_bad_input() {
        assert_eq!(physical_size(Size::new(10.0, 20.0), 1.0), Some((10, 20)));
        // winit uses `round` for X11 physical sizes: 15.3 -> 15, 30.15 -> 30.
        assert_eq!(physical_size(Size::new(10.2, 20.1), 1.5), Some((15, 30)));
        // Fractional scale 1.6667: ceil would produce 6, round produces 5.
        assert_eq!(physical_size(Size::new(3.0, 6.0), 1.6667), Some((5, 10)));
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
    fn compose_clips_page_frame_at_rounded_window_size() {
        let page = solid_frame(10, 10, Color::rgb(9, 8, 7));
        // 3 * 1.6667 = 5.0001 -> 5 physical pixels with winit's rounding.
        let logical = Size::new(3.0, 3.0);
        let out = compose_frame(
            logical,
            1.6667,
            Rect::new(0.0, 0.0, 3.0, 3.0),
            Some(&page),
            None,
            Color::BLACK,
        );
        assert_eq!(out.len(), 5 * 5 * 4);
        assert_eq!(pixel(&out, 5, 4, 4), [9, 8, 7, 255]);
        let mut out_u32 = vec![0u32; 25];
        assert!(compose_into_u32(
            &mut out_u32,
            logical,
            1.6667,
            Rect::new(0.0, 0.0, 3.0, 3.0),
            Some(&page),
            &[],
            Color::BLACK,
        ));
        assert_eq!(out_u32[24], rgba_to_u32(9, 8, 7));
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
