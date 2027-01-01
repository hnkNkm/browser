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
use browser_common::{MediaCapabilities, Rect, Size, TabId};

/// Frame of the page-clipping container layer in root-layer coordinates.
///
/// `page_rect` is in top-left-origin window logical points and `root_size` is
/// the root layer's bounds size. Winit's flipped `NSView` gives the root layer
/// top-left-origin coordinates (`root_flipped == true`); a plain AppKit
/// `NSView` layer uses bottom-left-origin coordinates.
pub(crate) fn container_frame(page_rect: Rect, root_size: Size, root_flipped: bool) -> Rect {
    let y = if root_flipped {
        page_rect.y
    } else {
        root_size.height - page_rect.y - page_rect.height
    };
    Rect::new(page_rect.x, y, page_rect.width, page_rect.height)
}

/// Whether the page container must be geometry-flipped so its sublayers use
/// top-left-origin page coordinates.
///
/// `CALayer.geometryFlipped` is relative to the superlayer: flip the container
/// only when the root layer is not already flipped. Flipping both mirrors
/// every video layer vertically inside the page rect.
pub(crate) fn container_geometry_flipped(root_flipped: bool) -> bool {
    !root_flipped
}

/// Whether a page-viewport-relative video rect is at least partially inside
/// the page viewport. The container's `masksToBounds` clips partial overlap.
pub(crate) fn rect_visible_in_page(rect: Rect, page_size: Size) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && rect.x + rect.width > 0.0
        && rect.y + rect.height > 0.0
        && rect.x < page_size.width
        && rect.y < page_size.height
}

/// Expected top-left-origin window rect of a video layer positioned at `rect`
/// inside the page viewport `page_rect`. Used by diagnostics and tests to
/// verify the container/layer transform chain.
pub fn window_rect_for_layer(page_rect: Rect, rect: Rect) -> Rect {
    Rect::new(
        page_rect.x + rect.x,
        page_rect.y + rect.y,
        rect.width,
        rect.height,
    )
}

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
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use browser_common::media::{MediaCommand, MediaEventKind, MediaKind, MseStreamKind};
    use browser_common::{Rect, Size, TabId};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::NSView;
    use objc2_av_foundation::{
        AVLayerVideoGravityResizeAspect, AVMediaTypeAudio, AVMediaTypeVideo, AVPlayer,
        AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput, AVPlayerLayer,
    };
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_media::CMTime;
    use objc2_core_video::{
        CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
    };
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
    use objc2_quartz_core::CALayer;
    use raw_window_handle::{AppKitWindowHandle, HasWindowHandle, RawWindowHandle};

    use super::{
        MediaError, MediaNotification, container_frame, container_geometry_flipped,
        rect_visible_in_page,
    };

    /// Minimum interval between throttled `timeupdate` notifications.
    const TIMEUPDATE_INTERVAL: Duration = Duration::from_millis(180);

    /// Layout of the HLS presentation currently loaded in AVPlayer.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum MseLayout {
        Muxed,
        VideoOnly,
        AudioOnly,
        Master,
    }

    struct MseSegment {
        seq: u64,
        data: Arc<Vec<u8>>,
        start_ms: u64,
        duration_ms: u64,
    }

    #[derive(Default)]
    struct MseStream {
        init: Option<Arc<Vec<u8>>>,
        segments: Vec<MseSegment>,
        next_seq: u64,
        has_video: bool,
        has_audio: bool,
        codecs: String,
    }

    impl MseStream {
        fn available(&self) -> bool {
            self.init.is_some() && !self.segments.is_empty()
        }

        fn push(&mut self, data: Vec<u8>, start_ms: u64, duration_ms: u64) {
            let seq = self.next_seq.max(1);
            self.next_seq = seq.wrapping_add(1).max(1);
            self.segments.push(MseSegment {
                seq,
                data: Arc::new(data),
                start_ms,
                duration_ms: duration_ms.max(1),
            });
        }

        fn remove(&mut self, start_ms: u64, end_ms: u64) {
            self.segments.retain(|seg| {
                let seg_end = seg.start_ms.saturating_add(seg.duration_ms);
                !(seg.start_ms < end_ms && seg_end > start_ms)
            });
        }
    }

    #[derive(Default)]
    struct MsePlayerState {
        muxed: MseStream,
        video: MseStream,
        audio: MseStream,
        ended: bool,
        error: Option<String>,
    }

    impl MsePlayerState {
        fn stream_mut(&mut self, kind: MseStreamKind) -> &mut MseStream {
            match kind {
                MseStreamKind::Muxed => &mut self.muxed,
                MseStreamKind::Video => &mut self.video,
                MseStreamKind::Audio => &mut self.audio,
            }
        }

        fn desired_layout(&self) -> Option<MseLayout> {
            if self.muxed.available() {
                return Some(MseLayout::Muxed);
            }
            match (self.video.available(), self.audio.available()) {
                (true, true) => Some(MseLayout::Master),
                (true, false) => Some(MseLayout::VideoOnly),
                (false, true) => Some(MseLayout::AudioOnly),
                (false, false) => None,
            }
        }
    }

    type MsePlayerMap = Arc<Mutex<HashMap<u64, Arc<Mutex<MsePlayerState>>>>>;

    struct HlsServer {
        addr: SocketAddr,
        players: MsePlayerMap,
        next_token: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl HlsServer {
        fn start() -> Result<Self, std::io::Error> {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let addr = listener.local_addr()?;
            listener.set_nonblocking(true)?;
            let players: MsePlayerMap = Arc::new(Mutex::new(HashMap::new()));
            let next_token = Arc::new(AtomicU64::new(1));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_players = Arc::clone(&players);
            let thread_stop = Arc::clone(&stop);
            let join = thread::Builder::new()
                .name("browser-hls-media".to_string())
                .spawn(move || {
                    while !thread_stop.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let connection_players = Arc::clone(&thread_players);
                                let _ = thread::Builder::new()
                                    .name("browser-hls-conn".to_string())
                                    .spawn(move || {
                                        let _ = stream.set_nonblocking(false);
                                        let _ =
                                            stream.set_read_timeout(Some(Duration::from_secs(2)));
                                        let _ =
                                            stream.set_write_timeout(Some(Duration::from_secs(2)));
                                        handle_hls_connection(stream, &connection_players);
                                    });
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(2));
                            }
                            Err(_) => break,
                        }
                    }
                })?;
            Ok(Self {
                addr,
                players,
                next_token,
                stop,
                join: Some(join),
            })
        }

        fn register(&self, state: Arc<Mutex<MsePlayerState>>) -> u64 {
            let token = self.next_token.fetch_add(1, Ordering::SeqCst).max(1);
            let mut players = lock(&self.players);
            players.insert(token, state);
            token
        }

        fn unregister(&self, token: u64) {
            let mut players = lock(&self.players);
            players.remove(&token);
        }
    }

    impl Drop for HlsServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    struct MseHandle {
        token: u64,
        addr: SocketAddr,
        state: Arc<Mutex<MsePlayerState>>,
        loaded_layout: Option<MseLayout>,
        pending_ready_seek_ms: Option<u64>,
    }

    struct MediaEntry {
        item: Option<Retained<AVPlayerItem>>,
        player: Retained<AVPlayer>,
        layer: Option<Retained<AVPlayerLayer>>,
        rect: Rect,
        layout_visible: bool,
        ready: bool,
        announced_ready: bool,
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
        mse: Option<MseHandle>,
        video_output: Option<Retained<AVPlayerItemVideoOutput>>,
    }

    impl MediaEntry {
        fn destroy(&mut self) {
            // SAFETY: `player`/`layer`/`item` are retained AVFoundation objects
            // created on the main thread; `pause` and layer removal are safe
            // while the objects are alive.
            unsafe {
                self.player.pause();
            }
            self.video_output = None;
            if let Some(layer) = self.layer.take() {
                layer.removeFromSuperlayer();
            }
        }
    }

    struct HlsReply {
        status: u16,
        content_type: &'static str,
        cache_control: &'static str,
        content_range: Option<String>,
        body: Arc<Vec<u8>>,
    }

    fn not_found_reply() -> HlsReply {
        HlsReply {
            status: 404,
            content_type: "text/plain",
            cache_control: "no-store",
            content_range: None,
            body: Arc::new(b"not found".to_vec()),
        }
    }

    fn stream_by_name<'a>(state: &'a MsePlayerState, name: &str) -> Option<&'a MseStream> {
        match name {
            "muxed" => Some(&state.muxed),
            "video" => Some(&state.video),
            "audio" => Some(&state.audio),
            _ => None,
        }
    }

    fn target_duration_secs(stream: &MseStream) -> u64 {
        let max_ms = stream
            .segments
            .iter()
            .map(|segment| segment.duration_ms)
            .max()
            .unwrap_or(1000);
        max_ms
            .saturating_add(999)
            .checked_div(1000)
            .unwrap_or(1)
            .max(1)
    }

    fn build_media_playlist(stream: &MseStream, name: &str, ended: bool) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        out.push_str("#EXTM3U\n#EXT-X-VERSION:7\n");
        let _ = writeln!(
            out,
            "#EXT-X-TARGETDURATION:{}",
            target_duration_secs(stream)
        );
        let first_seq = stream.segments.first().map(|seg| seg.seq).unwrap_or(0);
        let _ = writeln!(out, "#EXT-X-MEDIA-SEQUENCE:{first_seq}");
        out.push_str("#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        if stream.init.is_some() && !stream.segments.is_empty() {
            let _ = writeln!(out, "#EXT-X-MAP:URI=\"{name}/init.mp4\"");
        }
        for segment in &stream.segments {
            let _ = writeln!(out, "#EXTINF:{:.6},", segment.duration_ms as f64 / 1000.0);
            let _ = writeln!(out, "{name}/{}.m4s", segment.seq);
        }
        if ended {
            out.push_str("#EXT-X-ENDLIST\n");
        }
        out
    }

    fn build_master_playlist(state: &MsePlayerState) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        out.push_str("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        out.push_str(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"audio\",DEFAULT=YES,AUTOSELECT=YES,LANGUAGE=\"und\",URI=\"audio.m3u8\"\n",
        );
        let video_codec = state
            .video
            .codecs_first()
            .unwrap_or_else(|| "avc1.42E01E".to_string());
        let audio_codec = state
            .audio
            .codecs_first()
            .unwrap_or_else(|| "mp4a.40.2".to_string());
        let _ = writeln!(
            out,
            "#EXT-X-STREAM-INF:BANDWIDTH=12000000,CODECS=\"{video_codec},{audio_codec}\",AUDIO=\"aud\""
        );
        out.push_str("video.m3u8\n");
        out
    }

    impl MseStream {
        fn codecs_first(&self) -> Option<String> {
            self.codecs
                .split(',')
                .map(str::trim)
                .find(|codec| !codec.is_empty())
                .map(str::to_string)
        }
    }

    fn hls_reply(players: &MsePlayerMap, target: &str, range_header: Option<&str>) -> HlsReply {
        let path = target.split('?').next().unwrap_or(target);
        let mut parts = path.trim_start_matches('/').split('/');
        if parts.next() != Some("mse") {
            return not_found_reply();
        }
        let Some(token) = parts.next().and_then(|part| part.parse::<u64>().ok()) else {
            return not_found_reply();
        };
        let rest: Vec<&str> = parts.filter(|part| !part.is_empty()).collect();
        let player = {
            let map = lock(players);
            map.get(&token).cloned()
        };
        let Some(player) = player else {
            return not_found_reply();
        };
        let state = lock(&player);
        let (content_type, cache_control, body) = match rest.as_slice() {
            ["master.m3u8"] => {
                if !state.video.available() || !state.audio.available() {
                    return not_found_reply();
                }
                (
                    "application/vnd.apple.mpegurl",
                    "no-cache, no-store",
                    Arc::new(build_master_playlist(&state).into_bytes()),
                )
            }
            ["muxed.m3u8"] => (
                "application/vnd.apple.mpegurl",
                "no-cache, no-store",
                Arc::new(build_media_playlist(&state.muxed, "muxed", state.ended).into_bytes()),
            ),
            ["video.m3u8"] => (
                "application/vnd.apple.mpegurl",
                "no-cache, no-store",
                Arc::new(build_media_playlist(&state.video, "video", state.ended).into_bytes()),
            ),
            ["audio.m3u8"] => (
                "application/vnd.apple.mpegurl",
                "no-cache, no-store",
                Arc::new(build_media_playlist(&state.audio, "audio", state.ended).into_bytes()),
            ),
            [name, "init.mp4"] => {
                let Some(stream) = stream_by_name(&state, name) else {
                    return not_found_reply();
                };
                let Some(init) = stream.init.as_ref() else {
                    return not_found_reply();
                };
                ("video/mp4", "public, max-age=3600", Arc::clone(init))
            }
            [name, file] if file.ends_with(".m4s") => {
                let Some(stream) = stream_by_name(&state, name) else {
                    return not_found_reply();
                };
                let Some(seq) = file
                    .strip_suffix(".m4s")
                    .and_then(|value| value.parse::<u64>().ok())
                else {
                    return not_found_reply();
                };
                let Some(segment) = stream.segments.iter().find(|segment| segment.seq == seq)
                else {
                    return not_found_reply();
                };
                (
                    "video/iso.segment",
                    "public, max-age=3600",
                    Arc::clone(&segment.data),
                )
            }
            _ => return not_found_reply(),
        };
        drop(state);
        if let Some(range) = range_header {
            let total = body.len();
            match parse_byte_range(range, total) {
                Some((start, end)) => {
                    let slice = body.get(start..=end).unwrap_or(&[]).to_vec();
                    return HlsReply {
                        status: 206,
                        content_type,
                        cache_control,
                        content_range: Some(format!("bytes {start}-{end}/{total}")),
                        body: Arc::new(slice),
                    };
                }
                None => {
                    return HlsReply {
                        status: 416,
                        content_type: "text/plain",
                        cache_control: "no-store",
                        content_range: Some(format!("bytes */{total}")),
                        body: Arc::new(Vec::new()),
                    };
                }
            }
        }
        HlsReply {
            status: 200,
            content_type,
            cache_control,
            content_range: None,
            body,
        }
    }

    fn parse_byte_range(header: &str, total: usize) -> Option<(usize, usize)> {
        if total == 0 {
            return None;
        }
        let spec = header.trim().strip_prefix("bytes=")?;
        let (start_text, end_text) = spec.split_once('-')?;
        let last = total - 1;
        let (start, end) = if start_text.trim().is_empty() {
            let suffix: usize = end_text.trim().parse().ok()?;
            if suffix == 0 {
                return None;
            }
            (total.saturating_sub(suffix), last)
        } else {
            let start: usize = start_text.trim().parse().ok()?;
            let end = if end_text.trim().is_empty() {
                last
            } else {
                end_text.trim().parse::<usize>().ok()?.min(last)
            };
            (start, end)
        };
        if start > end || start > last {
            return None;
        }
        Some((start, end))
    }

    fn handle_hls_connection(mut stream: TcpStream, players: &MsePlayerMap) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(count) => {
                    buffer.extend_from_slice(&chunk[..count]);
                    if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                    if buffer.len() > 32 * 1024 {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
        let text = String::from_utf8_lossy(&buffer);
        let mut lines = text.split("\r\n");
        let Some(request_line) = lines.next() else {
            return;
        };
        let mut request_parts = request_line.split_whitespace();
        let method = request_parts.next().unwrap_or("GET");
        let target = request_parts.next().unwrap_or("/");
        let mut range_header: Option<&str> = None;
        for line in lines {
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("range")
            {
                range_header = Some(value.trim());
            }
        }
        let reply = hls_reply(players, target, range_header);
        let reason = match reply.status {
            200 => "OK",
            206 => "Partial Content",
            404 => "Not Found",
            416 => "Range Not Satisfiable",
            _ => "Error",
        };
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nCache-Control: {}\r\nConnection: close\r\n",
            reply.status,
            reason,
            reply.content_type,
            reply.body.len(),
            reply.cache_control
        );
        if let Some(content_range) = &reply.content_range {
            head.push_str(&format!("Content-Range: {content_range}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        if method != "HEAD" {
            let _ = stream.write_all(&reply.body);
        }
    }

    fn mse_sync_player(entry: &mut MediaEntry, mtm: MainThreadMarker, force_reload: bool) {
        let Some(handle) = entry.mse.as_ref() else {
            return;
        };
        let desired = {
            let state = lock(&handle.state);
            state.desired_layout()
        };
        let Some(desired) = desired else {
            return;
        };
        let Some(handle) = entry.mse.as_ref() else {
            return;
        };
        if entry.item.is_some() && handle.loaded_layout == Some(desired) && !force_reload {
            return;
        }
        let playlist = match desired {
            MseLayout::Muxed => "muxed.m3u8",
            MseLayout::VideoOnly => "video.m3u8",
            MseLayout::AudioOnly => "audio.m3u8",
            MseLayout::Master => "master.m3u8",
        };
        let url = format!("http://{}/mse/{}/{}", handle.addr, handle.token, playlist);
        let Some(nsurl) = nsurl_from_str(&url) else {
            return;
        };
        let current_ms = if entry.item.is_some() && entry.ready {
            // SAFETY: main-thread AVPlayer accessor; seconds are finite-checked.
            unsafe {
                let seconds = entry.player.currentTime().seconds();
                if seconds.is_finite() && seconds > 0.0 {
                    (seconds * 1000.0).round().min(u64::MAX as f64) as u64
                } else {
                    0
                }
            }
        } else {
            0
        };
        // SAFETY: main-thread AVPlayerItem creation and replacement; `nsurl`
        // points at the loopback HLS server owned by this service.
        let item = unsafe {
            let item = AVPlayerItem::playerItemWithURL(&nsurl, mtm);
            if let Some(output) = entry.video_output.as_ref() {
                item.addOutput(output);
            }
            entry.player.replaceCurrentItemWithPlayerItem(Some(&item));
            item
        };
        entry.item = Some(item);
        entry.ready = false;
        entry.playing_emitted = false;
        entry.pending_seek = None;
        entry.duration_ms = 0;
        entry.ended = false;
        entry.last_time_ms = current_ms;
        entry.last_timeupdate = Instant::now();
        if let Some(handle) = entry.mse.as_mut() {
            handle.loaded_layout = Some(desired);
            if current_ms > 0 {
                handle.pending_ready_seek_ms = Some(current_ms);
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
        hls_server: Option<HlsServer>,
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
                hls_server: None,
            })
        }

        fn remove_entry(&mut self, key: (TabId, u64)) {
            if let Some(mut entry) = self.entries.remove(&key) {
                if let Some(handle) = entry.mse.take()
                    && let Some(server) = self.hls_server.as_ref()
                {
                    server.unregister(handle.token);
                }
                entry.destroy();
            }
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
                    self.remove_entry(key);
                }
                MediaCommand::Load {
                    url,
                    kind,
                    volume,
                    muted,
                    looped,
                    rate,
                } => {
                    self.remove_entry(key);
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
                        item: Some(item),
                        player,
                        layer,
                        rect: Rect::ZERO,
                        layout_visible: false,
                        ready: false,
                        announced_ready: false,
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
                        mse: None,
                        video_output: None,
                    };
                    self.entries.insert(key, entry);
                    self.apply_entry_geometry(tab_id, media_id);
                }
                MediaCommand::MseLoad {
                    kind,
                    volume,
                    muted,
                    looped,
                    rate,
                } => {
                    self.remove_entry(key);
                    if self.hls_server.is_none() {
                        match HlsServer::start() {
                            Ok(server) => self.hls_server = Some(server),
                            Err(error) => {
                                out.push(MediaNotification {
                                    tab_id,
                                    media_id,
                                    event: MediaEventKind::Error {
                                        code: 4,
                                        message: format!("MSE loopback server failed: {error}"),
                                    },
                                });
                                return out;
                            }
                        }
                    }
                    let state = Arc::new(Mutex::new(MsePlayerState::default()));
                    let Some(server) = self.hls_server.as_ref() else {
                        return out;
                    };
                    let token = server.register(Arc::clone(&state));
                    let addr = server.addr;
                    // SAFETY: AVPlayer/AVPlayerLayer are created on the main
                    // thread (`self.mtm`); the item is attached once the first
                    // media fragment arrives.
                    let (player, layer) = unsafe {
                        let player = AVPlayer::playerWithPlayerItem(None, self.mtm);
                        player.setVolume(clamp_volume(volume));
                        player.setMuted(muted);
                        let layer = if kind == MediaKind::Video {
                            let layer = AVPlayerLayer::playerLayerWithPlayer(Some(&player));
                            if let Some(gravity) = AVLayerVideoGravityResizeAspect {
                                layer.setVideoGravity(gravity);
                            }
                            layer.setAnchorPoint(CGPoint::new(0.0, 0.0));
                            layer.setHidden(true);
                            if let Some(container) = self.container.as_ref() {
                                container.addSublayer(&layer);
                            }
                            Some(layer)
                        } else {
                            None
                        };
                        (player, layer)
                    };
                    let entry = MediaEntry {
                        item: None,
                        player,
                        layer,
                        rect: Rect::ZERO,
                        layout_visible: false,
                        ready: false,
                        announced_ready: false,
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
                        mse: Some(MseHandle {
                            token,
                            addr,
                            state,
                            loaded_layout: None,
                            pending_ready_seek_ms: None,
                        }),
                        video_output: None,
                    };
                    self.entries.insert(key, entry);
                    self.apply_entry_geometry(tab_id, media_id);
                }
                MediaCommand::MseInit {
                    stream,
                    data,
                    has_video,
                    has_audio,
                    codecs,
                } => {
                    let mtm = self.mtm;
                    let Some(entry) = self.entries.get_mut(&key) else {
                        return out;
                    };
                    let Some(handle) = entry.mse.as_ref() else {
                        return out;
                    };
                    let state = Arc::clone(&handle.state);
                    {
                        let mut state = lock(&state);
                        let target = state.stream_mut(stream);
                        target.init = Some(Arc::new(data));
                        target.has_video = has_video;
                        target.has_audio = has_audio;
                        target.codecs = codecs;
                    }
                    mse_sync_player(entry, mtm, false);
                }
                MediaCommand::MseAppend {
                    stream,
                    data,
                    start_ms,
                    duration_ms,
                } => {
                    let mtm = self.mtm;
                    let Some(entry) = self.entries.get_mut(&key) else {
                        return out;
                    };
                    let Some(handle) = entry.mse.as_ref() else {
                        return out;
                    };
                    let state = Arc::clone(&handle.state);
                    {
                        let mut state = lock(&state);
                        state.stream_mut(stream).push(data, start_ms, duration_ms);
                    }
                    mse_sync_player(entry, mtm, false);
                }
                MediaCommand::MseEnd { error } => {
                    let mtm = self.mtm;
                    let Some(entry) = self.entries.get_mut(&key) else {
                        return out;
                    };
                    let Some(handle) = entry.mse.as_ref() else {
                        return out;
                    };
                    let state = Arc::clone(&handle.state);
                    let has_data = {
                        let mut state = lock(&state);
                        state.ended = true;
                        state.error = error.clone();
                        state.desired_layout().is_some()
                    };
                    if !has_data && entry.item.is_none() {
                        entry.failed = true;
                        out.push(MediaNotification {
                            tab_id,
                            media_id,
                            event: MediaEventKind::Error {
                                code: 4,
                                message: "MediaSource ended without media data".to_string(),
                            },
                        });
                    } else {
                        mse_sync_player(entry, mtm, false);
                    }
                }
                MediaCommand::MseRemove {
                    stream,
                    start_ms,
                    end_ms,
                } => {
                    let mtm = self.mtm;
                    let Some(entry) = self.entries.get_mut(&key) else {
                        return out;
                    };
                    let Some(handle) = entry.mse.as_ref() else {
                        return out;
                    };
                    let state = Arc::clone(&handle.state);
                    {
                        let mut state = lock(&state);
                        state.stream_mut(stream).remove(start_ms, end_ms);
                    }
                    mse_sync_player(entry, mtm, false);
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
                let Some(item) = entry.item.clone() else {
                    continue;
                };
                let player = entry.player.clone();
                // SAFETY: item/player are retained main-thread objects.
                let status = unsafe { item.status() };
                if status == AVPlayerItemStatus::Failed {
                    entry.failed = true;
                    // SAFETY: main-thread AVPlayerItem accessor.
                    let message = unsafe {
                        item.error()
                            .map(|err| err.localizedDescription().to_string())
                            .unwrap_or_else(|| "media failed to load".to_string())
                    };
                    push(MediaEventKind::Error { code: 4, message });
                    continue;
                }
                if !entry.ready {
                    if status != AVPlayerItemStatus::ReadyToPlay {
                        continue;
                    }
                    // SAFETY: main-thread AVPlayerItem accessors.
                    let duration_ms = item_duration_ms(&item);
                    let size = unsafe { item.presentationSize() };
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
                    if !entry.announced_ready {
                        entry.announced_ready = true;
                        push(MediaEventKind::Ready {
                            duration_ms,
                            width,
                            height,
                        });
                    } else if duration_ms > 0 {
                        push(MediaEventKind::DurationChanged { duration_ms });
                    }
                    if let Some(handle) = entry.mse.as_mut()
                        && let Some(target) = handle.pending_ready_seek_ms.take()
                    {
                        seek_exact(&player, target as f64 / 1000.0);
                        entry.last_time_ms = target;
                        entry.last_timeupdate = now;
                    }
                    if let Some((target, _)) = entry.pending_seek {
                        seek_exact(&player, target as f64 / 1000.0);
                        entry.pending_seek = Some((target, now));
                    }
                    if entry.wants_play {
                        start_playback(entry);
                    }
                }
                if entry.failed || !entry.ready {
                    continue;
                }
                let latest_duration_ms = item_duration_ms(&item);
                if latest_duration_ms > 0
                    && (latest_duration_ms as i64 - entry.duration_ms as i64).abs() >= 20
                {
                    entry.duration_ms = latest_duration_ms;
                    push(MediaEventKind::DurationChanged {
                        duration_ms: latest_duration_ms,
                    });
                }
                // SAFETY: main-thread AVPlayer accessors.
                let (current_ms, rate) = unsafe {
                    let seconds = player.currentTime().seconds();
                    let current_ms = if seconds.is_finite() && seconds > 0.0 {
                        (seconds * 1000.0).round().min(u64::MAX as f64) as u64
                    } else {
                        0
                    };
                    (current_ms, player.rate())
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
                        seek_exact(&player, 0.0);
                        unsafe {
                            player.setRate(entry.rate);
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

        /// Attaches an `AVPlayerItemVideoOutput` to the current item so the
        /// smoke harness can verify decoded frame pixels (32BGRA).
        pub fn enable_video_output(&mut self, tab_id: TabId, media_id: u64) -> bool {
            let Some(entry) = self.entries.get_mut(&(tab_id, media_id)) else {
                return false;
            };
            if entry.video_output.is_some() {
                return true;
            }
            let Some(item) = entry.item.as_ref() else {
                return false;
            };
            let key = NSString::from_str("PixelFormatType");
            // SAFETY: `NSNumber` is a valid object; casting to the type-erased
            // `AnyObject` supertype is valid for all Objective-C objects.
            let value: Retained<AnyObject> =
                unsafe { Retained::cast_unchecked(NSNumber::new_u32(kCVPixelFormatType_32BGRA)) };
            let attrs: Retained<NSDictionary<NSString, AnyObject>> =
                NSDictionary::from_slices(&[&*key], &[&*value]);
            // SAFETY: main-thread AVPlayerItemVideoOutput creation with a valid
            // pixel buffer attributes dictionary.
            let output = unsafe {
                AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                    AVPlayerItemVideoOutput::alloc(),
                    Some(&attrs),
                )
            };
            // SAFETY: main-thread item/output; both are retained by the entry.
            unsafe {
                item.addOutput(&output);
            }
            entry.video_output = Some(output);
            true
        }

        /// Copies the decoded 32BGRA frame at `time_ms` from the attached
        /// `AVPlayerItemVideoOutput` (returns `None` until a frame is ready).
        pub fn capture_video_frame_bgra(
            &self,
            tab_id: TabId,
            media_id: u64,
            time_ms: u64,
        ) -> Option<(u32, u32, Vec<u8>)> {
            let entry = self.entries.get(&(tab_id, media_id))?;
            let output = entry.video_output.as_ref()?;
            // SAFETY: CMTime construction from finite seconds.
            let time = unsafe { CMTime::with_seconds(time_ms as f64 / 1000.0, 600) };
            // SAFETY: main-thread AVPlayerItemVideoOutput query at a finite time.
            if !unsafe { output.hasNewPixelBufferForItemTime(time) } {
                return None;
            }
            // SAFETY: main-thread copy of the pixel buffer for the given time.
            let pixel_buffer = unsafe {
                output.copyPixelBufferForItemTime_itemTimeForDisplay(time, std::ptr::null_mut())
            }?;
            // SAFETY: pixel buffer is retained; lock read-only, copy rows into
            // an owned BGRA buffer, and unlock before dropping it.
            unsafe {
                if CVPixelBufferLockBaseAddress(&pixel_buffer, CVPixelBufferLockFlags::ReadOnly)
                    != 0
                {
                    return None;
                }
                let width = CVPixelBufferGetWidth(&pixel_buffer) as u32;
                let height = CVPixelBufferGetHeight(&pixel_buffer) as u32;
                let stride = CVPixelBufferGetBytesPerRow(&pixel_buffer);
                let base = CVPixelBufferGetBaseAddress(&pixel_buffer) as *const u8;
                let row_bytes = width as usize * 4;
                let mut out = vec![0u8; row_bytes * height as usize];
                if !base.is_null() && width > 0 && height > 0 && stride >= row_bytes {
                    for y in 0..height as usize {
                        let src = std::slice::from_raw_parts(base.add(y * stride), row_bytes);
                        out[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
                    }
                }
                CVPixelBufferUnlockBaseAddress(&pixel_buffer, CVPixelBufferLockFlags::ReadOnly);
                if width == 0 || height == 0 {
                    return None;
                }
                Some((width, height, out))
            }
        }

        /// Media kinds of the player item's tracks (`"video"` / `"audio"`).
        pub fn track_kinds(&self, tab_id: TabId, media_id: u64) -> Vec<String> {
            let Some(entry) = self.entries.get(&(tab_id, media_id)) else {
                return Vec::new();
            };
            let Some(item) = entry.item.as_ref() else {
                return Vec::new();
            };
            // SAFETY: main-thread AVPlayerItem accessor and framework media
            // type constants valid for the process lifetime.
            let tracks = unsafe { item.tracks() };
            let video_type = unsafe { AVMediaTypeVideo }.map(|kind| kind.to_string());
            let audio_type = unsafe { AVMediaTypeAudio }.map(|kind| kind.to_string());
            let mut out = Vec::new();
            for track in tracks.iter() {
                // SAFETY: main-thread AVPlayerItemTrack/AVAssetTrack accessors.
                let Some(asset_track) = (unsafe { track.assetTrack() }) else {
                    continue;
                };
                let media_type = unsafe { asset_track.mediaType() }.to_string();
                if video_type.as_deref() == Some(media_type.as_str()) {
                    out.push("video".to_string());
                } else if audio_type.as_deref() == Some(media_type.as_str()) {
                    out.push("audio".to_string());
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

        /// Current native overlay layer frame in top-left-origin window
        /// logical points (matching `App::page_rect`/`MediaLayout` coordinates)
        /// and hidden state. Resolves the full layer transform chain so tests
        /// and diagnostics catch root/container geometry flips.
        pub fn video_layer_geometry_in_window(
            &self,
            tab_id: TabId,
            media_id: u64,
        ) -> Option<(Rect, bool)> {
            let entry = self.entries.get(&(tab_id, media_id))?;
            let layer = entry.layer.as_ref()?;
            let root = self.root_layer.as_ref()?;
            let hidden = layer.isHidden();
            if hidden {
                return Some((Rect::ZERO, true));
            }
            let bounds = layer.bounds();
            let p0 = layer.convertPoint_toLayer(CGPoint::new(0.0, 0.0), Some(root));
            let p1 = layer.convertPoint_toLayer(
                CGPoint::new(bounds.size.width, bounds.size.height),
                Some(root),
            );
            let x0 = p0.x.min(p1.x);
            let x1 = p0.x.max(p1.x);
            let y0 = p0.y.min(p1.y);
            let y1 = p0.y.max(p1.y);
            let y_top = if root.isGeometryFlipped() {
                y0
            } else {
                root.bounds().size.height - y1
            };
            Some((
                Rect::new(x0 as f32, y_top as f32, (x1 - x0) as f32, (y1 - y0) as f32),
                false,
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
                self.remove_entry(key);
            }
        }

        pub fn shutdown(&mut self) {
            let keys: Vec<(TabId, u64)> = self.entries.keys().copied().collect();
            for key in keys {
                self.remove_entry(key);
            }
            self.hls_server = None;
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
            // The container's sublayers always use top-left-origin page
            // coordinates. Flip the container only when the root layer itself
            // is not flipped (plain NSView); winit's flipped NSView already
            // has a top-left root layer, so flipping the container there would
            // mirror every video layer vertically inside the page rect.
            container.setGeometryFlipped(container_geometry_flipped(root_flipped));
            let root_size = Size::new(
                root_bounds.size.width as f32,
                root_bounds.size.height as f32,
            );
            let frame = container_frame(page, root_size, root_flipped);
            container.setFrame(CGRect::new(
                CGPoint::new(frame.x as f64, frame.y as f64),
                CGSize::new(frame.width as f64, frame.height as f64),
            ));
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
            let page_size = Size::new(page.width, page.height);
            let visible = entry.layout_visible
                && active
                && rect_visible_in_page(rect, page_size)
                && !entry.failed;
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

    fn item_duration_ms(item: &AVPlayerItem) -> u64 {
        // SAFETY: main-thread AVPlayerItem accessor; seconds are finite-checked.
        unsafe {
            let seconds = item.duration().seconds();
            if seconds.is_finite() && seconds > 0.0 {
                (seconds * 1000.0).round().min(u64::MAX as f64) as u64
            } else {
                0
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
            if matches!(
                command,
                MediaCommand::Load { .. } | MediaCommand::MseLoad { .. }
            ) {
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

        pub fn video_layer_geometry_in_window(
            &self,
            _tab_id: TabId,
            _media_id: u64,
        ) -> Option<(Rect, bool)> {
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn container_geometry_matches_root_flip_and_keeps_layers_aligned() {
        let page = Rect::new(0.0, 70.0, 1200.0, 600.0);
        let root = Size::new(1200.0, 800.0);
        let rect = Rect::new(100.0, 50.0, 640.0, 360.0);

        // Winit's flipped NSView: root coordinates are top-left origin, so the
        // container sits at page.y and must NOT be flipped again.
        assert_eq!(
            container_frame(page, root, true),
            Rect::new(0.0, 70.0, 1200.0, 600.0)
        );
        assert!(!container_geometry_flipped(true));

        // Plain AppKit NSView: root coordinates are bottom-left origin, so the
        // container frame converts y and the container is flipped so its
        // sublayers still use top-left-origin page coordinates.
        assert_eq!(
            container_frame(page, root, false),
            Rect::new(0.0, 130.0, 1200.0, 600.0)
        );
        assert!(container_geometry_flipped(false));

        // Both root layouts place the layer at page-relative rect in window coords.
        assert_eq!(
            window_rect_for_layer(page, rect),
            Rect::new(100.0, 120.0, 640.0, 360.0)
        );
        // Full-page video at the top of the page must stay at the top, not be
        // mirrored to the bottom of the page rect.
        assert_eq!(
            window_rect_for_layer(
                Rect::new(0.0, 70.0, 849.0, 974.0),
                Rect::new(0.0, 56.0, 849.0, 637.0)
            ),
            Rect::new(0.0, 126.0, 849.0, 637.0)
        );
    }

    #[test]
    fn rect_visible_in_page_clips_partial_overlap_and_hides_offscreen() {
        let page = Size::new(1200.0, 600.0);
        assert!(rect_visible_in_page(
            Rect::new(0.0, 0.0, 640.0, 360.0),
            page
        ));
        assert!(rect_visible_in_page(
            Rect::new(100.0, -200.0, 640.0, 360.0),
            page
        ));
        assert!(rect_visible_in_page(
            Rect::new(100.0, 500.0, 640.0, 360.0),
            page
        ));
        assert!(rect_visible_in_page(
            Rect::new(1199.0, 0.0, 640.0, 360.0),
            page
        ));
        assert!(!rect_visible_in_page(
            Rect::new(100.0, -360.0, 640.0, 360.0),
            page
        ));
        assert!(!rect_visible_in_page(
            Rect::new(100.0, 600.0, 640.0, 360.0),
            page
        ));
        assert!(!rect_visible_in_page(
            Rect::new(-640.0, 50.0, 640.0, 360.0),
            page
        ));
        assert!(!rect_visible_in_page(
            Rect::new(1200.0, 50.0, 640.0, 360.0),
            page
        ));
        assert!(!rect_visible_in_page(Rect::ZERO, page));
    }
}
