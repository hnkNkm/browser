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
//!   Shaped runs are cached per text/style so repeated frames do not reshape.
//! * `DrawImage` samples from straight RGBA8 pixels (nearest or bilinear).
//!   Axis-aligned positive-scale draws reuse a bounded physical-resolution
//!   scaled-image cache; arbitrary transforms sample through the inverse
//!   transform. Clips are always respected.
//! * Rectangular clips use an intersected pixel scissor; rounded or transformed
//!   clips allocate masks only over their intersected bounding box.

use std::collections::VecDeque;
use std::sync::Arc;

use browser_common::{
    Affine2D, BorderRadii, Color, CornerRadii, EdgeSizes, ImageId, MemoryUsage, Point, Rect,
    RenderedFrame, Size,
};
use cosmic_text::{CacheKey, SwashCache};
use rustc_hash::FxHashMap;
use tiny_skia::{
    FillRule, GradientStop as SkiaGradientStop, IntSize, LinearGradient, Mask, Paint, Path,
    PathBuilder, Pixmap, RadialGradient, Rect as SkiaRect, Shader, SpreadMode, Transform,
};

use crate::display_list::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, GradientKind,
    GradientSpec, ImageSampling, MaskLayer, compute_sticky_offset,
};
use crate::error::GfxError;
use crate::image::{DEFAULT_IMAGE_CACHE_BYTES, ImageCache, ImageData};
use crate::scrollbar::{SCROLLBAR_THUMB_COLOR, SCROLLBAR_TRACK_COLOR, ScrollbarAxis, thumb_rect};
use crate::text::{TextDecorations, TextEngine, TextStyle};

/// Maximum physical width or height of a rendered frame or tile.
pub const MAX_FRAME_DIMENSION: u32 = 16_384;
/// Maximum physical pixels in a rendered frame (64 megapixels).
pub const MAX_FRAME_PIXELS: usize = 64 * 1024 * 1024;
/// Default glyph cache budget (8 MiB).
pub const DEFAULT_GLYPH_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// Rendered sticky/fixed overlay layer cached by the engine.
///
/// Opaque parts hold premultiplied RGBA pixels cropped to disjoint overlay
/// bounds and can be copied directly. Mixed-alpha regions (for example
/// transparent-background text or shadows) are tracked separately and drawn
/// directly onto the opaque frame by
/// [`Rasterizer::composite_overlay_layer_with_list`] so blending is
/// bit-identical to a full render.
pub struct OverlayLayer {
    width: u32,
    height: u32,
    parts: Vec<OverlayLayerPart>,
    /// Mixed-alpha regions that must be drawn directly onto the opaque frame
    /// to preserve sequential glyph/blend rounding exactly.
    direct: Vec<(i32, i32, u32, u32)>,
}

type PixelBounds = (u32, u32, u32, u32);
type OverlaySignature = (i64, i64, i64, i64);

struct OverlayLayerPart {
    x: i32,
    y: i32,
    pixmap: Pixmap,
}

impl OverlayLayer {
    /// Approximate retained heap bytes including cropped part pixels.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>().saturating_add(
            self.parts
                .capacity()
                .saturating_mul(std::mem::size_of::<OverlayLayerPart>()),
        );
        for part in &self.parts {
            bytes = bytes.saturating_add(part.pixmap.data().len());
        }
        bytes.saturating_add(self.direct.capacity().saturating_mul(std::mem::size_of::<(
            i32,
            i32,
            u32,
            u32,
        )>()))
    }
}

/// Which display-list scopes a rasterization pass processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenderPass {
    /// Paint content and sticky/fixed overlays (scrollbars are drawn in the
    /// dedicated scrollbar pass afterwards).
    All,
    /// Skip sticky/fixed overlay scopes and scrollbars so content-anchored
    /// tiles stay valid.
    StaticOnly,
    /// Draw only scrollbar items (used for the dedicated overlay pass).
    ScrollbarsOnly,
}

/// Active nested child viewport state (unzoomed CSS pixels).
#[derive(Clone, Copy, Debug)]
struct ViewportState {
    viewport: Size,
    scroll: Point,
}

fn sanitize_viewport_state(viewport: Size, scroll: Point) -> ViewportState {
    let width = if viewport.width.is_finite() {
        viewport.width.max(0.0)
    } else {
        0.0
    };
    let height = if viewport.height.is_finite() {
        viewport.height.max(0.0)
    } else {
        0.0
    };
    let sx = if scroll.x.is_finite() { scroll.x } else { 0.0 };
    let sy = if scroll.y.is_finite() { scroll.y } else { 0.0 };
    ViewportState {
        viewport: Size::new(width, height),
        scroll: Point::new(sx, sy),
    }
}

const MAX_PATH_COORD: f32 = 1_000_000.0;
const MAX_TRANSLATION: f32 = 1.0e8;
const MAX_GLYPH_FONT_SIZE: f32 = 4096.0;
/// Maximum mask padding (physical pixels) used to keep rounded clip coverage
/// identical when rendering subregions/tiles.
const MAX_CLIP_MASK_PAD: u32 = 128;
/// Maximum pixels for a temporary scratch pixmap used to rasterize rounded
/// shapes independently of the target region bounds (32 MiB RGBA).
const MAX_SHAPE_SCRATCH_PIXELS: usize = 8 * 1024 * 1024;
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
    /// Text shaping operations actually performed (cache misses).
    pub text_shapes: u64,
    /// Text shaping cache hits.
    pub text_shape_cache_hits: u64,
    /// Bounded clip masks allocated for rounded or transformed clips.
    pub clip_masks_allocated: u64,
    /// Total bytes allocated for bounded clip masks.
    pub clip_mask_bytes_allocated: u64,
    /// Scaled image cache hits.
    pub scaled_image_cache_hits: u64,
    /// Scaled image cache misses.
    pub scaled_image_cache_misses: u64,
    /// Estimated glyph cache bytes at the last frame / query.
    pub glyph_cache_bytes: usize,
    /// Estimated decoded image cache bytes at the last frame / query.
    pub image_cache_bytes: usize,
    /// Estimated scaled image cache bytes at the last frame / query.
    pub scaled_image_cache_bytes: usize,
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
    glyph_cache_bytes: usize,
    glyph_check_len: usize,
    images: ImageCache,
    scaled_images: ScaledImageCache,
    scratch: Scratch,
    stats: RasterStats,
}

impl std::fmt::Debug for Rasterizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rasterizer")
            .field("text", &self.text)
            .field("glyph_cache_budget", &self.glyph_cache_budget)
            .field("glyph_cache_bytes", &self.glyph_cache_bytes)
            .field("images", &self.images)
            .field("scaled_images", &self.scaled_images)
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
    ///
    /// The derived scaled-image cache is bounded to half of `image_cache_bytes`.
    pub fn with_limits(image_cache_bytes: usize, glyph_cache_bytes: usize) -> Self {
        Self {
            text: TextEngine::new(),
            glyph_cache: SwashCache::new(),
            glyph_cache_budget: glyph_cache_bytes,
            glyph_cache_bytes: 0,
            glyph_check_len: 0,
            images: ImageCache::new(image_cache_bytes),
            // Keep the derived scaled-image cache bounded relative to the
            // decoded-image budget so total image memory stays proportional.
            scaled_images: ScaledImageCache::new(image_cache_bytes / 2),
            scratch: Scratch::default(),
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
        self.scaled_images.invalidate_image(id);
    }

    /// Decode `bytes` and insert the image into the image cache.
    pub fn insert_encoded_image(&mut self, id: ImageId, bytes: &[u8]) -> Result<(), GfxError> {
        self.images.insert_encoded(id, bytes)?;
        self.scaled_images.invalidate_image(id);
        Ok(())
    }

    /// Estimated glyph cache bytes (swash image + outline caches).
    ///
    /// Accounted incrementally as glyphs are inserted so per-frame budget and
    /// memory checks do not scan the whole cache.
    pub fn glyph_cache_bytes(&self) -> usize {
        self.glyph_cache_bytes
    }

    /// Estimated scaled image cache bytes.
    pub fn scaled_image_cache_bytes(&self) -> usize {
        self.scaled_images.estimated_bytes()
    }

    /// Number of cached scaled images.
    pub fn scaled_image_cache_len(&self) -> usize {
        self.scaled_images.len()
    }

    /// Current scaled image cache byte budget.
    pub fn scaled_image_cache_budget(&self) -> usize {
        self.scaled_images.budget()
    }

    /// Change the scaled image cache byte budget, evicting entries as needed.
    pub fn set_scaled_image_cache_budget(&mut self, bytes: usize) {
        self.scaled_images.set_budget(bytes);
    }

    /// Recompute glyph cache bytes by scanning the caches (test helper).
    #[cfg(test)]
    fn recompute_glyph_cache_bytes(&self) -> usize {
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
        stats.scaled_image_cache_bytes = self.scaled_images.estimated_bytes();
        stats
    }

    /// Flush the swash glyph cache, trim the image cache to its budget and
    /// release the text engine's cached buffers.
    pub fn trim_memory(&mut self) {
        self.glyph_cache.image_cache.clear();
        self.glyph_cache.image_cache.shrink_to_fit();
        self.glyph_cache.outline_command_cache.clear();
        self.glyph_cache.outline_command_cache.shrink_to_fit();
        self.glyph_cache_bytes = 0;
        self.glyph_check_len = 0;
        let image_budget = self.images.budget();
        self.images.set_budget(image_budget);
        self.scaled_images.trim();
        self.text.trim_memory();
        self.scratch = Scratch::default();
        self.stats.last_frame_bytes = 0;
    }

    /// Physical pixel dimensions of a full-viewport frame for `viewport` and
    /// `scale_factor`, or `None` when the viewport is invalid or exceeds
    /// [`MAX_FRAME_DIMENSION`] / [`MAX_FRAME_PIXELS`].
    pub fn frame_dimensions(viewport: Size, scale_factor: f32) -> Option<(u32, u32)> {
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return None;
        }
        let phys_w = viewport.width * scale;
        let phys_h = viewport.height * scale;
        if !phys_w.is_finite() || !phys_h.is_finite() {
            return None;
        }
        let phys_w = phys_w.ceil();
        let phys_h = phys_h.ceil();
        if phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return None;
        }
        let width = phys_w as u32;
        let height = phys_h as u32;
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return None;
        }
        Some((width, height))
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
        let Some((width, height)) = Self::frame_dimensions(viewport, scale_factor) else {
            return self.empty_frame(scale);
        };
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
            RenderPass::All,
            None,
        )
    }

    /// Like [`Rasterizer::render`] but renders into a caller-supplied pixel
    /// buffer instead of allocating a new one.
    ///
    /// `pixels` must have exactly `width * height * 4` bytes for the physical
    /// frame size reported by [`Rasterizer::frame_dimensions`]; a mismatched
    /// buffer yields an empty frame. The buffer is cleared to `clear_color`
    /// before drawing, so any prior contents are overwritten.
    pub fn render_into(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
        pixels: Vec<u8>,
    ) -> RenderedFrame {
        let scale = sanitize_scale(scale_factor);
        let Some((width, height)) = Self::frame_dimensions(viewport, scale_factor) else {
            return self.empty_frame(scale);
        };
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
            RenderPass::All,
            Some(pixels),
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
        if (tile_size as usize).saturating_mul(tile_size as usize) > MAX_FRAME_PIXELS {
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
            RenderPass::All,
            None,
        )
    }

    /// Render a physical-pixel sub-rectangle of the viewport.
    ///
    /// `origin` and `size` are in physical pixels. The returned frame is
    /// `size` pixels and corresponds to physical pixels
    /// `[origin.0, origin.0 + size.0) x [origin.1, origin.1 + size.1)` of the
    /// full viewport rendered at `scroll` and `scale_factor` with the same
    /// clear color. Used to render chrome overlay regions and incremental
    /// scroll exposed strips without rasterizing the whole window. Use
    /// [`Rasterizer::render_static_region_pixels`] for content-anchored tiles
    /// that must exclude sticky/fixed overlay scopes.
    ///
    /// Invalid sizes return a valid zero-sized blank frame; an origin outside
    /// the representable translation range returns a valid `size` frame filled
    /// with `clear_color`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_region_pixels(
        &mut self,
        list: &DisplayList,
        origin: (u32, u32),
        size: (u32, u32),
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
    ) -> RenderedFrame {
        self.render_region_pixels_pass(
            list,
            origin,
            size,
            scroll,
            scale_factor,
            clear_color,
            RenderPass::All,
            None,
        )
    }

    /// Render a physical-pixel sub-rectangle of static content only.
    ///
    /// Like [`Rasterizer::render_region_pixels`] but skips sticky/fixed
    /// overlay scopes, so content-anchored scroll tiles never bake
    /// viewport-anchored elements into the tile cache.
    #[allow(clippy::too_many_arguments)]
    pub fn render_static_region_pixels(
        &mut self,
        list: &DisplayList,
        origin: (u32, u32),
        size: (u32, u32),
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
    ) -> RenderedFrame {
        self.render_region_pixels_pass(
            list,
            origin,
            size,
            scroll,
            scale_factor,
            clear_color,
            RenderPass::StaticOnly,
            None,
        )
    }

    /// Like [`Rasterizer::render_static_region_pixels`] but renders into a
    /// caller-supplied pixel buffer so repeated strip renders can reuse an
    /// allocation instead of allocating and freeing a full strip frame.
    ///
    /// `pixels` must have exactly `size.0 * size.1 * 4` bytes; a mismatched
    /// buffer yields a valid zero-sized blank frame. Every byte is overwritten
    /// by the clear color and drawing pass, so stale buffer contents are safe.
    #[allow(clippy::too_many_arguments)]
    pub fn render_static_region_pixels_into(
        &mut self,
        list: &DisplayList,
        origin: (u32, u32),
        size: (u32, u32),
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
        pixels: Vec<u8>,
    ) -> RenderedFrame {
        self.render_region_pixels_pass(
            list,
            origin,
            size,
            scroll,
            scale_factor,
            clear_color,
            RenderPass::StaticOnly,
            Some(pixels),
        )
    }

    /// Conservative physical-pixel bounds of sticky/fixed overlay scopes.
    ///
    /// Returns one clipped physical pixel rectangle per top-level sticky/fixed
    /// scope covering all drawing items inside it at `scroll`. Used by the
    /// engine to avoid seeding content-anchored scroll tiles from pixels that
    /// contain viewport-anchored overlay content. Returns `None` when the
    /// geometry is invalid or the overlay translation is unrepresentable.
    pub fn overlay_content_bounds(
        &self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> Option<Vec<(u32, u32, u32, u32)>> {
        self.overlay_content_bounds_with_signature(list, viewport, scroll, scale_factor)
            .map(|(bounds, _)| bounds)
    }

    /// Like [`Rasterizer::overlay_content_bounds`], and also returns a
    /// quantized signature of each top-level overlay scope's unclipped visual
    /// bounds. The signature changes whenever sticky/fixed content moves even
    /// if its clipped viewport bounds stay saturated at a viewport edge, so
    /// cached overlay layers cannot be reused for moved content.
    pub fn overlay_content_bounds_with_signature(
        &self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> Option<(Vec<PixelBounds>, Vec<OverlaySignature>)> {
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return None;
        }
        let phys_w = (viewport.width * scale).ceil();
        let phys_h = (viewport.height * scale).ceil();
        if !phys_w.is_finite()
            || !phys_h.is_finite()
            || phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return None;
        }
        let width = phys_w as u32;
        let height = phys_h as u32;
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return None;
        }
        let scroll_x = if scroll.x.is_finite() { scroll.x } else { 0.0 };
        let scroll_y = if scroll.y.is_finite() { scroll.y } else { 0.0 };
        let e = -(scroll_x * scale);
        let f = -(scroll_y * scale);
        if !e.is_finite()
            || !f.is_finite()
            || e.abs() > MAX_TRANSLATION
            || f.abs() > MAX_TRANSLATION
        {
            return None;
        }

        let base_transform = Affine2D::new(scale, 0.0, 0.0, scale, e, f);
        let mut current_transform = base_transform;
        let mut transform_stack: Vec<Affine2D> = Vec::new();
        let mut current_clip: Option<Rect> = None;
        let mut clip_stack: Vec<Option<Rect>> = Vec::new();
        let mut overlay_depth = 0u32;
        let mut viewports: Vec<ViewportState> = Vec::new();
        let mut scope_bounds: Option<Rect> = None;
        let mut scope_raw_bounds: Option<Rect> = None;
        let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut signature: Vec<(i64, i64, i64, i64)> = Vec::new();

        let flush_scope = |scope_bounds: &mut Option<Rect>,
                           scope_raw_bounds: &mut Option<Rect>,
                           out: &mut Vec<(u32, u32, u32, u32)>,
                           signature: &mut Vec<(i64, i64, i64, i64)>| {
            let mut visible = false;
            if let Some(bounds) = scope_bounds.take()
                && bounds.x.is_finite()
                && bounds.y.is_finite()
                && bounds.width.is_finite()
                && bounds.height.is_finite()
            {
                let x0 = (bounds.x - 2.0).floor().clamp(0.0, width as f32);
                let y0 = (bounds.y - 2.0).floor().clamp(0.0, height as f32);
                let x1 = (bounds.right() + 2.0).ceil().clamp(0.0, width as f32);
                let y1 = (bounds.bottom() + 2.0).ceil().clamp(0.0, height as f32);
                if x1 > x0 && y1 > y0 {
                    out.push((x0 as u32, y0 as u32, x1 as u32, y1 as u32));
                    visible = true;
                }
            }
            // Offscreen scopes contribute no overlay pixels; omit them from
            // the signature so their motion does not invalidate the cached
            // overlay layer. When a scope enters the viewport both `out` and
            // `signature` gain an entry, changing the cache key.
            if !visible {
                let _ = scope_raw_bounds.take();
                return;
            }
            let raw = match scope_raw_bounds.take() {
                Some(raw)
                    if raw.x.is_finite()
                        && raw.y.is_finite()
                        && raw.width.is_finite()
                        && raw.height.is_finite() =>
                {
                    let floor = |v: f32| -> i64 { v.clamp(-1.0e9, 1.0e9).floor() as i64 };
                    let ceil = |v: f32| -> i64 { v.clamp(-1.0e9, 1.0e9).ceil() as i64 };
                    (
                        floor(raw.x),
                        floor(raw.y),
                        ceil(raw.right()),
                        ceil(raw.bottom()),
                    )
                }
                _ => (0, 0, 0, 0),
            };
            signature.push(raw);
        };

        let mut iter_stack: Vec<(&[DisplayItem], usize)> = vec![(list.items(), 0)];
        while let Some((items, idx)) = iter_stack.last_mut() {
            if *idx >= items.len() {
                iter_stack.pop();
                continue;
            }
            let item = &items[*idx];
            *idx += 1;
            if let DisplayItem::SubList(sub) = item {
                iter_stack.push((sub.items(), 0));
                continue;
            }
            match item {
                DisplayItem::PushSticky {
                    normal_rect,
                    containing_rect,
                    insets,
                    viewport: sticky_viewport,
                } => {
                    if overlay_depth == 0 {
                        scope_bounds = None;
                        scope_raw_bounds = None;
                    }
                    overlay_depth = overlay_depth.saturating_add(1);
                    transform_stack.push(current_transform);
                    let (viewport_size, scroll) = match viewports.last() {
                        Some(vp) => (vp.viewport, vp.scroll),
                        None => (
                            *sticky_viewport,
                            effective_scroll(current_transform, 0.0, 0.0),
                        ),
                    };
                    let delta = compute_sticky_offset(
                        *normal_rect,
                        *containing_rect,
                        *insets,
                        viewport_size,
                        scroll,
                    );
                    current_transform = current_transform * Affine2D::translate(delta.x, delta.y);
                }
                DisplayItem::PopSticky => {
                    current_transform = transform_stack.pop().unwrap_or(base_transform);
                    overlay_depth = overlay_depth.saturating_sub(1);
                    if overlay_depth == 0 {
                        flush_scope(
                            &mut scope_bounds,
                            &mut scope_raw_bounds,
                            &mut out,
                            &mut signature,
                        );
                    }
                }
                DisplayItem::PushFixed => {
                    if overlay_depth == 0 {
                        scope_bounds = None;
                        scope_raw_bounds = None;
                    }
                    overlay_depth = overlay_depth.saturating_add(1);
                    transform_stack.push(current_transform);
                    let effective = match viewports.last() {
                        Some(vp) => vp.scroll,
                        None => effective_scroll(current_transform, 0.0, 0.0),
                    };
                    current_transform =
                        current_transform * Affine2D::translate(effective.x, effective.y);
                }
                DisplayItem::PopFixed => {
                    current_transform = transform_stack.pop().unwrap_or(base_transform);
                    overlay_depth = overlay_depth.saturating_sub(1);
                    if overlay_depth == 0 {
                        flush_scope(
                            &mut scope_bounds,
                            &mut scope_raw_bounds,
                            &mut out,
                            &mut signature,
                        );
                    }
                }
                DisplayItem::PushViewport { viewport, scroll } => {
                    transform_stack.push(current_transform);
                    let state = sanitize_viewport_state(*viewport, *scroll);
                    viewports.push(state);
                    current_transform =
                        current_transform * Affine2D::translate(-state.scroll.x, -state.scroll.y);
                }
                DisplayItem::PopViewport => {
                    if viewports.pop().is_some() {
                        current_transform = transform_stack.pop().unwrap_or(base_transform);
                    }
                }
                DisplayItem::PushClip { rect, .. } => {
                    clip_stack.push(current_clip);
                    let transformed = current_transform.transform_rect(*rect);
                    let clipped = if transformed.x.is_finite()
                        && transformed.y.is_finite()
                        && transformed.width.is_finite()
                        && transformed.height.is_finite()
                    {
                        Some(match current_clip {
                            Some(existing) => intersect_rects(existing, transformed),
                            None => transformed,
                        })
                    } else {
                        current_clip
                    };
                    current_clip = clipped;
                }
                DisplayItem::PopClip => {
                    current_clip = clip_stack.pop().flatten();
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
                _ if overlay_depth > 0 => {
                    let logical = match item {
                        DisplayItem::FillRect { rect, .. } => Some(*rect),
                        DisplayItem::StrokeBorder { rect, widths, .. } => {
                            let max_width = [widths.top, widths.right, widths.bottom, widths.left]
                                .into_iter()
                                .filter(|w| w.is_finite())
                                .map(f32::abs)
                                .fold(0.0f32, f32::max);
                            Some(Rect::new(
                                rect.x - max_width,
                                rect.y - max_width,
                                rect.width + max_width * 2.0,
                                rect.height + max_width * 2.0,
                            ))
                        }
                        DisplayItem::BoxShadow {
                            rect,
                            offset,
                            blur,
                            spread,
                            inset,
                            ..
                        }
                        | DisplayItem::BoxShadowRounded {
                            rect,
                            offset,
                            blur,
                            spread,
                            inset,
                            ..
                        } => {
                            if *inset {
                                Some(*rect)
                            } else {
                                let extra = if blur.is_finite() { blur.abs() } else { 0.0 }
                                    + if spread.is_finite() {
                                        spread.abs()
                                    } else {
                                        0.0
                                    };
                                let ox = if offset.x.is_finite() { offset.x } else { 0.0 };
                                let oy = if offset.y.is_finite() { offset.y } else { 0.0 };
                                Some(Rect::new(
                                    rect.x + ox - extra,
                                    rect.y + oy - extra,
                                    rect.width + extra * 2.0,
                                    rect.height + extra * 2.0,
                                ))
                            }
                        }
                        DisplayItem::DrawText {
                            origin,
                            text,
                            style,
                        } => {
                            if text.is_empty()
                                || !origin.x.is_finite()
                                || !origin.y.is_finite()
                                || !style.font_size.is_finite()
                                || style.font_size <= 0.0
                            {
                                None
                            } else {
                                let font_size = style.font_size.min(4096.0);
                                let chars = text.chars().count().min(1_000_000) as f32;
                                let spacing = if style.letter_spacing.is_finite() {
                                    style.letter_spacing.abs()
                                } else {
                                    0.0
                                };
                                let width_est =
                                    (chars * (font_size * 1.25 + spacing) + font_size).min(1.0e7);
                                Some(Rect::new(
                                    origin.x - font_size * 0.25,
                                    origin.y - font_size * 1.5,
                                    width_est + font_size * 0.5,
                                    font_size * 2.2,
                                ))
                            }
                        }
                        DisplayItem::FillGradient { rect, .. } => Some(*rect),
                        DisplayItem::DrawImage { dest, .. } => Some(*dest),
                        _ => None,
                    };
                    if let Some(logical) = logical {
                        let transformed = current_transform.transform_rect(logical);
                        if transformed.x.is_finite()
                            && transformed.y.is_finite()
                            && transformed.width.is_finite()
                            && transformed.height.is_finite()
                        {
                            scope_raw_bounds = Some(match scope_raw_bounds {
                                Some(existing) => existing.union(transformed),
                                None => transformed,
                            });
                            let clipped = match current_clip {
                                Some(clip) => intersect_rects(clip, transformed),
                                None => transformed,
                            };
                            if clipped.width > 0.0 && clipped.height > 0.0 {
                                scope_bounds = Some(match scope_bounds {
                                    Some(existing) => existing.union(clipped),
                                    None => clipped,
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        // Unbalanced scopes: still exclude their accumulated bounds.
        if overlay_depth > 0 {
            flush_scope(
                &mut scope_bounds,
                &mut scope_raw_bounds,
                &mut out,
                &mut signature,
            );
        }
        Some((out, signature))
    }

    /// Draw only the scrollbar overlay items from `list` onto an existing
    /// opaque straight-RGBA8 frame.
    ///
    /// Returns `false` without modifying the frame when the frame geometry
    /// does not match `viewport`/`scale_factor`.
    pub fn draw_scrollbars(
        &mut self,
        frame: &mut RenderedFrame,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> bool {
        if !list.has_scrollbar_items() {
            return true;
        }
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return false;
        }
        let phys_w = viewport.width * scale;
        let phys_h = viewport.height * scale;
        if !phys_w.is_finite() || !phys_h.is_finite() {
            return false;
        }
        let phys_w = phys_w.ceil();
        let phys_h = phys_h.ceil();
        if phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return false;
        }
        let width = phys_w as u32;
        let height = phys_h as u32;
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return false;
        }
        if frame.width != width || frame.height != height || !frame.is_valid() {
            return false;
        }
        let Some(size) = IntSize::from_wh(width, height) else {
            return false;
        };
        let pixels = std::mem::take(&mut frame.pixels);
        let Some(mut pixmap) = Pixmap::from_vec(pixels, size) else {
            return false;
        };
        let drawn = self.draw_region_items(
            list,
            &mut pixmap,
            width,
            height,
            0.0,
            0.0,
            scroll,
            scale,
            RenderPass::ScrollbarsOnly,
        );
        frame.pixels = pixmap.take();
        drawn
    }

    /// Physical-pixel bounds of all scrollbar tracks painted from `list`.
    ///
    /// Used to avoid seeding content-anchored scroll tiles from full frames
    /// that contain scrollbar overlay pixels.
    pub fn scrollbar_content_bounds(
        &self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> Option<Vec<(u32, u32, u32, u32)>> {
        if !list.has_scrollbar_items() {
            return Some(Vec::new());
        }
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return None;
        }
        let phys_w = (viewport.width * scale).ceil();
        let phys_h = (viewport.height * scale).ceil();
        if !phys_w.is_finite()
            || !phys_h.is_finite()
            || phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return None;
        }
        let width = phys_w as u32;
        let height = phys_h as u32;
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return None;
        }
        let scroll_x = if scroll.x.is_finite() { scroll.x } else { 0.0 };
        let scroll_y = if scroll.y.is_finite() { scroll.y } else { 0.0 };
        let e = -(scroll_x * scale);
        let f = -(scroll_y * scale);
        if !e.is_finite()
            || !f.is_finite()
            || e.abs() > MAX_TRANSLATION
            || f.abs() > MAX_TRANSLATION
        {
            return None;
        }
        let base_transform = Affine2D::new(scale, 0.0, 0.0, scale, e, f);
        let mut current_transform = base_transform;
        let mut transform_stack: Vec<Affine2D> = Vec::new();
        let mut current_clip: Option<Rect> = None;
        let mut clip_stack: Vec<Option<Rect>> = Vec::new();
        let mut viewports: Vec<ViewportState> = Vec::new();
        let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut iter_stack: Vec<(&[DisplayItem], usize)> = vec![(list.items(), 0)];
        while let Some((items, idx)) = iter_stack.last_mut() {
            if *idx >= items.len() {
                iter_stack.pop();
                continue;
            }
            let item = &items[*idx];
            *idx += 1;
            if let DisplayItem::SubList(sub) = item {
                iter_stack.push((sub.items(), 0));
                continue;
            }
            match item {
                DisplayItem::PushSticky {
                    normal_rect,
                    containing_rect,
                    insets,
                    viewport: sticky_viewport,
                } => {
                    transform_stack.push(current_transform);
                    let (viewport_size, effective) = match viewports.last() {
                        Some(vp) => (vp.viewport, vp.scroll),
                        None => (
                            *sticky_viewport,
                            effective_scroll(current_transform, 0.0, 0.0),
                        ),
                    };
                    let delta = compute_sticky_offset(
                        *normal_rect,
                        *containing_rect,
                        *insets,
                        viewport_size,
                        effective,
                    );
                    current_transform = current_transform * Affine2D::translate(delta.x, delta.y);
                }
                DisplayItem::PopSticky | DisplayItem::PopFixed | DisplayItem::PopTransform => {
                    current_transform = transform_stack.pop().unwrap_or(base_transform);
                }
                DisplayItem::PushFixed => {
                    transform_stack.push(current_transform);
                    let effective = match viewports.last() {
                        Some(vp) => vp.scroll,
                        None => effective_scroll(current_transform, 0.0, 0.0),
                    };
                    current_transform =
                        current_transform * Affine2D::translate(effective.x, effective.y);
                }
                DisplayItem::PushViewport { viewport, scroll } => {
                    transform_stack.push(current_transform);
                    let state = sanitize_viewport_state(*viewport, *scroll);
                    viewports.push(state);
                    current_transform =
                        current_transform * Affine2D::translate(-state.scroll.x, -state.scroll.y);
                }
                DisplayItem::PopViewport => {
                    if viewports.pop().is_some() {
                        current_transform = transform_stack.pop().unwrap_or(base_transform);
                    }
                }
                DisplayItem::PushTransform { matrix } => {
                    transform_stack.push(current_transform);
                    if transform_is_finite(*matrix) {
                        current_transform = current_transform * *matrix;
                    }
                }
                DisplayItem::PushClip { rect, .. } => {
                    clip_stack.push(current_clip);
                    let transformed = current_transform.transform_rect(*rect);
                    let clipped = if transformed.x.is_finite()
                        && transformed.y.is_finite()
                        && transformed.width.is_finite()
                        && transformed.height.is_finite()
                    {
                        Some(match current_clip {
                            Some(existing) => intersect_rects(existing, transformed),
                            None => transformed,
                        })
                    } else {
                        current_clip
                    };
                    current_clip = clipped;
                }
                DisplayItem::PopClip => {
                    current_clip = clip_stack.pop().flatten();
                }
                DisplayItem::Scrollbar { track, .. } => {
                    add_scrollbar_bounds(
                        &mut out,
                        current_transform.transform_rect(*track),
                        current_clip,
                        width,
                        height,
                    );
                }
                DisplayItem::ViewportScrollbar { track, .. } => {
                    let (_, fixed) = viewport_fixed_scroll(
                        current_transform,
                        viewports.last().copied(),
                        Point::new(scroll_x, scroll_y),
                        scale,
                    );
                    add_scrollbar_bounds(
                        &mut out,
                        fixed.transform_rect(*track),
                        current_clip,
                        width,
                        height,
                    );
                }
                _ => {}
            }
        }
        Some(out)
    }

    /// Draw a filtered overlay display list (sticky/fixed scopes plus their
    /// enclosing context) onto an opaque frame.
    ///
    /// `frame` must be an opaque straight-RGBA8 frame (alpha 255) matching
    /// the physical viewport size for `viewport` and `scale_factor`. Returns
    /// `false` without modifying the frame when the geometry is invalid.
    pub fn render_overlay_onto_opaque_frame(
        &mut self,
        frame: &mut RenderedFrame,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> bool {
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return false;
        }
        let phys_w = viewport.width * scale;
        let phys_h = viewport.height * scale;
        if !phys_w.is_finite() || !phys_h.is_finite() {
            return false;
        }
        let phys_w = phys_w.ceil();
        let phys_h = phys_h.ceil();
        if phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return false;
        }
        let width = phys_w as u32;
        let height = phys_h as u32;
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return false;
        }
        if frame.width != width || frame.height != height || !frame.is_valid() {
            return false;
        }
        let Some(size) = IntSize::from_wh(width, height) else {
            return false;
        };
        // Page frames are opaque, so straight RGBA equals premultiplied RGBA.
        let pixels = std::mem::take(&mut frame.pixels);
        let Some(mut pixmap) = Pixmap::from_vec(pixels, size) else {
            return false;
        };
        let drawn = self.draw_region_items(
            list,
            &mut pixmap,
            width,
            height,
            0.0,
            0.0,
            scroll,
            scale,
            RenderPass::All,
        );
        frame.pixels = pixmap.take();
        drawn
    }

    /// Render a filtered overlay display list into a cropped, reusable layer.
    ///
    /// Returns `None` for invalid geometry. The returned layer holds
    /// premultiplied RGBA pixels cropped to disjoint overlay bounds: fully
    /// opaque crops are cached as reusable parts, while mixed-alpha crops
    /// (translucent fills, shadows, opacity groups, antialiased text over
    /// transparent content) are recorded as `direct` regions and rendered
    /// onto the opaque frame from `list` for bit-exact blending. Composite
    /// with [`Rasterizer::composite_overlay_layer_with_list`].
    pub fn render_overlay_layer(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> Option<OverlayLayer> {
        let bounds = self.overlay_content_bounds(list, viewport, scroll, scale_factor)?;
        self.render_overlay_layer_with_bounds(list, viewport, scroll, scale_factor, bounds)
    }

    /// Like [`Rasterizer::render_overlay_layer`] with bounds already computed
    /// by [`Rasterizer::overlay_content_bounds`] (avoids a second overlay-list
    /// traversal when the caller already has them).
    pub fn render_overlay_layer_with_bounds(
        &mut self,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
        bounds: Vec<(u32, u32, u32, u32)>,
    ) -> Option<OverlayLayer> {
        let scale = sanitize_scale(scale_factor);
        let width_f = (viewport.width * scale).ceil();
        let height_f = (viewport.height * scale).ceil();
        if width_f < 1.0
            || height_f < 1.0
            || width_f > MAX_FRAME_DIMENSION as f32
            || height_f > MAX_FRAME_DIMENSION as f32
        {
            return None;
        }
        let width = width_f as u32;
        let height = height_f as u32;
        let mut rects = partition_overlay_bounds(bounds);
        if rects.is_empty() {
            return Some(OverlayLayer {
                width,
                height,
                parts: Vec::new(),
                direct: Vec::new(),
            });
        }
        rects.retain(|&(x0, y0, x1, y1)| x1 > x0 && y1 > y0 && x0 < width && y0 < height);
        if rects.is_empty() {
            return Some(OverlayLayer {
                width,
                height,
                parts: Vec::new(),
                direct: Vec::new(),
            });
        }
        let mut parts = Vec::with_capacity(rects.len());
        let mut direct: Vec<(i32, i32, u32, u32)> = Vec::new();
        for (x0, y0, x1, y1) in rects {
            let part_w = x1 - x0;
            let part_h = y1 - y0;
            let Some(mut pixmap) = Pixmap::new(part_w, part_h) else {
                continue;
            };
            let drawn = self.draw_region_items(
                list,
                &mut pixmap,
                part_w,
                part_h,
                x0 as f32,
                y0 as f32,
                scroll,
                scale,
                RenderPass::All,
            );
            if !drawn {
                return None;
            }
            let data = pixmap.data();
            let stride = part_w as usize * 4;
            let mut min_x = part_w;
            let mut min_y = part_h;
            let mut max_x = 0u32;
            let mut max_y = 0u32;
            for row in 0..part_h as usize {
                let row_data = &data[row * stride..(row + 1) * stride];
                for (col, px) in row_data.as_chunks::<4>().0.iter().enumerate() {
                    if px[3] != 0 {
                        let col = col as u32;
                        min_x = min_x.min(col);
                        max_x = max_x.max(col + 1);
                        min_y = min_y.min(row as u32);
                        max_y = max_y.max(row as u32 + 1);
                    }
                }
            }
            if min_x >= max_x || min_y >= max_y {
                continue;
            }
            let crop_w = max_x - min_x;
            let crop_h = max_y - min_y;
            let crop_stride = crop_w as usize * 4;
            let all_opaque = (min_y..max_y).all(|row| {
                let src_start = (row as usize * part_w as usize + min_x as usize) * 4;
                let src = &data[src_start..src_start + crop_stride];
                src.as_chunks::<4>().0.iter().all(|px| px[3] == 255)
            });
            let px = (x0 + min_x) as i32;
            let py = (y0 + min_y) as i32;
            if all_opaque {
                let mut pixels = Vec::with_capacity(crop_stride * crop_h as usize);
                for row in min_y..max_y {
                    let src_start = (row as usize * part_w as usize + min_x as usize) * 4;
                    pixels.extend_from_slice(&data[src_start..src_start + crop_stride]);
                }
                let Some(part_size) = IntSize::from_wh(crop_w, crop_h) else {
                    continue;
                };
                let Some(pixmap) = Pixmap::from_vec(pixels, part_size) else {
                    continue;
                };
                parts.push(OverlayLayerPart {
                    x: px,
                    y: py,
                    pixmap,
                });
                continue;
            }
            // Mixed-alpha content: cache opaque pixels as reusable parts and
            // keep only the mixed-alpha pixels (translucent shadows, glyph
            // antialiasing over transparent content, opacity groups) as
            // direct-render rectangles so blending stays bit-exact without
            // replaying the whole crop every scroll frame.
            let Some((opaque_rects, mixed_rects)) = decompose_overlay_regions(
                data,
                stride,
                min_x,
                min_y,
                max_x,
                max_y,
                MAX_OVERLAY_DECOMPOSED_RECTS,
            ) else {
                // Too fragmented to split cheaply: draw the whole crop
                // directly onto the opaque frame for exact sequential
                // blending.
                direct.push((px, py, crop_w, crop_h));
                continue;
            };
            for (rx0, ry0, rx1, ry1) in opaque_rects {
                let crop_w = rx1 - rx0;
                let crop_h = ry1 - ry0;
                let crop_stride = crop_w as usize * 4;
                let mut pixels = Vec::with_capacity(crop_stride * crop_h as usize);
                for row in ry0..ry1 {
                    let src_start = row as usize * stride + rx0 as usize * 4;
                    pixels.extend_from_slice(&data[src_start..src_start + crop_stride]);
                }
                let Some(part_size) = IntSize::from_wh(crop_w, crop_h) else {
                    continue;
                };
                let Some(pixmap) = Pixmap::from_vec(pixels, part_size) else {
                    continue;
                };
                parts.push(OverlayLayerPart {
                    x: (x0 + rx0) as i32,
                    y: (y0 + ry0) as i32,
                    pixmap,
                });
            }
            for (rx0, ry0, rx1, ry1) in mixed_rects {
                direct.push(((x0 + rx0) as i32, (y0 + ry0) as i32, rx1 - rx0, ry1 - ry0));
            }
        }
        Some(OverlayLayer {
            width,
            height,
            parts,
            direct,
        })
    }

    /// Composite a cached overlay layer onto an opaque straight-RGBA8 frame.
    ///
    /// Returns `false` without modifying the frame when the geometry does not
    /// match. Opaque overlay parts are copied directly; mixed-alpha parts are
    /// blended with tiny-skia over their cropped bounds.
    pub fn composite_overlay_layer(
        &mut self,
        frame: &mut RenderedFrame,
        layer: &OverlayLayer,
    ) -> bool {
        if frame.width != layer.width || frame.height != layer.height || !frame.is_valid() {
            return false;
        }
        if !layer.direct.is_empty() {
            // Mixed-alpha regions need the overlay display list for exact
            // direct rendering; callers with the list use
            // [`Rasterizer::composite_overlay_layer_with_list`].
            return false;
        }
        composite_opaque_overlay_parts(frame, layer)
    }

    /// Composite a cached overlay layer onto an opaque frame, drawing any
    /// mixed-alpha regions directly from `list` so results are bit-identical
    /// to a full render.
    pub fn composite_overlay_layer_with_list(
        &mut self,
        frame: &mut RenderedFrame,
        layer: &OverlayLayer,
        list: &DisplayList,
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> bool {
        if frame.width != layer.width || frame.height != layer.height || !frame.is_valid() {
            return false;
        }
        for &(x, y, w, h) in &layer.direct {
            if !self.render_overlay_region_onto_opaque_frame(
                frame,
                list,
                (x, y, w, h),
                viewport,
                scroll,
                scale_factor,
            ) {
                return false;
            }
        }
        composite_opaque_overlay_parts(frame, layer)
    }

    /// Draw an overlay display list directly onto one cropped region of an
    /// opaque frame, starting from the frame's existing pixels.
    #[allow(clippy::too_many_arguments)]
    fn render_overlay_region_onto_opaque_frame(
        &mut self,
        frame: &mut RenderedFrame,
        list: &DisplayList,
        region: (i32, i32, u32, u32),
        viewport: Size,
        scroll: Point,
        scale_factor: f32,
    ) -> bool {
        let (x, y, w, h) = region;
        if w == 0 || h == 0 {
            return true;
        }
        let scale = sanitize_scale(scale_factor);
        if !viewport.width.is_finite()
            || !viewport.height.is_finite()
            || viewport.width <= 0.0
            || viewport.height <= 0.0
        {
            return false;
        }
        let phys_w = (viewport.width * scale).ceil();
        let phys_h = (viewport.height * scale).ceil();
        if !phys_w.is_finite()
            || !phys_h.is_finite()
            || phys_w < 1.0
            || phys_h < 1.0
            || phys_w > MAX_FRAME_DIMENSION as f32
            || phys_h > MAX_FRAME_DIMENSION as f32
        {
            return false;
        }
        if frame.width != phys_w as u32 || frame.height != phys_h as u32 || !frame.is_valid() {
            return false;
        }
        let Some(dst_x) = usize::try_from(x).ok() else {
            return false;
        };
        let Some(dst_y) = usize::try_from(y).ok() else {
            return false;
        };
        let w_usize = w as usize;
        let h_usize = h as usize;
        if dst_x + w_usize > frame.width as usize || dst_y + h_usize > frame.height as usize {
            return false;
        }
        let Some(size) = IntSize::from_wh(w, h) else {
            return false;
        };
        let mut pixels = Vec::with_capacity(w_usize.saturating_mul(h_usize).saturating_mul(4));
        let stride = frame.width as usize * 4;
        for row in 0..h_usize {
            let start = (dst_y + row) * stride + dst_x * 4;
            let Some(src) = frame.pixels.get(start..start + w_usize * 4) else {
                return false;
            };
            pixels.extend_from_slice(src);
        }
        let Some(mut pixmap) = Pixmap::from_vec(pixels, size) else {
            return false;
        };
        let drawn = self.draw_region_items(
            list,
            &mut pixmap,
            w,
            h,
            x as f32,
            y as f32,
            scroll,
            scale,
            RenderPass::All,
        );
        if !drawn {
            return false;
        }
        let data = pixmap.take();
        for row in 0..h_usize {
            let start = (dst_y + row) * stride + dst_x * 4;
            let Some(dst) = frame
                .pixels
                .get_mut(start..start + w_usize.saturating_mul(4))
            else {
                return false;
            };
            let src_start = row * w_usize * 4;
            dst.copy_from_slice(&data[src_start..src_start + w_usize * 4]);
        }
        true
    }
    #[allow(clippy::too_many_arguments)]
    fn render_region_pixels_pass(
        &mut self,
        list: &DisplayList,
        origin: (u32, u32),
        size: (u32, u32),
        scroll: Point,
        scale_factor: f32,
        clear_color: Color,
        pass: RenderPass,
        pixels: Option<Vec<u8>>,
    ) -> RenderedFrame {
        let scale = sanitize_scale(scale_factor);
        let (width, height) = size;
        if width == 0 || height == 0 || width > MAX_FRAME_DIMENSION || height > MAX_FRAME_DIMENSION
        {
            return self.empty_frame(scale);
        }
        if (width as usize).saturating_mul(height as usize) > MAX_FRAME_PIXELS {
            return self.empty_frame(scale);
        }
        let offset_x = origin.0 as f32;
        let offset_y = origin.1 as f32;
        if !offset_x.is_finite()
            || !offset_y.is_finite()
            || offset_x.abs() > MAX_TRANSLATION
            || offset_y.abs() > MAX_TRANSLATION
        {
            return self.clear_frame(width, height, scale, clear_color);
        }
        self.render_region(
            list,
            width,
            height,
            offset_x,
            offset_y,
            scroll,
            scale,
            clear_color,
            false,
            pass,
            pixels,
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
                self.finish_frame(pixmap, width, height, scale, true, clear_color.a == 255)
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
        opaque_clear: bool,
    ) -> RenderedFrame {
        let pixels = if opaque_clear {
            pixmap.take()
        } else {
            demultiply_pixels(pixmap.take())
        };
        let capacity = pixels.capacity();
        let frame = RenderedFrame::new(width, height, scale, pixels);
        self.stats.frames_rendered = self.stats.frames_rendered.saturating_add(1);
        if tile {
            self.stats.tiles_rendered = self.stats.tiles_rendered.saturating_add(1);
        }
        self.stats.last_frame_bytes = capacity;
        self.stats.glyph_cache_bytes = self.glyph_cache_bytes;
        self.stats.image_cache_bytes = self.images.estimated_bytes();
        self.stats.scaled_image_cache_bytes = self.scaled_images.estimated_bytes();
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
        pass: RenderPass,
        pixels: Option<Vec<u8>>,
    ) -> RenderedFrame {
        let Some(size) = IntSize::from_wh(width, height) else {
            return self.empty_frame(scale);
        };
        let pixmap = match pixels {
            Some(pixels) => Pixmap::from_vec(pixels, size),
            None => Pixmap::new(width, height),
        };
        let Some(mut pixmap) = pixmap else {
            return self.empty_frame(scale);
        };
        pixmap.fill(to_skia_color(clear_color, 1.0));
        self.draw_region_items(
            list,
            &mut pixmap,
            width,
            height,
            offset_x,
            offset_y,
            scroll,
            scale,
            pass,
        );
        if pass == RenderPass::All && list.has_scrollbar_items() {
            self.draw_region_items(
                list,
                &mut pixmap,
                width,
                height,
                offset_x,
                offset_y,
                scroll,
                scale,
                RenderPass::ScrollbarsOnly,
            );
        }
        self.finish_frame(pixmap, width, height, scale, tile, clear_color.a == 255)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_region_items(
        &mut self,
        list: &DisplayList,
        pixmap: &mut Pixmap,
        width: u32,
        height: u32,
        offset_x: f32,
        offset_y: f32,
        scroll: Point,
        scale: f32,
        pass: RenderPass,
    ) -> bool {
        let scroll_x = if scroll.x.is_finite() { scroll.x } else { 0.0 };
        let scroll_y = if scroll.y.is_finite() { scroll.y } else { 0.0 };
        let e = -(scroll_x * scale) - offset_x;
        let f = -(scroll_y * scale) - offset_y;
        if !e.is_finite()
            || !f.is_finite()
            || e.abs() > MAX_TRANSLATION
            || f.abs() > MAX_TRANSLATION
        {
            return false;
        }

        let base_transform = Affine2D::new(scale, 0.0, 0.0, scale, e, f);
        let mut current_transform = base_transform;
        let mut current_opacity = 1.0f32;
        let mut current_clip = ClipState::full(width, height);
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.transform_stack.clear();
        scratch.opacity_stack.clear();
        scratch.clip_stack.clear();
        scratch.viewports.clear();
        let mut skip_depth = 0u32;

        let mut stats = std::mem::take(&mut self.stats);
        self.draw_items_slice(
            list,
            pixmap,
            width,
            height,
            base_transform,
            offset_x,
            offset_y,
            scroll,
            scale,
            pass,
            &mut current_transform,
            &mut current_opacity,
            &mut current_clip,
            &mut scratch,
            &mut skip_depth,
            &mut stats,
        );
        self.stats = stats;
        self.enforce_glyph_budget();
        self.scratch = scratch;
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_items_slice(
        &mut self,
        list: &DisplayList,
        pixmap: &mut Pixmap,
        width: u32,
        height: u32,
        base_transform: Affine2D,
        offset_x: f32,
        offset_y: f32,
        scroll: Point,
        scale: f32,
        pass: RenderPass,
        current_transform: &mut Affine2D,
        current_opacity: &mut f32,
        current_clip: &mut ClipState,
        scratch: &mut Scratch,
        skip_depth: &mut u32,
        stats: &mut RasterStats,
    ) {
        let items = list.items();
        let jumps = list.pop_clip_jumps();
        let scrollbar_prefix =
            (pass == RenderPass::ScrollbarsOnly).then(|| list.scrollbar_prefix());
        let mut idx = 0usize;
        while idx < items.len() {
            let item = &items[idx];
            let next_idx = idx + 1;
            idx = next_idx;
            if pass == RenderPass::StaticOnly {
                match item {
                    DisplayItem::PushSticky { .. } | DisplayItem::PushFixed => {
                        *skip_depth = skip_depth.saturating_add(1);
                        continue;
                    }
                    DisplayItem::PopSticky | DisplayItem::PopFixed => {
                        *skip_depth = skip_depth.saturating_sub(1);
                        continue;
                    }
                    DisplayItem::Scrollbar { .. } | DisplayItem::ViewportScrollbar { .. } => {
                        continue;
                    }
                    _ if *skip_depth > 0 => continue,
                    _ => {}
                }
            }
            if let DisplayItem::SubList(sub) = item {
                if pass == RenderPass::ScrollbarsOnly && !sub.has_scrollbar_items() {
                    continue;
                }
                if !current_clip.is_empty() {
                    self.draw_items_slice(
                        sub,
                        pixmap,
                        width,
                        height,
                        base_transform,
                        offset_x,
                        offset_y,
                        scroll,
                        scale,
                        pass,
                        current_transform,
                        current_opacity,
                        current_clip,
                        scratch,
                        skip_depth,
                        stats,
                    );
                }
                continue;
            }
            match item {
                DisplayItem::PushSticky {
                    normal_rect,
                    containing_rect,
                    insets,
                    viewport,
                } => {
                    scratch.transform_stack.push(*current_transform);
                    let (viewport_size, effective) = match scratch.viewports.last() {
                        Some(vp) => (vp.viewport, vp.scroll),
                        None => (
                            *viewport,
                            effective_scroll(*current_transform, offset_x, offset_y),
                        ),
                    };
                    let delta = compute_sticky_offset(
                        *normal_rect,
                        *containing_rect,
                        *insets,
                        viewport_size,
                        effective,
                    );
                    *current_transform = *current_transform * Affine2D::translate(delta.x, delta.y);
                }
                DisplayItem::PopSticky => {
                    *current_transform = scratch.transform_stack.pop().unwrap_or(base_transform);
                }
                DisplayItem::PushFixed => {
                    scratch.transform_stack.push(*current_transform);
                    let effective = match scratch.viewports.last() {
                        Some(vp) => vp.scroll,
                        None => effective_scroll(*current_transform, offset_x, offset_y),
                    };
                    *current_transform =
                        *current_transform * Affine2D::translate(effective.x, effective.y);
                }
                DisplayItem::PopFixed => {
                    *current_transform = scratch.transform_stack.pop().unwrap_or(base_transform);
                }
                DisplayItem::PushViewport {
                    viewport,
                    scroll: vp_scroll,
                } => {
                    scratch.transform_stack.push(*current_transform);
                    let state = sanitize_viewport_state(*viewport, *vp_scroll);
                    scratch.viewports.push(state);
                    *current_transform =
                        *current_transform * Affine2D::translate(-state.scroll.x, -state.scroll.y);
                }
                DisplayItem::PopViewport => {
                    if scratch.viewports.pop().is_some() {
                        *current_transform =
                            scratch.transform_stack.pop().unwrap_or(base_transform);
                    }
                }
                DisplayItem::DrawFrame { .. } | DisplayItem::SubList(_) => {}
                DisplayItem::PushClip {
                    rect,
                    border_radius,
                } => {
                    // Fast O(1) skip when the clip is already empty or this clip's
                    // axis-aligned bounds do not intersect the current clip region.
                    let jump = jumps.get(idx - 1).copied().unwrap_or(u32::MAX);
                    if let Some(prefix) = scrollbar_prefix
                        && jump != u32::MAX
                        && let Some(end) = prefix.get(jump as usize).copied()
                        && end == prefix.get(idx).copied().unwrap_or(u32::MAX)
                    {
                        // ScrollbarsOnly: no scrollbar item inside this clip
                        // subtree, so skip it without allocating a clip mask.
                        idx = jump as usize;
                        continue;
                    }
                    if current_clip.is_empty() && jump != u32::MAX && (jump as usize) <= items.len()
                    {
                        idx = jump as usize;
                        continue;
                    }
                    let (next_clip, mask_bytes) = push_clip_state(
                        current_clip,
                        *rect,
                        *border_radius,
                        *current_transform,
                        width,
                        height,
                    );
                    if next_clip.is_empty() && jump != u32::MAX && (jump as usize) <= items.len() {
                        idx = jump as usize;
                        continue;
                    }
                    if mask_bytes > 0 {
                        stats.clip_masks_allocated = stats.clip_masks_allocated.saturating_add(1);
                        stats.clip_mask_bytes_allocated =
                            stats.clip_mask_bytes_allocated.saturating_add(mask_bytes);
                    }
                    scratch.clip_stack.push(current_clip.clone());
                    *current_clip = next_clip;
                }
                DisplayItem::PopClip => {
                    *current_clip = scratch
                        .clip_stack
                        .pop()
                        .unwrap_or_else(|| ClipState::full(width, height));
                }
                DisplayItem::PushOpacity { alpha } => {
                    let factor = if alpha.is_finite() {
                        alpha.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    scratch.opacity_stack.push(*current_opacity);
                    *current_opacity *= factor;
                }
                DisplayItem::PopOpacity => {
                    *current_opacity = scratch.opacity_stack.pop().unwrap_or(1.0);
                }
                DisplayItem::PushMask { rect, layers } => {
                    let (next_clip, mask_bytes) = self.push_mask_clip(
                        current_clip,
                        *rect,
                        layers,
                        *current_transform,
                        width,
                        height,
                    );
                    if mask_bytes > 0 {
                        stats.clip_masks_allocated = stats.clip_masks_allocated.saturating_add(1);
                        stats.clip_mask_bytes_allocated =
                            stats.clip_mask_bytes_allocated.saturating_add(mask_bytes);
                    }
                    scratch.clip_stack.push(current_clip.clone());
                    *current_clip = next_clip;
                }
                DisplayItem::PopMask => {
                    *current_clip = scratch
                        .clip_stack
                        .pop()
                        .unwrap_or_else(|| ClipState::full(width, height));
                }
                DisplayItem::PushTransform { matrix } => {
                    scratch.transform_stack.push(*current_transform);
                    if transform_is_finite(*matrix) {
                        *current_transform = *current_transform * *matrix;
                    }
                }
                DisplayItem::PopTransform => {
                    *current_transform = scratch.transform_stack.pop().unwrap_or(base_transform);
                }
                DisplayItem::Scrollbar {
                    axis,
                    track,
                    port,
                    max_scroll,
                    scroll: item_scroll,
                } => {
                    if pass == RenderPass::ScrollbarsOnly {
                        draw_scrollbar_rects(
                            pixmap,
                            scratch,
                            *axis,
                            *track,
                            *port,
                            *max_scroll,
                            *item_scroll,
                            *current_transform,
                            *current_opacity,
                            current_clip,
                        );
                        stats.items_drawn = stats.items_drawn.saturating_add(1);
                    }
                }
                DisplayItem::ViewportScrollbar {
                    axis,
                    track,
                    port,
                    max_scroll,
                } => {
                    if pass == RenderPass::ScrollbarsOnly {
                        let (current_scroll, fixed_transform) = viewport_fixed_scroll(
                            *current_transform,
                            scratch.viewports.last().copied(),
                            scroll,
                            scale,
                        );
                        let axis_scroll = axis.scroll_component(current_scroll);
                        draw_scrollbar_rects(
                            pixmap,
                            scratch,
                            *axis,
                            *track,
                            *port,
                            *max_scroll,
                            axis_scroll,
                            fixed_transform,
                            *current_opacity,
                            current_clip,
                        );
                        stats.items_drawn = stats.items_drawn.saturating_add(1);
                    }
                }
                _ if pass == RenderPass::ScrollbarsOnly => {}
                DisplayItem::FillRect {
                    rect,
                    color,
                    border_radius,
                } => {
                    if bounds_intersect_viewport(*rect, *current_transform, width, height, 2.0) {
                        fill_logical_rect(
                            pixmap,
                            scratch,
                            *rect,
                            *border_radius,
                            *color,
                            *current_transform,
                            *current_opacity,
                            current_clip,
                        );
                    }
                    stats.items_drawn = stats.items_drawn.saturating_add(1);
                }
                DisplayItem::FillGradient {
                    rect,
                    border_radius,
                    gradient,
                } => {
                    if bounds_intersect_viewport(*rect, *current_transform, width, height, 2.0) {
                        fill_logical_gradient(
                            pixmap,
                            scratch,
                            *rect,
                            *border_radius,
                            gradient,
                            *current_transform,
                            *current_opacity,
                            current_clip,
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
                    if bounds_intersect_viewport(expanded, *current_transform, width, height, 2.0) {
                        draw_stroke_border(
                            pixmap,
                            scratch,
                            *rect,
                            *widths,
                            *colors,
                            *styles,
                            *radii,
                            *current_transform,
                            *current_opacity,
                            current_clip,
                            stats,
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
                    draw_box_shadow_item(
                        pixmap,
                        scratch,
                        *rect,
                        *offset,
                        *blur,
                        *spread,
                        *color,
                        *inset,
                        BorderRadii::ZERO,
                        *current_transform,
                        *current_opacity,
                        current_clip,
                    );
                    stats.items_drawn = stats.items_drawn.saturating_add(1);
                }
                DisplayItem::BoxShadowRounded {
                    rect,
                    offset,
                    blur,
                    spread,
                    color,
                    inset,
                    border_radius,
                } => {
                    draw_box_shadow_item(
                        pixmap,
                        scratch,
                        *rect,
                        *offset,
                        *blur,
                        *spread,
                        *color,
                        *inset,
                        *border_radius,
                        *current_transform,
                        *current_opacity,
                        current_clip,
                    );
                    stats.items_drawn = stats.items_drawn.saturating_add(1);
                }
                DisplayItem::DrawText {
                    origin,
                    text,
                    style,
                } => {
                    if text_maybe_visible(*origin, text, style, *current_transform, width, height) {
                        self.draw_text(
                            pixmap,
                            scratch,
                            *origin,
                            text,
                            style,
                            *current_transform,
                            *current_opacity,
                            current_clip,
                            stats,
                        );
                    }
                }
                DisplayItem::DrawImage {
                    dest,
                    image_id,
                    sampling,
                } => {
                    self.draw_image(
                        pixmap,
                        *dest,
                        *image_id,
                        *sampling,
                        *current_transform,
                        *current_opacity,
                        current_clip,
                        stats,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        pixmap: &mut Pixmap,
        scratch: &mut Scratch,
        origin: Point,
        text: &str,
        style: &TextStyle,
        transform: Affine2D,
        opacity: f32,
        clip: &ClipState,
        stats: &mut RasterStats,
    ) {
        if text.is_empty()
            || !origin.x.is_finite()
            || !origin.y.is_finite()
            || !transform_is_finite(transform)
            || clip.is_empty()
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
        if effective_opacity <= 0.0 {
            return;
        }
        let Some(scale_est) = linear_scale(transform) else {
            return;
        };
        if !scale_est.is_finite() || scale_est <= 0.0 {
            return;
        }
        let Some((shaped, cache_hit)) = self.text.shape_for_draw(text, style) else {
            return;
        };
        if cache_hit {
            stats.text_shape_cache_hits = stats.text_shape_cache_hits.saturating_add(1);
        } else {
            stats.text_shapes = stats.text_shapes.saturating_add(1);
        }

        stats.text_runs = stats.text_runs.saturating_add(1);
        let pixmap_w = pixmap.width();
        let pixmap_h = pixmap.height();
        let clip_x0 = i32::try_from(clip.bounds.x0).unwrap_or(i32::MAX);
        let clip_y0 = i32::try_from(clip.bounds.y0).unwrap_or(i32::MAX);
        let clip_x1 = i32::try_from(clip.bounds.x1).unwrap_or(i32::MAX);
        let clip_y1 = i32::try_from(clip.bounds.y1).unwrap_or(i32::MAX);
        let alpha_u8 = (f32::from(style.color.a) * effective_opacity)
            .round()
            .clamp(0.0, 255.0) as u8;
        let sr = premultiply_u8(style.color.r, alpha_u8);
        let sg = premultiply_u8(style.color.g, alpha_u8);
        let sb = premultiply_u8(style.color.b, alpha_u8);
        let has_mask = clip.mask.is_some();
        let glyphs_before = self.glyph_cache.image_cache.len();
        let mut added_glyph_bytes = 0usize;

        {
            let Some(font_system) = self.text.font_system_mut() else {
                return;
            };
            let glyph_cache = &mut self.glyph_cache;
            let mut first_line_y: Option<f32> = None;
            for run in shaped.runs.iter() {
                // `run.line_y` is measured from the top of the text block;
                // DrawText specifies the baseline of the first line, so
                // subsequent lines are offset relative to it.
                let first_y = *first_line_y.get_or_insert(run.line_y);
                let line_delta = run.line_y - first_y;
                let baseline_y = origin.y + line_delta;
                let ascent = (run.line_y - run.line_top).max(style.font_size * 0.5);
                let run_width = run.line_w.max(0.0);
                for glyph in run.glyphs.iter() {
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
                        glyph.cache_key.font_id,
                        glyph.cache_key.glyph_id,
                        physical_size,
                        (phys.x, phys.y),
                        glyph.cache_key.font_weight,
                        glyph.cache_key.flags,
                    );
                    let before_len = glyph_cache.image_cache.len();
                    let before_cap = glyph_cache.image_cache.capacity();
                    if let Some(image) = glyph_cache.get_image(font_system, cache_key) {
                        let gl = image.placement.left;
                        let gt = image.placement.top;
                        let gw = image.placement.width as usize;
                        let gh = image.placement.height as usize;
                        let gx0 = gx.saturating_add(gl);
                        let gy0 = gy.saturating_sub(gt);
                        let dst_x0 = gx0.max(0).max(clip_x0);
                        let dst_y0 = gy0.max(0).max(clip_y0);
                        let dst_x1 = gx0
                            .saturating_add(gw as i32)
                            .min(pixmap_w as i32)
                            .min(clip_x1);
                        let dst_y1 = gy0
                            .saturating_add(gh as i32)
                            .min(pixmap_h as i32)
                            .min(clip_y1);
                        if dst_x0 < dst_x1 && dst_y0 < dst_y1 {
                            match image.content {
                                cosmic_text::SwashContent::Mask => {
                                    if alpha_u8 > 0 {
                                        let data = pixmap.data_mut();
                                        let src_data = &image.data;
                                        for py in dst_y0..dst_y1 {
                                            let sy = (py - gy0) as usize;
                                            let src_row = sy * gw;
                                            let dst_row = py as usize * pixmap_w as usize;
                                            for px in dst_x0..dst_x1 {
                                                let sx = (px - gx0) as usize;
                                                let cov = src_data[src_row + sx];
                                                if cov == 0 {
                                                    continue;
                                                }
                                                let cov_final = if has_mask {
                                                    premultiply_u8(
                                                        cov,
                                                        (clip.coverage_at(px as u32, py as u32)
                                                            * 255.0)
                                                            .round()
                                                            .clamp(0.0, 255.0)
                                                            as u8,
                                                    )
                                                } else {
                                                    cov
                                                };
                                                if cov_final == 0 {
                                                    continue;
                                                }
                                                let di = (dst_row + px as usize) * 4;
                                                blend_axis_pixel(
                                                    &mut data[di..di + 4],
                                                    style.color.r,
                                                    style.color.g,
                                                    style.color.b,
                                                    sr,
                                                    sg,
                                                    sb,
                                                    alpha_u8,
                                                    cov_final,
                                                );
                                            }
                                        }
                                    }
                                }
                                cosmic_text::SwashContent::Color => {
                                    let src_data = &image.data;
                                    for py in dst_y0..dst_y1 {
                                        let sy = (py - gy0) as usize;
                                        for px in dst_x0..dst_x1 {
                                            let sx = (px - gx0) as usize;
                                            let si = (sy * gw + sx) * 4;
                                            if si + 3 < src_data.len() {
                                                let a = src_data[si + 3];
                                                if a > 0 {
                                                    composite_straight(
                                                        pixmap,
                                                        px as u32,
                                                        py as u32,
                                                        src_data[si],
                                                        src_data[si + 1],
                                                        src_data[si + 2],
                                                        a,
                                                        effective_opacity,
                                                        clip,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                                cosmic_text::SwashContent::SubpixelMask => {
                                    let src_data = &image.data;
                                    for py in dst_y0..dst_y1 {
                                        let sy = (py - gy0) as usize;
                                        for px in dst_x0..dst_x1 {
                                            let sx = (px - gx0) as usize;
                                            let si = (sy * gw + sx) * 4;
                                            if si + 2 < src_data.len() {
                                                let avg = ((u16::from(src_data[si])
                                                    + u16::from(src_data[si + 1])
                                                    + u16::from(src_data[si + 2]))
                                                    / 3)
                                                    as u8;
                                                if avg > 0 {
                                                    let a = premultiply_u8(style.color.a, avg);
                                                    composite_straight(
                                                        pixmap,
                                                        px as u32,
                                                        py as u32,
                                                        style.color.r,
                                                        style.color.g,
                                                        style.color.b,
                                                        a,
                                                        effective_opacity,
                                                        clip,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let after_len = glyph_cache.image_cache.len();
                    let after_cap = glyph_cache.image_cache.capacity();
                    let mut delta = after_cap.saturating_sub(before_cap).saturating_mul(96);
                    if after_len > before_len
                        && let Some(Some(image)) = glyph_cache.image_cache.get(&cache_key)
                    {
                        delta = delta
                            .saturating_add(image.data.capacity().max(image.data.len()))
                            .saturating_add(std::mem::size_of::<cosmic_text::SwashImage>())
                            .saturating_add(64);
                    }
                    added_glyph_bytes = added_glyph_bytes.saturating_add(delta);
                }
                if !style.decoration.is_empty() && run_width > 0.0 {
                    let thickness = (style.font_size / 16.0).max(1.0);
                    let mut draw_line = |y: f32| {
                        if y.is_finite() {
                            fill_logical_rect(
                                pixmap,
                                scratch,
                                Rect::new(origin.x, y, run_width, thickness),
                                BorderRadii::ZERO,
                                style.color,
                                transform,
                                opacity,
                                clip,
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

        self.glyph_cache_bytes = self.glyph_cache_bytes.saturating_add(added_glyph_bytes);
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
        clip: &ClipState,
        stats: &mut RasterStats,
    ) {
        if !rect_is_valid(dest) || !transform_is_finite(transform) || clip.is_empty() {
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
        let x0 = (bounds.x.floor() as i64)
            .clamp(0, pixmap_w)
            .max(i64::from(clip.bounds.x0));
        let y0 = (bounds.y.floor() as i64)
            .clamp(0, pixmap_h)
            .max(i64::from(clip.bounds.y0));
        let x1 = (bounds.right().ceil() as i64)
            .clamp(0, pixmap_w)
            .min(i64::from(clip.bounds.x1));
        let y1 = (bounds.bottom().ceil() as i64)
            .clamp(0, pixmap_h)
            .min(i64::from(clip.bounds.y1));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let Some(inverse) = invert_affine(transform) else {
            return;
        };

        let images = &mut self.images;
        let scaled_images = &mut self.scaled_images;
        let Some((image, version)) = images.get_with_version(image_id) else {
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

        // Common axis-aligned, positive-scale case: sample into a cached
        // physical-resolution buffer keyed by image version, destination
        // size and subpixel phase. Integer translations (scrolling) reuse it.
        if transform.b == 0.0 && transform.c == 0.0 && transform.a > 0.0 && transform.d > 0.0 {
            let dx0 = transform.e + transform.a * dest.x;
            let dy0 = transform.f + transform.d * dest.y;
            let dw = transform.a * dest.width;
            let dh = transform.d * dest.height;
            if dx0.is_finite()
                && dy0.is_finite()
                && dw.is_finite()
                && dh.is_finite()
                && dw > 0.0
                && dh > 0.0
            {
                let origin_x = dx0.floor();
                let origin_y = dy0.floor();
                let width_f = (dx0 + dw).ceil() - origin_x;
                let height_f = (dy0 + dh).ceil() - origin_y;
                if width_f > 0.0
                    && height_f > 0.0
                    && width_f <= MAX_FRAME_DIMENSION as f32
                    && height_f <= MAX_FRAME_DIMENSION as f32
                    && origin_x.abs() <= 1.0e9
                    && origin_y.abs() <= 1.0e9
                {
                    let width = width_f as u32;
                    let height = height_f as u32;
                    let pixel_count = (width as usize).saturating_mul(height as usize);
                    if pixel_count <= MAX_FRAME_PIXELS {
                        let phase_x = dx0 - origin_x;
                        let phase_y = dy0 - origin_y;
                        let key = ScaledImageKey {
                            image_id,
                            version,
                            dest_width_bits: dw.to_bits(),
                            dest_height_bits: dh.to_bits(),
                            phase_x_bits: phase_x.to_bits(),
                            phase_y_bits: phase_y.to_bits(),
                            sampling,
                        };
                        if let Some(entry) = scaled_images.get(key) {
                            stats.scaled_image_cache_hits =
                                stats.scaled_image_cache_hits.saturating_add(1);
                            draw_scaled_entry(
                                pixmap,
                                entry,
                                origin_x as i64,
                                origin_y as i64,
                                opacity,
                                clip,
                            );
                            stats.images_drawn = stats.images_drawn.saturating_add(1);
                            stats.items_drawn = stats.items_drawn.saturating_add(1);
                            return;
                        }
                        stats.scaled_image_cache_misses =
                            stats.scaled_image_cache_misses.saturating_add(1);
                        if let Some(entry_bytes) = scaled_entry_bytes(width, height)
                            && entry_bytes <= scaled_images.budget()
                            && let Some((pixels, opaque)) = build_scaled_pixels(
                                image, width, height, phase_x, phase_y, dw, dh, sampling,
                            )
                        {
                            scaled_images.insert(key, width, height, pixels, opaque);
                            if let Some(entry) = scaled_images.get(key) {
                                draw_scaled_entry(
                                    pixmap,
                                    entry,
                                    origin_x as i64,
                                    origin_y as i64,
                                    opacity,
                                    clip,
                                );
                                stats.images_drawn = stats.images_drawn.saturating_add(1);
                                stats.items_drawn = stats.items_drawn.saturating_add(1);
                                return;
                            }
                        }
                    }
                }
            }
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
                    pixmap, x as u32, y as u32, src[0], src[1], src[2], src[3], opacity, clip,
                );
            }
        }
        stats.images_drawn = stats.images_drawn.saturating_add(1);
        stats.items_drawn = stats.items_drawn.saturating_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_mask_clip(
        &mut self,
        current: &ClipState,
        rect: Rect,
        layers: &[MaskLayer],
        transform: Affine2D,
        width: u32,
        height: u32,
    ) -> (ClipState, u64) {
        if !rect_is_valid(rect) || !transform_is_finite(transform) || current.is_empty() {
            return (ClipState::empty(), 0);
        }
        let physical = transform.transform_rect(rect);
        if !physical.x.is_finite()
            || !physical.y.is_finite()
            || !physical.right().is_finite()
            || !physical.bottom().is_finite()
        {
            return (ClipState::empty(), 0);
        }
        let physical =
            PhysicalRect::new(physical.x, physical.y, physical.right(), physical.bottom())
                .intersect(PhysicalRect::from_viewport(width, height));
        if physical.is_empty() {
            return (ClipState::empty(), 0);
        }
        let new_rect = current.rect.intersect(physical);
        if new_rect.is_empty() {
            return (ClipState::empty(), 0);
        }
        let bounds = current
            .bounds
            .intersect(new_rect.pixel_bounds(width, height));
        if bounds.is_empty() {
            return (ClipState::empty(), 0);
        }
        let mw = bounds.width();
        let mh = bounds.height();
        let Some(len) = (mw as usize).checked_mul(mh as usize) else {
            return (ClipState::empty(), 0);
        };
        if len == 0 || len > MAX_FRAME_PIXELS {
            return (ClipState::empty(), 0);
        }
        let mut data = vec![0u8; len];
        let Some(inverse) = invert_affine(transform) else {
            return (ClipState::empty(), 0);
        };
        for layer in layers {
            if layer.tiles.is_empty() {
                continue;
            }
            let Some((image, _)) = self.images.get_with_version(layer.image_id) else {
                continue;
            };
            let iw = image.width as usize;
            let ih = image.height as usize;
            let Some(expected) = iw.checked_mul(ih).and_then(|count| count.checked_mul(4)) else {
                continue;
            };
            if iw == 0 || ih == 0 || image.pixels.len() < expected {
                continue;
            }
            for y in bounds.y0..bounds.y1 {
                let cy = y as f32 + 0.5;
                let row = (y - bounds.y0) as usize * mw as usize;
                for x in bounds.x0..bounds.x1 {
                    let cx = x as f32 + 0.5;
                    let local = inverse.transform_point(Point::new(cx, cy));
                    let mut layer_alpha = 0.0f32;
                    for tile in &layer.tiles {
                        if !rect_is_valid(*tile)
                            || local.x < tile.x
                            || local.x >= tile.right()
                            || local.y < tile.y
                            || local.y >= tile.bottom()
                        {
                            continue;
                        }
                        let u = ((local.x - tile.x) / tile.width).clamp(0.0, 1.0);
                        let v = ((local.y - tile.y) / tile.height).clamp(0.0, 1.0);
                        let sampled = match layer.sampling {
                            ImageSampling::Nearest => sample_nearest(image, u, v),
                            ImageSampling::Linear => sample_bilinear(image, u, v),
                        };
                        layer_alpha = layer_alpha.max((sampled[3] / 255.0).clamp(0.0, 1.0));
                    }
                    if layer_alpha <= 0.0 {
                        continue;
                    }
                    let idx = row + (x - bounds.x0) as usize;
                    let combined = (f32::from(data[idx]) / 255.0 + layer_alpha).min(1.0);
                    data[idx] = (combined * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        if let Some(parent) = current.mask.as_deref() {
            for y in bounds.y0..bounds.y1 {
                let row = (y - bounds.y0) as usize * mw as usize;
                for x in bounds.x0..bounds.x1 {
                    let idx = row + (x - bounds.x0) as usize;
                    data[idx] = mul255(data[idx], parent.alpha_at(x, y));
                }
            }
        }
        let mask = ClipMask {
            x0: bounds.x0 as i32,
            y0: bounds.y0 as i32,
            width: mw,
            height: mh,
            data,
        };
        let mask_bytes = u64::from(mw).saturating_mul(u64::from(mh));
        (
            ClipState {
                rect: new_rect,
                bounds,
                mask: Some(Arc::new(mask)),
                rect_aligned: new_rect.is_pixel_aligned(),
                full: false,
            },
            mask_bytes,
        )
    }

    fn enforce_glyph_budget(&mut self) {
        if self.glyph_cache_bytes <= self.glyph_cache_budget {
            return;
        }
        let had_entries = !self.glyph_cache.image_cache.is_empty()
            || !self.glyph_cache.outline_command_cache.is_empty();
        self.glyph_cache.image_cache.clear();
        self.glyph_cache.image_cache.shrink_to_fit();
        self.glyph_cache.outline_command_cache.clear();
        self.glyph_cache.outline_command_cache.shrink_to_fit();
        self.glyph_cache_bytes = 0;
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
            .saturating_add(self.scaled_images.estimated_bytes())
            .saturating_add(self.glyph_cache_bytes())
            .saturating_add(self.stats.last_frame_bytes)
            .saturating_add(self.scratch.data.capacity())
            .saturating_add(self.scratch.mask.capacity())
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
// Clip state, scratch buffers and derived caches
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct PixelRect {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl PixelRect {
    const EMPTY: Self = Self {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    };

    fn from_viewport(width: u32, height: u32) -> Self {
        Self {
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        }
    }

    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    fn width(self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    fn height(self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
struct PhysicalRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl PhysicalRect {
    fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    fn from_viewport(width: u32, height: u32) -> Self {
        Self {
            x0: 0.0,
            y0: 0.0,
            x1: width as f32,
            y1: height as f32,
        }
    }

    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    fn pixel_bounds(self, width: u32, height: u32) -> PixelRect {
        let max_x = width as f32;
        let max_y = height as f32;
        let x0 = self.x0.floor().clamp(0.0, max_x) as u32;
        let y0 = self.y0.floor().clamp(0.0, max_y) as u32;
        let x1 = self.x1.ceil().clamp(0.0, max_x) as u32;
        let y1 = self.y1.ceil().clamp(0.0, max_y) as u32;
        PixelRect { x0, y0, x1, y1 }
    }

    fn is_pixel_aligned(self) -> bool {
        self.x0.fract() == 0.0
            && self.y0.fract() == 0.0
            && self.x1.fract() == 0.0
            && self.y1.fract() == 0.0
    }
}

fn rect_coverage(rect: PhysicalRect, x: u32, y: u32) -> f32 {
    let px0 = x as f32;
    let py0 = y as f32;
    let px1 = px0 + 1.0;
    let py1 = py0 + 1.0;
    let ox = (rect.x1.min(px1) - rect.x0.max(px0)).clamp(0.0, 1.0);
    let oy = (rect.y1.min(py1) - rect.y0.max(py0)).clamp(0.0, 1.0);
    if ox <= 0.0 || oy <= 0.0 { 0.0 } else { ox * oy }
}

struct ClipMask {
    x0: i32,
    y0: i32,
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl ClipMask {
    fn alpha_at(&self, x: u32, y: u32) -> u8 {
        let ix = i64::from(x) - i64::from(self.x0);
        let iy = i64::from(y) - i64::from(self.y0);
        if ix < 0 || iy < 0 || ix >= i64::from(self.width) || iy >= i64::from(self.height) {
            return 0;
        }
        let index = iy as usize * self.width as usize + ix as usize;
        self.data.get(index).copied().unwrap_or(0)
    }
}

#[derive(Clone)]
struct ClipState {
    /// Rectangular clip in physical pixels, intersected with the viewport.
    rect: PhysicalRect,
    /// Integer pixel bounds where the clip can be non-zero.
    bounds: PixelRect,
    /// Optional bbox-limited mask for rounded or transformed clips.
    mask: Option<Arc<ClipMask>>,
    rect_aligned: bool,
    full: bool,
}

impl ClipState {
    fn full(width: u32, height: u32) -> Self {
        Self {
            rect: PhysicalRect::from_viewport(width, height),
            bounds: PixelRect::from_viewport(width, height),
            mask: None,
            rect_aligned: true,
            full: true,
        }
    }

    fn empty() -> Self {
        Self {
            rect: PhysicalRect::new(0.0, 0.0, 0.0, 0.0),
            bounds: PixelRect::EMPTY,
            mask: None,
            rect_aligned: true,
            full: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.bounds.is_empty()
    }

    fn contains_physical_rect(&self, rect: PhysicalRect) -> bool {
        rect.x0 >= self.rect.x0
            && rect.y0 >= self.rect.y0
            && rect.x1 <= self.rect.x1
            && rect.y1 <= self.rect.y1
    }

    fn coverage_at(&self, x: u32, y: u32) -> f32 {
        if self.full {
            return 1.0;
        }
        if self.is_empty()
            || x < self.bounds.x0
            || x >= self.bounds.x1
            || y < self.bounds.y0
            || y >= self.bounds.y1
        {
            return 0.0;
        }
        let mut coverage = if self.rect_aligned {
            1.0
        } else {
            rect_coverage(self.rect, x, y)
        };
        if coverage <= 0.0 {
            return 0.0;
        }
        if let Some(mask) = self.mask.as_deref() {
            let alpha = mask.alpha_at(x, y);
            if alpha == 0 {
                return 0.0;
            }
            coverage *= f32::from(alpha) / 255.0;
        }
        coverage
    }
}

fn build_path_clip(
    current: &ClipState,
    rect: Rect,
    radii: BorderRadii,
    transform: Affine2D,
    width: u32,
    height: u32,
) -> (ClipState, u64) {
    if !rect_is_valid(rect) || !transform_is_finite(transform) {
        return (ClipState::empty(), 0);
    }
    let transformed = transform.transform_rect(rect);
    if !transformed.x.is_finite()
        || !transformed.y.is_finite()
        || !transformed.right().is_finite()
        || !transformed.bottom().is_finite()
    {
        return (ClipState::empty(), 0);
    }
    let viewport = PhysicalRect::from_viewport(width, height);
    let physical = PhysicalRect::new(
        transformed.x,
        transformed.y,
        transformed.right(),
        transformed.bottom(),
    )
    .intersect(viewport)
    .intersect(current.rect);
    if physical.is_empty() {
        return (ClipState::empty(), 0);
    }
    let bounds = physical
        .pixel_bounds(width, height)
        .intersect(current.bounds);
    if bounds.is_empty() {
        return (ClipState::empty(), 0);
    }

    // tiny-skia clips path edges to the mask rectangle when the path extends
    // beyond it, which changes antialiasing coverage even away from the
    // clipped side (both rounded corners and rotated straight edges). Pad the
    // mask by at least the corner radius and the actual path overflow on sides
    // where the clip path is cut by the current viewport so subregion/tile
    // rendering matches a full-viewport render.
    let base_pad = clip_mask_pad(radii, transform);
    let side_pad = |overflow: f32| -> u32 {
        if !overflow.is_finite() || overflow <= 0.0 {
            return 0;
        }
        let extra = overflow.ceil().clamp(0.0, MAX_CLIP_MASK_PAD as f32) as u32;
        base_pad.max(extra).min(MAX_CLIP_MASK_PAD)
    };
    let pad_left = side_pad(current.rect.x0 - transformed.x);
    let pad_right = side_pad(transformed.right() - current.rect.x1);
    let pad_top = side_pad(current.rect.y0 - transformed.y);
    let pad_bottom = side_pad(transformed.bottom() - current.rect.y1);
    let padded_width = bounds
        .width()
        .checked_add(pad_left)
        .and_then(|value| value.checked_add(pad_right));
    let padded_height = bounds
        .height()
        .checked_add(pad_top)
        .and_then(|value| value.checked_add(pad_bottom));
    let (mask_x0, mask_y0, mask_width, mask_height) = match (padded_width, padded_height) {
        (Some(pw), Some(ph))
            if pw > 0
                && ph > 0
                && pw <= MAX_FRAME_DIMENSION
                && ph <= MAX_FRAME_DIMENSION
                && (pw as usize).saturating_mul(ph as usize) <= MAX_FRAME_PIXELS =>
        {
            (
                i64::from(bounds.x0) - i64::from(pad_left),
                i64::from(bounds.y0) - i64::from(pad_top),
                pw,
                ph,
            )
        }
        _ => (
            i64::from(bounds.x0),
            i64::from(bounds.y0),
            bounds.width(),
            bounds.height(),
        ),
    };
    let Some(mut mask) = Mask::new(mask_width, mask_height) else {
        return (ClipState::empty(), 0);
    };
    if let Some(clamped) = clamp_rect(rect)
        && let Some(path) = rounded_rect_path(clamped, radii)
    {
        let combined = Affine2D::translate(-(mask_x0 as f32), -(mask_y0 as f32)) * transform;
        mask.fill_path(&path, FillRule::Winding, true, to_skia_transform(combined));
    }
    if let Some(parent) = current.mask.as_deref() {
        let row_width = mask_width as usize;
        for y in bounds.y0..bounds.y1 {
            let local_y = i64::from(y) - mask_y0;
            if local_y < 0 || local_y >= i64::from(mask_height) {
                continue;
            }
            let row = local_y as usize * row_width;
            for x in bounds.x0..bounds.x1 {
                let local_x = i64::from(x) - mask_x0;
                if local_x < 0 || local_x >= i64::from(mask_width) {
                    continue;
                }
                let index = row + local_x as usize;
                let alpha = mask.data()[index];
                if alpha != 0 {
                    let parent_alpha = parent.alpha_at(x, y);
                    mask.data_mut()[index] = mul255(alpha, parent_alpha);
                }
            }
        }
    }
    let mask_bytes = u64::from(mask_width).saturating_mul(u64::from(mask_height));
    let clip = ClipState {
        rect: current.rect,
        bounds,
        mask: Some(Arc::new(ClipMask {
            x0: mask_x0 as i32,
            y0: mask_y0 as i32,
            width: mask_width,
            height: mask_height,
            data: mask.take(),
        })),
        rect_aligned: current.rect_aligned,
        full: false,
    };
    (clip, mask_bytes)
}

fn push_clip_state(
    current: &ClipState,
    rect: Rect,
    radii: BorderRadii,
    transform: Affine2D,
    width: u32,
    height: u32,
) -> (ClipState, u64) {
    if current.is_empty() {
        return (current.clone(), 0);
    }
    if clip_covers_viewport(rect, radii, transform, width, height) {
        return (current.clone(), 0);
    }
    if !rect_is_valid(rect) || !transform_is_finite(transform) {
        return (ClipState::empty(), 0);
    }
    let transformed = transform.transform_rect(rect);
    if !transformed.x.is_finite()
        || !transformed.y.is_finite()
        || !transformed.right().is_finite()
        || !transformed.bottom().is_finite()
    {
        return (ClipState::empty(), 0);
    }
    let viewport = PhysicalRect::from_viewport(width, height);
    let physical = PhysicalRect::new(
        transformed.x,
        transformed.y,
        transformed.right(),
        transformed.bottom(),
    )
    .intersect(viewport);
    if physical.is_empty() {
        return (ClipState::empty(), 0);
    }
    let axis_aligned = transform.b == 0.0 && transform.c == 0.0;
    if radii.is_zero() && axis_aligned {
        let new_rect = current.rect.intersect(physical);
        if new_rect.is_empty() {
            return (ClipState::empty(), 0);
        }
        let bounds = current
            .bounds
            .intersect(new_rect.pixel_bounds(width, height));
        if bounds.is_empty() {
            return (ClipState::empty(), 0);
        }
        if new_rect == current.rect && bounds == current.bounds {
            return (current.clone(), 0);
        }
        return (
            ClipState {
                rect: new_rect,
                bounds,
                mask: current.mask.clone(),
                rect_aligned: new_rect.is_pixel_aligned(),
                full: false,
            },
            0,
        );
    }
    build_path_clip(current, rect, radii, transform, width, height)
}

#[derive(Default)]
struct Scratch {
    data: Vec<u8>,
    mask: Vec<u8>,
    transform_stack: Vec<Affine2D>,
    opacity_stack: Vec<f32>,
    clip_stack: Vec<ClipState>,
    viewports: Vec<ViewportState>,
}

impl Scratch {
    fn render_mask<R>(
        &mut self,
        width: u32,
        height: u32,
        draw: impl FnOnce(&mut Mask) -> R,
    ) -> Option<R> {
        let size = IntSize::from_wh(width, height)?;
        let len = (width as usize).checked_mul(height as usize)?;
        self.mask.clear();
        self.mask.resize(len, 0);
        let data = std::mem::take(&mut self.mask);
        let mut mask = Mask::from_vec(data, size)?;
        let result = draw(&mut mask);
        self.mask = mask.take();
        Some(result)
    }

    fn render<R>(
        &mut self,
        width: u32,
        height: u32,
        draw: impl FnOnce(&mut Pixmap) -> R,
    ) -> Option<R> {
        let size = IntSize::from_wh(width, height)?;
        let len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        self.data.clear();
        self.data.resize(len, 0);
        let data = std::mem::take(&mut self.data);
        let mut pixmap = Pixmap::from_vec(data, size)?;
        let result = draw(&mut pixmap);
        self.data = pixmap.take();
        Some(result)
    }

    fn composite_onto(
        &self,
        pixmap: &mut Pixmap,
        origin_x: i64,
        origin_y: i64,
        width: u32,
        height: u32,
        clip: &ClipState,
    ) {
        let src_width = width as usize;
        let dst_width = i64::from(pixmap.width());
        let dst_height = i64::from(pixmap.height());
        let x0 = origin_x.max(0).max(i64::from(clip.bounds.x0));
        let y0 = origin_y.max(0).max(i64::from(clip.bounds.y0));
        let x1 = (origin_x + i64::from(width))
            .min(dst_width)
            .min(i64::from(clip.bounds.x1));
        let y1 = (origin_y + i64::from(height))
            .min(dst_height)
            .min(i64::from(clip.bounds.y1));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let dst_data = pixmap.data_mut();
        let dst_width = dst_width as usize;
        let dst_height = dst_height as usize;
        for y in y0..y1 {
            let sy = (y - origin_y) as usize;
            if sy >= height as usize {
                continue;
            }
            for x in x0..x1 {
                let sx = (x - origin_x) as usize;
                if sx >= src_width {
                    continue;
                }
                let index = (sy * src_width + sx) * 4;
                let alpha = self.data[index + 3];
                if alpha == 0 {
                    continue;
                }
                let coverage = clip.coverage_at(x as u32, y as u32);
                if coverage <= 0.0 {
                    continue;
                }
                composite_premultiplied(
                    dst_data,
                    dst_width,
                    dst_height,
                    x as u32,
                    y as u32,
                    f32::from(self.data[index]),
                    f32::from(self.data[index + 1]),
                    f32::from(self.data[index + 2]),
                    f32::from(alpha),
                    coverage,
                );
            }
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
struct ScaledImageKey {
    image_id: ImageId,
    version: u64,
    dest_width_bits: u32,
    dest_height_bits: u32,
    phase_x_bits: u32,
    phase_y_bits: u32,
    sampling: ImageSampling,
}

#[derive(Debug)]
struct ScaledImageEntry {
    width: u32,
    height: u32,
    /// Premultiplied RGBA8 pixels (4 bytes per pixel; 4x smaller than `[f32; 4]`).
    pixels: Vec<u8>,
    /// True when every pixel in `pixels` has alpha == 255 (enables row memcpy).
    opaque: bool,
    generation: u64,
    bytes: usize,
}

#[derive(Debug)]
struct ScaledImageCache {
    max_bytes: usize,
    current_bytes: usize,
    entries: FxHashMap<ScaledImageKey, ScaledImageEntry>,
    order: VecDeque<(ScaledImageKey, u64)>,
    next_generation: u64,
}

impl ScaledImageCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            entries: FxHashMap::default(),
            order: VecDeque::new(),
            next_generation: 1,
        }
    }

    fn budget(&self) -> usize {
        self.max_bytes
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.evict_until(self.max_bytes);
    }

    fn get(&mut self, key: ScaledImageKey) -> Option<&ScaledImageEntry> {
        if !self.entries.contains_key(&key) {
            return None;
        }
        self.compact_order_if_needed();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let entry = self.entries.get_mut(&key)?;
        entry.generation = generation;
        self.order.push_back((key, generation));
        Some(entry)
    }

    fn insert(
        &mut self,
        key: ScaledImageKey,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        opaque: bool,
    ) {
        if let Some(old) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
        }
        let Some(_) = scaled_entry_bytes(width, height) else {
            return;
        };
        let bytes = pixels
            .capacity()
            .saturating_add(std::mem::size_of::<ScaledImageEntry>())
            .saturating_add(std::mem::size_of::<ScaledImageKey>());
        if bytes > self.max_bytes {
            return;
        }
        self.evict_until(self.max_bytes.saturating_sub(bytes));
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.entries.insert(
            key,
            ScaledImageEntry {
                width,
                height,
                pixels,
                opaque,
                generation,
                bytes,
            },
        );
        self.order.push_back((key, generation));
        self.compact_order_if_needed();
    }

    fn evict_until(&mut self, target_bytes: usize) {
        while self.current_bytes > target_bytes {
            let Some((key, generation)) = self.order.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&key)
                .is_some_and(|entry| entry.generation == generation)
                && let Some(old) = self.entries.remove(&key)
            {
                self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
            }
        }
    }

    fn compact_order_if_needed(&mut self) {
        let limit = self.entries.len().saturating_mul(4).saturating_add(64);
        if self.order.len() <= limit {
            return;
        }
        let mut live: Vec<(ScaledImageKey, u64)> = self
            .entries
            .iter()
            .map(|(key, entry)| (*key, entry.generation))
            .collect();
        live.sort_unstable_by_key(|&(_, generation)| generation);
        self.order.clear();
        self.order.extend(live);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.current_bytes = 0;
    }

    fn trim(&mut self) {
        self.clear();
        self.entries.shrink_to_fit();
        self.order.shrink_to_fit();
    }

    fn invalidate_image(&mut self, id: ImageId) {
        let mut removed = 0usize;
        self.entries.retain(|key, entry| {
            if key.image_id == id {
                removed = removed.saturating_add(entry.bytes);
                false
            } else {
                true
            }
        });
        self.current_bytes = self.current_bytes.saturating_sub(removed);
        self.compact_order_if_needed();
    }

    fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.current_bytes)
            .saturating_add(
                self.entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ScaledImageKey>()),
            )
            .saturating_add(
                self.order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(ScaledImageKey, u64)>()),
            )
    }
}

fn scaled_entry_bytes(width: u32, height: u32) -> Option<usize> {
    let pixels = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    Some(
        pixels
            .saturating_add(std::mem::size_of::<ScaledImageEntry>())
            .saturating_add(std::mem::size_of::<ScaledImageKey>()),
    )
}

/// Static fixed-point reciprocal table for straight-alpha demultiplication:
/// `RECIP_ALPHA[a] = round((255 << 16) / a)` for `a in 1..255`.
fn demultiply_pixels(mut pixels: Vec<u8>) -> Vec<u8> {
    static RECIP_ALPHA: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
        let mut table = [0u32; 256];
        let mut a = 1u32;
        while a < 256 {
            table[a as usize] = ((255u32 << 16) + a / 2) / a;
            a += 1;
        }
        table
    });
    let table = &*RECIP_ALPHA;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        if alpha == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        } else if alpha != 255 {
            let recip = table[alpha as usize];
            for channel in &mut pixel[..3] {
                let v = (u32::from(*channel) * recip + (1 << 15)) >> 16;
                *channel = v.min(255) as u8;
            }
        }
    }
    pixels
}

#[allow(clippy::too_many_arguments)]
fn build_scaled_pixels(
    image: &ImageData,
    width: u32,
    height: u32,
    phase_x: f32,
    phase_y: f32,
    dest_width: f32,
    dest_height: f32,
    sampling: ImageSampling,
) -> Option<(Vec<u8>, bool)> {
    let count = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let mut pixels = Vec::with_capacity(count);
    let mut opaque = true;
    for j in 0..height {
        let v_raw = j as f32 + 0.5 - phase_y;
        let v_inside = v_raw >= 0.0 && v_raw < dest_height;
        let v = if v_inside {
            (v_raw / dest_height).clamp(0.0, 1.0)
        } else {
            0.0
        };
        for i in 0..width {
            let u_raw = i as f32 + 0.5 - phase_x;
            if !v_inside || u_raw < 0.0 || u_raw >= dest_width {
                pixels.extend_from_slice(&[0u8; 4]);
                opaque = false;
                continue;
            }
            let u = (u_raw / dest_width).clamp(0.0, 1.0);
            let src = match sampling {
                ImageSampling::Nearest => sample_nearest(image, u, v),
                ImageSampling::Linear => sample_bilinear(image, u, v),
            };
            let r = src[0].round().clamp(0.0, 255.0) as u8;
            let g = src[1].round().clamp(0.0, 255.0) as u8;
            let b = src[2].round().clamp(0.0, 255.0) as u8;
            let a = src[3].round().clamp(0.0, 255.0) as u8;
            if a != 255 {
                opaque = false;
            }
            pixels.extend_from_slice(&[r, g, b, a]);
        }
    }
    Some((pixels, opaque))
}

fn draw_scaled_entry(
    pixmap: &mut Pixmap,
    entry: &ScaledImageEntry,
    origin_x: i64,
    origin_y: i64,
    opacity: f32,
    clip: &ClipState,
) {
    let pixmap_w = i64::from(pixmap.width());
    let pixmap_h = i64::from(pixmap.height());
    let x0 = origin_x.max(i64::from(clip.bounds.x0)).max(0);
    let y0 = origin_y.max(i64::from(clip.bounds.y0)).max(0);
    let x1 = (origin_x + i64::from(entry.width))
        .min(i64::from(clip.bounds.x1))
        .min(pixmap_w);
    let y1 = (origin_y + i64::from(entry.height))
        .min(i64::from(clip.bounds.y1))
        .min(pixmap_h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let src_stride = entry.width as usize * 4;
    let dst_stride = pixmap_w as usize * 4;
    let span_bytes = (x1 - x0) as usize * 4;
    let src_x_off = (x0 - origin_x) as usize * 4;
    let dst_x_off = x0 as usize * 4;
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    if op_u8 == 0 {
        return;
    }
    if entry.opaque && op_u8 == 255 && clip.mask.is_none() {
        let data = pixmap.data_mut();
        for y in y0..y1 {
            let sy = (y - origin_y) as usize * src_stride + src_x_off;
            let dy = y as usize * dst_stride + dst_x_off;
            data[dy..dy + span_bytes].copy_from_slice(&entry.pixels[sy..sy + span_bytes]);
        }
        return;
    }
    let has_mask = clip.mask.is_some();
    let data = pixmap.data_mut();
    for y in y0..y1 {
        let src_row = (y - origin_y) as usize * src_stride;
        let dst_row = y as usize * dst_stride;
        for x in x0..x1 {
            let si = src_row + (x - origin_x) as usize * 4;
            let sa0 = entry.pixels[si + 3];
            if sa0 == 0 {
                continue;
            }
            let factor = if has_mask {
                premultiply_u8(
                    op_u8,
                    (clip.coverage_at(x as u32, y as u32) * 255.0)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                )
            } else {
                op_u8
            };
            if factor == 0 {
                continue;
            }
            let di = dst_row + x as usize * 4;
            let (sr, sg, sb, sa) = if factor == 255 {
                (
                    entry.pixels[si],
                    entry.pixels[si + 1],
                    entry.pixels[si + 2],
                    sa0,
                )
            } else {
                (
                    premultiply_u8(entry.pixels[si], factor),
                    premultiply_u8(entry.pixels[si + 1], factor),
                    premultiply_u8(entry.pixels[si + 2], factor),
                    premultiply_u8(sa0, factor),
                )
            };
            if sa == 255 {
                data[di] = sr;
                data[di + 1] = sg;
                data[di + 2] = sb;
                data[di + 3] = 255;
            } else {
                let inv = 255 - sa;
                data[di] = sr.saturating_add(premultiply_u8(data[di], inv));
                data[di + 1] = sg.saturating_add(premultiply_u8(data[di + 1], inv));
                data[di + 2] = sb.saturating_add(premultiply_u8(data[di + 2], inv));
                data[di + 3] = sa.saturating_add(premultiply_u8(data[di + 3], inv));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Geometry / color helpers
// ---------------------------------------------------------------------------

/// Maximum number of opaque parts + mixed direct rectangles produced for one
/// mixed-alpha overlay crop before falling back to a single direct crop.
const MAX_OVERLAY_DECOMPOSED_RECTS: usize = 64;

/// Decompose mixed-alpha overlay pixels in `[min_x, max_x) x [min_y, max_y)`
/// into disjoint opaque rectangles (safe to copy verbatim) and mixed-alpha
/// rectangles (must be rendered directly onto the opaque frame). Rectangles
/// are returned in part-local coordinates. Returns `None` when the
/// decomposition exceeds `max_rects` so callers can fall back to one direct
/// crop.
fn decompose_overlay_regions(
    data: &[u8],
    stride: usize,
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    max_rects: usize,
) -> Option<(Vec<PixelBounds>, Vec<PixelBounds>)> {
    let mut opaque = OverlayRectBuilder::new(max_rects);
    let mut mixed = OverlayRectBuilder::new(max_rects);
    let mut opaque_runs: Vec<(u32, u32)> = Vec::new();
    let mut mixed_runs: Vec<(u32, u32)> = Vec::new();
    for y in min_y..max_y {
        opaque_runs.clear();
        mixed_runs.clear();
        let row_start = y as usize * stride;
        let mut x = min_x;
        while x < max_x {
            let alpha = data[row_start + x as usize * 4 + 3];
            if alpha == 0 {
                x += 1;
                continue;
            }
            let is_opaque = alpha == 255;
            let start = x;
            x += 1;
            while x < max_x {
                let next = data[row_start + x as usize * 4 + 3];
                if next == 0 || (next == 255) != is_opaque {
                    break;
                }
                x += 1;
            }
            if is_opaque {
                opaque_runs.push((start, x));
            } else {
                mixed_runs.push((start, x));
            }
        }
        opaque.push_row(&opaque_runs, y);
        mixed.push_row(&mixed_runs, y);
        if opaque.overflowed || mixed.overflowed {
            return None;
        }
    }
    let opaque_rects = opaque.finish(max_y)?;
    let mixed_rects = mixed.finish(max_y)?;
    if opaque_rects.len().saturating_add(mixed_rects.len()) > max_rects {
        return None;
    }
    Some((opaque_rects, mixed_rects))
}

/// Row-run rectangle accumulator merging identical horizontal runs across
/// consecutive rows into disjoint rectangles.
struct OverlayRectBuilder {
    open: Vec<(u32, u32, u32)>,
    done: Vec<PixelBounds>,
    max_rects: usize,
    overflowed: bool,
}

impl OverlayRectBuilder {
    fn new(max_rects: usize) -> Self {
        Self {
            open: Vec::new(),
            done: Vec::new(),
            max_rects,
            overflowed: false,
        }
    }

    fn push_row(&mut self, runs: &[(u32, u32)], y: u32) {
        let mut next_open = Vec::with_capacity(runs.len());
        let mut i = 0usize;
        let mut j = 0usize;
        while i < self.open.len() && j < runs.len() {
            let open = self.open[i];
            let run = runs[j];
            if open.0 == run.0 && open.1 == run.1 {
                next_open.push(open);
                i += 1;
                j += 1;
            } else if (open.0, open.1) < (run.0, run.1) {
                self.done.push((open.0, open.2, open.1, y));
                i += 1;
            } else {
                next_open.push((run.0, run.1, y));
                j += 1;
            }
        }
        for &open in &self.open[i..] {
            self.done.push((open.0, open.2, open.1, y));
        }
        for &run in &runs[j..] {
            next_open.push((run.0, run.1, y));
        }
        self.open = next_open;
        if self.done.len().saturating_add(self.open.len()) > self.max_rects {
            self.overflowed = true;
        }
    }

    fn finish(mut self, bottom: u32) -> Option<Vec<PixelBounds>> {
        if self.overflowed {
            return None;
        }
        for open in self.open.drain(..) {
            self.done.push((open.0, open.2, open.1, bottom));
        }
        if self.done.len() > self.max_rects {
            return None;
        }
        Some(self.done)
    }
}

fn composite_opaque_overlay_parts(frame: &mut RenderedFrame, layer: &OverlayLayer) -> bool {
    if layer.parts.is_empty() {
        return true;
    }
    let dst_stride = layer.width as usize * 4;
    for part in &layer.parts {
        let part_w = part.pixmap.width() as usize;
        let part_h = part.pixmap.height() as usize;
        let src_stride = part_w * 4;
        let Some(dst_x) = usize::try_from(part.x).ok() else {
            return false;
        };
        let Some(dst_y) = usize::try_from(part.y).ok() else {
            return false;
        };
        if dst_x + part_w > layer.width as usize || dst_y + part_h > layer.height as usize {
            return false;
        }
        let src = part.pixmap.data();
        for row in 0..part_h {
            let src_start = row * src_stride;
            let dst_start = (dst_y + row) * dst_stride + dst_x * 4;
            let Some(dst) = frame.pixels.get_mut(dst_start..dst_start + src_stride) else {
                return false;
            };
            dst.copy_from_slice(&src[src_start..src_start + src_stride]);
        }
    }
    true
}

fn premultiply_u8(c: u8, a: u8) -> u8 {
    let prod = u32::from(c) * u32::from(a) + 128;
    ((prod + (prod >> 8)) >> 8) as u8
}

/// Fill an axis-aligned rectangle with exact area coverage in physical pixel
/// space. Unlike tiny-skia's `fill_rect`/`fill_path` split, this produces
/// identical anti-aliasing for identity and translated transforms, which is
/// required for pixel-exact tile reuse across scroll offsets and subregions.
fn fill_axis_aligned_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    color: Color,
    opacity: f32,
    transform: Affine2D,
) {
    let effective_alpha = (f32::from(color.a) * opacity).round().clamp(0.0, 255.0) as u8;
    if effective_alpha == 0 {
        return;
    }
    let physical = transform.transform_rect(rect);
    let px0 = physical.x.min(physical.right());
    let px1 = physical.x.max(physical.right());
    let py0 = physical.y.min(physical.bottom());
    let py1 = physical.y.max(physical.bottom());
    if !px0.is_finite() || !py0.is_finite() || !px1.is_finite() || !py1.is_finite() {
        return;
    }
    let pix_w = i64::from(pixmap.width());
    let pix_h = i64::from(pixmap.height());
    let ix0 = (px0.floor() as i64).max(0);
    let iy0 = (py0.floor() as i64).max(0);
    let ix1 = (px1.ceil() as i64).min(pix_w);
    let iy1 = (py1.ceil() as i64).min(pix_h);
    if ix0 >= ix1 || iy0 >= iy1 {
        return;
    }
    let sr = premultiply_u8(color.r, effective_alpha);
    let sg = premultiply_u8(color.g, effective_alpha);
    let sb = premultiply_u8(color.b, effective_alpha);
    let stride = pixmap.width() as usize;
    let data = pixmap.data_mut();
    let full_x0 = px0.ceil().clamp(ix0 as f32, ix1 as f32) as i64;
    let full_x1 = px1.floor().clamp(ix0 as f32, ix1 as f32) as i64;
    let full_x0 = full_x0.clamp(ix0, ix1);
    let full_x1 = full_x1.clamp(ix0, ix1);
    for y in iy0..iy1 {
        let fy0 = y as f32;
        let cy = (py1.min(fy0 + 1.0) - py0.max(fy0)).clamp(0.0, 1.0);
        if cy <= 0.0 {
            continue;
        }
        let row_start = y as usize * stride * 4;
        if cy >= 1.0 {
            if full_x0 < full_x1 {
                let span_start = row_start + full_x0 as usize * 4;
                let span_end = row_start + full_x1 as usize * 4;
                if effective_alpha == 255 {
                    let color_px = [color.r, color.g, color.b, 255];
                    for pixel in data[span_start..span_end].as_chunks_mut::<4>().0 {
                        *pixel = color_px;
                    }
                } else {
                    let inv = 255 - effective_alpha;
                    for pixel in data[span_start..span_end].as_chunks_mut::<4>().0 {
                        pixel[0] = sr.saturating_add(premultiply_u8(pixel[0], inv));
                        pixel[1] = sg.saturating_add(premultiply_u8(pixel[1], inv));
                        pixel[2] = sb.saturating_add(premultiply_u8(pixel[2], inv));
                        pixel[3] = effective_alpha.saturating_add(premultiply_u8(pixel[3], inv));
                    }
                }
            }
            for x in (ix0..full_x0).chain(full_x1..ix1) {
                let cx = (px1.min(x as f32 + 1.0) - px0.max(x as f32)).clamp(0.0, 1.0);
                let cov = (cx * 255.0).round().clamp(0.0, 255.0) as u8;
                if cov == 0 {
                    continue;
                }
                blend_axis_pixel(
                    &mut data[row_start + x as usize * 4..row_start + x as usize * 4 + 4],
                    color.r,
                    color.g,
                    color.b,
                    sr,
                    sg,
                    sb,
                    effective_alpha,
                    cov,
                );
            }
            continue;
        }
        for x in ix0..ix1 {
            let fx0 = x as f32;
            let cx = (px1.min(fx0 + 1.0) - px0.max(fx0)).clamp(0.0, 1.0);
            let cov = (cx * cy * 255.0).round().clamp(0.0, 255.0) as u8;
            if cov == 0 {
                continue;
            }
            blend_axis_pixel(
                &mut data[row_start + x as usize * 4..row_start + x as usize * 4 + 4],
                color.r,
                color.g,
                color.b,
                sr,
                sg,
                sb,
                effective_alpha,
                cov,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_axis_pixel(
    dst: &mut [u8],
    r: u8,
    g: u8,
    b: u8,
    sr: u8,
    sg: u8,
    sb: u8,
    src_alpha: u8,
    coverage: u8,
) {
    if src_alpha == 255 && coverage == 255 {
        dst[0] = r;
        dst[1] = g;
        dst[2] = b;
        dst[3] = 255;
        return;
    }
    let sa = premultiply_u8(src_alpha, coverage);
    let inv = 255 - sa;
    let pr = premultiply_u8(sr, coverage);
    let pg = premultiply_u8(sg, coverage);
    let pb = premultiply_u8(sb, coverage);
    dst[0] = pr.saturating_add(premultiply_u8(dst[0], inv));
    dst[1] = pg.saturating_add(premultiply_u8(dst[1], inv));
    dst[2] = pb.saturating_add(premultiply_u8(dst[2], inv));
    dst[3] = sa.saturating_add(premultiply_u8(dst[3], inv));
}

fn intersect_rects(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    if x1 <= x0 || y1 <= y0 {
        Rect::new(x0, y0, 0.0, 0.0)
    } else {
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

fn subtract_pixel_rect(
    rect: (u32, u32, u32, u32),
    cut: (u32, u32, u32, u32),
) -> Vec<(u32, u32, u32, u32)> {
    let (x0, y0, x1, y1) = rect;
    let (cx0, cy0, cx1, cy1) = cut;
    let ix0 = x0.max(cx0);
    let iy0 = y0.max(cy0);
    let ix1 = x1.min(cx1);
    let iy1 = y1.min(cy1);
    if ix0 >= ix1 || iy0 >= iy1 {
        return vec![rect];
    }
    let mut out = Vec::with_capacity(4);
    if y0 < iy0 {
        out.push((x0, y0, x1, iy0));
    }
    if iy1 < y1 {
        out.push((x0, iy1, x1, y1));
    }
    if x0 < ix0 {
        out.push((x0, iy0, ix0, iy1));
    }
    if ix1 < x1 {
        out.push((ix1, iy0, x1, iy1));
    }
    out
}

/// Split overlay scope bounds into disjoint rectangles covering their union.
///
/// Merging overlapping bounds into one bounding box (e.g. a full-width sticky
/// header overlapping a tall sidebar) would create a huge mostly-transparent
/// layer part and make every scroll composite the whole viewport region.
/// Partitioning keeps each part tight while remaining disjoint so mixed-alpha
/// pixels are never composited twice.
fn partition_overlay_bounds(mut bounds: Vec<(u32, u32, u32, u32)>) -> Vec<(u32, u32, u32, u32)> {
    bounds.retain(|&(x0, y0, x1, y1)| x1 > x0 && y1 > y0);
    if bounds.len() <= 1 {
        return bounds;
    }
    bounds.sort_by(|a, b| {
        let aw = a.2.saturating_sub(a.0);
        let ah = a.3.saturating_sub(a.1);
        let bw = b.2.saturating_sub(b.0);
        let bh = b.3.saturating_sub(b.1);
        bw.cmp(&aw).then(bh.cmp(&ah)).then(a.cmp(b))
    });
    let mut covered: Vec<(u32, u32, u32, u32)> = Vec::new();
    let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
    for rect in bounds {
        let mut pieces = vec![rect];
        for &cut in &covered {
            let mut next = Vec::new();
            for piece in pieces {
                next.extend(subtract_pixel_rect(piece, cut));
            }
            pieces = next;
            if pieces.is_empty() {
                break;
            }
        }
        if pieces.is_empty() {
            continue;
        }
        covered.push(rect);
        out.extend(pieces);
    }
    out
}

/// Resolve the current scroll offset and viewport-fixed transform for a
/// [`DisplayItem::ViewportScrollbar`].
///
/// Inside a child viewport the nearest viewport's scroll offset is used and
/// its `PushViewport` translation is cancelled. At the root the page scroll is
/// derived from the render scroll argument and the display-list zoom scale so
/// the scrollbar stays anchored to the viewport while its thumb follows page
/// scrolling without rebuilding the display list.
fn viewport_fixed_scroll(
    transform: Affine2D,
    viewport: Option<ViewportState>,
    scroll: Point,
    scale: f32,
) -> (Point, Affine2D) {
    let current = match viewport {
        Some(vp) => vp.scroll,
        None => {
            let zoom = if scale.is_finite()
                && scale > 0.0
                && transform.a.is_finite()
                && transform.a.abs() > 1.0e-9
            {
                transform.a / scale
            } else {
                1.0
            };
            let zoom = if zoom.is_finite() && zoom > 0.0 {
                zoom
            } else {
                1.0
            };
            Point::new(
                if scroll.x.is_finite() {
                    scroll.x / zoom
                } else {
                    0.0
                },
                if scroll.y.is_finite() {
                    scroll.y / zoom
                } else {
                    0.0
                },
            )
        }
    };
    let fixed = transform * Affine2D::translate(current.x, current.y);
    (current, fixed)
}

#[allow(clippy::too_many_arguments)]
fn draw_scrollbar_rects(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    axis: ScrollbarAxis,
    track: Rect,
    port: f32,
    max_scroll: f32,
    scroll: f32,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
) {
    let width = pixmap.width();
    let height = pixmap.height();
    if !bounds_intersect_viewport(track, transform, width, height, 2.0) {
        return;
    }
    let thumb = thumb_rect(track, axis, port, max_scroll, scroll);
    fill_logical_rect(
        pixmap,
        scratch,
        track,
        BorderRadii::ZERO,
        SCROLLBAR_TRACK_COLOR,
        transform,
        opacity,
        clip,
    );
    fill_logical_rect(
        pixmap,
        scratch,
        thumb,
        BorderRadii::ZERO,
        SCROLLBAR_THUMB_COLOR,
        transform,
        opacity,
        clip,
    );
}

fn add_scrollbar_bounds(
    out: &mut Vec<(u32, u32, u32, u32)>,
    bounds: Rect,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) {
    if !bounds.x.is_finite()
        || !bounds.y.is_finite()
        || !bounds.width.is_finite()
        || !bounds.height.is_finite()
        || bounds.width <= 0.0
        || bounds.height <= 0.0
    {
        return;
    }
    let clipped = match clip {
        Some(clip) => intersect_rects(clip, bounds),
        None => bounds,
    };
    if clipped.width <= 0.0 || clipped.height <= 0.0 {
        return;
    }
    let x0 = (clipped.x - 2.0).floor().clamp(0.0, width as f32);
    let y0 = (clipped.y - 2.0).floor().clamp(0.0, height as f32);
    let x1 = (clipped.right() + 2.0).ceil().clamp(0.0, width as f32);
    let y1 = (clipped.bottom() + 2.0).ceil().clamp(0.0, height as f32);
    if x1 > x0 && y1 > y0 {
        out.push((x0 as u32, y0 as u32, x1 as u32, y1 as u32));
    }
}

/// Effective unzoomed CSS scroll offset in the current local transform.
///
/// Display lists are wrapped in `PushTransform(scale(zoom))`; combined with
/// the rasterizer's base scroll translation, the current transform's
/// translation divided by its scale yields the unzoomed scroll offset minus
/// any sticky translation already applied by an enclosing sticky scope.
fn effective_scroll(transform: Affine2D, offset_x: f32, offset_y: f32) -> Point {
    if transform.a.abs() > 1.0e-12
        && transform.d.abs() > 1.0e-12
        && transform.b == 0.0
        && transform.c == 0.0
    {
        let x = -(transform.e + offset_x) / transform.a;
        let y = -(transform.f + offset_y) / transform.d;
        if x.is_finite() && y.is_finite() {
            return Point::new(x, y);
        }
    }
    Point::ZERO
}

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

/// Maximum corner radius in physical pixels after applying `transform`,
/// used to pad rounded clip masks rendered into subregions.
fn clip_mask_pad(radii: BorderRadii, transform: Affine2D) -> u32 {
    let corners = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    for corner in corners {
        let sanitized = sanitize_radius(corner);
        max_x = max_x.max(sanitized.x);
        max_y = max_y.max(sanitized.y);
    }
    let x_scale = (transform.a * transform.a + transform.b * transform.b).sqrt();
    let y_scale = (transform.c * transform.c + transform.d * transform.d).sqrt();
    let physical = (max_x * x_scale).max(max_y * y_scale);
    if physical.is_finite() && physical > 0.0 {
        (physical.ceil() + 2.0).min(MAX_CLIP_MASK_PAD as f32) as u32
    } else {
        0
    }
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
    let pad = if pad_physical.is_finite() {
        pad_physical.max(0.0)
    } else {
        0.0
    };
    if transform.b == 0.0 && transform.c == 0.0 {
        // Axis-aligned culling is the common case for scrolled content; skip
        // the four-corner transform_rect path and its extra validation.
        let x0 = transform.a * rect.x + transform.e;
        let x1 = transform.a * rect.right() + transform.e;
        let y0 = transform.d * rect.y + transform.f;
        let y1 = transform.d * rect.bottom() + transform.f;
        if !x0.is_finite() || !x1.is_finite() || !y0.is_finite() || !y1.is_finite() {
            return true;
        }
        return x0.max(x1) > -pad
            && x0.min(x1) < width as f32 + pad
            && y0.max(y1) > -pad
            && y0.min(y1) < height as f32 + pad;
    }
    let transformed = transform.transform_rect(rect);
    if !transformed.x.is_finite()
        || !transformed.y.is_finite()
        || !transformed.right().is_finite()
        || !transformed.bottom().is_finite()
    {
        return true;
    }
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
    // Cheap Y-bounds reject before scanning `text.chars().count()`!
    let slack_y = font_size * 2.5;
    let y_bounds = Rect::new(0.0, origin.y - slack_y, 1.0, slack_y * 2.0);
    if transform.b == 0.0 && transform.c == 0.0 {
        let py0 = (transform.f + transform.d * y_bounds.y)
            .min(transform.f + transform.d * y_bounds.bottom());
        let py1 = (transform.f + transform.d * y_bounds.y)
            .max(transform.f + transform.d * y_bounds.bottom());
        if py1 < -2.0 || py0 > height as f32 + 2.0 {
            return false;
        }
    }
    let chars = text.chars().count().min(1_000_000) as f32;
    let spacing = if style.letter_spacing.is_finite() {
        style.letter_spacing.abs()
    } else {
        0.0
    };
    let estimate = (chars * (font_size * 2.0 + spacing) + font_size * 2.0).min(1.0e7);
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

/// Tile-independent integer pixel bounds of a transformed shape, or `None`
/// when the shape is too large for the bounded scratch pixmap.
fn canonical_shape_bbox(shape: PhysicalRect) -> Option<(i64, i64, u32, u32)> {
    let x0 = shape.x0.floor();
    let y0 = shape.y0.floor();
    let x1 = shape.x1.ceil();
    let y1 = shape.y1.ceil();
    if !x0.is_finite()
        || !y0.is_finite()
        || !x1.is_finite()
        || !y1.is_finite()
        || x0.abs() > 1.0e7
        || y0.abs() > 1.0e7
        || x1.abs() > 1.0e7
        || y1.abs() > 1.0e7
    {
        return None;
    }
    let x0 = x0 as i64;
    let y0 = y0 as i64;
    let x1 = x1 as i64;
    let y1 = y1 as i64;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let width = u64::try_from(x1 - x0).ok()?;
    let height = u64::try_from(y1 - y0).ok()?;
    if width > u64::from(MAX_FRAME_DIMENSION)
        || height > u64::from(MAX_FRAME_DIMENSION)
        || width.saturating_mul(height) > MAX_SHAPE_SCRATCH_PIXELS as u64
    {
        return None;
    }
    Some((x0, y0, width as u32, height as u32))
}

fn draw_shape_direct(
    pixmap: &mut Pixmap,
    rect: Rect,
    radii: BorderRadii,
    paint: &Paint<'_>,
    transform: Affine2D,
) {
    let sk_transform = to_skia_transform(transform);
    if radii.is_zero() {
        if let Some(sk_rect) = SkiaRect::from_xywh(rect.x, rect.y, rect.width, rect.height) {
            pixmap.fill_rect(sk_rect, paint, sk_transform, None);
        }
        return;
    }
    if let Some(path) = rounded_rect_path(rect, radii) {
        pixmap.fill_path(&path, paint, FillRule::Winding, sk_transform, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_logical_rect(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    rect: Rect,
    radii: BorderRadii,
    color: Color,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
) {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if color.a == 0 || opacity <= 0.0 || !transform_is_finite(transform) || clip.is_empty() {
        return;
    }
    let Some(clamped) = clamp_rect(rect) else {
        return;
    };

    let axis_aligned = transform.b == 0.0 && transform.c == 0.0;
    if radii.is_zero() && axis_aligned && clip.mask.is_none() {
        // Fast path: scissor-clip axis-aligned rectangles by intersecting the
        // logical rectangle with the inverse-transformed clip rectangle.
        let draw_rect = if clip.full {
            clamped
        } else {
            if transform.a.abs() < 1.0e-12 || transform.d.abs() < 1.0e-12 {
                return;
            }
            let lx0 = (clip.rect.x0 - transform.e) / transform.a;
            let lx1 = (clip.rect.x1 - transform.e) / transform.a;
            let ly0 = (clip.rect.y0 - transform.f) / transform.d;
            let ly1 = (clip.rect.y1 - transform.f) / transform.d;
            let lx_min = lx0.min(lx1);
            let lx_max = lx0.max(lx1);
            let ly_min = ly0.min(ly1);
            let ly_max = ly0.max(ly1);
            if !lx_min.is_finite()
                || !lx_max.is_finite()
                || !ly_min.is_finite()
                || !ly_max.is_finite()
            {
                return;
            }
            let x0 = clamped.x.max(lx_min);
            let y0 = clamped.y.max(ly_min);
            let x1 = clamped.right().min(lx_max);
            let y1 = clamped.bottom().min(ly_max);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            Rect::new(x0, y0, x1 - x0, y1 - y0)
        };
        fill_axis_aligned_rect(pixmap, draw_rect, color, opacity, transform);
        return;
    }

    if !radii.is_zero()
        && fill_rounded_mask(
            pixmap, scratch, clamped, radii, color, opacity, transform, clip,
        )
    {
        return;
    }

    let mut paint = Paint::default();
    paint.set_color(to_skia_color(color, opacity));
    paint.anti_alias = true;

    let shape_physical = transform.transform_rect(clamped);
    if !shape_physical.x.is_finite()
        || !shape_physical.y.is_finite()
        || !shape_physical.right().is_finite()
        || !shape_physical.bottom().is_finite()
    {
        return;
    }
    let shape_rect = PhysicalRect::new(
        shape_physical.x,
        shape_physical.y,
        shape_physical.right(),
        shape_physical.bottom(),
    );
    let pixmap_w = pixmap.width() as f32;
    let pixmap_h = pixmap.height() as f32;
    let shape_in_pixmap = shape_rect.x0 >= 0.0
        && shape_rect.y0 >= 0.0
        && shape_rect.x1 <= pixmap_w
        && shape_rect.y1 <= pixmap_h;
    let axis_aligned = transform.b == 0.0 && transform.c == 0.0;
    // Rotated/skewed shapes are rasterized into a scratch pixmap whose origin
    // and size depend only on the shape bounds (not the tile/region viewport),
    // so subregion and full-frame renders produce identical antialiasing.
    if !axis_aligned
        && let Some((origin_x, origin_y, bbox_w, bbox_h)) = canonical_shape_bbox(shape_rect)
    {
        let shifted = Affine2D::translate(-(origin_x as f32), -(origin_y as f32)) * transform;
        if scratch
            .render(bbox_w, bbox_h, |scratch_pixmap| {
                draw_shape_direct(scratch_pixmap, clamped, radii, &paint, shifted);
            })
            .is_some()
        {
            scratch.composite_onto(pixmap, origin_x, origin_y, bbox_w, bbox_h, clip);
            return;
        }
    }
    if shape_in_pixmap
        && axis_aligned
        && (clip.full || (clip.mask.is_none() && clip.contains_physical_rect(shape_rect)))
    {
        draw_shape_direct(pixmap, clamped, radii, &paint, transform);
        return;
    }

    let viewport = PixelRect::from_viewport(pixmap.width(), pixmap.height());
    let bbox = shape_rect
        .pixel_bounds(pixmap.width(), pixmap.height())
        .intersect(viewport)
        .intersect(clip.bounds);
    if bbox.is_empty() {
        return;
    }
    let (origin_x, origin_y, bbox_w, bbox_h) = (
        i64::from(bbox.x0),
        i64::from(bbox.y0),
        bbox.width(),
        bbox.height(),
    );
    let shifted = Affine2D::translate(-(origin_x as f32), -(origin_y as f32)) * transform;
    if scratch
        .render(bbox_w, bbox_h, |scratch_pixmap| {
            draw_shape_direct(scratch_pixmap, clamped, radii, &paint, shifted);
        })
        .is_none()
    {
        return;
    }
    scratch.composite_onto(pixmap, origin_x, origin_y, bbox_w, bbox_h, clip);
}

fn build_gradient_shader(gradient: &GradientSpec, opacity: f32) -> Option<Shader<'static>> {
    if gradient.stops.is_empty() {
        return None;
    }
    let mut stops: Vec<SkiaGradientStop> = gradient
        .stops
        .iter()
        .map(|stop| {
            let pos = if stop.position.is_finite() {
                stop.position.clamp(0.0, 1.0)
            } else {
                0.0
            };
            SkiaGradientStop::new(pos, to_skia_color(stop.color, opacity))
        })
        .collect();
    if stops.len() == 1 {
        let only = stops[0];
        stops.push(only);
    }
    let mode = if gradient.repeating {
        SpreadMode::Repeat
    } else {
        SpreadMode::Pad
    };
    match &gradient.kind {
        GradientKind::Linear { start, end } => {
            if !start.x.is_finite()
                || !start.y.is_finite()
                || !end.x.is_finite()
                || !end.y.is_finite()
            {
                return None;
            }
            LinearGradient::new(
                tiny_skia::Point::from_xy(start.x, start.y),
                tiny_skia::Point::from_xy(end.x, end.y),
                stops,
                mode,
                Transform::identity(),
            )
        }
        GradientKind::Radial {
            center,
            radius_x,
            radius_y,
        } => {
            let rx = *radius_x;
            let ry = *radius_y;
            if !center.x.is_finite()
                || !center.y.is_finite()
                || !rx.is_finite()
                || !ry.is_finite()
                || rx <= 0.0
                || ry <= 0.0
            {
                return None;
            }
            if (rx - ry).abs() <= 0.01 * rx.max(ry) {
                let c = tiny_skia::Point::from_xy(center.x, center.y);
                RadialGradient::new(c, 0.0, c, rx.max(ry), stops, mode, Transform::identity())
            } else {
                // Unit-circle radial shader scaled into an ellipse by its
                // local transform; fill_path also applies the canvas transform.
                let transform = Transform::from_row(rx, 0.0, 0.0, ry, center.x, center.y);
                RadialGradient::new(
                    tiny_skia::Point::from_xy(0.0, 0.0),
                    0.0,
                    tiny_skia::Point::from_xy(0.0, 0.0),
                    1.0,
                    stops,
                    mode,
                    transform,
                )
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_logical_gradient(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    rect: Rect,
    radii: BorderRadii,
    gradient: &GradientSpec,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
) {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if opacity <= 0.0 || !transform_is_finite(transform) || clip.is_empty() {
        return;
    }
    let Some(clamped) = clamp_rect(rect) else {
        return;
    };
    let Some(shader) = build_gradient_shader(gradient, opacity) else {
        return;
    };
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    };

    let shape_physical = transform.transform_rect(clamped);
    if !shape_physical.x.is_finite()
        || !shape_physical.y.is_finite()
        || !shape_physical.right().is_finite()
        || !shape_physical.bottom().is_finite()
    {
        return;
    }
    let shape_rect = PhysicalRect::new(
        shape_physical.x,
        shape_physical.y,
        shape_physical.right(),
        shape_physical.bottom(),
    );
    let pixmap_w = pixmap.width() as f32;
    let pixmap_h = pixmap.height() as f32;
    let shape_in_pixmap = shape_rect.x0 >= 0.0
        && shape_rect.y0 >= 0.0
        && shape_rect.x1 <= pixmap_w
        && shape_rect.y1 <= pixmap_h;
    if shape_in_pixmap
        && (clip.full || (clip.mask.is_none() && clip.contains_physical_rect(shape_rect)))
    {
        draw_shape_direct(pixmap, clamped, radii, &paint, transform);
        return;
    }
    let viewport = PixelRect::from_viewport(pixmap.width(), pixmap.height());
    let bbox = shape_rect
        .pixel_bounds(pixmap.width(), pixmap.height())
        .intersect(viewport)
        .intersect(clip.bounds);
    if bbox.is_empty() {
        return;
    }
    let (origin_x, origin_y, bbox_w, bbox_h) = (
        i64::from(bbox.x0),
        i64::from(bbox.y0),
        bbox.width(),
        bbox.height(),
    );
    let shifted = Affine2D::translate(-(origin_x as f32), -(origin_y as f32)) * transform;
    if scratch
        .render(bbox_w, bbox_h, |scratch_pixmap| {
            draw_shape_direct(scratch_pixmap, clamped, radii, &paint, shifted);
        })
        .is_none()
    {
        return;
    }
    scratch.composite_onto(pixmap, origin_x, origin_y, bbox_w, bbox_h, clip);
}

/// Fill a rounded rectangle through a mask covering its full transformed path
/// bounds. Both full-frame and subregion renders then use identical mask
/// geometry and blending, independent of the target pixmap bounds.
#[allow(clippy::too_many_arguments)]
fn fill_rounded_mask(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    rect: Rect,
    radii: BorderRadii,
    color: Color,
    opacity: f32,
    transform: Affine2D,
    clip: &ClipState,
) -> bool {
    let shape_physical = transform.transform_rect(rect);
    if !shape_physical.x.is_finite()
        || !shape_physical.y.is_finite()
        || !shape_physical.right().is_finite()
        || !shape_physical.bottom().is_finite()
    {
        return false;
    }
    let shape_rect = PhysicalRect::new(
        shape_physical.x,
        shape_physical.y,
        shape_physical.right(),
        shape_physical.bottom(),
    );
    let visible_x0 = i64::from(clip.bounds.x0).max(0);
    let visible_y0 = i64::from(clip.bounds.y0).max(0);
    let visible_x1 = i64::from(clip.bounds.x1).min(i64::from(pixmap.width()));
    let visible_y1 = i64::from(clip.bounds.y1).min(i64::from(pixmap.height()));
    if visible_x0 >= visible_x1 || visible_y0 >= visible_y1 {
        return true;
    }
    let Some((origin_x, origin_y, width, height)) = rounded_mask_bounds(
        shape_rect,
        radii,
        transform,
        clip,
        pixmap.width(),
        pixmap.height(),
    ) else {
        return false;
    };
    let Some(path) = rounded_rect_path(rect, radii) else {
        return false;
    };
    let shifted = Affine2D::translate(-(origin_x as f32), -(origin_y as f32)) * transform;
    if scratch
        .render_mask(width, height, |mask| {
            mask.fill_path(&path, FillRule::Winding, true, to_skia_transform(shifted));
        })
        .is_none()
    {
        return false;
    }
    let effective_alpha = (f32::from(color.a) * opacity).round().clamp(0.0, 255.0) as u8;
    if effective_alpha == 0 {
        return true;
    }
    let dst_w = i64::from(pixmap.width());
    let dst_h = i64::from(pixmap.height());
    let x0 = origin_x.max(0).max(i64::from(clip.bounds.x0));
    let y0 = origin_y.max(0).max(i64::from(clip.bounds.y0));
    let x1 = (origin_x + i64::from(width))
        .min(dst_w)
        .min(i64::from(clip.bounds.x1));
    let y1 = (origin_y + i64::from(height))
        .min(dst_h)
        .min(i64::from(clip.bounds.y1));
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let mask_w = width as usize;
    let dst_w_us = dst_w as usize;
    let dst_h_us = dst_h as usize;
    let data = pixmap.data_mut();
    if clip.full && effective_alpha == 255 {
        let r = u32::from(color.r);
        let g = u32::from(color.g);
        let b = u32::from(color.b);
        for y in y0..y1 {
            let sy = (y - origin_y) as usize;
            let mask_row = &scratch.mask
                [sy * mask_w + (x0 - origin_x) as usize..sy * mask_w + (x1 - origin_x) as usize];
            let dst_start = (y as usize * dst_w_us + x0 as usize) * 4;
            let dst_row = &mut data[dst_start..dst_start + (x1 - x0) as usize * 4];
            for (dst_px, &coverage) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(mask_row.iter())
            {
                match coverage {
                    0 => {}
                    255 => {
                        dst_px[0] = color.r;
                        dst_px[1] = color.g;
                        dst_px[2] = color.b;
                        dst_px[3] = 255;
                    }
                    c => {
                        let cf = u32::from(c);
                        let inv = 255 - cf;
                        dst_px[0] = ((r * cf + u32::from(dst_px[0]) * inv + 127) / 255) as u8;
                        dst_px[1] = ((g * cf + u32::from(dst_px[1]) * inv + 127) / 255) as u8;
                        dst_px[2] = ((b * cf + u32::from(dst_px[2]) * inv + 127) / 255) as u8;
                        dst_px[3] = ((255 * cf + u32::from(dst_px[3]) * inv + 127) / 255) as u8;
                    }
                }
            }
        }
        return true;
    }
    let alpha_factor = f32::from(effective_alpha) / 255.0;
    let r_pre = f32::from(color.r) * alpha_factor;
    let g_pre = f32::from(color.g) * alpha_factor;
    let b_pre = f32::from(color.b) * alpha_factor;
    let src_alpha = f32::from(effective_alpha);
    for y in y0..y1 {
        let sy = (y - origin_y) as usize;
        let row = sy * mask_w;
        for x in x0..x1 {
            let sx = (x - origin_x) as usize;
            let coverage = scratch.mask[row + sx];
            if coverage == 0 {
                continue;
            }
            let clip_coverage = clip.coverage_at(x as u32, y as u32);
            if clip_coverage <= 0.0 {
                continue;
            }
            let factor = f32::from(coverage) / 255.0 * clip_coverage;
            composite_premultiplied(
                data, dst_w_us, dst_h_us, x as u32, y as u32, r_pre, g_pre, b_pre, src_alpha,
                factor,
            );
        }
    }
    true
}

/// Mask bounds for a rounded shape, limited to the visible target area plus
/// corner-radius padding so tile renders do not allocate masks spanning the
/// whole shape while still keeping corner curves unclipped.
fn rounded_mask_bounds(
    shape_rect: PhysicalRect,
    radii: BorderRadii,
    transform: Affine2D,
    clip: &ClipState,
    pixmap_w: u32,
    pixmap_h: u32,
) -> Option<(i64, i64, u32, u32)> {
    let shape_x0 = shape_rect.x0.floor();
    let shape_y0 = shape_rect.y0.floor();
    let shape_x1 = shape_rect.x1.ceil();
    let shape_y1 = shape_rect.y1.ceil();
    if !shape_x0.is_finite()
        || !shape_y0.is_finite()
        || !shape_x1.is_finite()
        || !shape_y1.is_finite()
        || shape_x0.abs() > 1.0e7
        || shape_y0.abs() > 1.0e7
        || shape_x1.abs() > 1.0e7
        || shape_y1.abs() > 1.0e7
    {
        return None;
    }
    let visible_x0 = i64::from(clip.bounds.x0).max(0);
    let visible_y0 = i64::from(clip.bounds.y0).max(0);
    let visible_x1 = i64::from(clip.bounds.x1).min(i64::from(pixmap_w));
    let visible_y1 = i64::from(clip.bounds.y1).min(i64::from(pixmap_h));
    if visible_x0 >= visible_x1 || visible_y0 >= visible_y1 {
        return None;
    }
    let pad = i64::from(clip_mask_pad(radii, transform));
    let x0 = (visible_x0 - pad).max(shape_x0 as i64);
    let y0 = (visible_y0 - pad).max(shape_y0 as i64);
    let x1 = (visible_x1 + pad).min(shape_x1 as i64);
    let y1 = (visible_y1 + pad).min(shape_y1 as i64);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let width = x1 - x0;
    let height = y1 - y0;
    if width > i64::from(MAX_FRAME_DIMENSION) || height > i64::from(MAX_FRAME_DIMENSION) {
        return None;
    }
    let width = width as u32;
    let height = height as u32;
    if (width as usize).saturating_mul(height as usize) > MAX_SHAPE_SCRATCH_PIXELS {
        return None;
    }
    Some((x0, y0, width, height))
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
    scratch: &mut Scratch,
    rect: Rect,
    widths: EdgeSizes,
    colors: BorderColors,
    styles: BorderStyles,
    radii: BorderRadii,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
    stats: &mut RasterStats,
) {
    let Some(clamped) = clamp_rect(rect) else {
        return;
    };
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if opacity <= 0.0 || !transform_is_finite(transform) || clip.is_empty() {
        return;
    }
    let top = sanitize_width(widths.top);
    let right = sanitize_width(widths.right);
    let bottom = sanitize_width(widths.bottom);
    let left = sanitize_width(widths.left);
    if top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 {
        return;
    }

    // When the outer outline is rounded, clip the edge strips to a
    // bbox-limited mask so outer corners follow the radius.
    let rounded_clip = if radii.is_zero() {
        None
    } else {
        let (outer, mask_bytes) = build_path_clip(
            clip,
            clamped,
            radii,
            transform,
            pixmap.width(),
            pixmap.height(),
        );
        if mask_bytes > 0 {
            stats.clip_masks_allocated = stats.clip_masks_allocated.saturating_add(1);
            stats.clip_mask_bytes_allocated =
                stats.clip_mask_bytes_allocated.saturating_add(mask_bytes);
        }
        if outer.is_empty() {
            return;
        }
        Some(outer)
    };
    let effective_clip = rounded_clip.as_ref().unwrap_or(clip);

    let top_h = top.min(clamped.height);
    let bottom_h = bottom.min(clamped.height);
    let inner_h = (clamped.height - top_h - bottom_h).max(0.0);
    let inner_y = clamped.y + top_h;
    if top_h > 0.0 {
        draw_edge_strip(
            pixmap,
            scratch,
            Rect::new(clamped.x, clamped.y, clamped.width, top_h),
            true,
            styles.top,
            colors.top,
            transform,
            opacity,
            effective_clip,
        );
    }
    if bottom_h > 0.0 {
        draw_edge_strip(
            pixmap,
            scratch,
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
            effective_clip,
        );
    }
    if inner_h > 0.0 && left > 0.0 {
        draw_edge_strip(
            pixmap,
            scratch,
            Rect::new(clamped.x, inner_y, left.min(clamped.width), inner_h),
            false,
            styles.left,
            colors.left,
            transform,
            opacity,
            effective_clip,
        );
    }
    if inner_h > 0.0 && right > 0.0 {
        draw_edge_strip(
            pixmap,
            scratch,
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
            effective_clip,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_edge_strip(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    strip: Rect,
    horizontal: bool,
    style: BorderLineStyle,
    color: Color,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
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
                scratch,
                strip,
                BorderRadii::ZERO,
                color,
                transform,
                opacity,
                clip,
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
                    scratch,
                    piece,
                    BorderRadii::ZERO,
                    color,
                    transform,
                    opacity,
                    clip,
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
                scratch,
                first,
                BorderRadii::ZERO,
                color,
                transform,
                opacity,
                clip,
            );
            if offset > line * 0.5 {
                let second = if horizontal {
                    Rect::new(strip.x, strip.y + offset, length, line)
                } else {
                    Rect::new(strip.x + offset, strip.y, line, length)
                };
                fill_logical_rect(
                    pixmap,
                    scratch,
                    second,
                    BorderRadii::ZERO,
                    color,
                    transform,
                    opacity,
                    clip,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_shadow_radii(radii: BorderRadii, by: f32, width: f32, height: f32) -> BorderRadii {
    if by <= 0.0 || radii.is_zero() {
        return radii;
    }
    let cap = (width.min(height) * 0.5).max(0.0);
    let grow =
        |corner: CornerRadii| CornerRadii::new((corner.x + by).min(cap), (corner.y + by).min(cap));
    BorderRadii {
        top_left: grow(radii.top_left),
        top_right: grow(radii.top_right),
        bottom_right: grow(radii.bottom_right),
        bottom_left: grow(radii.bottom_left),
    }
}

fn shrink_shadow_radii(radii: BorderRadii, by: f32) -> BorderRadii {
    if by <= 0.0 || radii.is_zero() {
        return radii;
    }
    let shrink =
        |corner: CornerRadii| CornerRadii::new((corner.x - by).max(0.0), (corner.y - by).max(0.0));
    BorderRadii {
        top_left: shrink(radii.top_left),
        top_right: shrink(radii.top_right),
        bottom_right: shrink(radii.bottom_right),
        bottom_left: shrink(radii.bottom_left),
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_logical_ring(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    outer: Rect,
    outer_radii: BorderRadii,
    thickness: f32,
    color: Color,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
) {
    let Some(outer_path) = rounded_rect_path(outer, outer_radii) else {
        return;
    };
    let inner = outer.inset(EdgeSizes::uniform(thickness.max(0.0)));
    if inner.width <= 0.0 || inner.height <= 0.0 {
        return;
    }
    let Some(inner_path) =
        rounded_rect_path(inner, shrink_shadow_radii(outer_radii, thickness.max(0.0)))
    else {
        return;
    };
    let mut builder = PathBuilder::new();
    builder.push_path(&outer_path);
    builder.push_path(&inner_path);
    let Some(path) = builder.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(to_skia_color(color, opacity));
    paint.anti_alias = true;
    let shape_physical = transform.transform_rect(outer);
    if !shape_physical.x.is_finite()
        || !shape_physical.y.is_finite()
        || !shape_physical.right().is_finite()
        || !shape_physical.bottom().is_finite()
    {
        return;
    }
    let shape_rect = PhysicalRect::new(
        shape_physical.x,
        shape_physical.y,
        shape_physical.right(),
        shape_physical.bottom(),
    );
    let shape_in_pixmap = shape_rect.x0 >= 0.0
        && shape_rect.y0 >= 0.0
        && shape_rect.x1 <= pixmap.width() as f32
        && shape_rect.y1 <= pixmap.height() as f32;
    if shape_in_pixmap
        && (clip.full || (clip.mask.is_none() && clip.contains_physical_rect(shape_rect)))
    {
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::EvenOdd,
            to_skia_transform(transform),
            None,
        );
        return;
    }
    let viewport = PixelRect::from_viewport(pixmap.width(), pixmap.height());
    let bbox = shape_rect
        .pixel_bounds(pixmap.width(), pixmap.height())
        .intersect(viewport)
        .intersect(clip.bounds);
    if bbox.is_empty() {
        return;
    }
    let (origin_x, origin_y, bbox_w, bbox_h) = (
        i64::from(bbox.x0),
        i64::from(bbox.y0),
        bbox.width(),
        bbox.height(),
    );
    let shifted = Affine2D::translate(-(origin_x as f32), -(origin_y as f32)) * transform;
    if scratch
        .render(bbox_w, bbox_h, |scratch_pixmap| {
            scratch_pixmap.fill_path(
                &path,
                &paint,
                FillRule::EvenOdd,
                to_skia_transform(shifted),
                None,
            );
        })
        .is_none()
    {
        return;
    }
    scratch.composite_onto(pixmap, origin_x, origin_y, bbox_w, bbox_h, clip);
}

#[allow(clippy::too_many_arguments)]
fn draw_box_shadow_item(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    rect: Rect,
    offset: Point,
    blur: f32,
    spread: f32,
    color: Color,
    inset: bool,
    radii: BorderRadii,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
) {
    let mut cull = rect;
    if !inset {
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
    if bounds_intersect_viewport(cull, transform, pixmap.width(), pixmap.height(), 2.0) {
        draw_box_shadow(
            pixmap, scratch, rect, offset, blur, spread, color, inset, radii, transform, opacity,
            clip,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_box_shadow(
    pixmap: &mut Pixmap,
    scratch: &mut Scratch,
    rect: Rect,
    offset: Point,
    blur: f32,
    spread: f32,
    color: Color,
    inset: bool,
    radii: BorderRadii,
    transform: Affine2D,
    opacity: f32,
    clip: &ClipState,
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
        if !radii.is_zero() {
            fill_logical_ring(
                pixmap, scratch, clamped, radii, thickness, color, transform, opacity, clip,
            );
            return;
        }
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
                    scratch,
                    strip,
                    BorderRadii::ZERO,
                    color,
                    transform,
                    opacity,
                    clip,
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
            let shadow_radii = expand_shadow_radii(radii, expand.max(0.0), width, height);
            fill_logical_rect(
                pixmap,
                scratch,
                shadow,
                shadow_radii,
                color,
                transform,
                opacity,
                clip,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_premultiplied(
    data: &mut [u8],
    width: usize,
    height: usize,
    x: u32,
    y: u32,
    r_pre: f32,
    g_pre: f32,
    b_pre: f32,
    alpha: f32,
    factor: f32,
) {
    if !alpha.is_finite() || alpha <= 0.0 || factor <= 0.0 {
        return;
    }
    let (xu, yu) = (x as usize, y as usize);
    if xu >= width || yu >= height {
        return;
    }
    let sa = (alpha / 255.0).clamp(0.0, 1.0) * factor;
    let inv = 1.0 - sa;
    let idx = (yu * width + xu) * 4;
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
fn composite_pixel(
    pixmap: &mut Pixmap,
    x: u32,
    y: u32,
    r_pre: f32,
    g_pre: f32,
    b_pre: f32,
    alpha: f32,
    opacity: f32,
    clip: &ClipState,
) {
    if !alpha.is_finite() || alpha <= 0.0 || opacity <= 0.0 {
        return;
    }
    let factor = opacity * clip.coverage_at(x, y);
    if factor <= 0.0 {
        return;
    }
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let data = pixmap.data_mut();
    composite_premultiplied(
        data, width, height, x, y, r_pre, g_pre, b_pre, alpha, factor,
    );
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
    clip: &ClipState,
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
        clip,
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn incremental_glyph_cache_bytes_match_scan() {
        let mut raster = Rasterizer::new();
        if !raster.text_engine_mut().ensure_fonts_loaded() {
            return;
        }
        let mut list = DisplayList::new();
        let style = TextStyle {
            font_size: 32.0,
            ..TextStyle::default()
        };
        list.push(DisplayItem::DrawText {
            origin: Point::new(2.0, 40.0),
            text: Arc::from("WWWWWW cache"),
            style: Arc::new(style),
        });
        let viewport = Size::new(240.0, 64.0);
        let frame = raster.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
        assert!(frame.is_valid());
        assert!(raster.glyph_cache_bytes() > 0);
        assert_eq!(
            raster.glyph_cache_bytes(),
            raster.recompute_glyph_cache_bytes()
        );

        // Repeated render hits existing glyphs and keeps accounting exact.
        let bytes_before = raster.glyph_cache_bytes();
        raster.render(&list, viewport, Point::ZERO, 1.0, Color::WHITE);
        assert_eq!(raster.glyph_cache_bytes(), bytes_before);
        assert_eq!(
            raster.glyph_cache_bytes(),
            raster.recompute_glyph_cache_bytes()
        );

        // Budget enforcement and trimming reset the counter consistently.
        raster.set_glyph_cache_budget(1);
        assert_eq!(raster.glyph_cache_bytes(), 0);
        assert_eq!(
            raster.glyph_cache_bytes(),
            raster.recompute_glyph_cache_bytes()
        );
        raster.trim_memory();
        assert_eq!(raster.glyph_cache_bytes(), 0);
    }

    #[test]
    fn scrollbars_only_pass_skips_non_scrollbar_clips_and_matches_reference() {
        let viewport = Size::new(160.0, 120.0);
        let fill = || DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 160.0, 120.0),
            color: Color::BLACK,
            border_radius: BorderRadii::ZERO,
        };
        let scrollbar = || DisplayItem::Scrollbar {
            axis: ScrollbarAxis::Vertical,
            track: Rect::new(120.0, 10.0, 10.0, 100.0),
            port: 50.0,
            max_scroll: 50.0,
            scroll: 25.0,
        };

        // Non-scrollbar sub-list containing a transformed fill.
        let mut plain_sub = DisplayList::new();
        plain_sub.push(DisplayItem::PushTransform {
            matrix: Affine2D::translate(4.0, 4.0),
        });
        plain_sub.push(fill());
        plain_sub.push(DisplayItem::PopTransform);

        // Scrollbar inside a rounded clip nested in a sub-list.
        let mut scroll_sub = DisplayList::new();
        scroll_sub.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 130.0, 120.0),
            border_radius: BorderRadii::uniform(8.0),
        });
        scroll_sub.push(scrollbar());
        scroll_sub.push(DisplayItem::PopClip);

        let scrollbar_scopes = |list: &mut DisplayList| {
            list.push(DisplayItem::PushTransform {
                matrix: Affine2D::translate(5.0, 0.0),
            });
            list.push(DisplayItem::SubList(Arc::new(scroll_sub.clone())));
            list.push(DisplayItem::PopTransform);
            list.push(DisplayItem::PushViewport {
                viewport: Size::new(80.0, 120.0),
                scroll: Point::new(0.0, 10.0),
            });
            list.push(DisplayItem::PushTransform {
                matrix: Affine2D::scale(0.5, 0.5),
            });
            list.push(DisplayItem::ViewportScrollbar {
                axis: ScrollbarAxis::Vertical,
                track: Rect::new(130.0, 0.0, 10.0, 120.0),
                port: 100.0,
                max_scroll: 50.0,
            });
            list.push(DisplayItem::PopTransform);
            list.push(DisplayItem::PopViewport);
        };

        let mut list = DisplayList::new();
        list.push(DisplayItem::PushClip {
            rect: Rect::new(10.0, 10.0, 100.0, 80.0),
            border_radius: BorderRadii::uniform(12.0),
        });
        list.push(fill());
        list.push(DisplayItem::PopClip);
        list.push(DisplayItem::SubList(Arc::new(plain_sub)));
        scrollbar_scopes(&mut list);

        // The same scrollbar scopes without the non-scrollbar rounded clip
        // and plain sub-list: skipping them must not change any pixel.
        let mut reference = DisplayList::new();
        scrollbar_scopes(&mut reference);

        let mut raster = Rasterizer::new();
        let empty = DisplayList::new();
        let mut frame = raster.render(&empty, viewport, Point::ZERO, 1.0, Color::WHITE);
        let masks_before = raster.stats().clip_masks_allocated;
        assert!(raster.draw_scrollbars(&mut frame, &list, viewport, Point::ZERO, 1.0));
        let masks_after = raster.stats().clip_masks_allocated;
        assert_eq!(
            masks_after - masks_before,
            1,
            "only the rounded clip containing a scrollbar may allocate a mask"
        );

        let mut ref_raster = Rasterizer::new();
        let mut ref_frame = ref_raster.render(&empty, viewport, Point::ZERO, 1.0, Color::WHITE);
        assert!(ref_raster.draw_scrollbars(&mut ref_frame, &reference, viewport, Point::ZERO, 1.0));
        assert_eq!(frame.pixels, ref_frame.pixels);
        assert!(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| *pixel != [255, 255, 255, 255]),
            "scrollbars must still be painted"
        );
    }
}
