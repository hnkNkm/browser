//! UI <-> tab engine message protocol (docs/02).
//!
//! Messages are plain serializable data so the channel boundary can later move
//! behind a process boundary without changing the engine or UI contracts.

use crate::error::LoadError;
use crate::frame::RenderedFrame;
use crate::ids::TabId;
use crate::input::{CursorIcon, KeyEvent, Modifiers, MouseButton};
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
    },
    LoadFailed {
        tab_id: TabId,
        url: Url,
        error: LoadError,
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
        url: Url,
        suggested_filename: Option<String>,
    },
    FindResults {
        tab_id: TabId,
        current: usize,
        total: usize,
    },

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
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn ipc_messages_are_serializable() {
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
    }
}
