//! UI <-> tab engine message protocol (docs/02).
//!
//! Messages are plain serializable data so the channel boundary can later move
//! behind a process boundary without changing the engine or UI contracts.

use crate::error::LoadError;
use crate::frame::RenderedFrame;
use crate::geometry::Rect;
use crate::ids::TabId;
use crate::input::{CursorIcon, KeyEvent, Modifiers, MouseButton};
use crate::media::{MediaCommand, MediaEventKind};
use crate::security::{MemoryTrimLevel, SecurityState};
use crate::session::{TabMemoryStats, TabSnapshot};
use crate::url::Url;
use serde::{Deserialize, Serialize};

/// Commands sent from the UI / tab manager to a tab engine worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiToEngine {
    // Navigation
    Navigate {
        tab_id: TabId,
        url: Url,
        referrer: Option<Url>,
    },
    Reload {
        tab_id: TabId,
        bypass_cache: bool,
    },
    Stop {
        tab_id: TabId,
    },
    GoBack {
        tab_id: TabId,
    },
    GoForward {
        tab_id: TabId,
    },

    // Viewport / display
    Resize {
        tab_id: TabId,
        width: u32,
        height: u32,
        scale_factor: f32,
    },
    Scroll {
        tab_id: TabId,
        delta_x: f32,
        delta_y: f32,
    },
    SetZoom {
        tab_id: TabId,
        zoom: f32,
    },

    // Input events
    PointerMove {
        tab_id: TabId,
        x: f32,
        y: f32,
    },
    PointerDown {
        tab_id: TabId,
        x: f32,
        y: f32,
        button: MouseButton,
        modifiers: Modifiers,
    },
    PointerUp {
        tab_id: TabId,
        x: f32,
        y: f32,
        button: MouseButton,
        modifiers: Modifiers,
    },
    KeyInput {
        tab_id: TabId,
        key: KeyEvent,
    },
    TextInput {
        tab_id: TabId,
        text: String,
    },

    // Find in page
    FindInPage {
        tab_id: TabId,
        query: String,
        case_sensitive: bool,
    },
    FindNext {
        forward: bool,
    },
    ClearFind {
        tab_id: TabId,
    },

    // Lifecycle / memory management
    SetVisibility {
        tab_id: TabId,
        visible: bool,
    },
    TrimMemory {
        tab_id: TabId,
        level: MemoryTrimLevel,
    },
    SuspendTab {
        tab_id: TabId,
    },
    RestoreTab {
        tab_id: TabId,
        snapshot: TabSnapshot,
    },
    CloseTab {
        tab_id: TabId,
    },
    /// Capture a live snapshot from the tab engine without suspending it.
    CaptureSnapshot {
        tab_id: TabId,
        request_id: u64,
    },
    /// Result of a `<input type="file">` file picker round-trip.
    FileInputResult {
        tab_id: TabId,
        path: Option<String>,
    },
    /// Return a previously delivered frame pixel buffer to the owning tab
    /// engine for reuse. Never triggers a repaint.
    RecycleFrameBuffer {
        tab_id: TabId,
        pixels: Vec<u8>,
    },
    /// Media service event (ready/timeupdate/ended/error) routed from the
    /// main-thread media service back to the owning tab engine.
    MediaEvent {
        tab_id: TabId,
        media_id: u64,
        event: MediaEventKind,
    },
    /// Internal wake sent by the network streaming callback to the owning tab
    /// worker so pending streaming fetch events are delivered to JS promptly.
    StreamWake {
        tab_id: TabId,
    },
}

/// Notifications emitted by a tab engine worker to the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EngineToUi {
    // Load status
    LoadStarted {
        tab_id: TabId,
        url: Url,
    },
    LoadProgress {
        tab_id: TabId,
        progress: f32,
    },
    LoadFinished {
        tab_id: TabId,
        final_url: Url,
        security: SecurityState,
        /// True when the event reports a same-document navigation (fragment
        /// link) or a navigation that kept the current document (attachment).
        same_document: bool,
    },
    LoadFailed {
        tab_id: TabId,
        url: Url,
        error: LoadError,
        security: SecurityState,
    },

    // Metadata updates
    TitleChanged {
        tab_id: TabId,
        title: String,
    },
    FaviconChanged {
        tab_id: TabId,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
    },
    HistoryStateChanged {
        tab_id: TabId,
        can_go_back: bool,
        can_go_forward: bool,
    },
    BlockedCountChanged {
        tab_id: TabId,
        count: u32,
    },

    // Interaction feedback
    HoverUrlChanged {
        tab_id: TabId,
        url: Option<Url>,
    },
    CursorChanged {
        tab_id: TabId,
        cursor: CursorIcon,
    },
    OpenNewTab {
        url: Url,
        background: bool,
    },
    StartDownload {
        tab_id: TabId,
        url: Url,
        suggested_filename: Option<String>,
    },
    /// Request the UI to open a native file picker for a file input.
    OpenFileDialog {
        tab_id: TabId,
    },
    FindResults {
        tab_id: TabId,
        current: usize,
        total: usize,
    },
    /// Copy page text to the system clipboard.
    CopyText(String),

    // Rendered frame (straight RGBA8, physical pixels)
    FrameReady {
        tab_id: TabId,
        frame: RenderedFrame,
    },

    // Suspend completion notification carrying the lightweight snapshot
    TabSuspended {
        tab_id: TabId,
        snapshot: TabSnapshot,
    },
    MemoryReport {
        tab_id: TabId,
        stats: TabMemoryStats,
    },

    // Media playback (Phase 1: platform AVFoundation service on the main thread)
    /// Command for the main-thread media service (load/play/pause/seek/...).
    MediaCommand {
        tab_id: TabId,
        media_id: u64,
        command: MediaCommand,
    },
    /// Page-viewport-relative logical rectangle (post-zoom CSS pixels) of a
    /// `<video>` element's visual box, used to position the native overlay.
    MediaLayout {
        tab_id: TabId,
        media_id: u64,
        rect: Rect,
        visible: bool,
    },
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn ipc_messages_are_serializable() {
        let capture = UiToEngine::CaptureSnapshot {
            tab_id: TabId(7),
            request_id: 42,
        };
        let json = serde_json::to_string(&capture).unwrap();
        assert_eq!(serde_json::from_str::<UiToEngine>(&json).unwrap(), capture);
        let result = UiToEngine::FileInputResult {
            tab_id: TabId(7),
            path: Some("/tmp/a.txt".to_string()),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert_eq!(serde_json::from_str::<UiToEngine>(&json).unwrap(), result);
        let download = EngineToUi::StartDownload {
            tab_id: TabId(7),
            url: Url::parse("https://example.com/file.bin").unwrap(),
            suggested_filename: Some("file.bin".to_string()),
        };
        let json = serde_json::to_string(&download).unwrap();
        assert_eq!(serde_json::from_str::<EngineToUi>(&json).unwrap(), download);
        let failed = EngineToUi::LoadFailed {
            tab_id: TabId(7),
            url: Url::parse("https://example.com/").unwrap(),
            error: LoadError::Blocked,
            security: SecurityState::Internal,
        };
        let json = serde_json::to_string(&failed).unwrap();
        assert_eq!(serde_json::from_str::<EngineToUi>(&json).unwrap(), failed);
        let dialog = EngineToUi::OpenFileDialog { tab_id: TabId(7) };
        let json = serde_json::to_string(&dialog).unwrap();
        assert_eq!(serde_json::from_str::<EngineToUi>(&json).unwrap(), dialog);
        let msg = UiToEngine::Resize {
            tab_id: TabId(7),
            width: 1280,
            height: 720,
            scale_factor: 2.0,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let decoded: UiToEngine = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, msg);

        let notification = EngineToUi::FrameReady {
            tab_id: TabId(7),
            frame: RenderedFrame::new(1, 1, 1.0, vec![255, 0, 0, 255]),
        };
        let json = serde_json::to_string(&notification).unwrap();
        let decoded: EngineToUi = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, notification);

        let recycle = UiToEngine::RecycleFrameBuffer {
            tab_id: TabId(7),
            pixels: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        let json = serde_json::to_string(&recycle).unwrap();
        let decoded: UiToEngine = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, recycle);

        let media_command = EngineToUi::MediaCommand {
            tab_id: TabId(7),
            media_id: 3,
            command: MediaCommand::Load {
                url: "file:///tmp/movie.mp4".to_string(),
                kind: crate::media::MediaKind::Video,
                volume: 0.5,
                muted: false,
                looped: true,
                rate: 1.0,
            },
        };
        let json = serde_json::to_string(&media_command).unwrap();
        let decoded: EngineToUi = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, media_command);

        let media_layout = EngineToUi::MediaLayout {
            tab_id: TabId(7),
            media_id: 3,
            rect: Rect::new(10.0, 20.0, 640.0, 360.0),
            visible: true,
        };
        let json = serde_json::to_string(&media_layout).unwrap();
        let decoded: EngineToUi = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, media_layout);

        let media_event = UiToEngine::MediaEvent {
            tab_id: TabId(7),
            media_id: 3,
            event: MediaEventKind::Ready {
                duration_ms: 1500,
                width: 320,
                height: 180,
            },
        };
        let json = serde_json::to_string(&media_event).unwrap();
        let decoded: UiToEngine = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, media_event);
    }
}
