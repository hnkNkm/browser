//! Security, resource classification and memory-trim types.

use serde::{Deserialize, Serialize};

/// Transport security classification for a loaded document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SecurityState {
    /// HTTPS with a valid certificate chain.
    Secure,
    /// Plain HTTP or a failed/insecure connection.
    Insecure,
    /// Localhost, loopback or RFC 1918 private-network resource.
    Local,
    /// Internal `about:` page.
    Internal,
}

/// Level of memory trimming requested for a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MemoryTrimLevel {
    /// Drop decoded images, tiles and frame buffers; keep DOM/style/layout.
    Warm,
    /// Full suspension: snapshot the tab and drop everything else.
    Cold,
}

/// Kind of subresource for blocker decisions and cache policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResourceType {
    Document,
    Stylesheet,
    Script,
    Image,
    Font,
    Xhr,
    Other,
}
