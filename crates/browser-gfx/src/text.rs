//! Text styling, shaping and measurement backed by `cosmic-text`.
//!
//! The engine keeps one reusable shaping buffer and a bounded measurement
//! cache. Fonts are discovered lazily from the operating system through
//! `cosmic-text`/`fontdb`; no fonts are bundled and no font scan happens until
//! the first non-empty text operation. When the host has no usable system
//! fonts the engine falls back to deterministic metric estimates so layout can
//! still run headlessly.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use bitflags::bitflags;
use browser_common::{Color, Size};
use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, Weight, Wrap};
use rustc_hash::{FxHashMap, FxHasher};
use serde::{Deserialize, Serialize};

const DEFAULT_FONT_FAMILY: &str = "sans-serif";
const LINE_HEIGHT_FACTOR: f32 = 1.2;
const MIN_FONT_SIZE: f32 = 0.01;
const MAX_FONT_SIZE: f32 = 4096.0;
const MEASURE_CACHE_MAX_ENTRIES: usize = 4096;
const MEASURE_CACHE_MAX_TEXT_BYTES: usize = 2048;
/// Ratio of the line box above the baseline used by the synthetic fallback
/// metrics when no font is available.
const FALLBACK_ASCENT_RATIO: f32 = 0.8;

// Text decoration flags (CSS `text-decoration-line`).
bitflags! {
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct TextDecorations: u8 {
        /// Underline below the baseline.
        const UNDERLINE = 1 << 0;
        /// Line through the middle of the text.
        const LINE_THROUGH = 1 << 1;
        /// Line above the text.
        const OVERLINE = 1 << 2;
    }
}

/// Styling for a single run of text, in logical CSS pixels.
///
/// `font_family` is a CSS-style fallback list; generic families
/// (`sans-serif`, `serif`, `monospace`, `system-ui`, `ui-sans-serif`,
/// `cursive`, `fantasy`) are mapped to installed fonts. Unknown families are
/// skipped in favour of the next entry, then the generic fallback.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// Ordered list of font family names.
    pub font_family: Vec<String>,
    /// Font size in logical pixels.
    pub font_size: f32,
    /// CSS font weight (`1..=1000`, `400` is normal).
    pub font_weight: u16,
    /// Whether the text is italic.
    pub italic: bool,
    /// Straight-alpha text color.
    pub color: Color,
    /// Additional spacing between characters, in logical pixels.
    pub letter_spacing: f32,
    /// Text decorations to paint with the run.
    pub decoration: TextDecorations,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_family: vec![DEFAULT_FONT_FAMILY.to_string()],
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            color: Color::BLACK,
            letter_spacing: 0.0,
            decoration: TextDecorations::empty(),
        }
    }
}

impl TextStyle {
    /// Construct a style with the given family, size, weight and color.
    pub fn new(font_family: Vec<String>, font_size: f32, font_weight: u16, color: Color) -> Self {
        Self {
            font_family,
            font_size,
            font_weight,
            color,
            ..Self::default()
        }
    }
}

/// Metrics of a single shaped line or text block, in logical pixels.
///
/// `ascent` and `descent` are always positive for valid styles and satisfy
/// `height == ascent + descent` for a single line. `ascent` is the distance
/// from the top of the line box to the baseline, which layout uses to convert
/// a top-left text position into a baseline origin for [`crate::DisplayItem::DrawText`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextMetrics {
    /// Total advance width of the text.
    pub width: f32,
    /// Total line-box height.
    pub height: f32,
    /// Distance from the line-box top to the baseline.
    pub ascent: f32,
    /// Distance from the baseline to the line-box bottom.
    pub descent: f32,
}

impl TextMetrics {
    /// Zero metrics (used for invalid styles or empty input guards).
    pub const ZERO: Self = Self {
        width: 0.0,
        height: 0.0,
        ascent: 0.0,
        descent: 0.0,
    };

    /// Whether any dimension is non-zero.
    pub fn is_zero(&self) -> bool {
        self.width == 0.0 && self.height == 0.0 && self.ascent == 0.0 && self.descent == 0.0
    }
}

/// Families resolved from the installed font database for CSS generic names.
#[derive(Clone, Debug, Default)]
struct ResolvedFamilies {
    sans_serif: Option<String>,
    serif: Option<String>,
    monospace: Option<String>,
    cursive: Option<String>,
    fantasy: Option<String>,
}

const SANS_PREFS: &[&str] = &[
    "dejavu sans",
    "noto sans",
    "liberation sans",
    "ubuntu sans",
    "ubuntu",
    "arial",
    "helvetica",
    "freesans",
    "free sans",
    "open sans",
    "roboto",
    "segoe ui",
    "cantarell",
    "wqy zenhei",
    "ipagothic",
];
const SERIF_PREFS: &[&str] = &[
    "dejavu serif",
    "noto serif",
    "liberation serif",
    "times new roman",
    "freeserif",
    "free serif",
    "georgia",
    "ubuntu serif",
];
const MONO_PREFS: &[&str] = &[
    "dejavu sans mono",
    "noto sans mono",
    "liberation mono",
    "jetbrains mono",
    "ubuntu mono",
    "courier new",
    "freemono",
    "free mono",
];
const CURSIVE_PREFS: &[&str] = &["comic sans ms", "z003", "urw chancery l"];
const FANTASY_PREFS: &[&str] = &["impact", "papyrus", "urw bookman"];

#[derive(Clone, Debug)]
struct MeasureCacheEntry {
    text: Box<str>,
    font_family: Vec<String>,
    font_size_bits: u32,
    font_weight: u16,
    italic: bool,
    letter_spacing_bits: u32,
    metrics: TextMetrics,
}

impl MeasureCacheEntry {
    fn matches(&self, text: &str, style: &TextStyle) -> bool {
        self.text.as_ref() == text
            && self.font_size_bits == style.font_size.to_bits()
            && self.font_weight == style.font_weight
            && self.italic == style.italic
            && self.letter_spacing_bits == style.letter_spacing.to_bits()
            && self.font_family.len() == style.font_family.len()
            && self
                .font_family
                .iter()
                .zip(style.font_family.iter())
                .all(|(a, b)| a == b)
    }
}

/// Lazily-initialized fonts and shaping state.
///
/// Constructing this struct scans all system fonts and allocates the
/// `cosmic-text` database, so it is only created on the first non-empty text
/// operation.
struct FontState {
    font_system: FontSystem,
    buffer: Buffer,
    available_families: FxHashMap<String, String>,
    resolved: Arc<ResolvedFamilies>,
    has_fonts: bool,
    face_count: usize,
}

impl FontState {
    fn load() -> Self {
        let font_system = FontSystem::new();
        let (available_families, resolved, face_count) = collect_families(&font_system);
        let has_fonts = face_count > 0;
        let metrics = Metrics::new(16.0, 16.0 * LINE_HEIGHT_FACTOR);
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_hinting(cosmic_text::Hinting::Disabled);
        Self {
            font_system,
            buffer,
            available_families,
            resolved: Arc::new(resolved),
            has_fonts,
            face_count,
        }
    }
}

/// Text shaping and measurement engine.
///
/// One instance should be shared per layout/rasterization worker. Creating an
/// engine is cheap: system fonts (`cosmic-text::FontSystem`) are loaded lazily
/// on the first non-empty measurement or shaping operation, so workers that
/// never draw text (for example an `about:blank` tab rasterizer) never scan
/// the font database.
pub struct TextEngine {
    state: Option<Box<FontState>>,
    measure_cache: FxHashMap<u64, MeasureCacheEntry>,
    #[cfg(test)]
    init_count: usize,
}

impl std::fmt::Debug for TextEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (loaded, has_fonts, face_count) = match self.state.as_deref() {
            Some(state) => (true, state.has_fonts, state.face_count),
            None => (false, false, 0),
        };
        f.debug_struct("TextEngine")
            .field("fonts_loaded", &loaded)
            .field("has_fonts", &has_fonts)
            .field("face_count", &face_count)
            .field("cached_measurements", &self.measure_cache.len())
            .finish_non_exhaustive()
    }
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    /// Create a lazy engine.
    ///
    /// This performs no I/O, allocates no font data and does not scan system
    /// fonts. Fonts are initialized on the first non-empty [`Self::measure`],
    /// [`Self::measure_paragraph`] or shaping call (or explicitly via
    /// [`Self::ensure_fonts_loaded`]).
    pub fn new() -> Self {
        Self {
            state: None,
            measure_cache: FxHashMap::default(),
            #[cfg(test)]
            init_count: 0,
        }
    }

    /// Whether the font system has been initialized yet.
    pub fn fonts_loaded(&self) -> bool {
        self.state.is_some()
    }

    /// Force lazy font initialization and report whether any usable font face
    /// was discovered.
    ///
    /// Never panics when no fonts are installed: returns `false` and all
    /// measurements then use deterministic fallback metrics.
    pub fn ensure_fonts_loaded(&mut self) -> bool {
        self.ensure_initialized()
            .is_some_and(|state| state.has_fonts)
    }

    /// Whether at least one usable system font face was discovered.
    ///
    /// Font initialization is lazy: before fonts have been loaded (for example
    /// right after [`TextEngine::new`]), this returns `false` without forcing
    /// a scan. Call [`TextEngine::ensure_fonts_loaded`] to force loading.
    pub fn has_fonts(&self) -> bool {
        self.state.as_deref().is_some_and(|state| state.has_fonts)
    }

    /// Number of installed font faces discovered, or `0` when fonts have not
    /// been loaded yet (lazy initialization).
    pub fn face_count(&self) -> usize {
        self.state.as_deref().map_or(0, |state| state.face_count)
    }

    /// Measure a single-line string in logical pixels.
    ///
    /// The returned `width` includes `style.letter_spacing`; `height` is the
    /// line-box height (`ascent + descent`). If `text` contains `\n`, the
    /// width is the widest line and the height is the sum of line heights.
    /// Invalid styles (non-finite or non-positive `font_size`) return
    /// [`TextMetrics::ZERO`].
    ///
    /// Empty text returns zero width and synthetic line-box metrics without
    /// initializing fonts. Non-empty text initializes fonts on first use.
    pub fn measure(&mut self, text: &str, style: &TextStyle) -> TextMetrics {
        let Some(font_size) = sanitize_font_size(style.font_size) else {
            return TextMetrics::ZERO;
        };
        if text.is_empty() {
            return synthetic_metrics(font_size);
        }

        let hash = hash_measure(text, style);
        if let Some(entry) = self.measure_cache.get(&hash) {
            if entry.matches(text, style) {
                return entry.metrics;
            }
        }

        if !self.ensure_fonts_loaded() {
            return fallback_measure(text, style, font_size);
        }

        let metrics = self.measure_uncached(text, style, font_size);

        if text.len() <= MEASURE_CACHE_MAX_TEXT_BYTES {
            if self.measure_cache.len() >= MEASURE_CACHE_MAX_ENTRIES {
                self.measure_cache.clear();
            }
            self.measure_cache.insert(
                hash,
                MeasureCacheEntry {
                    text: text.into(),
                    font_family: style.font_family.clone(),
                    font_size_bits: style.font_size.to_bits(),
                    font_weight: style.font_weight,
                    italic: style.italic,
                    letter_spacing_bits: style.letter_spacing.to_bits(),
                    metrics,
                },
            );
        }
        metrics
    }

    /// Measure a (possibly wrapping) paragraph within `max_width` logical
    /// pixels.
    ///
    /// Uses word-or-glyph wrapping (which also breaks CJK text at character
    /// boundaries). Passing `None` or a non-positive width disables wrapping.
    /// The returned width is the widest laid-out line, and the height is the
    /// sum of all line-box heights. Empty text returns zero width and a
    /// synthetic line height without initializing fonts.
    pub fn measure_paragraph(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> Size {
        let Some(font_size) = sanitize_font_size(style.font_size) else {
            return Size::ZERO;
        };
        let width_opt = max_width.filter(|w| w.is_finite() && *w > 0.0);
        if text.is_empty() {
            return Size::new(0.0, line_height_for(font_size));
        }
        if !self.ensure_fonts_loaded() {
            return fallback_paragraph(text, style, font_size, width_opt);
        }
        let wrap = if width_opt.is_some() {
            Wrap::WordOrGlyph
        } else {
            Wrap::None
        };
        if !self.shape_line(text, style, width_opt, wrap) {
            return fallback_paragraph(text, style, font_size, width_opt);
        }
        let Some(state) = self.state.as_deref_mut() else {
            return fallback_paragraph(text, style, font_size, width_opt);
        };
        let mut max_line_width = 0.0f32;
        let mut total_height = 0.0f32;
        let mut any = false;
        for run in state.buffer.layout_runs() {
            any = true;
            max_line_width = max_line_width.max(run.line_w);
            total_height += run.line_height;
        }
        if !any {
            total_height = line_height_for(font_size);
        }
        Size::new(max_line_width.max(0.0), total_height.max(0.0))
    }

    /// Clear measurement caches (keeps fonts and the shaping buffer, and does
    /// not initialize lazy fonts).
    pub fn clear_caches(&mut self) {
        self.measure_cache.clear();
    }

    /// Release cached allocations and reset the shaping buffer contents.
    ///
    /// Does not initialize lazy fonts; an already-loaded font system is
    /// retained so subsequent text work does not rescan system fonts.
    pub fn trim_memory(&mut self) {
        self.measure_cache.clear();
        self.measure_cache.shrink_to_fit();
        if let Some(state) = self.state.as_deref_mut() {
            let attrs = Attrs::new();
            state.buffer.set_text("", &attrs, Shaping::Advanced, None);
            state.buffer.lines.shrink_to_fit();
        }
    }

    /// Approximate retained bytes (measurement cache plus, once initialized,
    /// fonts metadata and the shaping buffer).
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>();
        for entry in self.measure_cache.values() {
            bytes = bytes.saturating_add(std::mem::size_of::<MeasureCacheEntry>());
            bytes = bytes.saturating_add(entry.text.len());
            bytes = bytes.saturating_add(
                entry
                    .font_family
                    .iter()
                    .map(|f| f.len() + std::mem::size_of::<String>())
                    .sum::<usize>(),
            );
        }
        if let Some(state) = self.state.as_deref() {
            bytes = bytes.saturating_add(std::mem::size_of::<FontState>());
            bytes = bytes.saturating_add(
                state
                    .buffer
                    .lines
                    .iter()
                    .map(|line| line.text().len())
                    .sum::<usize>(),
            );
            bytes = bytes.saturating_add(
                state.buffer.lines.capacity() * std::mem::size_of::<cosmic_text::BufferLine>(),
            );
            bytes = bytes.saturating_add(
                state
                    .available_families
                    .iter()
                    .map(|(k, v)| k.len() + v.len() + 2 * std::mem::size_of::<String>())
                    .sum::<usize>(),
            );
            // Rough fixed overhead for the font database, fallback tables and
            // internal cosmic-text caches.
            bytes = bytes.saturating_add(state.face_count.saturating_mul(512));
            bytes = bytes.saturating_add(4096);
        }
        bytes
    }

    /// Lazily load system fonts, returning the initialized state.
    fn ensure_initialized(&mut self) -> Option<&mut FontState> {
        if self.state.is_none() {
            self.state = Some(Box::new(FontState::load()));
            #[cfg(test)]
            {
                self.init_count += 1;
            }
        }
        self.state.as_deref_mut()
    }

    /// Borrow the shaped buffer and font system for rasterization after
    /// [`Self::prepare_for_draw`] succeeded.
    pub(crate) fn font_parts_mut(&mut self) -> Option<(&mut FontSystem, &mut Buffer)> {
        let state = self.state.as_deref_mut()?;
        Some((&mut state.font_system, &mut state.buffer))
    }

    /// Shape `text` into the reusable buffer for rasterization.
    ///
    /// Returns `false` when the style is invalid or no fonts are available.
    pub(crate) fn prepare_for_draw(&mut self, text: &str, style: &TextStyle) -> bool {
        self.shape_line(text, style, None, Wrap::None)
    }

    fn measure_uncached(&mut self, text: &str, style: &TextStyle, font_size: f32) -> TextMetrics {
        if !self.shape_line(text, style, None, Wrap::None) {
            return fallback_measure(text, style, font_size);
        }
        let Some(state) = self.state.as_deref_mut() else {
            return fallback_measure(text, style, font_size);
        };
        let FontState {
            font_system,
            buffer,
            ..
        } = state;
        let mut runs: Vec<(usize, f32, f32)> = Vec::new();
        for run in buffer.layout_runs() {
            runs.push((run.line_i, run.line_w, run.line_height));
        }
        if runs.is_empty() {
            return synthetic_metrics(font_size);
        }

        let mut width = 0.0f32;
        let mut height = 0.0f32;
        let mut ascent = 0.0f32;
        let mut descent = 0.0f32;
        for (index, (line_i, line_w, line_height)) in runs.iter().copied().enumerate() {
            let (max_ascent, max_descent) = buffer
                .line_layout(font_system, line_i)
                .and_then(|lines| lines.first())
                .map(|line| (line.max_ascent, line.max_descent))
                .unwrap_or((0.0, 0.0));
            let glyph_height = (max_ascent + max_descent).max(0.0);
            let line_h = line_height.max(glyph_height).max(0.0);
            width = width.max(line_w.max(0.0));
            height += line_h;
            if index == 0 {
                let leading = (line_h - glyph_height).max(0.0) * 0.5;
                ascent = leading + max_ascent.max(0.0);
                if ascent <= 0.0 {
                    ascent = line_h * FALLBACK_ASCENT_RATIO;
                }
                descent = (line_h - ascent).max(0.0);
            }
        }

        if height <= 0.0 {
            return synthetic_metrics(font_size);
        }
        if ascent <= 0.0 {
            ascent = height * FALLBACK_ASCENT_RATIO;
            descent = (height - ascent).max(0.0);
        }
        TextMetrics {
            width,
            height,
            ascent,
            descent,
        }
    }

    fn shape_line(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        wrap: Wrap,
    ) -> bool {
        let Some(font_size) = sanitize_font_size(style.font_size) else {
            return false;
        };
        let Some(state) = self.ensure_initialized() else {
            return false;
        };
        if !state.has_fonts {
            return false;
        }
        let resolved = Arc::clone(&state.resolved);
        let family_name = resolve_family_name(&state.available_families, style, &resolved);
        let family = match family_name.as_deref() {
            Some(name) => Family::Name(name),
            None => Family::SansSerif,
        };
        let attrs = build_attrs(style, font_size, family);
        state
            .buffer
            .set_metrics(Metrics::new(font_size, line_height_for(font_size)));
        state.buffer.set_wrap(wrap);
        state.buffer.set_size(max_width, None);
        state.buffer.set_text(text, &attrs, Shaping::Advanced, None);
        state
            .buffer
            .shape_until_scroll(&mut state.font_system, false);
        true
    }
}

fn resolve_family_name(
    available_families: &FxHashMap<String, String>,
    style: &TextStyle,
    resolved: &ResolvedFamilies,
) -> Option<String> {
    for raw in &style.font_family {
        let name = raw.trim().trim_matches(['"', '\'']);
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let generic = match lower.as_str() {
            "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system" => {
                resolved.sans_serif.as_ref()
            }
            "serif" | "ui-serif" => resolved.serif.as_ref(),
            "monospace" | "ui-monospace" => resolved.monospace.as_ref(),
            "cursive" => resolved.cursive.as_ref(),
            "fantasy" => resolved.fantasy.as_ref(),
            _ => {
                if let Some(actual) = available_families.get(&lower) {
                    return Some(actual.clone());
                }
                None
            }
        };
        if let Some(found) = generic {
            return Some(found.clone());
        }
        if matches!(
            lower.as_str(),
            "sans-serif" | "system-ui" | "ui-sans-serif" | "-apple-system"
        ) {
            // A generic entry with no resolved family: keep looking in
            // case a later concrete family exists.
            continue;
        }
    }
    resolved
        .sans_serif
        .clone()
        .or_else(|| resolved.serif.clone())
        .or_else(|| resolved.monospace.clone())
        .or_else(|| available_families.values().next().cloned())
}

fn collect_families(
    font_system: &FontSystem,
) -> (FxHashMap<String, String>, ResolvedFamilies, usize) {
    let mut available: FxHashMap<String, String> = FxHashMap::default();
    let mut faces: Vec<(String, bool)> = Vec::new(); // (original family name, monospaced)
    let mut face_count = 0usize;
    for face in font_system.db().faces() {
        face_count += 1;
        if let Some((name, _)) = face.families.first() {
            let lower = name.to_ascii_lowercase();
            available
                .entry(lower.clone())
                .or_insert_with(|| name.clone());
            faces.push((name.clone(), face.monospaced));
        }
    }

    let pick = |prefs: &[&str]| -> Option<String> {
        for pref in prefs {
            if let Some((name, _)) = faces.iter().find(|(n, _)| n.eq_ignore_ascii_case(pref)) {
                return Some(name.clone());
            }
        }
        None
    };

    let sans_serif = pick(SANS_PREFS)
        .or_else(|| {
            faces
                .iter()
                .find(|(n, mono)| {
                    !*mono
                        && !n.to_ascii_lowercase().contains("serif")
                        && !n.to_ascii_lowercase().contains("mono")
                })
                .map(|(n, _)| n.clone())
        })
        .or_else(|| faces.first().map(|(n, _)| n.clone()));
    let serif = pick(SERIF_PREFS)
        .or_else(|| {
            faces
                .iter()
                .find(|(n, _)| {
                    let lower = n.to_ascii_lowercase();
                    lower.contains("serif") && !lower.contains("sans")
                })
                .map(|(n, _)| n.clone())
        })
        .or_else(|| sans_serif.clone());
    let monospace = pick(MONO_PREFS)
        .or_else(|| faces.iter().find(|(_, mono)| *mono).map(|(n, _)| n.clone()))
        .or_else(|| sans_serif.clone());
    let cursive = pick(CURSIVE_PREFS).or_else(|| sans_serif.clone());
    let fantasy = pick(FANTASY_PREFS)
        .or_else(|| serif.clone())
        .or_else(|| sans_serif.clone());

    (
        available,
        ResolvedFamilies {
            sans_serif,
            serif,
            monospace,
            cursive,
            fantasy,
        },
        face_count,
    )
}

fn build_attrs<'a>(style: &TextStyle, font_size: f32, family: Family<'a>) -> Attrs<'a> {
    let weight = if style.font_weight == 0 {
        400
    } else {
        style.font_weight.clamp(1, 1000)
    };
    let mut attrs = Attrs::new()
        .family(family)
        .weight(Weight(weight))
        .style(if style.italic {
            Style::Italic
        } else {
            Style::Normal
        });
    if style.letter_spacing.is_finite() && style.letter_spacing != 0.0 && font_size > 0.0 {
        attrs = attrs.letter_spacing(style.letter_spacing / font_size);
    }
    attrs
}

fn sanitize_font_size(font_size: f32) -> Option<f32> {
    if !font_size.is_finite() || font_size <= 0.0 {
        return None;
    }
    Some(font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE))
}

fn line_height_for(font_size: f32) -> f32 {
    font_size * LINE_HEIGHT_FACTOR
}

fn synthetic_metrics(font_size: f32) -> TextMetrics {
    let height = line_height_for(font_size);
    let ascent = height * FALLBACK_ASCENT_RATIO;
    TextMetrics {
        width: 0.0,
        height,
        ascent,
        descent: height - ascent,
    }
}

fn is_wide_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x2E80..=0x2FDF
            | 0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x31A0..=0x31BF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x2FA1F
    )
}

/// Deterministic fallback width for one character when no fonts are present.
fn fallback_char_width(ch: char, font_size: f32) -> f32 {
    if ch.is_whitespace() && ch != '\u{3000}' {
        font_size * 0.3
    } else if is_wide_char(ch) {
        font_size
    } else if ch.is_ascii() {
        font_size * 0.6
    } else {
        font_size * 0.7
    }
}

fn fallback_line_width(line: &str, style: &TextStyle, font_size: f32) -> f32 {
    let spacing = if style.letter_spacing.is_finite() {
        style.letter_spacing
    } else {
        0.0
    };
    let mut width = 0.0f32;
    for ch in line.chars() {
        width += fallback_char_width(ch, font_size) + spacing;
    }
    width.max(0.0)
}

fn fallback_measure(text: &str, style: &TextStyle, font_size: f32) -> TextMetrics {
    let lh = line_height_for(font_size);
    let mut width = 0.0f32;
    let mut line_count = 0usize;
    for line in text.split('\n') {
        line_count += 1;
        width = width.max(fallback_line_width(line, style, font_size));
    }
    let height = lh * line_count as f32;
    let ascent = height * FALLBACK_ASCENT_RATIO;
    TextMetrics {
        width,
        height,
        ascent,
        descent: height - ascent,
    }
}

fn fallback_paragraph(
    text: &str,
    style: &TextStyle,
    font_size: f32,
    max_width: Option<f32>,
) -> Size {
    let lh = line_height_for(font_size);
    let width_cap = max_width.filter(|w| w.is_finite() && *w > 0.0);
    let mut max_line_width = 0.0f32;
    let mut line_count = 0usize;
    for paragraph in text.split('\n') {
        let mut line_width = 0.0f32;
        for ch in paragraph.chars() {
            let advance = (fallback_char_width(ch, font_size)
                + if style.letter_spacing.is_finite() {
                    style.letter_spacing
                } else {
                    0.0
                })
            .max(0.0);
            if let Some(cap) = width_cap {
                if line_width > 0.0 && line_width + advance > cap {
                    max_line_width = max_line_width.max(line_width);
                    line_count += 1;
                    line_width = 0.0;
                }
            }
            line_width += advance;
        }
        max_line_width = max_line_width.max(line_width);
        line_count += 1;
    }
    Size::new(max_line_width, lh * line_count.max(1) as f32)
}

fn hash_measure(text: &str, style: &TextStyle) -> u64 {
    let mut hasher = FxHasher::default();
    text.hash(&mut hasher);
    for family in &style.font_family {
        family.hash(&mut hasher);
    }
    0xffu8.hash(&mut hasher);
    style.font_size.to_bits().hash(&mut hasher);
    style.font_weight.hash(&mut hasher);
    style.italic.hash(&mut hasher);
    style.letter_spacing.to_bits().hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::field_reassign_with_default
)]
mod tests {
    use super::*;

    #[test]
    fn default_style_matches_spec() {
        let style = TextStyle::default();
        assert_eq!(style.font_family, vec!["sans-serif".to_string()]);
        assert_eq!(style.font_size, 16.0);
        assert_eq!(style.font_weight, 400);
        assert!(!style.italic);
        assert_eq!(style.color, Color::BLACK);
        assert_eq!(style.letter_spacing, 0.0);
        assert!(style.decoration.is_empty());
    }

    #[test]
    fn fallback_metrics_are_deterministic_and_positive() {
        let style = TextStyle::default();
        let latin = fallback_measure("Hello", &style, 16.0);
        assert_eq!(latin.width, 16.0 * 0.6 * 5.0);
        assert!(latin.height > 0.0);
        assert!(latin.ascent > 0.0);
        assert!(latin.descent > 0.0);
        assert!((latin.ascent + latin.descent - latin.height).abs() < 1e-4);

        let jp = fallback_measure("日本語", &style, 16.0);
        assert_eq!(jp.width, 16.0 * 3.0);
        assert!(jp.height > 0.0);

        let mut spaced = style.clone();
        spaced.letter_spacing = 2.0;
        let spaced_metrics = fallback_measure("abc", &spaced, 16.0);
        assert_eq!(spaced_metrics.width, 16.0 * 0.6 * 3.0 + 2.0 * 3.0);
    }

    #[test]
    fn fallback_paragraph_wraps() {
        let style = TextStyle::default();
        let size = fallback_paragraph("aaaa bbbb", &style, 10.0, Some(30.0));
        assert!(size.height > 10.0 * 1.2);
        assert!(size.width <= 30.0 + 1e-3);
    }

    #[test]
    fn invalid_styles_return_zero() {
        let mut engine = TextEngine::new();
        let mut style = TextStyle::default();
        style.font_size = f32::NAN;
        assert_eq!(engine.measure("abc", &style), TextMetrics::ZERO);
        style.font_size = -5.0;
        assert_eq!(engine.measure("abc", &style), TextMetrics::ZERO);
        style.font_size = 16.0;
        assert_eq!(engine.measure("", &style).width, 0.0);
        assert!(engine.measure("", &style).height > 0.0);
        // Invalid and empty measurements never initialize fonts.
        assert!(!engine.fonts_loaded());
        assert!(!engine.has_fonts());
        assert_eq!(engine.face_count(), 0);
    }

    #[test]
    fn lazy_font_initialization() {
        let mut engine = TextEngine::new();
        assert!(!engine.fonts_loaded());
        assert!(!engine.has_fonts());
        assert_eq!(engine.face_count(), 0);
        let base_bytes = engine.estimated_bytes();
        assert!(
            base_bytes < 64 * 1024,
            "lazy engine should have a small footprint, got {base_bytes} bytes"
        );
        let style = TextStyle::default();

        // Empty text operations must not load fonts or fail.
        let empty = engine.measure("", &style);
        assert_eq!(empty.width, 0.0);
        assert!(empty.height > 0.0);
        let empty_para = engine.measure_paragraph("", &style, Some(50.0));
        assert_eq!(empty_para.width, 0.0);
        assert!(empty_para.height > 0.0);
        engine.clear_caches();
        engine.trim_memory();
        assert!(!engine.fonts_loaded());
        assert_eq!(engine.init_count, 0);
        assert_eq!(engine.estimated_bytes(), base_bytes);

        // First non-empty measurement initializes fonts exactly once.
        let first = engine.measure("Hello", &style);
        assert!(first.width > 0.0);
        assert!(engine.fonts_loaded());
        assert_eq!(engine.init_count, 1);
        let faces = engine.face_count();
        let loaded_bytes = engine.estimated_bytes();
        assert!(loaded_bytes >= base_bytes);

        // Repeated calls use the cache / existing state without re-loading.
        let second = engine.measure("Hello", &style);
        assert_eq!(first, second);
        let paragraph = engine.measure_paragraph("Hello world", &style, Some(100.0));
        assert!(paragraph.width > 0.0);
        let jp = engine.measure("日本語", &style);
        assert!(jp.width > 0.0);
        assert_eq!(engine.init_count, 1);
        assert_eq!(engine.face_count(), faces);

        // Debug formatting must not force lazy initialization.
        let lazy = TextEngine::new();
        let debug = format!("{lazy:?}");
        assert!(debug.contains("fonts_loaded: false"));
        assert!(!lazy.fonts_loaded());

        // Explicit initialization reports the same result as lazy loading.
        let mut forced = TextEngine::new();
        let forced_has = forced.ensure_fonts_loaded();
        assert!(forced.fonts_loaded());
        assert_eq!(forced_has, forced.has_fonts());
        assert_eq!(forced_has, engine.has_fonts());
    }

    #[test]
    fn measures_latin_and_japanese() {
        let mut engine = TextEngine::new();
        let style = TextStyle::default();
        let latin = engine.measure("Hello world", &style);
        assert!(latin.width > 0.0, "latin width must be positive");
        assert!(latin.height > 0.0);
        assert!(latin.ascent > 0.0);
        assert!(latin.descent > 0.0);
        assert!((latin.ascent + latin.descent - latin.height).abs() < 0.05);

        let jp = engine.measure("日本語のテキスト", &style);
        assert!(jp.width > 0.0, "japanese width must be positive");
        assert!(jp.height > 0.0);
    }

    #[test]
    fn letter_spacing_increases_width() {
        let mut engine = TextEngine::new();
        let style = TextStyle::default();
        let plain = engine.measure("abcdef", &style);
        let mut spaced_style = style.clone();
        spaced_style.letter_spacing = 4.0;
        let spaced = engine.measure("abcdef", &spaced_style);
        assert!(
            spaced.width > plain.width + 10.0,
            "plain={} spaced={}",
            plain.width,
            spaced.width
        );
    }

    #[test]
    fn cache_hits_and_invalidation() {
        let mut engine = TextEngine::new();
        let style = TextStyle::default();
        let first = engine.measure("cache me", &style);
        let second = engine.measure("cache me", &style);
        assert_eq!(first, second);
        if engine.has_fonts() {
            let before = engine.estimated_bytes();
            engine.clear_caches();
            assert!(engine.estimated_bytes() <= before);
            let third = engine.measure("cache me", &style);
            assert_eq!(first, third);
        }
    }

    #[test]
    fn family_resolution_maps_generics() {
        let available: FxHashMap<String, String> = FxHashMap::default();
        let resolved = ResolvedFamilies {
            sans_serif: Some("Test Sans".into()),
            serif: Some("Test Serif".into()),
            monospace: Some("Test Mono".into()),
            cursive: Some("Test Cursive".into()),
            fantasy: Some("Test Fantasy".into()),
        };
        let mut style = TextStyle::default();
        style.font_family = vec!["monospace".into()];
        assert_eq!(
            resolve_family_name(&available, &style, &resolved).as_deref(),
            Some("Test Mono")
        );
        style.font_family = vec!["definitely-not-installed-xyz".into(), "serif".into()];
        assert_eq!(
            resolve_family_name(&available, &style, &resolved).as_deref(),
            Some("Test Serif")
        );
        style.font_family = vec!["definitely-not-installed-xyz".into()];
        assert_eq!(
            resolve_family_name(&available, &style, &resolved).as_deref(),
            Some("Test Sans")
        );
    }
}
