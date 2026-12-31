#![forbid(unsafe_code)]
//! Shared contract for every crate in the Browser workspace.
//!
//! This crate deliberately contains no OS, windowing or engine logic. It defines
//! the common identifiers, geometry/color primitives, URL normalization helpers,
//! error types, tab suspend snapshots and the UI <-> engine IPC messages.

pub mod app_info;
pub mod color;
pub mod error;
pub mod frame;
pub mod geometry;
pub mod ids;
pub mod input;
pub mod ipc;
pub mod media;
pub mod memory;
pub mod security;
pub mod session;
pub mod url;

pub use color::Color;
pub use error::{BrowserError, LoadError};
pub use frame::RenderedFrame;
pub use geometry::{Affine2D, BorderRadii, CornerRadii, EdgeSizes, Point, Rect, Size};
pub use ids::{Atom, FrameId, ImageId, NodeId, TabId};
pub use input::{CursorIcon, KeyEvent, Modifiers, MouseButton};
pub use ipc::{EngineToUi, UiToEngine};
pub use media::{MediaCapabilities, MediaCommand, MediaEventKind, MediaKind};
pub use memory::MemoryUsage;
pub use security::{MemoryTrimLevel, ResourceType, SandboxFlags, SecurityState};
pub use session::{
    FormDraftEntry, FrameHistoryEntry, InnerScrollEntry, SessionHistoryEntry, TabMemoryStats,
    TabSnapshot,
};
pub use url::Url;
