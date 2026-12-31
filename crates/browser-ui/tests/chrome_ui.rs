#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_common::{
    Color, ImageId, KeyEvent, Modifiers, MouseButton, Point, Rect, SecurityState, Size, TabId,
};
use std::sync::Arc;

use browser_gfx::{DisplayItem, DisplayList, TextEngine};
use browser_platform::theme::{PRIMARY_MOD_IS_SUPER, Theme};
use browser_ui::{
    BrowserUi, CHROME_HEIGHT, DownloadAction, DownloadRow, FIND_BAR_HEIGHT, FindUiState, MenuItem,
    NAV_BAR_HEIGHT, OmniboxState, Palette, Panel, PanelRow, PanelState, SuggestionItem,
    SuggestionKind, TAB_BAR_HEIGHT, TabInfo, UiAction, UiState, content_viewport, mod_pressed,
    primary_modifiers,
};

const W: f32 = 1024.0;
const H: f32 = 768.0;

fn key(code: &str, keyval: &str, modifiers: Modifiers) -> KeyEvent {
    KeyEvent::new(code, keyval, None, modifiers)
}

fn key_text(code: &str, keyval: &str, text: &str, modifiers: Modifiers) -> KeyEvent {
    KeyEvent::new(code, keyval, Some(text.to_string()), modifiers)
}

fn primary() -> Modifiers {
    primary_modifiers()
}

fn with_shift(mods: Modifiers) -> Modifiers {
    Modifiers {
        shift: true,
        ..mods
    }
}

fn ctrl_only() -> Modifiers {
    Modifiers {
        ctrl: true,
        ..Modifiers::NONE
    }
}

fn meta_only() -> Modifiers {
    Modifiers {
        meta: true,
        ..Modifiers::NONE
    }
}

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

fn build(ui: &mut BrowserUi, state: &UiState, engine: &mut TextEngine) -> Arc<DisplayList> {
    ui.build_display_list_arc(state, Size::new(W, H), engine)
}

fn build_size(
    ui: &mut BrowserUi,
    state: &UiState,
    engine: &mut TextEngine,
    w: f32,
    h: f32,
) -> Arc<DisplayList> {
    ui.build_display_list_arc(state, Size::new(w, h), engine)
}

fn texts(list: &DisplayList) -> Vec<String> {
    list.items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::DrawText { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

fn opaque_fill_at(list: &DisplayList, point: Point) -> Option<Color> {
    list.items().iter().rev().find_map(|item| match item {
        DisplayItem::FillRect { rect, color, .. } if rect.contains(point) && color.a == 255 => {
            Some(*color)
        }
        _ => None,
    })
}

fn fill_rects(list: &DisplayList) -> Vec<(Rect, Color)> {
    list.items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::FillRect { rect, color, .. } => Some((*rect, *color)),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Geometry constants and helpers
// ---------------------------------------------------------------------------

#[test]
fn constants_and_content_viewport() {
    assert_eq!(TAB_BAR_HEIGHT, 32.0);
    assert_eq!(NAV_BAR_HEIGHT, 38.0);
    assert_eq!(FIND_BAR_HEIGHT, 32.0);
    assert_eq!(CHROME_HEIGHT, 70.0);

    let closed = content_viewport(Size::new(1024.0, 768.0), false);
    assert_eq!(closed, Rect::new(0.0, 70.0, 1024.0, 698.0));
    let open = content_viewport(Size::new(1024.0, 768.0), true);
    assert_eq!(open, Rect::new(0.0, 102.0, 1024.0, 666.0));

    // Tiny / zero viewports clamp to zero instead of going negative.
    let tiny = content_viewport(Size::new(100.0, 40.0), false);
    assert_eq!(tiny, Rect::new(0.0, 70.0, 100.0, 0.0));
    let zero = content_viewport(Size::ZERO, true);
    assert_eq!(zero, Rect::new(0.0, 102.0, 0.0, 0.0));
    let negative = content_viewport(Size::new(-5.0, -5.0), false);
    assert_eq!(negative.width, 0.0);
    assert_eq!(negative.height, 0.0);
}

#[test]
fn palette_light_and_dark_differ() {
    let light = Palette::for_theme(Theme::Light);
    let dark = Palette::for_theme(Theme::Dark);
    assert_ne!(light.tab_bar_bg, dark.tab_bar_bg);
    assert_ne!(light.nav_bg, dark.nav_bg);
    assert_ne!(light.text, dark.text);
    assert_eq!(light.accent, Color::hex(0x0969da));
    assert_eq!(dark.accent, Color::hex(0x8ab4f8));
}

// ---------------------------------------------------------------------------
// Omnibox editing (Unicode-safe)
// ---------------------------------------------------------------------------

#[test]
fn omnibox_multibyte_editing_is_char_safe() {
    let mut omni = OmniboxState::new();
    omni.insert_str("日本語");
    assert_eq!(omni.text, "日本語");
    assert_eq!(omni.cursor, 3);
    assert_eq!(omni.char_len(), 3);
    assert_eq!(omni.byte_index(0), 0);
    assert_eq!(omni.byte_index(1), 3);
    assert_eq!(omni.byte_index(2), 6);
    assert_eq!(omni.byte_index(3), 9);
    assert_eq!(omni.byte_index(99), 9);

    // Insert in the middle at a multi-byte boundary.
    omni.move_left();
    assert_eq!(omni.cursor, 2);
    omni.insert_str("X語");
    assert_eq!(omni.text, "日本X語語");
    assert_eq!(omni.cursor, 4);

    // Backspace removes one Unicode scalar.
    assert!(omni.backspace());
    assert_eq!(omni.text, "日本X語");
    assert_eq!(omni.cursor, 3);

    // Delete removes the scalar at the cursor.
    omni.move_home();
    omni.move_right();
    assert_eq!(omni.cursor, 1);
    assert!(omni.delete());
    assert_eq!(omni.text, "日X語");
    assert_eq!(omni.cursor, 1);

    // Home / End.
    omni.move_end();
    assert_eq_usize(omni.cursor, 3);
    omni.move_left();
    assert_eq!(omni.cursor, 2);
    omni.move_right();
    assert_eq!(omni.cursor, 3);

    // Select all then insert replaces everything.
    omni.select_all();
    assert_eq!(omni.selected_text(), Some("日X語"));
    omni.insert_str("あ");
    assert_eq!(omni.text, "あ");
    assert_eq!(omni.cursor, 1);
    assert_eq!(omni.selection, None);
}

fn assert_eq_usize(actual: usize, expected: usize) {
    assert_eq!(actual, expected);
}

#[test]
fn omnibox_selection_backspace_delete_and_out_of_range_cursor() {
    let mut omni = OmniboxState::new();
    omni.text = "日本語".into();
    omni.cursor = 3;
    omni.selection = Some((1, 3));
    assert_eq!(omni.selected_text(), Some("本語"));
    assert_eq!(omni.selection_range(), Some((1, 3)));
    assert!(omni.backspace());
    assert_eq!(omni.text, "日");
    assert_eq!(omni.cursor, 1);
    assert_eq!(omni.selection, None);

    // Out-of-range cursor is clamped, never panics.
    let mut omni = OmniboxState::new();
    omni.text = "abc".into();
    omni.cursor = 99;
    assert!(omni.backspace());
    assert_eq!(omni.text, "ab");
    assert_eq!(omni.cursor, 2);
    omni.cursor = 99;
    omni.insert_str("語");
    assert_eq!(omni.text, "ab語");
    assert_eq!(omni.cursor, 3);

    // Delete selection.
    let mut omni = OmniboxState::new();
    omni.text = "日本語テスト".into();
    omni.selection = Some((2, 6));
    assert!(omni.delete());
    assert_eq!(omni.text, "日本");
    assert_eq!(omni.cursor, 2);

    // Reversed selection is normalized.
    let mut omni = OmniboxState::new();
    omni.text = "abcdef".into();
    omni.selection = Some((4, 1));
    assert_eq!(omni.selected_text(), Some("bcd"));
    assert!(omni.backspace());
    assert_eq!(omni.text, "aef");
    assert_eq!(omni.cursor, 1);
}

#[test]
fn omnibox_submit_resolution() {
    // Raw input is emitted as Navigate (app normalizes URL vs search).
    let mut omni = OmniboxState::new();
    omni.set_text("rust 日本語");
    assert_eq!(
        omni.submit(),
        Some(UiAction::Navigate("rust 日本語".to_string()))
    );

    // Selected suggestion wins and navigates the exact URL.
    omni.suggestions = vec![
        SuggestionItem::new("https://rust-lang.org/", "Rust", SuggestionKind::Bookmark),
        SuggestionItem::new("https://example.com/", "Example", SuggestionKind::History),
    ];
    omni.selected_suggestion = Some(1);
    assert_eq!(
        omni.submit(),
        Some(UiAction::NavigateUrl("https://example.com/".to_string()))
    );

    // Empty input does not submit.
    let mut empty = OmniboxState::new();
    empty.set_text("   ");
    assert_eq!(empty.submit(), None);
}

#[test]
fn storage_suggestion_converts_to_ui_suggestion() {
    let storage = browser_storage::Suggestion {
        url: "https://example.com/".into(),
        title: "Example".into(),
        kind: browser_storage::SuggestionKind::Bookmark,
    };
    let item: SuggestionItem = storage.into();
    assert_eq!(item.kind, SuggestionKind::Bookmark);
    assert_eq!(item.url, "https://example.com/");
}

#[test]
fn find_state_editing_is_char_safe() {
    let mut find = FindUiState::new();
    assert!(find.focused);
    find.insert_str("検索語");
    assert_eq!(find.query, "検索語");
    assert_eq!(find.cursor, 3);
    find.move_home();
    assert!(find.delete());
    assert_eq!(find.query, "索語");
    find.move_end();
    assert!(find.backspace());
    assert_eq!(find.query, "索");
    find.select_all();
    find.insert_str("abc");
    assert_eq!(find.query, "abc");
    find.move_left();
    find.move_left();
    assert!(find.backspace());
    assert_eq!(find.query, "bc");
}

// ---------------------------------------------------------------------------
// Keyboard shortcuts
// ---------------------------------------------------------------------------

#[test]
fn primary_modifier_matches_platform() {
    assert!(mod_pressed(primary()));
    assert_eq!(PRIMARY_MOD_IS_SUPER, cfg!(target_os = "macos"));
    if PRIMARY_MOD_IS_SUPER {
        assert!(mod_pressed(meta_only()));
        assert!(!mod_pressed(ctrl_only()));
    } else {
        assert!(mod_pressed(ctrl_only()));
        assert!(!mod_pressed(meta_only()));
    }
}

#[test]
fn non_primary_modifier_does_not_trigger_mod_shortcuts() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    let wrong = if PRIMARY_MOD_IS_SUPER {
        ctrl_only()
    } else {
        meta_only()
    };
    let actions = ui.handle_key(&key("KeyT", "t", wrong), &mut state);
    assert!(actions.is_empty(), "wrong modifier produced {actions:?}");
    // Ctrl+Tab works on every platform, including macOS.
    let actions = ui.handle_key(&key("Tab", "Tab", ctrl_only()), &mut state);
    assert_eq!(actions, vec![UiAction::NextTab]);
}

#[test]
fn tab_shortcuts() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();

    assert_eq!(
        ui.handle_key(&key("KeyT", "t", primary()), &mut state),
        vec![UiAction::NewTab { url: None }]
    );
    assert_eq!(
        ui.handle_key(&key("KeyW", "w", primary()), &mut state),
        vec![UiAction::CloseTab(TabId(2))]
    );
    assert_eq!(
        ui.handle_key(&key("KeyT", "t", with_shift(primary())), &mut state),
        vec![UiAction::UndoCloseTab]
    );

    assert_eq!(
        ui.handle_key(&key("Tab", "Tab", ctrl_only()), &mut state),
        vec![UiAction::NextTab]
    );
    assert_eq!(
        ui.handle_key(&key("Tab", "Tab", with_shift(ctrl_only())), &mut state),
        vec![UiAction::PrevTab]
    );

    // Mod+1..8 select the corresponding index, Mod+9 the last tab.
    assert_eq!(
        ui.handle_key(&key("Digit1", "1", primary()), &mut state),
        vec![UiAction::SelectTab(TabId(1))]
    );
    assert_eq!(
        ui.handle_key(&key("Digit2", "2", primary()), &mut state),
        vec![UiAction::SelectTab(TabId(2))]
    );
    assert_eq!(
        ui.handle_key(&key("Digit5", "5", primary()), &mut state),
        vec![]
    );
    assert_eq!(
        ui.handle_key(&key("Digit9", "9", primary()), &mut state),
        vec![UiAction::SelectTab(TabId(3))]
    );

    // Mac extra: Cmd+Option+Left/Right cycles tabs.
    if PRIMARY_MOD_IS_SUPER {
        let cmd_opt = Modifiers {
            meta: true,
            alt: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            ui.handle_key(&key("ArrowLeft", "ArrowLeft", cmd_opt), &mut state),
            vec![UiAction::PrevTab]
        );
        assert_eq!(
            ui.handle_key(&key("ArrowRight", "ArrowRight", cmd_opt), &mut state),
            vec![UiAction::NextTab]
        );
    }

    // Closing with no active tab produces nothing.
    state.active_tab = None;
    assert!(
        ui.handle_key(&key("KeyW", "w", primary()), &mut state)
            .is_empty()
    );
}

#[test]
fn navigation_and_omnibox_shortcuts() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    state.omnibox.text = "https://example.com/".into();
    state.omnibox.cursor = state.omnibox.char_len();

    // Mod+L focuses and selects all.
    assert_eq!(
        ui.handle_key(&key("KeyL", "l", primary()), &mut state),
        vec![UiAction::FocusOmnibox, UiAction::SelectAllOmnibox]
    );
    assert!(state.omnibox.focused);
    assert_eq!(state.omnibox.selection, Some((0, state.omnibox.char_len())));

    // Alt+D also focuses/selects all.
    state.omnibox.focused = false;
    state.omnibox.selection = None;
    assert_eq!(
        ui.handle_key(
            &key(
                "KeyD",
                "d",
                Modifiers {
                    alt: true,
                    ..Modifiers::NONE
                }
            ),
            &mut state
        ),
        vec![UiAction::FocusOmnibox, UiAction::SelectAllOmnibox]
    );
    state.omnibox.focused = false;

    // Reload / reload ignoring cache / F5.
    assert_eq!(
        ui.handle_key(&key("KeyR", "r", primary()), &mut state),
        vec![UiAction::Reload]
    );
    assert_eq!(
        ui.handle_key(&key("KeyR", "r", with_shift(primary())), &mut state),
        vec![UiAction::ReloadIgnoringCache]
    );
    assert_eq!(
        ui.handle_key(&key("F5", "F5", Modifiers::NONE), &mut state),
        vec![UiAction::Reload]
    );

    // Back / forward.
    let alt = Modifiers {
        alt: true,
        ..Modifiers::NONE
    };
    assert_eq!(
        ui.handle_key(&key("ArrowLeft", "ArrowLeft", alt), &mut state),
        vec![UiAction::Back]
    );
    assert_eq!(
        ui.handle_key(&key("ArrowRight", "ArrowRight", alt), &mut state),
        vec![UiAction::Forward]
    );
    if PRIMARY_MOD_IS_SUPER {
        assert_eq!(
            ui.handle_key(&key("BracketLeft", "[", primary()), &mut state),
            vec![UiAction::Back]
        );
        assert_eq!(
            ui.handle_key(&key("BracketRight", "]", primary()), &mut state),
            vec![UiAction::Forward]
        );
    }

    // Bookmark + panel toggles.
    assert_eq!(
        ui.handle_key(&key("KeyD", "d", primary()), &mut state),
        vec![UiAction::ToggleBookmark]
    );
    assert_eq!(
        ui.handle_key(&key("KeyH", "h", primary()), &mut state),
        vec![UiAction::OpenPanel(Panel::History)]
    );
    assert_eq!(state.panel, Panel::History);
    assert_eq!(
        ui.handle_key(&key("KeyH", "h", primary()), &mut state),
        vec![UiAction::ClosePanel]
    );
    assert_eq!(state.panel, Panel::None);
    assert_eq!(
        ui.handle_key(&key("KeyJ", "j", primary()), &mut state),
        vec![UiAction::OpenPanel(Panel::Downloads)]
    );
    assert_eq!(state.panel, Panel::Downloads);

    // Zoom controls.
    assert_eq!(
        ui.handle_key(&key("Equal", "=", primary()), &mut state),
        vec![UiAction::ZoomIn]
    );
    assert_eq!(
        ui.handle_key(&key("Equal", "+", with_shift(primary())), &mut state),
        vec![UiAction::ZoomIn]
    );
    assert_eq!(
        ui.handle_key(&key("Minus", "-", primary()), &mut state),
        vec![UiAction::ZoomOut]
    );
    assert_eq!(
        ui.handle_key(&key("Digit0", "0", primary()), &mut state),
        vec![UiAction::ZoomReset]
    );
}

#[test]
fn find_shortcuts_and_escape_precedence() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();

    // Mod+F opens find.
    assert_eq!(
        ui.handle_key(&key("KeyF", "f", primary()), &mut state),
        vec![UiAction::OpenFind]
    );
    assert!(state.find.as_ref().is_some_and(|f| f.focused));
    assert!(!state.omnibox.focused);

    // Typing goes through handle_text.
    assert_eq!(
        ui.handle_text("検索", &mut state),
        vec![UiAction::FindQuery("検索".to_string())]
    );
    // Backspace edits and re-queries.
    assert_eq!(
        ui.handle_key(&key("Backspace", "Backspace", Modifiers::NONE), &mut state),
        vec![UiAction::FindQuery("検".to_string())]
    );
    // Enter / Shift+Enter navigate matches.
    assert_eq!(
        ui.handle_key(&key("Enter", "Enter", Modifiers::NONE), &mut state),
        vec![UiAction::FindNext]
    );
    assert_eq!(
        ui.handle_key(
            &key(
                "Enter",
                "Enter",
                Modifiers {
                    shift: true,
                    ..Modifiers::NONE
                }
            ),
            &mut state
        ),
        vec![UiAction::FindPrev]
    );
    // Mod+G / Mod+Shift+G.
    assert_eq!(
        ui.handle_key(&key("KeyG", "g", primary()), &mut state),
        vec![UiAction::FindNext]
    );
    assert_eq!(
        ui.handle_key(&key("KeyG", "g", with_shift(primary())), &mut state),
        vec![UiAction::FindPrev]
    );

    // Escape closes find first.
    assert_eq!(
        ui.handle_key(&key("Escape", "Escape", Modifiers::NONE), &mut state),
        vec![UiAction::CloseFind]
    );
    assert!(state.find.is_none());

    // Escape with omnibox focused blurs instead of stopping.
    state.omnibox.focused = true;
    state.loading = true;
    assert_eq!(
        ui.handle_key(&key("Escape", "Escape", Modifiers::NONE), &mut state),
        vec![UiAction::BlurOmnibox]
    );
    assert!(!state.omnibox.focused);

    // With no focus, Escape stops a loading page.
    assert_eq!(
        ui.handle_key(&key("Escape", "Escape", Modifiers::NONE), &mut state),
        vec![UiAction::Stop]
    );
    state.loading = false;
    assert!(
        ui.handle_key(&key("Escape", "Escape", Modifiers::NONE), &mut state)
            .is_empty()
    );

    // Escape closes an open panel when nothing else is focused.
    state.panel = Panel::History;
    assert_eq!(
        ui.handle_key(&key("Escape", "Escape", Modifiers::NONE), &mut state),
        vec![UiAction::ClosePanel]
    );
    assert_eq!(state.panel, Panel::None);
}

#[test]
fn page_keys_are_not_consumed_when_nothing_focused() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    for (code, keyval) in [
        ("Space", " "),
        ("PageDown", "PageDown"),
        ("PageUp", "PageUp"),
        ("Home", "Home"),
        ("End", "End"),
        ("ArrowDown", "ArrowDown"),
        ("Tab", "Tab"),
        ("KeyA", "a"),
        ("Enter", "Enter"),
    ] {
        assert!(
            ui.handle_key(&key(code, keyval, Modifiers::NONE), &mut state)
                .is_empty(),
            "{code} should pass through to the page"
        );
        assert!(ui.handle_text("x", &mut state).is_empty());
    }
    // Avoid unused helper warning.
    let _ = key_text("KeyA", "a", "a", Modifiers::NONE);
}

#[test]
fn omnibox_keyboard_editing_submit_selection_and_escape() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    state.omnibox.focused = true;
    state.omnibox.set_text("日本語");
    state.omnibox.suggestions = vec![
        SuggestionItem::new("https://a.example/", "A", SuggestionKind::History),
        SuggestionItem::new("https://b.example/", "B", SuggestionKind::Url),
    ];

    // Text insert via handle_text emits OmniboxTextChanged.
    assert_eq!(
        ui.handle_text("語", &mut state),
        vec![UiAction::OmniboxTextChanged("日本語語".to_string())]
    );
    assert_eq!(state.omnibox.cursor, 4);

    // Backspace emits change; Delete at end emits nothing.
    assert_eq!(
        ui.handle_key(&key("Backspace", "Backspace", Modifiers::NONE), &mut state),
        vec![UiAction::OmniboxTextChanged("日本語".to_string())]
    );
    assert!(
        ui.handle_key(&key("Delete", "Delete", Modifiers::NONE), &mut state)
            .is_empty()
    );

    // Cursor movement does not change text.
    ui.handle_key(&key("Home", "Home", Modifiers::NONE), &mut state);
    assert_eq!(state.omnibox.cursor, 0);
    ui.handle_key(
        &key("ArrowRight", "ArrowRight", Modifiers::NONE),
        &mut state,
    );
    assert_eq!(state.omnibox.cursor, 1);
    ui.handle_key(&key("End", "End", Modifiers::NONE), &mut state);
    assert_eq!(state.omnibox.cursor, 3);

    // Mod+A selects all, Mod+C copies address.
    assert_eq!(
        ui.handle_key(&key("KeyA", "a", primary()), &mut state),
        vec![UiAction::SelectAllOmnibox]
    );
    assert_eq!(state.omnibox.selection, Some((0, 3)));
    assert_eq!(
        ui.handle_key(&key("KeyC", "c", primary()), &mut state),
        vec![UiAction::CopyAddress]
    );

    // ArrowDown selects suggestion 0, then 1; Enter navigates exact URL.
    ui.handle_key(&key("ArrowDown", "ArrowDown", Modifiers::NONE), &mut state);
    assert_eq!(state.omnibox.selected_suggestion, Some(0));
    ui.handle_key(&key("ArrowDown", "ArrowDown", Modifiers::NONE), &mut state);
    assert_eq!(state.omnibox.selected_suggestion, Some(1));
    ui.handle_key(&key("ArrowUp", "ArrowUp", Modifiers::NONE), &mut state);
    assert_eq!(state.omnibox.selected_suggestion, Some(0));
    let actions = ui.handle_key(&key("Enter", "Enter", Modifiers::NONE), &mut state);
    assert_eq!(
        actions,
        vec![UiAction::NavigateUrl("https://a.example/".to_string())]
    );
    assert!(!state.omnibox.focused);
    assert_eq!(state.omnibox.text, "https://a.example/");

    // Raw submit emits Navigate.
    state.omnibox.focused = true;
    state.omnibox.set_text("example.com");
    let actions = ui.handle_key(&key("Enter", "Enter", Modifiers::NONE), &mut state);
    assert_eq!(actions, vec![UiAction::Navigate("example.com".to_string())]);
    assert!(!state.omnibox.focused);

    // Escape blurs and clears suggestion selection.
    state.omnibox.focused = true;
    state.omnibox.selected_suggestion = Some(0);
    state.panel = Panel::Suggestions;
    let actions = ui.handle_key(&key("Escape", "Escape", Modifiers::NONE), &mut state);
    assert_eq!(actions, vec![UiAction::BlurOmnibox]);
    assert!(!state.omnibox.focused);
    assert_eq!(state.omnibox.selected_suggestion, None);
    assert_eq!(state.panel, Panel::None);
}

#[test]
fn omnibox_sync_keeps_new_tab_empty_and_page_urls_editable() {
    assert!(browser_ui::is_new_tab_url("about:newtab"));
    assert!(browser_ui::is_new_tab_url("about:newtab/"));
    assert!(!browser_ui::is_new_tab_url("about:settings"));
    assert_eq!(browser_ui::omnibox_text_for_url("about:newtab"), None);
    assert_eq!(
        browser_ui::omnibox_text_for_url("https://www.google.com/"),
        Some("https://www.google.com/")
    );

    let mut state = UiState::new();
    state.tabs = vec![
        TabInfo::new(TabId(1), "New Tab", "about:newtab"),
        TabInfo::new(TabId(2), "Google", "https://www.google.com/"),
    ];
    state.active_tab = Some(TabId(1));
    state.omnibox.set_text("stale");
    assert!(state.sync_omnibox_from_active());
    assert_eq!(state.omnibox.text, "");
    assert_eq_usize(state.omnibox.cursor, 0);
    assert_eq!(state.active_omnibox_url(), None);
    assert_eq!(state.omnibox_placeholder(), "about:newtab");
    assert!(!state.sync_omnibox_from_active());

    // A normal page keeps its URL as real editable input text.
    state.active_tab = Some(TabId(2));
    assert!(state.sync_omnibox_from_active());
    assert_eq!(state.omnibox.text, "https://www.google.com/");
    assert_eq_usize(state.omnibox.cursor, state.omnibox.char_len());
    assert_eq!(state.active_omnibox_url(), Some("https://www.google.com/"));
    assert_eq!(state.omnibox_placeholder(), "Search or enter address");

    // Focused input is never overwritten by the active URL.
    state.omnibox.focused = true;
    state.omnibox.set_text("typing");
    assert!(!state.sync_omnibox_from_active());
    assert_eq!(state.omnibox.text, "typing");

    // Returning to the new tab clears stale URL text.
    state.omnibox.focused = false;
    state.active_tab = Some(TabId(1));
    assert!(state.sync_omnibox_from_active());
    assert_eq!(state.omnibox.text, "");
}

#[test]
fn clicking_and_typing_on_new_tab_does_not_use_about_newtab() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(TabId(1), "New Tab", "about:newtab")];
    state.active_tab = Some(TabId(1));
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let omni = ui.layout().omnibox;
    let text_x = ui.layout().omnibox_text_x;
    let click = Point::new(text_x + 4.0, omni.y + omni.height * 0.5);
    let actions = ui.handle_pointer_down(click, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::FocusOmnibox]);
    assert!(state.omnibox.focused);
    assert_eq!(state.omnibox.text, "");
    assert_eq_usize(state.omnibox.cursor, 0);

    let actions = ui.handle_text("rust", &mut state);
    assert_eq!(
        actions,
        vec![UiAction::OmniboxTextChanged("rust".to_string())]
    );
    assert_eq!(state.omnibox.text, "rust");

    // Keyboard focus (Ctrl+L) also leaves the new-tab input empty.
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(TabId(1), "New Tab", "about:newtab")];
    state.active_tab = Some(TabId(1));
    let mut ui = BrowserUi::new(Theme::Light);
    let actions = ui.handle_key(&key("KeyL", "l", primary()), &mut state);
    assert_eq!(
        actions,
        vec![UiAction::FocusOmnibox, UiAction::SelectAllOmnibox]
    );
    assert!(state.omnibox.focused);
    assert_eq!(state.omnibox.text, "");
}

#[test]
fn new_tab_placeholder_does_not_affect_navigation() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(TabId(1), "New Tab", "about:newtab")];
    state.active_tab = Some(TabId(1));
    state.omnibox.focused = true;
    let mut ui = BrowserUi::new(Theme::Light);

    assert!(state.omnibox.submit().is_none());
    let actions = ui.handle_key(&key("Enter", "Enter", Modifiers::NONE), &mut state);
    assert!(actions.is_empty());
    assert!(state.omnibox.focused);

    ui.handle_text("example.com", &mut state);
    let actions = ui.handle_key(&key("Enter", "Enter", Modifiers::NONE), &mut state);
    assert_eq!(actions, vec![UiAction::Navigate("example.com".to_string())]);
    assert!(!state.omnibox.focused);
    assert_eq!(state.omnibox.text, "example.com");
}

#[test]
fn ime_preedit_tracking_without_commit() {
    let mut ui = BrowserUi::new(Theme::Light);
    let mut state = sample_state();
    state.omnibox.focused = true;
    state.omnibox.set_text("abc");
    ui.handle_ime_preedit(Some("にほん"), &mut state);
    assert_eq!(state.omnibox.preedit.as_deref(), Some("にほん"));
    assert_eq!(state.omnibox.text, "abc");

    // Committed text clears preedit.
    let actions = ui.handle_text("日本", &mut state);
    assert_eq!(
        actions,
        vec![UiAction::OmniboxTextChanged("abc日本".to_string())]
    );
    assert_eq!(state.omnibox.preedit, None);

    // Preedit on find bar.
    state.omnibox.focused = false;
    state.find = Some(FindUiState::new());
    ui.handle_ime_preedit(Some("けんさく"), &mut state);
    assert_eq!(
        state.find.as_ref().and_then(|f| f.preedit.as_deref()),
        Some("けんさく")
    );
    ui.handle_ime_preedit(None, &mut state);
    assert_eq!(state.find.as_ref().and_then(|f| f.preedit.as_ref()), None);
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

#[test]
fn theme_changes_background_colors_in_display_list() {
    let state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let light = build(&mut ui, &state, &mut engine);
    let point = Point::new(500.0, 10.0);
    let light_bg = opaque_fill_at(&light, point).expect("light tab bar fill");

    ui.set_theme(Theme::Dark);
    assert_eq!(ui.theme(), Theme::Dark);
    let dark = build(&mut ui, &state, &mut engine);
    let dark_bg = opaque_fill_at(&dark, point).expect("dark tab bar fill");

    assert_ne!(light_bg, dark_bg);
    assert_eq!(light_bg, Palette::for_theme(Theme::Light).tab_bar_bg);
    assert_eq!(dark_bg, Palette::for_theme(Theme::Dark).tab_bar_bg);
}

#[test]
fn viewport_area_is_not_covered_by_opaque_chrome() {
    let state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);

    // Page area center point must not be painted by any fill rect.
    let center = Point::new(W * 0.5, H * 0.5);
    assert!(opaque_fill_at(&list, center).is_none());
    // Even with the floating status overlay the center stays untouched.
    let mut state2 = state.clone();
    state2.status_url = Some("https://example.com/".into());
    let list2 = build(&mut ui, &state2, &mut engine);
    assert!(opaque_fill_at(&list2, center).is_none());
    for (rect, color) in fill_rects(&list2) {
        if color.a == 255 && rect.width >= W && rect.height >= H - CHROME_HEIGHT {
            panic!("full-page opaque fill found: {rect:?}");
        }
    }

    // Chrome bars are opaque.
    let tab_point = Point::new(500.0, 10.0);
    let nav_point = Point::new(3.0, 50.0);
    assert_eq!(
        opaque_fill_at(&list, tab_point),
        Some(Palette::for_theme(Theme::Light).tab_bar_bg)
    );
    assert_eq!(
        opaque_fill_at(&list, nav_point),
        Some(Palette::for_theme(Theme::Light).nav_bg)
    );
}

#[test]
fn tiny_and_zero_viewports_do_not_panic() {
    let mut state = sample_state();
    state.find = Some(FindUiState::new());
    state.panel = Panel::History;
    state.panel_state.history = vec![PanelRow::new(
        "Row",
        "https://example.com/",
        UiAction::NavigateUrl("https://example.com/".into()),
    )];
    let mut engine = TextEngine::new();
    for (w, h) in [
        (0.0, 0.0),
        (1.0, 1.0),
        (30.0, 10.0),
        (60.0, 40.0),
        (120.0, 80.0),
        (200.0, 150.0),
        (320.0, 200.0),
    ] {
        let mut ui = BrowserUi::new(Theme::Dark);
        let list = build_size(&mut ui, &state, &mut engine, w, h);
        if w > 0.0 && h > 0.0 {
            assert!(!list.is_empty(), "expected chrome at {w}x{h}");
        }
        // Hit-testing at tiny sizes must not panic either.
        let point = Point::new(w * 0.5, h * 0.5);
        ui.handle_pointer_move(point, &mut state);
        let _ = ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state);
        let _ = ui.handle_scroll(-1.0, &mut state);
    }
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build_size(&mut ui, &state, &mut engine, 0.0, 0.0);
    assert!(list.is_empty());
    assert_eq!(ui.layout().viewport, Size::ZERO);
}

#[test]
fn thirty_tabs_fit_without_panic_and_stay_visible() {
    let mut state = UiState::new();
    state.tabs = (0..30)
        .map(|i| {
            let mut tab = TabInfo::new(
                TabId(i + 1),
                format!("Tab number {i}"),
                format!("https://example.com/{i}"),
            );
            tab.pinned = i < 3;
            tab
        })
        .collect();
    state.active_tab = Some(TabId(25));
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    assert!(!list.is_empty());
    let layout = ui.layout();
    assert_eq!(layout.tabs.len(), 30);
    // Every visible tab is inside the tab strip area and positive width.
    for tab in &layout.tabs {
        assert!(tab.rect.width > 0.0, "zero-width tab {:?}", tab.id);
        assert!(tab.rect.x >= -0.01);
        assert!(tab.rect.right() <= W - 30.0 + 0.5);
    }
    // Active tab is visible, and the new-tab button stays reachable.
    let active = layout
        .tabs
        .iter()
        .find(|tab| tab.id == TabId(25))
        .expect("active tab layout");
    assert!(active.rect.right() <= W - 29.0);
    assert!(layout.new_tab.width > 0.0);
}

#[test]
fn long_title_is_truncated_with_ellipsis() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(
        TabId(1),
        "A very long title that will definitely not fit inside a two hundred pixel wide tab in any world",
        "https://example.com/",
    )];
    state.active_tab = Some(TabId(1));
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let title_texts: Vec<String> = texts(&list)
        .into_iter()
        .filter(|text| text.ends_with('…'))
        .collect();
    assert!(
        !title_texts.is_empty(),
        "expected ellipsized title, got {:?}",
        texts(&list)
    );
}

#[test]
fn suspended_and_crashed_tabs_show_markers() {
    let mut state = UiState::new();
    let mut suspended = TabInfo::new(TabId(1), "Suspended", "https://example.com/");
    suspended.suspended = true;
    let mut crashed = TabInfo::new(TabId(2), "Crashed", "https://example.com/crash");
    crashed.crashed = true;
    let mut loading = TabInfo::new(TabId(3), "Loading", "https://example.com/load");
    loading.loading = true;
    loading.loading_progress = 0.5;
    state.tabs = vec![suspended, crashed, loading];
    state.active_tab = Some(TabId(3));

    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);

    let has_opacity = list.items().iter().any(
        |item| matches!(item, DisplayItem::PushOpacity { alpha } if (*alpha - 0.55).abs() < 1e-4),
    );
    assert!(has_opacity, "suspended tab must use 0.55 opacity");
    // Crashed indicator uses the danger color.
    let danger = Palette::for_theme(Theme::Light).danger;
    let has_danger = fill_rects(&list).iter().any(|(_, color)| *color == danger);
    assert!(has_danger, "crashed tab must draw a warning marker");
    // Loading tab draws a progress fill in the accent color.
    let accent = Palette::for_theme(Theme::Light).accent;
    let has_accent = fill_rects(&list).iter().any(|(_, color)| *color == accent);
    assert!(has_accent, "loading tab must draw progress");
}

#[test]
fn favicon_image_is_drawn_when_present() {
    let mut state = UiState::new();
    let mut tab = TabInfo::new(TabId(1), "Fav", "https://example.com/");
    tab.favicon = Some(ImageId(42));
    state.tabs = vec![tab];
    state.active_tab = Some(TabId(1));
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let image = list.items().iter().find_map(|item| match item {
        DisplayItem::DrawImage { image_id, dest, .. } => Some((*image_id, *dest)),
        _ => None,
    });
    let (id, dest) = image.expect("favicon DrawImage");
    assert_eq!(id, ImageId(42));
    assert!(dest.width > 0.0 && dest.height > 0.0);
}

#[test]
fn japanese_text_and_ime_preedit_are_drawn() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(
        TabId(1),
        "日本語のページ",
        "https://example.jp/日本語",
    )];
    state.active_tab = Some(TabId(1));
    state.omnibox.focused = true;
    state.omnibox.set_text("検索テスト");
    state.omnibox.preedit = Some("にほんご".to_string());
    state.find = Some({
        let mut find = FindUiState::new();
        find.insert_str("検索");
        find.total = 3;
        find.current = 1;
        find
    });

    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let drawn = texts(&list);
    assert!(
        drawn.iter().any(|t| t == "日本語のページ"),
        "tab title missing: {drawn:?}"
    );
    assert!(
        drawn.iter().any(|t| t == "検索テスト"),
        "omnibox text missing: {drawn:?}"
    );
    assert!(
        drawn.iter().any(|t| t == "にほんご"),
        "preedit missing: {drawn:?}"
    );
    assert!(
        drawn.iter().any(|t| t == "検索"),
        "find query missing: {drawn:?}"
    );
    assert!(
        drawn.iter().any(|t| t == "2 / 3"),
        "find count missing: {drawn:?}"
    );

    // Stored preedit via handle_ime_preedit renders the same way.
    state.omnibox.preedit = None;
    let mut ui = BrowserUi::new(Theme::Light);
    ui.handle_ime_preedit(Some("にほんご"), &mut state);
    assert_eq!(state.omnibox.preedit.as_deref(), Some("にほんご"));
    let list = build(&mut ui, &state, &mut engine);
    assert!(texts(&list).iter().any(|t| t == "にほんご"));
}

#[test]
fn long_omnibox_text_is_clipped_with_cursor_kept_visible() {
    let mut state = sample_state();
    state.omnibox.focused = true;
    state.omnibox.set_text("https://example.com/".repeat(20));
    state.omnibox.select_all();

    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let ox = ui.layout().omnibox;
    // Selection highlight is clipped: every rect must be inside the omnibox.
    let has_clip = list
        .items()
        .iter()
        .any(|item| matches!(item, DisplayItem::PushClip { rect, .. } if rect.x >= ox.x && rect.right() <= ox.right()));
    assert!(has_clip, "omnibox text must be clipped to the field");
    // Cursor bar (1.5px wide accent fill) is inside the field.
    let accent = Palette::for_theme(Theme::Light).accent;
    let cursor = fill_rects(&list).into_iter().find(|(rect, color)| {
        *color == accent
            && (rect.width - 1.5).abs() < 1e-3
            && rect.x >= ox.x
            && rect.right() <= ox.right()
    });
    assert!(cursor.is_some(), "cursor must be visible inside omnibox");
}

#[test]
fn new_tab_renders_muted_placeholder_with_empty_input() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(TabId(1), "New Tab", "about:newtab")];
    state.active_tab = Some(TabId(1));
    assert_eq!(state.omnibox.text, "");
    let palette = Palette::for_theme(Theme::Light);
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);

    // Unfocused new tab: the URL is drawn only in placeholder color.
    let list = build(&mut ui, &state, &mut engine);
    let placeholder_colors: Vec<Color> = list
        .items()
        .iter()
        .filter_map(|item| match item {
            DisplayItem::DrawText { text, style, .. } if &**text == "about:newtab" => {
                Some(style.color)
            }
            _ => None,
        })
        .collect();
    assert_eq!(placeholder_colors, vec![palette.text_muted]);
    assert!(!list.items().iter().any(|item| matches!(
        item,
        DisplayItem::DrawText { text, style, .. }
            if &**text == "about:newtab" && style.color == palette.text
    )));
    assert_eq!(state.omnibox.text, "");

    // Focused empty new tab: placeholder stays muted and the caret appears.
    state.omnibox.focused = true;
    let list = build(&mut ui, &state, &mut engine);
    assert!(list.items().iter().any(|item| matches!(
        item,
        DisplayItem::DrawText { text, style, .. }
            if &**text == "about:newtab" && style.color == palette.text_muted
    )));
    let omni = ui.layout().omnibox;
    let accent = palette.accent;
    let caret = fill_rects(&list).into_iter().any(|(rect, color)| {
        color == accent
            && (rect.width - 1.5).abs() < 1e-3
            && rect.x >= omni.x
            && rect.right() <= omni.right()
    });
    assert!(caret, "focused empty new-tab omnibox must draw a caret");
}

#[test]
fn normal_page_url_renders_as_input_text() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(TabId(1), "Google", "https://www.google.com/")];
    state.active_tab = Some(TabId(1));
    state.omnibox.set_text("https://www.google.com/");
    let palette = Palette::for_theme(Theme::Light);
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);

    let list = build(&mut ui, &state, &mut engine);
    assert!(list.items().iter().any(|item| matches!(
        item,
        DisplayItem::DrawText { text, style, .. }
            if &**text == "https://www.google.com/" && style.color == palette.text
    )));
    assert!(!texts(&list).iter().any(|t| t == "Search or enter address"));

    // Unfocused fallback with an empty input still shows the page URL as text.
    state.omnibox.clear();
    let list = build(&mut ui, &state, &mut engine);
    assert!(list.items().iter().any(|item| matches!(
        item,
        DisplayItem::DrawText { text, style, .. }
            if &**text == "https://www.google.com/" && style.color == palette.text
    )));
}

#[test]
fn typing_on_new_tab_hides_placeholder() {
    let mut state = UiState::new();
    state.tabs = vec![TabInfo::new(TabId(1), "New Tab", "about:newtab")];
    state.active_tab = Some(TabId(1));
    state.omnibox.focused = true;
    let mut ui = BrowserUi::new(Theme::Light);
    ui.handle_text("rust", &mut state);
    assert_eq!(state.omnibox.text, "rust");

    let mut engine = TextEngine::new();
    let list = build(&mut ui, &state, &mut engine);
    let palette = Palette::for_theme(Theme::Light);
    assert!(list.items().iter().any(|item| matches!(
        item,
        DisplayItem::DrawText { text, style, .. } if &**text == "rust" && style.color == palette.text
    )));
    assert!(!texts(&list).iter().any(|t| t == "about:newtab"));
}

#[test]
fn find_bar_renders_and_updates() {
    let mut state = sample_state();
    state.find = Some({
        let mut find = FindUiState::new();
        find.insert_str("layout");
        find.total = 12;
        find.current = 2;
        find.case_sensitive = true;
        find
    });
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let find_layout = ui.layout().find.expect("find layout");
    assert_eq_f32(find_layout.bar.y, CHROME_HEIGHT);
    assert!(
        list.items()
            .iter()
            .any(|i| matches!(i, DisplayItem::PopClip))
    );
    let drawn = texts(&list);
    assert!(drawn.iter().any(|t| t == "layout"));
    assert!(drawn.iter().any(|t| t == "3 / 12"));
    assert!(drawn.iter().any(|t| t == "Aa"));

    // content viewport moves down while find is open.
    let vp = content_viewport(Size::new(W, H), state.find.is_some());
    assert_eq!(vp.y, CHROME_HEIGHT + FIND_BAR_HEIGHT);
}

fn assert_eq_f32(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-4, "{actual} != {expected}");
}

#[test]
fn status_overlay_renders_bottom_left_translucent() {
    let mut state = sample_state();
    state.status_url = Some("https://doc.rust-lang.org/std/vec/struct.Vec.html".into());
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let status = ui.layout().status.expect("status overlay");
    assert_eq!(status.x, 8.0);
    assert!(status.y > H - 40.0);
    assert!(status.width <= W - 16.0 + 0.01);
    // Translucent background fill at the status rect.
    let transparent_bg = fill_rects(&list).into_iter().any(|(rect, color)| {
        rect == status && color.a < 255 && color == Palette::for_theme(Theme::Light).status_bg
    });
    assert!(transparent_bg, "status overlay should be translucent");
    let drawn = texts(&list);
    assert!(
        drawn
            .iter()
            .any(|t| t.starts_with("https://doc.rust-lang.org/std/"))
    );

    // Empty status URL draws nothing.
    state.status_url = Some("   ".into());
    let _ = build(&mut ui, &state, &mut engine);
    assert!(ui.layout().status.is_none());
    assert_eq!(ui.status_text(&state), None);
}

#[test]
fn menu_and_suggestions_render() {
    let mut state = sample_state();
    state.panel = Panel::Menu;
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let panel = ui.layout().panel.as_ref().expect("menu panel");
    assert!(!panel.rows.is_empty());
    assert_eq!(panel.rows.len(), state.panel_state.menu.len());
    let drawn = texts(&list);
    assert!(drawn.iter().any(|t| t == "New tab"));
    assert!(drawn.iter().any(|t| t == "History"));
    assert!(drawn.iter().any(|t| t == "Quit"));

    // Suggestions dropdown (max 8 rows) while omnibox is focused.
    let mut state = sample_state();
    state.omnibox.focused = true;
    state.panel = Panel::Suggestions;
    state.omnibox.suggestions = (0..12)
        .map(|i| {
            SuggestionItem::new(
                format!("https://example.com/{i}"),
                format!("Suggestion {i}"),
                SuggestionKind::History,
            )
        })
        .collect();
    state.omnibox.selected_suggestion = Some(0);
    let list = build(&mut ui, &state, &mut engine);
    let dropdown = ui.layout().suggestions.as_ref().expect("suggestions");
    assert_eq!(dropdown.rows.len(), 8);
    assert!(ui.layout().panel.is_none());
    let drawn = texts(&list);
    assert!(drawn.iter().any(|t| t == "Suggestion 0"));
    assert!(!drawn.iter().any(|t| t == "Suggestion 8"));
    let hover_bg = Palette::for_theme(Theme::Light).selected;
    assert!(fill_rects(&list).iter().any(|(_, c)| *c == hover_bg));
}

#[test]
fn explicit_panel_shows_even_when_omnibox_has_suggestions() {
    let mut state = sample_state();
    state.omnibox.focused = true;
    state.omnibox.suggestions = vec![SuggestionItem::new(
        "https://example.com/",
        "Example",
        SuggestionKind::History,
    )];
    state.panel = Panel::History;
    state.panel_state.history = vec![PanelRow::new(
        "Rust",
        "https://rust-lang.org/",
        UiAction::NavigateUrl("https://rust-lang.org/".into()),
    )];
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    assert!(ui.layout().suggestions.is_none());
    assert!(ui.layout().panel.is_some());
    assert!(texts(&list).iter().any(|t| t == "Rust"));
}

#[test]
fn empty_panel_lists_show_empty_state() {
    for (panel, expected) in [
        (Panel::History, "No history yet"),
        (Panel::Bookmarks, "No bookmarks yet"),
        (Panel::Downloads, "No downloads yet"),
    ] {
        let mut state = sample_state();
        state.panel = panel;
        let mut engine = TextEngine::new();
        let mut ui = BrowserUi::new(Theme::Light);
        let list = build(&mut ui, &state, &mut engine);
        assert!(ui.layout().panel.is_some());
        assert!(
            texts(&list).iter().any(|t| t == expected),
            "missing empty state for {panel:?}"
        );
    }
}

#[test]
fn panel_lists_scroll_and_clamp() {
    let mut state = sample_state();
    state.panel = Panel::History;
    state.panel_state.history = (0..25)
        .map(|i| {
            PanelRow::new(
                format!("History row {i}"),
                format!("https://example.com/{i}"),
                UiAction::NavigateUrl(format!("https://example.com/{i}")),
            )
            .with_delete(UiAction::DeleteHistory(format!("https://example.com/{i}")))
        })
        .collect();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let panel = ui.layout().panel.clone().expect("history panel");
    let max_scroll = panel.max_scroll;
    assert!(max_scroll > 0.0, "25 rows must overflow");
    let inside = Point::new(
        panel.rect.x + panel.rect.width * 0.5,
        panel.rect.y + panel.rect.height * 0.5,
    );
    let outside = Point::new(5.0, 400.0);

    // Outside the panel: not consumed, offset unchanged.
    ui.handle_pointer_move(outside, &mut state);
    assert!(!ui.handle_scroll(-5.0, &mut state));
    let _ = build(&mut ui, &state, &mut engine);
    assert_eq!(ui.layout().scroll_offset, 0.0);

    // Inside: scroll down (negative delta_y) moves offset down.
    ui.handle_pointer_move(inside, &mut state);
    assert!(ui.handle_scroll(-3.0, &mut state));
    let _ = build(&mut ui, &state, &mut engine);
    let offset = ui.layout().scroll_offset;
    assert!(offset > 0.0);
    assert!(offset <= max_scroll);

    // Overscroll clamps at max, then scrolling up clamps at 0.
    assert!(ui.handle_scroll(-1_000.0, &mut state));
    let _ = build(&mut ui, &state, &mut engine);
    let max_scroll = ui.layout().panel.as_ref().unwrap().max_scroll;
    assert_eq_f32(ui.layout().scroll_offset, max_scroll);
    assert!(ui.handle_scroll(1_000.0, &mut state));
    let _ = build(&mut ui, &state, &mut engine);
    assert_eq_f32(ui.layout().scroll_offset, 0.0);

    // Scrolled content still clips inside the panel.
    ui.handle_scroll(-2.0, &mut state);
    let list = build(&mut ui, &state, &mut engine);
    let panel_layout = ui.layout().panel.as_ref().unwrap();
    let has_clip = list.items().iter().any(|item| {
        matches!(item, DisplayItem::PushClip { rect, .. } if *rect == panel_layout.list_rect)
    });
    assert!(has_clip);
}

#[test]
fn downloads_panel_rows_show_progress_and_cancel() {
    let mut state = sample_state();
    state.panel = Panel::Downloads;
    state.panel_state.downloads = vec![
        DownloadRow::new(
            7,
            "rust-book.pdf",
            Some(0.5),
            "Downloading",
            UiAction::DownloadAction {
                id: 7,
                action: DownloadAction::Open,
            },
        )
        .with_cancel(UiAction::DownloadAction {
            id: 7,
            action: DownloadAction::Cancel,
        }),
        DownloadRow::new(
            8,
            "done.zip",
            Some(1.0),
            "Completed",
            UiAction::DownloadAction {
                id: 8,
                action: DownloadAction::Open,
            },
        ),
    ];
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let list = build(&mut ui, &state, &mut engine);
    let drawn = texts(&list);
    assert!(drawn.iter().any(|t| t == "rust-book.pdf"));
    assert!(drawn.iter().any(|t| t == "Downloading"));
    assert!(drawn.iter().any(|t| t == "done.zip"));
    let panel = ui.layout().panel.as_ref().expect("downloads panel");
    assert!(panel.rows[0].cancel_rect.is_some());
    assert!(panel.rows[1].cancel_rect.is_none());
    assert!(
        fill_rects(&list)
            .iter()
            .any(|(_, color)| *color == Palette::for_theme(Theme::Light).accent)
    );
}

// ---------------------------------------------------------------------------
// Pointer interaction via computed layout
// ---------------------------------------------------------------------------

#[test]
fn clicking_tabs_selects_closes_and_opens_new_tab() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    assert_eq!(layout.tabs.len(), 3);

    // Click the first tab body -> SelectTab.
    let tab0 = &layout.tabs[0];
    let body = Point::new(tab0.rect.x + 20.0, tab0.rect.y + tab0.rect.height * 0.5);
    let actions = ui.handle_pointer_down(body, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::SelectTab(TabId(1))]);

    // Middle click a tab -> CloseTab.
    let actions = ui.handle_pointer_down(body, MouseButton::Middle, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::CloseTab(TabId(1))]);

    // Right click -> TabContextMenu at the click point.
    let actions = ui.handle_pointer_down(body, MouseButton::Right, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::TabContextMenu(TabId(1), body)]);

    // Close button of the active tab -> CloseTab.
    let active = layout.tabs.iter().find(|t| t.active).expect("active tab");
    let close = active.close_rect.expect("active tab close button");
    let close_point = Point::new(close.x + close.width * 0.5, close.y + close.height * 0.5);
    let actions =
        ui.handle_pointer_down(close_point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::CloseTab(TabId(2))]);

    // New tab "+" button.
    let nt = layout.new_tab;
    let plus = Point::new(nt.x + nt.width * 0.5, nt.y + nt.height * 0.5);
    let actions = ui.handle_pointer_down(plus, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::NewTab { url: None }]);

    // Mouse back/forward buttons.
    assert_eq!(
        ui.handle_pointer_down(
            Point::new(500.0, 400.0),
            MouseButton::Back,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::Back]
    );
    assert_eq!(
        ui.handle_pointer_down(
            Point::new(500.0, 400.0),
            MouseButton::Forward,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::Forward]
    );
}

fn tab_point(layout: &browser_ui::ChromeLayout, index: usize) -> Point {
    let rect = layout.tabs[index].rect;
    Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
}

#[test]
fn tab_click_and_small_movement_select_without_move() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let rect = layout.tabs[0].rect;
    let body = Point::new(rect.x + 20.0, rect.y + rect.height * 0.5);

    // Plain click: selection on press, no reorder on release.
    let actions = ui.handle_pointer_down(body, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::SelectTab(TabId(1))]);
    let actions = ui.handle_pointer_up(body, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());

    // Movement below the drag threshold still behaves as a click.
    let actions = ui.handle_pointer_down(body, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::SelectTab(TabId(1))]);
    let tiny = Point::new(body.x + 3.0, body.y + 2.0);
    assert!(ui.handle_pointer_move(tiny, &mut state).is_empty());
    let actions = ui.handle_pointer_up(tiny, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());
}

#[test]
fn tab_drag_past_threshold_emits_move_tab_to_target_slot() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let body0 = tab_point(&layout, 0);
    let body2 = tab_point(&layout, 2);
    let accent = Palette::for_theme(Theme::Light).accent;

    let actions = ui.handle_pointer_down(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::SelectTab(TabId(1))]);
    // Moving into another tab slot engages drag mode and renders an indicator.
    assert!(ui.handle_pointer_move(body2, &mut state).is_empty());
    let list = build(&mut ui, &state, &mut engine);
    assert!(
        fill_rects(&list)
            .iter()
            .any(|(_, color)| *color == accent.with_alpha(48))
    );
    assert!(
        fill_rects(&list)
            .iter()
            .any(|(rect, color)| *color == accent && rect.width == 2.0 && rect.height > 2.0)
    );
    let actions = ui.handle_pointer_up(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::MoveTabTo(2)]);
    // Release consumes the drag; a repeated release does nothing.
    let actions = ui.handle_pointer_up(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());
    // Drag highlight is gone after release.
    let list = build(&mut ui, &state, &mut engine);
    assert!(
        !fill_rects(&list)
            .iter()
            .any(|(_, color)| *color == accent.with_alpha(48))
    );

    // Dragging backwards maps to the earlier slot index.
    let layout = ui.layout().clone();
    let body0 = tab_point(&layout, 0);
    let body2 = tab_point(&layout, 2);
    let actions = ui.handle_pointer_down(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::SelectTab(TabId(3))]);
    assert!(ui.handle_pointer_move(body0, &mut state).is_empty());
    let actions = ui.handle_pointer_up(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::MoveTabTo(0)]);
}

#[test]
fn tab_drag_cancel_and_window_leave_clear_state() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let body0 = tab_point(&layout, 0);
    let body2 = tab_point(&layout, 2);
    let accent = Palette::for_theme(Theme::Light).accent;

    // Explicit cancel clears drag without emitting MoveTabTo.
    let _ = ui.handle_pointer_down(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    let _ = ui.handle_pointer_move(body2, &mut state);
    let list = build(&mut ui, &state, &mut engine);
    assert!(
        fill_rects(&list)
            .iter()
            .any(|(_, color)| *color == accent.with_alpha(48))
    );
    ui.handle_pointer_cancel();
    let list = build(&mut ui, &state, &mut engine);
    assert!(
        !fill_rects(&list)
            .iter()
            .any(|(_, color)| *color == accent.with_alpha(48))
    );
    let actions = ui.handle_pointer_up(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());

    // Pointer leaving the window cancels the drag.
    let _ = ui.handle_pointer_down(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    let _ = ui.handle_pointer_move(body2, &mut state);
    let _ = ui.handle_pointer_move(Point::new(-1.0, -1.0), &mut state);
    let actions = ui.handle_pointer_up(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());

    // Releasing outside the viewport is ignored as well.
    let _ = ui.handle_pointer_down(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    let _ = ui.handle_pointer_move(body2, &mut state);
    let actions = ui.handle_pointer_up(
        Point::new(-1.0, -1.0),
        MouseButton::Left,
        Modifiers::NONE,
        &mut state,
    );
    assert!(actions.is_empty());
}

#[test]
fn tab_drag_clears_when_tab_list_changes() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let body0 = tab_point(&layout, 0);
    let body2 = tab_point(&layout, 2);

    // Source tab removed while dragging -> render clears drag; release does nothing.
    let _ = ui.handle_pointer_down(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    let _ = ui.handle_pointer_move(body2, &mut state);
    state.tabs.remove(0);
    let _ = build(&mut ui, &state, &mut engine);
    let actions = ui.handle_pointer_up(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());

    // Target tab removed before release -> drag cleared, no stale index.
    let mut state = sample_state();
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let body0 = tab_point(&layout, 0);
    let body2 = tab_point(&layout, 2);
    let _ = ui.handle_pointer_down(body0, MouseButton::Left, Modifiers::NONE, &mut state);
    let _ = ui.handle_pointer_move(body2, &mut state);
    state.tabs.remove(2);
    let _ = build(&mut ui, &state, &mut engine);
    let actions = ui.handle_pointer_up(body2, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());
}

#[test]
fn tab_close_and_context_menu_do_not_start_drag() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let active = layout
        .tabs
        .iter()
        .find(|tab| tab.active)
        .expect("active tab");
    let close = active.close_rect.expect("active tab close button");
    let close_point = Point::new(close.x + close.width * 0.5, close.y + close.height * 0.5);
    let other = tab_point(&layout, 0);

    let actions =
        ui.handle_pointer_down(close_point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::CloseTab(TabId(2))]);
    let _ = ui.handle_pointer_move(other, &mut state);
    let actions = ui.handle_pointer_up(other, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());

    let body = tab_point(&layout, 0);
    let actions = ui.handle_pointer_down(body, MouseButton::Right, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::TabContextMenu(TabId(1), body)]);
    let _ = ui.handle_pointer_move(other, &mut state);
    let actions = ui.handle_pointer_up(other, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());

    let actions = ui.handle_pointer_down(body, MouseButton::Middle, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::CloseTab(TabId(1))]);
    let actions = ui.handle_pointer_up(other, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(actions.is_empty());
}

#[test]
fn pinned_tab_drag_emits_move_index_within_slot_order() {
    let mut state = UiState::new();
    let mut pinned = TabInfo::new(TabId(1), "Pinned", "https://pinned.example/");
    pinned.pinned = true;
    let normal = TabInfo::new(TabId(2), "Normal", "https://normal.example/");
    state.tabs = vec![pinned, normal];
    state.active_tab = Some(TabId(2));
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let pinned_point = tab_point(&layout, 0);
    let normal_point = tab_point(&layout, 1);

    let actions =
        ui.handle_pointer_down(pinned_point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::SelectTab(TabId(1))]);
    assert!(ui.handle_pointer_move(normal_point, &mut state).is_empty());
    let actions =
        ui.handle_pointer_up(normal_point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::MoveTabTo(1)]);
}

#[test]
fn pinned_tab_is_compact_and_has_no_close_button() {
    let mut state = UiState::new();
    let mut pinned = TabInfo::new(TabId(1), "Pinned", "https://pinned.example/");
    pinned.pinned = true;
    let normal = TabInfo::new(TabId(2), "Normal", "https://normal.example/");
    state.tabs = vec![pinned, normal];
    state.active_tab = Some(TabId(2));
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();
    let pinned_layout = layout.tabs.iter().find(|t| t.id == TabId(1)).unwrap();
    let normal_layout = layout.tabs.iter().find(|t| t.id == TabId(2)).unwrap();
    assert!(pinned_layout.pinned);
    assert_eq_f32(pinned_layout.rect.width, 44.0);
    assert!(pinned_layout.close_rect.is_none());
    assert!(pinned_layout.rect.width < normal_layout.rect.width);
    assert!(normal_layout.close_rect.is_some());

    // Clicking the pinned tab still selects it.
    let p = Point::new(
        pinned_layout.rect.x + pinned_layout.rect.width * 0.5,
        pinned_layout.rect.y + pinned_layout.rect.height * 0.5,
    );
    assert_eq!(
        ui.handle_pointer_down(p, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::SelectTab(TabId(1))]
    );
}

#[test]
fn nav_buttons_and_badges_emit_expected_actions() {
    let mut state = sample_state();
    state.blocked_count = 4;
    state.js_enabled = false;
    state.bookmark_active = false;
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let layout = ui.layout().clone();

    fn center(rect: Rect) -> Point {
        Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }

    let point = center(layout.back);
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::Back]
    );
    let point = center(layout.forward);
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::Forward]
    );
    // Reload button: reload when idle, stop when loading.
    let point = center(layout.reload);
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::Reload]
    );
    state.loading = true;
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::Stop]
    );
    state.loading = false;

    let point = center(layout.blocker_badge);
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::ToggleBlockerForHost]
    );
    let point = center(layout.js_badge);
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::ToggleJsForHost]
    );
    let point = center(layout.bookmark_button);
    assert_eq!(
        ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::ToggleBookmark]
    );

    // Downloads button toggles the downloads panel.
    let downloads_point = center(layout.downloads_button);
    assert_eq!(
        ui.handle_pointer_down(
            downloads_point,
            MouseButton::Left,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::OpenPanel(Panel::Downloads)]
    );
    assert_eq!(state.panel, Panel::Downloads);
    // Clicking the anchor again closes the panel (no rebuild needed).
    assert_eq!(
        ui.handle_pointer_down(
            downloads_point,
            MouseButton::Left,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::ClosePanel]
    );
    assert_eq!(state.panel, Panel::None);

    // Menu button toggles the menu panel.
    let menu_point = center(layout.menu_button);
    assert_eq!(
        ui.handle_pointer_down(menu_point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::OpenPanel(Panel::Menu)]
    );
    assert_eq!(state.panel, Panel::Menu);
    assert_eq!(
        ui.handle_pointer_down(menu_point, MouseButton::Left, Modifiers::NONE, &mut state),
        vec![UiAction::ClosePanel]
    );

    // Blocker badge shows the count text.
    assert!(
        texts(&build(&mut ui, &state, &mut engine))
            .iter()
            .any(|t| t == "AD 4")
    );
}

#[test]
fn omnibox_click_focuses_and_places_cursor_approximately() {
    let mut state = sample_state();
    state.omnibox.focused = false;
    state.omnibox.text = "https://example.com/".into();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let omni = ui.layout().omnibox;
    let text_x = ui.layout().omnibox_text_x;

    // Click near the start of the text area.
    let click = Point::new(text_x + 1.0, omni.y + omni.height * 0.5);
    let actions = ui.handle_pointer_down(click, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::FocusOmnibox]);
    assert!(state.omnibox.focused);
    assert_eq_usize(state.omnibox.cursor, 0);

    // Click far right while already focused clamps cursor to end, no action.
    assert!(state.omnibox.focused);
    let click = Point::new(omni.right() - 5.0, omni.y + omni.height * 0.5);
    let actions = ui.handle_pointer_down(click, MouseButton::Left, Modifiers::NONE, &mut state);
    assert!(
        actions.is_empty(),
        "already-focused no action expected: {actions:?}"
    );
    assert_eq!(state.omnibox.cursor, state.omnibox.char_len());

    // Clicking page area blurs the omnibox.
    let page = Point::new(600.0, 400.0);
    let actions = ui.handle_pointer_down(page, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::BlurOmnibox]);
    assert!(!state.omnibox.focused);
}

#[test]
fn suggestions_click_navigates_exact_url() {
    let mut state = sample_state();
    state.omnibox.focused = true;
    state.omnibox.set_text("ex");
    state.omnibox.suggestions = vec![
        SuggestionItem::new("https://example.com/", "Example", SuggestionKind::Bookmark),
        SuggestionItem::new(
            "https://example.org/",
            "Example Org",
            SuggestionKind::History,
        ),
    ];
    state.panel = Panel::Suggestions;
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let dropdown = ui.layout().suggestions.clone().expect("dropdown");
    let row = &dropdown.rows[1];
    let point = Point::new(row.rect.x + 30.0, row.rect.y + row.rect.height * 0.5);
    let actions = ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(
        actions,
        vec![UiAction::NavigateUrl("https://example.org/".into())]
    );
    assert!(!state.omnibox.focused);
    assert_eq!(state.omnibox.text, "https://example.org/");
    assert_eq!(state.panel, Panel::None);
}

#[test]
fn panel_rows_clicks_delete_and_outside_close() {
    let mut state = sample_state();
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
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let panel = ui.layout().panel.clone().expect("history panel");
    let row = panel.rows[0].clone();

    // Clicking the delete button emits delete and keeps the panel open.
    let delete = row.delete_rect.expect("delete button");
    let point = Point::new(
        delete.x + delete.width * 0.5,
        delete.y + delete.height * 0.5,
    );
    let actions = ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(
        actions,
        vec![UiAction::DeleteHistory("https://rust-lang.org/".into())]
    );
    assert_eq!(state.panel, Panel::History);

    // Clicking the row navigates and closes the panel.
    let point = Point::new(row.rect.x + 30.0, row.rect.y + row.rect.height * 0.5);
    let actions = ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(
        actions,
        vec![UiAction::NavigateUrl("https://rust-lang.org/".into())]
    );
    assert_eq!(state.panel, Panel::None);

    // Reopen and click outside the panel -> ClosePanel.
    state.panel = Panel::Bookmarks;
    state.panel_state.bookmarks = vec![PanelRow::new(
        "Docs",
        "https://doc.rust-lang.org/",
        UiAction::NavigateUrl("https://doc.rust-lang.org/".into()),
    )];
    let _ = build(&mut ui, &state, &mut engine);
    let panel = ui.layout().panel.clone().expect("bookmarks panel");
    // Click inside empty panel padding does nothing.
    let actions = ui.handle_pointer_down(
        Point::new(panel.rect.x + 1.0, panel.rect.y + panel.rect.height - 1.0),
        MouseButton::Left,
        Modifiers::NONE,
        &mut state,
    );
    assert!(actions.is_empty());
    assert_eq!(state.panel, Panel::Bookmarks);
    // Click on the page closes the panel.
    let actions = ui.handle_pointer_down(
        Point::new(100.0, 500.0),
        MouseButton::Left,
        Modifiers::NONE,
        &mut state,
    );
    assert_eq!(actions, vec![UiAction::ClosePanel]);
    assert_eq!(state.panel, Panel::None);
}

#[test]
fn menu_row_click_emits_action_and_closes_menu() {
    let mut state = sample_state();
    state.panel = Panel::Menu;
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let panel = ui.layout().panel.clone().expect("menu");
    let row = panel
        .rows
        .iter()
        .find(|r| r.action == UiAction::Quit)
        .unwrap();
    let point = Point::new(row.rect.x + 20.0, row.rect.y + row.rect.height * 0.5);
    let actions = ui.handle_pointer_down(point, MouseButton::Left, Modifiers::NONE, &mut state);
    assert_eq!(actions, vec![UiAction::Quit]);
    assert_eq!(state.panel, Panel::None);

    // Default menu covers all required entries.
    let menu = PanelState::default_menu();
    let labels: Vec<&str> = menu.iter().map(|m| m.label.as_str()).collect();
    for expected in [
        "New tab",
        "History",
        "Bookmarks",
        "Downloads",
        "Settings",
        "Memory",
        "Zoom in",
        "Zoom out",
        "Reset zoom",
        "Quit",
    ] {
        assert!(labels.contains(&expected), "missing menu item {expected}");
    }
    let _ = MenuItem::new("Custom", UiAction::NewTab { url: None });
}

#[test]
fn find_bar_pointer_controls() {
    let mut state = sample_state();
    state.find = Some({
        let mut find = FindUiState::new();
        find.insert_str("abc");
        find.total = 5;
        find.current = 0;
        find
    });
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let find = ui.layout().find.expect("find layout");

    fn center(rect: Rect) -> Point {
        Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }
    assert_eq!(
        ui.handle_pointer_down(
            center(find.next),
            MouseButton::Left,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::FindNext]
    );
    assert_eq!(
        ui.handle_pointer_down(
            center(find.prev),
            MouseButton::Left,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::FindPrev]
    );
    assert_eq!(
        ui.handle_pointer_down(
            center(find.case_toggle),
            MouseButton::Left,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::FindToggleCase]
    );
    assert!(state.find.as_ref().unwrap().case_sensitive);

    // Clicking the input focuses the find field and blurs the omnibox.
    state.omnibox.focused = true;
    let _ = ui.handle_pointer_down(
        center(find.input),
        MouseButton::Left,
        Modifiers::NONE,
        &mut state,
    );
    assert!(state.find.as_ref().unwrap().focused);
    assert!(!state.omnibox.focused);

    // Close button.
    assert_eq!(
        ui.handle_pointer_down(
            center(find.close),
            MouseButton::Left,
            Modifiers::NONE,
            &mut state
        ),
        vec![UiAction::CloseFind]
    );
    assert!(state.find.is_none());
}

#[test]
fn hover_state_tracks_close_button_and_page() {
    let mut state = sample_state();
    let mut engine = TextEngine::new();
    let mut ui = BrowserUi::new(Theme::Light);
    let _ = build(&mut ui, &state, &mut engine);
    let active = ui.layout().tabs.iter().find(|t| t.active).unwrap().clone();
    let close = active.close_rect.unwrap();
    let close_point = Point::new(close.x + close.width * 0.5, close.y + close.height * 0.5);
    assert!(ui.handle_pointer_move(close_point, &mut state).is_empty());
    // Rebuild with hover: close button gets the danger hover tint.
    let list = build(&mut ui, &state, &mut engine);
    assert!(
        fill_rects(&list)
            .iter()
            .any(|(_, c)| *c == Palette::for_theme(Theme::Light).danger.with_alpha(40))
    );
    // Hovering the page clears chrome hover.
    ui.handle_pointer_move(Point::new(500.0, 400.0), &mut state);
    let list = build(&mut ui, &state, &mut engine);
    assert!(
        !fill_rects(&list)
            .iter()
            .any(|(_, c)| *c == Palette::for_theme(Theme::Light).danger.with_alpha(40))
    );
}
