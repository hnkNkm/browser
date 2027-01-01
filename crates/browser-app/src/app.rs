//! `winit` application: window + softbuffer presentation, input routing,
//! chrome rendering, tab lifecycle timers, downloads and session persistence.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use browser_blocker::BlockerEngine;
use browser_common::app_info::APP_NAME;
use browser_common::url::{looks_like_local_path, normalize_user_input, site_key};
use browser_common::{
    Affine2D, BorderRadii, Color, CornerRadii, CursorIcon, EdgeSizes, EngineToUi, ImageId,
    KeyEvent, LoadError, MemoryTrimLevel, Modifiers, MouseButton, Point, Rect, RenderedFrame,
    SecurityState, Size, TabId, UiToEngine, Url,
};
use browser_gfx::{DisplayItem, DisplayList, ImageData, Rasterizer};
use browser_net::{DownloadId, DownloadManager, NetClient, NetConfig};
use browser_platform::dirs;
use browser_platform::file_dialog::{self, FileDialogOptions};
use browser_platform::media::{MediaNotification, MediaService};
use browser_platform::open::{open_path, reveal_dir};
use browser_platform::theme::{self as platform_theme, Theme};
use browser_platform::window::match_window_color_space;
use browser_storage::{Config, DownloadStatus, JsMode, Storage, ThemeMode};
use browser_ui::{
    BrowserUi, DownloadAction, DownloadRow, FindUiState, Palette, Panel, PanelRow, PanelState,
    SuggestionItem, TabInfo, UiAction, UiState, content_viewport, mod_pressed,
    omnibox_text_for_url,
};
use softbuffer::{Context as SoftContext, Surface};
use tracing::{debug, error, warn};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, KeyEvent as WinitKeyEvent, Modifiers as WinitModifiers,
    MouseButton as WinitMouseButton, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, PhysicalKey};
use winit::window::{CursorIcon as WinitCursorIcon, Theme as WinitTheme, Window, WindowId};

use crate::cli::Cli;
use crate::compose::{OverlayRegion, compose_into_u32_opaque_page, physical_size};
use crate::session::about_blank_url;
use crate::tabs::{TabManager, TabSlot, sanitize_zoom, zoom_in, zoom_out, zoom_reset};

/// High bit marking download row ids that refer to a live `DownloadManager`
/// entry rather than a storage row.
const ACTIVE_DOWNLOAD_ROW_BIT: u64 = 1 << 63;

/// Session persistence debounce interval (docs/06 §3.5).
const SESSION_DEBOUNCE: Duration = Duration::from_secs(2);
/// LRU memory-pressure check interval.
const LRU_INTERVAL: Duration = Duration::from_secs(30);
/// Media service poll interval while a player is loading/playing/seeking.
const MEDIA_POLL_MS: u64 = 60;
/// Lifecycle timer tick (warm trim / suspend / LRU checks).
const LIFECYCLE_INTERVAL: Duration = Duration::from_millis(500);
/// Downloads poll interval (avoids a tokio broadcast receiver dependency).
const DOWNLOAD_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Poll interval while any engine worker is alive (~60 fps event latency).
const ACTIVE_POLL_MS: u64 = 16;
/// Poll interval when only suspended tabs remain.
const IDLE_POLL_MS: u64 = 100;
/// Debounce before refreshing hover under a stationary cursor after a scroll
/// burst settles. Keeps scrolling from paying a full style recomputation per
/// wheel event while still updating hover once the content stops moving.
const HOVER_REFRESH_DEBOUNCE: Duration = Duration::from_millis(100);
/// Logical-pixel tolerance for treating two pointer positions as unchanged.
const POINTER_MOVE_EPSILON: f32 = 0.01;

/// Event sent from tab worker threads to wake the winit event loop when
/// engine events are ready.
#[derive(Debug, Clone, Copy)]
enum AppEvent {
    Wake,
}

/// Compute the next GUI event-loop polling deadline.
///
/// Worker threads wake the loop through `AppEvent::Wake`, so an idle active
/// tab needs no polling at all (`None` maps to `ControlFlow::Wait`). Downloads
/// and loading tabs poll at ~60 Hz, background workers poll at 1 Hz for
/// lifecycle trimming, and dirty session persistence wakes at its debounce
/// deadline. A past session deadline (for example a failed save that left
/// `session_dirty` set) is retried after the debounce interval instead of
/// spinning on `WaitUntil(past)`.
fn next_loop_wake(
    now: Instant,
    session_due: Option<Instant>,
    has_downloads: bool,
    has_loading_tabs: bool,
    has_background_workers: bool,
    hover_refresh_due: Option<Instant>,
    has_active_media: bool,
) -> Option<Instant> {
    let mut next_wake = session_due.map(|due| {
        if due <= now {
            now + SESSION_DEBOUNCE
        } else {
            due
        }
    });
    if has_downloads || has_loading_tabs {
        let due = now + Duration::from_millis(ACTIVE_POLL_MS);
        next_wake = Some(next_wake.map_or(due, |cur| cur.min(due)));
    } else if has_background_workers {
        let due = now + Duration::from_millis(IDLE_POLL_MS.max(1000));
        next_wake = Some(next_wake.map_or(due, |cur| cur.min(due)));
    }
    if has_active_media {
        let due = now + Duration::from_millis(MEDIA_POLL_MS);
        next_wake = Some(next_wake.map_or(due, |cur| cur.min(due)));
    }
    if let Some(due) = hover_refresh_due {
        // A deadline already due is handled at the start of `about_to_wait`;
        // clamp defensively so a direct caller never waits on a past instant.
        let due = due.max(now);
        next_wake = Some(next_wake.map_or(due, |cur| cur.min(due)));
    }
    next_wake
}

/// Launch the GUI event loop. Errors (e.g. no display server) are returned
/// instead of panicking.
pub fn run(cli: Cli) -> anyhow::Result<()> {
    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .map_err(|error| anyhow!("failed to initialize the windowing event loop: {error}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App::new(cli)?;
    app.wake_proxy = Arc::new(Mutex::new(Some(Arc::new(event_loop.create_proxy()))));
    event_loop
        .run_app(&mut app)
        .map_err(|error| anyhow!("event loop error: {error}"))?;
    Ok(())
}

fn lock_storage(storage: &Mutex<Storage>) -> MutexGuard<'_, Storage> {
    storage.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    }
}

fn page_viewport_size(page_rect: Rect) -> Size {
    Size::new(
        page_rect.width.ceil().clamp(1.0, 16_384.0),
        page_rect.height.ceil().clamp(1.0, 16_384.0),
    )
}

/// Whether `frame` was rendered for the current page viewport and scale.
///
/// Frames from an older resize/scale change are rejected instead of being
/// composited clipped into the new window geometry.
fn page_frame_matches_geometry(frame: &RenderedFrame, page_rect: Rect, scale: f32) -> bool {
    if !frame.is_valid() {
        return false;
    }
    let scale = sanitize_scale(scale);
    let viewport = page_viewport_size(page_rect);
    let expected_w = (viewport.width * scale).ceil();
    let expected_h = (viewport.height * scale).ceil();
    if !expected_w.is_finite()
        || !expected_h.is_finite()
        || expected_w < 1.0
        || expected_h < 1.0
        || expected_w > 16_384.0
        || expected_h > 16_384.0
    {
        return false;
    }
    frame.width == expected_w as u32
        && frame.height == expected_h as u32
        && (frame.scale_factor - scale).abs() <= 1.0e-4
}

fn expand_rect(rect: Rect, pad: f32) -> Rect {
    Rect::new(
        rect.x - pad,
        rect.y - pad,
        rect.width + pad * 2.0,
        rect.height + pad * 2.0,
    )
}

/// Logical rectangles of the chrome areas that can paint pixels. Overlapping
/// candidates are partitioned into disjoint regions during cache build.
fn chrome_candidate_rects(ui: &BrowserUi, logical: Size) -> Vec<Rect> {
    let layout = ui.layout();
    let mut rects = Vec::with_capacity(5);
    let top_bottom = layout.tab_bar.bottom().max(layout.nav_bar.bottom());
    if top_bottom > 0.0 && logical.width > 0.0 {
        rects.push(Rect::new(
            0.0,
            0.0,
            logical.width,
            top_bottom.min(logical.height),
        ));
    }
    if let Some(find_bar) = layout.find_bar {
        rects.push(find_bar);
    }
    if let Some(suggestions) = &layout.suggestions {
        rects.push(expand_rect(suggestions.rect, CHROME_PANEL_SHADOW_PAD));
    }
    if let Some(panel) = &layout.panel {
        rects.push(expand_rect(panel.rect, CHROME_PANEL_SHADOW_PAD));
    }
    if let Some(status) = layout.status {
        rects.push(expand_rect(status, 2.0));
    }
    rects
}

fn physical_rect(rect: Rect, scale: f32, width: u32, height: u32) -> Option<PhysicalRect> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return None;
    }
    let x0 = (rect.x * scale).floor().clamp(0.0, width as f32) as u32;
    let y0 = (rect.y * scale).floor().clamp(0.0, height as f32) as u32;
    let x1 = (rect.right() * scale).ceil().clamp(0.0, width as f32) as u32;
    let y1 = (rect.bottom() * scale).ceil().clamp(0.0, height as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(PhysicalRect { x0, y0, x1, y1 })
}

fn subtract_rect(piece: PhysicalRect, cut: PhysicalRect) -> Vec<PhysicalRect> {
    if piece.x1 <= cut.x0 || cut.x1 <= piece.x0 || piece.y1 <= cut.y0 || cut.y1 <= piece.y0 {
        return vec![piece];
    }
    let mut out = Vec::with_capacity(4);
    if piece.y0 < cut.y0 {
        out.push(PhysicalRect {
            y1: cut.y0,
            ..piece
        });
    }
    if piece.y1 > cut.y1 {
        out.push(PhysicalRect {
            y0: cut.y1,
            ..piece
        });
    }
    let mid_y0 = piece.y0.max(cut.y0);
    let mid_y1 = piece.y1.min(cut.y1);
    if mid_y0 < mid_y1 {
        if piece.x0 < cut.x0 {
            out.push(PhysicalRect {
                x1: cut.x0,
                y0: mid_y0,
                y1: mid_y1,
                ..piece
            });
        }
        if piece.x1 > cut.x1 {
            out.push(PhysicalRect {
                x0: cut.x1,
                y0: mid_y0,
                y1: mid_y1,
                ..piece
            });
        }
    }
    out
}

fn hash_f32(hasher: &mut impl Hasher, value: f32) {
    hasher.write_u32(value.to_bits());
}

fn hash_point(hasher: &mut impl Hasher, point: Point) {
    hash_f32(hasher, point.x);
    hash_f32(hasher, point.y);
}

fn hash_rect(hasher: &mut impl Hasher, rect: Rect) {
    hash_f32(hasher, rect.x);
    hash_f32(hasher, rect.y);
    hash_f32(hasher, rect.width);
    hash_f32(hasher, rect.height);
}

fn hash_color(hasher: &mut impl Hasher, color: Color) {
    hasher.write_u8(color.r);
    hasher.write_u8(color.g);
    hasher.write_u8(color.b);
    hasher.write_u8(color.a);
}

fn hash_corner(hasher: &mut impl Hasher, corner: CornerRadii) {
    hash_f32(hasher, corner.x);
    hash_f32(hasher, corner.y);
}

fn hash_radii(hasher: &mut impl Hasher, radii: BorderRadii) {
    hash_corner(hasher, radii.top_left);
    hash_corner(hasher, radii.top_right);
    hash_corner(hasher, radii.bottom_right);
    hash_corner(hasher, radii.bottom_left);
}

fn hash_edges(hasher: &mut impl Hasher, edges: EdgeSizes) {
    hash_f32(hasher, edges.top);
    hash_f32(hasher, edges.right);
    hash_f32(hasher, edges.bottom);
    hash_f32(hasher, edges.left);
}

fn hash_affine(hasher: &mut impl Hasher, matrix: Affine2D) {
    hash_f32(hasher, matrix.a);
    hash_f32(hasher, matrix.b);
    hash_f32(hasher, matrix.c);
    hash_f32(hasher, matrix.d);
    hash_f32(hasher, matrix.e);
    hash_f32(hasher, matrix.f);
}

fn rect_is_finite(rect: Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.width > 0.0
        && a.height > 0.0
        && b.width > 0.0
        && b.height > 0.0
        && a.x < b.right()
        && a.right() > b.x
        && a.y < b.bottom()
        && a.bottom() > b.y
}

/// Conservative local-space bounds of a drawable chrome item. Returns `None`
/// for items whose paint bounds are unknown; those are included in every
/// region signature.
fn chrome_item_bounds(item: &DisplayItem) -> Option<Rect> {
    match item {
        DisplayItem::FillRect { rect, .. } | DisplayItem::FillGradient { rect, .. } => Some(*rect),
        DisplayItem::StrokeBorder { rect, widths, .. } => {
            let pad = widths
                .top
                .abs()
                .max(widths.right.abs())
                .max(widths.bottom.abs())
                .max(widths.left.abs());
            let pad = if pad.is_finite() { pad } else { 4.0 };
            Some(expand_rect(*rect, pad + 1.0))
        }
        DisplayItem::BoxShadow {
            rect,
            offset,
            blur,
            spread,
            ..
        }
        | DisplayItem::BoxShadowRounded {
            rect,
            offset,
            blur,
            spread,
            ..
        } => {
            let blur = if blur.is_finite() { blur.abs() } else { 0.0 };
            let spread = if spread.is_finite() {
                spread.abs()
            } else {
                0.0
            };
            let offset_x = if offset.x.is_finite() { offset.x } else { 0.0 };
            let offset_y = if offset.y.is_finite() { offset.y } else { 0.0 };
            let pad = blur + spread + 2.0;
            Some(Rect::new(
                rect.x + offset_x - pad,
                rect.y + offset_y - pad,
                rect.width + pad * 2.0,
                rect.height + pad * 2.0,
            ))
        }
        DisplayItem::DrawText {
            origin,
            text,
            style,
        } => {
            let font_size = if style.font_size.is_finite() && style.font_size > 0.0 {
                style.font_size
            } else {
                16.0
            };
            let count = text.chars().count() as f32;
            let spacing = if style.letter_spacing.is_finite() {
                style.letter_spacing.abs()
            } else {
                0.0
            };
            let width = count * (font_size * 1.5 + spacing) + font_size * 2.0 + 16.0;
            Some(Rect::new(
                origin.x - font_size * 0.5,
                origin.y - font_size * 1.15,
                width,
                font_size * 1.9,
            ))
        }
        DisplayItem::DrawImage { dest, .. } => Some(*dest),
        _ => None,
    }
}

fn hash_display_item(hasher: &mut impl Hasher, item: &DisplayItem) {
    match item {
        DisplayItem::FillRect {
            rect,
            color,
            border_radius,
        } => {
            hasher.write_u8(1);
            hash_rect(hasher, *rect);
            hash_color(hasher, *color);
            hash_radii(hasher, *border_radius);
        }
        DisplayItem::StrokeBorder {
            rect,
            widths,
            colors,
            styles,
            radii,
        } => {
            hasher.write_u8(2);
            hash_rect(hasher, *rect);
            hash_edges(hasher, *widths);
            for color in [colors.top, colors.right, colors.bottom, colors.left] {
                hash_color(hasher, color);
            }
            for style in [styles.top, styles.right, styles.bottom, styles.left] {
                style.hash(hasher);
            }
            hash_radii(hasher, *radii);
        }
        DisplayItem::BoxShadow {
            rect,
            offset,
            blur,
            spread,
            color,
            inset,
        } => {
            hasher.write_u8(3);
            hash_rect(hasher, *rect);
            hash_point(hasher, *offset);
            hash_f32(hasher, *blur);
            hash_f32(hasher, *spread);
            hash_color(hasher, *color);
            inset.hash(hasher);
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
            hasher.write_u8(4);
            hash_rect(hasher, *rect);
            hash_point(hasher, *offset);
            hash_f32(hasher, *blur);
            hash_f32(hasher, *spread);
            hash_color(hasher, *color);
            inset.hash(hasher);
            hash_radii(hasher, *border_radius);
        }
        DisplayItem::DrawText {
            origin,
            text,
            style,
        } => {
            hasher.write_u8(5);
            hash_point(hasher, *origin);
            hasher.write(text.as_bytes());
            hasher.write_u8(0);
            for family in style.font_family.iter() {
                hasher.write(family.as_bytes());
                hasher.write_u8(0);
            }
            hash_f32(hasher, style.font_size);
            hasher.write_u16(style.font_weight);
            style.italic.hash(hasher);
            hash_color(hasher, style.color);
            hash_f32(hasher, style.letter_spacing);
            style.decoration.bits().hash(hasher);
        }
        DisplayItem::DrawImage {
            dest,
            image_id,
            sampling,
        } => {
            hasher.write_u8(6);
            hash_rect(hasher, *dest);
            hasher.write_u64(image_id.0);
            sampling.hash(hasher);
        }
        other => {
            // Chrome currently paints only the item kinds above. Unknown
            // items are hashed conservatively so any change invalidates the
            // affected regions.
            hasher.write_u8(255);
            hasher.write(format!("{other:?}").as_bytes());
        }
    }
}

struct ChromePaintState {
    transform: Affine2D,
    transforms: Vec<Affine2D>,
    opacity: f32,
    opacities: Vec<f32>,
    clips: Vec<(Rect, BorderRadii)>,
    clip_effective: Option<Rect>,
    clip_stack: Vec<Option<Rect>>,
}

impl ChromePaintState {
    fn new() -> Self {
        Self {
            transform: Affine2D::IDENTITY,
            transforms: Vec::new(),
            opacity: 1.0,
            opacities: Vec::new(),
            clips: Vec::new(),
            clip_effective: None,
            clip_stack: Vec::new(),
        }
    }

    fn hash_context(&self, hasher: &mut impl Hasher) {
        hash_affine(hasher, self.transform);
        hash_f32(hasher, self.opacity);
        match self.clip_effective {
            Some(clip) => {
                hasher.write_u8(1);
                hash_rect(hasher, clip);
            }
            None => hasher.write_u8(0),
        }
        hasher.write_usize(self.clips.len());
        for (rect, radii) in &self.clips {
            hash_rect(hasher, *rect);
            hash_radii(hasher, *radii);
        }
    }
}

/// Signature of all chrome display-list content that can paint into `piece`
/// (physical pixels), including clip/transform/opacity context and text,
/// color, geometry and image-id inputs.
fn chrome_region_signature(list: &DisplayList, piece: PhysicalRect, scale: f32) -> u64 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let mut hasher = DefaultHasher::new();
    hasher.write_u32(piece.x0);
    hasher.write_u32(piece.y0);
    hasher.write_u32(piece.x1);
    hasher.write_u32(piece.y1);
    hasher.write_u32(scale.to_bits());
    let region_logical = Rect::new(
        piece.x0 as f32 / scale,
        piece.y0 as f32 / scale,
        (piece.x1 - piece.x0) as f32 / scale,
        (piece.y1 - piece.y0) as f32 / scale,
    );
    let region_check = region_logical;
    let mut state = ChromePaintState::new();
    let mut included = 0usize;
    for item in list.items() {
        match item {
            DisplayItem::PushClip {
                rect,
                border_radius,
            } => {
                let transformed = state.transform.transform_rect(*rect);
                let transformed = if rect_is_finite(transformed) {
                    transformed
                } else {
                    Rect::ZERO
                };
                state.clip_stack.push(state.clip_effective);
                state.clip_effective = Some(match state.clip_effective {
                    Some(existing) => existing.intersect(transformed).unwrap_or(Rect::ZERO),
                    None => transformed,
                });
                state.clips.push((transformed, *border_radius));
            }
            DisplayItem::PopClip => {
                state.clip_effective = state.clip_stack.pop().flatten();
                state.clips.pop();
            }
            DisplayItem::PushTransform { matrix } => {
                state.transforms.push(state.transform);
                if matrix.a.is_finite()
                    && matrix.b.is_finite()
                    && matrix.c.is_finite()
                    && matrix.d.is_finite()
                    && matrix.e.is_finite()
                    && matrix.f.is_finite()
                {
                    state.transform = state.transform * *matrix;
                }
            }
            DisplayItem::PopTransform => {
                if let Some(previous) = state.transforms.pop() {
                    state.transform = previous;
                }
            }
            DisplayItem::PushOpacity { alpha } => {
                state.opacities.push(state.opacity);
                let factor = if alpha.is_finite() {
                    alpha.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                state.opacity *= factor;
            }
            DisplayItem::PopOpacity => {
                if let Some(previous) = state.opacities.pop() {
                    state.opacity = previous;
                }
            }
            _ => {
                let visible = match chrome_item_bounds(item) {
                    Some(bounds) => {
                        let transformed = state.transform.transform_rect(bounds);
                        if !rect_is_finite(transformed) {
                            true
                        } else {
                            let clipped = match state.clip_effective {
                                Some(clip) => clip.intersect(transformed),
                                None => Some(transformed),
                            };
                            clipped.is_some_and(|visible| rects_overlap(visible, region_check))
                        }
                    }
                    None => true,
                };
                if visible {
                    hasher.write_u8(1);
                    hash_display_item(&mut hasher, item);
                    state.hash_context(&mut hasher);
                    included = included.saturating_add(1);
                }
            }
        }
    }
    hasher.write_usize(included);
    hasher.finish()
}

fn chrome_region_pieces(
    ui: &BrowserUi,
    logical: Size,
    scale: f32,
    window_w: u32,
    window_h: u32,
) -> Vec<PhysicalRect> {
    let mut out = Vec::new();
    let mut covered: Vec<PhysicalRect> = Vec::new();
    for candidate in chrome_candidate_rects(ui, logical) {
        let Some(candidate) = physical_rect(candidate, scale, window_w, window_h) else {
            continue;
        };
        let mut pieces = vec![candidate];
        for cut in &covered {
            let mut next = Vec::new();
            for piece in pieces {
                next.extend(subtract_rect(piece, *cut));
            }
            pieces = next;
            if pieces.is_empty() {
                break;
            }
        }
        out.extend(pieces);
        covered.push(candidate);
    }
    out
}

/// Rebuild the cached chrome display list after UI state changes.
///
/// The previous `Arc` is dropped before the rebuild so `ChromeLayerCache` can
/// splice changed layers into its combined list in place via
/// `Arc::make_mut`; when no layer changed the existing `Arc` is reused and the
/// overlay cache is not marked dirty.
fn refresh_chrome_display_list(
    ui: &mut BrowserUi,
    state: &UiState,
    size: Size,
    text: &mut browser_gfx::TextEngine,
    chrome_dl: &mut Option<Arc<DisplayList>>,
    cache_dirty: &mut bool,
) {
    *chrome_dl = None;
    match ui.build_display_list_if_changed_arc(state, size, text) {
        Some(display_list) => {
            *chrome_dl = Some(display_list);
            *cache_dirty = true;
        }
        None => {
            *chrome_dl = Some(ui.current_display_list_arc());
        }
    }
}

/// Refresh cached chrome regions, re-rasterizing only regions whose geometry
/// or content signature changed. Logical size, scale and theme changes
/// invalidate every cached region.
#[allow(clippy::too_many_arguments)]
fn update_chrome_cache(
    cache: &mut ChromeOverlayCache,
    ui: &BrowserUi,
    dl: &DisplayList,
    logical: Size,
    scale: f32,
    theme: Theme,
    rasterizer: &mut Rasterizer,
) {
    let same_environment = cache.logical_size == logical
        && (cache.scale_factor - scale).abs() <= 1.0e-6
        && cache.theme == Some(theme);
    if !cache.dirty
        && same_environment
        && cache.regions.len() == cache.keys.len()
        && cache.regions.iter().all(OverlayRegion::is_valid)
    {
        return;
    }
    let Some((window_w, window_h)) = physical_size(logical, scale) else {
        cache.regions.clear();
        cache.keys.clear();
        cache.dirty = false;
        cache.logical_size = logical;
        cache.scale_factor = scale;
        cache.theme = Some(theme);
        return;
    };
    if !same_environment || cache.regions.len() != cache.keys.len() {
        cache.regions.clear();
        cache.keys.clear();
        cache.logical_size = logical;
        cache.scale_factor = scale;
        cache.theme = Some(theme);
    }
    let pieces = chrome_region_pieces(ui, logical, scale, window_w, window_h);
    let mut old: Vec<(ChromeRegionKey, OverlayRegion)> =
        cache.keys.drain(..).zip(cache.regions.drain(..)).collect();
    let mut regions = Vec::with_capacity(pieces.len());
    let mut keys = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let signature = chrome_region_signature(dl, piece, scale);
        let key = ChromeRegionKey {
            rect: piece,
            signature,
        };
        if let Some(index) = old
            .iter()
            .position(|(old_key, region)| *old_key == key && region.is_valid())
        {
            let (_, region) = old.swap_remove(index);
            regions.push(region);
            keys.push(key);
            cache.reused_regions = cache.reused_regions.saturating_add(1);
        } else {
            let width = piece.x1 - piece.x0;
            let height = piece.y1 - piece.y0;
            let frame = rasterizer.render_region_pixels(
                dl,
                (piece.x0, piece.y0),
                (width, height),
                Point::ZERO,
                scale,
                Color::TRANSPARENT,
            );
            if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
                continue;
            }
            regions.push(OverlayRegion::new(
                piece.x0,
                piece.y0,
                frame.width,
                frame.height,
                frame.pixels,
            ));
            keys.push(key);
            cache.rasterized_regions = cache.rasterized_regions.saturating_add(1);
        }
    }
    cache.regions = regions;
    cache.keys = keys;
    cache.dirty = false;
    cache.logical_size = logical;
    cache.scale_factor = scale;
    cache.theme = Some(theme);
}

fn resolve_theme(config: &Config) -> Theme {
    match config.general.theme {
        ThemeMode::System => platform_theme::system_theme(),
        ThemeMode::Light => Theme::Light,
        ThemeMode::Dark => Theme::Dark,
    }
}

fn effective_js_enabled(config: &Config, storage: &Mutex<Storage>, url: &Url) -> bool {
    if url.scheme() == "about" {
        return false;
    }
    let key = site_key(url);
    let override_value = if key.is_empty() {
        None
    } else {
        lock_storage(storage)
            .site_settings(&key)
            .ok()
            .flatten()
            .and_then(|settings| settings.js_enabled)
    };
    match config.javascript.mode {
        JsMode::Disabled => false,
        JsMode::Enabled => override_value != Some(false),
        JsMode::Allowlist => override_value == Some(true),
    }
}

/// Logical inner size derived from a monitor when a maximized/fullscreen
/// configure reports a stale or zero inner size. `decoration` is the physical
/// outer-minus-inner delta (e.g. client-side title bar/borders).
fn maximized_logical_size(
    monitor_physical: PhysicalSize<u32>,
    monitor_scale: f64,
    decoration: (u32, u32),
) -> Option<(Size, f32)> {
    let scale = sanitize_scale(monitor_scale as f32);
    let inner_width = monitor_physical.width.saturating_sub(decoration.0);
    let inner_height = monitor_physical.height.saturating_sub(decoration.1);
    if inner_width == 0 || inner_height == 0 {
        return None;
    }
    let logical_width = (f64::from(inner_width) / f64::from(scale)).max(1.0) as f32;
    let logical_height = (f64::from(inner_height) / f64::from(scale)).max(1.0) as f32;
    if !logical_width.is_finite() || !logical_height.is_finite() {
        return None;
    }
    Some((Size::new(logical_width, logical_height), scale))
}

/// Whether a resize event should fall back to monitor-derived dimensions.
///
/// Wayland maximized configures may report `0x0` or repeat the pre-maximize
/// size when transitioning into maximized/fullscreen; in those cases winit's
/// `Resized` payload is stale. An explicit nonzero configure received while
/// already maximized/fullscreen must be honored as-is.
fn resize_uses_maximized_fallback(
    reported: PhysicalSize<u32>,
    last_reported: Option<PhysicalSize<u32>>,
    maximized_or_fullscreen: bool,
    last_maximized_or_fullscreen: bool,
) -> bool {
    if !maximized_or_fullscreen {
        return false;
    }
    if reported.width == 0 || reported.height == 0 {
        return true;
    }
    !last_maximized_or_fullscreen && last_reported == Some(reported)
}

/// Pixels scrolled per wheel line (matches the chrome UI's scroll step).
const SCROLL_LINE_PIXELS: f32 = 40.0;

/// Convert a wheel event into logical-pixel scroll deltas.
///
/// `winit` 0.30 on macOS reports precise scrolling (`PixelDelta`) in physical
/// pixels; convert back to logical px so HiDPI windows do not scroll twice as
/// far. Line-based wheel deltas stay in logical lines.
fn scroll_delta_pixels(delta: MouseScrollDelta, scale_factor: f32) -> (f32, f32) {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => (x * SCROLL_LINE_PIXELS, y * SCROLL_LINE_PIXELS),
        MouseScrollDelta::PixelDelta(position) => {
            let logical = position.to_logical::<f32>(f64::from(sanitize_scale(scale_factor)));
            (logical.x, logical.y)
        }
    }
}

/// Convert a wheel delta in logical px into engine scroll deltas (CSS px,
/// sign-inverted for wheel-to-content scrolling) at the active tab's zoom.
fn page_scroll_delta(pixel_x: f32, pixel_y: f32, zoom: f32) -> (f32, f32) {
    let zoom = sanitize_zoom(zoom);
    (-pixel_x / zoom, -pixel_y / zoom)
}

/// Progress value to display after a failed load. Cancelled loads keep the
/// stopped 0% state instead of flashing 100%.
fn load_failed_progress(error: &LoadError) -> f32 {
    if matches!(error, LoadError::Cancelled) {
        0.0
    } else {
        1.0
    }
}

/// Whether a key event is the primary-modifier paste shortcut.
fn is_paste_shortcut(key: &KeyEvent, had_text_focus: bool) -> bool {
    if !had_text_focus || key.modifiers.alt || !mod_pressed(key.modifiers) {
        return false;
    }
    key.key.eq_ignore_ascii_case("v") || key.code.eq_ignore_ascii_case("KeyV")
}

fn parse_url_input(raw: &str, search_engine_url: &str) -> Url {
    let trimmed = raw.trim();
    if let Ok(url) = Url::parse(trimmed)
        && matches!(url.scheme(), "http" | "https" | "file" | "about" | "data")
    {
        return url;
    }
    normalize_user_input(trimmed, search_engine_url)
}

fn home_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn expand_gui_path(trimmed: &str) -> PathBuf {
    if trimmed == "~" {
        if let Some(home) = home_path() {
            return home;
        }
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = home_path()
    {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

fn path_to_file_url(path: &Path) -> Option<Url> {
    let absolute = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .ok()?;
    Url::from_file_path(&absolute).ok()
}

fn resolve_gui_input(input: &str, search_engine_url: &str) -> Url {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return normalize_user_input("", search_engine_url);
    }
    if let Ok(url) = Url::parse(trimmed)
        && matches!(url.scheme(), "http" | "https" | "file" | "about" | "data")
    {
        return url;
    }
    let (path_part, fragment) = match trimmed.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (trimmed, None),
    };
    let path = Path::new(path_part);
    if path.is_file()
        && let Some(mut url) = path_to_file_url(path)
    {
        if let Some(fragment) = fragment {
            url.set_fragment(Some(fragment));
        }
        return url;
    }
    if looks_like_local_path(path_part) {
        let expanded = expand_gui_path(path_part);
        if let Some(mut url) = path_to_file_url(&expanded) {
            if let Some(fragment) = fragment {
                url.set_fragment(Some(fragment));
            }
            return url;
        }
        // Explicit local paths must never fall back to a web search.
        return about_blank_url();
    }
    parse_url_input(trimmed, search_engine_url)
}

fn map_mouse_button(button: WinitMouseButton) -> MouseButton {
    match button {
        WinitMouseButton::Left => MouseButton::Left,
        WinitMouseButton::Right => MouseButton::Right,
        WinitMouseButton::Middle => MouseButton::Middle,
        WinitMouseButton::Back => MouseButton::Back,
        WinitMouseButton::Forward => MouseButton::Forward,
        WinitMouseButton::Other(code) => MouseButton::Other(code),
    }
}

fn map_cursor(cursor: CursorIcon) -> WinitCursorIcon {
    match cursor {
        CursorIcon::Default => WinitCursorIcon::Default,
        CursorIcon::Pointer => WinitCursorIcon::Pointer,
        CursorIcon::Text => WinitCursorIcon::Text,
        CursorIcon::Crosshair => WinitCursorIcon::Crosshair,
        CursorIcon::Wait => WinitCursorIcon::Wait,
        CursorIcon::Progress => WinitCursorIcon::Progress,
        CursorIcon::NotAllowed => WinitCursorIcon::NotAllowed,
        CursorIcon::Grab => WinitCursorIcon::Grab,
        CursorIcon::Grabbing => WinitCursorIcon::Grabbing,
        CursorIcon::Move => WinitCursorIcon::Move,
        CursorIcon::ResizeHorizontal => WinitCursorIcon::EwResize,
        CursorIcon::ResizeVertical => WinitCursorIcon::NsResize,
        CursorIcon::ResizeNwSe => WinitCursorIcon::NwseResize,
        CursorIcon::ResizeNeSw => WinitCursorIcon::NeswResize,
        CursorIcon::Help => WinitCursorIcon::Help,
        CursorIcon::Cell => WinitCursorIcon::Cell,
        CursorIcon::ContextMenu => WinitCursorIcon::ContextMenu,
        CursorIcon::Copy => WinitCursorIcon::Copy,
        CursorIcon::ZoomIn => WinitCursorIcon::ZoomIn,
        CursorIcon::ZoomOut => WinitCursorIcon::ZoomOut,
    }
}

fn physical_code_string(physical: &PhysicalKey) -> String {
    match physical {
        PhysicalKey::Code(code) => format!("{code:?}"),
        PhysicalKey::Unidentified(_) => "Unidentified".to_string(),
    }
}

fn logical_key_string(logical: &Key) -> String {
    match logical {
        Key::Named(named) => format!("{named:?}"),
        Key::Character(text) => text.to_string(),
        Key::Dead(Some(ch)) => ch.to_string(),
        Key::Dead(None) => "Dead".to_string(),
        Key::Unidentified(_) => String::new(),
    }
}

fn is_printable_text(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| !ch.is_control())
}

fn key_is_space(event: &KeyEvent) -> bool {
    event.key.eq_ignore_ascii_case("Space")
        || event.key == " "
        || event.code.eq_ignore_ascii_case("Space")
}

fn event_tab_id(event: &EngineToUi) -> Option<TabId> {
    match event {
        EngineToUi::OpenNewTab { .. } | EngineToUi::CopyText(_) => None,
        EngineToUi::StartDownload { tab_id, .. } | EngineToUi::OpenFileDialog { tab_id } => {
            Some(*tab_id)
        }
        EngineToUi::LoadStarted { tab_id, .. }
        | EngineToUi::LoadProgress { tab_id, .. }
        | EngineToUi::LoadFinished { tab_id, .. }
        | EngineToUi::LoadFailed { tab_id, .. }
        | EngineToUi::TitleChanged { tab_id, .. }
        | EngineToUi::FaviconChanged { tab_id, .. }
        | EngineToUi::HistoryStateChanged { tab_id, .. }
        | EngineToUi::BlockedCountChanged { tab_id, .. }
        | EngineToUi::HoverUrlChanged { tab_id, .. }
        | EngineToUi::CursorChanged { tab_id, .. }
        | EngineToUi::FindResults { tab_id, .. }
        | EngineToUi::FrameReady { tab_id, .. }
        | EngineToUi::TabSuspended { tab_id, .. }
        | EngineToUi::MemoryReport { tab_id, .. }
        | EngineToUi::MediaCommand { tab_id, .. }
        | EngineToUi::MediaLayout { tab_id, .. } => Some(*tab_id),
    }
}

fn download_display_name(file_path: &Path, url: &Url) -> String {
    if let Some(name) = file_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
    {
        return name.to_string();
    }
    url.path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "download".to_string())
}

/// Padding around floating chrome panels to include their drop shadow.
const CHROME_PANEL_SHADOW_PAD: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PhysicalRect {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

/// Identity of one cached chrome overlay region: its physical rect and a
/// signature of the display-list content that can paint into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChromeRegionKey {
    rect: PhysicalRect,
    signature: u64,
}

/// Cached rasterized chrome overlay split into disjoint physical-pixel
/// regions covering the top bars, find bar, panels and status overlay.
#[derive(Default)]
struct ChromeOverlayCache {
    regions: Vec<OverlayRegion>,
    keys: Vec<ChromeRegionKey>,
    dirty: bool,
    logical_size: Size,
    scale_factor: f32,
    theme: Option<Theme>,
    /// Cumulative count of region rasterizations (diagnostics/tests).
    rasterized_regions: u64,
    /// Cumulative count of regions reused from the previous cache.
    reused_regions: u64,
}

/// Accumulates wheel scroll deltas for the active tab so a burst of wheel
/// events within one event-loop iteration produces a single engine command.
#[derive(Default)]
struct ScrollAccumulator {
    tab_id: Option<TabId>,
    delta_x: f32,
    delta_y: f32,
}

impl ScrollAccumulator {
    fn push(&mut self, tab_id: TabId, delta_x: f32, delta_y: f32) {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return;
        }
        if self.tab_id != Some(tab_id) {
            self.tab_id = Some(tab_id);
            self.delta_x = 0.0;
            self.delta_y = 0.0;
        }
        self.delta_x += delta_x;
        self.delta_y += delta_y;
    }

    fn take(&mut self) -> Option<(TabId, f32, f32)> {
        let tab_id = self.tab_id.take()?;
        let delta_x = std::mem::take(&mut self.delta_x);
        let delta_y = std::mem::take(&mut self.delta_y);
        if delta_x == 0.0 && delta_y == 0.0 {
            return None;
        }
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return None;
        }
        Some((tab_id, delta_x, delta_y))
    }
}

fn points_close(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() <= POINTER_MOVE_EPSILON && (a.y - b.y).abs() <= POINTER_MOVE_EPSILON
}

/// Tracks cursor movement and deferred hover refresh state for the real GUI.
///
/// macOS `winit` emits a `CursorMoved` event before every `MouseWheel` event
/// (`scrollWheel:` calls `mouse_motion`) even though the physical cursor did
/// not move. Forwarding those duplicate events to the engine makes it hit-test
/// the scrolled content under the stationary cursor and run a full style
/// recomputation per wheel event. This tracker deduplicates pointer moves and
/// schedules one deferred hover refresh after a scroll burst settles.
#[derive(Default)]
struct PointerHoverTracker {
    last_cursor: Option<Point>,
    last_sent: Option<Point>,
    refresh_due: Option<Instant>,
}

impl PointerHoverTracker {
    /// Record a `CursorMoved` logical position. Returns `true` when it moved
    /// beyond [`POINTER_MOVE_EPSILON`] and should be processed; a duplicate
    /// returns `false` without cancelling a pending deferred hover refresh.
    fn note_cursor(&mut self, point: Point) -> bool {
        if self
            .last_cursor
            .is_some_and(|prev| points_close(prev, point))
        {
            return false;
        }
        self.last_cursor = Some(point);
        self.refresh_due = None;
        true
    }

    /// Returns `true` when a page-relative pointer position differs from the
    /// last one sent to the active tab and should be forwarded.
    fn should_send_page_pointer(&mut self, page_point: Point) -> bool {
        if self
            .last_sent
            .is_some_and(|prev| points_close(prev, page_point))
        {
            return false;
        }
        self.last_sent = Some(page_point);
        true
    }

    /// Record a page-relative pointer position forwarded by a deferred hover
    /// refresh (which intentionally resends the same position after scrolling).
    fn page_pointer_sent(&mut self, page_point: Point) {
        self.last_sent = Some(page_point);
    }

    fn clear_page_pointer(&mut self) {
        self.last_sent = None;
    }

    fn schedule_refresh(&mut self, now: Instant) {
        self.refresh_due = Some(now + HOVER_REFRESH_DEBOUNCE);
    }

    fn refresh_deadline(&self) -> Option<Instant> {
        self.refresh_due
    }

    /// Consume the deferred refresh deadline if it is due.
    fn take_due_refresh(&mut self, now: Instant) -> bool {
        if self.refresh_due.is_some_and(|due| now >= due) {
            self.refresh_due = None;
            true
        } else {
            false
        }
    }

    fn invalidate(&mut self) {
        self.last_cursor = None;
        self.last_sent = None;
        self.refresh_due = None;
    }
}

/// Per-worker cap on events drained per event-loop iteration.
const WORKER_EVENT_DRAIN_CAP: usize = 64;
/// Per-iteration cap on events drained across all workers.
const WORKER_EVENT_LOOP_CAP: usize = 1024;

/// Append one drained event, retaining only the newest `FrameReady` per tab
/// and returning superseded frame buffers to the originating worker.
fn push_drained_event(
    event: EngineToUi,
    commands: &Sender<UiToEngine>,
    events: &mut Vec<EngineToUi>,
    frame_slots: &mut HashMap<TabId, usize>,
) {
    if let EngineToUi::FrameReady { tab_id, .. } = &event {
        let tab_id = *tab_id;
        if let Some(&index) = frame_slots.get(&tab_id) {
            let old = std::mem::replace(&mut events[index], event);
            if let EngineToUi::FrameReady { tab_id, frame } = old
                && !frame.pixels.is_empty()
            {
                let _ = commands.send(UiToEngine::RecycleFrameBuffer {
                    tab_id,
                    pixels: frame.pixels,
                });
            }
        } else {
            frame_slots.insert(tab_id, events.len());
            events.push(event);
        }
    } else {
        events.push(event);
    }
}

/// Drain queued engine events up to the per-worker and per-loop caps.
///
/// Returns the drained events and whether a cap stopped the drain while more
/// events remained queued (the caller must re-poll immediately instead of
/// waiting for a worker wake).
fn drain_worker_queues<'a, I>(workers: I) -> (Vec<EngineToUi>, bool)
where
    I: IntoIterator<Item = (&'a Receiver<EngineToUi>, &'a Sender<UiToEngine>)>,
{
    let mut events: Vec<EngineToUi> = Vec::new();
    let mut frame_slots: HashMap<TabId, usize> = HashMap::new();
    let mut more_pending = false;
    'workers: for (incoming, commands) in workers {
        if events.len() >= WORKER_EVENT_LOOP_CAP {
            more_pending = true;
            break;
        }
        let mut drained = 0usize;
        while drained < WORKER_EVENT_DRAIN_CAP {
            if events.len() >= WORKER_EVENT_LOOP_CAP {
                more_pending = true;
                break 'workers;
            }
            match incoming.try_recv() {
                Ok(event) => {
                    push_drained_event(event, commands, &mut events, &mut frame_slots);
                    drained += 1;
                }
                Err(_) => break,
            }
        }
        if drained == WORKER_EVENT_DRAIN_CAP && events.len() < WORKER_EVENT_LOOP_CAP {
            // One-event lookahead distinguishes a batch that exactly emptied
            // the queue from one stopped by the per-worker cap.
            if let Ok(event) = incoming.try_recv() {
                push_drained_event(event, commands, &mut events, &mut frame_slots);
                more_pending = true;
            }
        }
    }
    if events.len() >= WORKER_EVENT_LOOP_CAP {
        // The loop cap can be reached exactly on the last event of the last
        // worker without a lookahead slot; conservatively re-poll once so an
        // event queued right at the boundary is never stranded in `Wait`.
        more_pending = true;
    }
    (events, more_pending)
}

struct App {
    cli: Cli,
    config: Config,
    storage: Arc<Mutex<Storage>>,
    net: NetClient,
    downloads: DownloadManager,
    download_dir: PathBuf,
    browsing_theme: Theme,
    ui: BrowserUi,
    ui_state: UiState,
    chrome_rasterizer: Rasterizer,
    chrome_dl: Option<Arc<DisplayList>>,
    chrome_cache: ChromeOverlayCache,
    pending_scroll: ScrollAccumulator,
    tabs: TabManager,
    next_image_id: u64,

    /// Main-thread AVFoundation media service and native video overlay.
    media: Option<MediaService>,
    window: Option<Arc<Window>>,
    context: Option<SoftContext<Arc<Window>>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    surface_size: Option<(u32, u32)>,
    initialized: bool,
    logical_size: Size,
    scale_factor: f32,
    page_rect: Rect,
    /// Latest geometry/scale change waiting to be sent as one coalesced
    /// `Resize` command before the event loop waits for new events.
    pending_resize: bool,

    cursor_pos: Option<Point>,
    cursor_in_chrome: bool,
    page_hover: bool,
    pointer_hover: PointerHoverTracker,
    modifiers: Modifiers,
    page_pointer_down: bool,
    page_cursor: CursorIcon,
    last_cursor_icon: Option<WinitCursorIcon>,
    last_physical_size: Option<PhysicalSize<u32>>,
    last_maximized_or_fullscreen: bool,
    last_window_title: String,
    bookmark_cache: HashMap<String, bool>,
    site_js_cache: HashMap<String, Option<bool>>,

    download_owners: HashMap<DownloadId, TabId>,
    tab_downloads: HashMap<TabId, usize>,
    last_download_fingerprint: u64,
    last_download_poll: Instant,
    last_lifecycle_check: Instant,
    last_lru_check: Instant,

    session_dirty: bool,
    session_changed_at: Instant,
    quit: bool,
    /// Shared event-loop wake proxy. `EventLoopProxy::clone()` creates and
    /// registers a new CFRunLoop source on macOS, so all tab workers share
    /// one `Arc<EventLoopProxy>` instead of cloning the proxy itself.
    wake_proxy: Arc<Mutex<Option<Arc<EventLoopProxy<AppEvent>>>>>,
    registered_wakes: HashSet<TabId>,
}

impl App {
    fn new(cli: Cli) -> anyhow::Result<Self> {
        let config = match Config::load_default() {
            Ok(config) => config,
            Err(error) => {
                warn!(%error, "failed to load configuration; using defaults");
                Config::default()
            }
        };

        let data_dir = dirs::data_dir();
        if let Err(error) = dirs::ensure_dir(&data_dir) {
            warn!(%error, path = %data_dir.display(), "failed to create data directory");
        }
        let cache_dir = dirs::cache_dir();
        if let Err(error) = dirs::ensure_dir(&cache_dir) {
            debug!(%error, path = %cache_dir.display(), "failed to create cache directory");
        }

        let db_path = data_dir.join("browser.sqlite3");
        let storage = match Storage::open(&db_path) {
            Ok(storage) => storage,
            Err(error) => {
                warn!(%error, path = %db_path.display(), "failed to open storage; falling back to in-memory storage");
                Storage::open_in_memory()
                    .map_err(|fallback| anyhow!("failed to open in-memory storage: {fallback}"))?
            }
        };
        let storage = Arc::new(Mutex::new(storage));

        let storage_path = {
            let guard = lock_storage(&storage);
            guard
                .path()
                .filter(|path| *path == db_path.as_path())
                .map(Path::to_path_buf)
        };
        let net_storage = match storage_path {
            Some(path) => match Storage::open(&path) {
                Ok(connection) => Some(connection),
                Err(error) => {
                    warn!(%error, "failed to open secondary storage connection for networking");
                    None
                }
            },
            None => match Storage::open_in_memory() {
                Ok(connection) => Some(connection),
                Err(error) => {
                    warn!(%error, "failed to open in-memory storage for networking");
                    None
                }
            },
        };

        let net_cfg = NetConfig::from_config(&config);
        let net = if config.blocker.enabled {
            match net_storage {
                Some(storage) => NetClient::with_storage(net_cfg, storage),
                None => NetClient::new(net_cfg),
            }
        } else {
            NetClient::with_blocker(net_cfg, BlockerEngine::new(), net_storage)
        }
        .map_err(|error| anyhow!("failed to initialize the network client: {error}"))?;

        let download_dir = dirs::download_dir(Some(&config.general.download_dir));
        if let Err(error) = dirs::ensure_dir(&download_dir) {
            warn!(%error, path = %download_dir.display(), "failed to create download directory");
        }
        let downloads =
            DownloadManager::with_storage(net.clone(), download_dir.clone(), storage.clone());

        let theme = resolve_theme(&config);
        let ui = BrowserUi::new(theme);
        let chrome_rasterizer = Rasterizer::with_limits(4 * 1024 * 1024, 2 * 1024 * 1024);
        let tabs = TabManager::new(
            config.clone(),
            net.clone(),
            storage.clone(),
            Size::new(1024.0, 728.0),
            1.0,
            theme == Theme::Dark,
            cli.zoom,
        );

        let now = Instant::now();
        Ok(Self {
            cli,
            config,
            storage,
            net,
            downloads,
            download_dir,
            browsing_theme: theme,
            ui,
            ui_state: UiState::new(),
            chrome_rasterizer,
            chrome_dl: None,
            chrome_cache: ChromeOverlayCache {
                dirty: true,
                ..ChromeOverlayCache::default()
            },
            pending_scroll: ScrollAccumulator::default(),
            tabs,
            next_image_id: 1,
            media: None,
            window: None,
            context: None,
            surface: None,
            surface_size: None,
            initialized: false,
            logical_size: Size::ZERO,
            scale_factor: 1.0,
            page_rect: Rect::ZERO,
            pending_resize: false,
            cursor_pos: None,
            cursor_in_chrome: false,
            page_hover: false,
            pointer_hover: PointerHoverTracker::default(),
            modifiers: Modifiers::NONE,
            page_pointer_down: false,
            page_cursor: CursorIcon::Default,
            last_cursor_icon: None,
            last_physical_size: None,
            last_maximized_or_fullscreen: false,
            last_window_title: String::new(),
            bookmark_cache: HashMap::new(),
            site_js_cache: HashMap::new(),
            download_owners: HashMap::new(),
            tab_downloads: HashMap::new(),
            last_download_fingerprint: 0,
            last_download_poll: now,
            last_lifecycle_check: now,
            last_lru_check: now,
            session_dirty: false,
            session_changed_at: now,
            quit: false,
            wake_proxy: Arc::new(Mutex::new(None)),
            registered_wakes: HashSet::new(),
        })
    }

    /// Register the event-loop wake callback on any worker that does not have
    /// one yet, so completed frames are drained without waiting for the poll
    /// timer.
    fn register_worker_wakes(&mut self) {
        self.registered_wakes.retain(|id| {
            self.tabs
                .slots
                .iter()
                .any(|slot| slot.id == *id && slot.worker.is_some())
        });
        let needs_registration = self
            .tabs
            .slots
            .iter()
            .any(|slot| slot.worker.is_some() && !self.registered_wakes.contains(&slot.id));
        if !needs_registration {
            return;
        }
        let proxy = self
            .wake_proxy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let Some(proxy) = proxy else {
            return;
        };
        for slot in &self.tabs.slots {
            let Some(worker) = &slot.worker else {
                continue;
            };
            if self.registered_wakes.contains(&slot.id) {
                continue;
            }
            let proxy = Arc::clone(&proxy);
            worker.set_wake(move || {
                let _ = proxy.send_event(AppEvent::Wake);
            });
            self.registered_wakes.insert(slot.id);
        }
    }

    // ------------------------------------------------------------------
    // Chrome / UI refresh
    // ------------------------------------------------------------------

    fn rebuild_chrome(&mut self) {
        let size = self.logical_size;
        refresh_chrome_display_list(
            &mut self.ui,
            &self.ui_state,
            size,
            self.chrome_rasterizer.text_engine_mut(),
            &mut self.chrome_dl,
            &mut self.chrome_cache.dirty,
        );
    }

    /// Rasterize occupied chrome regions if the chrome display list, window
    /// size, scale or theme changed since the cached overlay was built.
    fn ensure_chrome_cache(&mut self, logical: Size, scale: f32) {
        let theme = self.ui.theme();
        let empty = DisplayList::new();
        let display_list = self.chrome_dl.as_deref().unwrap_or(&empty);
        update_chrome_cache(
            &mut self.chrome_cache,
            &self.ui,
            display_list,
            logical,
            scale,
            theme,
            &mut self.chrome_rasterizer,
        );
    }

    fn flush_pending_resize(&mut self) {
        if !self.pending_resize {
            return;
        }
        self.pending_resize = false;
        // `TabManager::resize_active` skips sending when the active tab's
        // viewport/scale already match. Stale frames are filtered out by
        // geometry during redraw and FrameReady handling, so the old frame is
        // retained for a coalesced resize burst that returns to its original
        // size instead of leaving a blank placeholder.
        self.tabs.resize_active();
    }

    fn flush_pending_scroll(&mut self) {
        let Some((tab_id, delta_x, delta_y)) = self.pending_scroll.take() else {
            return;
        };
        let sent_active = if let Some(idx) = self.tabs.index_of(tab_id)
            && let Some(slot) = self.tabs.slots.get(idx)
        {
            let sent = slot.send(UiToEngine::Scroll {
                tab_id,
                delta_x,
                delta_y,
            });
            sent && idx == self.tabs.active
        } else {
            false
        };
        if sent_active {
            self.schedule_hover_refresh();
        }
    }

    /// Whether the stationary cursor is over the page content (not chrome or
    /// an overlay panel).
    fn pointer_over_page(&self) -> bool {
        self.cursor_pos
            .is_some_and(|point| self.page_rect.contains(point) && !self.overlay_blocking())
    }

    /// Schedule one deferred hover refresh after scroll input stops.
    fn schedule_hover_refresh(&mut self) {
        if !self.pointer_over_page() {
            return;
        }
        self.pointer_hover.schedule_refresh(Instant::now());
    }

    /// Fire the deferred hover refresh once the debounce deadline has passed.
    fn flush_hover_refresh(&mut self, now: Instant) {
        if !self.pointer_hover.take_due_refresh(now) {
            return;
        }
        if !self.pointer_over_page() {
            return;
        }
        let Some(point) = self.cursor_pos else {
            return;
        };
        let page_point = Point::new(point.x - self.page_rect.x, point.y - self.page_rect.y);
        let sent = self.tabs.slots.get(self.tabs.active).is_some_and(|slot| {
            slot.send(UiToEngine::PointerMove {
                tab_id: slot.id,
                x: page_point.x,
                y: page_point.y,
            })
        });
        if sent {
            self.pointer_hover.page_pointer_sent(page_point);
        }
    }

    /// Forget pointer dedupe/deferred-hover state after a geometry, tab or
    /// document change so the next cursor/scroll event refreshes hover.
    fn invalidate_pointer_hover(&mut self) {
        self.pointer_hover.invalidate();
    }

    /// Flush accumulated input/resize state before dispatching a new input
    /// event so command ordering is preserved while resize bursts still
    /// coalesce inside `handle_resize`/`handle_scale_change`.
    fn flush_pending_input(&mut self) {
        self.flush_pending_resize();
        self.flush_pending_scroll();
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn update_window_title(&mut self, title: &str) {
        if let Some(window) = &self.window {
            let trimmed = title.trim();
            let text = if trimmed.is_empty() {
                APP_NAME.to_string()
            } else {
                format!("{trimmed} - {APP_NAME}")
            };
            if self.last_window_title != text {
                window.set_title(&text);
                self.last_window_title = text;
            }
        }
    }

    fn refresh_ui_from_active(&mut self) {
        self.ui_state.tabs = self
            .tabs
            .slots
            .iter()
            .map(TabSlot::tab_info)
            .collect::<Vec<TabInfo>>();
        let active_info = self.tabs.slots.get(self.tabs.active).map(|slot| {
            (
                slot.id,
                slot.title.clone(),
                slot.url.clone(),
                slot.blocked_count,
                slot.loading,
                slot.loading_progress,
                slot.security,
                slot.zoom,
            )
        });
        match active_info {
            Some((id, title, url, blocked, loading, progress, security, zoom)) => {
                self.ui_state.active_tab = Some(id);
                self.ui_state.blocked_count = blocked;
                self.ui_state.loading = loading;
                self.ui_state.loading_progress = progress;
                self.ui_state.security = security;
                self.ui_state.zoom = zoom;
                let url_key = url.as_str().to_string();
                let site_key = site_key(&url);
                let js_override = if let Some(&cached) = self.site_js_cache.get(&site_key) {
                    cached
                } else {
                    let loaded = lock_storage(&self.storage)
                        .site_settings(&site_key)
                        .ok()
                        .flatten()
                        .and_then(|s| s.js_enabled);
                    self.site_js_cache.insert(site_key, loaded);
                    loaded
                };
                self.ui_state.js_enabled = match self.config.javascript.mode {
                    JsMode::Disabled => false,
                    JsMode::Enabled => js_override != Some(false),
                    JsMode::Allowlist => js_override == Some(true),
                };
                self.ui_state.bookmark_active =
                    if let Some(&cached) = self.bookmark_cache.get(&url_key) {
                        cached
                    } else {
                        let bm = lock_storage(&self.storage)
                            .is_bookmarked(&url_key)
                            .unwrap_or(false);
                        self.bookmark_cache.insert(url_key, bm);
                        bm
                    };
                if !self.ui_state.omnibox.focused {
                    self.ui_state.sync_omnibox_from_active();
                    self.ui_state.omnibox.suggestions.clear();
                    self.ui_state.omnibox.selected_suggestion = None;
                    if self.ui_state.panel == Panel::Suggestions {
                        self.ui_state.panel = Panel::None;
                    }
                }
                self.update_window_title(&title);
            }
            None => {
                self.ui_state.active_tab = None;
                self.ui_state.blocked_count = 0;
                self.ui_state.loading = false;
                self.ui_state.loading_progress = 0.0;
                self.ui_state.security = SecurityState::Internal;
                self.ui_state.zoom = 1.0;
                self.ui_state.js_enabled = false;
                self.ui_state.bookmark_active = false;
                self.update_window_title("");
            }
        }
    }

    fn refresh_ui(&mut self) {
        self.refresh_ui_from_active();
        self.rebuild_chrome();
        self.request_redraw();
    }

    fn recompute_page_geometry(&mut self, send_resize: bool) {
        let find_open = self.ui_state.find.is_some();
        let rect = content_viewport(self.logical_size, find_open);
        let viewport = page_viewport_size(rect);
        let changed = rect != self.page_rect
            || viewport != self.tabs.viewport
            || (self.tabs.scale_factor - self.scale_factor).abs() > 1.0e-6;
        if !changed {
            return;
        }
        self.page_rect = rect;
        if let Some(media) = self.media.as_mut() {
            media.set_page_rect(self.page_rect, self.scale_factor);
        }
        self.tabs.set_viewport(viewport, self.scale_factor);
        if send_resize {
            self.pending_resize = true;
        }
        self.invalidate_pointer_hover();
        self.rebuild_chrome();
        self.request_redraw();
    }

    /// Reset per-tab transient chrome state when the active tab changes.
    ///
    /// Returns whether the find bar was open (so the page viewport changed).
    fn prepare_active_tab_change(&mut self) -> bool {
        self.invalidate_pointer_hover();
        let had_find = self.ui_state.find.take().is_some();
        self.ui_state.status_url = None;
        self.ui_state.omnibox.focused = false;
        self.ui_state.omnibox.selection = None;
        self.ui_state.omnibox.preedit = None;
        self.ui_state.omnibox.selected_suggestion = None;
        self.ui_state.omnibox.suggestions.clear();
        if self.ui_state.panel == Panel::Suggestions {
            self.ui_state.panel = Panel::None;
        }
        if had_find {
            self.recompute_page_geometry(false);
        }
        had_find
    }

    /// Recompute or clear the open find bar after a document load.
    fn refresh_find_after_navigation(&mut self) {
        let Some(find) = self.ui_state.find.as_ref() else {
            return;
        };
        let query = find.query.clone();
        let case_sensitive = find.case_sensitive;
        if query.is_empty() {
            if let Some(find) = self.ui_state.find.as_mut() {
                find.current = 0;
                find.total = 0;
            }
        } else {
            self.send_active(|tab_id| UiToEngine::FindInPage {
                tab_id,
                query,
                case_sensitive,
            });
        }
    }

    fn mark_session_dirty(&mut self) {
        self.session_dirty = true;
        self.session_changed_at = Instant::now();
    }

    fn persist_session(&mut self) {
        if !self.initialized {
            return;
        }
        if self.tabs.slots.is_empty() {
            return;
        }
        let rows = self.tabs.session_rows();
        match lock_storage(&self.storage).save_session(&rows) {
            Ok(()) => {
                self.session_dirty = false;
            }
            Err(error) => {
                warn!(%error, "failed to save session");
            }
        }
    }

    fn finish_exit_state(&mut self) {
        self.persist_session();
        if self.config.privacy.clear_history_on_exit
            && let Err(error) = lock_storage(&self.storage).clear_history()
        {
            warn!(%error, "failed to clear history on exit");
        }
        self.tabs.shutdown_all();
    }

    // ------------------------------------------------------------------
    // Startup
    // ------------------------------------------------------------------

    fn init_tabs(&mut self) {
        if let Some(input) = self.cli.input.clone() {
            let url = resolve_gui_input(&input, &self.config.general.search_engine_url);
            self.tabs.spawn_tab(Some(url), None, false);
            return;
        }
        let restored_rows = if self.config.general.restore_session {
            match lock_storage(&self.storage).load_session() {
                Ok(rows) if !rows.is_empty() => Some(rows),
                Ok(_) => None,
                Err(error) => {
                    warn!(%error, "failed to load saved session");
                    None
                }
            }
        } else {
            None
        };
        let restored = restored_rows.and_then(|rows| self.tabs.restore_session(rows));
        if restored.is_none() {
            self.tabs.spawn_tab(None, None, false);
        }
    }

    // ------------------------------------------------------------------
    // Input helpers
    // ------------------------------------------------------------------

    fn overlay_blocking(&self) -> bool {
        self.ui_state.panel != Panel::None
            || self.ui_state.omnibox.focused
            || self.ui.layout().suggestions.is_some()
    }

    fn point_in_chrome(&self, point: Point) -> bool {
        let layout = self.ui.layout();
        layout.tab_bar.contains(point)
            || layout.nav_bar.contains(point)
            || layout.find_bar.is_some_and(|rect| rect.contains(point))
            || layout
                .panel
                .as_ref()
                .is_some_and(|panel| panel.rect.contains(point))
            || layout
                .suggestions
                .as_ref()
                .is_some_and(|dropdown| dropdown.rect.contains(point))
    }

    fn set_cursor_icon(&mut self, icon: WinitCursorIcon) {
        if self.last_cursor_icon == Some(icon) {
            return;
        }
        if let Some(window) = &self.window {
            window.set_cursor(icon);
        }
        self.last_cursor_icon = Some(icon);
    }

    fn send_active(&self, make: impl FnOnce(TabId) -> UiToEngine) {
        if let Some(slot) = self.tabs.slots.get(self.tabs.active) {
            let _ = slot.send(make(slot.id));
        }
    }

    /// Omnibox input text for the active tab, or `None` when the address bar
    /// should stay empty (e.g. the built-in new-tab page).
    fn active_omnibox_url(&self) -> Option<String> {
        let slot = self.tabs.slots.get(self.tabs.active)?;
        omnibox_text_for_url(slot.url.as_str()).map(str::to_string)
    }

    fn navigate_active(&mut self, url: Url) {
        self.flush_pending_resize();
        self.invalidate_pointer_hover();
        if self.tabs.slots.is_empty() {
            return;
        }
        let active = self.tabs.active;
        if let Some(slot) = self.tabs.slots.get(active) {
            if slot.worker.is_none() || slot.suspended {
                self.tabs.restore_slot(active);
            } else {
                // Abort a slow in-flight fetch so the queued Navigate starts
                // promptly instead of waiting for the old request to finish.
                slot.cancel_active();
            }
        }
        if let Some(slot) = self.tabs.slots.get_mut(active) {
            slot.url = url.clone();
            slot.loading = true;
            slot.loading_progress = 0.05;
            slot.crashed = false;
            slot.blocked_count = 0;
        }
        self.ui_state.status_url = None;
        let tab_id = self.tabs.slots[active].id;
        let _ = self.tabs.slots[active].send(UiToEngine::Navigate {
            tab_id,
            url,
            referrer: None,
        });
        self.mark_session_dirty();
    }

    fn open_downloads_dir(&mut self) {
        if let Err(error) = dirs::ensure_dir(&self.download_dir) {
            warn!(%error, path = %self.download_dir.display(), "failed to create download directory");
        }
        if let Err(error) = open_path(&self.download_dir) {
            warn!(%error, path = %self.download_dir.display(), "failed to open downloads directory");
        }
    }

    fn refresh_panel_data(&mut self) {
        match self.ui_state.panel {
            Panel::Menu => {
                if self.ui_state.panel_state.menu.is_empty() {
                    self.ui_state.panel_state.menu = PanelState::default_menu();
                }
            }
            Panel::History => {
                let rows = match lock_storage(&self.storage).list_recent_history(50) {
                    Ok(entries) => entries
                        .into_iter()
                        .map(|entry| {
                            let label = if entry.title.trim().is_empty() {
                                entry.url.clone()
                            } else {
                                entry.title.clone()
                            };
                            let url = entry.url;
                            PanelRow::new(label, url.clone(), UiAction::NavigateUrl(url.clone()))
                                .with_delete(UiAction::DeleteHistory(url))
                        })
                        .collect(),
                    Err(error) => {
                        warn!(%error, "failed to load history panel");
                        Vec::new()
                    }
                };
                self.ui_state.panel_state.history = rows;
            }
            Panel::Bookmarks => {
                let rows = match lock_storage(&self.storage).list_bookmarks() {
                    Ok(bookmarks) => bookmarks
                        .into_iter()
                        .map(|bookmark| {
                            let label = if bookmark.title.trim().is_empty() {
                                bookmark.url.clone()
                            } else {
                                bookmark.title
                            };
                            let url = bookmark.url;
                            PanelRow::new(label, url.clone(), UiAction::NavigateUrl(url))
                        })
                        .collect(),
                    Err(error) => {
                        warn!(%error, "failed to load bookmarks panel");
                        Vec::new()
                    }
                };
                self.ui_state.panel_state.bookmarks = rows;
            }
            Panel::Downloads => {
                self.ui_state.panel_state.downloads = self.build_download_rows();
            }
            _ => {}
        }
    }

    fn build_download_rows(&self) -> Vec<DownloadRow> {
        let mut rows = Vec::new();
        let active = self.downloads.list_active();
        let mut active_urls: HashSet<String> = HashSet::new();
        for snapshot in &active {
            active_urls.insert(snapshot.url.as_str().to_string());
            let row_id = ACTIVE_DOWNLOAD_ROW_BIT | snapshot.id.0;
            let filename = download_display_name(&snapshot.file_path, &snapshot.url);
            let progress = snapshot
                .total_bytes
                .filter(|total| *total > 0)
                .map(|total| (snapshot.received_bytes as f32 / total as f32).clamp(0.0, 1.0));
            let mut row = DownloadRow::new(
                row_id,
                filename,
                progress,
                "Downloading",
                UiAction::OpenDownloadsDir,
            );
            row.cancel_action = Some(UiAction::DownloadAction {
                id: row_id,
                action: DownloadAction::Cancel,
            });
            rows.push(row);
        }
        match lock_storage(&self.storage).list_downloads(50) {
            Ok(records) => {
                for record in records {
                    if record.status == DownloadStatus::InProgress
                        && active_urls.contains(record.url.as_str())
                    {
                        continue;
                    }
                    let row_id = u64::try_from(record.id).unwrap_or(0);
                    let path = PathBuf::from(&record.file_path);
                    let url = Url::parse(&record.url).unwrap_or_else(|_| about_blank_url());
                    let filename = download_display_name(&path, &url);
                    let progress = match record.status {
                        DownloadStatus::Completed => Some(1.0),
                        _ => record.total_bytes.filter(|total| *total > 0).map(|total| {
                            (record.received_bytes as f32 / total as f32).clamp(0.0, 1.0)
                        }),
                    };
                    let status = match record.status {
                        DownloadStatus::InProgress => "Interrupted",
                        DownloadStatus::Completed => "Completed",
                        DownloadStatus::Cancelled => "Cancelled",
                        DownloadStatus::Failed => "Failed",
                    };
                    let click = if record.status == DownloadStatus::Completed {
                        DownloadAction::Open
                    } else {
                        DownloadAction::ShowInFolder
                    };
                    let row = DownloadRow::new(
                        row_id,
                        filename,
                        progress,
                        status,
                        UiAction::DownloadAction {
                            id: row_id,
                            action: click,
                        },
                    );
                    rows.push(row);
                }
            }
            Err(error) => warn!(%error, "failed to load downloads panel"),
        }
        rows
    }

    fn handle_download_action(&mut self, id: u64, action: DownloadAction) {
        let active_row = id & ACTIVE_DOWNLOAD_ROW_BIT != 0;
        let raw = id & !ACTIVE_DOWNLOAD_ROW_BIT;
        if active_row {
            let download_id = DownloadId(raw);
            match action {
                DownloadAction::Cancel => {
                    self.downloads.cancel(download_id);
                }
                DownloadAction::Open | DownloadAction::ShowInFolder => {
                    if let Some(snapshot) = self.downloads.status(download_id) {
                        if !snapshot.file_path.as_os_str().is_empty() && snapshot.file_path.exists()
                        {
                            let result = if action == DownloadAction::Open {
                                open_path(&snapshot.file_path)
                            } else {
                                reveal_dir(&snapshot.file_path)
                            };
                            if let Err(error) = result {
                                warn!(%error, "failed to open download path");
                            }
                        } else {
                            self.open_downloads_dir();
                        }
                    } else {
                        self.open_downloads_dir();
                    }
                }
            }
            return;
        }
        let record_id = i64::try_from(raw).unwrap_or(i64::MAX);
        let record = match lock_storage(&self.storage).get_download(record_id) {
            Ok(record) => record,
            Err(error) => {
                warn!(%error, "failed to look up download record");
                return;
            }
        };
        let Some(record) = record else {
            return;
        };
        let path = PathBuf::from(&record.file_path);
        match action {
            DownloadAction::Cancel => {
                let active = self.downloads.list_active();
                if let Some(snapshot) = active.iter().find(|item| item.url.as_str() == record.url) {
                    self.downloads.cancel(snapshot.id);
                }
            }
            DownloadAction::Open => {
                if path.as_os_str().is_empty() {
                    self.open_downloads_dir();
                } else if let Err(error) = open_path(&path) {
                    warn!(%error, path = %path.display(), "failed to open downloaded file");
                }
            }
            DownloadAction::ShowInFolder => {
                if path.exists() {
                    if let Err(error) = reveal_dir(&path) {
                        warn!(%error, path = %path.display(), "failed to reveal downloaded file");
                    }
                } else {
                    self.open_downloads_dir();
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Engine events
    // ------------------------------------------------------------------

    fn handle_engine_event(&mut self, event: EngineToUi) {
        match event {
            EngineToUi::OpenNewTab { url, background } => {
                if !background {
                    let old_idx = self.tabs.active;
                    let had_find = self.prepare_active_tab_change();
                    if had_find && let Some(slot) = self.tabs.slots.get(old_idx) {
                        let _ = slot.send(UiToEngine::ClearFind { tab_id: slot.id });
                    }
                }
                self.tabs.spawn_tab(Some(url), None, background);
                self.mark_session_dirty();
                self.refresh_ui();
                return;
            }
            EngineToUi::StartDownload {
                tab_id,
                url,
                suggested_filename,
            } => {
                let source = self
                    .tabs
                    .index_of(tab_id)
                    .and_then(|idx| self.tabs.slots.get(idx))
                    .map(|slot| slot.url.clone());
                match self.downloads.start(url, suggested_filename, source) {
                    Ok(download_id) => {
                        self.download_owners.insert(download_id, tab_id);
                        let entry = self.tab_downloads.entry(tab_id).or_insert(0);
                        *entry = entry.saturating_add(1);
                        self.refresh_ui_from_active();
                        if self.ui_state.panel == Panel::Downloads {
                            self.refresh_panel_data();
                        }
                        self.rebuild_chrome();
                        self.request_redraw();
                    }
                    Err(error) => {
                        warn!(%error, "failed to start download");
                        self.ui_state.status_url = Some(format!("Download failed: {error}"));
                        self.rebuild_chrome();
                        self.request_redraw();
                    }
                }
                return;
            }
            EngineToUi::OpenFileDialog { tab_id } => {
                let path = file_dialog::open_file(&FileDialogOptions::default())
                    .map(|path| path.to_string_lossy().into_owned());
                if let Some(idx) = self.tabs.index_of(tab_id) {
                    let _ = self.tabs.slots[idx].send(UiToEngine::FileInputResult { tab_id, path });
                }
                return;
            }
            EngineToUi::CopyText(text) => {
                if let Err(error) = browser_platform::clipboard::set_text(&text) {
                    warn!(%error, "failed to copy page text to clipboard");
                }
                return;
            }
            _ => {}
        }

        let Some(tab_id) = event_tab_id(&event) else {
            return;
        };
        let Some(idx) = self.tabs.index_of(tab_id) else {
            return;
        };
        let is_active = idx == self.tabs.active;

        match event {
            EngineToUi::LoadStarted { url, .. } => {
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.loading = true;
                    slot.loading_progress = 0.05;
                    slot.url = url;
                    slot.crashed = false;
                    slot.blocked_count = 0;
                }
                if is_active {
                    self.invalidate_pointer_hover();
                    self.ui_state.status_url = None;
                }
                self.refresh_ui_from_active();
                self.rebuild_chrome();
                self.request_redraw();
                self.mark_session_dirty();
            }
            EngineToUi::LoadProgress { progress, .. } => {
                let progress = if progress.is_finite() {
                    progress.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.loading_progress = progress;
                    if progress < 1.0 {
                        slot.loading = true;
                    }
                }
                if is_active {
                    self.ui_state.loading = true;
                    self.ui_state.loading_progress = progress;
                }
                self.refresh_ui_from_active();
                self.rebuild_chrome();
                self.request_redraw();
            }
            EngineToUi::LoadFinished {
                final_url,
                security,
                same_document,
                ..
            } => {
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.loading = false;
                    slot.loading_progress = 1.0;
                    slot.url = final_url;
                    slot.security = security;
                    slot.crashed = false;
                }
                if is_active {
                    if same_document {
                        self.schedule_hover_refresh();
                    } else {
                        self.invalidate_pointer_hover();
                    }
                }
                if is_active && !same_document {
                    self.refresh_find_after_navigation();
                }
                self.refresh_ui_from_active();
                self.rebuild_chrome();
                self.request_redraw();
                self.mark_session_dirty();
            }
            EngineToUi::LoadFailed {
                url,
                error,
                security,
                ..
            } => {
                let crashed = matches!(&error, LoadError::Other(message) if message.to_ascii_lowercase().contains("crash"));
                let progress = load_failed_progress(&error);
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.loading = false;
                    slot.loading_progress = progress;
                    slot.url = url;
                    slot.security = security;
                    slot.crashed = crashed;
                }
                if is_active {
                    self.invalidate_pointer_hover();
                    self.refresh_find_after_navigation();
                }
                self.refresh_ui_from_active();
                self.rebuild_chrome();
                self.request_redraw();
                self.mark_session_dirty();
            }
            EngineToUi::TitleChanged { title, .. } => {
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.title = title;
                }
                self.refresh_ui_from_active();
                self.rebuild_chrome();
                self.request_redraw();
                self.mark_session_dirty();
            }
            EngineToUi::FaviconChanged {
                rgba,
                width,
                height,
                ..
            } => {
                let expected = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|pixels| pixels.checked_mul(4));
                if width > 0
                    && height > 0
                    && width <= 16_384
                    && height <= 16_384
                    && expected == Some(rgba.len())
                {
                    let image = ImageData {
                        width,
                        height,
                        pixels: rgba,
                    };
                    if image.is_valid() {
                        let image_id = ImageId(self.next_image_id);
                        self.next_image_id = self.next_image_id.saturating_add(1).max(1);
                        self.chrome_rasterizer.insert_image(image_id, image);
                        if let Some(slot) = self.tabs.slots.get_mut(idx) {
                            slot.favicon = Some(image_id);
                        }
                        self.refresh_ui_from_active();
                        self.rebuild_chrome();
                        self.request_redraw();
                    }
                }
            }
            EngineToUi::HistoryStateChanged {
                can_go_back,
                can_go_forward,
                ..
            } => {
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.can_go_back = can_go_back;
                    slot.can_go_forward = can_go_forward;
                }
            }
            EngineToUi::BlockedCountChanged { count, .. } => {
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.blocked_count = count;
                }
                if is_active {
                    self.ui_state.blocked_count = count;
                    self.rebuild_chrome();
                    self.request_redraw();
                }
            }
            EngineToUi::HoverUrlChanged { url, .. } => {
                if is_active {
                    self.ui_state.status_url = url.map(|url| url.to_string());
                    self.rebuild_chrome();
                    self.request_redraw();
                }
            }
            EngineToUi::CursorChanged { cursor, .. } => {
                if is_active {
                    self.page_cursor = cursor;
                    let page_hit = self.cursor_pos.is_some_and(|point| {
                        self.page_rect.contains(point) && !self.overlay_blocking()
                    });
                    if page_hit {
                        self.set_cursor_icon(map_cursor(cursor));
                    }
                }
            }
            EngineToUi::FindResults { current, total, .. } => {
                if is_active {
                    if let Some(find) = self.ui_state.find.as_mut() {
                        find.total = total;
                        find.current = if total == 0 {
                            0
                        } else {
                            current.saturating_sub(1).min(total - 1)
                        };
                    }
                    self.rebuild_chrome();
                    self.request_redraw();
                }
            }
            EngineToUi::FrameReady { frame, .. } => {
                let width = frame.width;
                let height = frame.height;
                let page_rect = self.page_rect;
                let scale = self.scale_factor;
                let accepted = if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    if is_active && page_frame_matches_geometry(&frame, page_rect, scale) {
                        slot.replace_frame(frame);
                        true
                    } else {
                        // Stale or background frames are not presented; return
                        // the buffer to the owning worker for reuse.
                        let _ = slot.recycle_frame(frame);
                        false
                    }
                } else {
                    false
                };
                if accepted {
                    self.request_redraw();
                } else if is_active {
                    debug!(width, height, "ignoring stale page frame from old geometry");
                }
            }
            EngineToUi::TabSuspended { snapshot, .. } => {
                let was_active = idx == self.tabs.active;
                self.tabs.finish_suspend(idx, snapshot);
                if was_active {
                    // Reselected while SuspendTab was in flight: immediately
                    // restore from the just-received snapshot.
                    self.tabs.restore_slot(idx);
                } else {
                    self.persist_session();
                }
                self.net.trim_memory();
                mimalloc::collect(true);
                self.refresh_ui();
            }
            EngineToUi::MemoryReport { stats, .. } => {
                if let Some(slot) = self.tabs.slots.get_mut(idx) {
                    slot.last_memory = stats;
                }
            }
            EngineToUi::MediaCommand {
                tab_id,
                media_id,
                command,
            } => {
                debug!(
                    ?tab_id,
                    media_id,
                    command = command.label(),
                    "media command"
                );
                if let Some(media) = self.media.as_mut() {
                    let notifications = media.command(tab_id, media_id, command);
                    self.route_media_notifications(notifications);
                }
            }
            EngineToUi::MediaLayout {
                tab_id,
                media_id,
                rect,
                visible,
            } => {
                debug!(?tab_id, media_id, ?rect, visible, "media layout");
                if let Some(media) = self.media.as_mut() {
                    media.set_layout(tab_id, media_id, rect, visible);
                    debug!(
                        ?tab_id,
                        media_id,
                        page_rect = ?self.page_rect,
                        scale = self.scale_factor,
                        layer = ?media.video_layer_geometry_in_window(tab_id, media_id),
                        "media layer geometry"
                    );
                }
            }
            EngineToUi::OpenNewTab { .. }
            | EngineToUi::StartDownload { .. }
            | EngineToUi::OpenFileDialog { .. }
            | EngineToUi::CopyText(_) => {}
        }
    }

    fn route_media_notifications(&self, notifications: Vec<MediaNotification>) {
        for notification in notifications {
            debug!(
                tab_id = ?notification.tab_id,
                media_id = notification.media_id,
                event = ?notification.event,
                "media event"
            );
            if let Some(idx) = self.tabs.index_of(notification.tab_id) {
                let _ = self.tabs.slots[idx].send(UiToEngine::MediaEvent {
                    tab_id: notification.tab_id,
                    media_id: notification.media_id,
                    event: notification.event,
                });
            }
        }
    }

    fn poll_media(&mut self) {
        let Some(media) = self.media.as_mut() else {
            return;
        };
        let active = self.tabs.slots.get(self.tabs.active).map(|slot| slot.id);
        media.set_active_tab(active);
        let tabs: Vec<TabId> = self.tabs.slots.iter().map(|slot| slot.id).collect();
        media.retain_tabs(&tabs);
        let notifications = media.poll();
        self.route_media_notifications(notifications);
    }

    // ------------------------------------------------------------------
    // UI actions
    // ------------------------------------------------------------------

    fn handle_actions(&mut self, event_loop: &ActiveEventLoop, actions: Vec<UiAction>) {
        if actions.is_empty() {
            return;
        }
        self.flush_pending_input();
        for action in actions {
            self.handle_action(event_loop, action);
            if self.quit {
                return;
            }
        }
        self.refresh_ui();
    }

    fn handle_action(&mut self, event_loop: &ActiveEventLoop, action: UiAction) {
        match action {
            UiAction::NewTab { url } => {
                let old_idx = self.tabs.active;
                let had_find = self.prepare_active_tab_change();
                if had_find && let Some(slot) = self.tabs.slots.get(old_idx) {
                    let _ = slot.send(UiToEngine::ClearFind { tab_id: slot.id });
                }
                let target =
                    url.map(|raw| parse_url_input(&raw, &self.config.general.search_engine_url));
                self.tabs.spawn_tab(target, None, false);
                self.mark_session_dirty();
            }
            UiAction::CloseTab(id) => {
                if let Some(idx) = self.tabs.index_of(id) {
                    self.close_tab_index(idx);
                }
            }
            UiAction::SelectTab(id) => {
                if let Some(idx) = self.tabs.index_of(id) {
                    self.select_tab_index(idx);
                }
            }
            UiAction::NextTab | UiAction::PrevTab => {
                let len = self.tabs.slots.len();
                if len > 1 {
                    let forward = matches!(action, UiAction::NextTab);
                    let idx = if forward {
                        (self.tabs.active + 1) % len
                    } else {
                        (self.tabs.active + len - 1) % len
                    };
                    self.select_tab_index(idx);
                }
            }
            UiAction::MoveTabTo(position) => {
                if self.tabs.move_active_to(position) {
                    self.mark_session_dirty();
                }
            }
            UiAction::UndoCloseTab => {
                if self.tabs.closed.is_empty() {
                    return;
                }
                let old_idx = self.tabs.active;
                let had_find = self.prepare_active_tab_change();
                if had_find && let Some(slot) = self.tabs.slots.get(old_idx) {
                    let _ = slot.send(UiToEngine::ClearFind { tab_id: slot.id });
                }
                if self.tabs.undo_close().is_some() {
                    self.mark_session_dirty();
                }
            }
            UiAction::PinTab(id, pinned) => {
                if self.tabs.set_pinned(id, pinned) {
                    self.mark_session_dirty();
                }
            }
            UiAction::Navigate(raw) => {
                self.ui_state.omnibox.focused = false;
                self.ui_state.omnibox.suggestions.clear();
                self.ui_state.omnibox.selected_suggestion = None;
                if self.ui_state.panel == Panel::Suggestions {
                    self.ui_state.panel = Panel::None;
                }
                let url = normalize_user_input(&raw, &self.config.general.search_engine_url);
                self.navigate_active(url);
            }
            UiAction::NavigateUrl(raw) => {
                self.ui_state.omnibox.focused = false;
                self.ui_state.omnibox.suggestions.clear();
                self.ui_state.omnibox.selected_suggestion = None;
                if self.ui_state.panel == Panel::Suggestions {
                    self.ui_state.panel = Panel::None;
                }
                let url = parse_url_input(&raw, &self.config.general.search_engine_url);
                self.navigate_active(url);
            }
            UiAction::OpenUrlInNewTab { url, background } => {
                if !background {
                    let old_idx = self.tabs.active;
                    let had_find = self.prepare_active_tab_change();
                    if had_find && let Some(slot) = self.tabs.slots.get(old_idx) {
                        let _ = slot.send(UiToEngine::ClearFind { tab_id: slot.id });
                    }
                }
                let target = parse_url_input(&url, &self.config.general.search_engine_url);
                self.tabs.spawn_tab(Some(target), None, background);
                self.mark_session_dirty();
            }
            UiAction::Back => {
                self.invalidate_pointer_hover();
                self.send_active(|tab_id| UiToEngine::GoBack { tab_id });
            }
            UiAction::Forward => {
                self.invalidate_pointer_hover();
                self.send_active(|tab_id| UiToEngine::GoForward { tab_id });
            }
            UiAction::Reload => {
                self.invalidate_pointer_hover();
                self.send_active(|tab_id| UiToEngine::Reload {
                    tab_id,
                    bypass_cache: false,
                });
            }
            UiAction::ReloadIgnoringCache => {
                self.invalidate_pointer_hover();
                self.send_active(|tab_id| UiToEngine::Reload {
                    tab_id,
                    bypass_cache: true,
                });
            }
            UiAction::Stop => {
                if let Some(slot) = self.tabs.active_slot() {
                    slot.cancel_active();
                }
                self.send_active(|tab_id| UiToEngine::Stop { tab_id });
                if let Some(slot) = self.tabs.active_slot_mut() {
                    slot.loading = false;
                    slot.loading_progress = 0.0;
                }
            }
            UiAction::FocusOmnibox => {
                self.ui_state.status_url = None;
                if self.ui_state.omnibox.text.is_empty()
                    && let Some(url) = self.active_omnibox_url()
                {
                    self.ui_state.omnibox.set_text(url);
                }
                self.ui_state.omnibox.focused = true;
            }
            UiAction::BlurOmnibox => {
                self.ui_state.omnibox.focused = false;
                self.ui_state.omnibox.suggestions.clear();
                self.ui_state.omnibox.selected_suggestion = None;
                if self.ui_state.panel == Panel::Suggestions {
                    self.ui_state.panel = Panel::None;
                }
            }
            UiAction::ToggleBookmark => {
                let Some(slot) = self.tabs.slots.get(self.tabs.active) else {
                    return;
                };
                let url = slot.url.to_string();
                let title = if slot.title.trim().is_empty() {
                    url.clone()
                } else {
                    slot.title.clone()
                };
                let storage = self.storage.clone();
                let bookmarked = {
                    let guard = lock_storage(&storage);
                    let currently = guard.is_bookmarked(&url).unwrap_or(false);
                    if currently {
                        if let Err(error) = guard.remove_bookmark(&url) {
                            warn!(%error, "failed to remove bookmark");
                        }
                        false
                    } else {
                        match guard.add_bookmark(&url, &title, "", &[]) {
                            Ok(_) => true,
                            Err(error) => {
                                warn!(%error, "failed to add bookmark");
                                currently
                            }
                        }
                    }
                };
                self.bookmark_cache.insert(url.clone(), bookmarked);
                self.ui_state.bookmark_active = bookmarked;
                if self.ui_state.panel == Panel::Bookmarks {
                    self.refresh_panel_data();
                }
            }
            UiAction::ToggleBlockerForHost => {
                let Some(slot) = self.tabs.slots.get(self.tabs.active) else {
                    return;
                };
                if slot.url.scheme() == "about" {
                    return;
                }
                let Some(host) = slot.url.host_str().map(str::to_string) else {
                    return;
                };
                let global = self.config.blocker.enabled;
                let current = {
                    let guard = lock_storage(&self.storage);
                    guard
                        .site_settings(&host)
                        .ok()
                        .flatten()
                        .and_then(|settings| settings.blocker_enabled)
                        .unwrap_or(global)
                };
                let new_value = !current;
                let override_value = if new_value == global {
                    None
                } else {
                    Some(new_value)
                };
                {
                    let guard = lock_storage(&self.storage);
                    if let Err(error) = guard.set_blocker_enabled(&host, override_value) {
                        warn!(%error, host, "failed to persist blocker override");
                    }
                }
                self.net.set_host_allowlisted(&host, !new_value);
                self.send_active(|tab_id| UiToEngine::Reload {
                    tab_id,
                    bypass_cache: false,
                });
            }
            UiAction::ToggleJsForHost => {
                let Some(slot) = self.tabs.slots.get(self.tabs.active) else {
                    return;
                };
                if slot.url.scheme() == "about" {
                    return;
                }
                let key = site_key(&slot.url);
                if key.is_empty() {
                    return;
                }
                let url = slot.url.clone();
                let current = effective_js_enabled(&self.config, &self.storage, &url);
                let new_value = !current;
                let global_default = matches!(self.config.javascript.mode, JsMode::Enabled);
                let override_value = if new_value == global_default {
                    None
                } else {
                    Some(new_value)
                };
                {
                    let guard = lock_storage(&self.storage);
                    if let Err(error) = guard.set_js_enabled(&key, override_value) {
                        warn!(%error, key, "failed to persist JavaScript override");
                    }
                }
                self.site_js_cache.insert(key, override_value);
                if let Some(slot) = self.tabs.active_slot_mut() {
                    slot.js_enabled = new_value;
                }
                self.ui_state.js_enabled = new_value;
                self.send_active(|tab_id| UiToEngine::Reload {
                    tab_id,
                    bypass_cache: false,
                });
            }
            UiAction::OpenFind => {
                if self.ui_state.find.is_none() {
                    self.ui_state.find = Some(FindUiState::new());
                }
                self.recompute_page_geometry(true);
            }
            UiAction::CloseFind => {
                self.ui_state.find = None;
                self.send_active(|tab_id| UiToEngine::ClearFind { tab_id });
                self.recompute_page_geometry(true);
            }
            UiAction::FindQuery(query) => {
                let Some(case_sensitive) =
                    self.ui_state.find.as_ref().map(|find| find.case_sensitive)
                else {
                    return;
                };
                if let Some(find) = self.ui_state.find.as_mut() {
                    find.query = query.clone();
                }
                self.send_active(|tab_id| UiToEngine::FindInPage {
                    tab_id,
                    query,
                    case_sensitive,
                });
            }
            UiAction::FindNext => {
                if self.ui_state.find.is_some() {
                    self.send_active(|_| UiToEngine::FindNext { forward: true });
                }
            }
            UiAction::FindPrev => {
                if self.ui_state.find.is_some() {
                    self.send_active(|_| UiToEngine::FindNext { forward: false });
                }
            }
            UiAction::FindToggleCase => {
                let Some((query, case_sensitive)) = self
                    .ui_state
                    .find
                    .as_ref()
                    .map(|find| (find.query.clone(), find.case_sensitive))
                else {
                    return;
                };
                self.send_active(|tab_id| UiToEngine::FindInPage {
                    tab_id,
                    query,
                    case_sensitive,
                });
            }
            UiAction::ZoomIn => {
                let Some(current) = self.tabs.active_slot().map(|slot| slot.zoom) else {
                    return;
                };
                self.apply_zoom(zoom_in(current));
            }
            UiAction::ZoomOut => {
                let Some(current) = self.tabs.active_slot().map(|slot| slot.zoom) else {
                    return;
                };
                self.apply_zoom(zoom_out(current));
            }
            UiAction::ZoomReset => {
                self.apply_zoom(zoom_reset());
            }
            UiAction::OpenPanel(panel) => {
                if panel == Panel::None {
                    self.ui_state.panel = Panel::None;
                } else {
                    self.ui_state.status_url = None;
                    self.ui_state.panel = panel;
                    self.refresh_panel_data();
                }
            }
            UiAction::ClosePanel => {
                self.ui_state.panel = Panel::None;
            }
            UiAction::OpenSettings => {
                let url =
                    normalize_user_input("about:settings", &self.config.general.search_engine_url);
                self.navigate_active(url);
            }
            UiAction::OpenMemory => {
                let url =
                    normalize_user_input("about:memory", &self.config.general.search_engine_url);
                self.navigate_active(url);
            }
            UiAction::OpenDownloadsDir => {
                self.open_downloads_dir();
            }
            UiAction::Quit => {
                self.quit = true;
                self.finish_exit_state();
                event_loop.exit();
            }
            UiAction::CopyAddress => {
                if let Some(slot) = self.tabs.active_slot() {
                    let url = slot.url.to_string();
                    if let Err(error) = browser_platform::clipboard::set_text(&url) {
                        warn!(%error, "failed to copy address to clipboard");
                    }
                }
            }
            UiAction::SelectAllOmnibox => {
                if self.ui_state.omnibox.focused {
                    if self.ui_state.omnibox.text.is_empty()
                        && let Some(url) = self.active_omnibox_url()
                    {
                        self.ui_state.omnibox.set_text(url);
                    }
                    self.ui_state.omnibox.select_all();
                }
            }
            UiAction::TabContextMenu(id, _point) => {
                // Minimal context-menu substitute: right-click toggles pin.
                if let Some(idx) = self.tabs.index_of(id) {
                    let pinned = !self.tabs.slots[idx].pinned;
                    if self.tabs.set_pinned(id, pinned) {
                        self.mark_session_dirty();
                    }
                }
            }
            UiAction::OmniboxTextChanged(query) => {
                if query.trim().is_empty() {
                    self.ui_state.omnibox.suggestions.clear();
                    self.ui_state.omnibox.selected_suggestion = None;
                    if self.ui_state.panel == Panel::Suggestions {
                        self.ui_state.panel = Panel::None;
                    }
                } else {
                    match lock_storage(&self.storage).suggest(&query, 8) {
                        Ok(items) => {
                            self.ui_state.omnibox.suggestions =
                                items.into_iter().map(SuggestionItem::from).collect();
                            self.ui_state.omnibox.selected_suggestion = None;
                            if self.ui_state.omnibox.focused {
                                if self.ui_state.omnibox.suggestions.is_empty() {
                                    if self.ui_state.panel == Panel::Suggestions {
                                        self.ui_state.panel = Panel::None;
                                    }
                                } else {
                                    self.ui_state.status_url = None;
                                    self.ui_state.panel = Panel::Suggestions;
                                }
                            }
                        }
                        Err(error) => {
                            warn!(%error, "failed to query omnibox suggestions");
                        }
                    }
                }
            }
            UiAction::DownloadAction { id, action } => {
                self.handle_download_action(id, action);
                if self.ui_state.panel == Panel::Downloads {
                    self.refresh_panel_data();
                }
            }
            UiAction::DeleteHistory(url) => {
                if let Err(error) = lock_storage(&self.storage).delete_history(&url) {
                    warn!(%error, "failed to delete history entry");
                }
                self.refresh_panel_data();
            }
        }
    }

    fn apply_zoom(&mut self, requested: f32) {
        self.invalidate_pointer_hover();
        let next = sanitize_zoom(requested);
        if let Some(slot) = self.tabs.active_slot_mut() {
            slot.zoom = next;
        }
        self.ui_state.zoom = next;
        self.send_active(|tab_id| UiToEngine::SetZoom { tab_id, zoom: next });
    }

    fn select_tab_index(&mut self, idx: usize) {
        if idx >= self.tabs.slots.len() || idx == self.tabs.active {
            return;
        }
        let old_idx = self.tabs.active;
        let had_find = self.ui_state.find.is_some();
        if had_find && let Some(slot) = self.tabs.slots.get(old_idx) {
            let _ = slot.send(UiToEngine::ClearFind { tab_id: slot.id });
        }
        self.prepare_active_tab_change();
        self.tabs.select_tab(idx);
        self.mark_session_dirty();
    }

    fn close_tab_index(&mut self, idx: usize) {
        if idx >= self.tabs.slots.len() {
            return;
        }
        let was_active = idx == self.tabs.active;
        if was_active {
            self.prepare_active_tab_change();
        }
        let outcome = self.tabs.close_slot(idx);
        if outcome.emptied {
            self.ui_state.find = None;
            self.ui_state.panel = Panel::None;
            self.tabs.spawn_tab(None, None, false);
        }
        self.mark_session_dirty();
        mimalloc::collect(true);
    }

    // ------------------------------------------------------------------
    // Timers / polling
    // ------------------------------------------------------------------

    fn poll_downloads(&mut self, now: Instant) {
        if now.duration_since(self.last_download_poll) < DOWNLOAD_POLL_INTERVAL {
            return;
        }
        self.last_download_poll = now;
        let active = self.downloads.list_active();
        let mut hasher = DefaultHasher::new();
        for snapshot in &active {
            snapshot.id.0.hash(&mut hasher);
            snapshot.received_bytes.hash(&mut hasher);
            snapshot.total_bytes.hash(&mut hasher);
            snapshot.file_path.hash(&mut hasher);
        }
        let fingerprint = hasher.finish();
        let active_ids: HashSet<DownloadId> = active.iter().map(|item| item.id).collect();
        let finished: Vec<DownloadId> = self
            .download_owners
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id))
            .collect();
        for id in &finished {
            if let Some(tab_id) = self.download_owners.remove(id)
                && let Some(count) = self.tab_downloads.get_mut(&tab_id)
            {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.tab_downloads.remove(&tab_id);
                }
            }
        }
        let changed = fingerprint != self.last_download_fingerprint || !finished.is_empty();
        if changed {
            self.last_download_fingerprint = fingerprint;
            let count = active.len();
            self.ui_state.downloads_progress = if count > 0 {
                Some((count, count))
            } else {
                None
            };
            self.rebuild_chrome();
            self.request_redraw();
        }
        if self.ui_state.panel == Panel::Downloads && (changed || !active.is_empty()) {
            self.refresh_panel_data();
            self.rebuild_chrome();
            self.request_redraw();
        }
    }

    fn tab_suspend_eligible(&self, idx: usize) -> bool {
        if idx == self.tabs.active {
            return false;
        }
        let Some(slot) = self.tabs.slots.get(idx) else {
            return false;
        };
        if slot.worker.is_none() || slot.suspended || slot.suspending {
            return false;
        }
        if slot.pinned && !self.config.memory.suspend_pinned_tabs {
            return false;
        }
        if slot.url.scheme() == "about" || slot.loading {
            return false;
        }
        if self.tab_downloads.get(&slot.id).copied().unwrap_or(0) > 0 {
            return false;
        }
        true
    }

    fn run_lifecycle(&mut self, now: Instant) {
        if now.duration_since(self.last_lifecycle_check) < LIFECYCLE_INTERVAL {
            return;
        }
        self.last_lifecycle_check = now;

        // Warm trim (BackgroundWarm -> release tiles/frame buffers).
        let warm_after = Duration::from_secs(self.config.memory.tab_warm_trim_after_secs);
        let active = self.tabs.active;
        for idx in 0..self.tabs.slots.len() {
            if idx == active {
                continue;
            }
            let slot = &mut self.tabs.slots[idx];
            if slot.worker.is_none() || slot.suspended || slot.warm_trimmed || slot.loading {
                continue;
            }
            if now.duration_since(slot.last_active) >= warm_after {
                let tab_id = slot.id;
                slot.warm_trimmed = true;
                let _ = slot.send(UiToEngine::TrimMemory {
                    tab_id,
                    level: MemoryTrimLevel::Warm,
                });
            }
        }

        // Time-based suspend.
        let suspend_after = Duration::from_secs(self.config.memory.tab_suspend_after_secs);
        let mut to_suspend = Vec::new();
        for idx in 0..self.tabs.slots.len() {
            if !self.tab_suspend_eligible(idx) {
                continue;
            }
            if now.duration_since(self.tabs.slots[idx].last_active) >= suspend_after {
                to_suspend.push(idx);
            }
        }
        for idx in to_suspend {
            if self.tabs.suspend_slot(idx) {
                debug!(tab = idx, "suspending idle background tab");
            }
        }

        // Memory-pressure LRU suspend every 30 seconds.
        if now.duration_since(self.last_lru_check) >= LRU_INTERVAL {
            self.last_lru_check = now;
            let limit = self.config.memory.soft_limit_mb.saturating_mul(1024 * 1024);
            let mut total: u64 = 0;
            for slot in &self.tabs.slots {
                total = total.saturating_add(slot.last_memory.total_bytes() as u64);
                if let Some(frame) = &slot.frame {
                    total = total.saturating_add(frame.byte_len() as u64);
                }
            }
            if limit > 0 && total > limit {
                let mut candidates: Vec<(Instant, usize, u64)> = Vec::new();
                for idx in 0..self.tabs.slots.len() {
                    if !self.tab_suspend_eligible(idx) {
                        continue;
                    }
                    let slot = &self.tabs.slots[idx];
                    let mut estimated = slot.last_memory.total_bytes() as u64;
                    if let Some(frame) = &slot.frame {
                        estimated = estimated.saturating_add(frame.byte_len() as u64);
                    }
                    candidates.push((slot.last_active, idx, estimated));
                }
                candidates.sort_by_key(|(last_active, _, _)| *last_active);
                let mut suspended_any = false;
                for (_, idx, estimated) in candidates {
                    if total <= limit {
                        break;
                    }
                    if self.tabs.suspend_slot(idx) {
                        total = total.saturating_sub(estimated.max(1));
                        suspended_any = true;
                    }
                }
                if suspended_any {
                    self.net.trim_memory();
                    self.chrome_rasterizer.trim_memory();
                }
            }
        }
    }

    /// Drain queued worker events; returns `true` when a drain cap stopped
    /// with more events still queued.
    fn drain_worker_events(&mut self) -> bool {
        let workers = self.tabs.slots.iter().filter_map(|slot| {
            slot.worker
                .as_ref()
                .map(|worker| (&worker.events, &worker.commands))
        });
        let (events, more_pending) = drain_worker_queues(workers);
        for event in events {
            self.handle_engine_event(event);
        }
        self.register_worker_wakes();
        more_pending
    }

    // ------------------------------------------------------------------
    // Window events
    // ------------------------------------------------------------------

    fn handle_resize(&mut self, size: PhysicalSize<u32>) {
        self.flush_pending_scroll();
        let (maximized_or_fullscreen, monitor, decoration) = match &self.window {
            Some(window) => {
                let maximized = window.is_maximized();
                let fullscreen = window.fullscreen().is_some();
                let monitor = window
                    .current_monitor()
                    .map(|monitor| (monitor.size(), monitor.scale_factor()));
                let outer = window.outer_size();
                let inner = window.inner_size();
                let decoration = (
                    outer.width.saturating_sub(inner.width),
                    outer.height.saturating_sub(inner.height),
                );
                (maximized || fullscreen, monitor, decoration)
            }
            None => (false, None, (0, 0)),
        };
        let use_fallback = resize_uses_maximized_fallback(
            size,
            self.last_physical_size,
            maximized_or_fullscreen,
            self.last_maximized_or_fullscreen,
        );
        self.last_maximized_or_fullscreen = maximized_or_fullscreen;
        let logical = if use_fallback {
            let derived = monitor.and_then(|(monitor_size, monitor_scale)| {
                maximized_logical_size(monitor_size, monitor_scale, decoration)
            });
            match derived {
                Some((logical, scale)) => {
                    self.scale_factor = scale;
                    logical
                }
                None => {
                    if size.width == 0 || size.height == 0 {
                        return;
                    }
                    self.last_physical_size = Some(size);
                    let logical = size.to_logical::<f32>(f64::from(self.scale_factor));
                    Size::new(logical.width.max(1.0), logical.height.max(1.0))
                }
            }
        } else {
            if size.width == 0 || size.height == 0 {
                return;
            }
            self.last_physical_size = Some(size);
            let logical = size.to_logical::<f32>(f64::from(self.scale_factor));
            Size::new(logical.width.max(1.0), logical.height.max(1.0))
        };
        self.logical_size = logical;
        self.recompute_page_geometry(true);
    }

    fn handle_scale_change(&mut self, new_scale: f64) {
        self.flush_pending_scroll();
        self.scale_factor = sanitize_scale(new_scale as f32);
        // The `ScaleFactorChanged` payload is delivered before winit's
        // `inner_size()` reflects the new scale on some platforms. Keep the
        // previous logical size and let the following `Resized` reconcile it.
        self.recompute_page_geometry(true);
    }

    fn handle_cursor_moved(&mut self, position: PhysicalPosition<f64>) {
        self.flush_pending_input();
        let logical = position.to_logical::<f32>(f64::from(self.scale_factor));
        let point = Point::new(logical.x, logical.y);
        self.cursor_pos = Some(point);
        // macOS winit emits a duplicate CursorMoved before every MouseWheel.
        // Ignore unchanged positions so scrolling does not hit-test moving
        // content and trigger a full hover style recomputation per event.
        if !self.pointer_hover.note_cursor(point) {
            return;
        }
        let (_, chrome_changed) = self.ui.handle_pointer_move_ex(point, &mut self.ui_state);
        let page_hit = self.page_rect.contains(point) && !self.overlay_blocking();
        let in_chrome = self.point_in_chrome(point);
        let mut status_changed = false;
        if page_hit {
            let was_page_hover = self.page_hover;
            self.page_hover = true;
            let x = point.x - self.page_rect.x;
            let y = point.y - self.page_rect.y;
            let page_point = Point::new(x, y);
            let pointer_changed = self.pointer_hover.should_send_page_pointer(page_point);
            if !was_page_hover || pointer_changed {
                self.send_active(|tab_id| UiToEngine::PointerMove { tab_id, x, y });
            }
            self.set_cursor_icon(map_cursor(self.page_cursor));
        } else {
            self.pointer_hover.clear_page_pointer();
            if self.page_hover {
                self.page_hover = false;
                self.send_active(|tab_id| UiToEngine::PointerMove {
                    tab_id,
                    x: -1.0,
                    y: -1.0,
                });
                status_changed = self.ui_state.status_url.take().is_some();
            }
            self.set_cursor_icon(WinitCursorIcon::Default);
        }
        if chrome_changed || status_changed {
            self.rebuild_chrome();
            self.request_redraw();
        }
        self.cursor_in_chrome = in_chrome;
    }

    fn handle_scroll(&mut self, delta: MouseScrollDelta) {
        let Some(point) = self.cursor_pos else {
            return;
        };
        let (pixel_x, pixel_y) = scroll_delta_pixels(delta, self.scale_factor);
        let lines_y = pixel_y / SCROLL_LINE_PIXELS;
        if self.ui.handle_scroll(lines_y, &mut self.ui_state) {
            self.rebuild_chrome();
            self.request_redraw();
            return;
        }
        if !self.page_rect.contains(point) {
            return;
        }
        if let Some(slot) = self.tabs.slots.get(self.tabs.active) {
            let (delta_x, delta_y) = page_scroll_delta(pixel_x, pixel_y, slot.zoom);
            self.pending_scroll.push(slot.id, delta_x, delta_y);
        }
    }

    fn handle_mouse_input(
        &mut self,
        event_loop: &ActiveEventLoop,
        state: ElementState,
        button: WinitMouseButton,
    ) {
        let Some(point) = self.cursor_pos else {
            return;
        };
        self.flush_pending_input();
        let button_common = map_mouse_button(button);
        let page_rect = self.page_rect;
        let page_hit = page_rect.contains(point) && !self.overlay_blocking();
        match state {
            ElementState::Pressed => {
                let actions = self.ui.handle_pointer_down(
                    point,
                    button_common,
                    self.modifiers,
                    &mut self.ui_state,
                );
                let had_actions = !actions.is_empty();
                if had_actions {
                    self.handle_actions(event_loop, actions);
                } else {
                    // The UI may have blurred a widget even without emitting an
                    // action (e.g. clicking the page while find is focused).
                    self.rebuild_chrome();
                    self.request_redraw();
                }
                if self.quit {
                    return;
                }
                if page_hit && !had_actions {
                    let x = point.x - page_rect.x;
                    let y = point.y - page_rect.y;
                    let modifiers = self.modifiers;
                    self.page_pointer_down = true;
                    self.send_active(|tab_id| UiToEngine::PointerDown {
                        tab_id,
                        x,
                        y,
                        button: button_common,
                        modifiers,
                    });
                }
            }
            ElementState::Released => {
                let ui_actions = self.ui.handle_pointer_up(
                    point,
                    button_common,
                    self.modifiers,
                    &mut self.ui_state,
                );
                if !ui_actions.is_empty() {
                    self.handle_actions(event_loop, ui_actions);
                    if self.quit {
                        return;
                    }
                }
                if self.page_pointer_down {
                    self.page_pointer_down = false;
                    let x = point.x - page_rect.x;
                    let y = point.y - page_rect.y;
                    let modifiers = self.modifiers;
                    self.send_active(|tab_id| UiToEngine::PointerUp {
                        tab_id,
                        x,
                        y,
                        button: button_common,
                        modifiers,
                    });
                }
            }
        }
    }

    fn handle_keyboard(&mut self, event_loop: &ActiveEventLoop, event: &WinitKeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        self.flush_pending_input();
        let code = physical_code_string(&event.physical_key);
        let key = logical_key_string(&event.logical_key);
        let text = event
            .text
            .as_ref()
            .map(ToString::to_string)
            .filter(|value| !value.is_empty());
        let is_escape = key.eq_ignore_ascii_case("Escape") || code.eq_ignore_ascii_case("Escape");
        let key_event = KeyEvent::new(code, key, text.clone(), self.modifiers);
        if is_escape {
            self.ui.handle_pointer_cancel();
            self.rebuild_chrome();
            self.request_redraw();
        }
        let had_text_focus = self.ui_state.omnibox.focused
            || self.ui_state.find.as_ref().is_some_and(|find| find.focused);
        let paste_shortcut = is_paste_shortcut(&key_event, had_text_focus);
        let actions = self.ui.handle_key(&key_event, &mut self.ui_state);
        let had_actions = !actions.is_empty();

        if had_text_focus {
            // Editing keys (Backspace, arrows, Enter, ...) are handled by the
            // chrome UI; printable text is inserted via `handle_text`.
            let mut changed = false;
            if paste_shortcut && !had_actions {
                match browser_platform::clipboard::get_text() {
                    Ok(clipboard) if !clipboard.is_empty() => {
                        let text_actions = self.ui.handle_text(&clipboard, &mut self.ui_state);
                        if !text_actions.is_empty() {
                            self.handle_actions(event_loop, text_actions);
                            changed = true;
                        }
                    }
                    Ok(_) => {}
                    Err(error) => debug!(%error, "clipboard paste unavailable"),
                }
            }
            if let Some(text) = text.as_deref()
                && is_printable_text(text)
                && !self.modifiers.ctrl
                && !self.modifiers.meta
                && !self.modifiers.alt
            {
                let text_actions = self.ui.handle_text(text, &mut self.ui_state);
                if !text_actions.is_empty() {
                    self.handle_actions(event_loop, text_actions);
                    changed = true;
                }
            }
            if had_actions {
                self.handle_actions(event_loop, actions);
            } else if !changed {
                // Cursor/selection/suggestion changes still need a repaint.
                self.refresh_ui();
            }
            return;
        }

        self.handle_actions(event_loop, actions);
        if self.quit || had_actions {
            return;
        }

        let text = text.filter(|text| {
            is_printable_text(text)
                && !self.modifiers.ctrl
                && !self.modifiers.meta
                && !self.modifiers.alt
        });
        match text {
            Some(text) => {
                if key_is_space(&key_event) {
                    // Space both scrolls the page and inserts into focused
                    // inputs; the engine handles each case safely.
                    let key_clone = key_event.clone();
                    self.send_active(|tab_id| UiToEngine::KeyInput {
                        tab_id,
                        key: key_clone,
                    });
                    self.send_active(|tab_id| UiToEngine::TextInput { tab_id, text });
                } else {
                    self.send_active(|tab_id| UiToEngine::TextInput { tab_id, text });
                }
            }
            None => {
                self.send_active(|tab_id| UiToEngine::KeyInput {
                    tab_id,
                    key: key_event,
                });
            }
        }
    }

    fn handle_ime(&mut self, event_loop: &ActiveEventLoop, ime: &Ime) {
        self.flush_pending_input();
        let ui_text_focus = self.ui_state.omnibox.focused
            || self.ui_state.find.as_ref().is_some_and(|find| find.focused);
        match ime {
            Ime::Preedit(text, _) => {
                if ui_text_focus {
                    let value = if text.is_empty() {
                        None
                    } else {
                        Some(text.as_str())
                    };
                    self.ui.handle_ime_preedit(value, &mut self.ui_state);
                    self.rebuild_chrome();
                    self.request_redraw();
                }
            }
            Ime::Commit(text) => {
                if text.is_empty() {
                    return;
                }
                if ui_text_focus {
                    let actions = self.ui.handle_text(text, &mut self.ui_state);
                    self.handle_actions(event_loop, actions);
                } else {
                    let text = text.clone();
                    self.send_active(|tab_id| UiToEngine::TextInput { tab_id, text });
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    fn redraw(&mut self) {
        if !self.initialized {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        let logical = self.logical_size;
        let scale = self.scale_factor;
        let Some((pw, ph)) = physical_size(logical, scale) else {
            return;
        };
        self.ensure_chrome_cache(logical, scale);
        let base_bg = Palette::for_theme(self.ui.theme()).nav_bg;
        let (Some(nw), Some(nh)) = (NonZeroU32::new(pw), NonZeroU32::new(ph)) else {
            return;
        };
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        if self.surface_size != Some((pw, ph)) {
            if let Err(error) = surface.resize(nw, nh) {
                debug!(%error, "softbuffer surface resize failed");
                return;
            }
            self.surface_size = Some((pw, ph));
        }
        let mut buffer = match surface.buffer_mut() {
            Ok(buffer) => buffer,
            Err(error) => {
                debug!(%error, "softbuffer buffer_mut failed");
                return;
            }
        };
        let page_frame = self
            .tabs
            .slots
            .get(self.tabs.active)
            .and_then(|slot| slot.frame.as_ref())
            .filter(|frame| page_frame_matches_geometry(frame, self.page_rect, self.scale_factor));
        if !compose_into_u32_opaque_page(
            &mut buffer,
            logical,
            scale,
            self.page_rect,
            page_frame,
            &self.chrome_cache.regions,
            base_bg,
        ) {
            return;
        }
        window.pre_present_notify();
        if let Err(error) = buffer.present() {
            debug!(%error, "softbuffer present failed");
        }
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.initialized {
            return;
        }
        let size = self.cli.gui_window_size();
        let attributes = Window::default_attributes()
            .with_title(APP_NAME)
            .with_inner_size(LogicalSize::new(
                f64::from(size.width),
                f64::from(size.height),
            ))
            .with_min_inner_size(LogicalSize::new(320.0, 240.0));
        let window = match event_loop_create(event_loop, attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                error!(%error, "failed to create window");
                event_loop.exit();
                return;
            }
        };
        if let Err(error) = match_window_color_space(window.as_ref()) {
            warn!(%error, "failed to match window color space to deviceRGB");
        }
        let context = match SoftContext::new(window.clone()) {
            Ok(context) => context,
            Err(error) => {
                error!(%error, "failed to create softbuffer context");
                event_loop.exit();
                return;
            }
        };
        let surface = match Surface::new(&context, window.clone()) {
            Ok(surface) => surface,
            Err(error) => {
                error!(%error, "failed to create softbuffer surface");
                event_loop.exit();
                return;
            }
        };
        match MediaService::new() {
            Ok(mut service) => {
                if let Err(error) = service.attach_window(window.as_ref()) {
                    warn!(%error, "failed to attach media overlay to the window");
                }
                self.media = Some(service);
            }
            Err(error) => {
                warn!(%error, "media playback unavailable on the main thread");
            }
        }
        window.set_ime_allowed(true);
        self.last_maximized_or_fullscreen = window.is_maximized() || window.fullscreen().is_some();
        self.scale_factor = sanitize_scale(window.scale_factor() as f32);
        let physical = window.inner_size();
        self.last_physical_size = (physical.width > 0 && physical.height > 0).then_some(physical);
        self.logical_size = if physical.width > 0 && physical.height > 0 {
            let logical = physical.to_logical::<f32>(window.scale_factor());
            Size::new(logical.width.max(1.0), logical.height.max(1.0))
        } else {
            Size::new(size.width as f32, size.height as f32)
        };
        self.window = Some(window);
        self.context = Some(context);
        self.surface = Some(surface);
        self.surface_size = None;
        self.chrome_cache.dirty = true;
        self.initialized = true;
        self.page_rect = content_viewport(self.logical_size, false);
        if let Some(media) = self.media.as_mut() {
            media.set_page_rect(self.page_rect, self.scale_factor);
        }
        let viewport = page_viewport_size(self.page_rect);
        self.tabs.set_viewport(viewport, self.scale_factor);
        self.init_tabs();
        self.refresh_ui();
        self.register_worker_wakes();
        self.request_redraw();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.finish_exit_state();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if self.initialized {
                    self.handle_resize(size);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if self.initialized {
                    self.handle_scale_change(scale_factor);
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.initialized {
                    self.handle_cursor_moved(position);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.flush_pending_input();
                self.invalidate_pointer_hover();
                self.cursor_pos = None;
                self.page_pointer_down = false;
                self.ui.handle_pointer_cancel();
                if self.page_hover {
                    self.page_hover = false;
                    self.send_active(|tab_id| UiToEngine::PointerMove {
                        tab_id,
                        x: -1.0,
                        y: -1.0,
                    });
                }
                self.ui_state.status_url = None;
                self.cursor_in_chrome = false;
                let _ = self
                    .ui
                    .handle_pointer_move(Point::new(-1.0, -1.0), &mut self.ui_state);
                self.rebuild_chrome();
                self.request_redraw();
            }
            WindowEvent::Focused(false) => {
                self.invalidate_pointer_hover();
                self.ui.handle_pointer_cancel();
                self.rebuild_chrome();
                self.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.initialized {
                    self.handle_scroll(delta);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.initialized {
                    self.handle_mouse_input(event_loop, state, button);
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if self.initialized && !is_synthetic {
                    self.handle_keyboard(event_loop, &event);
                }
            }
            WindowEvent::Ime(ime) => {
                if self.initialized {
                    self.handle_ime(event_loop, &ime);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.update_modifiers(&modifiers);
            }
            WindowEvent::ThemeChanged(theme) if self.initialized => {
                self.handle_theme_changed(theme);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if !self.initialized {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        let now = Instant::now();
        self.register_worker_wakes();
        self.flush_pending_input();
        self.flush_hover_refresh(now);
        let more_worker_events = self.drain_worker_events();
        self.poll_media();
        self.poll_downloads(now);
        self.run_lifecycle(now);
        if self.session_dirty && now.duration_since(self.session_changed_at) >= SESSION_DEBOUNCE {
            self.persist_session();
        }
        let has_downloads = !self.download_owners.is_empty();
        let has_loading_tabs = self.tabs.slots.iter().any(|slot| slot.loading);
        let has_background_workers =
            self.tabs.slots.iter().enumerate().any(|(idx, slot)| {
                idx != self.tabs.active && slot.worker.is_some() && !slot.pinned
            });
        let session_due = self
            .session_dirty
            .then(|| self.session_changed_at + SESSION_DEBOUNCE);
        let has_active_media = self
            .media
            .as_ref()
            .is_some_and(MediaService::has_active_media);
        let next_wake = next_loop_wake(
            now,
            session_due,
            has_downloads,
            has_loading_tabs,
            has_background_workers,
            self.pointer_hover.refresh_deadline(),
            has_active_media,
        );
        if more_worker_events {
            // Caps stopped the drain with events still queued: re-poll
            // immediately instead of sleeping in `Wait`.
            event_loop.set_control_flow(ControlFlow::Poll);
        } else {
            match next_wake {
                Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
                None => event_loop.set_control_flow(ControlFlow::Wait),
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: AppEvent) {
        // Waking the loop is sufficient; `about_to_wait` drains worker events.
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(media) = self.media.as_mut() {
            media.shutdown();
        }
    }
}

fn event_loop_create(
    event_loop: &ActiveEventLoop,
    attributes: winit::window::WindowAttributes,
) -> Result<Window, winit::error::OsError> {
    event_loop.create_window(attributes)
}

impl App {
    fn update_modifiers(&mut self, modifiers: &WinitModifiers) {
        let state: ModifiersState = modifiers.state();
        self.modifiers = Modifiers::new(
            state.shift_key(),
            state.control_key(),
            state.alt_key(),
            state.super_key(),
        );
    }

    fn handle_theme_changed(&mut self, theme: WinitTheme) {
        if self.config.general.theme != ThemeMode::System {
            return;
        }
        let next = match theme {
            WinitTheme::Light => Theme::Light,
            WinitTheme::Dark => Theme::Dark,
        };
        if next == self.browsing_theme {
            return;
        }
        self.browsing_theme = next;
        self.ui.set_theme(next);
        self.tabs.prefers_dark = next == Theme::Dark;
        self.rebuild_chrome();
        self.request_redraw();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(media) = self.media.as_mut() {
            media.shutdown();
        }
        self.tabs.shutdown_all();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn next_loop_wake_is_wait_when_idle() {
        let now = Instant::now();
        assert_eq!(
            next_loop_wake(now, None, false, false, false, None, false),
            None,
            "idle active tab must block in ControlFlow::Wait"
        );
    }

    #[test]
    fn next_loop_wake_schedules_polling_and_session_retries() {
        let now = Instant::now();
        assert_eq!(
            next_loop_wake(now, None, true, false, false, None, false),
            Some(now + Duration::from_millis(ACTIVE_POLL_MS))
        );
        assert_eq!(
            next_loop_wake(now, None, false, true, false, None, false),
            Some(now + Duration::from_millis(ACTIVE_POLL_MS))
        );
        assert_eq!(
            next_loop_wake(now, None, false, false, true, None, false),
            Some(now + Duration::from_millis(IDLE_POLL_MS.max(1000)))
        );
        let due = now + Duration::from_millis(50);
        assert_eq!(
            next_loop_wake(now, Some(due), false, false, false, None, false),
            Some(due)
        );
        assert_eq!(
            next_loop_wake(now, Some(due), false, false, true, None, false),
            Some(due),
            "earlier session deadline wins over background polling"
        );
        let past = now.checked_sub(Duration::from_secs(1)).unwrap();
        assert_eq!(
            next_loop_wake(now, Some(past), false, false, false, None, false),
            Some(now + SESSION_DEBOUNCE),
            "past session deadline must retry after debounce, not spin"
        );
        let late = now + Duration::from_secs(10);
        assert_eq!(
            next_loop_wake(now, Some(late), true, false, false, None, false),
            Some(now + Duration::from_millis(ACTIVE_POLL_MS)),
            "active polling wins over a later session deadline"
        );
        let hover_due = now + HOVER_REFRESH_DEBOUNCE;
        assert_eq!(
            next_loop_wake(now, Some(late), false, false, false, Some(hover_due), false),
            Some(hover_due),
            "deferred hover refresh must wake the loop via WaitUntil"
        );
        assert_eq!(
            next_loop_wake(now, None, false, false, false, Some(now), false),
            Some(now),
            "already-due hover deadline never becomes a past WaitUntil"
        );
    }

    #[test]
    fn pointer_hover_tracker_dedupes_stationary_cursor_and_page_pointer() {
        let mut tracker = PointerHoverTracker::default();
        let point = Point::new(100.0, 200.0);
        assert!(tracker.note_cursor(point));
        assert!(!tracker.note_cursor(point));
        // Sub-epsilon jitter from winit scrollWheel CursorMoved duplicates is
        // ignored; accumulated drift beyond epsilon is processed.
        assert!(!tracker.note_cursor(Point::new(100.005, 199.995)));
        assert!(tracker.note_cursor(Point::new(100.02, 200.0)));
        assert!(tracker.note_cursor(point));

        assert!(tracker.should_send_page_pointer(Point::new(10.0, 20.0)));
        assert!(!tracker.should_send_page_pointer(Point::new(10.005, 20.0)));
        assert!(tracker.should_send_page_pointer(Point::new(11.0, 20.0)));
        tracker.clear_page_pointer();
        assert!(tracker.should_send_page_pointer(Point::new(11.0, 20.0)));
    }

    #[test]
    fn pointer_hover_tracker_debounces_refresh_and_cancels_on_movement() {
        let mut tracker = PointerHoverTracker::default();
        let now = Instant::now();
        let point = Point::new(50.0, 60.0);
        assert!(tracker.note_cursor(point));

        tracker.schedule_refresh(now);
        assert_eq!(
            tracker.refresh_deadline(),
            Some(now + HOVER_REFRESH_DEBOUNCE)
        );
        // A duplicate CursorMoved from a wheel event must not cancel the
        // pending refresh; a real movement must.
        assert!(!tracker.note_cursor(point));
        assert!(tracker.refresh_deadline().is_some());
        assert!(!tracker.take_due_refresh(now));
        assert!(tracker.take_due_refresh(now + HOVER_REFRESH_DEBOUNCE));
        assert!(!tracker.take_due_refresh(now + HOVER_REFRESH_DEBOUNCE));
        assert_eq!(tracker.refresh_deadline(), None);

        tracker.schedule_refresh(now);
        assert!(tracker.note_cursor(Point::new(55.0, 60.0)));
        assert_eq!(
            tracker.refresh_deadline(),
            None,
            "real pointer movement cancels the deferred refresh"
        );

        // Invalidating tracking (tab switch, resize, navigation, leave) clears
        // dedupe and refresh state so the next CursorMoved resends PointerMove.
        tracker.schedule_refresh(now);
        tracker.invalidate();
        assert_eq!(tracker.refresh_deadline(), None);
        assert!(tracker.note_cursor(Point::new(55.0, 60.0)));
        assert!(tracker.should_send_page_pointer(Point::new(5.0, 6.0)));
    }

    #[test]
    fn page_frame_geometry_validation_rejects_stale_frames() {
        let rect = Rect::new(0.0, 70.0, 800.0, 600.0);
        let frame = |w: u32, h: u32, scale: f32| {
            RenderedFrame::new(w, h, scale, vec![0; (w as usize) * (h as usize) * 4])
        };
        assert!(page_frame_matches_geometry(
            &frame(800, 600, 1.0),
            rect,
            1.0
        ));
        assert!(!page_frame_matches_geometry(
            &frame(640, 480, 1.0),
            rect,
            1.0
        ));
        assert!(!page_frame_matches_geometry(
            &frame(800, 600, 1.0),
            rect,
            2.0
        ));
        assert!(page_frame_matches_geometry(
            &frame(1600, 1200, 2.0),
            rect,
            2.0
        ));
        // Fractional logical viewport is ceiled before scaling, matching the
        // engine/rasterizer physical frame size.
        let fractional = Rect::new(0.0, 0.0, 10.2, 20.1);
        assert!(page_frame_matches_geometry(
            &frame(17, 32, 1.5),
            fractional,
            1.5
        ));
        assert!(!page_frame_matches_geometry(
            &frame(16, 32, 1.5),
            fractional,
            1.5
        ));
        let invalid = RenderedFrame::new(800, 600, 1.0, vec![0; 10]);
        assert!(!page_frame_matches_geometry(&invalid, rect, 1.0));
    }

    #[test]
    fn scroll_accumulator_combines_fractional_deltas() {
        let mut accumulator = ScrollAccumulator::default();
        accumulator.push(TabId(1), 1.25, -0.5);
        accumulator.push(TabId(1), 2.5, -1.75);
        assert_eq!(accumulator.take(), Some((TabId(1), 3.75, -2.25)));
        assert_eq!(accumulator.take(), None);
    }

    #[test]
    fn scroll_accumulator_resets_on_tab_change_and_ignores_zero() {
        let mut accumulator = ScrollAccumulator::default();
        accumulator.push(TabId(1), 10.0, 20.0);
        accumulator.push(TabId(2), 1.0, 2.0);
        assert_eq!(accumulator.take(), Some((TabId(2), 1.0, 2.0)));
        accumulator.push(TabId(3), 0.0, 0.0);
        assert_eq!(accumulator.take(), None);
        accumulator.push(TabId(3), f32::NAN, 1.0);
        assert_eq!(accumulator.take(), None);
    }

    #[test]
    fn maximized_fallback_uses_monitor_size_minus_decorations() {
        let derived = maximized_logical_size(PhysicalSize::new(1920, 1080), 1.5, (0, 30)).unwrap();
        assert!((derived.0.width - 1280.0).abs() < 0.01);
        assert!((derived.0.height - 700.0).abs() < 0.01);
        assert!((derived.1 - 1.5).abs() < f32::EPSILON);
        assert!(maximized_logical_size(PhysicalSize::new(0, 1080), 1.0, (0, 0)).is_none());
        assert!(maximized_logical_size(PhysicalSize::new(100, 100), 1.0, (200, 0)).is_none());
    }

    #[test]
    fn resize_fallback_detects_zero_or_unchanged_maximized_sizes() {
        // Zero-sized configure while maximized/fullscreen uses the fallback.
        assert!(resize_uses_maximized_fallback(
            PhysicalSize::new(0, 0),
            None,
            true,
            false,
        ));
        assert!(resize_uses_maximized_fallback(
            PhysicalSize::new(0, 0),
            Some(PhysicalSize::new(800, 600)),
            true,
            true,
        ));
        assert!(!resize_uses_maximized_fallback(
            PhysicalSize::new(0, 0),
            None,
            false,
            false,
        ));
        // Unchanged reported size is stale only on transition into maximize.
        assert!(resize_uses_maximized_fallback(
            PhysicalSize::new(800, 600),
            Some(PhysicalSize::new(800, 600)),
            true,
            false,
        ));
        assert!(!resize_uses_maximized_fallback(
            PhysicalSize::new(800, 600),
            Some(PhysicalSize::new(800, 600)),
            true,
            true,
        ));
        assert!(!resize_uses_maximized_fallback(
            PhysicalSize::new(800, 600),
            Some(PhysicalSize::new(800, 600)),
            false,
            false,
        ));
        // An explicit nonzero maximized configure is honored, not overridden.
        assert!(!resize_uses_maximized_fallback(
            PhysicalSize::new(1920, 997),
            Some(PhysicalSize::new(800, 600)),
            true,
            false,
        ));
        assert!(!resize_uses_maximized_fallback(
            PhysicalSize::new(1920, 997),
            Some(PhysicalSize::new(1920, 997)),
            true,
            true,
        ));
    }

    #[test]
    fn scroll_delta_pixels_matches_line_and_pixel_units() {
        assert_eq!(
            scroll_delta_pixels(MouseScrollDelta::LineDelta(1.0, -2.0), 2.0),
            (40.0, -80.0),
            "line deltas are logical and must not be scaled"
        );
        let pixel = PhysicalPosition::new(12.5, -30.0);
        assert_eq!(
            scroll_delta_pixels(MouseScrollDelta::PixelDelta(pixel), 1.0),
            (12.5, -30.0)
        );
        assert_eq!(
            scroll_delta_pixels(MouseScrollDelta::PixelDelta(pixel), 2.0),
            (6.25, -15.0),
            "macOS precise deltas arrive in physical px and convert to logical px"
        );
        assert_eq!(
            scroll_delta_pixels(MouseScrollDelta::PixelDelta(pixel), 0.0),
            (12.5, -30.0),
            "invalid scale factors fall back to 1.0"
        );
    }

    #[test]
    fn page_scroll_delta_divides_by_sanitized_zoom() {
        assert_eq!(page_scroll_delta(20.0, -40.0, 1.0), (-20.0, 40.0));
        assert_eq!(page_scroll_delta(20.0, -40.0, 2.0), (-10.0, 20.0));
        assert_eq!(page_scroll_delta(20.0, -40.0, 0.5), (-40.0, 80.0));
        assert_eq!(page_scroll_delta(20.0, -40.0, 0.0), (-20.0, 40.0));
        assert_eq!(page_scroll_delta(20.0, -40.0, f32::NAN), (-20.0, 40.0));
    }

    #[test]
    fn drain_worker_queues_reports_remaining_events_at_caps() {
        use std::sync::mpsc;

        fn title(tab: u64, n: usize) -> EngineToUi {
            EngineToUi::TitleChanged {
                tab_id: TabId(tab),
                title: format!("{n}"),
            }
        }

        // Exactly the per-worker cap: the queue is empty, so no re-poll.
        let (tx, rx) = mpsc::channel();
        let (commands, _command_rx) = mpsc::channel();
        for n in 0..WORKER_EVENT_DRAIN_CAP {
            tx.send(title(1, n)).unwrap();
        }
        let (events, more) = drain_worker_queues([(&rx, &commands)]);
        assert_eq!(events.len(), WORKER_EVENT_DRAIN_CAP);
        assert!(!more);

        // More than the per-worker cap: the cap stops draining with events
        // still queued, and the next pass drains the remainder.
        for n in 0..(WORKER_EVENT_DRAIN_CAP + 5) {
            tx.send(title(1, n)).unwrap();
        }
        let (events, more) = drain_worker_queues([(&rx, &commands)]);
        assert_eq!(events.len(), WORKER_EVENT_DRAIN_CAP + 1);
        assert!(more);
        let (events, more) = drain_worker_queues([(&rx, &commands)]);
        assert_eq!(events.len(), 4);
        assert!(!more);

        // Loop cap across workers: 17 workers with a full per-worker batch
        // each. The 17th worker is deferred to the next pass.
        let mut _senders = Vec::new();
        let mut receivers = Vec::new();
        let mut command_senders = Vec::new();
        let mut _command_receivers = Vec::new();
        for tab in 0..17 {
            let (tx, rx) = mpsc::channel();
            let (commands, command_rx) = mpsc::channel();
            for n in 0..WORKER_EVENT_DRAIN_CAP {
                tx.send(title(tab, n)).unwrap();
            }
            _senders.push(tx);
            receivers.push(rx);
            command_senders.push(commands);
            _command_receivers.push(command_rx);
        }
        let workers: Vec<_> = receivers.iter().zip(command_senders.iter()).collect();
        let (events, more) = drain_worker_queues(workers);
        assert_eq!(events.len(), WORKER_EVENT_LOOP_CAP);
        assert!(more);
        let workers: Vec<_> = receivers.iter().zip(command_senders.iter()).collect();
        let (events, more) = drain_worker_queues(workers);
        assert_eq!(events.len(), WORKER_EVENT_DRAIN_CAP);
        assert!(!more);

        // Exact loop cap with one extra event queued in the last worker:
        // the first pass drains 1024 events and must report the remainder.
        let mut _senders = Vec::new();
        let mut receivers = Vec::new();
        let mut command_senders = Vec::new();
        let mut _command_receivers = Vec::new();
        for tab in 0..16 {
            let (tx, rx) = mpsc::channel();
            let (commands, command_rx) = mpsc::channel();
            let count = if tab == 15 {
                WORKER_EVENT_DRAIN_CAP + 1
            } else {
                WORKER_EVENT_DRAIN_CAP
            };
            for n in 0..count {
                tx.send(title(tab, n)).unwrap();
            }
            _senders.push(tx);
            receivers.push(rx);
            command_senders.push(commands);
            _command_receivers.push(command_rx);
        }
        let workers: Vec<_> = receivers.iter().zip(command_senders.iter()).collect();
        let (events, more) = drain_worker_queues(workers);
        assert_eq!(events.len(), WORKER_EVENT_LOOP_CAP);
        assert!(more, "event queued at the exact loop cap must be reported");
        let workers: Vec<_> = receivers.iter().zip(command_senders.iter()).collect();
        let (events, more) = drain_worker_queues(workers);
        assert_eq!(events.len(), 1);
        assert!(!more);
    }

    #[test]
    fn resolve_gui_input_keeps_missing_path_like_inputs_local() {
        let search = "https://search.example/?q={query}";
        let missing = "/tmp/browser-gui-definitely-missing-12345.html";
        let url = resolve_gui_input(missing, search);
        assert_eq!(url.scheme(), "file");
        assert_eq!(
            url.to_file_path().unwrap(),
            PathBuf::from(missing),
            "missing absolute path must become a file URL, not a search"
        );

        let relative = resolve_gui_input("./browser-gui-missing-xyz.html", search);
        assert_eq!(relative.scheme(), "file");
        assert!(relative.path().ends_with("browser-gui-missing-xyz.html"));

        let tilde = resolve_gui_input("~/browser-gui-missing-xyz.html", search);
        assert_eq!(tilde.scheme(), "file");
        assert!(tilde.path().ends_with("browser-gui-missing-xyz.html"));

        let drive = resolve_gui_input("C:\\browser-gui-missing-xyz.html", search);
        assert_eq!(drive.scheme(), "file");

        let existing =
            std::env::temp_dir().join(format!("browser-gui-existing-{}.html", std::process::id()));
        std::fs::write(&existing, "<title>existing</title>").unwrap();
        let url = resolve_gui_input(&existing.to_string_lossy(), search);
        assert_eq!(url.scheme(), "file");
        assert_eq!(
            url.to_file_path().unwrap(),
            std::fs::canonicalize(&existing).unwrap()
        );
        let _ = std::fs::remove_file(&existing);

        let searched = resolve_gui_input("rust browser", search);
        assert_eq!(searched.host_str(), Some("search.example"));
        let direct = resolve_gui_input("https://example.com/x", search);
        assert_eq!(direct.as_str(), "https://example.com/x");
    }

    #[test]
    fn resolve_gui_input_preserves_file_fragments() {
        let search = "https://search.example/?q={query}";
        let existing =
            std::env::temp_dir().join(format!("browser-gui-fragment-{}.html", std::process::id()));
        std::fs::write(&existing, "<title>existing</title>").unwrap();
        let url = resolve_gui_input(&format!("{}#second", existing.to_string_lossy()), search);
        assert_eq!(url.scheme(), "file");
        assert_eq!(url.fragment(), Some("second"));
        assert_eq!(
            url.to_file_path().unwrap(),
            std::fs::canonicalize(&existing).unwrap()
        );
        let _ = std::fs::remove_file(&existing);

        // Missing path-like input with a fragment must stay local, not search.
        let missing = "/tmp/browser-gui-definitely-missing-12345.html#second";
        let url = resolve_gui_input(missing, search);
        assert_eq!(url.scheme(), "file");
        assert_eq!(url.host_str(), None);
        assert_eq!(url.path(), "/tmp/browser-gui-definitely-missing-12345.html");
        assert_eq!(url.fragment(), Some("second"));
        let relative = resolve_gui_input("./browser-gui-missing-xyz.html#frag", search);
        assert_eq!(relative.scheme(), "file");
        assert!(relative.path().ends_with("browser-gui-missing-xyz.html"));
        assert_eq!(relative.fragment(), Some("frag"));

        let file_url = resolve_gui_input("file:///tmp/other.html#third", search);
        assert_eq!(file_url.as_str(), "file:///tmp/other.html#third");
        assert_eq!(file_url.fragment(), Some("third"));
        let searched = resolve_gui_input("rust browser", search);
        assert_eq!(searched.host_str(), Some("search.example"));
    }

    #[test]
    fn cancelled_load_failure_keeps_zero_progress() {
        assert_eq!(load_failed_progress(&LoadError::Cancelled), 0.0);
        assert_eq!(load_failed_progress(&LoadError::Blocked), 1.0);
        assert_eq!(load_failed_progress(&LoadError::Timeout), 1.0);
        assert_eq!(load_failed_progress(&LoadError::Other("x".into())), 1.0);
    }

    #[test]
    fn paste_shortcut_requires_text_focus_and_primary_modifier() {
        let primary = browser_ui::primary_modifiers();
        let primary_v = KeyEvent::new("KeyV", "v", None, primary);
        assert!(is_paste_shortcut(&primary_v, true));
        assert!(!is_paste_shortcut(&primary_v, false));
        let plain_v = KeyEvent::new("KeyV", "v", Some("v".into()), Modifiers::NONE);
        assert!(!is_paste_shortcut(&plain_v, true));
        let primary_alt_v = KeyEvent::new(
            "KeyV",
            "v",
            None,
            Modifiers {
                alt: true,
                ..primary
            },
        );
        assert!(!is_paste_shortcut(&primary_alt_v, true));
        let primary_c = KeyEvent::new("KeyC", "c", None, primary);
        assert!(!is_paste_shortcut(&primary_c, true));
    }

    #[test]
    fn effective_js_enabled_supports_file_pages() {
        let mut config = Config::default();
        config.javascript.mode = JsMode::Allowlist;
        let storage = Mutex::new(Storage::open_in_memory().unwrap());
        let file_url = Url::parse("file:///tmp/local.html").unwrap();
        assert!(!effective_js_enabled(&config, &storage, &file_url));
        storage
            .lock()
            .unwrap()
            .set_js_enabled("file://", Some(true))
            .unwrap();
        assert!(effective_js_enabled(&config, &storage, &file_url));

        config.javascript.mode = JsMode::Enabled;
        storage
            .lock()
            .unwrap()
            .set_js_enabled("file://", Some(false))
            .unwrap();
        assert!(!effective_js_enabled(&config, &storage, &file_url));
    }

    #[test]
    fn subtract_rect_partitions_without_overlap() {
        let piece = PhysicalRect {
            x0: 0,
            y0: 0,
            x1: 10,
            y1: 10,
        };
        let cut = PhysicalRect {
            x0: 3,
            y0: 4,
            x1: 7,
            y1: 8,
        };
        let pieces = subtract_rect(piece, cut);
        assert!(!pieces.is_empty());
        let area: u32 = pieces.iter().map(|r| (r.x1 - r.x0) * (r.y1 - r.y0)).sum();
        assert_eq!(area, 100 - 16);
        for a in &pieces {
            for b in &pieces {
                if a != b {
                    let disjoint = a.x1 <= b.x0 || b.x1 <= a.x0 || a.y1 <= b.y0 || b.y1 <= a.y0;
                    assert!(disjoint, "pieces overlap: {a:?} {b:?}");
                }
            }
            let overlaps_cut = a.x1 > cut.x0 && cut.x1 > a.x0 && a.y1 > cut.y0 && cut.y1 > a.y0;
            assert!(!overlaps_cut, "piece intersects cut: {a:?}");
        }
        assert_eq!(subtract_rect(piece, cut), pieces);
        let outside = PhysicalRect {
            x0: 20,
            y0: 20,
            x1: 30,
            y1: 30,
        };
        assert_eq!(subtract_rect(piece, outside), vec![piece]);
    }

    fn test_ui_state() -> UiState {
        let mut state = UiState::new();
        state.tabs = vec![
            TabInfo::new(TabId(1), "Rust", "https://rust-lang.org/"),
            TabInfo::new(TabId(2), "Example Domain", "https://example.com/"),
        ];
        state.active_tab = Some(TabId(1));
        state.omnibox.text = "https://example.com/".to_string();
        state.omnibox.cursor = state.omnibox.char_len();
        state.security = SecurityState::Secure;
        state
    }

    fn assert_regions_match_fresh(cache: &ChromeOverlayCache, dl: &DisplayList, scale: f32) {
        let mut fresh = Rasterizer::new();
        for region in &cache.regions {
            let frame = fresh.render_region_pixels(
                dl,
                (region.x, region.y),
                (region.width, region.height),
                Point::ZERO,
                scale,
                Color::TRANSPARENT,
            );
            assert_eq!(
                region.pixels, frame.pixels,
                "region ({}, {}) pixels differ from a fresh render",
                region.x, region.y
            );
        }
    }

    #[test]
    fn chrome_cache_reuses_all_regions_when_content_unchanged() {
        let logical = Size::new(1024.0, 768.0);
        let mut ui = BrowserUi::new(Theme::Light);
        let state = test_ui_state();
        let mut text = browser_gfx::TextEngine::new();
        let mut rasterizer = Rasterizer::new();
        let mut cache = ChromeOverlayCache {
            dirty: true,
            ..ChromeOverlayCache::default()
        };
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        let initial_regions = cache.regions.len() as u64;
        assert!(initial_regions > 0);
        assert_eq!(cache.rasterized_regions, initial_regions);
        assert_eq!(cache.reused_regions, 0);
        let pointers: Vec<usize> = cache
            .regions
            .iter()
            .map(|region| region.pixels.as_ptr() as usize)
            .collect();
        let pixels: Vec<Vec<u8>> = cache
            .regions
            .iter()
            .map(|region| region.pixels.clone())
            .collect();

        // Rebuilding identical chrome content reuses every region (and its
        // pixel allocation) without rasterizing anything.
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, initial_regions);
        assert_eq!(cache.reused_regions, initial_regions);
        assert_eq!(
            cache
                .regions
                .iter()
                .map(|region| region.pixels.as_ptr() as usize)
                .collect::<Vec<_>>(),
            pointers
        );
        assert_eq!(
            cache
                .regions
                .iter()
                .map(|region| region.pixels.clone())
                .collect::<Vec<_>>(),
            pixels
        );
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // A clean cache skips the signature scan entirely.
        cache.dirty = false;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.reused_regions, initial_regions);
        assert_eq!(cache.rasterized_regions, initial_regions);
    }

    #[test]
    fn chrome_cache_status_hover_only_rerasterizes_affected_region() {
        let logical = Size::new(1024.0, 768.0);
        let mut ui = BrowserUi::new(Theme::Light);
        let mut state = test_ui_state();
        let mut text = browser_gfx::TextEngine::new();
        let mut rasterizer = Rasterizer::new();
        let mut cache = ChromeOverlayCache {
            dirty: true,
            ..ChromeOverlayCache::default()
        };
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        let base_regions = cache.regions.len();
        assert_eq!(base_regions, 1, "only the top bars are occupied initially");
        let top_ptr = cache.regions[0].pixels.as_ptr() as usize;
        let top_rect = cache.regions[0].clone();
        let rasterized = cache.rasterized_regions;
        let reused = cache.reused_regions;

        // Hover URL appears: only the new status region is rasterized; the
        // top bars region is reused with its existing pixel buffer.
        state.status_url = Some("https://example.com/some/hovered/link".to_string());
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), base_regions + 1);
        assert_eq!(cache.rasterized_regions, rasterized + 1);
        assert_eq!(cache.reused_regions, reused + base_regions as u64);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_eq!(cache.regions[0], top_rect);
        assert_regions_match_fresh(&cache, &dl, 1.0);
        let status_ptr = cache.regions[1].pixels.as_ptr() as usize;
        let status_pixels = cache.regions[1].pixels.clone();

        // Different status text with the same box size only re-rasterizes the
        // status region.
        state.status_url = Some("https://example.com/other/hovered/link".to_string());
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), base_regions + 1);
        assert_eq!(cache.rasterized_regions, rasterized + 2);
        assert_eq!(cache.reused_regions, reused + base_regions as u64 + 1);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_ne!(cache.regions[1].pixels.as_ptr() as usize, status_ptr);
        assert_ne!(cache.regions[1].pixels, status_pixels);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Editing the omnibox (top bars) leaves the status region cached.
        let status_ptr = cache.regions[1].pixels.as_ptr() as usize;
        state.omnibox.text = "https://other.example/".to_string();
        state.omnibox.cursor = state.omnibox.char_len();
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), base_regions + 1);
        assert_eq!(cache.rasterized_regions, rasterized + 3);
        assert_eq!(cache.reused_regions, reused + base_regions as u64 + 2);
        assert_ne!(
            cache.regions[0].pixels.as_ptr() as usize,
            top_ptr,
            "top bars region should be re-rasterized after an omnibox edit"
        );
        assert_eq!(cache.regions[1].pixels.as_ptr() as usize, status_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);
        let edited_top_ptr = cache.regions[0].pixels.as_ptr() as usize;

        // Clearing the hover URL removes the status region and reuses the top
        // bars without rasterizing anything.
        state.status_url = None;
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), base_regions);
        assert_eq!(cache.rasterized_regions, rasterized + 3);
        assert_eq!(cache.reused_regions, reused + base_regions as u64 + 3);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, edited_top_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);
    }

    #[test]
    fn chrome_cache_find_bar_only_rerasterizes_its_region() {
        let logical = Size::new(1024.0, 768.0);
        let mut ui = BrowserUi::new(Theme::Light);
        let mut state = test_ui_state();
        let mut text = browser_gfx::TextEngine::new();
        let mut rasterizer = Rasterizer::new();
        let mut cache = ChromeOverlayCache {
            dirty: true,
            ..ChromeOverlayCache::default()
        };
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), 1);
        let top_ptr = cache.regions[0].pixels.as_ptr() as usize;
        let rasterized = cache.rasterized_regions;
        let reused = cache.reused_regions;

        // Opening the find bar adds one full-width region below the top bars.
        state.find = Some(browser_ui::FindUiState::new());
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), 2);
        assert_eq!(cache.rasterized_regions, rasterized + 1);
        assert_eq!(cache.reused_regions, reused + 1);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);
        let find_ptr = cache.regions[1].pixels.as_ptr() as usize;

        // Typing in the find query only re-rasterizes the find bar region.
        if let Some(find) = state.find.as_mut() {
            find.query = "example".to_string();
            find.cursor = find.query.chars().count();
            find.total = 3;
            find.current = 1;
        }
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), 2);
        assert_eq!(cache.rasterized_regions, rasterized + 2);
        assert_eq!(cache.reused_regions, reused + 2);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_ne!(cache.regions[1].pixels.as_ptr() as usize, find_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Closing the find bar drops its region and keeps the top bars cached.
        state.find = None;
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len(), 1);
        assert_eq!(cache.rasterized_regions, rasterized + 2);
        assert_eq!(cache.reused_regions, reused + 3);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);
    }

    #[test]
    fn chrome_cache_theme_resize_and_scale_invalidate_all_regions() {
        let logical = Size::new(1024.0, 768.0);
        let mut ui = BrowserUi::new(Theme::Light);
        let mut state = test_ui_state();
        state.status_url = Some("https://example.com/hover".to_string());
        let mut text = browser_gfx::TextEngine::new();
        let mut rasterizer = Rasterizer::new();
        let mut cache = ChromeOverlayCache {
            dirty: true,
            ..ChromeOverlayCache::default()
        };
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        let count = cache.regions.len() as u64;
        assert!(count >= 2);
        let rasterized = cache.rasterized_regions;
        let reused = cache.reused_regions;

        // Theme change invalidates every region.
        ui.set_theme(Theme::Dark);
        let dl = ui.build_display_list_arc(&state, logical, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, rasterized + count);
        assert_eq!(cache.reused_regions, reused);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Logical resize invalidates every region.
        let resized = Size::new(800.0, 600.0);
        let dl = ui.build_display_list_arc(&state, resized, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            resized,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        let resized_count = cache.regions.len() as u64;
        assert_eq!(cache.rasterized_regions, rasterized + count + resized_count);
        assert_eq!(cache.reused_regions, reused);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // DPI scale change invalidates every region and scales physical rects.
        let dl = ui.build_display_list_arc(&state, resized, &mut text);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            resized,
            2.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(
            cache.rasterized_regions,
            rasterized + count + resized_count + resized_count
        );
        assert_eq!(cache.reused_regions, reused);
        assert!(
            cache.regions[0].height >= 140,
            "2x scale should double the physical top bar height: {:?}",
            cache.regions[0]
        );
        assert_regions_match_fresh(&cache, &dl, 2.0);

        // Invalid geometry clears the cache rather than retaining stale pixels.
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            Size::ZERO,
            2.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert!(cache.regions.is_empty());
        assert!(cache.keys.is_empty());
    }

    #[test]
    fn chrome_incremental_rebuild_skips_unchanged_state_and_reuses_regions() {
        let logical = Size::new(1024.0, 768.0);
        let mut ui = BrowserUi::new(Theme::Light);
        let mut state = test_ui_state();
        let mut text = browser_gfx::TextEngine::new();
        let mut rasterizer = Rasterizer::new();
        let mut cache = ChromeOverlayCache {
            dirty: true,
            ..ChromeOverlayCache::default()
        };

        let dl = ui
            .build_display_list_if_changed_arc(&state, logical, &mut text)
            .expect("first build must produce a display list");
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        let initial_regions = cache.regions.len() as u64;
        assert!(initial_regions > 0);
        let initial_rasterized = cache.rasterized_regions;
        let initial_reused = cache.reused_regions;
        let top_ptr = cache.regions[0].pixels.as_ptr() as usize;

        // Unchanged state: no display-list rebuild, no layer rebuild, cache
        // stays clean and performs no signature scan or rasterization.
        let layers = ui.build_stats().layer_rebuilds;
        assert!(
            ui.build_display_list_if_changed_arc(&state, logical, &mut text)
                .is_none()
        );
        assert_eq!(ui.build_stats().layer_rebuilds, layers);
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, initial_rasterized);
        assert_eq!(cache.reused_regions, initial_reused);

        // Repeated identical hover-URL event is also a no-op.
        state.status_url = Some("https://example.com/hovered".to_string());
        let dl = ui
            .build_display_list_if_changed_arc(&state, logical, &mut text)
            .expect("status change rebuilds the status layer");
        assert_eq!(ui.build_stats().layer_rebuilds, layers + 1);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len() as u64, initial_regions + 1);
        assert_eq!(cache.rasterized_regions, initial_rasterized + 1);
        assert_eq!(cache.reused_regions, initial_reused + initial_regions);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        let status_layers = ui.build_stats().layer_rebuilds;
        let status_rasterized = cache.rasterized_regions;
        let status_reused = cache.reused_regions;
        state.status_url = Some("https://example.com/hovered".to_string());
        assert!(
            ui.build_display_list_if_changed_arc(&state, logical, &mut text)
                .is_none()
        );
        assert_eq!(ui.build_stats().layer_rebuilds, status_layers);
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, status_rasterized);
        assert_eq!(cache.reused_regions, status_reused);

        // A different hover URL rebuilds only the status layer and
        // re-rasterizes only the status region.
        state.status_url = Some("https://example.com/other".to_string());
        let dl = ui
            .build_display_list_if_changed_arc(&state, logical, &mut text)
            .expect("status text change rebuilds the status layer");
        assert_eq!(ui.build_stats().layer_rebuilds, status_layers + 1);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, status_rasterized + 1);
        assert_eq!(cache.reused_regions, status_reused + initial_regions);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Tab title change rebuilds only the tab strip layer; the top bars
        // region is re-rasterized once while the status region is reused.
        let before_tabs = ui.build_stats().layer_rebuilds;
        let before_rasterized = cache.rasterized_regions;
        let before_reused = cache.reused_regions;
        state.tabs[0].title = "Rust Language".to_string();
        let dl = ui
            .build_display_list_if_changed_arc(&state, logical, &mut text)
            .expect("tab title change rebuilds the tab strip layer");
        assert_eq!(ui.build_stats().layer_rebuilds, before_tabs + 1);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, before_rasterized + 1);
        assert_eq!(cache.reused_regions, before_reused + 1);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Find bar opens: only the find layer rebuilds and only the new find
        // region is rasterized.
        let before_find = ui.build_stats().layer_rebuilds;
        let before_rasterized = cache.rasterized_regions;
        let before_reused = cache.reused_regions;
        state.find = Some(FindUiState::new());
        let dl = ui
            .build_display_list_if_changed_arc(&state, logical, &mut text)
            .expect("opening the find bar rebuilds the find layer");
        assert_eq!(ui.build_stats().layer_rebuilds, before_find + 1);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len() as u64, initial_regions + 2);
        assert_eq!(cache.rasterized_regions, before_rasterized + 1);
        assert_eq!(cache.reused_regions, before_reused + 2);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // The cached display list equals a fresh rebuild for the same state.
        let mut fresh = BrowserUi::new(Theme::Light);
        let mut fresh_text = browser_gfx::TextEngine::new();
        let fresh_dl = fresh.build_display_list_arc(&state, logical, &mut fresh_text);
        assert_eq!(dl, fresh_dl);
        assert_eq!(ui.layout(), fresh.layout());

        // Theme change rebuilds every layer and invalidates all regions.
        let all_layers = ui.build_stats().layer_rebuilds;
        let region_count = cache.regions.len() as u64;
        let rasterized = cache.rasterized_regions;
        ui.set_theme(Theme::Dark);
        let dl = ui
            .build_display_list_if_changed_arc(&state, logical, &mut text)
            .expect("theme change rebuilds all layers");
        assert_eq!(ui.build_stats().layer_rebuilds, all_layers + 7);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, rasterized + region_count);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Logical resize rebuilds every layer and invalidates all regions.
        let resized = Size::new(800.0, 600.0);
        let all_layers = ui.build_stats().layer_rebuilds;
        let rasterized = cache.rasterized_regions;
        let dl = ui
            .build_display_list_if_changed_arc(&state, resized, &mut text)
            .expect("resize rebuilds all layers");
        assert_eq!(ui.build_stats().layer_rebuilds, all_layers + 7);
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            resized,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        let resized_regions = cache.regions.len() as u64;
        assert_eq!(cache.rasterized_regions, rasterized + resized_regions);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Scale change invalidates all regions (display list is scale-free).
        let rasterized = cache.rasterized_regions;
        cache.dirty = true;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            resized,
            2.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(
            cache.rasterized_regions,
            rasterized + cache.regions.len() as u64
        );
        assert_regions_match_fresh(&cache, &dl, 2.0);
    }

    #[test]
    fn chrome_refresh_reuses_arc_and_skips_region_work_until_changed() {
        let logical = Size::new(1024.0, 768.0);
        let mut ui = BrowserUi::new(Theme::Light);
        let mut state = test_ui_state();
        let mut text = browser_gfx::TextEngine::new();
        let mut rasterizer = Rasterizer::new();
        let mut cache = ChromeOverlayCache::default();
        let mut chrome_dl: Option<Arc<DisplayList>> = None;

        refresh_chrome_display_list(
            &mut ui,
            &state,
            logical,
            &mut text,
            &mut chrome_dl,
            &mut cache.dirty,
        );
        assert!(cache.dirty, "first chrome build marks the overlay dirty");
        let first = chrome_dl.as_ref().unwrap().clone();
        update_chrome_cache(
            &mut cache,
            &ui,
            &first,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert!(!cache.dirty);
        let regions = cache.regions.len() as u64;
        assert!(regions > 0);
        let rasterized = cache.rasterized_regions;
        let reused = cache.reused_regions;
        let top_ptr = cache.regions[0].pixels.as_ptr() as usize;

        // Unchanged state: no layer rebuild, same Arc, cache stays clean and
        // update_chrome_cache returns before any region signature scan.
        refresh_chrome_display_list(
            &mut ui,
            &state,
            logical,
            &mut text,
            &mut chrome_dl,
            &mut cache.dirty,
        );
        assert!(!cache.dirty);
        assert!(Arc::ptr_eq(&first, chrome_dl.as_ref().unwrap()));
        assert_eq!(ui.build_stats().layer_rebuilds, 7);
        let dl = chrome_dl.as_ref().unwrap().clone();
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, rasterized);
        assert_eq!(cache.reused_regions, reused);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        drop(dl);
        drop(first);

        // Hover URL change: only the status layer rebuilds and is spliced into
        // the same combined-list allocation (the helper drops the old Arc).
        state.status_url = Some("https://example.com/hovered".to_string());
        let before_ptr = Arc::as_ptr(chrome_dl.as_ref().unwrap());
        refresh_chrome_display_list(
            &mut ui,
            &state,
            logical,
            &mut text,
            &mut chrome_dl,
            &mut cache.dirty,
        );
        assert!(cache.dirty);
        assert_eq!(Arc::as_ptr(chrome_dl.as_ref().unwrap()), before_ptr);
        assert_eq!(ui.build_stats().layer_rebuilds, 8);
        let dl = chrome_dl.as_ref().unwrap().clone();
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.regions.len() as u64, regions + 1);
        assert_eq!(cache.rasterized_regions, rasterized + 1);
        assert_eq!(cache.reused_regions, reused + regions);
        assert_eq!(cache.regions[0].pixels.as_ptr() as usize, top_ptr);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Pixel parity against a fresh UI build for the same state.
        let mut fresh = BrowserUi::new(Theme::Light);
        let mut fresh_text = browser_gfx::TextEngine::new();
        let fresh_dl = fresh.build_display_list_arc(&state, logical, &mut fresh_text);
        assert_eq!(*dl, *fresh_dl);
        assert_eq!(ui.layout(), fresh.layout());
        let mut fresh_rasterizer = Rasterizer::new();
        for region in &cache.regions {
            let frame = fresh_rasterizer.render_region_pixels(
                &fresh_dl,
                (region.x, region.y),
                (region.width, region.height),
                Point::ZERO,
                1.0,
                Color::TRANSPARENT,
            );
            assert_eq!(region.pixels, frame.pixels);
        }

        // Theme change rebuilds every layer and invalidates every region.
        ui.set_theme(Theme::Dark);
        refresh_chrome_display_list(
            &mut ui,
            &state,
            logical,
            &mut text,
            &mut chrome_dl,
            &mut cache.dirty,
        );
        assert!(cache.dirty);
        assert_eq!(ui.build_stats().layer_rebuilds, 8 + 7);
        let dl = chrome_dl.as_ref().unwrap().clone();
        let region_count = cache.regions.len() as u64;
        let rasterized = cache.rasterized_regions;
        let reused = cache.reused_regions;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            logical,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, rasterized + region_count);
        assert_eq!(cache.reused_regions, reused);
        assert_regions_match_fresh(&cache, &dl, 1.0);

        // Logical resize rebuilds every layer and invalidates every region.
        let resized = Size::new(800.0, 600.0);
        refresh_chrome_display_list(
            &mut ui,
            &state,
            resized,
            &mut text,
            &mut chrome_dl,
            &mut cache.dirty,
        );
        assert!(cache.dirty);
        assert_eq!(ui.build_stats().layer_rebuilds, 8 + 7 + 7);
        let dl = chrome_dl.as_ref().unwrap().clone();
        let region_count = cache.regions.len() as u64;
        let rasterized = cache.rasterized_regions;
        let reused = cache.reused_regions;
        update_chrome_cache(
            &mut cache,
            &ui,
            &dl,
            resized,
            1.0,
            ui.theme(),
            &mut rasterizer,
        );
        assert_eq!(cache.rasterized_regions, rasterized + region_count);
        assert_eq!(cache.reused_regions, reused);
        assert_regions_match_fresh(&cache, &dl, 1.0);
        let mut fresh = BrowserUi::new(Theme::Dark);
        let fresh_dl = fresh.build_display_list_arc(&state, resized, &mut fresh_text);
        assert_eq!(*dl, *fresh_dl);
        assert_eq!(ui.layout(), fresh.layout());
    }

    #[test]
    fn chrome_region_signature_covers_paint_inputs_and_ignores_other_regions() {
        let top = PhysicalRect {
            x0: 0,
            y0: 0,
            x1: 100,
            y1: 100,
        };
        let bottom = PhysicalRect {
            x0: 0,
            y0: 200,
            x1: 100,
            y1: 300,
        };
        let rect = Rect::new(10.0, 10.0, 40.0, 20.0);
        let base_fill = DisplayItem::FillRect {
            rect,
            color: Color::rgb(10, 20, 30),
            border_radius: BorderRadii::ZERO,
        };
        let mut list = DisplayList::new();
        list.push(base_fill.clone());
        let sig_top = chrome_region_signature(&list, top, 1.0);
        let sig_bottom = chrome_region_signature(&list, bottom, 1.0);
        assert_eq!(sig_top, chrome_region_signature(&list, top, 1.0));

        // Unrelated item in another region does not affect the top signature.
        list.push(DisplayItem::FillRect {
            rect: Rect::new(10.0, 210.0, 20.0, 20.0),
            color: Color::rgb(200, 100, 50),
            border_radius: BorderRadii::ZERO,
        });
        assert_eq!(sig_top, chrome_region_signature(&list, top, 1.0));
        assert_ne!(sig_bottom, chrome_region_signature(&list, bottom, 1.0));

        // Color change.
        let mut changed = DisplayList::new();
        changed.push(DisplayItem::FillRect {
            rect,
            color: Color::rgb(11, 20, 30),
            border_radius: BorderRadii::ZERO,
        });
        assert_ne!(sig_top, chrome_region_signature(&changed, top, 1.0));

        // Text content and style change.
        let style = browser_gfx::TextStyle::default();
        let text_item = |value: &str, style: &browser_gfx::TextStyle| DisplayItem::DrawText {
            origin: Point::new(12.0, 24.0),
            text: Arc::from(value),
            style: Arc::new(style.clone()),
        };
        let mut with_text = DisplayList::new();
        with_text.push(text_item("hello", &style));
        let text_sig = chrome_region_signature(&with_text, top, 1.0);
        let mut other_text = DisplayList::new();
        other_text.push(text_item("world", &style));
        assert_ne!(text_sig, chrome_region_signature(&other_text, top, 1.0));
        let mut colored_style = style.clone();
        colored_style.color = Color::rgb(255, 0, 0);
        let mut colored_text = DisplayList::new();
        colored_text.push(text_item("hello", &colored_style));
        assert_ne!(text_sig, chrome_region_signature(&colored_text, top, 1.0));

        // Image id and sampling change.
        let mut image = DisplayList::new();
        image.push(DisplayItem::DrawImage {
            dest: rect,
            image_id: ImageId(1),
            sampling: browser_gfx::ImageSampling::Linear,
        });
        let image_sig = chrome_region_signature(&image, top, 1.0);
        let mut image2 = DisplayList::new();
        image2.push(DisplayItem::DrawImage {
            dest: rect,
            image_id: ImageId(2),
            sampling: browser_gfx::ImageSampling::Linear,
        });
        assert_ne!(image_sig, chrome_region_signature(&image2, top, 1.0));
        let mut image3 = DisplayList::new();
        image3.push(DisplayItem::DrawImage {
            dest: rect,
            image_id: ImageId(1),
            sampling: browser_gfx::ImageSampling::Nearest,
        });
        assert_ne!(image_sig, chrome_region_signature(&image3, top, 1.0));

        // Clip, transform and opacity context changes.
        let mut clipped = DisplayList::new();
        clipped.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 30.0, 30.0),
            border_radius: BorderRadii::ZERO,
        });
        clipped.push(base_fill.clone());
        clipped.push(DisplayItem::PopClip);
        let clip_sig = chrome_region_signature(&clipped, top, 1.0);
        let mut clipped2 = DisplayList::new();
        clipped2.push(DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 20.0, 30.0),
            border_radius: BorderRadii::ZERO,
        });
        clipped2.push(base_fill.clone());
        clipped2.push(DisplayItem::PopClip);
        assert_ne!(clip_sig, chrome_region_signature(&clipped2, top, 1.0));

        let mut transformed = DisplayList::new();
        transformed.push(DisplayItem::PushTransform {
            matrix: Affine2D::translate(5.0, 0.0),
        });
        transformed.push(base_fill.clone());
        transformed.push(DisplayItem::PopTransform);
        let transform_sig = chrome_region_signature(&transformed, top, 1.0);
        let mut transformed2 = DisplayList::new();
        transformed2.push(DisplayItem::PushTransform {
            matrix: Affine2D::translate(6.0, 0.0),
        });
        transformed2.push(base_fill.clone());
        transformed2.push(DisplayItem::PopTransform);
        assert_ne!(
            transform_sig,
            chrome_region_signature(&transformed2, top, 1.0)
        );

        let mut faded = DisplayList::new();
        faded.push(DisplayItem::PushOpacity { alpha: 0.5 });
        faded.push(base_fill.clone());
        faded.push(DisplayItem::PopOpacity);
        let opacity_sig = chrome_region_signature(&faded, top, 1.0);
        let mut faded2 = DisplayList::new();
        faded2.push(DisplayItem::PushOpacity { alpha: 0.75 });
        faded2.push(base_fill);
        faded2.push(DisplayItem::PopOpacity);
        assert_ne!(opacity_sig, chrome_region_signature(&faded2, top, 1.0));
    }
}
