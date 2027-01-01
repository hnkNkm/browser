//! Per-tab page engine state, layout/paint helpers and accessors.
//!
//! [`PageEngine`] is **not `Send`**: it owns a `Box<dyn JsEngine>` whose
//! QuickJS backend is single-threaded. Each tab lives on its own worker thread
//! ([`crate::TabWorker`]) or on the caller's thread (headless helpers/tests).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use browser_common::{
    Color, CursorIcon, FrameId, ImageId, InnerScrollEntry, MediaCommand, MemoryUsage, NodeId,
    Point, Rect, RenderedFrame, SecurityState, Size, TabId, TabMemoryStats, Url,
};
use browser_css::{ComputedStyle, FontFace, MediaContext, Origin, StyleSheet, StyleTree};
use browser_dom::{DomTree, NodeFlags};
use browser_gfx::raster::OverlayLayer;
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, MAX_FRAME_DIMENSION,
    MAX_FRAME_PIXELS, Rasterizer, TextStyle,
};
use browser_js::JsEngine;
use browser_layout::{
    FindHighlight, FindMatch, LayoutContext, LayoutTree, SelectionHighlight, TextSelection,
};
use browser_net::{CancellationToken, CspPolicy, NetClient};
use browser_storage::Storage;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::config::EngineConfig;
use crate::forms;
use crate::frame_pool::{FrameBufferPool, FrameBufferPoolStats};
use crate::frames::{
    FrameBudget, FrameDocument, FrameLimits, FrameLoadState, FrameTree, HitTarget, MAX_FRAME_DEPTH,
};
use crate::js_host::{ImportMap, NavRequest, ScrollRequest};
use crate::util::{about_blank_url, unix_now_ms};

/// Height of one row in the native `<select>` dropdown overlay (unzoomed CSS
/// pixels). Option rows start at the select's bottom edge.
pub const SELECT_OPTION_HEIGHT: f32 = 24.0;

/// Bounded pending-command capacity for per-tab background persistence.
const PERSIST_QUEUE_CAPACITY: usize = 4096;

/// Background storage writes queued by one tab, executed on a dedicated
/// writer thread. Enqueueing never blocks the tab worker: pending visits stay
/// FIFO while site-setting toggles coalesce latest-wins per `(kind, host)`.
/// The pending queue is bounded; overflow first coalesces duplicate URL visits
/// and otherwise drops the oldest pending visit (or oldest entry) with a
/// warning. Falls back to synchronous writes when the writer could not be
/// spawned or has disconnected.
enum PersistCommand {
    RecordVisit { url: String, title: String },
    SetSiteBlocker { host: String, value: Option<bool> },
    SetSiteJs { host: String, value: Option<bool> },
}

impl PersistCommand {
    fn is_site_setting(&self) -> bool {
        matches!(self, Self::SetSiteBlocker { .. } | Self::SetSiteJs { .. })
    }

    fn same_site_key(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SetSiteBlocker { host: a, .. }, Self::SetSiteBlocker { host: b, .. })
            | (Self::SetSiteJs { host: a, .. }, Self::SetSiteJs { host: b, .. }) => a == b,
            _ => false,
        }
    }

    fn update_site_value_from(&mut self, other: &Self) {
        match (self, other) {
            (Self::SetSiteBlocker { value: dst, .. }, Self::SetSiteBlocker { value: src, .. })
            | (Self::SetSiteJs { value: dst, .. }, Self::SetSiteJs { value: src, .. }) => {
                *dst = *src;
            }
            _ => {}
        }
    }
}

struct PersistQueueState {
    queue: VecDeque<PersistCommand>,
    closed: bool,
}

/// Non-blocking bounded coalescing queue shared with the writer thread.
struct PersistQueue {
    state: Mutex<PersistQueueState>,
    ready: Condvar,
    capacity: usize,
    worker_alive: AtomicBool,
}

impl PersistQueue {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(PersistQueueState {
                queue: VecDeque::new(),
                closed: false,
            }),
            ready: Condvar::new(),
            capacity: capacity.max(1),
            worker_alive: AtomicBool::new(true),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PersistQueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Enqueue without blocking. Returns `Err(command)` when the writer is
    /// closed, gone, or the bounded queue is saturated so the caller can
    /// persist synchronously instead of losing the command.
    fn enqueue(&self, command: PersistCommand) -> Result<(), PersistCommand> {
        if !self.worker_alive.load(Ordering::Acquire) {
            return Err(command);
        }
        let mut state = self.lock_state();
        if state.closed || !self.worker_alive.load(Ordering::Acquire) {
            return Err(command);
        }
        if command.is_site_setting()
            && let Some(existing) = state
                .queue
                .iter_mut()
                .find(|pending| pending.same_site_key(&command))
        {
            existing.update_site_value_from(&command);
            return Ok(());
        }
        if state.queue.len() >= self.capacity {
            // Overflow policy: coalesce a duplicate URL visit in place
            // (latest title wins, FIFO position kept); otherwise let the
            // caller apply the command synchronously so no visit/setting is
            // dropped. The tab worker only blocks on storage when the queue
            // is saturated.
            if let PersistCommand::RecordVisit { url, title } = &command
                && let Some(PersistCommand::RecordVisit {
                    title: existing, ..
                }) = state.queue.iter_mut().find(
                    |pending| matches!(pending, PersistCommand::RecordVisit { url: u, .. } if u == url),
                )
            {
                existing.clone_from(title);
                return Ok(());
            }
            return Err(command);
        }
        state.queue.push_back(command);
        self.ready.notify_one();
        Ok(())
    }

    fn pop_blocking(&self) -> Option<PersistCommand> {
        let mut state = self.lock_state();
        loop {
            if let Some(command) = state.queue.pop_front() {
                return Some(command);
            }
            if state.closed {
                return None;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(|poison| poison.into_inner());
        }
    }

    fn close(&self) {
        let mut state = self.lock_state();
        state.closed = true;
        self.ready.notify_all();
    }
}

struct PersistWorkerAlive<'a>(&'a AtomicBool);

impl Drop for PersistWorkerAlive<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct PersistWriter {
    queue: Option<Arc<PersistQueue>>,
    handle: Option<std::thread::JoinHandle<()>>,
    storage: Option<Arc<Mutex<Storage>>>,
}

impl PersistWriter {
    fn new(tab_id: TabId, storage: Option<Arc<Mutex<Storage>>>) -> Self {
        let Some(storage) = storage else {
            return Self {
                queue: None,
                handle: None,
                storage: None,
            };
        };
        let queue = Arc::new(PersistQueue::new(PERSIST_QUEUE_CAPACITY));
        let worker_queue = Arc::clone(&queue);
        let worker_storage = Arc::clone(&storage);
        let spawned = std::thread::Builder::new()
            .name(format!("persist-writer-{}", tab_id.raw()))
            .spawn(move || run_persist_writer(worker_queue, worker_storage));
        match spawned {
            Ok(handle) => Self {
                queue: Some(queue),
                handle: Some(handle),
                storage: Some(storage),
            },
            Err(error) => {
                tracing::warn!(
                    %error,
                    "failed to spawn persistence writer; using synchronous writes"
                );
                Self {
                    queue: None,
                    handle: None,
                    storage: Some(storage),
                }
            }
        }
    }

    fn enqueue(&self, command: PersistCommand) {
        if let Some(queue) = &self.queue {
            if let Err(command) = queue.enqueue(command) {
                // Writer disconnected or the bounded queue saturated; fall
                // back to a synchronous write so the change is not lost.
                self.apply_sync(command);
            }
        } else {
            self.apply_sync(command);
        }
    }

    fn apply_sync(&self, command: PersistCommand) {
        if let Some(storage) = &self.storage {
            apply_persist_command(storage, command);
        }
    }
}

impl Drop for PersistWriter {
    fn drop(&mut self) {
        // Closing the queue lets the writer drain every queued command
        // before exiting; joining guarantees persistence is flushed.
        if let Some(queue) = self.queue.take() {
            queue.close();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_persist_writer(queue: Arc<PersistQueue>, storage: Arc<Mutex<Storage>>) {
    let _alive = PersistWorkerAlive(&queue.worker_alive);
    while let Some(command) = queue.pop_blocking() {
        apply_persist_command(&storage, command);
    }
}

fn apply_persist_command(storage: &Arc<Mutex<Storage>>, command: PersistCommand) {
    let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
    match command {
        PersistCommand::RecordVisit { url, title } => {
            if let Err(error) = guard.record_visit(&url, &title) {
                tracing::warn!(%error, "failed to record history visit");
            }
        }
        PersistCommand::SetSiteBlocker { host, value } => {
            if let Err(error) = guard.set_blocker_enabled(&host, value) {
                tracing::warn!(%error, host, "failed to persist blocker site setting");
            }
        }
        PersistCommand::SetSiteJs { host, value } => {
            if let Err(error) = guard.set_js_enabled(&host, value) {
                tracing::warn!(%error, host, "failed to persist JS site setting");
            }
        }
    }
}

struct PageImageResolver<'a> {
    node_images: &'a FxHashMap<NodeId, (ImageId, Size)>,
    url_images: &'a FxHashMap<String, (ImageId, Size)>,
    base_url: &'a Url,
    media_states: &'a FxHashMap<NodeId, crate::media::MediaElementState>,
}

impl browser_layout::ImageResolver for PageImageResolver<'_> {
    fn image(&self, node: NodeId) -> Option<(ImageId, Size)> {
        self.node_images.get(&node).copied()
    }

    fn media_size(&self, node: NodeId) -> Option<Size> {
        self.media_states
            .get(&node)
            .and_then(crate::media::media_dimensions)
    }

    fn background_image(
        &self,
        _node: NodeId,
        url: &str,
        base: Option<&str>,
    ) -> Option<(ImageId, Size)> {
        let base = base
            .and_then(|b| Url::parse(b).ok())
            .unwrap_or_else(|| self.base_url.clone());
        let abs = crate::load::resolve_url(&base, url)?;
        self.url_images.get(abs.as_str()).copied()
    }
}

/// Internal mode of a document load.
#[derive(Debug, Clone)]
pub(crate) enum LoadMode {
    /// Normal navigation that pushes a new session history entry.
    Normal,
    /// Reload: keep the history stack/index.
    Reload,
    /// `location.replace`: keep the history stack/index, replacing the current entry.
    Replace,
    /// Back/forward navigation to `index`, restoring `scroll`.
    History { index: usize, scroll: Point },
    /// Snapshot restoration (history/scroll/zoom applied afterwards).
    Restore,
}

/// POST payload attached to a document navigation.
#[derive(Debug, Clone)]
pub(crate) struct PostRequest {
    pub body: Vec<u8>,
    pub content_type: String,
}

/// A web font URL already decoded and registered with the text engine.
#[derive(Debug, Clone)]
pub(crate) struct LoadedWebFont {
    /// Internal font family name reported by the font database.
    pub(crate) family: Option<String>,
}

/// Physical pixel width of one content-anchored scroll tile.
const SCROLL_TILE_WIDTH: u32 = 256;
/// Physical pixel height of one content-anchored scroll tile.
const SCROLL_TILE_HEIGHT: u32 = 128;
/// Bytes retained by one fully cached scroll tile.
const SCROLL_TILE_BYTES: usize = (SCROLL_TILE_WIDTH as usize) * (SCROLL_TILE_HEIGHT as usize) * 4;
/// Base scroll tile cache budget for ordinary viewports (64 MiB).
const SCROLL_TILE_BASE_BUDGET: usize = 64 * 1024 * 1024;
/// Hard upper bound for the adaptive per-tab scroll tile cache (256 MiB).
const SCROLL_TILE_MAX_BUDGET: usize = 256 * 1024 * 1024;
/// Extra tile rows retained beyond the largest visible grid so scrolling
/// back and forth does not immediately evict the row just left.
const SCROLL_TILE_SPARE_ROWS: usize = 2;
/// Maximum pixels rasterized in one missing-tile region call (16 MiPixels,
/// 64 MiB temporary RGBA buffer). Larger missing regions are chunked.
const SCROLL_TILE_REGION_MAX_PIXELS: usize = 16 * 1024 * 1024;
/// Maximum number of freed tile pixel buffers retained for reuse (4 MiB).
const SCROLL_TILE_FREE_BUFFERS_MAX: usize = 32;
/// Maximum bytes of a reusable strip rasterization buffer (8 MiB, matching a
/// 16K-wide 128 px strip). Larger missing regions drop their temporary buffer
/// after slicing instead of retaining it.
const SCROLL_STRIP_BUFFER_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Counters describing incremental scroll tile cache behaviour.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollTileStats {
    /// Scroll frames requested through [`PageEngine::paint_scroll_frame`].
    pub frames: u64,
    /// Scroll frames assembled from cached/rasterized tiles.
    pub tile_frames: u64,
    /// Scroll frames that fell back to a full viewport rasterization.
    pub fallback_frames: u64,
    /// Fallbacks caused by the visible tile grid exceeding the cache budget.
    pub fallback_budget: u64,
    /// Fallbacks caused by invalid geometry or a failed tile region render.
    pub fallback_invalid: u64,
    /// Tiles rasterized from missing-tile strip regions.
    pub tiles_rendered: u64,
    /// Tiles seeded by slicing a full non-scroll paint.
    pub tiles_seeded: u64,
    /// Visible tiles satisfied from the tile cache.
    pub tile_hits: u64,
    /// `render_static_region_pixels` calls issued for missing-tile regions.
    pub strip_renders: u64,
    /// Tile cache budget used for the most recent tile frame.
    pub last_budget_bytes: usize,
    /// Bytes required by the visible tile grid for the most recent frame.
    pub last_required_bytes: usize,
    /// Visible tiles that were missing and had to be rasterized for the most
    /// recent tile frame.
    pub last_tiles_missing: u64,
    /// Time spent rasterizing missing-tile strip regions in the most recent
    /// scroll frame.
    pub last_strip_nanos: u64,
    /// Time spent assembling the viewport frame from cached tiles in the most
    /// recent scroll frame.
    pub last_assemble_nanos: u64,
    /// Time spent compositing sticky/fixed overlay scopes onto the assembled
    /// frame in the most recent scroll frame.
    pub last_overlay_nanos: u64,
    /// Total time spent inside `paint_scroll_frame` for the most recent frame.
    pub last_scroll_nanos: u64,
    /// Scroll frames that reused the cached sticky/fixed overlay layer.
    pub overlay_cache_hits: u64,
    /// Scroll frames that rendered the sticky/fixed overlay directly or into
    /// a fresh cached layer.
    pub overlay_cache_misses: u64,
}

fn duration_nanos(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Maximum number of inner scroll offsets persisted per document in session
/// snapshots and history entries.
pub(crate) const INNER_SCROLL_HISTORY_MAX_ENTRIES: usize = 64;

/// Convert a per-container inner scroll map into deterministic, bounded,
/// serializable entries (nonzero finite offsets only).
pub(crate) fn inner_scroll_entries(map: &FxHashMap<NodeId, Point>) -> Vec<InnerScrollEntry> {
    let mut out: Vec<InnerScrollEntry> = map
        .iter()
        .filter_map(|(node, offset)| {
            if !offset.x.is_finite() || !offset.y.is_finite() {
                return None;
            }
            let x = offset.x.max(0.0);
            let y = offset.y.max(0.0);
            (x > 0.0 || y > 0.0).then_some(InnerScrollEntry::new(*node, x, y))
        })
        .collect();
    out.sort_by_key(|entry| entry.node.raw());
    out.truncate(INNER_SCROLL_HISTORY_MAX_ENTRIES);
    out
}

/// Validate restored inner scroll entries against the current DOM/layout,
/// clamping to each container's scrollable overflow and dropping stale nodes.
/// Pushes the resulting offsets into `layout` and returns the retained map.
pub(crate) fn restore_inner_scroll(
    dom: &DomTree,
    layout: &mut LayoutTree,
    entries: &[InnerScrollEntry],
) -> FxHashMap<NodeId, Point> {
    let mut map: FxHashMap<NodeId, Point> = FxHashMap::default();
    for entry in entries.iter().take(INNER_SCROLL_HISTORY_MAX_ENTRIES) {
        if !dom.is_connected(entry.node) {
            continue;
        }
        let Some(max) = layout.max_inner_scroll(entry.node) else {
            continue;
        };
        let x = if entry.x.is_finite() {
            entry.x.max(0.0)
        } else {
            0.0
        };
        let y = if entry.y.is_finite() {
            entry.y.max(0.0)
        } else {
            0.0
        };
        let offset = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
        if offset.x > 0.0 || offset.y > 0.0 {
            map.insert(entry.node, offset);
        }
    }
    layout.set_inner_scroll_offsets(&map);
    map
}

/// Maximum number of columns/rows that can be visible in a physical viewport
/// for any integer scroll offset.
fn scroll_tile_grid_for_physical(width: u32, height: u32) -> (usize, usize) {
    let tile_w = SCROLL_TILE_WIDTH as usize;
    let tile_h = SCROLL_TILE_HEIGHT as usize;
    let cols = if width == 0 {
        0
    } else {
        (width as usize - 1) / tile_w + 2
    };
    let rows = if height == 0 {
        0
    } else {
        (height as usize - 1) / tile_h + 2
    };
    (cols, rows)
}

/// Adaptive scroll tile cache budget for a physical viewport size.
///
/// The budget covers the largest possible visible tile grid plus a couple of
/// spare rows, with a 64 MiB floor and a 256 MiB per-tab cap. This avoids the
/// old fixed 32 MiB cliff where a 3840x2160 viewport could need 270 tiles
/// (33.75 MiB) at some scroll offsets.
fn scroll_tile_budget_for_physical(width: u32, height: u32) -> usize {
    let (cols, rows) = scroll_tile_grid_for_physical(width, height);
    let visible = cols.saturating_mul(rows).saturating_mul(SCROLL_TILE_BYTES);
    let spare = cols
        .saturating_mul(SCROLL_TILE_SPARE_ROWS)
        .saturating_mul(SCROLL_TILE_BYTES);
    visible
        .saturating_add(spare)
        .clamp(SCROLL_TILE_BASE_BUDGET, SCROLL_TILE_MAX_BUDGET)
}

#[derive(PartialEq, Eq)]
struct OverlayLayerKey {
    generation: u64,
    viewport_width: u32,
    viewport_height: u32,
    scale_bits: u32,
    zoom_bits: u32,
    bounds: Vec<(u32, u32, u32, u32)>,
    /// Unclipped visual bounds per top-level overlay scope; changes when
    /// sticky/fixed content moves even if clipped viewport bounds saturate.
    signature: Vec<(i64, i64, i64, i64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TileCacheKey {
    generation: u64,
    viewport_width: u32,
    viewport_height: u32,
    scale_bits: u32,
    zoom_bits: u32,
}

struct TileEntry {
    frame: RenderedFrame,
    generation: u64,
}

/// Content-anchored physical-pixel tile cache used for incremental scroll
/// frames. Tiles are rendered with translation `-tile_origin`, so a frame at
/// any integer physical scroll translation can be assembled by copying tiles
/// without re-rasterizing visible content.
pub(crate) struct ScrollTileCache {
    key: Option<TileCacheKey>,
    tiles: FxHashMap<(i32, i32), TileEntry>,
    order: VecDeque<((i32, i32), u64)>,
    next_generation: u64,
    bytes: usize,
    budget: usize,
    /// Reused horizontal tile-run descriptors for [`Self::assemble`].
    segments_scratch: Vec<(usize, usize, usize, usize)>,
    /// Freed tile pixel buffers retained for the next missing-tile slice so
    /// steady-state scrolling does not allocate/free 128 KiB buffers per tile.
    free_buffers: Vec<Vec<u8>>,
    /// Reusable strip rasterization buffer for missing-tile regions.
    strip_buffer: Vec<u8>,
}

impl Default for ScrollTileCache {
    fn default() -> Self {
        Self {
            key: None,
            tiles: FxHashMap::default(),
            order: VecDeque::new(),
            next_generation: 0,
            bytes: 0,
            budget: SCROLL_TILE_BASE_BUDGET,
            segments_scratch: Vec::new(),
            free_buffers: Vec::new(),
            strip_buffer: Vec::new(),
        }
    }
}

impl ScrollTileCache {
    pub(crate) fn reset(&mut self) {
        self.tiles.clear();
        self.order.clear();
        self.bytes = 0;
        self.key = None;
        self.free_buffers.clear();
        self.strip_buffer = Vec::new();
    }

    /// Take a recycled tile-sized pixel buffer, or an empty buffer to grow.
    fn take_tile_buffer(&mut self) -> Vec<u8> {
        self.free_buffers.pop().unwrap_or_default()
    }

    /// Retain a freed tile pixel buffer for reuse (bounded).
    fn recycle_tile_buffer(&mut self, pixels: Vec<u8>) {
        if pixels.len() == SCROLL_TILE_BYTES
            && pixels.capacity() <= SCROLL_TILE_BYTES.saturating_add(64)
            && self.free_buffers.len() < SCROLL_TILE_FREE_BUFFERS_MAX
        {
            self.free_buffers.push(pixels);
        }
    }

    /// Take the reusable strip rasterization buffer (possibly empty or a
    /// different size; the caller resizes it to the exact strip byte length).
    fn take_strip_buffer(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.strip_buffer)
    }

    /// Retain a strip rasterization buffer for the next missing-tile region
    /// when it is bounded in size.
    fn recycle_strip_buffer(&mut self, pixels: Vec<u8>) {
        if pixels.len() <= SCROLL_STRIP_BUFFER_MAX_BYTES
            && pixels.capacity() <= SCROLL_STRIP_BUFFER_MAX_BYTES
        {
            self.strip_buffer = pixels;
        }
    }

    /// Evict only cached tiles intersecting `content_rect` (unzoomed CSS px).
    pub(crate) fn invalidate_content_rect(
        &mut self,
        content_rect: browser_common::Rect,
        zoom: f32,
        scale_factor: f32,
    ) {
        if self.tiles.is_empty() {
            return;
        }
        let z = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        let s = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let factor = z * s;
        if !content_rect.x.is_finite()
            || !content_rect.y.is_finite()
            || !content_rect.width.is_finite()
            || !content_rect.height.is_finite()
            || content_rect.width <= 0.0
            || content_rect.height <= 0.0
        {
            self.reset();
            return;
        }
        let px0 = (content_rect.x * factor).floor() as i64 - 2;
        let py0 = (content_rect.y * factor).floor() as i64 - 2;
        let px1 = (content_rect.right() * factor).ceil() as i64 + 2;
        let py1 = (content_rect.bottom() * factor).ceil() as i64 + 2;
        let tw = i64::from(SCROLL_TILE_WIDTH);
        let th = i64::from(SCROLL_TILE_HEIGHT);
        let tx0 = (px0.div_euclid(tw)).max(0) as i32;
        let ty0 = (py0.div_euclid(th)).max(0) as i32;
        let tx1 = (px1.div_euclid(tw)).max(0) as i32;
        let ty1 = (py1.div_euclid(th)).max(0) as i32;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if let Some(removed) = self.tiles.remove(&(tx, ty)) {
                    self.bytes = self.bytes.saturating_sub(removed.frame.byte_len());
                    self.recycle_tile_buffer(removed.frame.pixels);
                }
            }
        }
    }

    fn prepare(&mut self, key: TileCacheKey, budget: usize) {
        let budget = budget.clamp(SCROLL_TILE_BASE_BUDGET, SCROLL_TILE_MAX_BUDGET);
        if self.key != Some(key) {
            self.reset();
            self.key = Some(key);
        }
        self.budget = budget;
        if self.bytes > self.budget {
            self.evict_until(self.budget);
        }
    }

    fn touch(&mut self, coord: (i32, i32)) -> bool {
        if !self.tiles.contains_key(&coord) {
            return false;
        }
        self.compact_order_if_needed();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let Some(entry) = self.tiles.get_mut(&coord) else {
            return false;
        };
        entry.generation = generation;
        self.order.push_back((coord, generation));
        true
    }

    fn insert(&mut self, coord: (i32, i32), frame: RenderedFrame) {
        let bytes = frame.byte_len();
        if bytes == 0
            || bytes > self.budget
            || frame.width != SCROLL_TILE_WIDTH
            || frame.height != SCROLL_TILE_HEIGHT
            || !frame.is_valid()
        {
            self.recycle_tile_buffer(frame.pixels);
            return;
        }
        if let Some(old) = self.tiles.remove(&coord) {
            self.bytes = self.bytes.saturating_sub(old.frame.byte_len());
            self.recycle_tile_buffer(old.frame.pixels);
        }
        self.evict_until(self.budget.saturating_sub(bytes));
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.bytes = self.bytes.saturating_add(bytes);
        self.tiles.insert(coord, TileEntry { frame, generation });
        self.order.push_back((coord, generation));
        self.compact_order_if_needed();
    }

    fn evict_until(&mut self, target_bytes: usize) {
        while self.bytes > target_bytes {
            let Some((coord, generation)) = self.order.pop_front() else {
                break;
            };
            if self
                .tiles
                .get(&coord)
                .is_some_and(|entry| entry.generation == generation)
                && let Some(removed) = self.tiles.remove(&coord)
            {
                self.bytes = self.bytes.saturating_sub(removed.frame.byte_len());
                self.recycle_tile_buffer(removed.frame.pixels);
            }
        }
    }

    fn compact_order_if_needed(&mut self) {
        let limit = self.tiles.len().saturating_mul(4).saturating_add(64);
        if self.order.len() <= limit {
            return;
        }
        let mut live: Vec<((i32, i32), u64)> = self
            .tiles
            .iter()
            .map(|(coord, entry)| (*coord, entry.generation))
            .collect();
        live.sort_unstable_by_key(|&(_, generation)| generation);
        self.order.clear();
        self.order.extend(live);
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.bytes)
            .saturating_add(
                self.tiles
                    .capacity()
                    .saturating_mul(std::mem::size_of::<((i32, i32), TileEntry)>()),
            )
            .saturating_add(
                self.order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<((i32, i32), u64)>()),
            )
            .saturating_add(
                self.segments_scratch
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(usize, usize, usize, usize)>()),
            )
            .saturating_add(
                self.free_buffers
                    .iter()
                    .map(|buffer| buffer.capacity())
                    .sum::<usize>(),
            )
            .saturating_add(
                self.free_buffers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<u8>>()),
            )
            .saturating_add(self.strip_buffer.capacity())
    }

    /// Assemble a viewport-sized frame at the physical scroll translation
    /// `(shift_x, shift_y)` from cached content-anchored tiles.
    ///
    /// Every byte of the returned buffer is overwritten by tile copies, so a
    /// recycled buffer from `pool` may safely contain stale pixel data.
    fn assemble(
        &mut self,
        shift_x: i64,
        shift_y: i64,
        width: u32,
        height: u32,
        scale: f32,
        pool: &mut FrameBufferPool,
    ) -> Option<RenderedFrame> {
        let byte_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let tile_w = i64::from(SCROLL_TILE_WIDTH);
        let tile_h = i64::from(SCROLL_TILE_HEIGHT);
        let tile_w_usize = SCROLL_TILE_WIDTH as usize;
        let tile_h_usize = SCROLL_TILE_HEIGHT as usize;
        let tile_row_bytes = tile_w_usize * 4;

        let tx0 = i32::try_from(shift_x.div_euclid(tile_w)).ok()?;
        let tx1 = i32::try_from((shift_x + i64::from(width) - 1).div_euclid(tile_w)).ok()?;
        let ty0 = i32::try_from(shift_y.div_euclid(tile_h)).ok()?;
        let ty1 = i32::try_from((shift_y + i64::from(height) - 1).div_euclid(tile_h)).ok()?;
        if tx0 < 0 || ty0 < 0 || tx1 < tx0 || ty1 < ty0 {
            return None;
        }
        let cols = (tx1 - tx0 + 1) as usize;
        let rows = (ty1 - ty0 + 1) as usize;

        // Horizontal tile runs are identical for every output row. Store
        // source/destination byte offsets so the row loop only adds and copies.
        // Reuse the scratch vector across frames; fill it before borrowing
        // `self.tiles` for the tile frame references.
        self.segments_scratch.clear();
        self.segments_scratch.reserve(cols + 1);
        let mut x = 0u32;
        while x < width {
            let content_x = shift_x + i64::from(x);
            let tx = content_x.div_euclid(tile_w) as i32;
            let lx = (content_x - i64::from(tx) * tile_w) as usize;
            let run = (tile_w_usize - lx).min((width - x) as usize);
            self.segments_scratch
                .push(((tx - tx0) as usize, lx * 4, x as usize * 4, run * 4));
            x += run as u32;
        }
        let segments = &self.segments_scratch;
        let row_bytes = (width as usize).checked_mul(4)?;
        // Validate the run table once so the hot row loop can copy directly
        // without per-segment bounds checks or checked arithmetic.
        if segments
            .iter()
            .any(|&(col, lx_bytes, dst_offset, run_bytes)| {
                col >= cols
                    || lx_bytes.saturating_add(run_bytes) > tile_row_bytes
                    || dst_offset.saturating_add(run_bytes) > row_bytes
            })
        {
            return None;
        }

        // Resolve all visible tile frames once instead of hashing per segment
        // per output row.
        let mut tile_frames: Vec<&RenderedFrame> = Vec::with_capacity(cols.checked_mul(rows)?);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                tile_frames.push(&self.tiles.get(&(tx, ty))?.frame);
            }
        }
        if tile_frames.len() != cols.checked_mul(rows)? {
            return None;
        }

        let start_row = (shift_y.div_euclid(tile_h) - i64::from(ty0)) as usize;
        let start_local_y = shift_y.rem_euclid(tile_h) as usize;
        let needed_rows = start_local_y
            .checked_add(height as usize)?
            .checked_add(tile_h_usize - 1)?
            / tile_h_usize;
        if start_row.checked_add(needed_rows)? > rows {
            return None;
        }
        let mut pixels = pool.take(byte_len);
        if pixels.len() != byte_len {
            return None;
        }
        let mut row_base = start_row * cols;
        let mut local_y = start_local_y;
        for dst_row in pixels.chunks_exact_mut(row_bytes) {
            let row_offset = local_y * tile_row_bytes;
            for &(col, lx_bytes, dst_offset, run_bytes) in segments {
                let frame = tile_frames[row_base + col];
                let start = row_offset + lx_bytes;
                let src = &frame.pixels[start..start + run_bytes];
                dst_row[dst_offset..dst_offset + run_bytes].copy_from_slice(src);
            }
            local_y += 1;
            if local_y == tile_h_usize {
                local_y = 0;
                row_base += cols;
            }
        }
        Some(RenderedFrame::new(width, height, scale, pixels))
    }
}

/// Result of recomputing hover styles from cached stylesheets.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum HoverStyleChange {
    /// No layout- or paint-affecting computed property changed.
    Unchanged,
    /// Only paint properties changed; box styles were updated in place.
    /// `old`/`new` are visual invalidation bounds (unzoomed content CSS px);
    /// `full_reset` requests a conservative tile cache reset.
    PaintOnly {
        old: Option<Rect>,
        new: Option<Rect>,
        full_reset: bool,
    },
    /// Layout-affecting properties changed; a full relayout is required.
    Layout,
}

/// Per-tab page lifecycle orchestrator.
pub struct PageEngine {
    pub(crate) tab_id: TabId,
    pub(crate) cfg: EngineConfig,
    pub(crate) net: NetClient,
    pub(crate) storage: Option<Arc<Mutex<Storage>>>,
    persist: PersistWriter,
    pub(crate) rasterizer: Rasterizer,

    // Document state
    pub(crate) url: Url,
    pub(crate) base_url: Url,
    pub(crate) has_base_element: bool,
    pub(crate) title: String,
    pub(crate) favicon_png: Option<Vec<u8>>,
    pub(crate) security: SecurityState,
    pub(crate) dom: DomTree,
    pub(crate) styles: StyleTree,
    /// Parsed document stylesheets from the last full style rebuild, reused
    /// for hover-only style recomputation without re-parsing CSS.
    pub(crate) cached_sheets: Option<Vec<StyleSheet>>,
    /// Compiled selector/property index for `cached_sheets`.
    pub(crate) cached_style_index: Option<browser_css::StyleIndex>,
    /// DOM stylesheet generation when `cached_sheets`/`cached_style_index`
    /// were built. When it still matches, DOM mutations can restyle from the
    /// cached sheets without re-parsing `<style>`/`<link>` content.
    pub(crate) cached_stylesheet_generation: Option<u64>,
    /// Whether `cached_sheets` contains any `:focus`/`:focus-visible` selector.
    cached_sheets_use_focus: bool,
    /// Laid-out query-container content sizes from the last layout pass.
    pub(crate) container_sizes: browser_css::ContainerSizeMap,
    pub(crate) layout: LayoutTree,
    pub(crate) display_list: DisplayList,
    /// Filtered display list containing sticky/fixed overlay scopes plus the
    /// enclosing transform/clip/opacity context needed to render them
    /// identically to the full display list.
    pub(crate) overlay_display_list: Option<DisplayList>,
    pub(crate) display_list_valid: bool,
    /// A hidden tab was resized/scaled; styles (media queries), layout and
    /// display list must be rebuilt once when it becomes visible again.
    pub(crate) geometry_dirty: bool,
    pub(crate) display_list_generation: u64,
    pub(crate) scroll_tiles: ScrollTileCache,
    /// Reused visible-tile missing mask for [`PageEngine::render_scroll_tiles_inner`].
    scroll_tile_missing: Vec<bool>,
    /// Bounded pool of recycled viewport frame buffers (filled by the UI).
    pub(crate) frame_pool: FrameBufferPool,
    pub(crate) tile_stats: ScrollTileStats,
    /// Cached sticky/fixed overlay layer keyed by visual overlay bounds and
    /// display-list generation.
    overlay_layer: Option<OverlayLayer>,
    overlay_layer_key: Option<OverlayLayerKey>,
    pub(crate) images: FxHashMap<NodeId, (browser_common::ImageId, Size)>,
    /// Per-node `<img>` load state for `naturalWidth`/`complete`/`currentSrc`.
    pub(crate) image_states: FxHashMap<NodeId, crate::load::ImageState>,
    /// Per-node `<video>`/`<audio>` state (Phase 1 media playback).
    pub(crate) media_states: FxHashMap<NodeId, crate::media::MediaElementState>,
    /// Reverse map from media id to owning DOM node.
    pub(crate) media_nodes: FxHashMap<u64, NodeId>,
    /// Monotonic per-engine media id allocator (never reset per document).
    pub(crate) next_media_id: u64,
    /// Commands queued for the main-thread media service.
    pub(crate) pending_media_commands: Vec<(u64, MediaCommand)>,
    /// Media DOM events queued for JS dispatch.
    pub(crate) pending_media_dom_events: Vec<(NodeId, &'static str)>,
    /// Media elements added/changed by JS that need source/attribute sync.
    pub(crate) pending_dynamic_media: Vec<NodeId>,
    /// Re-entrancy guard for media DOM event dispatch.
    pub(crate) dispatching_media_events: bool,
    /// Media Source Extensions state (MediaSource/SourceBuffer objects).
    pub(crate) mse: crate::mse::MseState,
    /// In-flight streaming fetch responses keyed by stream id.
    pub(crate) streams: FxHashMap<u64, crate::stream::ActiveStream>,
    /// Monotonic per-engine streaming fetch id allocator.
    pub(crate) next_stream_id: u64,
    /// Shared queue/wake channel between browser-net callbacks and this worker.
    pub(crate) stream_queue: Arc<crate::stream::StreamQueue>,
    /// Decoded CSS background images keyed by absolute URL.
    pub(crate) url_images: FxHashMap<String, (ImageId, Size)>,
    /// Background URLs that already failed to fetch/decode for this document.
    pub(crate) failed_background_urls: FxHashSet<String>,
    pub(crate) next_image_id: u64,
    pub(crate) csp: Option<CspPolicy>,
    pub(crate) external_css: Vec<(String, Origin, Option<String>)>,
    /// Constructable stylesheets adopted by the document or a shadow root,
    /// keyed by scope node (`NodeId::ROOT` for the document).
    pub(crate) adopted_stylesheets: FxHashMap<NodeId, Vec<String>>,
    /// `@font-face` rules for the current document paired with the base URL of
    /// the stylesheet that declared them (document base URL for `<style>`).
    pub(crate) document_font_faces: Vec<(FontFace, Url)>,
    /// Web fonts already decoded and registered across navigations, keyed by
    /// resolved font URL, with their total decoded byte accounting.
    pub(crate) loaded_web_fonts: FxHashMap<String, LoadedWebFont>,
    pub(crate) web_font_bytes: usize,
    pub(crate) blocker_css: String,
    pub(crate) blocked_count: u32,
    pub(crate) last_emitted_blocked: u32,

    // Viewport / presentation
    pub(crate) viewport: Size,
    pub(crate) scale_factor: f32,
    pub(crate) zoom: f32,
    pub(crate) scroll: Point,
    /// Per-container inner scroll offsets (unzoomed CSS px), keyed by DOM node.
    pub(crate) inner_scroll: FxHashMap<NodeId, Point>,
    pub(crate) visible: bool,
    /// Child frame documents owned by this tab.
    pub(crate) frames: FrameTree,
    pub(crate) last_frame: Option<RenderedFrame>,
    /// Whether non-scroll paints retain a duplicate frame in `last_frame`.
    /// The GUI tab worker disables this because the UI owns the live frame.
    retain_last_frame: bool,
    /// DOM generation produced by a hover-chain flag update that has not yet
    /// been styled/painted. Coalesced in `tick` so rapid pointer moves cause at
    /// most one style/layout pass and paint-only changes can skip layout.
    pub(crate) pending_hover_generation: Option<u64>,
    /// DOM generation produced by a root-only `:focus` flag transition (no
    /// other unbuilt DOM mutation) so callers can attempt a paint-only/partial
    /// repaint instead of a full root relayout.
    pub(crate) pending_focus_generation: Option<u64>,

    // Navigation / history
    pub(crate) loading: bool,
    pub(crate) cancellation: Option<browser_net::CancellationToken>,
    /// Optional shared cancellation slot owned by the worker thread so the UI
    /// can abort an in-flight fetch without waiting for command dispatch.
    pub(crate) cancel_handle: Option<Arc<Mutex<Option<CancellationToken>>>>,
    pub(crate) history: Vec<browser_common::SessionHistoryEntry>,
    pub(crate) history_index: usize,
    /// Monotonic same-document identity allocator for history entries.
    pub(crate) next_document_id: u64,
    /// History state exposed to scripts while a document is still loading.
    pub(crate) loading_history_state: Option<String>,

    // Interaction
    pub(crate) hover_chain: Vec<NodeId>,
    pub(crate) hover_url: Option<Url>,
    pub(crate) cursor: CursorIcon,
    pub(crate) focused: Option<NodeId>,
    pub(crate) focused_frame: FrameId,
    /// Frame whose hover chain is currently active (root or child).
    pub(crate) hover_frame: FrameId,
    /// Frame that owns the current page selection drag.
    pub(crate) selection_frame: FrameId,
    /// Last pointer hit target (used for wheel scroll chaining; `Scroll` has
    /// no coordinates).
    pub(crate) pointer_target: Option<HitTarget>,
    /// Pointer-down target (used to route pointer-up clicks).
    pub(crate) pressed_target: Option<HitTarget>,
    pub(crate) pressed: Option<NodeId>,
    pub(crate) swallow_pointer_up: bool,
    /// Active scrollbar thumb drag or track-click pointer capture.
    pub(crate) scrollbar_drag: Option<crate::scrollbar::ScrollbarDrag>,
    /// Cached root-viewport scrollbar hits keyed by layout/scroll state.
    pub(crate) scrollbar_hits_cache: Option<crate::scrollbar::ScrollbarHitsCache>,
    /// Current page text selection (mouse drag or JS Selection API).
    pub(crate) selection: Option<TextSelection>,
    /// True while a left-button drag is extending the page selection.
    pub(crate) selection_drag: bool,
    /// File input awaiting a picker result from the UI.
    pub(crate) pending_file_input: Option<NodeId>,
    pub(crate) pending_file_input_frame: FrameId,
    /// Transient user activation (click/key) for sandbox top navigation.
    pub(crate) user_activated: bool,

    // Find in page
    pub(crate) find_query: String,
    pub(crate) find_case_sensitive: bool,
    pub(crate) find_matches: Vec<FindMatch>,
    /// Frame owning each aggregate find match (parallel to `find_matches`).
    pub(crate) find_match_frames: Vec<FrameId>,
    pub(crate) find_current: Option<usize>,

    // JavaScript
    pub(crate) js: Option<Box<dyn JsEngine>>,
    pub(crate) js_enabled: bool,
    pub(crate) js_disabled_for_load: bool,
    /// Whether `beforeunload`/`pagehide`/`unload` were already dispatched for
    /// the current document.
    pub(crate) unload_events_dispatched: bool,
    pub(crate) last_built_generation: u64,
    pub(crate) timer_origin: Option<u64>,
    pub(crate) local_storage: FxHashMap<String, FxHashMap<String, String>>,
    pub(crate) import_map: ImportMap,
    pub(crate) pending_js_nav: Vec<NavRequest>,
    pub(crate) pending_js_title: Option<String>,
    pub(crate) pending_js_scroll: Vec<ScrollRequest>,
    pub(crate) js_scrolled_during_load: bool,
    pub(crate) js_inner_scrolled_during_load: bool,
    /// Inner scroll containers whose offset changed and need a `scroll` event.
    pub(crate) pending_inner_scroll_events: Vec<(FrameId, NodeId)>,
    /// Documents whose page scroll offset changed and need a `scroll` event.
    pub(crate) pending_page_scroll_events: Vec<FrameId>,
    pub(crate) dispatching_scroll_events: bool,
    /// Script elements already executed/queued for the current document.
    pub(crate) handled_scripts: FxHashSet<NodeId>,
    /// Script elements that became connected and still need to be run.
    pub(crate) pending_dynamic_scripts: Vec<NodeId>,
    /// Image elements that became connected or changed `src` and need loading.
    pub(crate) pending_dynamic_images: Vec<NodeId>,
    /// Dynamic `<link rel="stylesheet">` nodes queued by JS.
    pub(crate) pending_dynamic_stylesheets: Vec<NodeId>,
    /// Last href successfully or unsuccessfully processed for a dynamic
    /// stylesheet node, so repeated queueing does not refetch/duplicate CSS.
    pub(crate) handled_dynamic_stylesheets: FxHashMap<NodeId, String>,
    /// Watchdog timeouts observed in the current document (to avoid letting a
    /// repeatedly timing-out page monopolize the tab).
    pub(crate) js_timeout_count: u32,
    /// Classic script currently executing (null for modules and callbacks).
    pub(crate) current_script: Option<NodeId>,
    /// Cross-frame `postMessage` queue awaiting delivery to target realms.
    pub(crate) pending_frame_messages: Vec<crate::js_host::PendingFrameMessage>,
    /// Cross-frame location writes queued by WindowProxy/remote proxies.
    pub(crate) pending_frame_navs: Vec<crate::js_host::RemoteFrameNav>,
    /// Cross-frame `focus()` calls queued by remote DOM proxies.
    pub(crate) pending_frame_focus: Vec<(FrameId, Option<NodeId>)>,
    /// Guard against re-entering child-frame JS initialization.
    pub(crate) child_js_init_guard: bool,
    /// Bounded nesting depth for child JS navigation re-initialization.
    pub(crate) child_js_init_depth: u8,

    // Site policy overrides (in-memory, mirrored to storage when available)
    pub(crate) site_blocker: FxHashMap<String, bool>,
    pub(crate) site_js: FxHashMap<String, bool>,
    pub(crate) applied_blocker: FxHashSet<String>,

    // Lifecycle
    pub(crate) pending_events: Vec<browser_common::EngineToUi>,
    pub(crate) suspended: bool,
    pub(crate) last_observer_key: Option<(u64, u32, u32, u32, u32, u32)>,
}

impl PageEngine {
    /// Create a tab engine in the `about:blank` state. No navigation is
    /// started automatically; call [`PageEngine::navigate`] or send
    /// [`browser_common::UiToEngine::Navigate`].
    pub fn new(
        tab_id: TabId,
        cfg: EngineConfig,
        net: NetClient,
        storage: Option<Arc<Mutex<Storage>>>,
    ) -> Self {
        let scale_factor = if cfg.scale_factor.is_finite() && cfg.scale_factor > 0.0 {
            cfg.scale_factor.clamp(0.25, 8.0)
        } else {
            1.0
        };
        let viewport = sanitize_viewport(cfg.viewport);
        let zoom = sanitize_zoom(cfg.zoom);
        let mut rasterizer = Rasterizer::with_limits(cfg.image_cache_bytes, cfg.glyph_cache_bytes);
        let blank = about_blank_url();
        let dom = DomTree::new();
        let media = MediaContext {
            viewport_width: (viewport.width / zoom).max(1.0),
            viewport_height: (viewport.height / zoom).max(1.0),
            prefers_dark: cfg.prefers_dark,
            prefers_reduced_motion: false,
        };
        let styles = browser_css::compute_styles(&dom, &[], &media);
        let layout = LayoutTree::layout(
            &dom,
            &styles,
            &LayoutContext {
                viewport,
                zoom,
                media,
            },
            rasterizer.text_engine_mut(),
            &browser_layout::NoImages,
        );
        let frame_budget = FrameBudget::from_limits(&FrameLimits::from_config(&cfg));
        let dom_generation = dom.generation();
        let persist = PersistWriter::new(tab_id, storage.clone());
        Self {
            tab_id,
            cfg,
            net,
            storage,
            persist,
            rasterizer,
            url: blank.clone(),
            base_url: blank,
            has_base_element: false,
            title: String::new(),
            favicon_png: None,
            security: SecurityState::Internal,
            dom,
            styles,
            cached_sheets: None,
            cached_style_index: None,
            cached_stylesheet_generation: None,
            cached_sheets_use_focus: false,
            container_sizes: browser_css::ContainerSizeMap::default(),
            layout,
            display_list: DisplayList::new(),
            overlay_display_list: None,
            display_list_valid: false,
            geometry_dirty: false,
            display_list_generation: 0,
            scroll_tiles: ScrollTileCache::default(),
            scroll_tile_missing: Vec::new(),
            frame_pool: FrameBufferPool::new(),
            tile_stats: ScrollTileStats::default(),
            overlay_layer: None,
            overlay_layer_key: None,
            images: FxHashMap::default(),
            image_states: FxHashMap::default(),
            media_states: FxHashMap::default(),
            media_nodes: FxHashMap::default(),
            next_media_id: 1,
            pending_media_commands: Vec::new(),
            pending_media_dom_events: Vec::new(),
            pending_dynamic_media: Vec::new(),
            dispatching_media_events: false,
            mse: crate::mse::MseState::new(),
            streams: FxHashMap::default(),
            next_stream_id: 1,
            stream_queue: Arc::new(crate::stream::StreamQueue::new(tab_id)),
            url_images: FxHashMap::default(),
            failed_background_urls: FxHashSet::default(),
            next_image_id: 1,
            csp: None,
            external_css: Vec::new(),
            adopted_stylesheets: FxHashMap::default(),
            document_font_faces: Vec::new(),
            loaded_web_fonts: FxHashMap::default(),
            web_font_bytes: 0,
            blocker_css: String::new(),
            blocked_count: 0,
            last_emitted_blocked: 0,
            viewport,
            scale_factor,
            zoom,
            scroll: Point::ZERO,
            inner_scroll: FxHashMap::default(),
            visible: true,
            last_frame: None,
            retain_last_frame: true,
            pending_hover_generation: None,
            pending_focus_generation: None,
            frames: FrameTree::new(frame_budget),
            loading: false,
            cancellation: None,
            cancel_handle: None,
            history: Vec::new(),
            history_index: 0,
            next_document_id: 1,
            loading_history_state: None,
            hover_chain: Vec::new(),
            hover_url: None,
            cursor: CursorIcon::Default,
            focused: None,
            focused_frame: FrameId::ROOT,
            hover_frame: FrameId::ROOT,
            selection_frame: FrameId::ROOT,
            pointer_target: None,
            pressed_target: None,
            pressed: None,
            swallow_pointer_up: false,
            scrollbar_drag: None,
            scrollbar_hits_cache: None,
            selection: None,
            selection_drag: false,
            pending_file_input: None,
            pending_file_input_frame: FrameId::ROOT,
            user_activated: false,
            find_query: String::new(),
            find_case_sensitive: false,
            find_matches: Vec::new(),
            find_match_frames: Vec::new(),
            find_current: None,
            js: None,
            js_enabled: false,
            js_disabled_for_load: false,
            unload_events_dispatched: false,
            last_built_generation: dom_generation,
            timer_origin: None,
            local_storage: FxHashMap::default(),
            import_map: ImportMap::default(),
            pending_js_nav: Vec::new(),
            pending_js_title: None,
            pending_js_scroll: Vec::new(),
            js_scrolled_during_load: false,
            js_inner_scrolled_during_load: false,
            pending_inner_scroll_events: Vec::new(),
            pending_page_scroll_events: Vec::new(),
            dispatching_scroll_events: false,
            handled_scripts: FxHashSet::default(),
            pending_dynamic_scripts: Vec::new(),
            pending_dynamic_images: Vec::new(),
            pending_dynamic_stylesheets: Vec::new(),
            handled_dynamic_stylesheets: FxHashMap::default(),
            js_timeout_count: 0,
            current_script: None,
            pending_frame_messages: Vec::new(),
            pending_frame_navs: Vec::new(),
            pending_frame_focus: Vec::new(),
            child_js_init_guard: false,
            child_js_init_depth: 0,
            site_blocker: FxHashMap::default(),
            site_js: FxHashMap::default(),
            applied_blocker: FxHashSet::default(),
            pending_events: Vec::new(),
            suspended: false,
            last_observer_key: None,
        }
    }

    /// Tab identifier.
    pub fn tab_id(&self) -> TabId {
        self.tab_id
    }

    /// Current document URL.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Current document base URL (first `<base href>`, or document URL).
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Current document title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Transport security classification of the current document.
    pub fn security(&self) -> SecurityState {
        self.security
    }

    /// Logical viewport size in pixels.
    pub fn viewport(&self) -> Size {
        self.viewport
    }

    /// Device scale factor.
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Current page zoom factor.
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Current scroll offset in unzoomed content CSS pixels.
    pub fn scroll(&self) -> Point {
        self.scroll
    }

    /// Current inner scroll offset for a scroll container in unzoomed CSS
    /// pixels (zero when the node is not a scroll container or has not been
    /// scrolled).
    pub fn inner_scroll(&self, node: NodeId) -> Point {
        self.inner_scroll.get(&node).copied().unwrap_or(Point::ZERO)
    }

    /// Queue a non-bubbling `scroll` event for a container whose inner offset
    /// changed. Events are dispatched after the current JS callback/command
    /// finishes so scroll listeners observe the new layout and can mutate it.
    pub(crate) fn queue_inner_scroll_event(&mut self, frame: FrameId, node: NodeId) {
        let key = (frame, node);
        if !self.pending_inner_scroll_events.contains(&key) {
            self.pending_inner_scroll_events.push(key);
        }
    }

    /// Queue a `scroll` event for a document whose page scroll offset changed.
    /// The event is dispatched at the document (bubbling to `window`) after
    /// the current JS callback/command finishes.
    pub(crate) fn queue_page_scroll_event(&mut self, frame: FrameId) {
        if !self.pending_page_scroll_events.contains(&frame) {
            self.pending_page_scroll_events.push(frame);
        }
    }

    /// Record the current root inner scroll offsets in the active history entry.
    pub(crate) fn sync_current_history_inner_scroll(&mut self) {
        let entries = inner_scroll_entries(&self.inner_scroll);
        if let Some(entry) = self.history.get_mut(self.history_index) {
            entry.inner_scroll = entries;
        }
    }

    /// Laid-out content size in unzoomed CSS pixels.
    pub fn content_size(&self) -> Size {
        self.layout.content_size()
    }

    /// Current layout tree.
    pub fn layout(&self) -> &LayoutTree {
        &self.layout
    }

    /// Child frame tree for this tab.
    pub fn frames(&self) -> &FrameTree {
        &self.frames
    }

    /// Aggregate child frame budget for this tab.
    pub fn frame_budget(&self) -> &FrameBudget {
        self.frames.budget()
    }

    /// Number of child frame documents currently held.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Look up a child frame document by id.
    pub fn frame_document(&self, id: FrameId) -> Option<&FrameDocument> {
        self.frames.get(id)
    }

    /// Active frame for keyboard/selection routing (`FrameId::ROOT` = root).
    pub fn focused_frame(&self) -> FrameId {
        self.focused_frame
    }

    /// Currently selected text in the active frame, if any.
    pub fn selected_text(&self) -> Option<String> {
        self.selection_text_in_frame(self.focused_frame)
    }

    /// Current DOM tree.
    pub fn dom(&self) -> &DomTree {
        &self.dom
    }

    /// Current computed style tree.
    pub fn styles(&self) -> &StyleTree {
        &self.styles
    }

    /// Current display list (empty after `TrimMemory(Cold)` until the next
    /// paint rebuilds it).
    pub fn display_list(&self) -> &DisplayList {
        &self.display_list
    }

    /// Number of resources blocked on the current page.
    pub fn blocked_count(&self) -> u32 {
        self.blocked_count
    }

    /// Whether a document load is in progress.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Last frame retained from a non-scroll paint (navigation, relayout,
    /// resize, zoom, find, input), if any.
    ///
    /// Scroll frames are streamed through [`PageEngine::paint_scroll_frame`]
    /// and intentionally not copied into this slot, so scrolling never retains
    /// a duplicate full-frame buffer.
    pub fn last_frame(&self) -> Option<&RenderedFrame> {
        self.last_frame.as_ref()
    }

    /// Cumulative scroll tile cache counters and the most recent budget.
    pub fn scroll_tile_stats(&self) -> ScrollTileStats {
        self.tile_stats.clone()
    }

    /// Return a previously delivered frame pixel buffer to the bounded pool.
    ///
    /// Invalid, empty or oversized buffers are dropped. This never triggers a
    /// repaint or emits events.
    pub fn recycle_frame_buffer(&mut self, pixels: Vec<u8>) {
        self.frame_pool.recycle(pixels);
    }

    /// Frame buffer pool counters and current retained size.
    pub fn frame_pool_stats(&self) -> FrameBufferPoolStats {
        self.frame_pool.stats()
    }

    /// Disable retaining a duplicate copy of non-scroll frames in
    /// `last_frame` (used by the GUI tab worker, whose UI owns the live frame).
    pub(crate) fn set_retain_last_frame(&mut self, retain: bool) {
        self.retain_last_frame = retain;
        if !retain {
            self.last_frame = None;
        }
    }

    /// Whether scripts are allowed (and not disabled by a watchdog) for the
    /// current document.
    pub fn js_enabled_for_current(&self) -> bool {
        self.js_enabled && !self.js_disabled_for_load
    }

    /// Whether JavaScript still has queued timers/scripts/images for the
    /// current document or any child frame.
    pub(crate) fn has_pending_js_work(&self) -> bool {
        if !self.pending_frame_messages.is_empty() || !self.pending_frame_navs.is_empty() {
            return true;
        }
        if self.has_active_streams() || self.mse.has_pending_work() {
            return true;
        }
        // Queued image/style loads are drained without JS after a heap pause.
        if !self.pending_dynamic_images.is_empty() || !self.pending_dynamic_stylesheets.is_empty() {
            return true;
        }
        let root_active = self.js.is_some() && self.js_enabled && !self.js_disabled_for_load;
        if root_active
            && (!self.pending_dynamic_scripts.is_empty()
                || self.js.as_ref().is_some_and(|js| js.has_pending_work()))
        {
            return true;
        }
        self.frames.iter().any(|doc| {
            !doc.pending_dynamic_images.is_empty()
                || (doc.js.is_some()
                    && !doc.js_disabled_for_load
                    && (doc.js.as_ref().is_some_and(|js| js.has_pending_work())
                        || !doc.pending_dynamic_scripts.is_empty()))
        })
    }

    /// Invoke active JS ResizeObserver/IntersectionObserver checks against the
    /// current layout. Callbacks are drained as microtasks by `run_observers`.
    pub(crate) fn notify_js_observers(&mut self) {
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return;
        }
        let result = self.with_js_host(|js, host| js.run_observers(host));
        if let Some(Err(error)) = result {
            self.note_js_error_with_context(error, "observers");
        }
    }

    /// Key capturing inputs that can change ResizeObserver / IntersectionObserver
    /// results so idle ticks skip unnecessary observer scans.
    pub(crate) fn observer_key(&self) -> (u64, u32, u32, u32, u32, u32) {
        (
            self.dom.generation(),
            self.viewport.width.to_bits(),
            self.viewport.height.to_bits(),
            self.zoom.to_bits(),
            self.scroll.x.to_bits(),
            self.scroll.y.to_bits(),
        )
    }

    /// Next time this tab worker needs to wake up for timers, hover coalescing,
    /// or pending dynamic script/image work. Returns `None` when completely
    /// idle so the worker can block on `rx.recv()` with zero CPU usage.
    pub(crate) fn next_wake_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        // Hover flag updates are coalesced by the worker's pointer-move merge
        // and by `tick`; wake immediately (zero delay) so the hover style and
        // repaint land without waiting for the periodic 50 ms tick. Hidden
        // tabs keep the delayed wake and still defer layout/raster in `tick`.
        let hover_pending = self
            .pending_hover_generation
            .is_some_and(|generation| generation == self.dom.generation())
            || self
                .frames
                .iter()
                .any(|doc| doc.pending_hover_generation.is_some());
        if self.visible && !self.suspended && hover_pending {
            return Some(now);
        }
        let js_active = self.js.is_some() && self.js_enabled && !self.js_disabled_for_load;
        // Scrolling or DOM/layout changes can make IntersectionObserver /
        // ResizeObserver targets cross the viewport; schedule a coalesced tick
        // so lazy images get assigned even when no JS timer is pending.
        if self.visible && js_active && self.last_observer_key != Some(self.observer_key()) {
            return Some(now + std::time::Duration::from_millis(50));
        }
        if self.pending_hover_generation.is_some()
            || !self.pending_dynamic_scripts.is_empty()
            || !self.pending_dynamic_images.is_empty()
            || !self.pending_dynamic_stylesheets.is_empty()
            || !self.pending_frame_messages.is_empty()
            || !self.pending_events.is_empty()
            || !self.pending_inner_scroll_events.is_empty()
            || !self.pending_page_scroll_events.is_empty()
            || !self.pending_frame_navs.is_empty()
            || !self.pending_frame_focus.is_empty()
            || self.has_active_streams()
            || self.mse.has_pending_work()
            || (self.visible && self.dom.generation() != self.last_built_generation)
            || self.frames.iter().any(|doc| {
                doc.pending_hover_generation.is_some()
                    || !doc.pending_dynamic_scripts.is_empty()
                    || !doc.pending_dynamic_images.is_empty()
            })
        {
            return Some(
                now + std::time::Duration::from_millis(if self.visible { 50 } else { 1000 }),
            );
        }
        let mut min_ms: Option<u64> = None;
        if let Some(js) = self.js.as_ref()
            && self.js_enabled
            && !self.js_disabled_for_load
            && let Some(ms) = js.next_timer_delay_ms()
        {
            min_ms = Some(min_ms.map_or(ms, |cur| cur.min(ms)));
        }
        for doc in self.frames.iter() {
            if let Some(js) = doc.js.as_ref()
                && let Some(ms) = js.next_timer_delay_ms()
            {
                min_ms = Some(min_ms.map_or(ms, |cur| cur.min(ms)));
            }
        }
        let has_active_child_js = self
            .frames
            .iter()
            .any(|doc| doc.js.is_some() && !doc.js_disabled_for_load);
        let delay_ms = match min_ms {
            Some(ms) => ms,
            None if has_active_child_js => 2000,
            None => return None,
        };
        let clamped = if self.visible {
            delay_ms.clamp(16, 10_000)
        } else {
            delay_ms.clamp(1000, 10_000)
        };
        Some(now + std::time::Duration::from_millis(clamped))
    }

    pub(crate) fn settle_js_observers(&mut self, max_rounds: u32) {
        for _ in 0..max_rounds {
            if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
                break;
            }
            // Rebuild layout before notifying observers so newly inserted nodes
            // have real geometry (an unlaid-out target must not look like a
            // zero-area element intersecting at the viewport origin).
            if self.dom.generation() != self.last_built_generation {
                forms::ensure_form_states(&mut self.dom);
                self.rebuild_styles();
                self.rebuild_layout();
                self.display_list_valid = false;
            }
            let generation = self.dom.generation();
            self.notify_js_observers();
            if self.dom.generation() == generation {
                break;
            }
        }
    }

    /// Bounded headless settle: tick timers/microtasks/dynamic scripts on a
    /// virtual clock up to `max_ms`, stopping as soon as no queued work remains.
    pub(crate) fn settle_js(&mut self, max_ms: u64) {
        let root_active = self.js.is_some() && self.js_enabled && !self.js_disabled_for_load;
        let has_children = self.frames.iter().any(|doc| {
            !doc.pending_dynamic_images.is_empty()
                || (doc.js.is_some()
                    && !doc.js_disabled_for_load
                    && (doc.js.as_ref().is_some_and(|js| js.has_pending_work())
                        || !doc.pending_dynamic_scripts.is_empty()))
        });
        let root_has_image_work =
            !self.pending_dynamic_images.is_empty() || !self.pending_dynamic_stylesheets.is_empty();
        let has_streams = self.has_active_streams();
        if !root_active
            && !root_has_image_work
            && !has_children
            && self.pending_frame_messages.is_empty()
            && !has_streams
        {
            return;
        }
        let base = self.timer_origin.unwrap_or_else(unix_now_ms);
        let mut elapsed = 0u64;
        let mut iterations = 0u32;
        let mut stream_wait_started: Option<Instant> = None;
        loop {
            if iterations >= 512 {
                break;
            }
            iterations += 1;
            let streaming = self.has_active_streams();
            let now = if streaming {
                unix_now_ms()
            } else {
                base.saturating_add(elapsed)
            };
            if root_active
                || !self.pending_dynamic_images.is_empty()
                || !self.pending_dynamic_stylesheets.is_empty()
                || streaming
            {
                let _ = self.run_tick_js(now);
                let mut events = Vec::new();
                let navigated = self.process_js_side_effects(&mut events);
                if navigated {
                    break;
                }
            }
            let _ = self.run_child_js_tick(now);
            let _ = self.process_pending_frame_navs();
            let _ = self.deliver_pending_frame_messages();
            self.process_pending_frame_focus();
            if self.js.is_some() && self.js_enabled && !self.js_disabled_for_load {
                self.settle_js_observers(2);
            }
            if self.has_active_streams() {
                // Real network I/O cannot complete on the virtual timer clock:
                // wait briefly and tick with real timestamps until streams end.
                let started = *stream_wait_started.get_or_insert_with(Instant::now);
                if started.elapsed() >= std::time::Duration::from_millis(max_ms) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            if !self.has_pending_js_work() || elapsed >= max_ms {
                break;
            }
            elapsed = elapsed.saturating_add(16).min(max_ms);
        }
        if self.dom.generation() != self.last_built_generation {
            forms::ensure_form_states(&mut self.dom);
            self.rebuild_styles();
            self.rebuild_layout();
            self.rebuild_display_list();
            self.last_built_generation = self.dom.generation();
        }
    }

    /// Serialized HTML of the current DOM (`--dump-dom`).
    pub fn dump_dom(&self) -> String {
        self.dom.to_html()
    }

    /// JSON dump of the layout tree (`--dump-layout`).
    pub fn dump_layout(&self) -> String {
        self.layout.dump_json()
    }

    /// PNG-encode the current viewport (re-renders the current display list).
    pub fn render_png(&mut self) -> Result<Vec<u8>, String> {
        self.ensure_display_list();
        let scroll = Point::new(self.scroll.x * self.zoom, self.scroll.y * self.zoom);
        self.rasterizer
            .render_to_png(
                &self.display_list,
                self.viewport,
                scroll,
                self.scale_factor,
                self.clear_color(),
            )
            .map_err(|error| error.to_string())
    }

    /// Drop the cached sticky/fixed overlay layer (keeps the filtered overlay
    /// display list, which is small and still valid for the current layout).
    pub(crate) fn clear_overlay_layer(&mut self) {
        self.overlay_layer = None;
        self.overlay_layer_key = None;
    }

    /// Per-tab memory breakdown.
    pub fn memory_stats(&self) -> TabMemoryStats {
        let mut dom_bytes = self.dom.estimated_bytes();
        let mut style_bytes = self.styles.estimated_bytes();
        let mut layout_bytes = MemoryUsage::estimated_bytes(&self.layout);
        let mut display_list_bytes = self.display_list.estimated_bytes().saturating_add(
            self.overlay_display_list
                .as_ref()
                .map_or(0, browser_gfx::DisplayList::estimated_bytes),
        );
        let image_bytes = self.rasterizer.stats().image_cache_bytes;
        let mut js_bytes = self
            .js
            .as_ref()
            .map_or(0, |engine| engine.memory_usage_bytes());
        let mut frame_count = 0u32;
        let mut frame_overhead_bytes = 0usize;
        for doc in self.frames.iter() {
            frame_count = frame_count.saturating_add(1);
            dom_bytes = dom_bytes.saturating_add(doc.dom.estimated_bytes());
            style_bytes = style_bytes.saturating_add(doc.styles.estimated_bytes());
            layout_bytes = layout_bytes.saturating_add(doc.layout.estimated_bytes());
            display_list_bytes =
                display_list_bytes.saturating_add(doc.display_list.estimated_bytes());
            js_bytes = js_bytes.saturating_add(
                doc.js
                    .as_ref()
                    .map_or(0, |engine| engine.memory_usage_bytes()),
            );
            frame_overhead_bytes = frame_overhead_bytes.saturating_add(doc.overhead_bytes());
        }
        let frame_bytes = self
            .last_frame
            .as_ref()
            .map_or(0, MemoryUsage::estimated_bytes);
        let tile_bytes = self.scroll_tiles.estimated_bytes();
        let frame_pool_bytes = self.frame_pool.estimated_bytes();
        let css_bytes: usize = self
            .external_css
            .iter()
            .map(|(css, _, _)| css.len())
            .sum::<usize>()
            .saturating_add(self.blocker_css.len());
        let background_url_bytes: usize = self
            .url_images
            .keys()
            .map(|url| url.len().saturating_add(64))
            .sum();
        let local_storage_bytes: usize = self
            .local_storage
            .values()
            .flat_map(|map| map.iter())
            .map(|(key, value)| key.len() + value.len() + 48)
            .sum();
        let overlay_layer_bytes = self
            .overlay_layer
            .as_ref()
            .map_or(0, browser_gfx::raster::OverlayLayer::estimated_bytes);
        let other_bytes = frame_bytes
            .saturating_add(tile_bytes)
            .saturating_add(frame_pool_bytes)
            .saturating_add(overlay_layer_bytes)
            .saturating_add(css_bytes)
            .saturating_add(local_storage_bytes)
            .saturating_add(self.web_font_bytes)
            .saturating_add(background_url_bytes)
            .saturating_add(self.rasterizer.stats().glyph_cache_bytes);
        TabMemoryStats {
            dom_bytes,
            style_bytes,
            layout_bytes,
            display_list_bytes,
            image_bytes,
            js_bytes,
            other_bytes,
            frame_count,
            frame_overhead_bytes,
        }
    }

    /// Total decoded web-font bytes registered for this tab (bounded by
    /// `memory.web_font_cache_mb`).
    pub fn web_font_cache_bytes(&self) -> usize {
        self.web_font_bytes
    }

    /// Share a cancellation slot with the owning worker so the UI can cancel
    /// the active fetch immediately.
    pub(crate) fn set_cancel_handle(&mut self, handle: Arc<Mutex<Option<CancellationToken>>>) {
        self.cancel_handle = Some(handle);
    }

    /// Install (or clear) the current navigation cancellation token in both
    /// the engine and the shared worker slot.
    pub(crate) fn set_cancellation(&mut self, token: Option<CancellationToken>) {
        if let Some(handle) = &self.cancel_handle {
            *handle.lock().unwrap_or_else(|poison| poison.into_inner()) = token.clone();
        }
        self.cancellation = token;
    }

    /// Take and clear the current cancellation token from both places.
    pub(crate) fn take_cancellation(&mut self) -> Option<CancellationToken> {
        if let Some(handle) = &self.cancel_handle {
            *handle.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        }
        self.cancellation.take()
    }

    /// Take events buffered by helpers that cannot return a vector
    /// (`set_host_js_enabled` / `set_host_blocker_enabled`). `handle_command`
    /// and `tick` drain this automatically.
    pub fn take_pending_events(&mut self) -> Vec<browser_common::EngineToUi> {
        std::mem::take(&mut self.pending_events)
    }

    // ------------------------------------------------------------------
    // Rendering helpers
    // ------------------------------------------------------------------

    pub(crate) fn clear_color(&self) -> Color {
        if self.cfg.prefers_dark {
            Color::hex(0x121212)
        } else {
            Color::WHITE
        }
    }

    pub(crate) fn media_context(&self) -> MediaContext {
        MediaContext {
            viewport_width: (self.viewport.width / self.zoom).max(1.0),
            viewport_height: (self.viewport.height / self.zoom).max(1.0),
            prefers_dark: self.cfg.prefers_dark,
            prefers_reduced_motion: false,
        }
    }

    pub(crate) fn max_scroll(&self) -> Point {
        let vp = self.layout.viewport();
        let content = self.layout.content_size();
        Point::new(
            (content.width - vp.width).max(0.0),
            (content.height - vp.height).max(0.0),
        )
    }

    pub(crate) fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        let x = if self.scroll.x.is_finite() {
            self.scroll.x
        } else {
            0.0
        };
        let y = if self.scroll.y.is_finite() {
            self.scroll.y
        } else {
            0.0
        };
        self.scroll = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
        self.update_history_scroll();
    }

    /// Clamp retained inner scroll offsets to the new layout's scrollable
    /// extents, drop offsets for removed nodes, and push them into the layout
    /// tree used by paint/hit-testing.
    pub(crate) fn sync_inner_scroll_offsets(&mut self) {
        let mut map = std::mem::take(&mut self.inner_scroll);
        map.retain(|node, _| self.dom.is_connected(*node));
        for (node, offset) in map.iter_mut() {
            let x = if offset.x.is_finite() {
                offset.x.max(0.0)
            } else {
                0.0
            };
            let y = if offset.y.is_finite() {
                offset.y.max(0.0)
            } else {
                0.0
            };
            if let Some(max) = self.layout.max_inner_scroll(*node) {
                *offset = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
            } else {
                *offset = Point::new(x, y);
            }
        }
        self.inner_scroll = map;
        self.layout.set_inner_scroll_offsets(&self.inner_scroll);
    }

    pub(crate) fn update_history_scroll(&mut self) {
        if !self.history.is_empty()
            && let Some(entry) = self.history.get_mut(self.history_index)
        {
            entry.scroll_x = self.scroll.x;
            entry.scroll_y = self.scroll.y;
        }
    }

    pub(crate) fn rebuild_styles(&mut self) {
        let media = self.media_context();
        let mut sheets = browser_css::build_document_stylesheets_with_bases_and_scripting(
            &self.dom,
            &self.external_css,
            &self.blocker_css,
            &media,
            Some(self.base_url.as_str()),
            self.js_enabled,
        );
        if let Some(adopted) = self.adopted_stylesheets.get(&NodeId::ROOT) {
            for css in adopted {
                if css.trim().is_empty() {
                    continue;
                }
                let mut sheet = browser_css::parse_stylesheet_with_base(
                    css,
                    Origin::Author,
                    Some(self.base_url.as_str()),
                );
                sheet.scope = None;
                sheets.push(sheet);
            }
        }
        sheets.extend(browser_css::build_shadow_stylesheets(
            &self.dom,
            &media,
            Some(self.base_url.as_str()),
        ));
        for root in self.dom.shadow_roots() {
            if !self.dom.is_connected(root) {
                continue;
            }
            if let Some(adopted) = self.adopted_stylesheets.get(&root) {
                for css in adopted {
                    if css.trim().is_empty() {
                        continue;
                    }
                    let mut sheet = browser_css::parse_stylesheet_with_base(
                        css,
                        Origin::Author,
                        Some(self.base_url.as_str()),
                    );
                    sheet.scope = Some(root);
                    sheets.push(sheet);
                }
            }
        }
        let index = browser_css::StyleIndex::new(&sheets);
        // Any full style rebuild (navigation, resize, DOM mutation, snapshot
        // restore) invalidates cached container dimensions; rebuild_layout
        // re-establishes them with its convergence pass when needed.
        self.container_sizes.clear();
        self.styles = browser_css::compute_styles_with_index_and_container_sizes(
            &self.dom, &sheets, &media, &index, None,
        );
        self.cached_sheets_use_focus = sheets_use_focus(&sheets);
        self.cached_sheets = Some(sheets);
        self.cached_style_index = Some(index);
        self.cached_stylesheet_generation = Some(self.dom.stylesheet_generation());
        self.pending_hover_generation = None;
        self.pending_focus_generation = None;
    }

    /// Recompute styles for a geometry/media change (resize, zoom, visibility)
    /// using the cached parsed stylesheets and compiled `StyleIndex` when the
    /// DOM/style elements have not changed since the last full rebuild.
    ///
    /// Falls back to [`Self::rebuild_styles`] after DOM/style mutations, when
    /// no cache exists, or when a `<style media>` element exists (its media
    /// attribute is filtered while building sheets, so viewport changes need
    /// a re-filtered build).
    pub(crate) fn restyle_for_geometry(&mut self) {
        let cache_valid = self.cached_sheets.is_some()
            && self.cached_style_index.is_some()
            && self.cached_stylesheet_generation == Some(self.dom.stylesheet_generation())
            && self.dom.generation() == self.last_built_generation
            && !self.has_media_style_elements();
        if !cache_valid {
            self.rebuild_styles();
            return;
        }
        let Some(sheets) = self.cached_sheets.take() else {
            self.rebuild_styles();
            return;
        };
        let Some(index) = self.cached_style_index.take() else {
            self.cached_sheets = Some(sheets);
            self.rebuild_styles();
            return;
        };
        let media = self.media_context();
        // Keep the previous container sizes for the initial geometry pass:
        // if containers do not actually change size (e.g. fixed-width
        // containers on a viewport resize), rebuild_layout can stop after the
        // first layout instead of forcing extra convergence passes.
        let container_sizes = if self.container_sizes.is_empty() {
            None
        } else {
            Some(&self.container_sizes)
        };
        self.styles = browser_css::compute_styles_with_index_and_container_sizes(
            &self.dom,
            &sheets,
            &media,
            &index,
            container_sizes,
        );
        self.cached_sheets = Some(sheets);
        self.cached_style_index = Some(index);
        self.pending_hover_generation = None;
        self.pending_focus_generation = None;
    }

    /// Recompute root styles for a DOM mutation, reusing the cached parsed
    /// stylesheets and equal computed-style allocations when the stylesheet
    /// sources (`<style>`/`<link>`/adopted sheets) have not changed since the
    /// last full rebuild. Falls back to [`Self::rebuild_styles`] otherwise.
    pub(crate) fn restyle_for_dom_mutation(&mut self) {
        let cache_valid = self.cached_sheets.is_some()
            && self.cached_style_index.is_some()
            && self.cached_stylesheet_generation == Some(self.dom.stylesheet_generation());
        if !cache_valid {
            self.rebuild_styles();
            return;
        }
        let media = self.media_context();
        let Some(sheets) = self.cached_sheets.take() else {
            self.rebuild_styles();
            return;
        };
        let Some(index) = self.cached_style_index.take() else {
            self.cached_sheets = Some(sheets);
            self.rebuild_styles();
            return;
        };
        let container_sizes = if self.container_sizes.is_empty() {
            None
        } else {
            Some(&self.container_sizes)
        };
        let styles = browser_css::compute_styles_reusing(
            &self.dom,
            &sheets,
            &media,
            &index,
            container_sizes,
            &self.styles,
        );
        self.cached_sheets = Some(sheets);
        self.cached_style_index = Some(index);
        self.styles = styles;
        self.pending_hover_generation = None;
        self.pending_focus_generation = None;
    }

    fn has_media_style_elements(&self) -> bool {
        let roots = std::iter::once(NodeId::ROOT).chain(self.dom.shadow_roots());
        roots.into_iter().any(|root| {
            self.dom.descendants(root).into_iter().any(|node| {
                self.dom
                    .tag_name(node)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case("style"))
                    && self.dom.has_attribute(node, "media")
            })
        })
    }

    /// Applies queued `window.scrollTo` / `scrollBy` and element inner scroll
    /// requests without painting. Returns `true` when any scroll offset
    /// changed.
    pub(crate) fn apply_pending_js_scroll(&mut self) -> bool {
        let requests = std::mem::take(&mut self.pending_js_scroll);
        if requests.is_empty() {
            return false;
        }
        // Any explicit script page scroll request overrides fragment/history
        // scroll restoration, even when the clamped result is unchanged.
        if requests.iter().any(|request| {
            matches!(
                request,
                ScrollRequest::To { .. }
                    | ScrollRequest::By { .. }
                    | ScrollRequest::IntoView { .. }
            )
        }) {
            self.js_scrolled_during_load = true;
        }
        let before = self.scroll;
        let max = self.max_scroll();
        let mut x = self.scroll.x;
        let mut y = self.scroll.y;
        let mut inner_changed = false;
        let mut element_inner_changed = false;
        let mut root_inner_nodes: Vec<NodeId> = Vec::new();
        for request in requests {
            match request {
                ScrollRequest::To { x: nx, y: ny } => {
                    if nx.is_finite() {
                        x = nx;
                    }
                    if ny.is_finite() {
                        y = ny;
                    }
                }
                ScrollRequest::By { dx, dy } => {
                    if dx.is_finite() {
                        x += dx;
                    }
                    if dy.is_finite() {
                        y += dy;
                    }
                }
                ScrollRequest::ElementTo { node, x: nx, y: ny } => {
                    self.js_inner_scrolled_during_load = true;
                    let Some(layout_max) = self.layout.max_inner_scroll(node) else {
                        self.inner_scroll.remove(&node);
                        continue;
                    };
                    let old = self.inner_scroll.get(&node).copied().unwrap_or(Point::ZERO);
                    let old_layout = self.layout.inner_scroll(node);
                    let nx = if nx.is_finite() { nx } else { old.x };
                    let ny = if ny.is_finite() { ny } else { old.y };
                    let next = Point::new(nx.clamp(0.0, layout_max.x), ny.clamp(0.0, layout_max.y));
                    if next.x == 0.0 && next.y == 0.0 {
                        self.inner_scroll.remove(&node);
                    } else {
                        self.inner_scroll.insert(node, next);
                    }
                    if next != old_layout {
                        self.layout.set_inner_scroll_offset(node, next);
                        root_inner_nodes.push(node);
                        self.queue_inner_scroll_event(FrameId::ROOT, node);
                        inner_changed = true;
                        element_inner_changed = true;
                    }
                }
                ScrollRequest::IntoView {
                    node,
                    block,
                    inline,
                } => {
                    self.js_inner_scrolled_during_load = true;
                    let pending = Point::new(x.clamp(0.0, max.x), y.clamp(0.0, max.y));
                    if pending != self.scroll {
                        self.scroll = pending;
                    }
                    if self.scroll_into_view_node(FrameId::ROOT, node, block, inline) {
                        inner_changed = true;
                    }
                    x = self.scroll.x;
                    y = self.scroll.y;
                }
            }
            x = x.clamp(0.0, max.x);
            y = y.clamp(0.0, max.y);
        }
        let next = Point::new(x, y);
        let page_changed = next != before;
        if page_changed {
            self.scroll = next;
            self.update_history_scroll();
            self.queue_page_scroll_event(FrameId::ROOT);
        }
        if element_inner_changed {
            let can_partial = !root_inner_nodes.is_empty()
                && self.display_list_valid
                && self.dom.generation() == self.last_built_generation;
            if can_partial {
                self.rebuild_display_list_for_scroll_changes(&root_inner_nodes, &[], false);
            } else {
                self.display_list_valid = false;
            }
        }
        page_changed || inner_changed
    }

    /// Recompute styles from the cached parsed stylesheets (no CSS parsing or
    /// DOM style-element walk), reusing equal `Arc<ComputedStyle>` allocations
    /// from the previous tree.
    ///
    /// Used for hover-only DOM flag updates, which never change stylesheet
    /// sources. Falls back to a full rebuild when no cached sheets exist.
    pub(crate) fn recompute_hover_styles(&mut self) -> HoverStyleChange {
        if self
            .cached_style_index
            .as_ref()
            .is_some_and(|index| !index.uses_hover())
        {
            self.pending_hover_generation = None;
            return HoverStyleChange::Unchanged;
        }
        self.recompute_cached_flag_styles()
    }

    /// Recompute root styles after a root-only `:focus` flag transition using
    /// the cached parsed stylesheets and reusing equal computed styles. Skips
    /// all work when no stylesheet uses focus selectors.
    pub(crate) fn recompute_focus_styles(&mut self) -> HoverStyleChange {
        if self.cached_sheets.is_none() {
            self.rebuild_styles();
            return HoverStyleChange::Layout;
        }
        if !self.cached_sheets_use_focus {
            return HoverStyleChange::Unchanged;
        }
        self.recompute_cached_flag_styles()
    }

    fn recompute_cached_flag_styles(&mut self) -> HoverStyleChange {
        let media = self.media_context();
        let Some(sheets) = self.cached_sheets.take() else {
            self.rebuild_styles();
            return HoverStyleChange::Layout;
        };
        let container_sizes = if self.container_sizes.is_empty() {
            None
        } else {
            Some(&self.container_sizes)
        };
        let styles = if let Some(index) = self.cached_style_index.as_ref() {
            browser_css::compute_styles_reusing(
                &self.dom,
                &sheets,
                &media,
                index,
                container_sizes,
                &self.styles,
            )
        } else {
            browser_css::compute_styles_with_container_sizes(
                &self.dom,
                &sheets,
                &media,
                container_sizes,
            )
        };
        self.cached_sheets = Some(sheets);
        if style_trees_equal(&self.styles, &styles) {
            return HoverStyleChange::Unchanged;
        }
        let (diff, changed_nodes) = browser_css::diff_style_trees_with_nodes(&self.styles, &styles);
        self.styles = styles;
        match diff {
            browser_css::StyleTreeDiff::Unchanged => HoverStyleChange::Unchanged,
            browser_css::StyleTreeDiff::LayoutAffecting => HoverStyleChange::Layout,
            browser_css::StyleTreeDiff::PaintOnly => {
                let resolver = PageImageResolver {
                    node_images: &self.images,
                    url_images: &self.url_images,
                    base_url: &self.base_url,
                    media_states: &self.media_states,
                };
                match self.layout.update_styles_paint_only(
                    &self.dom,
                    &self.styles,
                    &changed_nodes,
                    browser_layout::VisualViewport::root(self.scroll),
                    &resolver,
                ) {
                    browser_layout::PaintOnlyUpdate::Unsupported => HoverStyleChange::Layout,
                    browser_layout::PaintOnlyUpdate::Full => HoverStyleChange::PaintOnly {
                        old: None,
                        new: None,
                        full_reset: true,
                    },
                    browser_layout::PaintOnlyUpdate::Partial { old, new } => {
                        HoverStyleChange::PaintOnly {
                            old,
                            new,
                            full_reset: false,
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn rebuild_layout(&mut self) {
        self.clamp_scroll();
        let layout = self.compute_layout();
        self.layout = layout;
        self.clamp_scroll();
        self.sync_inner_scroll_offsets();
        self.refresh_find_matches();
        self.display_list_valid = false;
        self.geometry_dirty = false;
        self.last_built_generation = self.dom.generation();
        self.scroll_tiles.reset();
        self.pending_hover_generation = None;
        self.pending_focus_generation = None;
        self.sync_frames_after_layout();
    }

    /// Rebuild root layout after a root-only style change (for example a
    /// layout-affecting `:focus` rule), returning visual invalidation rects
    /// for changed pixels while keeping the scroll tile cache intact. Returns
    /// `None` when changed pixels cannot be bounded safely; the layout has
    /// still been rebuilt and the caller must reset tiles.
    pub(crate) fn rebuild_layout_after_style_change(&mut self) -> Option<Vec<Rect>> {
        self.clamp_scroll();
        let layout = self.compute_layout();
        let old_layout = std::mem::replace(&mut self.layout, layout);
        self.clamp_scroll();
        self.sync_inner_scroll_offsets();
        let viewport = browser_layout::VisualViewport::root(self.scroll);
        let rects = old_layout.visual_diff_rects(&self.layout, viewport);
        self.refresh_find_matches();
        self.geometry_dirty = false;
        self.last_built_generation = self.dom.generation();
        self.pending_hover_generation = None;
        self.pending_focus_generation = None;
        self.sync_frames_after_layout();
        rects
    }

    fn compute_layout(&mut self) -> LayoutTree {
        let mut layout = self.layout_pass();
        let uses_container = self
            .cached_style_index
            .as_ref()
            .is_some_and(|index| index.uses_container())
            || self
                .styles
                .iter()
                .any(|(_, style)| style.container_type() != browser_css::ContainerType::Normal);
        if uses_container {
            // One convergence pass is enough for viewport/media resizes in
            // practice: use the first layout's container sizes to restyle and
            // re-layout once. The previous loop allowed two extra restyle +
            // layout passes, tripling style-compute cost on GitHub-scale CSS.
            for _ in 0..1 {
                let sizes = self.collect_container_sizes(&layout);
                if sizes == self.container_sizes {
                    break;
                }
                let Some(sheets) = self.cached_sheets.take() else {
                    break;
                };
                let media = self.media_context();
                let styles = if let Some(index) = self.cached_style_index.as_ref() {
                    browser_css::compute_styles_with_index_and_container_sizes(
                        &self.dom,
                        &sheets,
                        &media,
                        index,
                        Some(&sizes),
                    )
                } else {
                    browser_css::compute_styles_with_container_sizes(
                        &self.dom,
                        &sheets,
                        &media,
                        Some(&sizes),
                    )
                };
                self.cached_sheets = Some(sheets);
                self.styles = styles;
                self.container_sizes = sizes;
                layout = self.layout_pass();
            }
            self.container_sizes = self.collect_container_sizes(&layout);
        } else {
            self.container_sizes.clear();
        }
        layout
    }

    fn layout_pass(&mut self) -> LayoutTree {
        let ctx = LayoutContext {
            viewport: self.viewport,
            zoom: self.zoom,
            media: self.media_context(),
        };
        let resolver = PageImageResolver {
            node_images: &self.images,
            url_images: &self.url_images,
            base_url: &self.base_url,
            media_states: &self.media_states,
        };
        LayoutTree::layout(
            &self.dom,
            &self.styles,
            &ctx,
            self.rasterizer.text_engine_mut(),
            &resolver,
        )
    }

    fn collect_container_sizes(&self, layout: &LayoutTree) -> browser_css::ContainerSizeMap {
        let mut sizes = browser_css::ContainerSizeMap::default();
        let roots = std::iter::once(NodeId::ROOT).chain(self.dom.shadow_roots());
        for root in roots {
            for node in self.dom.descendants(root) {
                if !self.dom.is_element(node) {
                    continue;
                }
                let Some(style) = self.styles.get(node) else {
                    continue;
                };
                let container_type = style.container_type();
                if container_type == browser_css::ContainerType::Normal {
                    continue;
                }
                let Some(rect) = layout.node_content_rect(node) else {
                    continue;
                };
                let width = if rect.width.is_finite() {
                    rect.width.max(0.0)
                } else {
                    0.0
                };
                let height = if container_type == browser_css::ContainerType::Size {
                    Some(if rect.height.is_finite() {
                        rect.height.max(0.0)
                    } else {
                        0.0
                    })
                } else {
                    None
                };
                sizes.insert(node, browser_css::ContainerSize { width, height });
            }
        }
        sizes
    }

    pub(crate) fn refresh_find_matches(&mut self) {
        if self.find_query.is_empty() {
            self.find_matches.clear();
            self.find_match_frames.clear();
            self.find_current = None;
            return;
        }
        let mut matches = self
            .layout
            .find_matches(&self.find_query, self.find_case_sensitive);
        let mut frames = vec![FrameId::ROOT; matches.len()];
        for id in self.frames.document_order() {
            let Some(doc) = self.frames.get(id) else {
                continue;
            };
            if doc.load != crate::frames::FrameLoadState::Loaded {
                continue;
            }
            let child_matches = doc
                .layout
                .find_matches(&self.find_query, self.find_case_sensitive);
            for matched in child_matches {
                matches.push(matched);
                frames.push(id);
            }
        }
        self.find_matches = matches;
        self.find_match_frames = frames;
        if self.find_matches.is_empty() {
            self.find_current = None;
        } else {
            let index = self
                .find_current
                .unwrap_or(0)
                .min(self.find_matches.len().saturating_sub(1));
            self.find_current = Some(index);
        }
    }

    pub(crate) fn selection_text(&self) -> Option<String> {
        let selection = self.selection?;
        let text = self
            .layout
            .selection_text(selection.anchor, selection.focus);
        if text.is_empty() { None } else { Some(text) }
    }

    pub(crate) fn selection_highlight(&self) -> Option<SelectionHighlight> {
        self.selection
            .and_then(|selection| self.layout.selection_highlight(selection))
    }

    pub(crate) fn allocate_document_id(&mut self) -> u64 {
        let id = self.next_document_id.max(1);
        self.next_document_id = id.saturating_add(1);
        id
    }

    pub(crate) fn history_state_json(&self) -> String {
        if let Some(state) = &self.loading_history_state {
            return state.clone();
        }
        self.history
            .get(self.history_index)
            .map(|entry| entry.state.clone())
            .unwrap_or_else(|| "null".to_string())
    }

    pub(crate) fn find_highlight(&self) -> Option<FindHighlight> {
        self.find_highlight_for_frame(FrameId::ROOT)
    }

    /// Find highlight for one frame (root or child), translating the global
    /// current match index into a frame-local index.
    pub(crate) fn find_highlight_for_frame(&self, frame: FrameId) -> Option<FindHighlight> {
        if self.find_matches.is_empty() {
            return None;
        }
        let mut matches = Vec::new();
        let mut current = None;
        for (index, matched) in self.find_matches.iter().enumerate() {
            let owner = self
                .find_match_frames
                .get(index)
                .copied()
                .unwrap_or(FrameId::ROOT);
            if owner != frame {
                continue;
            }
            if self.find_current == Some(index) {
                current = Some(matches.len());
            }
            matches.push(matched.clone());
        }
        if matches.is_empty() {
            None
        } else {
            Some(FindHighlight { matches, current })
        }
    }

    /// `FindResults` event for an active find query, if any.
    pub(crate) fn find_results_event(&self) -> Option<browser_common::EngineToUi> {
        if self.find_query.is_empty() {
            return None;
        }
        let (current, total) = self.find_counts();
        Some(browser_common::EngineToUi::FindResults {
            tab_id: self.tab_id,
            current,
            total,
        })
    }

    pub(crate) fn open_select(&self) -> Option<NodeId> {
        for node in forms::form_controls_in_order(&self.dom) {
            if self
                .dom
                .tag_name(node)
                .is_some_and(|t| t.eq_ignore_ascii_case("select"))
                && matches!(
                    self.dom.form_state(node),
                    Some(browser_dom::FormControlState::Select { is_open: true, .. })
                )
            {
                return Some(node);
            }
        }
        None
    }

    pub(crate) fn select_option_rects(&self, select: NodeId) -> Vec<(usize, browser_common::Rect)> {
        let Some(rect) = self.layout.node_rect(select) else {
            return Vec::new();
        };
        let count = match self.dom.form_state(select) {
            Some(browser_dom::FormControlState::Select { options, .. }) => options.len(),
            _ => 0,
        };
        let width = rect.width.max(120.0);
        let mut out = Vec::with_capacity(count);
        for index in 0..count {
            let y = rect.bottom() + index as f32 * SELECT_OPTION_HEIGHT;
            out.push((
                index,
                browser_common::Rect::new(rect.x, y, width, SELECT_OPTION_HEIGHT),
            ));
        }
        out
    }

    pub(crate) fn append_select_overlay(&self, list: &mut DisplayList) {
        let Some(select) = self.open_select() else {
            return;
        };
        let rows = self.select_option_rects(select);
        if rows.is_empty() {
            return;
        }
        let Some(options) = self.dom.form_state(select).and_then(|state| match state {
            browser_dom::FormControlState::Select {
                selected_index,
                options,
                ..
            } => Some((*selected_index, options.clone())),
            _ => None,
        }) else {
            return;
        };
        let (selected_index, options) = options;
        let zoom = self.zoom;
        if (zoom - 1.0).abs() > f32::EPSILON {
            list.push(DisplayItem::PushTransform {
                matrix: browser_common::Affine2D::scale(zoom, zoom),
            });
        }
        let min_x = rows.iter().map(|(_, r)| r.x).fold(f32::INFINITY, f32::min);
        let min_y = rows.iter().map(|(_, r)| r.y).fold(f32::INFINITY, f32::min);
        let max_x = rows
            .iter()
            .map(|(_, r)| r.right())
            .fold(f32::NEG_INFINITY, f32::max);
        let max_y = rows
            .iter()
            .map(|(_, r)| r.bottom())
            .fold(f32::NEG_INFINITY, f32::max);
        if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
            list.push(DisplayItem::FillRect {
                rect: browser_common::Rect::new(
                    min_x - 1.0,
                    min_y - 1.0,
                    (max_x - min_x) + 2.0,
                    (max_y - min_y) + 2.0,
                ),
                color: Color::rgb(150, 150, 150),
                border_radius: browser_common::BorderRadii::ZERO,
            });
            list.push(DisplayItem::StrokeBorder {
                rect: browser_common::Rect::new(
                    min_x - 1.0,
                    min_y - 1.0,
                    (max_x - min_x) + 2.0,
                    (max_y - min_y) + 2.0,
                ),
                widths: browser_common::EdgeSizes::uniform(1.0),
                colors: BorderColors::uniform(Color::rgb(120, 120, 120)),
                styles: BorderStyles::uniform(BorderLineStyle::Solid),
                radii: browser_common::BorderRadii::ZERO,
            });
        }
        for (index, rect) in rows {
            let selected = index == selected_index;
            list.push(DisplayItem::FillRect {
                rect,
                color: if selected {
                    Color::rgb(208, 228, 255)
                } else {
                    Color::WHITE
                },
                border_radius: browser_common::BorderRadii::ZERO,
            });
            let label = options
                .get(index)
                .map(|option| {
                    if option.label.is_empty() {
                        option.value.clone()
                    } else {
                        option.label.clone()
                    }
                })
                .unwrap_or_default();
            let style = TextStyle {
                font_size: 14.0,
                color: Color::BLACK,
                ..TextStyle::default()
            };
            list.push(DisplayItem::DrawText {
                origin: Point::new(rect.x + 4.0, rect.y + 17.0),
                text: Arc::from(label),
                style: Arc::new(style),
            });
        }
        if (zoom - 1.0).abs() > f32::EPSILON {
            list.push(DisplayItem::PopTransform);
        }
    }

    pub(crate) fn rebuild_display_list(&mut self) {
        self.rebuild_display_list_impl(None);
    }

    /// Rebuild the composed display list without invalidating cached tiles.
    ///
    /// Used when the rebuilt list changes only pixels that are clipped out of
    /// every frame viewport (or a selection clear has no visible highlight
    /// rects), so cached tiles remain valid. Overlay content is still
    /// re-extracted and the cached overlay layer is dropped.
    pub(crate) fn rebuild_display_list_keeping_tiles(&mut self) {
        self.rebuild_display_list_impl(Some(&[]));
    }

    /// Rebuild the composed display list after localized scroll changes while
    /// keeping unaffected scroll tiles cached.
    ///
    /// `invalid_rects` are unzoomed root content-space rectangles whose pixels
    /// changed (already mapped through CSS transforms by the caller). Falls
    /// back to a full tile reset when partial invalidation is unsafe: the root
    /// list is already invalid, rects are invalid, or loaded child display
    /// lists outside `allowed_invalid_frames` are stale.
    pub(crate) fn rebuild_display_list_after_scroll(
        &mut self,
        invalid_rects: &[Rect],
        allowed_invalid_frames: &[FrameId],
    ) -> bool {
        let rects_valid = !invalid_rects.is_empty()
            && invalid_rects.iter().all(|rect| {
                rect.x.is_finite()
                    && rect.y.is_finite()
                    && rect.width.is_finite()
                    && rect.height.is_finite()
                    && rect.width > 0.0
                    && rect.height > 0.0
            });
        let other_child_invalid = self.frames.iter().any(|doc| {
            doc.load == FrameLoadState::Loaded
                && !doc.display_list_valid
                && !allowed_invalid_frames.contains(&doc.id)
        });
        let partial = self.display_list_valid && rects_valid && !other_child_invalid;
        if partial {
            self.rebuild_display_list_impl(Some(invalid_rects));
        } else {
            self.rebuild_display_list();
        }
        partial
    }

    fn rebuild_display_list_impl(&mut self, partial_rects: Option<&[Rect]>) {
        self.ensure_child_display_lists();
        let highlight = self.find_highlight();
        let selection = self.selection_highlight();
        let mut list = self.layout.build_display_list_with_selection(
            &self.dom,
            &self.styles,
            highlight.as_ref(),
            selection.as_ref(),
        );
        self.append_select_overlay(&mut list);
        let budget = FrameLimits::from_config(&self.cfg).max_total_display_items;
        let expanded = crate::frames::expand_root_frames(&self.frames, list, budget);
        self.overlay_display_list = build_overlay_display_list(&expanded);
        self.display_list = expanded;
        self.display_list_valid = true;
        self.overlay_layer = None;
        self.overlay_layer_key = None;
        if let Some(rects) = partial_rects {
            for rect in rects {
                self.scroll_tiles
                    .invalidate_content_rect(*rect, self.zoom, self.scale_factor);
            }
        } else {
            self.display_list_generation = self.display_list_generation.wrapping_add(1);
            self.scroll_tiles.reset();
        }
    }

    /// Visual root-content rect of an inner scroll container's border box
    /// (subtracts ancestor inner-scroll shifts, applies ancestor transforms;
    /// excludes its own offset).
    pub(crate) fn root_inner_scroll_rect(&self, node: NodeId) -> Option<Rect> {
        let out = self
            .layout
            .node_visual_bounds(node, browser_layout::VisualViewport::root(self.scroll))?;
        (out.x.is_finite()
            && out.y.is_finite()
            && out.width.is_finite()
            && out.height.is_finite()
            && out.width > 0.0
            && out.height > 0.0)
            .then_some(out)
    }

    /// Root visual-content rect of the top-level frame viewport containing
    /// `frame_id`, mapped through ancestor/root CSS transforms. All pixels of
    /// a child frame (including nested frames) are clipped to this rect, so
    /// invalidating its bounding box is conservative and safe.
    pub(crate) fn root_frame_viewport_rect(&self, frame_id: FrameId) -> Option<Rect> {
        if frame_id == FrameId::ROOT {
            return None;
        }
        let mut current = frame_id;
        let mut guard = 0usize;
        loop {
            guard += 1;
            if guard > MAX_FRAME_DEPTH + 4 {
                return None;
            }
            let doc = self.frames.get(current)?;
            match doc.parent {
                None | Some(FrameId::ROOT) => {
                    let owner = doc.owner_node?;
                    let content = self.layout.frame_content_rect(owner)?;
                    let matrix = self.layout.frame_content_matrix(
                        owner,
                        browser_layout::VisualViewport::root(self.scroll),
                    )?;
                    let out =
                        matrix.transform_rect(Rect::new(0.0, 0.0, content.width, content.height));
                    return (out.x.is_finite()
                        && out.y.is_finite()
                        && out.width.is_finite()
                        && out.height.is_finite()
                        && out.width > 0.0
                        && out.height > 0.0)
                        .then_some(out);
                }
                Some(parent) => current = parent,
            }
        }
    }

    /// Rebuild the composed display list after root inner-container and/or
    /// child-frame scroll changes, preserving tiles outside the affected
    /// container/frame rectangles when safe. Returns whether partial tile
    /// invalidation was used (false means a full display-list/tile reset).
    pub(crate) fn rebuild_display_list_for_scroll_changes(
        &mut self,
        root_inner_nodes: &[NodeId],
        child_frames: &[FrameId],
        force_full: bool,
    ) -> bool {
        if force_full {
            self.rebuild_display_list();
            return false;
        }
        let mut rects = Vec::new();
        for &node in root_inner_nodes {
            match self.root_inner_scroll_rect(node) {
                Some(rect) => rects.push(rect),
                None => {
                    self.rebuild_display_list();
                    return false;
                }
            }
        }
        for &frame in child_frames {
            if frame == FrameId::ROOT {
                continue;
            }
            match self.root_frame_viewport_rect(frame) {
                Some(rect) => rects.push(rect),
                None => {
                    self.rebuild_display_list();
                    return false;
                }
            }
        }
        let mut allowed: Vec<FrameId> = Vec::new();
        for &frame in child_frames {
            if frame != FrameId::ROOT && !allowed.contains(&frame) {
                allowed.push(frame);
            }
        }
        self.rebuild_display_list_after_scroll(&rects, &allowed)
    }

    pub(crate) fn ensure_display_list(&mut self) {
        if !self.display_list_valid {
            self.rebuild_display_list();
        }
    }

    /// Render the viewport for non-scroll paints (navigation, relayout,
    /// resize, zoom, find, input) and retain a copy in `last_frame` when
    /// configured (disabled for GUI workers). Also seeds the scroll tile cache
    /// from fully covered tiles so the first scroll reuses the painted frame.
    pub(crate) fn paint_frame(&mut self) -> RenderedFrame {
        self.paint_frame_with_seed(true)
    }

    /// Paint the load/state frame when configured; headless engines skip
    /// load-time rasterization so dumps never paint and `--headless-render`
    /// rasterizes exactly once on demand.
    pub(crate) fn paint_frame_on_load(&mut self) -> Option<RenderedFrame> {
        if self.cfg.paint_on_load {
            Some(self.paint_frame())
        } else {
            None
        }
    }

    /// Physical-pixel-snapped scroll offset for a logical page scroll
    /// position, matching the snapping used by `paint_scroll_frame`.
    pub(crate) fn snapped_scroll_offset(&self, scroll: Point) -> Point {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let raw_scroll = Point::new(scroll.x * self.zoom, scroll.y * self.zoom);
        snap_physical_scroll(raw_scroll, scale)
    }

    /// Like [`PageEngine::paint_frame`], optionally skipping scroll tile
    /// seeding (hover repaints do not need to copy the full frame into tiles).
    pub(crate) fn paint_frame_with_seed(&mut self, seed_tiles: bool) -> RenderedFrame {
        self.ensure_display_list();
        let raw_scroll = Point::new(self.scroll.x * self.zoom, self.scroll.y * self.zoom);
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let scroll = snap_physical_scroll(raw_scroll, scale);
        let frame = self.render_full_frame_with_pool(scroll);
        if self.retain_last_frame {
            self.last_frame = Some(frame.clone());
        }
        if seed_tiles {
            self.seed_scroll_tiles_from_frame(&frame, scroll);
        }
        frame
    }

    /// Render a scroll frame using the content-anchored tile cache.
    ///
    /// Does not copy the frame into `last_frame`. Subpixel physical scroll
    /// translations snap to the nearest physical pixel so trackpad scrolling
    /// stays on the tile path. Falls back to a full viewport render only when
    /// the visible grid exceeds the adaptive budget or geometry is invalid.
    pub(crate) fn paint_scroll_frame(&mut self) -> RenderedFrame {
        let total_start = Instant::now();
        self.ensure_display_list();
        let raw_scroll = Point::new(self.scroll.x * self.zoom, self.scroll.y * self.zoom);
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        // Snap the whole scroll frame (tiles, overlays and any fallback full
        // render) to the same nearest physical pixel so fractional trackpad
        // scrolling stays on the tile path without mixing subpixel origins.
        let scroll = snap_physical_scroll(raw_scroll, scale);
        self.tile_stats.frames = self.tile_stats.frames.saturating_add(1);
        if let Some(mut frame) = self.render_scroll_tiles(scroll) {
            let has_overlay = self.overlay_display_list.is_some();
            let overlay_start = Instant::now();
            let overlay_ok = !has_overlay || self.composite_scroll_overlay(&mut frame, scroll);
            self.tile_stats.last_overlay_nanos = if has_overlay {
                duration_nanos(overlay_start.elapsed())
            } else {
                0
            };
            if overlay_ok {
                // Scrollbars are an overlay pass on top of tiles and
                // sticky/fixed content, matching full-render order.
                let _ = self.rasterizer.draw_scrollbars(
                    &mut frame,
                    &self.display_list,
                    self.viewport,
                    scroll,
                    scale,
                );
                self.tile_stats.tile_frames = self.tile_stats.tile_frames.saturating_add(1);
                self.tile_stats.last_scroll_nanos = duration_nanos(total_start.elapsed());
                return frame;
            }
        }
        self.tile_stats.fallback_frames = self.tile_stats.fallback_frames.saturating_add(1);
        self.tile_stats.last_strip_nanos = 0;
        self.tile_stats.last_assemble_nanos = 0;
        self.tile_stats.last_overlay_nanos = 0;
        self.tile_stats.last_tiles_missing = 0;
        let frame = self.render_full_frame_with_pool(scroll);
        self.tile_stats.last_scroll_nanos = duration_nanos(total_start.elapsed());
        frame
    }

    /// Render the full viewport into a pooled frame buffer when one of the
    /// expected physical size is available.
    fn render_full_frame_with_pool(&mut self, scroll: Point) -> RenderedFrame {
        let pixels = match Rasterizer::frame_dimensions(self.viewport, self.scale_factor) {
            Some((width, height)) => {
                let byte_len = (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4);
                self.frame_pool.take(byte_len)
            }
            None => Vec::new(),
        };
        self.rasterizer.render_into(
            &self.display_list,
            self.viewport,
            scroll,
            self.scale_factor,
            self.clear_color(),
            pixels,
        )
    }

    /// Composite sticky/fixed overlay scopes onto an assembled scroll frame,
    /// reusing a cached cropped overlay layer while its viewport-relative
    /// visual bounds are unchanged (the common stuck-scroll case).
    fn composite_scroll_overlay(&mut self, frame: &mut RenderedFrame, scroll: Point) -> bool {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let Some(overlay_list) = self.overlay_display_list.as_ref() else {
            return true;
        };
        let Some((bounds, signature)) = self.rasterizer.overlay_content_bounds_with_signature(
            overlay_list,
            self.viewport,
            scroll,
            scale,
        ) else {
            return false;
        };
        let key = OverlayLayerKey {
            generation: self.display_list_generation,
            viewport_width: self.viewport.width.to_bits(),
            viewport_height: self.viewport.height.to_bits(),
            scale_bits: scale.to_bits(),
            zoom_bits: self.zoom.to_bits(),
            bounds: bounds.clone(),
            signature,
        };
        if self.overlay_layer_key.as_ref() != Some(&key) {
            let Some(layer) = self.rasterizer.render_overlay_layer_with_bounds(
                overlay_list,
                self.viewport,
                scroll,
                scale,
                bounds,
            ) else {
                self.tile_stats.overlay_cache_misses =
                    self.tile_stats.overlay_cache_misses.saturating_add(1);
                return self.rasterizer.render_overlay_onto_opaque_frame(
                    frame,
                    overlay_list,
                    self.viewport,
                    scroll,
                    scale,
                );
            };
            self.overlay_layer = Some(layer);
            self.overlay_layer_key = Some(key);
            self.tile_stats.overlay_cache_misses =
                self.tile_stats.overlay_cache_misses.saturating_add(1);
        } else {
            self.tile_stats.overlay_cache_hits =
                self.tile_stats.overlay_cache_hits.saturating_add(1);
        }
        let Some(layer) = self.overlay_layer.as_ref() else {
            return false;
        };
        if self.rasterizer.composite_overlay_layer_with_list(
            frame,
            layer,
            overlay_list,
            self.viewport,
            scroll,
            scale,
        ) {
            true
        } else {
            self.rasterizer.render_overlay_onto_opaque_frame(
                frame,
                overlay_list,
                self.viewport,
                scroll,
                scale,
            )
        }
    }

    fn render_scroll_tiles(&mut self, scroll: Point) -> Option<RenderedFrame> {
        match self.render_scroll_tiles_inner(scroll) {
            Ok(frame) => Some(frame),
            Err(ScrollTileFallback::Budget) => {
                self.tile_stats.fallback_budget = self.tile_stats.fallback_budget.saturating_add(1);
                None
            }
            Err(ScrollTileFallback::Invalid) => {
                self.tile_stats.fallback_invalid =
                    self.tile_stats.fallback_invalid.saturating_add(1);
                None
            }
        }
    }

    fn render_scroll_tiles_inner(
        &mut self,
        scroll: Point,
    ) -> Result<RenderedFrame, ScrollTileFallback> {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let phys_x = scroll.x * scale;
        let phys_y = scroll.y * scale;
        if !phys_x.is_finite() || !phys_y.is_finite() {
            return Err(ScrollTileFallback::Invalid);
        }
        // Snap to the nearest physical pixel; integer offsets are unchanged.
        let shift_x = phys_x.round() as i64;
        let shift_y = phys_y.round() as i64;
        if shift_x < 0 || shift_y < 0 {
            return Err(ScrollTileFallback::Invalid);
        }

        let phys_w = self.viewport.width * scale;
        let phys_h = self.viewport.height * scale;
        if !phys_w.is_finite() || !phys_h.is_finite() {
            return Err(ScrollTileFallback::Invalid);
        }
        let width_f = phys_w.ceil();
        let height_f = phys_h.ceil();
        if width_f < 1.0
            || height_f < 1.0
            || width_f > MAX_FRAME_DIMENSION as f32
            || height_f > MAX_FRAME_DIMENSION as f32
        {
            return Err(ScrollTileFallback::Invalid);
        }
        let width = width_f as u32;
        let height = height_f as u32;
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(ScrollTileFallback::Invalid)?;
        if pixel_count > MAX_FRAME_PIXELS {
            return Err(ScrollTileFallback::Invalid);
        }

        let tile_w = i64::from(SCROLL_TILE_WIDTH);
        let tile_h = i64::from(SCROLL_TILE_HEIGHT);
        let tx0 =
            i32::try_from(shift_x.div_euclid(tile_w)).map_err(|_| ScrollTileFallback::Invalid)?;
        let tx1 = i32::try_from((shift_x + i64::from(width) - 1).div_euclid(tile_w))
            .map_err(|_| ScrollTileFallback::Invalid)?;
        let ty0 =
            i32::try_from(shift_y.div_euclid(tile_h)).map_err(|_| ScrollTileFallback::Invalid)?;
        let ty1 = i32::try_from((shift_y + i64::from(height) - 1).div_euclid(tile_h))
            .map_err(|_| ScrollTileFallback::Invalid)?;
        if tx0 < 0 || ty0 < 0 || tx1 < tx0 || ty1 < ty0 {
            return Err(ScrollTileFallback::Invalid);
        }
        let cols = (tx1 - tx0 + 1) as usize;
        let rows = (ty1 - ty0 + 1) as usize;
        let needed = cols
            .checked_mul(rows)
            .and_then(|tiles| tiles.checked_mul(SCROLL_TILE_BYTES))
            .ok_or(ScrollTileFallback::Invalid)?;
        let budget = scroll_tile_budget_for_physical(width, height);
        self.tile_stats.last_budget_bytes = budget;
        self.tile_stats.last_required_bytes = needed;
        if needed > budget {
            return Err(ScrollTileFallback::Budget);
        }

        self.scroll_tiles.prepare(
            TileCacheKey {
                generation: self.display_list_generation,
                viewport_width: self.viewport.width.to_bits(),
                viewport_height: self.viewport.height.to_bits(),
                scale_bits: scale.to_bits(),
                zoom_bits: self.zoom.to_bits(),
            },
            budget,
        );

        // Touch all cached visible tiles first so LRU eviction removes
        // off-screen tiles before any tile still needed by this frame.
        // Reuse the missing-tile mask allocation across frames; it is always
        // returned to `scroll_tile_missing` even when rendering fails.
        let mut missing = std::mem::take(&mut self.scroll_tile_missing);
        let result = (|| -> Result<RenderedFrame, ScrollTileFallback> {
            let cell_count = cols.saturating_mul(rows);
            missing.clear();
            missing.resize(cell_count, false);
            let mut any_missing = false;
            let mut missing_count = 0u64;
            for (r, ty) in (ty0..=ty1).enumerate() {
                for (c, tx) in (tx0..=tx1).enumerate() {
                    if self.scroll_tiles.touch((tx, ty)) {
                        self.tile_stats.tile_hits = self.tile_stats.tile_hits.saturating_add(1);
                    } else {
                        missing[r * cols + c] = true;
                        any_missing = true;
                        missing_count = missing_count.saturating_add(1);
                    }
                }
            }
            self.tile_stats.last_tiles_missing = missing_count;

            let strip_start = Instant::now();
            if any_missing {
                let clear = self.clear_color();
                for r in 0..rows {
                    for c in 0..cols {
                        if !missing[r * cols + c] {
                            continue;
                        }
                        let mut c1 = c;
                        while c1 + 1 < cols && missing[r * cols + c1 + 1] {
                            c1 += 1;
                        }
                        let mut r1 = r;
                        'expand: while r1 + 1 < rows {
                            for cc in c..=c1 {
                                if !missing[(r1 + 1) * cols + cc] {
                                    break 'expand;
                                }
                            }
                            r1 += 1;
                        }
                        for rr in r..=r1 {
                            for cc in c..=c1 {
                                missing[rr * cols + cc] = false;
                            }
                        }
                        self.render_missing_tile_rect(
                            tx0 + c as i32,
                            ty0 + r as i32,
                            c1 - c + 1,
                            r1 - r + 1,
                            scale,
                            clear,
                        )
                        .ok_or(ScrollTileFallback::Invalid)?;
                    }
                }
            }
            self.tile_stats.last_strip_nanos = duration_nanos(strip_start.elapsed());

            let assemble_start = Instant::now();
            let frame = self
                .scroll_tiles
                .assemble(shift_x, shift_y, width, height, scale, &mut self.frame_pool)
                .ok_or(ScrollTileFallback::Invalid)?;
            self.tile_stats.last_assemble_nanos = duration_nanos(assemble_start.elapsed());
            Ok(frame)
        })();
        missing.clear();
        self.scroll_tile_missing = missing;
        result
    }

    /// Render a rectangular block of missing tiles with one
    /// `render_region_pixels` call per bounded chunk and slice the result into
    /// individual tile frames. This avoids replaying the display list once per
    /// tile.
    #[allow(clippy::too_many_arguments)]
    fn render_missing_tile_rect(
        &mut self,
        tx: i32,
        ty: i32,
        span_cols: usize,
        span_rows: usize,
        scale: f32,
        clear: Color,
    ) -> Option<()> {
        if span_cols == 0 || span_rows == 0 {
            return Some(());
        }
        let tile_w = SCROLL_TILE_WIDTH as usize;
        let tile_h = SCROLL_TILE_HEIGHT as usize;
        let max_cols_dim = (MAX_FRAME_DIMENSION as usize / tile_w).max(1);
        let max_rows_dim = (MAX_FRAME_DIMENSION as usize / tile_h).max(1);
        let chunk_cols = span_cols.min(max_cols_dim).max(1);
        let bytes_per_tile_row = chunk_cols.checked_mul(tile_w)?.checked_mul(tile_h)?;
        let max_rows_pixels = (SCROLL_TILE_REGION_MAX_PIXELS / bytes_per_tile_row).max(1);
        let chunk_rows = span_rows.min(max_rows_dim).min(max_rows_pixels).max(1);

        let mut row_off = 0usize;
        while row_off < span_rows {
            let rows = (span_rows - row_off).min(chunk_rows);
            let mut col_off = 0usize;
            while col_off < span_cols {
                let cols = (span_cols - col_off).min(chunk_cols);
                let origin_tx = tx.checked_add(i32::try_from(col_off).ok()?)?;
                let origin_ty = ty.checked_add(i32::try_from(row_off).ok()?)?;
                let origin_x =
                    u32::try_from(i64::from(origin_tx).checked_mul(tile_w as i64)?).ok()?;
                let origin_y =
                    u32::try_from(i64::from(origin_ty).checked_mul(tile_h as i64)?).ok()?;
                let region_w = u32::try_from(cols.checked_mul(tile_w)?).ok()?;
                let region_h = u32::try_from(rows.checked_mul(tile_h)?).ok()?;
                let byte_len = (region_w as usize)
                    .checked_mul(region_h as usize)?
                    .checked_mul(4)?;
                let mut scratch = self.scroll_tiles.take_strip_buffer();
                if scratch.len() != byte_len {
                    scratch.resize(byte_len, 0);
                }
                let mut frame = self.rasterizer.render_static_region_pixels_into(
                    &self.display_list,
                    (origin_x, origin_y),
                    (region_w, region_h),
                    Point::ZERO,
                    scale,
                    clear,
                    scratch,
                );
                self.tile_stats.strip_renders = self.tile_stats.strip_renders.saturating_add(1);
                if frame.width != region_w || frame.height != region_h || !frame.is_valid() {
                    return None;
                }
                let slice_result = (|| -> Option<()> {
                    for rr in 0..rows {
                        for cc in 0..cols {
                            let coord = (
                                origin_tx.checked_add(i32::try_from(cc).ok()?)?,
                                origin_ty.checked_add(i32::try_from(rr).ok()?)?,
                            );
                            let buffer = self.scroll_tiles.take_tile_buffer();
                            let tile = slice_tile_into(&frame, cc, rr, scale, buffer)?;
                            self.scroll_tiles.insert(coord, tile);
                            self.tile_stats.tiles_rendered =
                                self.tile_stats.tiles_rendered.saturating_add(1);
                        }
                    }
                    Some(())
                })();
                let strip_pixels = std::mem::take(&mut frame.pixels);
                self.scroll_tiles.recycle_strip_buffer(strip_pixels);
                slice_result?;
                col_off += cols;
            }
            row_off += rows;
        }
        Some(())
    }

    /// Slice fully covered tiles from a full non-scroll paint into the cache so
    /// the first scroll after load/resize/zoom only renders newly exposed rows.
    fn seed_scroll_tiles_from_frame(&mut self, frame: &RenderedFrame, scroll: Point) {
        if !frame.is_valid() || frame.width == 0 || frame.height == 0 {
            return;
        }
        if !self.scroll_tiles.tiles.is_empty() {
            return;
        }
        let max_scroll = self.max_scroll();
        if max_scroll.x <= 0.0 && max_scroll.y <= 0.0 {
            return;
        }
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        let phys_x = scroll.x * scale;
        let phys_y = scroll.y * scale;
        if !phys_x.is_finite() || !phys_y.is_finite() {
            return;
        }
        let rounded_x = phys_x.round();
        let rounded_y = phys_y.round();
        if (phys_x - rounded_x).abs() > 1.0e-3 || (phys_y - rounded_y).abs() > 1.0e-3 {
            return;
        }
        let shift_x = rounded_x as i64;
        let shift_y = rounded_y as i64;
        if shift_x < 0 || shift_y < 0 {
            return;
        }
        let tile_w = i64::from(SCROLL_TILE_WIDTH);
        let tile_h = i64::from(SCROLL_TILE_HEIGHT);
        let frame_w = i64::from(frame.width);
        let frame_h = i64::from(frame.height);
        let tx0 = (shift_x + tile_w - 1).div_euclid(tile_w).max(0);
        let tx1_excl = (shift_x + frame_w).div_euclid(tile_w);
        let ty0 = (shift_y + tile_h - 1).div_euclid(tile_h).max(0);
        let ty1_excl = (shift_y + frame_h).div_euclid(tile_h);
        if tx1_excl <= tx0 || ty1_excl <= ty0 {
            return;
        }
        // Full paints include viewport-anchored sticky/fixed overlay content.
        // Tiles that intersect an overlay scope must not be seeded from those
        // pixels (they would bake the overlay into content-anchored tiles);
        // all other fully covered tiles are pure static content and can be
        // reused by the first scroll.
        let mut overlay_bounds = if let Some(overlay_list) = self.overlay_display_list.as_ref() {
            match self
                .rasterizer
                .overlay_content_bounds(overlay_list, self.viewport, scroll, scale)
            {
                Some(bounds) => bounds,
                None => return,
            }
        } else {
            Vec::new()
        };
        match self.rasterizer.scrollbar_content_bounds(
            &self.display_list,
            self.viewport,
            scroll,
            scale,
        ) {
            Some(bounds) => overlay_bounds.extend(bounds),
            None => return,
        }
        let budget = scroll_tile_budget_for_physical(frame.width, frame.height);
        self.scroll_tiles.prepare(
            TileCacheKey {
                generation: self.display_list_generation,
                viewport_width: self.viewport.width.to_bits(),
                viewport_height: self.viewport.height.to_bits(),
                scale_bits: scale.to_bits(),
                zoom_bits: self.zoom.to_bits(),
            },
            budget,
        );
        for ty in ty0..ty1_excl {
            for tx in tx0..tx1_excl {
                let Ok(tx32) = i32::try_from(tx) else {
                    continue;
                };
                let Ok(ty32) = i32::try_from(ty) else {
                    continue;
                };
                if tile_intersects_overlay_bounds(tx, ty, shift_x, shift_y, &overlay_bounds) {
                    continue;
                }
                let src_x = (tx * tile_w - shift_x) as usize;
                let src_y = (ty * tile_h - shift_y) as usize;
                let buffer = self.scroll_tiles.take_tile_buffer();
                let Some(tile) = copy_tile_into(frame, src_x, src_y, scale, buffer) else {
                    continue;
                };
                self.scroll_tiles.insert((tx32, ty32), tile);
                self.tile_stats.tiles_seeded = self.tile_stats.tiles_seeded.saturating_add(1);
            }
        }
    }

    pub(crate) fn relayout_and_paint(&mut self) -> RenderedFrame {
        self.relayout_and_paint_with_seed(true)
    }

    /// Like [`Self::relayout_and_paint`], optionally skipping scroll-tile
    /// seeding for interactive geometry changes (resize/zoom) where seeding
    /// the full frame into tiles would compete with the resize work.
    pub(crate) fn relayout_and_paint_with_seed(&mut self, seed_tiles: bool) -> RenderedFrame {
        forms::ensure_form_states(&mut self.dom);
        // On resize/zoom, container-query pages need container sizes from a
        // layout pass. Use the previous styles for that cheap layout pass to
        // obtain fresh container dimensions, then perform a single restyle
        // with the new media context and those dimensions. This avoids doing a
        // full restyle with stale container sizes followed by another full
        // restyle in rebuild_layout's convergence pass.
        let uses_container = self
            .cached_style_index
            .as_ref()
            .is_some_and(|index| index.uses_container())
            || self
                .styles
                .iter()
                .any(|(_, style)| style.container_type() != browser_css::ContainerType::Normal);
        let cache_valid = self.cached_sheets.is_some()
            && self.cached_style_index.is_some()
            && self.cached_stylesheet_generation == Some(self.dom.stylesheet_generation())
            && self.dom.generation() == self.last_built_generation
            && !self.has_media_style_elements();
        if uses_container && cache_valid && !self.container_sizes.is_empty() {
            let pre_layout = self.layout_pass();
            let sizes = self.collect_container_sizes(&pre_layout);
            if !sizes.is_empty() {
                self.container_sizes = sizes;
            }
        }
        self.restyle_for_geometry();
        self.rebuild_layout();
        self.rebuild_display_list();
        self.paint_frame_with_seed(seed_tiles)
    }

    pub(crate) fn memory_event(&self) -> browser_common::EngineToUi {
        browser_common::EngineToUi::MemoryReport {
            tab_id: self.tab_id,
            stats: self.memory_stats(),
        }
    }

    pub(crate) fn blocked_event_if_changed(
        &mut self,
        events: &mut Vec<browser_common::EngineToUi>,
    ) {
        if self.last_emitted_blocked != self.blocked_count {
            self.last_emitted_blocked = self.blocked_count;
            events.push(browser_common::EngineToUi::BlockedCountChanged {
                tab_id: self.tab_id,
                count: self.blocked_count,
            });
        }
    }

    pub(crate) fn set_hover_flags(&mut self, chain: &[NodeId]) -> bool {
        let mut changed = false;
        for id in &self.hover_chain {
            if !chain.contains(id)
                && let Some(node) = self.dom.node_mut(*id)
                && node.flags.contains(NodeFlags::IS_HOVERED)
            {
                node.flags.set_hovered(false);
                changed = true;
            }
        }
        for id in chain {
            if !self.hover_chain.contains(id)
                && let Some(node) = self.dom.node_mut(*id)
                && !node.flags.contains(NodeFlags::IS_HOVERED)
            {
                node.flags.set_hovered(true);
                changed = true;
            }
        }
        if changed {
            self.dom.bump_generation();
        }
        self.hover_chain = chain.to_vec();
        changed
    }

    pub(crate) fn set_focused_node(&mut self, target: Option<NodeId>) -> bool {
        let previous = self.focused;
        if previous == target {
            return false;
        }
        let clean_before = self.dom.generation() == self.last_built_generation;
        if let Some(old) = previous
            && let Some(node) = self.dom.node_mut(old)
        {
            node.flags.set_focused(false);
        }
        if let Some(new) = target
            && let Some(node) = self.dom.node_mut(new)
        {
            node.flags.set_focused(true);
        }
        self.focused = target;
        self.dom.bump_generation();
        self.pending_focus_generation = clean_before.then_some(self.dom.generation());
        true
    }

    /// Pending root-only `:focus` generation, when no other unbuilt DOM
    /// mutation has occurred since the focus flag transition.
    pub(crate) fn pending_root_focus_generation(&self) -> Option<u64> {
        let generation = self.dom.generation();
        (self.pending_focus_generation == Some(generation)
            && generation != self.last_built_generation)
            .then_some(generation)
    }

    pub(crate) fn persist_site_blocker(&self, host: &str, override_value: Option<bool>) {
        if self.storage.is_none() {
            return;
        }
        self.persist.enqueue(PersistCommand::SetSiteBlocker {
            host: host.to_owned(),
            value: override_value,
        });
    }

    pub(crate) fn persist_site_js(&self, host: &str, override_value: Option<bool>) {
        if self.storage.is_none() {
            return;
        }
        self.persist.enqueue(PersistCommand::SetSiteJs {
            host: host.to_owned(),
            value: override_value,
        });
    }

    pub(crate) fn record_visit(&self, url: &Url, title: &str) {
        if !matches!(url.scheme(), "http" | "https" | "file") || self.storage.is_none() {
            return;
        }
        self.persist.enqueue(PersistCommand::RecordVisit {
            url: url.as_str().to_owned(),
            title: title.to_owned(),
        });
    }
}

/// Whether any selector in `sheets` depends on `:focus`/`:focus-visible`.
fn sheets_use_focus(sheets: &[StyleSheet]) -> bool {
    sheets.iter().any(|sheet| {
        sheet.rules.iter().any(|rule| {
            rule.selectors
                .selectors
                .iter()
                .any(complex_selector_uses_focus)
        })
    })
}

fn selector_list_uses_focus(list: &browser_css::SelectorList) -> bool {
    list.selectors.iter().any(complex_selector_uses_focus)
}

fn complex_selector_uses_focus(selector: &browser_css::ComplexSelector) -> bool {
    selector.compounds.iter().any(compound_uses_focus)
        || selector
            .slotted
            .as_ref()
            .is_some_and(selector_list_uses_focus)
}

fn compound_uses_focus(compound: &browser_css::CompoundSelector) -> bool {
    compound.pseudos.iter().any(pseudo_class_uses_focus)
}

fn pseudo_class_uses_focus(pseudo: &browser_css::PseudoClass) -> bool {
    use browser_css::PseudoClass;
    match pseudo {
        PseudoClass::Focus | PseudoClass::FocusVisible => true,
        PseudoClass::Not(list) | PseudoClass::Is(list) | PseudoClass::Where(list) => {
            selector_list_uses_focus(list)
        }
        PseudoClass::Has(relative) => relative
            .iter()
            .any(|entry| complex_selector_uses_focus(&entry.selector)),
        PseudoClass::Host(Some(list)) | PseudoClass::HostContext(list) => {
            selector_list_uses_focus(list)
        }
        _ => false,
    }
}

/// Build a filtered display list containing sticky/fixed overlay scopes and
/// the enclosing transform/clip/opacity context items needed to render them
/// identically to the full display list.
pub(crate) fn build_overlay_display_list(list: &DisplayList) -> Option<DisplayList> {
    if !display_list_has_overlay_scope(list) {
        return None;
    }
    let mut out = DisplayList::with_capacity(list.len());
    let mut overlay_depth = 0u32;
    let mut has_scope = false;
    filter_overlay_items(list, &mut out, &mut overlay_depth, &mut has_scope);
    if has_scope { Some(out) } else { None }
}

fn display_list_has_overlay_scope(list: &DisplayList) -> bool {
    list.items().iter().any(|item| match item {
        DisplayItem::PushSticky { .. } | DisplayItem::PushFixed => true,
        DisplayItem::SubList(sub) => display_list_has_overlay_scope(sub),
        _ => false,
    })
}

/// For each context push item (`PushClip` / `PushTransform` / `PushOpacity` /
/// `PushViewport`), whether its block encloses a sticky/fixed overlay scope.
/// Context blocks without overlay scopes can be omitted from the filtered
/// overlay list without changing overlay rendering.
fn overlay_context_keep_flags(list: &DisplayList) -> Vec<bool> {
    let mut keep = vec![false; list.len()];
    let mut stack: Vec<(usize, bool)> = Vec::new();
    for (idx, item) in list.items().iter().enumerate() {
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushTransform { .. }
            | DisplayItem::PushOpacity { .. }
            | DisplayItem::PushViewport { .. } => {
                stack.push((idx, false));
            }
            DisplayItem::PopClip
            | DisplayItem::PopTransform
            | DisplayItem::PopOpacity
            | DisplayItem::PopViewport => {
                if let Some((push_idx, has_scope)) = stack.pop() {
                    if has_scope && let Some(slot) = keep.get_mut(push_idx) {
                        *slot = true;
                    }
                    if let Some(parent) = stack.last_mut() {
                        parent.1 |= has_scope;
                    }
                }
            }
            DisplayItem::PushSticky { .. } | DisplayItem::PushFixed => {
                if let Some(parent) = stack.last_mut() {
                    parent.1 = true;
                }
            }
            DisplayItem::SubList(sub) => {
                if display_list_has_overlay_scope(sub)
                    && let Some(parent) = stack.last_mut()
                {
                    parent.1 = true;
                }
            }
            _ => {}
        }
    }
    // Unbalanced context pushes that contain a scope must still be kept.
    for (push_idx, has_scope) in stack {
        if has_scope && let Some(slot) = keep.get_mut(push_idx) {
            *slot = true;
        }
    }
    keep
}

fn filter_overlay_items(
    list: &DisplayList,
    out: &mut DisplayList,
    overlay_depth: &mut u32,
    has_scope: &mut bool,
) {
    let keep_context = overlay_context_keep_flags(list);
    let mut keep_stack: Vec<bool> = Vec::new();
    for (idx, item) in list.items().iter().enumerate() {
        match item {
            DisplayItem::SubList(sub) => {
                let mut sub_out = DisplayList::with_capacity(sub.len());
                let mut sub_depth = *overlay_depth;
                let mut sub_scope = false;
                filter_overlay_items(sub, &mut sub_out, &mut sub_depth, &mut sub_scope);
                if sub_scope {
                    *has_scope = true;
                }
                if sub_scope || (*overlay_depth > 0 && !sub_out.is_empty()) {
                    out.push(DisplayItem::SubList(Arc::new(sub_out)));
                }
            }
            DisplayItem::PushSticky { .. } | DisplayItem::PushFixed => {
                *overlay_depth = overlay_depth.saturating_add(1);
                *has_scope = true;
                out.push(item.clone());
            }
            DisplayItem::PopSticky | DisplayItem::PopFixed => {
                *overlay_depth = overlay_depth.saturating_sub(1);
                out.push(item.clone());
            }
            DisplayItem::PushTransform { .. }
            | DisplayItem::PushClip { .. }
            | DisplayItem::PushOpacity { .. }
            | DisplayItem::PushViewport { .. } => {
                let keep = *overlay_depth > 0 || keep_context.get(idx).copied().unwrap_or(false);
                keep_stack.push(keep);
                if keep {
                    out.push(item.clone());
                }
            }
            DisplayItem::PopTransform
            | DisplayItem::PopClip
            | DisplayItem::PopOpacity
            | DisplayItem::PopViewport => {
                let keep = keep_stack.pop().unwrap_or(*overlay_depth > 0);
                if keep {
                    out.push(item.clone());
                }
            }
            DisplayItem::Scrollbar { .. } | DisplayItem::ViewportScrollbar { .. } => {}
            _ if *overlay_depth > 0 => out.push(item.clone()),
            _ => {}
        }
    }
}

fn snap_physical_scroll(scroll: Point, scale: f32) -> Point {
    if !scroll.x.is_finite() || !scroll.y.is_finite() {
        return scroll;
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let phys_x = (scroll.x * scale).round();
    let phys_y = (scroll.y * scale).round();
    Point::new(phys_x / scale, phys_y / scale)
}

fn tile_intersects_overlay_bounds(
    tx: i64,
    ty: i64,
    shift_x: i64,
    shift_y: i64,
    bounds: &[(u32, u32, u32, u32)],
) -> bool {
    if bounds.is_empty() {
        return false;
    }
    let tile_w = i64::from(SCROLL_TILE_WIDTH);
    let tile_h = i64::from(SCROLL_TILE_HEIGHT);
    let Some(x0) = tx.checked_mul(tile_w).and_then(|v| v.checked_sub(shift_x)) else {
        return true;
    };
    let Some(y0) = ty.checked_mul(tile_h).and_then(|v| v.checked_sub(shift_y)) else {
        return true;
    };
    let Some(x1) = x0.checked_add(tile_w) else {
        return true;
    };
    let Some(y1) = y0.checked_add(tile_h) else {
        return true;
    };
    bounds.iter().any(|&(bx0, by0, bx1, by1)| {
        x0 < i64::from(bx1) && x1 > i64::from(bx0) && y0 < i64::from(by1) && y1 > i64::from(by0)
    })
}

enum ScrollTileFallback {
    Budget,
    Invalid,
}

/// Copy a `SCROLL_TILE_WIDTH` x `SCROLL_TILE_HEIGHT` rectangle from `frame`
/// into `pixels` (reusing a recycled buffer when its length already matches).
fn copy_tile_region_into(
    frame: &RenderedFrame,
    src_x: usize,
    src_y: usize,
    scale: f32,
    mut pixels: Vec<u8>,
) -> Option<RenderedFrame> {
    let tile_w = SCROLL_TILE_WIDTH as usize;
    let tile_h = SCROLL_TILE_HEIGHT as usize;
    let frame_w = frame.width as usize;
    let frame_h = frame.height as usize;
    let src_stride = frame_w.checked_mul(4)?;
    if src_x.checked_add(tile_w)? > frame_w || src_y.checked_add(tile_h)? > frame_h {
        return None;
    }
    let x0 = src_x.checked_mul(4)?;
    let row_bytes = tile_w.checked_mul(4)?;
    let reuse = pixels.len() == SCROLL_TILE_BYTES;
    if !reuse {
        pixels = Vec::with_capacity(SCROLL_TILE_BYTES);
    }
    for y in 0..tile_h {
        let start = (src_y + y).checked_mul(src_stride)?.checked_add(x0)?;
        let end = start.checked_add(row_bytes)?;
        let row = frame.pixels.get(start..end)?;
        if reuse {
            let dst_start = y * row_bytes;
            pixels
                .get_mut(dst_start..dst_start + row_bytes)?
                .copy_from_slice(row);
        } else {
            pixels.extend_from_slice(row);
        }
    }
    Some(RenderedFrame::new(
        SCROLL_TILE_WIDTH,
        SCROLL_TILE_HEIGHT,
        scale,
        pixels,
    ))
}

fn slice_tile_into(
    frame: &RenderedFrame,
    col: usize,
    row: usize,
    scale: f32,
    pixels: Vec<u8>,
) -> Option<RenderedFrame> {
    let tile_w = SCROLL_TILE_WIDTH as usize;
    let tile_h = SCROLL_TILE_HEIGHT as usize;
    let src_x = col.checked_mul(tile_w)?;
    let src_y = row.checked_mul(tile_h)?;
    copy_tile_region_into(frame, src_x, src_y, scale, pixels)
}

fn copy_tile_into(
    frame: &RenderedFrame,
    src_x: usize,
    src_y: usize,
    scale: f32,
    pixels: Vec<u8>,
) -> Option<RenderedFrame> {
    copy_tile_region_into(frame, src_x, src_y, scale, pixels)
}

fn computed_style_equal(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    browser_css::computed_style_eq(a, b)
}

pub(crate) fn style_trees_equal(a: &StyleTree, b: &StyleTree) -> bool {
    if a.len() != b.len() || a.pseudo_len() != b.pseudo_len() {
        return false;
    }
    let mut a_nodes = a.iter();
    for (node_b, style_b) in b.iter() {
        let Some((node_a, style_a)) = a_nodes.next() else {
            return false;
        };
        if node_a != node_b || !computed_style_equal(style_a, style_b) {
            return false;
        }
    }
    if a_nodes.next().is_some() {
        return false;
    }
    for ((node, pseudo), style_a) in a.iter_pseudo() {
        let Some(style_b) = b.get_pseudo(node, pseudo) else {
            return false;
        };
        if !computed_style_equal(style_a, style_b) {
            return false;
        }
    }
    true
}

pub(crate) fn sanitize_viewport(viewport: Size) -> Size {
    let width = if viewport.width.is_finite() && viewport.width >= 1.0 {
        viewport.width.min(16_384.0)
    } else {
        crate::config::DEFAULT_VIEWPORT.width
    };
    let height = if viewport.height.is_finite() && viewport.height >= 1.0 {
        viewport.height.min(16_384.0)
    } else {
        crate::config::DEFAULT_VIEWPORT.height
    };
    Size::new(width, height)
}

pub(crate) fn sanitize_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom.clamp(0.25, 5.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_tile_budget_covers_4k_to_8k_viewports() {
        // Physical viewport sizes: 4K@1, 4K@2/8K, 5K@2, WSLg, 5K@2 max.
        let cases = [
            (3840u32, 2160u32),
            (7680, 4320),
            (5120, 2880),
            (6400, 3600),
            (10240, 5760),
        ];
        for (width, height) in cases {
            let (cols, rows) = scroll_tile_grid_for_physical(width, height);
            let needed = cols * rows * SCROLL_TILE_BYTES;
            let budget = scroll_tile_budget_for_physical(width, height);
            assert!(
                budget >= needed,
                "{width}x{height}: budget {budget} < max visible grid {needed} ({cols}x{rows} tiles)"
            );
            assert!(budget >= SCROLL_TILE_BASE_BUDGET);
            assert!(budget <= SCROLL_TILE_MAX_BUDGET);
            // Every alignment of the tile grid must fit within the max grid.
            for offset in [0i64, 1, 40, 127, 255] {
                let shift = offset % i64::from(SCROLL_TILE_WIDTH);
                let cols_at = ((shift + i64::from(width) - 1)
                    .div_euclid(i64::from(SCROLL_TILE_WIDTH))
                    - shift.div_euclid(i64::from(SCROLL_TILE_WIDTH))
                    + 1) as usize;
                let rows_at = ((shift + i64::from(height) - 1)
                    .div_euclid(i64::from(SCROLL_TILE_HEIGHT))
                    - shift.div_euclid(i64::from(SCROLL_TILE_HEIGHT))
                    + 1) as usize;
                assert!(cols_at <= cols, "{width}x{height}: cols {cols_at} > {cols}");
                assert!(rows_at <= rows, "{width}x{height}: rows {rows_at} > {rows}");
                assert!(cols_at * rows_at * SCROLL_TILE_BYTES <= budget);
            }
        }
        // 3840x2160: aligned 15x17=255 tiles, offset 15x18=270 tiles; the old
        // fixed 32 MiB budget fell back at 270 tiles (33.75 MiB).
        assert_eq!(scroll_tile_grid_for_physical(3840, 2160), (16, 18));
        let budget_4k = scroll_tile_budget_for_physical(3840, 2160);
        assert!(budget_4k >= 270 * SCROLL_TILE_BYTES);
        assert!(budget_4k >= 64 * 1024 * 1024);
        // 7680x4320 (4K@2 / 8K) needs ~135.6 MiB visible plus spare rows.
        let budget_8k = scroll_tile_budget_for_physical(7680, 4320);
        assert!(budget_8k >= 1020 * SCROLL_TILE_BYTES);
        assert!(budget_8k > 128 * 1024 * 1024);
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn next_wake_deadline_wakes_immediately_for_visible_hover() {
        use browser_common::{EngineToUi, Size, TabId, UiToEngine};

        let config = browser_storage::Config::default();
        let net = browser_net::NetClient::new(
            browser_net::NetConfig::from_config(&config).with_caches_disabled(),
        )
        .unwrap();
        let cfg = EngineConfig::from_config(config).with_viewport(Size::new(240.0, 180.0));
        let mut engine = PageEngine::new(TabId(1), cfg, net, None);
        engine.dom = browser_html::parse_document(
            "<!doctype html><style>body{margin:0}#x{width:120px;height:80px;background:#eee}\
             #x:hover{background:#f00}</style><div id=\"x\">hover</div>",
        );
        engine.rebuild_styles();
        engine.rebuild_layout();
        engine.rebuild_display_list();
        let node = engine.dom.get_element_by_id("x").unwrap();
        let rect = engine.layout.node_rect(node).unwrap();
        let events = engine.handle_command(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: rect.x + rect.width / 2.0,
            y: rect.y + rect.height / 2.0,
        });
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
            "pointer move still coalesces hover into tick"
        );
        assert!(engine.pending_hover_generation.is_some());
        let now = Instant::now();
        let deadline = engine.next_wake_deadline().expect("hover wake deadline");
        assert!(
            deadline.saturating_duration_since(now) <= std::time::Duration::from_millis(1),
            "visible hover must wake immediately, got {:?}",
            deadline.saturating_duration_since(now)
        );

        // Hidden tabs keep the delayed wake and defer layout/raster in tick.
        engine.visible = false;
        let now = Instant::now();
        let deadline = engine.next_wake_deadline().expect("hidden hover deadline");
        assert!(
            deadline.saturating_duration_since(now) >= std::time::Duration::from_millis(50),
            "hidden hover must not spin the worker"
        );
        let hidden_tick = engine.tick(1_000);
        assert!(
            !hidden_tick
                .iter()
                .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
            "hidden tab must not rasterize hover"
        );
        assert!(engine.pending_hover_generation.is_some());

        engine.visible = true;
        let tick = engine.tick(2_000);
        assert!(
            tick.iter()
                .any(|event| matches!(event, EngineToUi::FrameReady { .. })),
            "visible hover tick must repaint"
        );
        assert!(engine.pending_hover_generation.is_none());
    }

    #[test]
    #[allow(clippy::expect_used)]
    fn scroll_tile_assemble_overwrites_recycled_sentinel_buffer() {
        let mut cache = ScrollTileCache::default();
        let mut tile_pixels = vec![0u8; SCROLL_TILE_BYTES];
        for y in 0..SCROLL_TILE_HEIGHT {
            for x in 0..SCROLL_TILE_WIDTH {
                let offset = (y as usize * SCROLL_TILE_WIDTH as usize + x as usize) * 4;
                tile_pixels[offset] = x as u8;
                tile_pixels[offset + 1] = y as u8;
                tile_pixels[offset + 2] = 0x5A;
                tile_pixels[offset + 3] = 0xFF;
            }
        }
        let tile = RenderedFrame::new(SCROLL_TILE_WIDTH, SCROLL_TILE_HEIGHT, 1.0, tile_pixels);
        cache.insert((0, 0), tile);

        let width = 32u32;
        let height = 16u32;
        let byte_len = width as usize * height as usize * 4;
        let mut pool = FrameBufferPool::new();
        pool.recycle(vec![0xEE; byte_len]);
        assert_eq!(pool.stats().buffered, 1);

        let frame = cache
            .assemble(0, 0, width, height, 1.0, &mut pool)
            .expect("assemble from cached tile");
        assert_eq!(frame.pixels.len(), byte_len);
        for y in 0..height {
            for x in 0..width {
                let offset = (y as usize * width as usize + x as usize) * 4;
                assert_eq!(
                    &frame.pixels[offset..offset + 4],
                    &[x as u8, y as u8, 0x5A, 0xFF][..],
                    "stale sentinel pixel at ({x}, {y})"
                );
            }
        }
        let stats = pool.stats();
        assert_eq!(stats.reused, 1);
        assert_eq!(stats.buffered, 0);
        assert_eq!(stats.buffered_bytes, 0);
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn overlay_display_list_extracts_sticky_through_sublist() {
        let sticky = |insets_top: f32| DisplayItem::PushSticky {
            normal_rect: Rect::new(0.0, 0.0, 100.0, 20.0),
            containing_rect: Rect::new(0.0, 0.0, 100.0, 200.0),
            insets: browser_gfx::StickyInsets {
                top: Some(insets_top),
                right: None,
                bottom: None,
                left: None,
            },
            viewport: Size::new(100.0, 100.0),
        };
        let fill = |color: Color| DisplayItem::FillRect {
            rect: Rect::new(0.0, 0.0, 100.0, 20.0),
            color,
            border_radius: browser_common::BorderRadii::ZERO,
        };

        let mut child = DisplayList::new();
        child.push(sticky(0.0));
        child.push(fill(Color::rgb(255, 0, 0)));
        child.push(DisplayItem::PopSticky);
        child.push(fill(Color::rgb(0, 255, 0)));

        let mut root = DisplayList::new();
        root.push(fill(Color::BLACK));
        root.push(DisplayItem::SubList(Arc::new(child)));
        root.push(DisplayItem::Scrollbar {
            axis: browser_gfx::ScrollbarAxis::Vertical,
            track: Rect::new(0.0, 0.0, 8.0, 100.0),
            port: 100.0,
            max_scroll: 200.0,
            scroll: 10.0,
        });
        let overlay = build_overlay_display_list(&root).expect("overlay list");
        assert!(
            !overlay
                .items()
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRect { .. }))
        );
        assert!(
            !overlay
                .items()
                .iter()
                .any(|item| matches!(item, DisplayItem::Scrollbar { .. }))
        );
        let sub = overlay
            .items()
            .iter()
            .find_map(|item| match item {
                DisplayItem::SubList(sub) => Some(sub.clone()),
                _ => None,
            })
            .expect("sublist with sticky scope kept");
        assert!(
            sub.items()
                .iter()
                .any(|item| matches!(item, DisplayItem::PushSticky { .. }))
        );
        assert!(
            sub.items()
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == Color::rgb(255, 0, 0)))
        );
        assert!(
            !sub.items()
                .iter()
                .any(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == Color::rgb(0, 255, 0))),
            "content outside the sticky scope must be dropped"
        );

        // A SubList nested inside an overlay scope keeps its content.
        let mut inner = DisplayList::new();
        inner.push(fill(Color::rgb(0, 0, 255)));
        let mut nested = DisplayList::new();
        nested.push(sticky(0.0));
        nested.push(DisplayItem::SubList(Arc::new(inner)));
        nested.push(DisplayItem::PopSticky);
        let overlay = build_overlay_display_list(&nested).expect("nested overlay list");
        assert!(overlay.items().iter().any(|item| match item {
            DisplayItem::SubList(sub) => sub
                .items()
                .iter()
                .any(|inner| matches!(inner, DisplayItem::FillRect { color, .. } if *color == Color::rgb(0, 0, 255))),
            _ => false,
        }));
    }

    fn visit(url: &str, title: &str) -> PersistCommand {
        PersistCommand::RecordVisit {
            url: url.to_string(),
            title: title.to_string(),
        }
    }

    fn blocker(host: &str, value: Option<bool>) -> PersistCommand {
        PersistCommand::SetSiteBlocker {
            host: host.to_string(),
            value,
        }
    }

    fn site_js(host: &str, value: Option<bool>) -> PersistCommand {
        PersistCommand::SetSiteJs {
            host: host.to_string(),
            value,
        }
    }

    fn command_summary(command: &PersistCommand) -> String {
        match command {
            PersistCommand::RecordVisit { url, title } => format!("visit:{url}:{title}"),
            PersistCommand::SetSiteBlocker { host, value } => {
                format!("blocker:{host}:{value:?}")
            }
            PersistCommand::SetSiteJs { host, value } => format!("js:{host}:{value:?}"),
        }
    }

    fn drain_queue(queue: &PersistQueue) -> Vec<String> {
        queue
            .lock_state()
            .queue
            .iter()
            .map(command_summary)
            .collect()
    }

    #[test]
    fn persist_queue_coalesces_site_settings_and_keeps_visits_fifo() {
        let queue = PersistQueue::new(8);
        assert!(queue.enqueue(visit("https://a/", "A1")).is_ok());
        assert!(queue.enqueue(visit("https://b/", "B")).is_ok());
        assert!(queue.enqueue(visit("https://a/", "A2")).is_ok());
        assert!(queue.enqueue(blocker("a.test", Some(true))).is_ok());
        assert!(queue.enqueue(blocker("a.test", Some(false))).is_ok());
        assert!(queue.enqueue(blocker("b.test", None)).is_ok());
        assert!(queue.enqueue(site_js("a.test", Some(true))).is_ok());
        assert!(queue.enqueue(site_js("a.test", None)).is_ok());
        assert_eq!(
            drain_queue(&queue),
            vec![
                "visit:https://a/:A1".to_string(),
                "visit:https://b/:B".to_string(),
                "visit:https://a/:A2".to_string(),
                "blocker:a.test:Some(false)".to_string(),
                "blocker:b.test:None".to_string(),
                "js:a.test:None".to_string(),
            ]
        );
        let state = queue.lock_state();
        assert_eq!(state.queue.len(), 6);
    }

    #[test]
    fn persist_queue_overflow_coalesces_duplicate_visits_and_reports_full() {
        let queue = PersistQueue::new(4);
        for (url, title) in [
            ("https://a/", "A"),
            ("https://b/", "B"),
            ("https://c/", "C"),
            ("https://d/", "D"),
        ] {
            assert!(queue.enqueue(visit(url, title)).is_ok());
        }
        // Duplicate URL visit coalesces in place (FIFO position preserved).
        assert!(queue.enqueue(visit("https://b/", "B2")).is_ok());
        assert_eq!(
            drain_queue(&queue),
            vec![
                "visit:https://a/:A".to_string(),
                "visit:https://b/:B2".to_string(),
                "visit:https://c/:C".to_string(),
                "visit:https://d/:D".to_string(),
            ]
        );
        // New visit at capacity is handed back to the caller instead of
        // dropping the oldest pending visit.
        assert!(queue.enqueue(visit("https://e/", "E")).is_err());
        assert_eq!(
            drain_queue(&queue),
            vec![
                "visit:https://a/:A".to_string(),
                "visit:https://b/:B2".to_string(),
                "visit:https://c/:C".to_string(),
                "visit:https://d/:D".to_string(),
            ]
        );

        // Site settings still coalesce in place at capacity; a new site
        // setting when the queue is full is returned for synchronous apply.
        assert!(queue.enqueue(blocker("a.test", Some(true))).is_err());
        let queue = PersistQueue::new(2);
        assert!(queue.enqueue(blocker("h1", Some(true))).is_ok());
        assert!(queue.enqueue(blocker("h2", Some(true))).is_ok());
        assert!(queue.enqueue(blocker("h2", None)).is_ok());
        assert!(queue.enqueue(blocker("h3", Some(true))).is_err());
        assert_eq!(
            drain_queue(&queue),
            vec![
                "blocker:h1:Some(true)".to_string(),
                "blocker:h2:None".to_string(),
            ]
        );
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn persist_writer_applies_overflow_synchronously_without_dropping_queue() {
        let storage = Arc::new(Mutex::new(
            browser_storage::Storage::open_in_memory().unwrap(),
        ));
        let queue = Arc::new(PersistQueue::new(1));
        let writer = PersistWriter {
            queue: Some(Arc::clone(&queue)),
            handle: None,
            storage: Some(Arc::clone(&storage)),
        };
        writer.enqueue(blocker("queued.test", Some(true)));
        assert_eq!(
            drain_queue(&queue),
            vec!["blocker:queued.test:Some(true)".to_string()]
        );
        // Overflow is persisted synchronously while the queued command stays.
        writer.enqueue(blocker("overflow.test", Some(false)));
        {
            let guard = storage.lock().unwrap();
            let settings = guard
                .site_settings("overflow.test")
                .unwrap()
                .expect("overflow setting persisted synchronously");
            assert_eq!(settings.blocker_enabled, Some(false));
            assert!(guard.site_settings("queued.test").unwrap().is_none());
        }
        assert_eq!(
            drain_queue(&queue),
            vec!["blocker:queued.test:Some(true)".to_string()]
        );
        drop(writer);
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn persist_writer_drains_on_drop_with_latest_site_setting() {
        let storage = Arc::new(Mutex::new(
            browser_storage::Storage::open_in_memory().unwrap(),
        ));
        let writer = PersistWriter::new(TabId(1), Some(Arc::clone(&storage)));
        writer.enqueue(blocker("example.test", Some(true)));
        writer.enqueue(blocker("example.test", Some(false)));
        writer.enqueue(site_js("example.test", Some(true)));
        writer.enqueue(visit("https://example.test/", "Example"));
        writer.enqueue(visit("https://other.test/", "Other"));
        drop(writer);

        let guard = storage.lock().unwrap();
        let settings = guard
            .site_settings("example.test")
            .unwrap()
            .expect("site settings persisted");
        assert_eq!(settings.blocker_enabled, Some(false));
        assert_eq!(settings.js_enabled, Some(true));
        assert_eq!(guard.history_count().unwrap(), 2);
        let history = guard.list_recent_history(10).unwrap();
        let titles: Vec<&str> = history.iter().map(|entry| entry.title.as_str()).collect();
        assert!(titles.contains(&"Example"));
        assert!(titles.contains(&"Other"));
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn persist_writer_falls_back_to_synchronous_writes() {
        let storage = Arc::new(Mutex::new(
            browser_storage::Storage::open_in_memory().unwrap(),
        ));
        // No queue (writer could not be spawned): apply immediately.
        let sync_writer = PersistWriter {
            queue: None,
            handle: None,
            storage: Some(Arc::clone(&storage)),
        };
        sync_writer.enqueue(blocker("sync.test", Some(true)));
        {
            let guard = storage.lock().unwrap();
            let settings = guard.site_settings("sync.test").unwrap().unwrap();
            assert_eq!(settings.blocker_enabled, Some(true));
        }
        drop(sync_writer);

        // Closed queue (writer disconnected): enqueue returns Err and the
        // command is applied synchronously instead of being lost.
        let queue = Arc::new(PersistQueue::new(4));
        queue.close();
        let closed_writer = PersistWriter {
            queue: Some(Arc::clone(&queue)),
            handle: None,
            storage: Some(Arc::clone(&storage)),
        };
        closed_writer.enqueue(site_js("closed.test", Some(false)));
        let guard = storage.lock().unwrap();
        let settings = guard.site_settings("closed.test").unwrap().unwrap();
        assert_eq!(settings.js_enabled, Some(false));
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn next_wake_deadline_schedules_observer_tick_after_scroll() {
        use browser_common::{Size, TabId};

        let config = browser_storage::Config::default();
        let net = browser_net::NetClient::new(
            browser_net::NetConfig::from_config(&config).with_caches_disabled(),
        )
        .unwrap();
        let cfg = EngineConfig::from_config(config).with_viewport(Size::new(240.0, 180.0));
        let mut engine = PageEngine::new(TabId(1), cfg, net, None);
        engine.js = Some(
            browser_js::create_engine(browser_js::JsLimits::default()).expect("no-op JS engine"),
        );
        engine.js_enabled = true;
        engine.last_observer_key = Some(engine.observer_key());
        assert_eq!(
            engine.next_wake_deadline(),
            None,
            "active JS with no pending observer changes or timers stays idle"
        );

        engine.scroll = Point::new(0.0, 10.0);
        let before = Instant::now();
        let deadline = engine.next_wake_deadline().expect("observer wake deadline");
        let after = Instant::now();
        let remaining = deadline.saturating_duration_since(after);
        assert!(
            remaining <= std::time::Duration::from_millis(50)
                && deadline.saturating_duration_since(before)
                    >= std::time::Duration::from_millis(1),
            "scroll should schedule a coalesced observer tick, got {remaining:?}"
        );

        engine.visible = false;
        assert_eq!(
            engine.next_wake_deadline(),
            None,
            "hidden tabs defer observer notifications"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    fn next_wake_deadline_is_none_when_idle() {
        use browser_common::{Size, TabId};

        let config = browser_storage::Config::default();
        let net = browser_net::NetClient::new(
            browser_net::NetConfig::from_config(&config).with_caches_disabled(),
        )
        .unwrap();
        let cfg = EngineConfig::from_config(config).with_viewport(Size::new(240.0, 180.0));
        let mut engine = PageEngine::new(TabId(1), cfg, net, None);
        engine.dom = browser_html::parse_document("<!doctype html><div id=\"x\">idle</div>");
        engine.rebuild_styles();
        engine.rebuild_layout();
        engine.rebuild_display_list();
        assert_eq!(
            engine.next_wake_deadline(),
            None,
            "idle page with no timers, frames or pending work must not schedule a wake"
        );
        let _ = engine.tick(1_000);
        assert_eq!(
            engine.next_wake_deadline(),
            None,
            "tick must not leave an idle page with a wake deadline"
        );
    }
}
