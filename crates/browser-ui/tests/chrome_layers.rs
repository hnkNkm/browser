#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use browser_common::{Point, SecurityState, Size, TabId};
use browser_gfx::{DisplayList, TextEngine};
use browser_platform::theme::Theme;
use browser_ui::{
    BrowserUi, DownloadAction, DownloadRow, FindUiState, MenuItem, Panel, PanelRow, SuggestionItem,
    SuggestionKind, TabInfo, UiAction, UiState,
};

const W: f32 = 1024.0;
const H: f32 = 768.0;

fn sample_state() -> UiState {
    let mut state = UiState::new();
    state.tabs = vec![
        TabInfo::new(TabId(1), "Rust", "https://rust-lang.org/"),
        TabInfo::new(TabId(2), "Example Domain", "https://example.com/"),
        TabInfo::new(TabId(3), "MDN", "https://developer.mozilla.org/"),
    ];
    state.active_tab = Some(TabId(2));
    state.omnibox.text = "https://example.com/".to_string();
    state.omnibox.cursor = state.omnibox.char_len();
    state.security = SecurityState::Secure;
    state
}

fn build(
    ui: &mut BrowserUi,
    state: &UiState,
    size: Size,
    text: &mut TextEngine,
) -> Arc<DisplayList> {
    ui.build_display_list_arc(state, size, text)
}

#[test]
fn unchanged_chrome_state_does_not_rebuild_layers() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();

    let first = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    let initial = ui.build_stats();
    assert_eq!(initial.layer_rebuilds, 7);
    assert_eq!(initial.layer_reuses, 0);
    assert!(!first.is_empty());

    // Identical state (including repeated identical hover-URL events) is a
    // complete layer cache hit and reports no change.
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds, 7);
    assert_eq!(after.layer_reuses, 7);

    state.status_url = Some("https://example.com/hovered".to_string());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    let hovered = ui.build_stats();
    assert_eq!(hovered.layer_rebuilds, 8);
    assert_eq!(hovered.layer_reuses, 13);

    // Same hover URL again: no rebuild at all.
    state.status_url = Some("https://example.com/hovered".to_string());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    let repeated = ui.build_stats();
    assert_eq!(repeated.layer_rebuilds, 8);
    assert_eq!(repeated.layer_reuses, 20);

    // The unconditional build API still returns the complete display list.
    let rebuilt = build(&mut ui, &state, size, &mut text);
    assert_eq!(
        rebuilt,
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .unwrap_or_else(|| build(&mut BrowserUi::new(Theme::Light), &state, size, &mut text))
    );
}

#[test]
fn hover_url_change_rebuilds_only_status_layer() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();

    let base = build(&mut ui, &state, size, &mut text);
    let base_layout = ui.layout().clone();
    let before = ui.build_stats();

    state.status_url = Some("https://example.com/first".to_string());
    let with_status = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 1);
    assert_eq!(after.layer_reuses - before.layer_reuses, 6);
    // Status is the last layer: the previous items are an unchanged prefix.
    assert_eq!(
        &with_status.items()[..base.items().len()],
        base.items(),
        "only the status layer may change"
    );
    assert!(with_status.len() > base.len());
    assert_eq!(ui.layout().tabs, base_layout.tabs);
    assert_eq!(ui.layout().omnibox, base_layout.omnibox);
    assert!(ui.layout().status.is_some());

    let before_text = ui.build_stats();
    state.status_url = Some("https://example.com/second".to_string());
    let changed = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    let after_text = ui.build_stats();
    assert_eq!(after_text.layer_rebuilds - before_text.layer_rebuilds, 1);
    assert_eq!(
        &changed.items()[..base.items().len()],
        base.items(),
        "top bars stay cached while the status text changes"
    );
    assert_ne!(
        changed.items()[base.items().len()..],
        with_status.items()[base.items().len()..]
    );
}

#[test]
fn find_tabs_and_omnibox_changes_rebuild_only_their_layer() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();
    let _ = build(&mut ui, &state, size, &mut text);

    // Tab title change: only the tab strip layer.
    let before = ui.build_stats();
    state.tabs[0].title = "Rust Lang".to_string();
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 1);
    assert_eq!(after.layer_reuses - before.layer_reuses, 6);

    // Find bar opens: only the find layer.
    let before = ui.build_stats();
    state.find = Some(FindUiState {
        query: "rust".to_string(),
        total: 4,
        current: 1,
        cursor: 4,
        ..FindUiState::new()
    });
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 1);
    assert_eq!(after.layer_reuses - before.layer_reuses, 6);
    assert!(ui.layout().find.is_some());

    // Omnibox typing: only the navigation bar layer.
    let before = ui.build_stats();
    state.omnibox.focused = true;
    state.omnibox.text = "rust".to_string();
    state.omnibox.cursor = 4;
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 1);
    assert_eq!(after.layer_reuses - before.layer_reuses, 6);

    // Hovering a tab highlights only the tab strip layer.
    let tab_center = {
        let rect = ui.layout().tabs[0].rect;
        Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    };
    let before = ui.build_stats();
    let _ = ui.handle_pointer_move_ex(tab_center, &mut state);
    let _ = ui.build_display_list_if_changed_arc(&state, size, &mut text);
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 1);
    assert_eq!(after.layer_reuses - before.layer_reuses, 6);
}

#[test]
fn theme_viewport_and_empty_viewport_invalidate_all_layers() {
    let mut ui = BrowserUi::new(Theme::Light);
    let state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();
    let _ = build(&mut ui, &state, size, &mut text);

    // Theme change invalidates every layer.
    let before = ui.build_stats();
    ui.set_theme(Theme::Dark);
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 7);
    assert_eq!(after.layer_reuses - before.layer_reuses, 0);

    // Logical size change invalidates every layer.
    let before = ui.build_stats();
    let resized = Size::new(800.0, 600.0);
    assert!(
        ui.build_display_list_if_changed_arc(&state, resized, &mut text)
            .is_some()
    );
    let after = ui.build_stats();
    assert_eq!(after.layer_rebuilds - before.layer_rebuilds, 7);
    assert_eq!(after.layer_reuses - before.layer_reuses, 0);

    // Empty viewport returns an empty list and is idempotent.
    let empty = ui
        .build_display_list_if_changed_arc(&state, Size::ZERO, &mut text)
        .unwrap();
    assert!(empty.is_empty());
    assert!(ui.layout().tab_bar.is_empty());
    assert!(
        ui.build_display_list_if_changed_arc(&state, Size::ZERO, &mut text)
            .is_none()
    );
    // Returning to a non-empty viewport reports a change and restores layout.
    assert!(
        ui.build_display_list_if_changed_arc(&state, resized, &mut text)
            .is_some()
    );
    assert!(!ui.layout().tab_bar.is_empty());
}

#[test]
fn cached_display_list_and_layout_match_fresh_rebuild() {
    let mut cached = BrowserUi::new(Theme::Light);
    let mut text = TextEngine::new();
    let mut state = sample_state();

    let mut steps: Vec<(Theme, Size, UiState)> = Vec::new();
    let mut push = |theme: Theme, size: Size, state: &UiState| {
        steps.push((theme, size, state.clone()));
    };

    push(Theme::Light, Size::new(W, H), &state);

    state.status_url = Some("https://example.com/hovered/link".to_string());
    push(Theme::Light, Size::new(W, H), &state);

    state.tabs[0].title = "Rust Language".to_string();
    state
        .tabs
        .push(TabInfo::new(TabId(4), "Pinned", "https://example.org/"));
    if let Some(tab) = state.tabs.last_mut() {
        tab.pinned = true;
        tab.loading = true;
        tab.loading_progress = 0.4;
    }
    state.active_tab = Some(TabId(1));
    push(Theme::Light, Size::new(W, H), &state);

    state.omnibox.focused = true;
    state.omnibox.text = "rust".to_string();
    state.omnibox.cursor = 4;
    state.omnibox.suggestions = vec![
        SuggestionItem::new("https://rust-lang.org/", "Rust", SuggestionKind::History),
        SuggestionItem::new("rust lang", "rust lang - Search", SuggestionKind::Search),
    ];
    state.omnibox.selected_suggestion = Some(1);
    state.panel = Panel::Suggestions;
    push(Theme::Light, Size::new(W, H), &state);

    state.omnibox.focused = false;
    state.panel = Panel::History;
    state.panel_state.history = vec![
        PanelRow::new(
            "Rust",
            "https://rust-lang.org/",
            UiAction::NavigateUrl("https://rust-lang.org/".into()),
        )
        .with_delete(UiAction::DeleteHistory("https://rust-lang.org/".into())),
        PanelRow::new(
            "Example",
            "https://example.com/",
            UiAction::NavigateUrl("https://example.com/".into()),
        ),
    ];
    push(Theme::Light, Size::new(W, H), &state);

    state.panel = Panel::Downloads;
    state.panel_state.downloads = vec![
        DownloadRow::new(
            7,
            "archive.tar.gz",
            Some(0.5),
            "Downloading",
            UiAction::DownloadAction {
                id: 7,
                action: DownloadAction::Cancel,
            },
        )
        .with_cancel(UiAction::DownloadAction {
            id: 7,
            action: DownloadAction::Cancel,
        }),
    ];
    push(Theme::Light, Size::new(W, H), &state);

    state.panel = Panel::Menu;
    state.panel_state.menu = vec![
        MenuItem::new("New Tab", UiAction::new_tab()),
        MenuItem::new("Quit", UiAction::Quit),
    ];
    push(Theme::Light, Size::new(W, H), &state);

    state.panel = Panel::None;
    state.find = Some(FindUiState {
        query: "rust".to_string(),
        total: 3,
        current: 1,
        cursor: 4,
        ..FindUiState::new()
    });
    push(Theme::Light, Size::new(W, H), &state);

    state.status_url = Some("   ".to_string());
    state.find = None;
    state.blocked_count = 5;
    state.loading = true;
    state.loading_progress = 0.6;
    state.js_enabled = true;
    state.bookmark_active = true;
    state.downloads_progress = Some((1, 2));
    push(Theme::Light, Size::new(800.0, 600.0), &state);

    state.panel = Panel::Bookmarks;
    state.panel_state.bookmarks = vec![PanelRow::new(
        "Rust",
        "https://rust-lang.org/",
        UiAction::NavigateUrl("https://rust-lang.org/".into()),
    )];
    push(Theme::Dark, Size::new(800.0, 600.0), &state);

    for (theme, size, state) in &steps {
        cached.set_theme(*theme);
        let cached_dl = build(&mut cached, state, *size, &mut text);
        let mut fresh = BrowserUi::new(*theme);
        let mut fresh_text = TextEngine::new();
        let fresh_dl = build(&mut fresh, state, *size, &mut fresh_text);
        assert_eq!(
            cached_dl, fresh_dl,
            "cached display list differs from a fresh rebuild (theme={theme:?}, size={size:?})"
        );
        assert_eq!(
            cached.layout(),
            fresh.layout(),
            "cached layout differs from a fresh rebuild (theme={theme:?}, size={size:?})"
        );
    }
}

#[test]
fn hover_reuse_matches_fresh_rebuild() {
    let mut cached = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();
    let _ = build(&mut cached, &state, size, &mut text);

    let tab_center = {
        let rect = cached.layout().tabs[1].rect;
        Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    };
    let _ = cached.handle_pointer_move_ex(tab_center, &mut state);
    let cached_dl = build(&mut cached, &state, size, &mut text);

    let mut fresh = BrowserUi::new(Theme::Light);
    let mut fresh_text = TextEngine::new();
    let _ = build(&mut fresh, &state, size, &mut fresh_text);
    let _ = fresh.handle_pointer_move_ex(tab_center, &mut state);
    let fresh_dl = build(&mut fresh, &state, size, &mut fresh_text);

    assert_eq!(cached_dl, fresh_dl);
    assert_eq!(cached.layout(), fresh.layout());
}

#[test]
fn signature_precision_skips_unrendered_changes_and_keeps_fresh_parity() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();
    let _ = build(&mut ui, &state, size, &mut text);

    // Tab URL is hidden behind a non-empty title.
    state.tabs[0].url = "https://other.example/".to_string();
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );

    // Loading progress without loading, and zero active downloads, are not
    // painted.
    state.loading_progress = 0.6;
    state.downloads_progress = Some((0, 3));
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );

    // Status text is compared trimmed; blank text matches no status.
    state.status_url = Some("   ".to_string());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    state.status_url = Some(" https://example.com/hover ".to_string());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    let after_status = ui.build_stats();
    state.status_url = Some("https://example.com/hover".to_string());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    assert_eq!(ui.build_stats().layer_rebuilds, after_status.layer_rebuilds);

    // Suggestions and panel rows are not painted while hidden.
    state.omnibox.suggestions = vec![SuggestionItem::new(
        "https://rust-lang.org/",
        "Rust",
        SuggestionKind::History,
    )];
    state.panel_state.history = vec![PanelRow::new(
        "Rust",
        "https://rust-lang.org/",
        UiAction::NavigateUrl("https://rust-lang.org/".into()),
    )];
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );

    // Focusing with non-empty text rebuilds only the nav layer.
    state.omnibox.suggestions.clear();
    let before = ui.build_stats();
    state.omnibox.focused = true;
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);

    // Placeholder is not painted while the field has text.
    state.omnibox.placeholder = "Search".to_string();
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );

    // Cursor changes are painted while focused.
    let before = ui.build_stats();
    state.omnibox.cursor = 1;
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);

    // Unfocusing rebuilds nav; cursor/selection/preedit are then ignored.
    let before = ui.build_stats();
    state.omnibox.focused = false;
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);
    let unfocused = ui.build_stats();
    state.omnibox.cursor = 0;
    state.omnibox.selection = Some((0, 2));
    state.omnibox.preedit = Some("ka".to_string());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    assert_eq!(ui.build_stats().layer_rebuilds, unfocused.layer_rebuilds);

    // Focus, then show suggestions: only the suggestions layer rebuilds.
    state.omnibox.focused = true;
    let _ = ui.build_display_list_if_changed_arc(&state, size, &mut text);
    let before = ui.build_stats();
    state.panel = Panel::Suggestions;
    state.omnibox.suggestions = vec![
        SuggestionItem::new("https://rust-lang.org/", "Rust", SuggestionKind::History),
        SuggestionItem::new("rust", "rust - Search", SuggestionKind::Search),
    ];
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);

    // Out-of-range selection is equivalent to no selection.
    let before = ui.build_stats();
    state.omnibox.selected_suggestion = Some(9);
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    assert_eq!(ui.build_stats().layer_rebuilds, before.layer_rebuilds);

    // In-range selection rebuilds the suggestions layer.
    state.omnibox.selected_suggestion = Some(1);
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);

    // Open find bar: only the find layer rebuilds.
    state.omnibox.focused = false;
    state.panel = Panel::None;
    state.omnibox.suggestions.clear();
    let _ = ui.build_display_list_if_changed_arc(&state, size, &mut text);
    let before = ui.build_stats();
    state.find = Some(FindUiState {
        query: "rust".to_string(),
        total: 4,
        current: 1,
        cursor: 4,
        ..FindUiState::new()
    });
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);

    // History panel: bookmarks/menu data changes do not rebuild it.
    let before = ui.build_stats();
    state.panel = Panel::History;
    let _ = ui.build_display_list_if_changed_arc(&state, size, &mut text);
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);
    let history_built = ui.build_stats();
    state.panel_state.bookmarks = vec![PanelRow::new(
        "Other",
        "https://other.example/",
        UiAction::NavigateUrl("https://other.example/".into()),
    )];
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    assert_eq!(
        ui.build_stats().layer_rebuilds,
        history_built.layer_rebuilds
    );
    state.panel_state.history[0].label = "Rust Language".to_string();
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_some()
    );
    assert_eq!(
        ui.build_stats().layer_rebuilds - history_built.layer_rebuilds,
        1
    );

    // Downloads panel ignores row ids that are not rendered.
    let before = ui.build_stats();
    state.panel = Panel::Downloads;
    state.panel_state.downloads = vec![DownloadRow::new(
        7,
        "archive.tar.gz",
        Some(0.5),
        "Downloading",
        UiAction::DownloadAction {
            id: 7,
            action: DownloadAction::Cancel,
        },
    )];
    let _ = ui.build_display_list_if_changed_arc(&state, size, &mut text);
    assert_eq!(ui.build_stats().layer_rebuilds - before.layer_rebuilds, 1);
    let downloads_built = ui.build_stats();
    state.panel_state.downloads[0].id = 8;
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    assert_eq!(
        ui.build_stats().layer_rebuilds,
        downloads_built.layer_rebuilds
    );

    // Cached output still equals a fresh rebuild after all the cache hits.
    let mut fresh = BrowserUi::new(Theme::Light);
    let mut fresh_text = TextEngine::new();
    let fresh_dl = build(&mut fresh, &state, size, &mut fresh_text);
    let cached_dl = build(&mut ui, &state, size, &mut text);
    assert_eq!(cached_dl, fresh_dl);
    assert_eq!(ui.layout(), fresh.layout());
}

#[test]
fn shared_display_list_matches_fresh_build_and_reuses_content() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();

    let first = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    assert!(!first.is_empty());
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    let rebuilt = build(&mut ui, &state, size, &mut text);
    assert_eq!(*first, *rebuilt);
    assert_eq!(*ui.current_display_list_arc(), *rebuilt);

    state.status_url = Some("https://example.com/hover".to_string());
    let second = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    assert_eq!(
        &second.items()[..first.items().len()],
        first.items(),
        "unchanged prefix layers must be spliced without modification"
    );
    let mut fresh = BrowserUi::new(Theme::Light);
    let mut fresh_text = TextEngine::new();
    let fresh_dl = build(&mut fresh, &state, size, &mut fresh_text);
    assert_eq!(*second, *fresh_dl);
    assert_eq!(ui.layout(), fresh.layout());

    // Closing a layer in the middle (panel) must keep later layers intact.
    state.panel = Panel::History;
    state.panel_state.history = vec![PanelRow::new(
        "Rust",
        "https://rust-lang.org/",
        UiAction::NavigateUrl("https://rust-lang.org/".into()),
    )];
    let with_panel = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    state.panel = Panel::None;
    let closed = ui
        .build_display_list_if_changed_arc(&state, size, &mut text)
        .unwrap();
    assert_eq!(&closed.items()[..second.items().len()], second.items());
    assert!(with_panel.len() > closed.len());

    let mut fresh = BrowserUi::new(Theme::Light);
    let mut fresh_text = TextEngine::new();
    let fresh_dl = build(&mut fresh, &state, size, &mut fresh_text);
    assert_eq!(*closed, *fresh_dl);
    assert_eq!(ui.layout(), fresh.layout());
}

#[test]
fn arc_build_reuses_arc_and_splices_only_changed_layer() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let size = Size::new(W, H);
    let mut text = TextEngine::new();

    let first = ui.build_display_list_arc(&state, size, &mut text);
    let ptr = Arc::as_ptr(&first);
    let base_len = first.len();
    assert!(!first.is_empty());
    assert_eq!(ui.build_stats().layer_rebuilds, 7);

    // An unconditional build with unchanged inputs returns the same Arc.
    let same = ui.build_display_list_arc(&state, size, &mut text);
    assert!(Arc::ptr_eq(&first, &same));
    assert_eq!(Arc::as_ptr(&same), ptr);
    assert_eq!(ui.build_stats().layer_rebuilds, 7);
    assert_eq!(ui.build_stats().layer_reuses, 7);
    assert!(
        ui.build_display_list_if_changed_arc(&state, size, &mut text)
            .is_none()
    );
    assert!(Arc::ptr_eq(&first, &ui.current_display_list_arc()));

    // The current shared list stays content-compatible with the built one.
    let current = ui.current_display_list_arc();
    assert!(Arc::ptr_eq(&first, &current));
    assert_eq!(*first, *current);
    assert_eq!(ui.build_stats().layer_rebuilds, 7);
    let base_items = first.items().to_vec();

    // With no other holder, the changed status layer is spliced into the same
    // combined-list allocation instead of cloning every unchanged layer.
    drop(same);
    drop(first);
    drop(current);
    state.status_url = Some("https://example.com/hover".to_string());
    let changed = ui.build_display_list_arc(&state, size, &mut text);
    assert_eq!(Arc::as_ptr(&changed), ptr);
    assert_eq!(ui.build_stats().layer_rebuilds, 8);
    assert!(changed.len() > base_len);
    assert_eq!(
        &changed.items()[..base_len],
        base_items.as_slice(),
        "unchanged prefix layers keep their items"
    );

    // If another holder still references the old list, copy-on-write yields a
    // new Arc and leaves the held snapshot intact.
    let held = changed.clone();
    let held_ptr = Arc::as_ptr(&held);
    state.status_url = Some("https://example.com/second".to_string());
    let next = ui.build_display_list_arc(&state, size, &mut text);
    assert_ne!(Arc::as_ptr(&next), held_ptr);
    assert_eq!(ui.build_stats().layer_rebuilds, 9);
    assert_ne!(*next, *held);
    assert_eq!(
        &next.items()[..base_len],
        &held.items()[..base_len],
        "only the status layer changes"
    );
    let mut fresh = BrowserUi::new(Theme::Light);
    let mut fresh_text = TextEngine::new();
    let fresh_dl = fresh.build_display_list_arc(&state, size, &mut fresh_text);
    assert_eq!(*next, *fresh_dl);
    assert_eq!(ui.layout(), fresh.layout());
}

#[test]
fn cached_render_pixels_match_fresh_rebuild() {
    use browser_common::Color;
    use browser_gfx::Rasterizer;

    let size = Size::new(W, H);
    let mut cached = BrowserUi::new(Theme::Light);
    let mut cached_text = TextEngine::new();
    let mut state = sample_state();

    let mut states: Vec<UiState> = Vec::new();
    states.push(state.clone());

    state.omnibox.focused = true;
    state.omnibox.suggestions = vec![
        SuggestionItem::new("https://rust-lang.org/", "Rust", SuggestionKind::History),
        SuggestionItem::new("rust", "rust - Search", SuggestionKind::Search),
    ];
    state.panel = Panel::Suggestions;
    states.push(state.clone());

    state.omnibox.focused = false;
    state.panel = Panel::History;
    state.panel_state.history = vec![
        PanelRow::new(
            "Rust",
            "https://rust-lang.org/",
            UiAction::NavigateUrl("https://rust-lang.org/".into()),
        )
        .with_delete(UiAction::DeleteHistory("https://rust-lang.org/".into())),
    ];
    state.find = Some(FindUiState {
        query: "rust".to_string(),
        total: 3,
        current: 1,
        cursor: 4,
        ..FindUiState::new()
    });
    state.status_url = Some("https://example.com/".to_string());
    states.push(state.clone());

    for state in &states {
        let cached_dl = build(&mut cached, state, size, &mut cached_text);
        let mut fresh = BrowserUi::new(Theme::Light);
        let mut fresh_text = TextEngine::new();
        let fresh_dl = build(&mut fresh, state, size, &mut fresh_text);
        let mut rasterizer = Rasterizer::new();
        let cached_pixels = rasterizer
            .render_region_pixels(
                &cached_dl,
                (0, 0),
                (W as u32, H as u32),
                Point::ZERO,
                1.0,
                Color::TRANSPARENT,
            )
            .pixels;
        let mut fresh_rasterizer = Rasterizer::new();
        let fresh_pixels = fresh_rasterizer
            .render_region_pixels(
                &fresh_dl,
                (0, 0),
                (W as u32, H as u32),
                Point::ZERO,
                1.0,
                Color::TRANSPARENT,
            )
            .pixels;
        assert_eq!(cached_pixels, fresh_pixels);
    }
}
