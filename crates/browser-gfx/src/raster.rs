//! Headless CPU rasterizer built on `tiny-skia`, `cosmic-text` and `swash`.
//!
//! [`Rasterizer::render`] turns a [`DisplayList`] into a straight RGBA8
//! [`RenderedFrame`]. It needs no window system, display server or GPU.
//!
//! # Approximations
//! * `BoxShadow` blur is approximated by expanding the shadow rectangle by
//!   `blur * 0.5`; inset shadows are approximated by a translucent inner frame.
//! * `StrokeBorder` uses square inner corners clipped to the outer rounded
//!   outline; `Dashed`/`Dotted` are painted as dash segments, `Double` as two
//!   parallel lines and `Other` as solid.
//! * `DrawText` rasterizes glyphs at the transform's uniform scale; rotated or
//!   skewed transforms move glyph origins but do not rotate glyph outlines.
//! * `DrawImage` samples directly from straight RGBA8 pixels (nearest or
//!   bilinear) through the inverse transform, so arbitrary transforms and clips
//!   are respected without allocating a temporary pixmap.

use std::sync::Arc;

use browser_common::{
    Affine2D, BorderRadii, Color, CornerRadii, EdgeSizes, ImageId, MemoryUsage, Point, Rect,
    RenderedFrame, Size,
};
use cosmic_text::{CacheKey, SwashCache};
use tiny_skia::{FillRule, Mask, Paint, Path, PathBuilder, Pixmap, Rect as SkiaRect, Transform};

use crate::display_list::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, ImageSampling,
};
use crate::error::GfxError;
use crate::image::{DEFAULT_IMAGE_CACHE_BYTES, ImageCache, ImageData};
use crate::text::{TextDecorations, TextEngine, TextStyle};

/// Maximum physical width or height of a rendered frame or tile.
pub const MAX_FRAME_DIMENSION: u32 = 8192;
/// Maximum physical pixels in a rendered frame (64 megapixels).
pub const MAX_FRAME_PIXELS: usize = 64 * 1024 * 1024;
/// Default glyph cache budget (8 MiB).
pub const DEFAULT_GLYPH_CACHE_BYTES: usize = 8 * 1024 * 1024;

const MAX_PATH_COORD: f32 = 1_000_000.0;
const MAX_TRANSLATION: f32 = 1.0e8;
const MAX_GLYPH_FONT_SIZE: f32 = 4096.0;
const MAX_DASH_SEGMENTS: usize = 4096;

/// Counters describing rasterizer work and cache pressure.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RasterStats {
    /// Frames produced (including blank frames for rejected sizes).
    pub frames_rendered: u64,
    /// Tiles produced via [`Rasterizer::render_tile`].
    pub tiles_rendered: u64,
    /// Draw items executed.
    pub items_drawn: u64,
    /// Text runs shaped and drawn.
    pub text_runs: u64,
    /// Glyph images added to the swash cache (approximate).
    pub glyphs_rasterized: u64,
    /// Images drawn.
    pub images_drawn: u64,
    /// Times the glyph cache was flushed because it exceeded its budget.
    pub glyph_cache_evictions: u64,
    /// Byte capacity of the last produced frame.
    pub last_frame_bytes: usize,
    /// Estimated glyph cache bytes at the last frame / query.
    pub glyph_cache_bytes: usize,
    /// Estimated decoded image cache bytes at the last frame / query.
    pub image_cache_bytes: usize,
}

/// Backend abstraction so a future GPU (`wgpu`/`vello`) renderer can replace
/// the CPU rasterizer behind the same interface (ADR-0003).
pub trait CanvasBackend {
    /// Render a display list into a straight RGBA8 frame.
    fn render(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
    ) -> RenderedFrame;

    /// Release cached glyphs and trim images to budget.
    fn trim_memory(&mut self);
}

/// CPU rasterizer owning a [`TextEngine`], `SwashCache`, [`ImageCache`] and
/// statistics.
pub struct Rasterizer {
    text: TextEngine,
    glyph_cache: SwashCache,
    glyph_cache_budget: usize,
    glyph_check_len: usize,
    images: ImageCache,
    stats: RasterStats,
}

impl std::fmt::Debug for Rasterizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rasterizer")
            .field("text", &self.text)
            .field("glyph_cache_budget", &self.glyph_cache_budget)
            .field("images", &self.images)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Rasterizer {
    /// Create a rasterizer with system fonts, a 32 MiB image cache and an
    /// 8 MiB glyph cache budget.
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_GLYPH_CACHE_BYTES)
    }

    /// Create a rasterizer with explicit image and glyph cache budgets.
    pub fn with_limits(image_cache_bytes: usize, glyph_cache_bytes: usize) -> Self {
        Self {
            text: TextEngine::new(),
            glyph_cache: SwashCache::new(),
            glyph_cache_budget: glyph_cache_bytes,
            glyph_check_len: 0,
            images: ImageCache::new(image_cache_bytes),
            stats: RasterStats::default(),
        }
    }

    /// Borrow the text engine used for shaping.
    pub fn text_engine(&self) -> &TextEngine {
        &self.text
    }

    /// Mutably borrow the text engine.
    pub fn text_engine_mut(&mut self) -> &mut TextEngine {
        &mut self.text
    }

    /// Borrow the decoded image cache.
    pub fn image_cache(&self) -> &ImageCache {
        &self.images
    }

    /// Mutably borrow the decoded image cache.
    pub fn image_cache_mut(&mut self) -> &mut ImageCache {
        &mut self.images
    }

    /// Insert decoded image data into the image cache.
    pub fn insert_image(&mut self, id: ImageId, data: ImageData) {
        self.images.insert(id, data);
    }

    /// Decode `bytes` and insert the image into the image cache.
    pub fn insert_encoded_image(&mut self, id: ImageId, bytes: &[u8]) -> Result<(), GfxError> {
        self.images.insert_encoded(id, bytes)
    }

    /// Estimated glyph cache bytes (swash image + outline caches).
    pub fn glyph_cache_bytes(&self) -> usize {
        let mut bytes = 0usize;
        for image in self.glyph_cache.image_cache.values().flatten() {
            bytes = bytes.saturating_add(image.data.capacity().max(image.data.len()));
            bytes = bytes.saturating_add(std::mem::size_of::<cosmic_text::SwashImage>());
            bytes = bytes.saturating_add(64);
        }
        for commands in self.glyph_cache.outline_command_cache.values().flatten() {
            bytes = bytes.saturating_add(
                commands
                    .len()
                    .saturating_mul(std::mem::size_of::<cosmic_text::Command>()),
            );
            bytes = bytes.saturating_add(64);
        }
        bytes = bytes.saturating_add(self.glyph_cache.image_cache.capacity().saturating_mul(96));
        bytes = bytes.saturating_add(
            self.glyph_cache
                .outline_command_cache
                .capacity()
                .saturating_mul(64),
        );
        bytes
    }

    /// Current glyph cache byte budget.
    pub fn glyph_cache_budget(&self) -> usize {
        self.glyph_cache_budget
    }

    /// Change the glyph cache byte budget, flushing the cache if exceeded.
    pub fn set_glyph_cache_budget(&mut self, bytes: usize) {
        self.glyph_cache_budget = bytes;
        self.enforce_glyph_budget();
    }

    /// Snapshot statistics with current cache sizes filled in.
    pub fn stats(&self) -> RasterStats {
        let mut stats = self.stats.clone();
        stats.glyph_cache_bytes = self.glyph_cache_bytes();
        stats.image_cache_bytes = self.images.estimated_bytes();
        stats
    }

    /// Flush the swash glyph cache, trim the image cache to its budget and
    /// release the text engine's cached buffers.
    pub fn trim_memory(&mut self) {
        self.glyph_cache.image_cache.clear();
        self.glyph_cache.image_cache.shrink_to_fit();
        self.glyph_cache.outline_command_cache.clear();
        self.glyph_cache.outline_command_cache.shrink_to_fit();
        self.glyph_check_len = 0;
        let image_budget = self.images.budget();
        self.images.set_budget(image_budget);
        self.text.trim_memory();
        self.stats.last_frame_bytes = 0;
    }

    /// Render `list` for `viewport` (logical pixels) into a physical-pixel
    /// straight RGBA8 frame.
    ///
    /// Physical size is `ceil(viewport * scale_factor)`. Frames exceeding
    /// [`MAX_FRAME_DIMENSION`] or [`MAX_FRAME_PIXELS`], or with non-finite /
    /// non-positive viewport sizes, return a valid zero-sized blank frame.
    /// `clear_color` (straight alpha) fills the frame before items are drawn.
    pub fn render(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
    ) -> RenderedFrame {
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return self.empty_frame(scale);
        }
        let phys_w = viewport.width * scale;
        let phys_h = viewport.height * scale;
        if !phys_w.is_finite() || !phys_h.is_finite() {
            return self.empty_frame(scale);
        }
        let phys_w = phys_w.ceil();
        let phys_h = phys_h.ceil();
        if phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return self.empty_frame(scale);
        }
        let width = phys_w as u32;
        let height = phys_h as u32;
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return self.empty_frame(scale);
        }
        self.render_region(
            list,
            width,
            height,
            0.0,
            0.0,
            scroll,
            scale,
            clear_color,
            false,
        )
    }

    /// Render one tile of the scrolled viewport.
    ///
    /// `tile_x`/`tile_y` index the physical-pixel tile grid of the rendered
    /// viewport after `scroll` is applied: tile `(0, 0)` covers physical pixels
    /// `[0, tile_size) x [0, tile_size)`. `tile_size` is in physical pixels
    /// (the conventional size is `256`). The tile background is cleared to
    /// opaque white; use [`Rasterizer::render_tile_with_clear`] to choose a
    /// different clear color.
    pub fn render_tile(
        &mut self,
        list: &DisplayList,
        tile_x: i32,
        tile_y: i32,
        tile_size: u32,
        scale_factor: f32,
        scroll: Point,
    ) -> RenderedFrame {
        self.render_tile_with_clear(
            list,
            tile_x,
            tile_y,
            tile_size,
            scale_factor,
            scroll,
            Color::WHITE,
        )
    }

    /// Like [`Rasterizer::render_tile`] but with an explicit clear color.
    ///
    /// Tiles outside the representable translation range return a valid tile
    /// filled with `clear_color` without rasterizing items.
    #[allow(clippy::too_many_arguments)]
    pub fn render_tile_with_clear(
        &mut self,
        list: &DisplayList,
        tile_x: i32,
        tile_y: i32,
        tile_size: u32,
        scale_factor: f32,
        scroll: Point,
        clear_color: Color,
    ) -> RenderedFrame {
        let scale = sanitize_scale(scale_factor);
        if tile_size == 0 || tile_size > MAX_FRAME_DIMENSION {
            return self.empty_frame(scale);
        }
        let tiles = f64::from(tile_size);
        let offset_x = f64::from(tile_x) * tiles;
        let offset_y = f64::from(tile_y) * tiles;
        if !offset_x.is_finite()
            || !offset_y.is_finite()
            || offset_x.abs() > 1.0e8
            || offset_y.abs() > 1.0e8
        {
            return self.clear_frame(tile_size, tile_size, scale, clear_color);
        }
        self.render_region(
            list,
            tile_size,
            tile_size,
            offset_x as f32,
            offset_y as f32,
            scroll,
            scale,
            clear_color,
            true,
        )
    }

    /// Render `list` and encode the result as PNG bytes (used by
    /// `--headless-render`).
    ///
    /// Returns an error when the frame is empty (invalid viewport or size
    /// limits exceeded) or PNG encoding fails.
    pub fn render_to_png(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
    ) -> Result<Vec<u8>, GfxError> {
        use image::ImageEncoder;
        let frame = self.render(list, viewport, scroll, scale_factor, clear_color);
        if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
            return Err(GfxError::Raster(
                "cannot encode an empty or invalid frame".into(),
            ));
        }
        let mut out = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        encoder
            .write_image(
                &frame.pixels,
                frame.width,
                frame.height,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| GfxError::Encode(e.to_string()))?;
        Ok(out)
    }

    fn empty_frame(&mut self, scale: f32) -> RenderedFrame {
        self.stats.frames_rendered = self.stats.frames_rendered.saturating_add(1);
        self.stats.last_frame_bytes = 0;
        RenderedFrame::new(0, 0, scale, Vec::new())
    }

    fn clear_frame(
        &mut self,
        width: u32,
        height: u32,
        scale: f32,
        clear_color: Color,
    ) -> RenderedFrame {
        match Pixmap::new(width, height) {
            Some(mut pixmap) => {
                pixmap.fill(to_skia_color(clear_color, 1.0));
                self.finish_frame(pixmap, width, height, scale, true)
            }
            None => self.empty_frame(scale),
        }
    }

    fn finish_frame(
        &mut self,
        pixmap: Pixmap,
        width: u32,
        height: u32,
        scale: f32,
        tile: bool,
    ) -> RenderedFrame {
        let pixels = pixmap.take_demultiplied();
        let capacity = pixels.capacity();
        let frame = RenderedFrame::new(width, height, scale, pixels);
        self.stats.frames_rendered = self.stats.frames_rendered.saturating_add(1);
        if tile {
            self.stats.tiles_rendered = self.stats.tiles_rendered.saturating_add(1);
        }
        self.stats.last_frame_bytes = capacity;
        self.stats.glyph_cache_bytes = self.glyph_cache_bytes();
        self.stats.image_cache_bytes = self.images.estimated_bytes();
        frame
    }

    #[allow(clippy::too_many_arguments)]
    fn render_region(
        &mut self,
        list: &DisplayList,
        width: u32,
        height: u32,
        offset_x: f32,
        offset_y: f32,
        scroll: Point,
        scale: f32,
        clear_color: Color,
        tile: bool,
    ) -> RenderedFrame {
        let Some(mut pixmap) = Pixmap::new(width, height) else {
            return self.empty_frame(scale);
        };
        pixmap.fill(to_skia_color(clear_color, 1.0));

        let scroll_x = if scroll.x.is_finite() { scroll.x } else { 0.0 };
        let scroll_y = if scroll.y.is_finite() { scroll.y } else { 0.0 };
        let e = -(scroll_x * scale) - offset_x;
        let f = -(scroll_y * scale) - offset_y;
        if !e.is_finite()
            || !f.is_finite()
            || e.abs() > MAX_TRANSLATION
            || f.abs() > MAX_TRANSLATION
        {
            return self.finish_frame(pixmap, width, height, scale, tile);
        }

        let base_transform = Affine2D::new(scale, 0.0, 0.0, scale, e, f);
        let mut current_transform = base_transform;
        let mut transform_stack: Vec<Affine2D> = Vec::new();
        let mut current_opacity = 1.0f32;
        let mut opacity_stack: Vec<f32> = Vec::new();
        let mut current_clip: Option<Arc<Mask>> = None;
        let mut clip_stack: Vec<Option<Arc<Mask>>> = Vec::new();

        let mut stats = std::mem::take(&mut self.stats);
        for item in list.items() {
            match item {
                DisplayItem::PushClip {
                    rect,
                    border_radius,
                } => {
                    if clip_covers_viewport(*rect, *border_radius, current_transform, width, height)
                    {
                        // No-op clip: share the current mask across the pair.
                        clip_stack.push(current_clip.clone());
                    } else {
                        let mask = build_clip_mask(
                            width,
                            height,
                            *rect,
                            *border_radius,
                            current_transform,
                            current_clip.as_deref(),
                        );
                        clip_stack.push(current_clip.take());
                        current_clip = mask.map(Arc::new);
                    }
                }
                DisplayItem::PopClip => {
                    current_clip = clip_stack.pop().unwrap_or(None);
                }
                DisplayItem::PushOpacity { alpha } => {
                    let factor = if alpha.is_finite() {
                        alpha.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    opacity_stack.push(current_opacity);
                    current_opacity *= factor;
                }
                DisplayItem::PopOpacity => {
                    current_opacity = opacity_stack.pop().unwrap_or(1.0);
                }
                DisplayItem::PushTransform { matrix } => {
                    transform_stack.push(current_transform);
                    if transform_is_finite(*matrix) {
                        current_transform = current_transform * *matrix;
                    }
                }
                DisplayItem::PopTransform => {
                    current_transform = transform_stack.pop().unwrap_or(base_transform);
                }
                DisplayItem::FillRect {
                    rect,
                    color,
                    border_radius,
                } => {
                    if bounds_intersect_viewport(*rect, current_transform, width, height, 2.0) {
                        fill_logical_rect(
                            &mut pixmap,
                            *rect,
                            *border_radius,
                            *color,
                            current_transform,
                            current_opacity,
                            current_clip.as_deref(),
                        );
                    }
                    stats.items_drawn = stats.items_drawn.saturating_add(1);
                }
                DisplayItem::StrokeBorder {
                    rect,
                    widths,
                    colors,
                    styles,
                    radii,
                } => {
                    let max_width = [widths.top, widths.right, widths.bottom, widths.left]
                        .into_iter()
                        .filter(|w| w.is_finite())
                        .map(f32::abs)
                        .fold(0.0f32, f32::max);
                    let expanded = Rect::new(
                        rect.x - max_width,
                        rect.y - max_width,
                        rect.width + max_width * 2.0,
                        rect.height + max_width * 2.0,
                    );
                    if bounds_intersect_viewport(expanded, current_transform, width, height, 2.0) {
                        draw_stroke_border(
                            &mut pixmap,
                            *rect,
                            *widths,
                            *colors,
                            *styles,
                            *radii,
                            current_transform,
                            current_opacity,
                            current_clip.as_deref(),
                        );
                    }
                    stats.items_drawn = stats.items_drawn.saturating_add(1);
                }
                DisplayItem::BoxShadow {
                    rect,
                    offset,
                    blur,
                    spread,
                    color,
                    inset,
                } => {
                    let mut cull = *rect;
                    if !*inset {
                        let extra = if blur.is_finite() { blur.abs() } else { 0.0 }
                            + if spread.is_finite() {
                                spread.abs()
                            } else {
                                0.0
                            };
                        let ox = if offset.x.is_finite() { offset.x } else { 0.0 };
                        let oy = if offset.y.is_finite() { offset.y } else { 0.0 };
                        cull = Rect::new(
                            rect.x + ox - extra,
                            rect.y + oy - extra,
                            rect.width + extra * 2.0,
                            rect.height + extra * 2.0,
                        );
                    }
                    if bounds_intersect_viewport(cull, current_transform, width, height, 2.0) {
                        draw_box_shadow(
                            &mut pixmap,
                            *rect,
                            *offset,
                            *blur,
                            *spread,
                            *color,
                            *inset,
                            current_transform,
                            current_opacity,
                            current_clip.as_deref(),
                        );
                    }
                    stats.items_drawn = stats.items_drawn.saturating_add(1);
                }
                DisplayItem::DrawText {
                    origin,
                    text,
                    style,
                } => {
                    if text_maybe_visible(*origin, text, style, current_transform, width, height) {
                        self.draw_text(
                            &mut pixmap,
                            *origin,
                            text,
                            style,
                            current_transform,
                            current_opacity,
                            current_clip.as_deref(),
                            &mut stats,
                        );
                    }
                }
                DisplayItem::DrawImage {
                    dest,
                    image_id,
                    sampling,
                } => {
                    self.draw_image(
                        &mut pixmap,
                        *dest,
                        *image_id,
                        *sampling,
                        current_transform,
                        current_opacity,
                        current_clip.as_deref(),
                        &mut stats,
                    );
                }
            }
        }
        self.stats = stats;
        self.enforce_glyph_budget();
        self.finish_frame(pixmap, width, height, scale, tile)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        pixmap: &mut Pixmap,
        origin: Point,
        text: &str,
        style: &TextStyle,
        transform: Affine2D,
        opacity: f32,
        mask: Option<&Mask>,
        stats: &mut RasterStats,
    ) {
        if text.is_empty()
            || !origin.x.is_finite()
            || !origin.y.is_finite()
            || !transform_is_finite(transform)
        {
            return;
        }
        if !style.font_size.is_finite() || style.font_size <= 0.0 {
            return;
        }
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let effective_opacity = opacity * (f32::from(style.color.a) / 255.0);
        if effective_opacity <= 0.0 || !self.text.has_fonts() {
            return;
        }
        let Some(scale_est) = linear_scale(transform) else {
            return;
        };
        if !scale_est.is_finite() || scale_est <= 0.0 {
            return;
        }
        if !self.text.prepare_for_draw(text, style) {
            return;
        }

        stats.text_runs = stats.text_runs.saturating_add(1);
        let base_color = cosmic_text::Color::rgb(style.color.r, style.color.g, style.color.b);
        let pixmap_w = pixmap.width();
        let pixmap_h = pixmap.height();
        let glyphs_before = self.glyph_cache.image_cache.len();

        {
            let TextEngine {
                font_system,
                buffer,
                ..
            } = &mut self.text;
            let glyph_cache = &mut self.glyph_cache;
            let mut first_line_y: Option<f32> = None;
            for run in buffer.layout_runs() {
                // `run.line_y` is measured from the top of the text block;
                // DrawText specifies the baseline of the first line, so
                // subsequent lines are offset relative to it.
                let first_y = *first_line_y.get_or_insert(run.line_y);
                let line_delta = run.line_y - first_y;
                let baseline_y = origin.y + line_delta;
                let ascent = (run.line_y - run.line_top).max(style.font_size * 0.5);
                let run_width = run.line_w.max(0.0);
                for glyph in run.glyphs {
                    let anchor = Point::new(
                        origin.x + glyph.x + glyph.font_size * glyph.x_offset,
                        baseline_y + glyph.y - glyph.font_size * glyph.y_offset,
                    );
                    let phys = transform.transform_point(anchor);
                    if !phys.x.is_finite() || !phys.y.is_finite() {
                        continue;
                    }
                    if phys.x.abs() > 1.0e7 || phys.y.abs() > 1.0e7 {
                        continue;
                    }
                    let physical_size = glyph.font_size * scale_est;
                    if !physical_size.is_finite()
                        || physical_size <= 0.0
                        || physical_size > MAX_GLYPH_FONT_SIZE
                    {
                        continue;
                    }
                    let (cache_key, gx, gy) = CacheKey::new(
                        glyph.font_id,
                        glyph.glyph_id,
                        physical_size,
                        (phys.x, phys.y),
                        glyph.font_weight,
                        glyph.cache_key_flags,
                    );
                    glyph_cache.with_pixels(font_system, cache_key, base_color, |dx, dy, color| {
                        let px = gx.saturating_add(dx);
                        let py = gy.saturating_add(dy);
                        if px < 0 || py < 0 {
                            return;
                        }
                        let (px, py) = (px as u32, py as u32);
                        if px >= pixmap_w || py >= pixmap_h {
                            return;
                        }
                        let [r, g, b, a] = color.as_rgba();
                        composite_straight(pixmap, px, py, r, g, b, a, effective_opacity, mask);
                    });
                }
                if !style.decoration.is_empty() && run_width > 0.0 {
                    let thickness = (style.font_size / 16.0).max(1.0);
                    let mut draw_line = |y: f32| {
                        if y.is_finite() {
                            fill_logical_rect(
                                pixmap,
                                Rect::new(origin.x, y, run_width, thickness),
                                BorderRadii::ZERO,
                                style.color,
                                transform,
                                opacity,
                                mask,
                            );
                        }
                    };
                    if style.decoration.contains(TextDecorations::UNDERLINE) {
                        draw_line(baseline_y + style.font_size * 0.12);
                    }
                    if style.decoration.contains(TextDecorations::LINE_THROUGH) {
                        draw_line(baseline_y - style.font_size * 0.30 - thickness * 0.5);
                    }
                    if style.decoration.contains(TextDecorations::OVERLINE) {
                        draw_line(baseline_y - ascent.max(style.font_size * 0.7));
                    }
                }
            }
        }

        let glyphs_after = self.glyph_cache.image_cache.len();
        if glyphs_after > glyphs_before {
            stats.glyphs_rasterized = stats
                .glyphs_rasterized
                .saturating_add((glyphs_after - glyphs_before) as u64);
        }
        stats.items_drawn = stats.items_drawn.saturating_add(1);
        let total =
            self.glyph_cache.image_cache.len() + self.glyph_cache.outline_command_cache.len();
        if total >= self.glyph_check_len.saturating_add(64) {
            self.enforce_glyph_budget();
            self.glyph_check_len =
                self.glyph_cache.image_cache.len() + self.glyph_cache.outline_command_cache.len();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_image(
        &mut self,
        pixmap: &mut Pixmap,
        dest: Rect,
        image_id: ImageId,
        sampling: ImageSampling,
        transform: Affine2D,
        opacity: f32,
        mask: Option<&Mask>,
        stats: &mut RasterStats,
    ) {
        if !rect_is_valid(dest) || !transform_is_finite(transform) {
            return;
        }
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if opacity <= 0.0 {
            return;
        }
        let Some(inverse) = invert_affine(transform) else {
            return;
        };
        let bounds = transform.transform_rect(dest);
        if !bounds.x.is_finite()
            || !bounds.y.is_finite()
            || !bounds.right().is_finite()
            || !bounds.bottom().is_finite()
        {
            return;
        }
        let pixmap_w = i64::from(pixmap.width());
        let pixmap_h = i64::from(pixmap.height());
        let x0 = (bounds.x.floor() as i64).clamp(0, pixmap_w);
        let y0 = (bounds.y.floor() as i64).clamp(0, pixmap_h);
        let x1 = (bounds.right().ceil() as i64).clamp(0, pixmap_w);
        let y1 = (bounds.bottom().ceil() as i64).clamp(0, pixmap_h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let Some(image) = self.images.get(image_id) else {
            return;
        };
        let iw = image.width as usize;
        let ih = image.height as usize;
        let Some(expected) = iw.checked_mul(ih).and_then(|count| count.checked_mul(4)) else {
            return;
        };
        if iw == 0 || ih == 0 || image.pixels.len() < expected {
            return;
        }

        for y in y0..y1 {
            let cy = y as f32 + 0.5;
            for x in x0..x1 {
                let cx = x as f32 + 0.5;
                let local = inverse.transform_point(Point::new(cx, cy));
                if local.x < dest.x
                    || local.x >= dest.right()
                    || local.y < dest.y
                    || local.y >= dest.bottom()
                {
                    continue;
                }
                let u = ((local.x - dest.x) / dest.width).clamp(0.0, 1.0);
                let v = ((local.y - dest.y) / dest.height).clamp(0.0, 1.0);
                let src = match sampling {
                    ImageSampling::Nearest => sample_nearest(image, u, v),
                    ImageSampling::Linear => sample_bilinear(image, u, v),
                };
                composite_pixel(
                    pixmap, x as u32, y as u32, src[0], src[1], src[2], src[3], opacity, mask,
                );
            }
        }
        stats.images_drawn = stats.images_drawn.saturating_add(1);
        stats.items_drawn = stats.items_drawn.saturating_add(1);
    }

    fn enforce_glyph_budget(&mut self) {
        if self.glyph_cache_bytes() <= self.glyph_cache_budget {
            return;
        }
        let had_entries = !self.glyph_cache.image_cache.is_empty()
            || !self.glyph_cache.outline_command_cache.is_empty();
        self.glyph_cache.image_cache.clear();
        self.glyph_cache.image_cache.shrink_to_fit();
        self.glyph_cache.outline_command_cache.clear();
        self.glyph_cache.outline_command_cache.shrink_to_fit();
        self.glyph_check_len = 0;
        if had_entries {
            self.stats.glyph_cache_evictions = self.stats.glyph_cache_evictions.saturating_add(1);
        }
    }
}

impl MemoryUsage for Rasterizer {
    fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.text.estimated_bytes())
            .saturating_add(self.images.estimated_bytes())
            .saturating_add(self.glyph_cache_bytes())
            .saturating_add(self.stats.last_frame_bytes)
    }
}

impl CanvasBackend for Rasterizer {
    fn render(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
    ) -> RenderedFrame {
        Rasterizer::render(self, list, viewport, scroll, scale_factor, clear_color)
    }

    fn trim_memory(&mut self) {
        Rasterizer::trim_memory(self);
    }
}

// ---------------------------------------------------------------------------
// Geometry / color helpers
// ---------------------------------------------------------------------------

fn sanitize_scale(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

fn transform_is_finite(m: Affine2D) -> bool {
    m.a.is_finite()
        && m.b.is_finite()
        && m.c.is_finite()
        && m.d.is_finite()
        && m.e.is_finite()
        && m.f.is_finite()
}

fn to_skia_transform(m: Affine2D) -> Transform {
    Transform::from_row(m.a, m.b, m.c, m.d, m.e, m.f)
}

fn to_skia_color(color: Color, opacity: f32) -> tiny_skia::Color {
    let factor = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let alpha = ((f32::from(color.a) * factor).round().clamp(0.0, 255.0)) as u8;
    tiny_skia::Color::from_rgba8(color.r, color.g, color.b, alpha)
}

fn rect_is_valid(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
        && rect.right().is_finite()
        && rect.bottom().is_finite()
}

fn clamp_rect(rect: Rect) -> Option<Rect> {
    if !rect_is_valid(rect) {
        return None;
    }
    let x0 = rect.x.clamp(-MAX_PATH_COORD, MAX_PATH_COORD);
    let y0 = rect.y.clamp(-MAX_PATH_COORD, MAX_PATH_COORD);
    let x1 = rect.right().clamp(-MAX_PATH_COORD, MAX_PATH_COORD);
    let y1 = rect.bottom().clamp(-MAX_PATH_COORD, MAX_PATH_COORD);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn sanitize_radius(corner: CornerRadii) -> CornerRadii {
    let x = if corner.x.is_finite() {
        corner.x.max(0.0)
    } else {
        0.0
    };
    let y = if corner.y.is_finite() {
        corner.y.max(0.0)
    } else {
        0.0
    };
    CornerRadii::new(x, y)
}

fn rounded_rect_path(rect: Rect, radii: BorderRadii) -> Option<Path> {
    let tl = sanitize_radius(radii.top_left);
    let tr = sanitize_radius(radii.top_right);
    let br = sanitize_radius(radii.bottom_right);
    let bl = sanitize_radius(radii.bottom_left);
    if tl.is_zero() && tr.is_zero() && br.is_zero() && bl.is_zero() {
        let sk_rect = SkiaRect::from_xywh(rect.x, rect.y, rect.width, rect.height)?;
        return Some(PathBuilder::from_rect(sk_rect));
    }
    let w = rect.width;
    let h = rect.height;
    let max_x = (tl.x + tr.x).max(bl.x + br.x);
    let max_y = (tl.y + bl.y).max(tr.y + br.y);
    let scale_x = if max_x > w && max_x > 0.0 {
        w / max_x
    } else {
        1.0
    };
    let scale_y = if max_y > h && max_y > 0.0 {
        h / max_y
    } else {
        1.0
    };
    let scale_corner = |c: CornerRadii| CornerRadii::new(c.x * scale_x, c.y * scale_y);
    let tl = scale_corner(tl);
    let tr = scale_corner(tr);
    let br = scale_corner(br);
    let bl = scale_corner(bl);
    let x = rect.x;
    let y = rect.y;
    let right = rect.right();
    let bottom = rect.bottom();
    const KAPPA: f32 = 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + tl.x, y);
    pb.line_to(right - tr.x, y);
    if tr.x > 0.0 || tr.y > 0.0 {
        pb.cubic_to(
            right - tr.x + tr.x * KAPPA,
            y,
            right,
            y + tr.y - tr.y * KAPPA,
            right,
            y + tr.y,
        );
    }
    pb.line_to(right, bottom - br.y);
    if br.x > 0.0 || br.y > 0.0 {
        pb.cubic_to(
            right,
            bottom - br.y + br.y * KAPPA,
            right - br.x + br.x * KAPPA,
            bottom,
            right - br.x,
            bottom,
        );
    }
    pb.line_to(x + bl.x, bottom);
    if bl.x > 0.0 || bl.y > 0.0 {
        pb.cubic_to(
            x + bl.x - bl.x * KAPPA,
            bottom,
            x,
            bottom - bl.y + bl.y * KAPPA,
            x,
            bottom - bl.y,
        );
    }
    pb.line_to(x, y + tl.y);
    if tl.x > 0.0 || tl.y > 0.0 {
        pb.cubic_to(
            x,
            y + tl.y - tl.y * KAPPA,
            x + tl.x - tl.x * KAPPA,
            y,
            x + tl.x,
            y,
        );
    }
    pb.close();
    pb.finish()
}

fn mul255(a: u8, b: u8) -> u8 {
    ((u16::from(a) * u16::from(b) + 127) / 255) as u8
}

fn invert_affine(m: Affine2D) -> Option<Affine2D> {
    if !transform_is_finite(m) {
        return None;
    }
    let det = m.a * m.d - m.b * m.c;
    if !det.is_finite() || det.abs() < 1.0e-9 {
        return None;
    }
    let inv = Affine2D::new(
        m.d / det,
        -m.b / det,
        -m.c / det,
        m.a / det,
        (m.c * m.f - m.d * m.e) / det,
        (m.b * m.e - m.a * m.f) / det,
    );
    if transform_is_finite(inv) {
        Some(inv)
    } else {
        None
    }
}

fn linear_scale(m: Affine2D) -> Option<f32> {
    if !transform_is_finite(m) {
        return None;
    }
    let det = m.a * m.d - m.b * m.c;
    if !det.is_finite() || det.abs() < 1.0e-12 {
        return None;
    }
    Some(det.abs().sqrt())
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

fn bounds_intersect_viewport(
    rect: Rect,
    transform: Affine2D,
    width: u32,
    height: u32,
    pad_physical: f32,
) -> bool {
    if !rect_is_valid(rect) || !transform_is_finite(transform) {
        // Let the draw path perform its own validation.
        return true;
    }
    let transformed = transform.transform_rect(rect);
    if !transformed.x.is_finite()
        || !transformed.y.is_finite()
        || !transformed.right().is_finite()
        || !transformed.bottom().is_finite()
    {
        return true;
    }
    let pad = if pad_physical.is_finite() {
        pad_physical.max(0.0)
    } else {
        0.0
    };
    let max_x = width as f32 + pad;
    let max_y = height as f32 + pad;
    transformed.right() > -pad
        && transformed.x < max_x
        && transformed.bottom() > -pad
        && transformed.y < max_y
}

fn text_maybe_visible(
    origin: Point,
    text: &str,
    style: &TextStyle,
    transform: Affine2D,
    width: u32,
    height: u32,
) -> bool {
    if text.is_empty()
        || !origin.x.is_finite()
        || !origin.y.is_finite()
        || !style.font_size.is_finite()
        || style.font_size <= 0.0
        || !transform_is_finite(transform)
    {
        return true;
    }
    let font_size = style.font_size.min(4096.0);
    let chars = text.chars().count().min(1_000_000) as f32;
    let spacing = if style.letter_spacing.is_finite() {
        style.letter_spacing.abs()
    } else {
        0.0
    };
    let estimate = (chars * (font_size * 2.0 + spacing) + font_size * 2.0).min(1.0e7);
    let slack_y = font_size * 2.5;
    let bounds = Rect::new(
        origin.x - estimate,
        origin.y - slack_y,
        estimate * 2.0,
        slack_y * 2.0,
    );
    bounds_intersect_viewport(bounds, transform, width, height, 2.0)
}

fn clip_covers_viewport(
    rect: Rect,
    radii: BorderRadii,
    transform: Affine2D,
    width: u32,
    height: u32,
) -> bool {
    if !radii.is_zero() || !rect_is_valid(rect) || !transform_is_finite(transform) {
        return false;
    }
    // Only axis-aligned transforms let us compare the bounding box exactly.
    if transform.b.abs() > 1.0e-6 || transform.c.abs() > 1.0e-6 {
        return false;
    }
    let transformed = transform.transform_rect(rect);
    if !transformed.x.is_finite()
        || !transformed.y.is_finite()
        || !transformed.right().is_finite()
        || !transformed.bottom().is_finite()
    {
        return false;
    }
    transformed.x <= 0.0
        && transformed.y <= 0.0
        && transformed.right() >= width as f32
        && transformed.bottom() >= height as f32
}

fn build_clip_mask(
    width: u32,
    height: u32,
    rect: Rect,
    radii: BorderRadii,
    transform: Affine2D,
    parent: Option<&Mask>,
) -> Option<Mask> {
    let mut mask = Mask::new(width, height)?;
    if transform_is_finite(transform) {
        if let Some(clamped) = clamp_rect(rect) {
            if let Some(path) = rounded_rect_path(clamped, radii) {
                mask.fill_path(&path, FillRule::Winding, true, to_skia_transform(transform));
            }
        }
    }
    if let Some(parent) = parent {
        if parent.width() == mask.width() && parent.height() == mask.height() {
            for (slot, value) in mask.data_mut().iter_mut().zip(parent.data().iter()) {
                *slot = mul255(*slot, *value);
            }
        }
    }
    Some(mask)
}

#[allow(clippy::too_many_arguments)]
fn fill_logical_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radii: BorderRadii,
    color: Color,
    transform: Affine2D,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if color.a == 0 || opacity <= 0.0 || !transform_is_finite(transform) {
        return;
    }
    let Some(clamped) = clamp_rect(rect) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(to_skia_color(color, opacity));
    paint.anti_alias = true;
    let sk_transform = to_skia_transform(transform);
    if radii.is_zero() {
        if let Some(sk_rect) =
            SkiaRect::from_xywh(clamped.x, clamped.y, clamped.width, clamped.height)
        {
            pixmap.fill_rect(sk_rect, &paint, sk_transform, mask);
        }
        return;
    }
    if let Some(path) = rounded_rect_path(clamped, radii) {
        pixmap.fill_path(&path, &paint, FillRule::Winding, sk_transform, mask);
    }
}

fn sanitize_width(width: f32) -> f32 {
    if width.is_finite() && width > 0.0 {
        width
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_stroke_border(
    pixmap: &mut Pixmap,
    rect: Rect,
    widths: EdgeSizes,
    colors: BorderColors,
    styles: BorderStyles,
    radii: BorderRadii,
    transform: Affine2D,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let Some(clamped) = clamp_rect(rect) else {
        return;
    };
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if opacity <= 0.0 || !transform_is_finite(transform) {
        return;
    }
    let top = sanitize_width(widths.top);
    let right = sanitize_width(widths.right);
    let bottom = sanitize_width(widths.bottom);
    let left = sanitize_width(widths.left);
    if top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 {
        return;
    }

    // When the outer outline is rounded, clip the edge strips to it so outer
    // corners follow the radius.
    let rounded_mask: Option<Mask> = if radii.is_zero() {
        None
    } else {
        rounded_rect_path(clamped, radii).and_then(|path| {
            let mut outer = Mask::new(pixmap.width(), pixmap.height())?;
            outer.fill_path(&path, FillRule::Winding, true, to_skia_transform(transform));
            if let Some(parent) = mask {
                if parent.width() == outer.width() && parent.height() == outer.height() {
                    for (slot, value) in outer.data_mut().iter_mut().zip(parent.data().iter()) {
                        *slot = mul255(*slot, *value);
                    }
                }
            }
            Some(outer)
        })
    };
    let effective_mask = rounded_mask.as_ref().or(mask);

    let top_h = top.min(clamped.height);
    let bottom_h = bottom.min(clamped.height);
    let inner_h = (clamped.height - top_h - bottom_h).max(0.0);
    let inner_y = clamped.y + top_h;
    if top_h > 0.0 {
        draw_edge_strip(
            pixmap,
            Rect::new(clamped.x, clamped.y, clamped.width, top_h),
            true,
            styles.top,
            colors.top,
            transform,
            opacity,
            effective_mask,
        );
    }
    if bottom_h > 0.0 {
        draw_edge_strip(
            pixmap,
            Rect::new(
                clamped.x,
                clamped.bottom() - bottom_h,
                clamped.width,
                bottom_h,
            ),
            true,
            styles.bottom,
            colors.bottom,
            transform,
            opacity,
            effective_mask,
        );
    }
    if inner_h > 0.0 && left > 0.0 {
        draw_edge_strip(
            pixmap,
            Rect::new(clamped.x, inner_y, left.min(clamped.width), inner_h),
            false,
            styles.left,
            colors.left,
            transform,
            opacity,
            effective_mask,
        );
    }
    if inner_h > 0.0 && right > 0.0 {
        draw_edge_strip(
            pixmap,
            Rect::new(
                clamped.right() - right.min(clamped.width),
                inner_y,
                right.min(clamped.width),
                inner_h,
            ),
            false,
            styles.right,
            colors.right,
            transform,
            opacity,
            effective_mask,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_edge_strip(
    pixmap: &mut Pixmap,
    strip: Rect,
    horizontal: bool,
    style: BorderLineStyle,
    color: Color,
    transform: Affine2D,
    opacity: f32,
    mask: Option<&Mask>,
) {
    if style == BorderLineStyle::None || color.a == 0 || !rect_is_valid(strip) {
        return;
    }
    let thickness = if horizontal {
        strip.height
    } else {
        strip.width
    };
    let length = if horizontal {
        strip.width
    } else {
        strip.height
    };
    if !thickness.is_finite() || thickness <= 0.0 || !length.is_finite() || length <= 0.0 {
        return;
    }
    match style {
        BorderLineStyle::None => {}
        BorderLineStyle::Solid | BorderLineStyle::Other => {
            fill_logical_rect(
                pixmap,
                strip,
                BorderRadii::ZERO,
                color,
                transform,
                opacity,
                mask,
            );
        }
        BorderLineStyle::Dashed | BorderLineStyle::Dotted => {
            let (dash, gap) = if style == BorderLineStyle::Dashed {
                ((thickness * 3.0).max(4.0), (thickness * 2.0).max(3.0))
            } else {
                (thickness.max(1.0), thickness.max(1.0))
            };
            let mut pos = 0.0f32;
            let mut count = 0usize;
            while pos < length && count < MAX_DASH_SEGMENTS {
                let seg = dash.min(length - pos);
                let piece = if horizontal {
                    Rect::new(strip.x + pos, strip.y, seg, thickness)
                } else {
                    Rect::new(strip.x, strip.y + pos, thickness, seg)
                };
                fill_logical_rect(
                    pixmap,
                    piece,
                    BorderRadii::ZERO,
                    color,
                    transform,
                    opacity,
                    mask,
                );
                pos += dash + gap;
                count += 1;
            }
        }
        BorderLineStyle::Double => {
            let line = (thickness / 3.0).max(0.5);
            let offset = (thickness - line).max(0.0);
            let first = if horizontal {
                Rect::new(strip.x, strip.y, length, line)
            } else {
                Rect::new(strip.x, strip.y, line, length)
            };
            fill_logical_rect(
                pixmap,
                first,
                BorderRadii::ZERO,
                color,
                transform,
                opacity,
                mask,
            );
            if offset > line * 0.5 {
                let second = if horizontal {
                    Rect::new(strip.x, strip.y + offset, length, line)
                } else {
                    Rect::new(strip.x + offset, strip.y, line, length)
                };
                fill_logical_rect(
                    pixmap,
                    second,
                    BorderRadii::ZERO,
                    color,
                    transform,
                    opacity,
                    mask,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_box_shadow(
    pixmap: &mut Pixmap,
    rect: Rect,
    offset: Point,
    blur: f32,
    spread: f32,
    color: Color,
    inset: bool,
    transform: Affine2D,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let Some(clamped) = clamp_rect(rect) else {
        return;
    };
    if color.a == 0 || !transform_is_finite(transform) {
        return;
    }
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if opacity <= 0.0 {
        return;
    }
    let ox = if offset.x.is_finite() { offset.x } else { 0.0 };
    let oy = if offset.y.is_finite() { offset.y } else { 0.0 };
    let blur = if blur.is_finite() && blur > 0.0 {
        blur
    } else {
        0.0
    };
    let spread = if spread.is_finite() { spread } else { 0.0 };
    if inset {
        let max_thickness = (clamped.width.min(clamped.height) * 0.5).max(1.0);
        let thickness = (blur + spread.abs()).clamp(1.0, max_thickness);
        let top = Rect::new(clamped.x, clamped.y, clamped.width, thickness);
        let bottom = Rect::new(
            clamped.x,
            (clamped.bottom() - thickness).max(clamped.y),
            clamped.width,
            thickness,
        );
        let left_h = (clamped.height - thickness * 2.0).max(0.0);
        let left = Rect::new(clamped.x, clamped.y + thickness, thickness, left_h);
        let right = Rect::new(
            clamped.right() - thickness,
            clamped.y + thickness,
            thickness,
            left_h,
        );
        for strip in [top, bottom, left, right] {
            if rect_is_valid(strip) {
                fill_logical_rect(
                    pixmap,
                    strip,
                    BorderRadii::ZERO,
                    color,
                    transform,
                    opacity,
                    mask,
                );
            }
        }
    } else {
        let expand = spread + blur * 0.5;
        let x = clamped.x + ox - expand;
        let y = clamped.y + oy - expand;
        let width = clamped.width + expand * 2.0;
        let height = clamped.height + expand * 2.0;
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return;
        }
        let shadow = Rect::new(x, y, width, height);
        if rect_is_valid(shadow) {
            fill_logical_rect(
                pixmap,
                shadow,
                BorderRadii::ZERO,
                color,
                transform,
                opacity,
                mask,
            );
        }
    }
}

fn mask_factor(mask: Option<&Mask>, x: usize, y: usize, width: usize, height: usize) -> f32 {
    let Some(mask) = mask else {
        return 1.0;
    };
    if mask.width() as usize != width || mask.height() as usize != height {
        return 1.0;
    }
    mask.data()
        .get(y * width + x)
        .map_or(1.0, |alpha| f32::from(*alpha) / 255.0)
}

#[allow(clippy::too_many_arguments)]
fn composite_pixel(
    pixmap: &mut Pixmap,
    x: u32,
    y: u32,
    r_pre: f32,
    g_pre: f32,
    b_pre: f32,
    alpha: f32,
    opacity: f32,
    mask: Option<&Mask>,
) {
    if !alpha.is_finite() || alpha <= 0.0 || opacity <= 0.0 {
        return;
    }
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let (xu, yu) = (x as usize, y as usize);
    if xu >= width || yu >= height {
        return;
    }
    let factor = opacity * mask_factor(mask, xu, yu, width, height);
    if factor <= 0.0 {
        return;
    }
    let sa = (alpha / 255.0).clamp(0.0, 1.0) * factor;
    let inv = 1.0 - sa;
    let idx = (yu * width + xu) * 4;
    let data = pixmap.data_mut();
    let dst_r = f32::from(data[idx]);
    let dst_g = f32::from(data[idx + 1]);
    let dst_b = f32::from(data[idx + 2]);
    let dst_a = f32::from(data[idx + 3]);
    data[idx] = (r_pre * factor + dst_r * inv).round().clamp(0.0, 255.0) as u8;
    data[idx + 1] = (g_pre * factor + dst_g * inv).round().clamp(0.0, 255.0) as u8;
    data[idx + 2] = (b_pre * factor + dst_b * inv).round().clamp(0.0, 255.0) as u8;
    data[idx + 3] = (sa * 255.0 + dst_a * inv).round().clamp(0.0, 255.0) as u8;
}

#[allow(clippy::too_many_arguments)]
fn composite_straight(
    pixmap: &mut Pixmap,
    x: u32,
    y: u32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    opacity: f32,
    mask: Option<&Mask>,
) {
    let alpha_factor = f32::from(a) / 255.0;
    composite_pixel(
        pixmap,
        x,
        y,
        f32::from(r) * alpha_factor,
        f32::from(g) * alpha_factor,
        f32::from(b) * alpha_factor,
        f32::from(a),
        opacity,
        mask,
    );
}

fn premultiplied_at(image: &ImageData, x: usize, y: usize) -> [f32; 4] {
    let width = image.width as usize;
    let idx = (y * width + x) * 4;
    let r = f32::from(image.pixels[idx]);
    let g = f32::from(image.pixels[idx + 1]);
    let b = f32::from(image.pixels[idx + 2]);
    let a = f32::from(image.pixels[idx + 3]);
    let af = a / 255.0;
    [r * af, g * af, b * af, a]
}

fn sample_nearest(image: &ImageData, u: f32, v: f32) -> [f32; 4] {
    let iw = image.width as usize;
    let ih = image.height as usize;
    let sx = ((u * iw as f32) as usize).min(iw - 1);
    let sy = ((v * ih as f32) as usize).min(ih - 1);
    premultiplied_at(image, sx, sy)
}

fn sample_bilinear(image: &ImageData, u: f32, v: f32) -> [f32; 4] {
    let iw = image.width as usize;
    let ih = image.height as usize;
    let fx = (u * iw as f32 - 0.5).clamp(0.0, (iw - 1) as f32);
    let fy = (v * ih as f32 - 0.5).clamp(0.0, (ih - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(iw - 1);
    let y1 = (y0 + 1).min(ih - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let s00 = premultiplied_at(image, x0, y0);
    let s10 = premultiplied_at(image, x1, y0);
    let s01 = premultiplied_at(image, x0, y1);
    let s11 = premultiplied_at(image, x1, y1);
    [
        s00[0] * w00 + s10[0] * w10 + s01[0] * w01 + s11[0] * w11,
        s00[1] * w00 + s10[1] * w10 + s01[1] * w01 + s11[1] * w11,
        s00[2] * w00 + s10[2] * w10 + s01[2] * w01 + s11[2] * w11,
        s00[3] * w00 + s10[3] * w10 + s01[3] * w01 + s11[3] * w11,
    ]
}
