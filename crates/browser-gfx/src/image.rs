//! Image decoding (PNG/JPEG/WebP/GIF, optional SVG) and an LRU decoded-image
//! cache with hard memory limits.

use std::collections::VecDeque;
use std::io::Cursor;
#[cfg(feature = "svg")]
use std::sync::{Arc, LazyLock};

use browser_common::{ImageId, MemoryUsage};
use image::{ImageReader, Limits};
use rustc_hash::FxHashMap;

use crate::error::GfxError;

/// Maximum decoded RGBA8 image size (64 MiB).
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum width or height of a decoded image, in pixels.
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;

/// Default decoded-image cache budget (32 MiB).
pub const DEFAULT_IMAGE_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Decoded image in straight (non-premultiplied) row-major RGBA8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageData {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Straight RGBA8 pixels, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

impl ImageData {
    /// Approximate retained heap bytes.
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(self.pixels.capacity())
    }

    /// Number of pixels (`width * height`), or `None` on overflow.
    pub fn pixel_count(&self) -> Option<usize> {
        (self.width as usize).checked_mul(self.height as usize)
    }

    /// Whether `pixels` has exactly `width * height * 4` bytes and both
    /// dimensions are within the decode limits.
    pub fn is_valid(&self) -> bool {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_IMAGE_DIMENSION
            || self.height > MAX_IMAGE_DIMENSION
        {
            return false;
        }
        let Some(expected) = self.pixel_count().and_then(|count| count.checked_mul(4)) else {
            return false;
        };
        expected <= MAX_IMAGE_BYTES && self.pixels.len() == expected
    }

    /// Convert to a premultiplied `tiny-skia` pixmap.
    ///
    /// Returns `None` when the buffer length or dimensions are invalid.
    pub fn to_pixmap(&self) -> Option<tiny_skia::Pixmap> {
        if !self.is_valid() {
            return None;
        }
        let mut pixmap = tiny_skia::Pixmap::new(self.width, self.height)?;
        let dst = pixmap.data_mut();
        for (src, out) in self.pixels.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            let a = src[3];
            out[0] = premultiply_u8(src[0], a);
            out[1] = premultiply_u8(src[1], a);
            out[2] = premultiply_u8(src[2], a);
            out[3] = a;
        }
        Some(pixmap)
    }
}

pub(crate) fn premultiply_u8(c: u8, a: u8) -> u8 {
    let prod = u32::from(c) * u32::from(a) + 128;
    ((prod + (prod >> 8)) >> 8) as u8
}

/// Decode PNG, JPEG, WebP or GIF (first frame) bytes into straight RGBA8.
///
/// Dimensions are validated from the image header before pixel decoding; any
/// image exceeding [`MAX_IMAGE_DIMENSION`] in either axis or
/// [`MAX_IMAGE_BYTES`] decoded is rejected with [`GfxError::TooLarge`].
/// Malformed or unknown input returns an error and never panics.
pub fn decode_image(bytes: &[u8]) -> Result<ImageData, GfxError> {
    if bytes.is_empty() {
        return Err(GfxError::Decode("empty image data".into()));
    }

    // First pass: sniff the format and read only the header dimensions.
    let probe = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| GfxError::Decode(e.to_string()))?;
    let format = probe
        .format()
        .ok_or_else(|| GfxError::Unsupported("unrecognized or unsupported image format".into()))?;
    let (width, height) = probe
        .into_dimensions()
        .map_err(|e| GfxError::Decode(e.to_string()))?;
    check_dimensions(width, height)?;

    // Second pass: decode with strict decoder limits.
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some((MAX_IMAGE_BYTES as u64).saturating_mul(2));
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|e| GfxError::Decode(e.to_string()))?;
    let rgba = decoded.into_rgba8();
    let (width, height) = rgba.dimensions();
    check_dimensions(width, height)?;
    let pixels = rgba.into_raw();
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| GfxError::TooLarge("image dimensions overflow".into()))?;
    if pixels.len() != expected || expected > MAX_IMAGE_BYTES {
        return Err(GfxError::TooLarge(format!(
            "decoded image requires {expected} bytes"
        )));
    }
    Ok(ImageData {
        width,
        height,
        pixels,
    })
}

fn check_dimensions(width: u32, height: u32) -> Result<(), GfxError> {
    if width == 0 || height == 0 {
        return Err(GfxError::Decode(format!(
            "invalid image dimensions {width}x{height}"
        )));
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(GfxError::TooLarge(format!(
            "image dimensions {width}x{height} exceed maximum {MAX_IMAGE_DIMENSION}"
        )));
    }
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| GfxError::TooLarge("image dimensions overflow".into()))?;
    if bytes > MAX_IMAGE_BYTES {
        return Err(GfxError::TooLarge(format!(
            "decoded image would require {bytes} bytes (max {MAX_IMAGE_BYTES})"
        )));
    }
    Ok(())
}

/// Cached system font database used for SVG `<text>` rendering.
///
/// Scanning system fonts is relatively expensive, so the database is built at
/// most once per process and shared across all SVG decodes. SVG text currently
/// uses installed system fonts (plus generic family fallbacks); web fonts
/// registered with the page's text engine are not visible to this decoder.
#[cfg(feature = "svg")]
fn svg_font_db() -> Arc<resvg::usvg::fontdb::Database> {
    static DB: LazyLock<Arc<resvg::usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        configure_svg_font_families(&mut db);
        Arc::new(db)
    });
    Arc::clone(&DB)
}

#[cfg(feature = "svg")]
fn configure_svg_font_families(db: &mut resvg::usvg::fontdb::Database) {
    use resvg::usvg::fontdb::Family;
    let has_family = |db: &resvg::usvg::fontdb::Database, name: &str| {
        db.faces().any(|face| {
            face.families
                .iter()
                .any(|(family, _)| family.eq_ignore_ascii_case(name))
        })
    };
    let preferred = [
        "DejaVu Sans",
        "Liberation Sans",
        "Arial",
        "FreeSans",
        "Noto Sans",
        "Helvetica",
    ];
    let fallback = preferred
        .iter()
        .copied()
        .find(|name| has_family(db, name))
        .map(str::to_string)
        .or_else(|| {
            db.faces()
                .find_map(|face| face.families.first().map(|(name, _)| name.to_string()))
        });
    let Some(fallback) = fallback else {
        return;
    };
    for family in [
        Family::Serif,
        Family::SansSerif,
        Family::Monospace,
        Family::Cursive,
        Family::Fantasy,
    ] {
        let current = db.family_name(&family).to_string();
        if has_family(db, &current) {
            continue;
        }
        match family {
            Family::Serif => db.set_serif_family(fallback.clone()),
            Family::SansSerif => db.set_sans_serif_family(fallback.clone()),
            Family::Monospace => db.set_monospace_family(fallback.clone()),
            Family::Cursive => db.set_cursive_family(fallback.clone()),
            Family::Fantasy => db.set_fantasy_family(fallback.clone()),
            Family::Name(_) => {}
        }
    }
}

/// Rasterize SVG bytes to straight RGBA8.
///
/// The intrinsic SVG size is used unless `max_width`/`max_height` require
/// downscaling (aspect ratio is preserved). Rendered dimensions are clamped by
/// the same [`MAX_IMAGE_DIMENSION`] / [`MAX_IMAGE_BYTES`] limits as raster
/// images. `<text>` elements are rendered using installed system fonts (see
/// [`svg_font_db`]); registered web fonts are not currently passed to the SVG
/// decoder. With the `svg` feature disabled this returns
/// [`GfxError::Unsupported`].
#[cfg(feature = "svg")]
pub fn decode_svg(
    bytes: &[u8],
    max_width: Option<u32>,
    max_height: Option<u32>,
) -> Result<ImageData, GfxError> {
    if bytes.is_empty() {
        return Err(GfxError::Decode("empty SVG data".into()));
    }
    let options = resvg::usvg::Options::default();
    let font_resolver = resvg::usvg::FontdbResolver::new(svg_font_db);
    let mut resolvers = resvg::usvg::Resolvers::default();
    // Never resolve external file paths or URLs from untrusted SVG content;
    // embedded `data:` images remain supported by the default data resolver.
    resolvers.image_href.resolve_string = Box::new(|_, _, _| None);
    resolvers.font = &font_resolver;
    let tree = resvg::usvg::Tree::from_data(bytes, &options, &resolvers)
        .map_err(|e| GfxError::Decode(e.to_string()))?;
    let size = tree.size();
    let intrinsic_w = size.width();
    let intrinsic_h = size.height();
    if !intrinsic_w.is_finite()
        || !intrinsic_h.is_finite()
        || intrinsic_w <= 0.0
        || intrinsic_h <= 0.0
    {
        return Err(GfxError::Decode("SVG has no valid size".into()));
    }
    let mut scale = 1.0f32;
    if let Some(limit) = max_width.filter(|w| *w > 0) {
        let limit = limit.min(MAX_IMAGE_DIMENSION) as f32;
        if intrinsic_w > limit {
            scale = scale.min(limit / intrinsic_w);
        }
    }
    if let Some(limit) = max_height.filter(|h| *h > 0) {
        let limit = limit.min(MAX_IMAGE_DIMENSION) as f32;
        if intrinsic_h > limit {
            scale = scale.min(limit / intrinsic_h);
        }
    }
    let out_w_f = (intrinsic_w * scale).ceil().max(1.0);
    let out_h_f = (intrinsic_h * scale).ceil().max(1.0);
    if out_w_f > MAX_IMAGE_DIMENSION as f32 || out_h_f > MAX_IMAGE_DIMENSION as f32 {
        return Err(GfxError::TooLarge(format!(
            "SVG raster size {out_w_f}x{out_h_f} exceeds maximum {MAX_IMAGE_DIMENSION}"
        )));
    }
    let out_w = out_w_f as u32;
    let out_h = out_h_f as u32;
    check_dimensions(out_w, out_h)?;
    let mut pixmap = tiny_skia::Pixmap::new(out_w, out_h)
        .ok_or_else(|| GfxError::Raster("failed to allocate SVG pixmap".into()))?;
    let transform =
        tiny_skia::Transform::from_scale(out_w as f32 / intrinsic_w, out_h as f32 / intrinsic_h);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let pixels = pixmap.take_demultiplied();
    Ok(ImageData {
        width: out_w,
        height: out_h,
        pixels,
    })
}

/// Rasterize SVG bytes (available only with the `svg` feature).
#[cfg(not(feature = "svg"))]
pub fn decode_svg(
    _bytes: &[u8],
    _max_width: Option<u32>,
    _max_height: Option<u32>,
) -> Result<ImageData, GfxError> {
    Err(GfxError::Unsupported(
        "SVG support is disabled at compile time (enable the `svg` feature)".into(),
    ))
}

#[derive(Debug)]
struct CacheEntry {
    data: ImageData,
    generation: u64,
    content_version: u64,
    bytes: usize,
}

/// Byte-budgeted LRU cache of decoded images.
///
/// Recency is tracked with a generation counter and a `VecDeque` order queue;
/// stale queue entries are discarded lazily during eviction.
#[derive(Debug)]
pub struct ImageCache {
    max_bytes: usize,
    current_bytes: usize,
    entries: FxHashMap<ImageId, CacheEntry>,
    order: VecDeque<(ImageId, u64)>,
    next_generation: u64,
    next_content_version: u64,
}

impl ImageCache {
    /// Create a cache that retains at most `max_bytes` of decoded image data.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            entries: FxHashMap::default(),
            order: VecDeque::new(),
            next_generation: 1,
            next_content_version: 1,
        }
    }

    /// Configured byte budget.
    pub fn budget(&self) -> usize {
        self.max_bytes
    }

    /// Change the byte budget, evicting least-recently-used entries as needed.
    pub fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.evict_to_fit();
    }

    /// Number of cached images.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Insert a decoded image.
    ///
    /// If the image alone is larger than the budget it is dropped (any
    /// previous entry for `id` is removed). Otherwise least-recently-used
    /// entries are evicted until the image fits.
    pub fn insert(&mut self, id: ImageId, data: ImageData) {
        if let Some(old) = self.entries.remove(&id) {
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
        }
        let bytes = data.estimated_bytes();
        if bytes > self.max_bytes {
            return;
        }
        self.evict_until(self.max_bytes.saturating_sub(bytes));
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let content_version = self.next_content_version;
        self.next_content_version = self.next_content_version.wrapping_add(1).max(1);
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.entries.insert(
            id,
            CacheEntry {
                data,
                generation,
                content_version,
                bytes,
            },
        );
        self.order.push_back((id, generation));
        self.compact_order_if_needed();
    }

    /// Decode `bytes` with [`decode_image`] and insert the result.
    pub fn insert_encoded(&mut self, id: ImageId, bytes: &[u8]) -> Result<(), GfxError> {
        let data = decode_image(bytes)?;
        self.insert(id, data);
        Ok(())
    }

    /// Look up an image, marking it most-recently-used.
    pub fn get(&mut self, id: ImageId) -> Option<&ImageData> {
        self.get_with_version(id).map(|(data, _)| data)
    }

    /// Look up an image and its content version, marking it most-recently-used.
    ///
    /// The content version changes whenever the entry for `id` is inserted or
    /// replaced, so callers can key derived caches (such as scaled images) on
    /// it to avoid serving stale pixels.
    pub(crate) fn get_with_version(&mut self, id: ImageId) -> Option<(&ImageData, u64)> {
        if !self.entries.contains_key(&id) {
            return None;
        }
        self.compact_order_if_needed();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let entry = self.entries.get_mut(&id)?;
        entry.generation = generation;
        let content_version = entry.content_version;
        let data = &entry.data;
        self.order.push_back((id, generation));
        Some((data, content_version))
    }

    /// Look up an image without updating its recency.
    pub fn peek(&self, id: ImageId) -> Option<&ImageData> {
        self.entries.get(&id).map(|entry| &entry.data)
    }

    /// Remove an entry, returning its data when present.
    pub fn remove(&mut self, id: ImageId) -> Option<ImageData> {
        let entry = self.entries.remove(&id)?;
        self.current_bytes = self.current_bytes.saturating_sub(entry.bytes);
        Some(entry.data)
    }

    /// Remove all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.current_bytes = 0;
    }

    /// Approximate retained bytes (pixel buffers plus bookkeeping).
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.current_bytes)
            .saturating_add(self.entries.len().saturating_mul(
                std::mem::size_of::<CacheEntry>().saturating_sub(std::mem::size_of::<ImageData>()),
            ))
            .saturating_add(
                self.entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ImageId>()),
            )
            .saturating_add(
                self.order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(ImageId, u64)>()),
            )
    }

    fn evict_until(&mut self, target_bytes: usize) {
        while self.current_bytes > target_bytes {
            let Some((id, generation)) = self.order.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&id)
                .is_some_and(|entry| entry.generation == generation)
            {
                if let Some(entry) = self.entries.remove(&id) {
                    self.current_bytes = self.current_bytes.saturating_sub(entry.bytes);
                }
            }
        }
    }

    fn evict_to_fit(&mut self) {
        let target = self.max_bytes;
        self.evict_until(target);
    }

    /// Keep the recency queue proportional to the live entry count so repeated
    /// `get` calls (e.g. every frame drawing the same image) cannot grow it
    /// without bound.
    fn compact_order_if_needed(&mut self) {
        let limit = self.entries.len().saturating_mul(4).saturating_add(64);
        if self.order.len() <= limit {
            return;
        }
        let mut live: Vec<(ImageId, u64)> = self
            .entries
            .iter()
            .map(|(id, entry)| (*id, entry.generation))
            .collect();
        live.sort_unstable_by_key(|&(_, generation)| generation);
        self.order.clear();
        self.order.extend(live);
    }
}

impl MemoryUsage for ImageCache {
    fn estimated_bytes(&self) -> usize {
        ImageCache::estimated_bytes(self)
    }
}
