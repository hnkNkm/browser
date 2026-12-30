//! Session persistence helpers: `TabSnapshot` <-> `SessionTabRecord` JSON
//! encoding (history stack + index, non-password form drafts).

use browser_common::url::normalize_user_input;
use browser_common::{
    FormDraftEntry, FrameHistoryEntry, SessionHistoryEntry, TabId, TabSnapshot, Url,
};
use browser_storage::SessionTabRecord;

/// Current Unix epoch time in seconds.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Current Unix epoch time in milliseconds.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// `about:blank` URL (valid by construction).
pub fn about_blank_url() -> Url {
    Url::parse("about:blank").unwrap_or_else(|_| normalize_user_input("", ""))
}

/// Serialize a history stack, its current index, and recorded child frames.
///
/// Stored as `{"stack":[...],"index":n,"frames":[...]}` so the index and
/// frame history survive restart for suspended tabs (the
/// `session_tabs.history_json` column is free-form text).
pub fn history_to_json(
    stack: &[SessionHistoryEntry],
    index: usize,
    frames: &[FrameHistoryEntry],
) -> String {
    let doc = serde_json::json!({ "stack": stack, "index": index, "frames": frames });
    serde_json::to_string(&doc).unwrap_or_else(|_| "[]".to_string())
}

/// Parse a `history_json` column.
///
/// Supports both the object form written by [`history_to_json`] and legacy
/// plain arrays (`index = last entry`, or `0` when empty). Missing `frames`
/// yields an empty frame list. Invalid input yields empty values.
pub fn history_from_json(raw: &str) -> (Vec<SessionHistoryEntry>, usize, Vec<FrameHistoryEntry>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (Vec::new(), 0, Vec::new());
    };
    match value {
        serde_json::Value::Array(_) => {
            let stack: Vec<SessionHistoryEntry> = serde_json::from_value(value).unwrap_or_default();
            let index = stack.len().saturating_sub(1);
            (stack, index, Vec::new())
        }
        serde_json::Value::Object(mut map) => {
            let raw_index = map
                .get("index")
                .and_then(serde_json::Value::as_u64)
                .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
                .unwrap_or(0);
            let stack = map
                .remove("stack")
                .and_then(|value| serde_json::from_value::<Vec<SessionHistoryEntry>>(value).ok())
                .unwrap_or_default();
            let frames = map
                .remove("frames")
                .and_then(|value| serde_json::from_value::<Vec<FrameHistoryEntry>>(value).ok())
                .unwrap_or_default();
            let index = if stack.is_empty() {
                0
            } else {
                raw_index.min(stack.len() - 1)
            };
            (stack, index, frames)
        }
        _ => (Vec::new(), 0, Vec::new()),
    }
}

/// Serialize non-password form drafts.
pub fn form_drafts_to_json(drafts: &[FormDraftEntry]) -> String {
    serde_json::to_string(drafts).unwrap_or_else(|_| "[]".to_string())
}

/// Parse a `form_drafts_json` column; invalid input yields an empty list.
pub fn form_drafts_from_json(raw: &str) -> Vec<FormDraftEntry> {
    serde_json::from_str::<Vec<FormDraftEntry>>(raw).unwrap_or_default()
}

/// Convert a persisted row back into a [`TabSnapshot`] for lazy restore.
pub fn snapshot_from_record(
    row: &SessionTabRecord,
    tab_id: TabId,
    suspended_at: u64,
) -> TabSnapshot {
    let url = Url::parse(&row.url).unwrap_or_else(|_| about_blank_url());
    let zoom = if row.zoom_level.is_finite() && row.zoom_level > 0.0 {
        (row.zoom_level as f32).clamp(0.25, 5.0)
    } else {
        1.0
    };
    let scroll_x = if row.scroll_x.is_finite() {
        (row.scroll_x as f32).max(0.0)
    } else {
        0.0
    };
    let scroll_y = if row.scroll_y.is_finite() {
        (row.scroll_y as f32).max(0.0)
    } else {
        0.0
    };
    let (history_stack, history_index, frames) = history_from_json(&row.history_json);
    let inner_scroll = history_stack
        .get(history_index)
        .map(|entry| entry.inner_scroll.clone())
        .unwrap_or_default();
    let form_drafts = form_drafts_from_json(&row.form_drafts_json);
    TabSnapshot {
        tab_id,
        url,
        title: row.title.clone(),
        favicon_png: None,
        scroll_x,
        scroll_y,
        zoom,
        history_stack,
        history_index,
        frames,
        inner_scroll,
        form_drafts,
        suspended_at,
    }
}

/// Build a persisted row from a suspended tab snapshot.
pub fn record_from_snapshot(
    position: i32,
    snapshot: &TabSnapshot,
    pinned: bool,
    is_active: bool,
    updated_at: i64,
) -> SessionTabRecord {
    let mut history_stack = snapshot.history_stack.clone();
    if let Some(entry) = history_stack.get_mut(snapshot.history_index) {
        entry.inner_scroll = snapshot.inner_scroll.clone();
    }
    SessionTabRecord {
        position,
        url: snapshot.url.to_string(),
        title: snapshot.title.clone(),
        pinned,
        is_active,
        scroll_x: f64::from(snapshot.scroll_x),
        scroll_y: f64::from(snapshot.scroll_y),
        zoom_level: f64::from(snapshot.zoom),
        history_json: history_to_json(&history_stack, snapshot.history_index, &snapshot.frames),
        form_drafts_json: form_drafts_to_json(&snapshot.form_drafts),
        updated_at,
    }
}

/// Build a minimal snapshot for an active tab that has no engine-side snapshot
/// (e.g. when closing it so it can be reopened via Undo).
pub fn minimal_snapshot(
    tab_id: TabId,
    url: &Url,
    title: &str,
    zoom: f32,
    suspended_at: u64,
) -> TabSnapshot {
    let stack = vec![SessionHistoryEntry::new(
        url.clone(),
        title.to_string(),
        0.0,
        0.0,
    )];
    TabSnapshot {
        tab_id,
        url: url.clone(),
        title: title.to_string(),
        favicon_png: None,
        scroll_x: 0.0,
        scroll_y: 0.0,
        zoom,
        history_stack: stack,
        history_index: 0,
        frames: Vec::new(),
        inner_scroll: Vec::new(),
        form_drafts: Vec::new(),
        suspended_at,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use browser_common::{InnerScrollEntry, NodeId};

    fn sample_snapshot() -> TabSnapshot {
        let url = Url::parse("https://example.com/article?q=1").unwrap();
        let home = Url::parse("https://example.com/").unwrap();
        TabSnapshot {
            tab_id: TabId(7),
            url,
            title: "Example — 日本語".to_string(),
            favicon_png: Some(vec![1, 2, 3]),
            scroll_x: 3.5,
            scroll_y: 640.25,
            zoom: 1.25,
            history_stack: vec![
                SessionHistoryEntry::new(home, "Home", 0.0, 0.0),
                SessionHistoryEntry::new(
                    Url::parse("https://example.com/article?q=1").unwrap(),
                    "Article",
                    0.0,
                    640.25,
                )
                .with_frames(vec![FrameHistoryEntry::new(
                    "menu",
                    vec![0],
                    Url::parse("https://example.com/menu.htm").unwrap(),
                    0.0,
                    12.5,
                )])
                .with_inner_scroll(vec![InnerScrollEntry::new(NodeId(3), 4.0, 80.0)]),
            ],
            history_index: 1,
            frames: vec![
                FrameHistoryEntry::new(
                    "left",
                    vec![1, 0],
                    Url::parse("https://example.com/sidebar.htm").unwrap(),
                    2.0,
                    30.0,
                )
                .with_inner_scroll(vec![InnerScrollEntry::new(
                    NodeId(9),
                    1.0,
                    22.0,
                )]),
            ],
            inner_scroll: vec![InnerScrollEntry::new(NodeId(3), 4.0, 80.0)],
            form_drafts: vec![
                FormDraftEntry::new("form[0]/input[0]", Some("q".into()), "rust"),
                FormDraftEntry::new("form[0]/textarea[1]", None, "line1\nline2"),
            ],
            suspended_at: 1234,
        }
    }

    #[test]
    fn history_json_roundtrip_preserves_index_and_frames() {
        let snapshot = sample_snapshot();
        let json = history_to_json(&snapshot.history_stack, 0, &snapshot.frames);
        assert!(json.contains("\"index\":0"));
        let (stack, index, frames) = history_from_json(&json);
        assert_eq!(stack, snapshot.history_stack);
        assert_eq!(index, 0);
        assert_eq!(frames, snapshot.frames);

        let json = history_to_json(&snapshot.history_stack, 99, &snapshot.frames);
        let (stack, index, frames) = history_from_json(&json);
        assert_eq!(stack.len(), 2);
        assert_eq!(index, 1, "out-of-range index is clamped");
        assert_eq!(frames, snapshot.frames);
    }

    #[test]
    fn history_from_json_accepts_legacy_array_and_rejects_garbage() {
        let snapshot = sample_snapshot();
        let array_json = serde_json::to_string(&snapshot.history_stack).unwrap();
        let (stack, index, frames) = history_from_json(&array_json);
        assert_eq!(stack, snapshot.history_stack);
        assert_eq!(index, 1);
        assert!(frames.is_empty());

        let (empty, index, frames) = history_from_json("[]");
        assert!(empty.is_empty());
        assert_eq!(index, 0);
        assert!(frames.is_empty());

        let (empty, index, frames) = history_from_json("not json");
        assert!(empty.is_empty());
        assert_eq!(index, 0);
        assert!(frames.is_empty());

        let (empty, index, frames) = history_from_json("{\"stack\": \"bad\", \"index\": 4}");
        assert!(empty.is_empty());
        assert_eq!(index, 0);
        assert!(frames.is_empty());

        let legacy = serde_json::json!({ "stack": snapshot.history_stack, "index": 1 });
        let (stack, index, frames) = history_from_json(&legacy.to_string());
        assert_eq!(stack, snapshot.history_stack);
        assert_eq!(index, 1);
        assert!(frames.is_empty(), "missing frames defaults to empty");
    }

    #[test]
    fn form_drafts_json_roundtrip() {
        let snapshot = sample_snapshot();
        let json = form_drafts_to_json(&snapshot.form_drafts);
        let decoded = form_drafts_from_json(&json);
        assert_eq!(decoded, snapshot.form_drafts);
        assert!(form_drafts_from_json("garbage").is_empty());
    }

    #[test]
    fn snapshot_record_roundtrip() {
        let snapshot = sample_snapshot();
        let row = record_from_snapshot(3, &snapshot, true, false, 999);
        assert_eq!(row.position, 3);
        assert_eq!(row.url, "https://example.com/article?q=1");
        assert_eq!(row.title, snapshot.title);
        assert!(row.pinned);
        assert!(!row.is_active);
        assert_eq!(row.scroll_y, 640.25);
        assert_eq!(row.zoom_level, 1.25);
        assert_eq!(row.updated_at, 999);
        assert!(row.history_json.contains("\"index\":1"));

        let decoded = snapshot_from_record(&row, TabId(9), 4321);
        assert_eq!(decoded.tab_id, TabId(9));
        assert_eq!(decoded.url, snapshot.url);
        assert_eq!(decoded.title, snapshot.title);
        assert!(decoded.favicon_png.is_none());
        assert_eq!(decoded.scroll_x, snapshot.scroll_x);
        assert_eq!(decoded.scroll_y, snapshot.scroll_y);
        assert_eq!(decoded.zoom, snapshot.zoom);
        assert_eq!(decoded.history_stack, snapshot.history_stack);
        assert_eq!(decoded.history_index, snapshot.history_index);
        assert_eq!(decoded.frames, snapshot.frames);
        assert_eq!(decoded.inner_scroll, snapshot.inner_scroll);
        assert_eq!(decoded.form_drafts, snapshot.form_drafts);
        assert_eq!(decoded.suspended_at, 4321);
    }

    #[test]
    fn snapshot_from_record_handles_invalid_values() {
        let row = SessionTabRecord {
            position: 0,
            url: "not a url".to_string(),
            title: "Broken".to_string(),
            pinned: false,
            is_active: true,
            scroll_x: f64::NAN,
            scroll_y: -50.0,
            zoom_level: 0.0,
            history_json: "[]".to_string(),
            form_drafts_json: "[]".to_string(),
            updated_at: 0,
        };
        let snapshot = snapshot_from_record(&row, TabId(2), 10);
        assert_eq!(snapshot.url.as_str(), "about:blank");
        assert_eq!(snapshot.scroll_x, 0.0);
        assert_eq!(snapshot.scroll_y, 0.0);
        assert_eq!(snapshot.zoom, 1.0);
        assert!(snapshot.history_stack.is_empty());
        assert_eq!(snapshot.history_index, 0);
        assert!(snapshot.frames.is_empty());
    }

    #[test]
    fn minimal_snapshot_contains_current_page() {
        let url = Url::parse("https://example.com/x").unwrap();
        let snap = minimal_snapshot(TabId(1), &url, "X", 1.5, 77);
        assert_eq!(snap.url, url);
        assert_eq!(snap.title, "X");
        assert_eq!(snap.zoom, 1.5);
        assert_eq!(snap.history_stack.len(), 1);
        assert_eq!(snap.history_index, 0);
        assert!(snap.frames.is_empty());
        assert_eq!(snap.suspended_at, 77);
    }
}
