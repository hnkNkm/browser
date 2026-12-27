//! Tab suspend snapshot and memory accounting types (docs/06).

use crate::ids::TabId;
use crate::memory::MemoryUsage;
use crate::url::Url;
use serde::{Deserialize, Serialize};

/// One entry in a tab's session history stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionHistoryEntry {
    /// Document URL.
    pub url: Url,
    /// Document title at the time of navigation.
    pub title: String,
    /// Horizontal scroll offset in logical pixels.
    pub scroll_x: f32,
    /// Vertical scroll offset in logical pixels.
    pub scroll_y: f32,
    /// Serialized `history.state` JSON value (`"null"` when unset).
    #[serde(default = "default_history_state")]
    pub state: String,
    /// Identifier shared by same-document history entries. Zero marks entries
    /// restored from older snapshots without document identity.
    #[serde(default)]
    pub document_id: u64,
}

fn default_history_state() -> String {
    "null".to_string()
}

impl SessionHistoryEntry {
    /// Construct a history entry.
    pub fn new(url: Url, title: impl Into<String>, scroll_x: f32, scroll_y: f32) -> Self {
        Self {
            url,
            title: title.into(),
            scroll_x,
            scroll_y,
            state: default_history_state(),
            document_id: 0,
        }
    }

    /// Set the serialized `history.state` JSON value.
    pub fn with_state(mut self, state: impl Into<String>) -> Self {
        self.state = state.into();
        self
    }

    /// Set the same-document identity.
    pub fn with_document_id(mut self, document_id: u64) -> Self {
        self.document_id = document_id;
        self
    }
}

/// A non-password form control draft preserved across tab suspension.
///
/// Password inputs (`<input type="password">`) must never be stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormDraftEntry {
    /// Stable document-order locator for the control (e.g. `"form[0]/input[2]"`).
    pub element_path: String,
    /// The control's `name` attribute, when present, for secondary matching.
    pub name: Option<String>,
    /// Current value of the control.
    pub value: String,
}

impl FormDraftEntry {
    /// Construct a form draft entry.
    pub fn new(
        element_path: impl Into<String>,
        name: Option<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            element_path: element_path.into(),
            name,
            value: value.into(),
        }
    }
}

/// Lightweight snapshot kept for a suspended tab (target < 200 KB per tab).
///
/// Everything except the snapshot is dropped when a tab enters the `Suspended`
/// state; `RestoreTab` rehydrates the engine from this data and the HTTP cache.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub tab_id: TabId,
    pub url: Url,
    pub title: String,
    /// Compressed PNG bytes of the favicon, kept as-is (a few KB).
    pub favicon_png: Option<Vec<u8>>,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub history_stack: Vec<SessionHistoryEntry>,
    pub history_index: usize,
    /// Non-password form input drafts, restored after the first layout.
    pub form_drafts: Vec<FormDraftEntry>,
    /// Wall-clock suspension time as **Unix epoch milliseconds (UTC)**.
    ///
    /// docs/06 specifies `Instant`, which is not serializable. Wall-clock epoch
    /// milliseconds keeps `TabSnapshot` serializable for IPC and SQLite session
    /// persistence; callers needing monotonic age should record an `Instant`
    /// alongside the snapshot.
    pub suspended_at: u64,
}

impl MemoryUsage for TabSnapshot {
    fn estimated_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(self.url.as_str().len())
            .saturating_add(self.title.capacity());
        if let Some(png) = &self.favicon_png {
            total = total.saturating_add(png.capacity());
        }
        total = total.saturating_add(
            self.history_stack
                .capacity()
                .saturating_mul(std::mem::size_of::<SessionHistoryEntry>()),
        );
        for entry in &self.history_stack {
            total = total
                .saturating_add(entry.url.as_str().len())
                .saturating_add(entry.title.capacity())
                .saturating_add(entry.state.capacity());
        }
        total = total.saturating_add(
            self.form_drafts
                .capacity()
                .saturating_mul(std::mem::size_of::<FormDraftEntry>()),
        );
        for entry in &self.form_drafts {
            total = total
                .saturating_add(entry.element_path.capacity())
                .saturating_add(entry.name.as_ref().map_or(0, String::capacity))
                .saturating_add(entry.value.capacity());
        }
        total
    }
}

/// Per-tab memory breakdown reported to the UI (`MemoryReport`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabMemoryStats {
    pub dom_bytes: usize,
    pub style_bytes: usize,
    pub layout_bytes: usize,
    pub display_list_bytes: usize,
    pub image_bytes: usize,
    pub js_bytes: usize,
    pub other_bytes: usize,
}

impl TabMemoryStats {
    /// Sum of all tracked categories, saturating on overflow.
    pub fn total_bytes(&self) -> usize {
        self.dom_bytes
            .saturating_add(self.style_bytes)
            .saturating_add(self.layout_bytes)
            .saturating_add(self.display_list_bytes)
            .saturating_add(self.image_bytes)
            .saturating_add(self.js_bytes)
            .saturating_add(self.other_bytes)
    }
}

impl MemoryUsage for TabMemoryStats {
    fn estimated_bytes(&self) -> usize {
        self.total_bytes()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn sample_snapshot() -> TabSnapshot {
        let url = Url::parse("https://example.com/article?q=1").unwrap();
        let history = vec![
            SessionHistoryEntry::new(
                Url::from_str("https://example.com/").unwrap(),
                "Home",
                0.0,
                0.0,
            ),
            SessionHistoryEntry::new(url.clone(), "Article", 0.0, 640.5),
        ];
        TabSnapshot {
            tab_id: TabId(42),
            url,
            title: "Example Article — 日本語".to_string(),
            favicon_png: Some(vec![0x89, 0x50, 0x4e, 0x47]),
            scroll_x: 0.0,
            scroll_y: 640.5,
            zoom: 1.25,
            history_stack: history,
            history_index: 1,
            form_drafts: vec![
                FormDraftEntry::new("form[0]/input[0]", Some("q".to_string()), "rust browser"),
                FormDraftEntry::new("form[0]/textarea[1]", None, "line1\nline2"),
            ],
            suspended_at: 1_795_000_000_123,
        }
    }

    #[test]
    fn snapshot_json_roundtrip() {
        let snapshot = sample_snapshot();
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: TabSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snapshot);
        assert_eq!(decoded.tab_id, TabId(42));
        assert_eq!(decoded.suspended_at, 1_795_000_000_123);
        assert_eq!(decoded.history_stack[1].scroll_y, 640.5);
        assert_eq!(decoded.history_index, 1);
        assert_eq!(decoded.form_drafts.len(), 2);
        assert!(decoded.estimated_bytes() > 0);
    }

    #[test]
    fn memory_stats_total_adds_categories() {
        let stats = TabMemoryStats {
            dom_bytes: 100,
            style_bytes: 20,
            layout_bytes: 30,
            display_list_bytes: 4,
            image_bytes: 50,
            js_bytes: 6,
            other_bytes: 1,
        };
        assert_eq!(stats.total_bytes(), 211);
        assert_eq!(stats.estimated_bytes(), 211);
    }
}
