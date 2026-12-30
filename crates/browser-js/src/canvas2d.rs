#![forbid(unsafe_code)]
//! Pure-Rust RGBA8 Canvas 2D software rasterization kernels.
//!
//! Invoked directly over `Uint8Array` / `ArrayBuffer` backing buffers from
//! `quickjs.rs` so solid fills, polygon scans, segment strokes and image blits
//! run in compiled Rust instead of per-pixel JS loops.

/// Composite mode constants matching the JS bridge protocol.
pub(crate) const OP_SOURCE_OVER: u8 = 0;
pub(crate) const OP_LIGHTER: u8 = 1;
pub(crate) const OP_COPY: u8 = 2;

#[inline]
fn clamp_byte(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        v.round() as u8
    }
}

#[inline]
fn blend_pixel(dst: &mut [u8], idx: usize, r: u8, g: u8, b: u8, sa: f32, op: u8) {
    if idx + 4 > dst.len() {
        return;
    }
    if op == OP_COPY {
        dst[idx] = r;
        dst[idx + 1] = g;
        dst[idx + 2] = b;
        dst[idx + 3] = clamp_byte(sa * 255.0);
        return;
    }
    if sa <= 0.0 {
        return;
    }
    if op == OP_LIGHTER {
        let add_r = r as f32 * sa;
        let add_g = g as f32 * sa;
        let add_b = b as f32 * sa;
        dst[idx] = clamp_byte(dst[idx] as f32 + add_r);
        dst[idx + 1] = clamp_byte(dst[idx + 1] as f32 + add_g);
        dst[idx + 2] = clamp_byte(dst[idx + 2] as f32 + add_b);
        dst[idx + 3] = clamp_byte(dst[idx + 3] as f32 + sa * 255.0);
        return;
    }
    if sa >= 0.999 {
        dst[idx] = r;
        dst[idx + 1] = g;
        dst[idx + 2] = b;
        dst[idx + 3] = 255;
        return;
    }
    let da = dst[idx + 3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        dst[idx] = 0;
        dst[idx + 1] = 0;
        dst[idx + 2] = 0;
        dst[idx + 3] = 0;
        return;
    }
    let inv = 1.0 / out_a;
    let da_inv_sa = da * (1.0 - sa);
    dst[idx] = clamp_byte((r as f32 * sa + dst[idx] as f32 * da_inv_sa) * inv);
    dst[idx + 1] = clamp_byte((g as f32 * sa + dst[idx + 1] as f32 * da_inv_sa) * inv);
    dst[idx + 2] = clamp_byte((b as f32 * sa + dst[idx + 2] as f32 * da_inv_sa) * inv);
    dst[idx + 3] = clamp_byte(out_a * 255.0);
}

#[inline]
fn clip_bounds(width: usize, height: usize, clip: [i32; 4]) -> (usize, usize, usize, usize) {
    let x0 = clip[0].max(0) as usize;
    let y0 = clip[1].max(0) as usize;
    let x1 = clip[2].max(0).min(width as i32) as usize;
    let y1 = clip[3].max(0).min(height as i32) as usize;
    (x0.min(width), y0.min(height), x1.min(width), y1.min(height))
}

/// Fill an axis-aligned device-pixel rectangle with a solid RGBA color.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_device_rect(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    r: u8,
    g: u8,
    b: u8,
    sa: f32,
    op: u8,
) {
    if width == 0 || height == 0 || pixels.len() < width.saturating_mul(height).saturating_mul(4) {
        return;
    }
    let sx0 = x0.max(0).min(width as i32) as usize;
    let sy0 = y0.max(0).min(height as i32) as usize;
    let sx1 = x1.max(0).min(width as i32) as usize;
    let sy1 = y1.max(0).min(height as i32) as usize;
    if sx1 <= sx0 || sy1 <= sy0 {
        return;
    }
    let sa = sa.clamp(0.0, 1.0);
    if (op == OP_SOURCE_OVER && sa >= 0.999) || op == OP_COPY {
        let a = if op == OP_COPY {
            clamp_byte(sa * 255.0)
        } else {
            255
        };
        let px = [r, g, b, a];
        for y in sy0..sy1 {
            let row_start = (y * width + sx0) * 4;
            let row_end = (y * width + sx1) * 4;
            if row_end <= pixels.len() {
                for chunk in pixels[row_start..row_end].as_chunks_mut::<4>().0 {
                    *chunk = px;
                }
            }
        }
        return;
    }
    for y in sy0..sy1 {
        let row = y * width;
        for x in sx0..sx1 {
            blend_pixel(pixels, (row + x) * 4, r, g, b, sa, op);
        }
    }
}

/// Scanline-fill device-space polygons using the even-odd rule.
///
/// `coords` stores flattened `[x0, y0, x1, y1, ...]` pairs; `counts` stores the
/// vertex count of each polygon.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_polygons_device(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    clip: [i32; 4],
    coords: &[f64],
    counts: &[u32],
    r: u8,
    g: u8,
    b: u8,
    sa: f32,
    op: u8,
) {
    if width == 0
        || height == 0
        || pixels.len() < width.saturating_mul(height).saturating_mul(4)
        || counts.is_empty()
    {
        return;
    }
    let mut edges: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut offset = 0usize;
    for &count in counts {
        let n = count as usize;
        if n < 3 || offset + n * 2 > coords.len() {
            offset = offset.saturating_add(n.saturating_mul(2));
            continue;
        }
        for i in 0..n {
            let j = (i + 1) % n;
            let ax = coords[offset + i * 2];
            let ay = coords[offset + i * 2 + 1];
            let bx = coords[offset + j * 2];
            let by = coords[offset + j * 2 + 1];
            if !ax.is_finite() || !ay.is_finite() || !bx.is_finite() || !by.is_finite() {
                continue;
            }
            edges.push((ax, ay, bx, by));
            min_y = min_y.min(ay).min(by);
            max_y = max_y.max(ay).max(by);
        }
        offset += n * 2;
    }
    if edges.is_empty() {
        return;
    }
    let (cx0, cy0, cx1, cy1) = clip_bounds(width, height, clip);
    let y_start = (min_y.floor() as i32).max(cy0 as i32) as usize;
    let y_end = (max_y.ceil() as i32).min(cy1 as i32) as usize;
    if y_end <= y_start {
        return;
    }
    let sa = sa.clamp(0.0, 1.0);
    let opaque_fill = (op == OP_SOURCE_OVER && sa >= 0.999) || op == OP_COPY;
    let px = [
        r,
        g,
        b,
        if op == OP_COPY {
            clamp_byte(sa * 255.0)
        } else {
            255
        },
    ];
    let mut xs: Vec<f64> = Vec::with_capacity(edges.len().min(64));
    for y in y_start..y_end {
        let cy = y as f64 + 0.5;
        xs.clear();
        for &(ax, ay, bx, by) in &edges {
            if (ay <= cy && by > cy) || (by <= cy && ay > cy) {
                let t = (cy - ay) / (by - ay);
                xs.push(ax + (bx - ax) * t);
            }
        }
        if xs.len() < 2 {
            continue;
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        let row = y * width;
        let mut i = 0usize;
        while i + 1 < xs.len() {
            let x0 = (xs[i].floor() as i32).max(cx0 as i32).min(cx1 as i32) as usize;
            let x1 = (xs[i + 1].ceil() as i32).max(cx0 as i32).min(cx1 as i32) as usize;
            if x1 > x0 {
                if opaque_fill {
                    let s = (row + x0) * 4;
                    let e = (row + x1) * 4;
                    if e <= pixels.len() {
                        for chunk in pixels[s..e].as_chunks_mut::<4>().0 {
                            *chunk = px;
                        }
                    }
                } else {
                    for x in x0..x1 {
                        blend_pixel(pixels, (row + x) * 4, r, g, b, sa, op);
                    }
                }
            }
            i += 2;
        }
    }
}

/// Stroke device-space line segments (`[x0, y0, x1, y1, ...]`) with round caps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_segments_device(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    clip: [i32; 4],
    segments: &[f64],
    line_width: f64,
    r: u8,
    g: u8,
    b: u8,
    sa: f32,
    op: u8,
) {
    if width == 0
        || height == 0
        || pixels.len() < width.saturating_mul(height).saturating_mul(4)
        || segments.len() < 4
    {
        return;
    }
    let (cx0, cy0, cx1, cy1) = clip_bounds(width, height, clip);
    let half = (line_width * 0.5).max(0.5);
    let half2 = half * half;
    let sa = sa.clamp(0.0, 1.0);
    let mut i = 0usize;
    while i + 3 < segments.len() {
        let x0 = segments[i];
        let y0 = segments[i + 1];
        let x1 = segments[i + 2];
        let y1 = segments[i + 3];
        i += 4;
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            continue;
        }
        let min_x = ((x0.min(x1) - half - 1.0).floor() as i32).max(cx0 as i32) as usize;
        let max_x = ((x0.max(x1) + half + 1.0).ceil() as i32).min(cx1 as i32) as usize;
        let min_y = ((y0.min(y1) - half - 1.0).floor() as i32).max(cy0 as i32) as usize;
        let max_y = ((y0.max(y1) + half + 1.0).ceil() as i32).min(cy1 as i32) as usize;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len2 = dx * dx + dy * dy;
        for y in min_y..max_y {
            let py = y as f64 + 0.5;
            let row = y * width;
            for x in min_x..max_x {
                let px = x as f64 + 0.5;
                let t = if len2 > 0.0 {
                    (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = x0 + dx * t;
                let cy = y0 + dy * t;
                let ex = px - cx;
                let ey = py - cy;
                if ex * ex + ey * ey <= half2 {
                    blend_pixel(pixels, (row + x) * 4, r, g, b, sa, op);
                }
            }
        }
    }
}

/// Blit an RGBA8 image through an inverse affine transform into `dst`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn blit_image_device(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    clip: [i32; 4],
    src: &[u8],
    src_w: usize,
    src_h: usize,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    dx: f64,
    dy: f64,
    dw: f64,
    dh: f64,
    bounds: [i32; 4],
    inv_m: [f64; 6],
    alpha: f32,
    op: u8,
) {
    if dst_w == 0
        || dst_h == 0
        || src_w == 0
        || src_h == 0
        || dw == 0.0
        || dh == 0.0
        || dst.len() < dst_w.saturating_mul(dst_h).saturating_mul(4)
        || src.len() < src_w.saturating_mul(src_h).saturating_mul(4)
    {
        return;
    }
    let (cx0, cy0, cx1, cy1) = clip_bounds(dst_w, dst_h, clip);
    let min_x = bounds[0].max(cx0 as i32).min(cx1 as i32) as usize;
    let min_y = bounds[1].max(cy0 as i32).min(cy1 as i32) as usize;
    let max_x = bounds[2].max(cx0 as i32).min(cx1 as i32) as usize;
    let max_y = bounds[3].max(cy0 as i32).min(cy1 as i32) as usize;
    if max_x <= min_x || max_y <= min_y {
        return;
    }
    let alpha = alpha.clamp(0.0, 1.0);
    let [ia, ib, ic, id, ie, iff] = inv_m;
    let axis_aligned = ib == 0.0 && ic == 0.0;
    for y in min_y..max_y {
        let py = y as f64 + 0.5;
        let row = y * dst_w;
        for x in min_x..max_x {
            let px = x as f64 + 0.5;
            let (ux, uy) = if axis_aligned {
                (ia * px + ie, id * py + iff)
            } else {
                (ia * px + ic * py + ie, ib * px + id * py + iff)
            };
            if ux < dx || ux >= dx + dw || uy < dy || uy >= dy + dh {
                continue;
            }
            let sxp = (sx + (ux - dx) / dw * sw)
                .floor()
                .clamp(0.0, (src_w - 1) as f64) as usize;
            let syp = (sy + (uy - dy) / dh * sh)
                .floor()
                .clamp(0.0, (src_h - 1) as f64) as usize;
            let sidx = (syp * src_w + sxp) * 4;
            let sa = src[sidx + 3];
            if sa == 0 && op != OP_COPY {
                continue;
            }
            blend_pixel(
                dst,
                (row + x) * 4,
                src[sidx],
                src[sidx + 1],
                src[sidx + 2],
                (sa as f32 / 255.0) * alpha,
                op,
            );
        }
    }
}
