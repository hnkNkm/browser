//! Main-thread media playback service (AVFoundation on macOS).
//!
//! The tab engine workers never touch AVFoundation. They send plain
//! [`MediaCommand`] values through `browser-common` IPC and receive
//! [`MediaEventKind`] notifications; `browser-app` owns this service on the
//! main thread, applies commands, polls player state and positions an
//! `AVPlayerLayer` over the page's `<video>` box.
//!
//! macOS-only FFI is confined to the `macos` submodule below; the rest of
//! `browser-platform` keeps `#![deny(unsafe_code)]`. See
//! `docs/adr/0009-media-playback.md`.

use browser_common::media::MediaEventKind;
use browser_common::{MediaCapabilities, TabId};

/// Error returned when the media service cannot be created or attached.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// AVFoundation/AppKit media objects must be created on the main thread.
    #[error("media service must be used on the main thread")]
    NotMainThread,
    /// No media backend exists on this platform/build.
    #[error("media playback is not supported on this platform")]
    Unsupported,
    /// The window's native handle is unavailable.
    #[error("window handle unavailable: {0}")]
    Handle(#[from] raw_window_handle::HandleError),
    /// The native window handle is not an AppKit view.
    #[error("window handle is not an AppKit view")]
    UnsupportedHandle,
    /// The AppKit view has no backing layer.
    #[error("AppKit view is not layer-backed")]
    MissingLayer,
    /// The media URL could not be parsed.
    #[error("invalid media URL: {0}")]
    InvalidUrl(String),
}

/// Event emitted by [`MediaService::poll`]/[`MediaService::command`] for a
/// tab engine worker.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaNotification {
    pub tab_id: TabId,
    pub media_id: u64,
    pub event: MediaEventKind,
}

/// Codec/container capabilities of the platform media backend.
pub fn capabilities() -> MediaCapabilities {
    #[cfg(target_os = "macos")]
    {
        MediaCapabilities::AVFOUNDATION
    }
    #[cfg(not(target_os = "macos"))]
    {
        MediaCapabilities::NONE
    }
}

/// Whether this build has a working media backend.
pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

#[cfg(target_os = "macos")]
mod macos {
    //! AVFoundation/CoreAnimation FFI confinement for media playback.
    //!
    //! `browser-platform` keeps `#![deny(unsafe_code)]`; the scoped
    //! `#[allow(unsafe_code)]` below covers only this module. Every
    //! `AVPlayer`/`AVPlayerItem`/`AVPlayerLayer`/`CALayer` call is main-thread
    //! only (`MediaService::new` captures a `MainThreadMarker` and the service
    //! is `!Send` through it); the raw `NSView` pointer is only dereferenced in
    //! `attach_window`, which requires a live `HasWindowHandle` borrow and a
    //! main-thread marker.
    #![allow(unsafe_code)]

    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use browser_common::media::{MediaCommand, MediaEventKind, MediaKind};
    use browser_common::{Rect, TabId};
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    use objc2_av_foundation::{
        AVLayerVideoGravityResizeAspect, AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerLayer,
    };
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_media::CMTime;
    use objc2_foundation::{NSString, NSURL};
    use objc2_quartz_core::CALayer;
    use raw_window_handle::{AppKitWindowHandle, HasWindowHandle, RawWindowHandle};

    use super::{MediaError, MediaNotification};

    /// Minimum interval between throttled `timeupdate` notifications.
    const TIMEUPDATE_INTERVAL: Duration = Duration::from_millis(180);

    struct MediaEntry {
        item: Retained<AVPlayerItem>,
        player: Retained<AVPlayer>,
        layer: Option<Retained<AVPlayerLayer>>,
        rect: Rect,
        layout_visible: bool,
        ready: bool,
        failed: bool,
        duration_ms: u64,
        width: u32,
        height: u32,
        wants_play: bool,
        playing_emitted: bool,
        looped: bool,
        rate: f32,
        pending_seek: Option<(u64, Instant)>,
        ended: bool,
        last_time_ms: u64,
        last_timeupdate: Instant,
    }

    impl MediaEntry {
        fn destroy(&mut self) {
            // SAFETY: `player`/`layer`/`item` are retained AVFoundation objects
            // created on the main thread; `pause` and layer removal are safe
            // while the objects are alive.
            unsafe {
                self.player.pause();
            }
            if let Some(layer) = self.layer.take() {
                layer.removeFromSuperlayer();
            }
        }
    }

    pub struct MediaService {
        mtm: MainThreadMarker,
        root_layer: Option<Retained<CALayer>>,
        container: Option<Retained<CALayer>>,
        page_rect: Rect,
        scale: f32,
        active_tab: Option<TabId>,
        entries: HashMap<(TabId, u64), MediaEntry>,
    }

    impl MediaService {
        pub fn new() -> Result<Self, MediaError> {
            let mtm = MainThreadMarker::new().ok_or(MediaError::NotMainThread)?;
            Ok(Self {
                mtm,
                root_layer: None,
                container: None,
                page_rect: Rect::ZERO,
                scale: 1.0,
                active_tab: None,
                entries: HashMap::new(),
            })
        }

        pub fn attach_window<W: HasWindowHandle + ?Sized>(
            &mut self,
            window: &W,
        ) -> Result<(), MediaError> {
            let handle = window.window_handle()?;
            let RawWindowHandle::AppKit(AppKitWindowHandle { ns_view, .. }) = handle.as_raw()
            else {
                return Err(MediaError::UnsupportedHandle);
            };
            // SAFETY: `ns_view` is the live NSView owned by the AppKit window
            // behind `window` (winit retains it for the duration of this
            // borrow). `self.mtm` proves this runs on the main thread and the
            // borrow is confined to this function.
            let view: &NSView = unsafe { ns_view.cast::<NSView>().as_ref() };
            view.setWantsLayer(true);
            let root_layer = view.layer().ok_or(MediaError::MissingLayer)?;
            let container = CALayer::new();
            container.setAnchorPoint(CGPoint::new(0.0, 0.0));
            container.setGeometryFlipped(true);
            container.setMasksToBounds(true);
            container.setHidden(true);
            root_layer.addSublayer(&container);
            self.root_layer = Some(root_layer);
            self.container = Some(container);
            self.apply_geometry();
            Ok(())
        }

        pub fn set_page_rect(&mut self, rect: Rect, scale: f32) {
            self.page_rect = sanitize_rect(rect);
            self.scale = if scale.is_finite() && scale > 0.0 {
                scale.clamp(0.25, 8.0)
            } else {
                1.0
            };
            self.apply_geometry();
        }

        pub fn set_active_tab(&mut self, tab_id: Option<TabId>) {
            if self.active_tab == tab_id {
                return;
            }
            self.active_tab = tab_id;
            self.apply_geometry();
        }

        pub fn set_layout(&mut self, tab_id: TabId, media_id: u64, rect: Rect, visible: bool) {
            let Some(entry) = self.entries.get_mut(&(tab_id, media_id)) else {
                return;
            };
            entry.rect = sanitize_rect(rect);
            entry.layout_visible = visible;
            self.apply_entry_geometry(tab_id, media_id);
        }

        pub fn command(
            &mut self,
            tab_id: TabId,
            media_id: u64,
            command: MediaCommand,
        ) -> Vec<MediaNotification> {
            let key = (tab_id, media_id);
            let mut out = Vec::new();
            match command {
                MediaCommand::Destroy => {
                    if let Some(mut entry) = self.entries.remove(&key) {
                        entry.destroy();
                    }
                }
                MediaCommand::Load {
                    url,
                    kind,
                    volume,
                    muted,
                    looped,
                    rate,
                } => {
                    if let Some(mut old) = self.entries.remove(&key) {
                        old.destroy();
                    }
                    let Some(nsurl) = nsurl_from_str(&url) else {
                        out.push(MediaNotification {
                            tab_id,
                            media_id,
                            event: MediaEventKind::Error {
                                code: 4,
                                message: format!("invalid media URL: {url}"),
                            },
                        });
                        return out;
                    };
                    // SAFETY: AVPlayerItem/AVPlayer/AVPlayerLayer are created
                    // on the main thread (`self.mtm`). `nsurl` is a valid
                    // NSURL; the player and item are retained by the entry.
                    let (item, player, layer) = unsafe {
                        let item = AVPlayerItem::playerItemWithURL(&nsurl, self.mtm);
                        let player = AVPlayer::playerWithPlayerItem(Some(&item), self.mtm);
                        player.setVolume(clamp_volume(volume));
                        player.setMuted(muted);
                        let layer = if kind == MediaKind::Video {
                            let layer = AVPlayerLayer::playerLayerWithPlayer(Some(&player));
                            if let Some(gravity) = AVLayerVideoGravityResizeAspect {
                                layer.setVideoGravity(gravity);
                            }
                            layer.setAnchorPoint(CGPoint::new(0.0, 0.0));
                            layer.setGeometryFlipped(true);
                            layer.setHidden(true);
                            if let Some(container) = self.container.as_ref() {
                                container.addSublayer(&layer);
                            }
                            Some(layer)
                        } else {
                            None
                        };
                        (item, player, layer)
                    };
                    let entry = MediaEntry {
                        item,
                        player,
                        layer,
                        rect: Rect::ZERO,
                        layout_visible: false,
                        ready: false,
                        failed: false,
                        duration_ms: 0,
                        width: 0,
                        height: 0,
                        wants_play: false,
                        playing_emitted: false,
                        looped,
                        rate: sanitize_rate(rate),
                        pending_seek: None,
                        ended: false,
                        last_time_ms: 0,
                        last_timeupdate: Instant::now(),
                    };
                    self.entries.insert(key, entry);
                    self.apply_entry_geometry(tab_id, media_id);
                }
                MediaCommand::Play => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.wants_play = true;
                        if entry.ended {
                            entry.ended = false;
                            seek_exact(&entry.player, 0.0);
                            entry.pending_seek = Some((0, Instant::now()));
                        }
                        if entry.ready && !entry.failed {
                            start_playback(entry);
                        }
                    }
                }
                MediaCommand::Pause => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.wants_play = false;
                        entry.playing_emitted = false;
                        // SAFETY: `player` is retained and created on main thread.
                        unsafe {
                            entry.player.pause();
                        }
                    }
                }
                MediaCommand::Seek { time_ms } => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        let target = if entry.duration_ms > 0 {
                            time_ms.min(entry.duration_ms)
                        } else {
                            time_ms
                        };
                        entry.ended = false;
                        entry.pending_seek = Some((target, Instant::now()));
                        seek_exact(&entry.player, target as f64 / 1000.0);
                    }
                }
                MediaCommand::SetVolume { volume } => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        // SAFETY: `player` is retained and created on main thread.
                        unsafe {
                            entry.player.setVolume(clamp_volume(volume));
                        }
                    }
                }
                MediaCommand::SetMuted { muted } => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        // SAFETY: `player` is retained and created on main thread.
                        unsafe {
                            entry.player.setMuted(muted);
                        }
                    }
                }
                MediaCommand::SetLoop { looped } => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.looped = looped;
                    }
                }
                MediaCommand::SetRate { rate } => {
                    if let Some(entry) = self.entries.get_mut(&key) {
                        entry.rate = sanitize_rate(rate);
                        // SAFETY: `player` is retained and created on main thread.
                        let playing = unsafe { entry.player.rate() } > 0.001;
                        if entry.ready && !entry.failed && entry.wants_play && playing {
                            // SAFETY: `player` is retained and created on main thread.
                            unsafe {
                                entry.player.setRate(entry.rate);
                            }
                        }
                    }
                }
            }
            out
        }

        pub fn poll(&mut self) -> Vec<MediaNotification> {
            let mut keys: Vec<(TabId, u64)> = self.entries.keys().copied().collect();
            keys.sort_by_key(|(tab, id)| (tab.0, *id));
            let now = Instant::now();
            let mut out = Vec::new();
            for key in keys {
                let Some(entry) = self.entries.get_mut(&key) else {
                    continue;
                };
                let (tab_id, media_id) = key;
                let mut push = |event: MediaEventKind| {
                    out.push(MediaNotification {
                        tab_id,
                        media_id,
                        event,
                    });
                };
                if entry.failed {
                    continue;
                }
                if !entry.ready {
                    // SAFETY: item/player are retained main-thread objects.
                    let status = unsafe { entry.item.status() };
                    if status == AVPlayerItemStatus::ReadyToPlay {
                        // SAFETY: main-thread AVPlayerItem accessors.
                        let duration_ms = unsafe {
                            let seconds = entry.item.duration().seconds();
                            if seconds.is_finite() && seconds > 0.0 {
                                (seconds * 1000.0).round().min(u64::MAX as f64) as u64
                            } else {
                                0
                            }
                        };
                        // SAFETY: main-thread AVPlayerItem accessor.
                        let size = unsafe { entry.item.presentationSize() };
                        let width = if size.width.is_finite() && size.width > 0.0 {
                            size.width.round().min(u32::MAX as f64) as u32
                        } else {
                            0
                        };
                        let height = if size.height.is_finite() && size.height > 0.0 {
                            size.height.round().min(u32::MAX as f64) as u32
                        } else {
                            0
                        };
                        entry.ready = true;
                        entry.duration_ms = duration_ms;
                        entry.width = width;
                        entry.height = height;
                        push(MediaEventKind::Ready {
                            duration_ms,
                            width,
                            height,
                        });
                        if entry.wants_play {
                            start_playback(entry);
                        }
                    } else if status == AVPlayerItemStatus::Failed {
                        entry.failed = true;
                        // SAFETY: main-thread AVPlayerItem accessor.
                        let message = unsafe {
                            entry
                                .item
                                .error()
                                .map(|err| err.localizedDescription().to_string())
                                .unwrap_or_else(|| "media failed to load".to_string())
                        };
                        push(MediaEventKind::Error { code: 4, message });
                        continue;
                    } else {
                        continue;
                    }
                }
                if entry.failed || !entry.ready {
                    continue;
                }
                // SAFETY: main-thread AVPlayer accessors.
                let (current_ms, rate) = unsafe {
                    let seconds = entry.player.currentTime().seconds();
                    let current_ms = if seconds.is_finite() && seconds > 0.0 {
                        (seconds * 1000.0).round().min(u64::MAX as f64) as u64
                    } else {
                        0
                    };
                    (current_ms, entry.player.rate())
                };
                if let Some((target, issued)) = entry.pending_seek {
                    let close = (current_ms as i64 - target as i64).abs() <= 100;
                    let timed_out = now.duration_since(issued) >= Duration::from_millis(600);
                    if close || timed_out {
                        entry.pending_seek = None;
                        entry.last_time_ms = current_ms;
                        entry.last_timeupdate = now;
                        push(MediaEventKind::Seeked {
                            time_ms: current_ms,
                        });
                    } else {
                        continue;
                    }
                }
                let at_end = entry.duration_ms > 0
                    && current_ms.saturating_add(120) >= entry.duration_ms
                    && rate.abs() < 0.001;
                if entry.wants_play && at_end && !entry.ended {
                    if entry.looped {
                        // SAFETY: main-thread player; seek to zero and resume.
                        seek_exact(&entry.player, 0.0);
                        unsafe {
                            entry.player.setRate(entry.rate);
                        }
                        entry.pending_seek = Some((0, now));
                        entry.last_time_ms = 0;
                        entry.last_timeupdate = now;
                        entry.playing_emitted = true;
                        continue;
                    }
                    entry.ended = true;
                    entry.wants_play = false;
                    entry.playing_emitted = false;
                    entry.last_time_ms = entry.duration_ms;
                    push(MediaEventKind::TimeUpdate {
                        time_ms: entry.duration_ms,
                    });
                    push(MediaEventKind::Ended);
                    continue;
                }
                if entry.wants_play && rate > 0.001 && !entry.playing_emitted {
                    entry.playing_emitted = true;
                    push(MediaEventKind::Playing);
                }
                if current_ms != entry.last_time_ms
                    && (now.duration_since(entry.last_timeupdate) >= TIMEUPDATE_INTERVAL
                        || !entry.wants_play)
                {
                    entry.last_time_ms = current_ms;
                    entry.last_timeupdate = now;
                    push(MediaEventKind::TimeUpdate {
                        time_ms: current_ms,
                    });
                }
            }
            out
        }

        /// Whether the native `AVPlayerLayer` reports its first video frame
        /// ready for display (false for audio-only items / before readiness).
        pub fn video_ready_for_display(&self, tab_id: TabId, media_id: u64) -> Option<bool> {
            let entry = self.entries.get(&(tab_id, media_id))?;
            let layer = entry.layer.as_ref()?;
            // SAFETY: main-thread AVPlayerLayer accessor.
            Some(unsafe { layer.isReadyForDisplay() })
        }

        /// Current native overlay layer frame (in page-viewport-relative
        /// logical pixels) and hidden state. Used by the smoke harness and
        /// diagnostics to verify scroll/resize geometry tracking.
        pub fn video_layer_geometry(&self, tab_id: TabId, media_id: u64) -> Option<(Rect, bool)> {
            let entry = self.entries.get(&(tab_id, media_id))?;
            let layer = entry.layer.as_ref()?;
            let frame = layer.frame();
            let hidden = layer.isHidden();
            Some((
                Rect::new(
                    frame.origin.x as f32,
                    frame.origin.y as f32,
                    frame.size.width as f32,
                    frame.size.height as f32,
                ),
                hidden,
            ))
        }

        pub fn has_active_media(&self) -> bool {
            self.entries.values().any(|entry| {
                (!entry.ready && !entry.failed) || entry.wants_play || entry.pending_seek.is_some()
            })
        }

        pub fn retain_tabs(&mut self, tabs: &[TabId]) {
            let stale: Vec<(TabId, u64)> = self
                .entries
                .keys()
                .copied()
                .filter(|(tab, _)| !tabs.contains(tab))
                .collect();
            for key in stale {
                if let Some(mut entry) = self.entries.remove(&key) {
                    entry.destroy();
                }
            }
        }

        pub fn shutdown(&mut self) {
            for (_, mut entry) in self.entries.drain() {
                entry.destroy();
            }
            if let Some(container) = self.container.take() {
                container.removeFromSuperlayer();
            }
            self.root_layer = None;
        }

        fn apply_geometry(&mut self) {
            let Some(root_layer) = self.root_layer.as_ref() else {
                return;
            };
            let Some(container) = self.container.as_ref() else {
                return;
            };
            let page = self.page_rect;
            let empty = page.width <= 0.0 || page.height <= 0.0;
            container.setHidden(empty);
            if empty {
                return;
            }
            let root_bounds = root_layer.bounds();
            let root_flipped = root_layer.isGeometryFlipped();
            let x = page.x as f64;
            let y = if root_flipped {
                page.y as f64
            } else {
                root_bounds.size.height - page.y as f64 - page.height as f64
            };
            let frame = CGRect::new(
                CGPoint::new(x, y),
                CGSize::new(page.width as f64, page.height as f64),
            );
            container.setFrame(frame);
            container.setContentsScale(self.scale as f64);
            let keys: Vec<(TabId, u64)> = self.entries.keys().copied().collect();
            for key in keys {
                self.apply_entry_geometry(key.0, key.1);
            }
        }

        fn apply_entry_geometry(&mut self, tab_id: TabId, media_id: u64) {
            let page = self.page_rect;
            let active = self.active_tab == Some(tab_id);
            let scale = self.scale as f64;
            let Some(entry) = self.entries.get_mut(&(tab_id, media_id)) else {
                return;
            };
            let Some(layer) = entry.layer.as_ref() else {
                return;
            };
            let rect = entry.rect;
            let inside = rect.x + rect.width > 0.0
                && rect.y + rect.height > 0.0
                && rect.x < page.width
                && rect.y < page.height
                && rect.width > 0.0
                && rect.height > 0.0;
            let visible = entry.layout_visible && active && inside && !entry.failed;
            layer.setHidden(!visible);
            if visible {
                let frame = CGRect::new(
                    CGPoint::new(rect.x as f64, rect.y as f64),
                    CGSize::new(rect.width as f64, rect.height as f64),
                );
                layer.setFrame(frame);
                layer.setContentsScale(scale);
            }
        }
    }

    fn seek_exact(player: &AVPlayer, seconds: f64) {
        // SAFETY: `player` is a retained main-thread AVPlayer; CMTime values
        // are constructed from finite seconds. Zero tolerances request a
        // sample-accurate seek so `currentTime` matches the requested value.
        unsafe {
            let time = CMTime::with_seconds(seconds, 600);
            let zero = CMTime::with_seconds(0.0, 600);
            player.seekToTime_toleranceBefore_toleranceAfter(time, zero, zero);
        }
    }

    fn start_playback(entry: &mut MediaEntry) {
        entry.ended = false;
        // SAFETY: `player` is a retained main-thread AVPlayer; rate is finite
        // and positive.
        unsafe {
            if (entry.rate - 1.0).abs() < 0.001 {
                entry.player.play();
            } else {
                entry.player.setRate(entry.rate);
            }
        }
    }

    fn nsurl_from_str(url: &str) -> Option<Retained<NSURL>> {
        let trimmed = url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !(lower.starts_with("file:")
            || lower.starts_with("http:")
            || lower.starts_with("https:"))
        {
            return None;
        }
        let ns_string = NSString::from_str(trimmed);
        NSURL::URLWithString(&ns_string)
    }

    fn sanitize_rect(rect: Rect) -> Rect {
        let sanitize = |value: f32| {
            if value.is_finite() {
                value.clamp(-1_000_000.0, 1_000_000.0)
            } else {
                0.0
            }
        };
        Rect::new(
            sanitize(rect.x),
            sanitize(rect.y),
            sanitize(rect.width).max(0.0),
            sanitize(rect.height).max(0.0),
        )
    }

    fn clamp_volume(volume: f32) -> f32 {
        if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    fn sanitize_rate(rate: f32) -> f32 {
        if rate.is_finite() && rate > 0.0 {
            rate.clamp(0.05, 16.0)
        } else {
            1.0
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::MediaService;

#[cfg(not(target_os = "macos"))]
mod stub {
    use browser_common::media::{MediaCommand, MediaEventKind};
    use browser_common::{Rect, TabId};
    use raw_window_handle::HasWindowHandle;

    use super::{MediaError, MediaNotification};

    pub struct MediaService;

    impl MediaService {
        pub fn new() -> Result<Self, MediaError> {
            Ok(Self)
        }

        pub fn attach_window<W: HasWindowHandle + ?Sized>(
            &mut self,
            _window: &W,
        ) -> Result<(), MediaError> {
            Ok(())
        }

        pub fn set_page_rect(&mut self, _rect: Rect, _scale: f32) {}

        pub fn set_active_tab(&mut self, _tab_id: Option<TabId>) {}

        pub fn set_layout(&mut self, _tab_id: TabId, _media_id: u64, _rect: Rect, _visible: bool) {}

        pub fn command(
            &mut self,
            tab_id: TabId,
            media_id: u64,
            command: MediaCommand,
        ) -> Vec<MediaNotification> {
            if matches!(command, MediaCommand::Load { .. }) {
                vec![MediaNotification {
                    tab_id,
                    media_id,
                    event: MediaEventKind::Error {
                        code: 4,
                        message: "media playback is not supported on this platform".to_string(),
                    },
                }]
            } else {
                Vec::new()
            }
        }

        pub fn poll(&mut self) -> Vec<MediaNotification> {
            Vec::new()
        }

        pub fn video_ready_for_display(&self, _tab_id: TabId, _media_id: u64) -> Option<bool> {
            None
        }

        pub fn video_layer_geometry(&self, _tab_id: TabId, _media_id: u64) -> Option<(Rect, bool)> {
            None
        }

        pub fn has_active_media(&self) -> bool {
            false
        }

        pub fn retain_tabs(&mut self, _tabs: &[TabId]) {}
    }
}

#[cfg(not(target_os = "macos"))]
pub use stub::MediaService;
