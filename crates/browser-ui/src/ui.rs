//! Stateful chrome widget layer: keyboard, text, pointer and scroll input.

use browser_common::{KeyEvent, Modifiers, MouseButton, Point, TabId};
use browser_platform::theme::{self, Theme};

use crate::cache::{ChromeBuildStats, ChromeLayerCache};
use crate::layout::ChromeLayout;
use crate::state::{Panel, UiAction, UiState};
use crate::text_util::clamp_f32;

/// Whether the platform-primary shortcut modifier (`Mod`) is pressed:
/// Ctrl on Linux/Windows, Cmd/Super on macOS.
pub fn mod_pressed(modifiers: Modifiers) -> bool {
    theme::primary_modifier_pressed(&modifiers)
}

/// Modifier state for the platform-primary shortcut modifier alone.
pub fn primary_modifiers() -> Modifiers {
    if theme::PRIMARY_MOD_IS_SUPER {
        Modifiers {
            meta: true,
            ..Modifiers::NONE
        }
    } else {
        Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        }
    }
}

/// Interactive widget under the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Hover {
    #[default]
    None,
    Tab(TabId),
    TabClose(TabId),
    NewTab,
    Back,
    Forward,
    Reload,
    Omnibox,
    Blocker,
    Js,
    Bookmark,
    Downloads,
    Menu,
    FindPrev,
    FindNext,
    FindCase,
    FindClose,
    FindInput,
    Suggestion(usize),
    PanelRow(usize),
    PanelDelete(usize),
    DownloadCancel(usize),
}

/// Pixels scrolled per unit of `delta_y` in [`BrowserUi::handle_scroll`].
const SCROLL_STEP: f32 = 40.0;

/// Minimum pointer travel in logical pixels before a tab press becomes a drag.
const TAB_DRAG_THRESHOLD: f32 = 5.0;

/// In-progress press/drag on a tab.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TabDrag {
    /// Tab that was pressed.
    pub(crate) tab_id: TabId,
    /// Pointer position where the press occurred.
    pub(crate) start: Point,
    /// Whether pointer travel exceeded [`TAB_DRAG_THRESHOLD`].
    pub(crate) dragging: bool,
    /// Tab slot under the pointer while dragging.
    pub(crate) target_id: Option<TabId>,
}

/// Stateful Chrome UI: theme, last computed layout, hover and scroll offsets.
#[derive(Clone, Debug)]
pub struct BrowserUi {
    pub(crate) theme: Theme,
    pub(crate) layout: ChromeLayout,
    pub(crate) hover: Hover,
    pub(crate) pointer: Point,
    pub(crate) panel_scroll: f32,
    pub(crate) scroll_panel: Panel,
    pub(crate) tab_drag: Option<TabDrag>,
    pub(crate) layers: ChromeLayerCache,
}

impl BrowserUi {
    /// Create a UI with the given theme and empty layout.
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            layout: ChromeLayout::default(),
            hover: Hover::None,
            pointer: Point::ZERO,
            panel_scroll: 0.0,
            scroll_panel: Panel::None,
            tab_drag: None,
            layers: ChromeLayerCache::default(),
        }
    }

    /// Cumulative chrome layer cache statistics (diagnostics/tests).
    pub fn build_stats(&self) -> ChromeBuildStats {
        self.layers.stats
    }

    /// Switch the active theme.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Current theme.
    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Geometry from the most recent [`BrowserUi::build_display_list_arc`] call.
    pub fn layout(&self) -> &ChromeLayout {
        &self.layout
    }

    /// Floating status text for the current state, if a URL is hovered.
    pub fn status_text<'a>(&self, state: &'a UiState) -> Option<&'a str> {
        state
            .status_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn blur_omnibox(state: &mut UiState) -> bool {
        if state.omnibox.focused {
            state.omnibox.focused = false;
            state.omnibox.selection = None;
            state.omnibox.preedit = None;
            state.omnibox.selected_suggestion = None;
            if state.panel == Panel::Suggestions {
                state.panel = Panel::None;
            }
            true
        } else {
            false
        }
    }

    fn blur_find(state: &mut UiState) {
        if let Some(find) = state.find.as_mut() {
            find.focused = false;
            find.selection = None;
            find.preedit = None;
        }
    }

    fn focus_omnibox(state: &mut UiState, select_all: bool) -> Vec<UiAction> {
        Self::blur_find(state);
        state.omnibox.focused = true;
        state.omnibox.preedit = None;
        if select_all {
            state.omnibox.select_all();
        } else {
            state.omnibox.selection = None;
        }
        state.panel = if state.omnibox.suggestions.is_empty() {
            Panel::None
        } else {
            Panel::Suggestions
        };
        let mut actions = vec![UiAction::FocusOmnibox];
        if select_all {
            actions.push(UiAction::SelectAllOmnibox);
        }
        actions
    }

    fn open_find(state: &mut UiState) -> Vec<UiAction> {
        Self::blur_omnibox(state);
        state.panel = Panel::None;
        match state.find.as_mut() {
            Some(find) => {
                find.focused = true;
                find.select_all();
            }
            None => {
                state.find = Some(crate::state::FindUiState::new());
            }
        }
        vec![UiAction::OpenFind]
    }

    fn toggle_panel(state: &mut UiState, panel: Panel) -> Vec<UiAction> {
        Self::blur_omnibox(state);
        Self::blur_find(state);
        if state.panel == panel {
            state.panel = Panel::None;
            vec![UiAction::ClosePanel]
        } else {
            state.panel = panel;
            vec![UiAction::OpenPanel(panel)]
        }
    }

    fn close_find(state: &mut UiState) -> Vec<UiAction> {
        state.find = None;
        vec![UiAction::CloseFind]
    }

    /// Handle a key press, implementing the docs/06 §1.4 shortcuts and
    /// focus-specific editing keys. Plain printable text is handled by
    /// [`BrowserUi::handle_text`]; keys that belong to the page return an empty
    /// vector so the app can route them to the engine.
    pub fn handle_key(&mut self, key: &KeyEvent, state: &mut UiState) -> Vec<UiAction> {
        let m = key.modifiers;
        let modk = mod_pressed(m);
        let id = key_ident(key);
        let shift = m.shift;
        let alt = m.alt;

        // --- Tab cycling: Ctrl+Tab / Ctrl+Shift+Tab (all platforms) and
        // Cmd+Option+Left/Right on macOS.
        if id == "tab" && (m.ctrl || modk) && !alt {
            return vec![if shift {
                UiAction::PrevTab
            } else {
                UiAction::NextTab
            }];
        }
        if theme::PRIMARY_MOD_IS_SUPER && modk && alt && (id == "arrowleft" || id == "arrowright") {
            return vec![if id == "arrowleft" {
                UiAction::PrevTab
            } else {
                UiAction::NextTab
            }];
        }

        // --- Mod+Shift+T (restore closed tab) must win over Mod+T.
        if modk && shift && !alt && id == "t" {
            return vec![UiAction::UndoCloseTab];
        }

        // --- Primary-modifier shortcuts.
        if modk && !alt {
            let handled = match id.as_str() {
                "t" => Some(vec![UiAction::NewTab { url: None }]),
                "w" => state.active_tab.map(|id| vec![UiAction::CloseTab(id)]),
                "l" => Some(Self::focus_omnibox(state, true)),
                "r" => Some(vec![if shift {
                    UiAction::ReloadIgnoringCache
                } else {
                    UiAction::Reload
                }]),
                "f" => Some(Self::open_find(state)),
                "d" => Some(vec![UiAction::ToggleBookmark]),
                "h" => Some(Self::toggle_panel(state, Panel::History)),
                "y" if theme::PRIMARY_MOD_IS_SUPER => {
                    Some(Self::toggle_panel(state, Panel::History))
                }
                "j" => Some(Self::toggle_panel(state, Panel::Downloads)),
                "g" => Some(vec![if shift {
                    UiAction::FindPrev
                } else {
                    UiAction::FindNext
                }]),
                "=" | "+" => Some(vec![UiAction::ZoomIn]),
                "-" => Some(vec![UiAction::ZoomOut]),
                "0" => Some(vec![UiAction::ZoomReset]),
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" if !shift => {
                    let idx = id.parse::<usize>().unwrap_or(1).saturating_sub(1);
                    state
                        .tabs
                        .get(idx)
                        .map(|tab| vec![UiAction::SelectTab(tab.id)])
                }
                "9" if !shift => state
                    .tabs
                    .last()
                    .map(|tab| vec![UiAction::SelectTab(tab.id)]),
                "[" if theme::PRIMARY_MOD_IS_SUPER => Some(vec![UiAction::Back]),
                "]" if theme::PRIMARY_MOD_IS_SUPER => Some(vec![UiAction::Forward]),
                _ => None,
            };
            if let Some(actions) = handled {
                return actions;
            }
        }

        // --- Alt+D focuses the omnibox; Alt+Left/Right navigate history.
        if alt && !m.ctrl && !m.meta {
            match id.as_str() {
                "d" => return Self::focus_omnibox(state, true),
                "arrowleft" => return vec![UiAction::Back],
                "arrowright" => return vec![UiAction::Forward],
                _ => {}
            }
        }

        // --- F5 reload (Shift+F5 ignores cache).
        if id == "f5" && !modk {
            return vec![if shift {
                UiAction::ReloadIgnoringCache
            } else {
                UiAction::Reload
            }];
        }

        // --- Escape: omnibox/suggestions -> find -> panel -> stop loading.
        if id == "escape" {
            if state.omnibox.focused {
                Self::blur_omnibox(state);
                return vec![UiAction::BlurOmnibox];
            }
            if state.panel == Panel::Suggestions {
                state.panel = Panel::None;
                return vec![UiAction::ClosePanel];
            }
            if state.find.is_some() {
                return Self::close_find(state);
            }
            if state.panel != Panel::None {
                state.panel = Panel::None;
                return vec![UiAction::ClosePanel];
            }
            if state.loading {
                return vec![UiAction::Stop];
            }
            return Vec::new();
        }

        // --- Find bar editing (when focused).
        if state.find.as_ref().is_some_and(|find| find.focused) {
            if modk && id == "a" {
                if let Some(find) = state.find.as_mut() {
                    find.select_all();
                }
                return Vec::new();
            }
            if modk && id == "c" {
                return Vec::new();
            }
            let changed_query = {
                let Some(find) = state.find.as_mut() else {
                    return Vec::new();
                };
                match id.as_str() {
                    "enter" => {
                        return vec![if shift {
                            UiAction::FindPrev
                        } else {
                            UiAction::FindNext
                        }];
                    }
                    "backspace" => find.backspace(),
                    "delete" => find.delete(),
                    "arrowleft" => {
                        find.move_left();
                        false
                    }
                    "arrowright" => {
                        find.move_right();
                        false
                    }
                    "home" => {
                        find.move_home();
                        false
                    }
                    "end" => {
                        find.move_end();
                        false
                    }
                    _ => false,
                }
            };
            if changed_query && let Some(find) = state.find.as_ref() {
                return vec![UiAction::FindQuery(find.query.clone())];
            }
            return Vec::new();
        }

        // --- Omnibox editing (when focused).
        if state.omnibox.focused {
            if modk && id == "a" {
                state.omnibox.select_all();
                return vec![UiAction::SelectAllOmnibox];
            }
            if modk && id == "c" {
                return vec![UiAction::CopyAddress];
            }
            match id.as_str() {
                "enter" => {
                    let action = state.omnibox.submit();
                    if let Some(action) = action {
                        state.omnibox.focused = false;
                        state.omnibox.selection = None;
                        state.omnibox.preedit = None;
                        state.omnibox.selected_suggestion = None;
                        if state.panel == Panel::Suggestions {
                            state.panel = Panel::None;
                        }
                        if let UiAction::NavigateUrl(url) = &action {
                            state.omnibox.set_text(url.clone());
                        }
                        return vec![action];
                    }
                    return Vec::new();
                }
                "backspace" => {
                    if state.omnibox.backspace() {
                        return vec![UiAction::OmniboxTextChanged(state.omnibox.text.clone())];
                    }
                    return Vec::new();
                }
                "delete" => {
                    if state.omnibox.delete() {
                        return vec![UiAction::OmniboxTextChanged(state.omnibox.text.clone())];
                    }
                    return Vec::new();
                }
                "arrowleft" => {
                    state.omnibox.move_left();
                    return Vec::new();
                }
                "arrowright" => {
                    state.omnibox.move_right();
                    return Vec::new();
                }
                "home" => {
                    state.omnibox.move_home();
                    return Vec::new();
                }
                "end" => {
                    state.omnibox.move_end();
                    return Vec::new();
                }
                "arrowdown" => {
                    state.omnibox.select_next_suggestion();
                    return Vec::new();
                }
                "arrowup" => {
                    state.omnibox.select_prev_suggestion();
                    return Vec::new();
                }
                _ => {}
            }
            return Vec::new();
        }

        // Nothing chrome-focused: the app routes the key to the page.
        Vec::new()
    }

    /// Handle committed text input (typing, IME commit, paste) for the focused
    /// omnibox or find bar.
    pub fn handle_text(&mut self, text: &str, state: &mut UiState) -> Vec<UiAction> {
        if text.is_empty() {
            return Vec::new();
        }
        if state.omnibox.focused {
            state.omnibox.insert_str(text);
            state.omnibox.selected_suggestion = None;
            return vec![UiAction::OmniboxTextChanged(state.omnibox.text.clone())];
        }
        if let Some(find) = state.find.as_mut()
            && find.focused
        {
            find.insert_str(text);
            return vec![UiAction::FindQuery(find.query.clone())];
        }
        Vec::new()
    }

    /// Store or clear uncommitted IME preedit text for display in the focused
    /// text field without committing it.
    pub fn handle_ime_preedit(&mut self, preedit: Option<&str>, state: &mut UiState) {
        let value = preedit.map(str::to_string).filter(|text| !text.is_empty());
        if state.omnibox.focused {
            state.omnibox.preedit = value;
        } else if let Some(find) = state.find.as_mut()
            && find.focused
        {
            find.preedit = value;
        }
    }

    /// Update hover state from pointer position. Link hover is handled by the
    /// engine; this only returns chrome actions (currently none).
    ///
    /// While a tab press is in progress this also tracks the drag threshold and
    /// the target tab slot, and cancels the drag if the pointer leaves the
    /// window or the source tab disappears.
    pub fn handle_pointer_move(&mut self, point: Point, state: &mut UiState) -> Vec<UiAction> {
        self.handle_pointer_move_ex(point, state).0
    }

    /// Like [`BrowserUi::handle_pointer_move`], also returning whether any
    /// chrome hover or tab-drag visual state changed.
    pub fn handle_pointer_move_ex(
        &mut self,
        point: Point,
        state: &mut UiState,
    ) -> (Vec<UiAction>, bool) {
        self.pointer = point;
        let old_hover = self.hover;
        let old_drag = self.tab_drag.clone();
        if !self.point_in_viewport(point) {
            // Pointer left the window: abandon any in-progress drag.
            self.tab_drag = None;
        } else {
            let source_missing = self
                .tab_drag
                .as_ref()
                .is_some_and(|drag| !state.tabs.iter().any(|tab| tab.id == drag.tab_id));
            if source_missing {
                self.tab_drag = None;
            }
            let target_id = tab_slot_at_x(&self.layout, point.x)
                .and_then(|idx| self.layout.tabs.get(idx))
                .map(|tab| tab.id);
            if let Some(drag) = self.tab_drag.as_mut() {
                if !drag.dragging && drag_distance_exceeded(drag.start, point) {
                    drag.dragging = true;
                }
                drag.target_id = if drag.dragging { target_id } else { None };
            }
        }
        self.hover = if self.tab_drag.as_ref().is_some_and(|drag| drag.dragging) {
            Hover::None
        } else {
            self.hover_at(point, state)
        };
        let visual_changed = self.hover != old_hover || self.tab_drag != old_drag;
        (Vec::new(), visual_changed)
    }

    /// Handle a pointer press using the most recent chrome layout.
    pub fn handle_pointer_down(
        &mut self,
        point: Point,
        button: MouseButton,
        _modifiers: Modifiers,
        state: &mut UiState,
    ) -> Vec<UiAction> {
        self.pointer = point;
        self.tab_drag = None;
        if button == MouseButton::Back {
            return vec![UiAction::Back];
        }
        if button == MouseButton::Forward {
            return vec![UiAction::Forward];
        }
        let left = button == MouseButton::Left;
        let layout = self.layout.clone();
        if layout.viewport.width <= 0.0 || layout.viewport.height <= 0.0 {
            return Vec::new();
        }

        // Suggestions dropdown sits above panels.
        if let Some(dropdown) = &layout.suggestions
            && dropdown.rect.contains(point)
        {
            if left && let Some(row) = dropdown.rows.iter().find(|row| row.rect.contains(point)) {
                state.omnibox.set_text(row.url.clone());
                state.omnibox.focused = false;
                state.omnibox.selected_suggestion = None;
                state.omnibox.preedit = None;
                state.panel = Panel::None;
                self.hover = Hover::None;
                return vec![UiAction::NavigateUrl(row.url.clone())];
            }
            return Vec::new();
        }

        // Open list panel (menu/history/bookmarks/downloads).
        let mut actions: Vec<UiAction> = Vec::new();
        if let Some(panel) = &layout.panel {
            if panel.rect.contains(point) {
                if !left {
                    return Vec::new();
                }
                let Some(row) = layout.panel_row_at(point) else {
                    return Vec::new();
                };
                if let (Some(rect), Some(action)) = (&row.delete_rect, &row.delete_action)
                    && rect.contains(point)
                {
                    return vec![action.clone()];
                }
                if let (Some(rect), Some(action)) = (&row.cancel_rect, &row.cancel_action)
                    && rect.contains(point)
                {
                    return vec![action.clone()];
                }
                let action = row.action.clone();
                state.panel = Panel::None;
                self.hover = Hover::None;
                self.panel_scroll = 0.0;
                return vec![action];
            }
            // Click outside an open panel closes it, unless the click lands on
            // the button that owns the panel (toggle-off handled below).
            let anchor_hit = match state.panel {
                Panel::Menu => layout.menu_button.contains(point),
                Panel::Downloads => layout.downloads_button.contains(point),
                _ => false,
            };
            if anchor_hit {
                state.panel = Panel::None;
                self.hover = Hover::None;
                self.panel_scroll = 0.0;
                return vec![UiAction::ClosePanel];
            }
            state.panel = Panel::None;
            self.panel_scroll = 0.0;
            actions.push(UiAction::ClosePanel);
        }

        // Find bar.
        if let Some(find_layout) = layout.find
            && find_layout.bar.contains(point)
        {
            if left {
                if find_layout.close.contains(point) {
                    state.find = None;
                    self.hover = Hover::None;
                    actions.push(UiAction::CloseFind);
                    return actions;
                }
                if find_layout.prev.contains(point) {
                    actions.push(UiAction::FindPrev);
                    return actions;
                }
                if find_layout.next.contains(point) {
                    actions.push(UiAction::FindNext);
                    return actions;
                }
                if find_layout.case_toggle.contains(point) {
                    if let Some(find) = state.find.as_mut() {
                        find.case_sensitive = !find.case_sensitive;
                    }
                    actions.push(UiAction::FindToggleCase);
                    return actions;
                }
                if find_layout.input.contains(point) {
                    Self::blur_omnibox(state);
                    if let Some(find) = state.find.as_mut() {
                        find.focused = true;
                        find.selection = None;
                        find.preedit = None;
                        let cw = find_layout.char_width.max(1.0);
                        let idx = ((point.x - find_layout.text_x) / cw).round().max(0.0) as usize;
                        find.cursor = idx.min(find.char_len());
                    }
                    return actions;
                }
            }
            if let Some(find) = state.find.as_mut() {
                find.focused = false;
                find.selection = None;
                find.preedit = None;
            }
            return actions;
        }

        // Clicking anywhere outside the omnibox field blurs it (unless handled
        // above, e.g. inside the suggestion dropdown).
        if state.omnibox.focused && !layout.omnibox.contains(point) {
            Self::blur_omnibox(state);
            actions.push(UiAction::BlurOmnibox);
        }

        // Tab strip.
        if layout.tab_bar.contains(point) {
            if layout.new_tab.contains(point) && left {
                actions.push(UiAction::NewTab { url: None });
                return actions;
            }
            if let Some(tab) = layout.tab_at(point) {
                let id = tab.id;
                if left {
                    if let Some(close) = tab.close_rect
                        && close.contains(point)
                    {
                        actions.push(UiAction::CloseTab(id));
                        return actions;
                    }
                    // Selection still happens on press; moving past the drag
                    // threshold may additionally reorder the tab on release.
                    self.tab_drag = Some(TabDrag {
                        tab_id: id,
                        start: point,
                        dragging: false,
                        target_id: None,
                    });
                    actions.push(UiAction::SelectTab(id));
                    return actions;
                }
                if button == MouseButton::Middle {
                    actions.push(UiAction::CloseTab(id));
                    return actions;
                }
                if button == MouseButton::Right {
                    actions.push(UiAction::TabContextMenu(id, point));
                    return actions;
                }
            }
            return actions;
        }

        // Navigation bar and controls.
        if layout.nav_bar.contains(point) {
            if left {
                if layout.back.contains(point) {
                    actions.push(UiAction::Back);
                    return actions;
                }
                if layout.forward.contains(point) {
                    actions.push(UiAction::Forward);
                    return actions;
                }
                if layout.reload.contains(point) {
                    actions.push(if state.loading {
                        UiAction::Stop
                    } else {
                        UiAction::Reload
                    });
                    return actions;
                }
                if layout.blocker_badge.contains(point) {
                    actions.push(UiAction::ToggleBlockerForHost);
                    return actions;
                }
                if layout.js_badge.contains(point) {
                    actions.push(UiAction::ToggleJsForHost);
                    return actions;
                }
                if layout.bookmark_button.contains(point) {
                    actions.push(UiAction::ToggleBookmark);
                    return actions;
                }
                if layout.downloads_button.contains(point) {
                    actions.extend(Self::toggle_panel(state, Panel::Downloads));
                    return actions;
                }
                if layout.menu_button.contains(point) {
                    actions.extend(Self::toggle_panel(state, Panel::Menu));
                    return actions;
                }
                if layout.omnibox.contains(point) {
                    let was_focused = state.omnibox.focused;
                    Self::blur_find(state);
                    if state.omnibox.text.is_empty()
                        && let Some(url) = state.active_omnibox_url().map(str::to_string)
                    {
                        state.omnibox.set_text(url);
                    }
                    state.omnibox.focused = true;
                    state.omnibox.selection = None;
                    state.omnibox.preedit = None;
                    let cw = layout.omnibox_char_width.max(1.0);
                    let idx = ((point.x - layout.omnibox_text_x) / cw).round().max(0.0) as usize;
                    state.omnibox.cursor = idx.min(state.omnibox.char_len());
                    if state.omnibox.suggestions.is_empty() {
                        state.panel = Panel::None;
                    } else {
                        state.panel = Panel::Suggestions;
                    }
                    if !was_focused {
                        actions.push(UiAction::FocusOmnibox);
                    }
                    return actions;
                }
            }
            // Click on empty nav-bar space: blur inputs.
            if state.omnibox.focused {
                Self::blur_omnibox(state);
                actions.push(UiAction::BlurOmnibox);
            }
            Self::blur_find_quiet(state);
            return actions;
        }

        // Page area / elsewhere: close transient chrome focus.
        if state.omnibox.focused {
            Self::blur_omnibox(state);
            actions.push(UiAction::BlurOmnibox);
        }
        Self::blur_find_quiet(state);
        actions
    }

    /// Handle a pointer release. Completes a tab drag started by
    /// [`BrowserUi::handle_pointer_down`] and emits [`UiAction::MoveTabTo`] when
    /// the pointer ended over a different tab slot.
    pub fn handle_pointer_up(
        &mut self,
        point: Point,
        button: MouseButton,
        _modifiers: Modifiers,
        state: &mut UiState,
    ) -> Vec<UiAction> {
        self.pointer = point;
        if button != MouseButton::Left {
            return Vec::new();
        }
        let Some(drag) = self.tab_drag.take() else {
            return Vec::new();
        };
        if !self.point_in_viewport(point) {
            self.hover = Hover::None;
            return Vec::new();
        }
        self.hover = self.hover_at(point, state);
        if !drag.dragging && !drag_distance_exceeded(drag.start, point) {
            return Vec::new();
        }
        let Some(source_idx) = state.tabs.iter().position(|tab| tab.id == drag.tab_id) else {
            return Vec::new();
        };
        let Some(target_id) = tab_slot_at_x(&self.layout, point.x)
            .and_then(|idx| self.layout.tabs.get(idx))
            .map(|tab| tab.id)
        else {
            return Vec::new();
        };
        let Some(target_idx) = state.tabs.iter().position(|tab| tab.id == target_id) else {
            return Vec::new();
        };
        if target_idx == source_idx {
            return Vec::new();
        }
        vec![UiAction::MoveTabTo(target_idx)]
    }

    /// Cancel any in-progress pointer gesture (pointer left the window, window
    /// focus lost, Escape, ...), clearing tab-drag state.
    pub fn handle_pointer_cancel(&mut self) {
        self.tab_drag = None;
        self.hover = Hover::None;
    }

    fn point_in_viewport(&self, point: Point) -> bool {
        let viewport = self.layout.viewport;
        viewport.width > 0.0
            && viewport.height > 0.0
            && point.x.is_finite()
            && point.y.is_finite()
            && point.x >= 0.0
            && point.y >= 0.0
            && point.x <= viewport.width
            && point.y <= viewport.height
    }

    /// Scroll the open panel list. Returns `true` when the event was consumed
    /// (pointer over an open panel), `false` so the app scrolls the page.
    ///
    /// Positive `delta_y` scrolls toward the top of the list (winit convention).
    pub fn handle_scroll(&mut self, delta_y: f32, state: &mut UiState) -> bool {
        if !matches!(
            state.panel,
            Panel::Menu | Panel::History | Panel::Bookmarks | Panel::Downloads
        ) {
            if let Some(dropdown) = self.layout.suggestions.as_ref() {
                return state.omnibox.focused && dropdown.rect.contains(self.pointer);
            }
            return false;
        }
        let Some(panel) = self.layout.panel.as_ref() else {
            return false;
        };
        if !panel.rect.contains(self.pointer) {
            return false;
        }
        let max_scroll = panel.max_scroll;
        if max_scroll > 0.0 && delta_y.is_finite() {
            self.panel_scroll =
                clamp_f32(self.panel_scroll - delta_y * SCROLL_STEP, 0.0, max_scroll);
        }
        true
    }

    fn blur_find_quiet(state: &mut UiState) {
        Self::blur_find(state);
    }

    fn hover_at(&self, point: Point, state: &UiState) -> Hover {
        let layout = &self.layout;
        if layout.viewport.width <= 0.0 || layout.viewport.height <= 0.0 {
            return Hover::None;
        }
        if let Some(dropdown) = &layout.suggestions
            && dropdown.rect.contains(point)
        {
            return dropdown
                .rows
                .iter()
                .find(|row| row.rect.contains(point))
                .map(|row| Hover::Suggestion(row.index))
                .unwrap_or(Hover::None);
        }
        if let Some(panel) = &layout.panel {
            if let Some(row) = layout.panel_row_at(point) {
                if let (Some(rect), Some(_)) = (&row.delete_rect, &row.delete_action)
                    && rect.contains(point)
                {
                    return Hover::PanelDelete(row.index);
                }
                if let (Some(rect), Some(_)) = (&row.cancel_rect, &row.cancel_action)
                    && rect.contains(point)
                {
                    return Hover::DownloadCancel(row.index);
                }
                return Hover::PanelRow(row.index);
            }
            if panel.rect.contains(point) {
                return Hover::None;
            }
        }
        if let Some(find) = layout.find
            && find.bar.contains(point)
        {
            if find.close.contains(point) {
                return Hover::FindClose;
            }
            if find.prev.contains(point) {
                return Hover::FindPrev;
            }
            if find.next.contains(point) {
                return Hover::FindNext;
            }
            if find.case_toggle.contains(point) {
                return Hover::FindCase;
            }
            if find.input.contains(point) {
                return Hover::FindInput;
            }
            return Hover::None;
        }
        if layout.tab_bar.contains(point) {
            if layout.new_tab.contains(point) {
                return Hover::NewTab;
            }
            if let Some(tab) = layout.tab_at(point) {
                if tab.close_rect.is_some_and(|close| close.contains(point)) {
                    return Hover::TabClose(tab.id);
                }
                return Hover::Tab(tab.id);
            }
            return Hover::None;
        }
        if layout.nav_bar.contains(point) {
            if layout.back.contains(point) {
                return Hover::Back;
            }
            if layout.forward.contains(point) {
                return Hover::Forward;
            }
            if layout.reload.contains(point) {
                return Hover::Reload;
            }
            if layout.blocker_badge.contains(point) {
                return Hover::Blocker;
            }
            if layout.js_badge.contains(point) {
                return Hover::Js;
            }
            if layout.bookmark_button.contains(point) {
                return Hover::Bookmark;
            }
            if layout.downloads_button.contains(point) {
                return Hover::Downloads;
            }
            if layout.menu_button.contains(point) {
                return Hover::Menu;
            }
            if layout.omnibox.contains(point) {
                return Hover::Omnibox;
            }
        }
        let _ = state;
        Hover::None
    }
}

fn drag_distance_exceeded(start: Point, current: Point) -> bool {
    let dx = current.x - start.x;
    let dy = current.y - start.y;
    dx * dx + dy * dy > TAB_DRAG_THRESHOLD * TAB_DRAG_THRESHOLD
}

/// Index into `layout.tabs` for the tab slot at pointer `x`, clamping to the
/// first/last tab when the pointer is outside the laid-out strip.
fn tab_slot_at_x(layout: &ChromeLayout, x: f32) -> Option<usize> {
    let first = layout.tabs.first()?;
    if x < first.rect.x {
        return Some(0);
    }
    for (idx, tab) in layout.tabs.iter().enumerate() {
        if x < tab.rect.right() {
            return Some(idx);
        }
    }
    Some(layout.tabs.len() - 1)
}

/// Normalize a key event to a lower-case identifier.
///
/// Prefers physical `code` for letters/digits/punctuation and falls back to the
/// logical `key` name for named keys (`Enter`, `ArrowLeft`, ...).
fn key_ident(key: &KeyEvent) -> String {
    let code = key.code.as_str();
    if let Some(rest) = code.strip_prefix("Key")
        && rest.len() == 1
        && rest.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return rest.to_ascii_lowercase();
    }
    if let Some(rest) = code.strip_prefix("Digit")
        && rest.len() == 1
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return rest.to_string();
    }
    if let Some(rest) = code.strip_prefix("Numpad")
        && rest.len() == 1
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return rest.to_ascii_lowercase();
    }
    let mapped = match code {
        "Equal" => Some("="),
        "Minus" => Some("-"),
        "BracketLeft" => Some("["),
        "BracketRight" => Some("]"),
        "Comma" => Some(","),
        "Period" => Some("."),
        "Slash" => Some("/"),
        "NumpadAdd" => Some("+"),
        "NumpadSubtract" => Some("-"),
        _ => None,
    };
    if let Some(value) = mapped {
        return value.to_string();
    }
    let logical = key.key.as_str();
    if logical.is_empty() {
        code.to_ascii_lowercase()
    } else {
        logical.to_ascii_lowercase()
    }
}
