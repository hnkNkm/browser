//! Per-layer chrome display-list caching and render-input signatures.
//!
//! The chrome display list is split into independently rendered layers (bars,
//! tab strip, navigation bar, find bar, suggestions, panels, status overlay).
//! Each layer stores the hit-test geometry it produced, keyed by a signature of
//! every UI state input that layer reads. Rebuilding the chrome only re-renders
//! layers whose signature changed and splices their items into a combined
//! display list without cloning unchanged layers.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use browser_common::{ImageId, Rect, TabId};
use browser_gfx::{DisplayItem, DisplayList};
use browser_platform::theme::Theme;

use crate::layout::{FindLayout, PanelLayout, SuggestionsLayout, TabLayout};
use crate::render::SUGGESTION_ROW_HEIGHT;
use crate::state::{
    CHROME_HEIGHT, DownloadRow, Panel, PanelRow, SuggestionItem, UiAction, UiState, is_new_tab_url,
};
use crate::ui::{BrowserUi, Hover};

/// Layer indices in combined display-list paint order.
pub(crate) const LAYER_BARS: usize = 0;
pub(crate) const LAYER_TABS: usize = 1;
pub(crate) const LAYER_NAV: usize = 2;
pub(crate) const LAYER_FIND: usize = 3;
pub(crate) const LAYER_SUGGESTIONS: usize = 4;
pub(crate) const LAYER_PANEL: usize = 5;
pub(crate) const LAYER_STATUS: usize = 6;
/// Number of independently cached chrome layers.
pub(crate) const CHROME_LAYER_COUNT: usize = 7;

/// Cumulative layer cache statistics (diagnostics/tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChromeBuildStats {
    /// Number of layer display lists rendered from scratch.
    pub layer_rebuilds: u64,
    /// Number of layer cache hits (geometry restored, items reused).
    pub layer_reuses: u64,
}

/// Cached output of one chrome layer.
#[derive(Clone, Debug, Default)]
pub(crate) struct LayerEntry<S> {
    pub(crate) signature: Option<u64>,
    pub(crate) snapshot: S,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BarsSnapshot {
    pub(crate) tab_bar: Rect,
    pub(crate) nav_bar: Rect,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TabsSnapshot {
    pub(crate) tabs: Vec<TabLayout>,
    pub(crate) new_tab: Rect,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct NavSnapshot {
    pub(crate) back: Rect,
    pub(crate) forward: Rect,
    pub(crate) reload: Rect,
    pub(crate) menu_button: Rect,
    pub(crate) downloads_button: Rect,
    pub(crate) bookmark_button: Rect,
    pub(crate) js_badge: Rect,
    pub(crate) blocker_badge: Rect,
    pub(crate) omnibox: Rect,
    pub(crate) omnibox_text_x: f32,
    pub(crate) omnibox_char_width: f32,
    pub(crate) loading_bar: Rect,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FindSnapshot {
    pub(crate) find_bar: Option<Rect>,
    pub(crate) find: Option<FindLayout>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SuggestionsSnapshot {
    pub(crate) suggestions: Option<SuggestionsLayout>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PanelSnapshot {
    pub(crate) panel: Option<PanelLayout>,
    pub(crate) scroll_offset: f32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StatusSnapshot {
    pub(crate) status: Option<Rect>,
}

/// Per-layer layout cache and combined display list owned by [`BrowserUi`].
#[derive(Clone, Debug, Default)]
pub(crate) struct ChromeLayerCache {
    pub(crate) bars: LayerEntry<BarsSnapshot>,
    pub(crate) tabs: LayerEntry<TabsSnapshot>,
    pub(crate) nav: LayerEntry<NavSnapshot>,
    pub(crate) find: LayerEntry<FindSnapshot>,
    pub(crate) suggestions: LayerEntry<SuggestionsSnapshot>,
    pub(crate) panel: LayerEntry<PanelSnapshot>,
    pub(crate) status: LayerEntry<StatusSnapshot>,
    /// Combined chrome items in layer paint order.
    pub(crate) materialized: Arc<DisplayList>,
    /// Item count of each layer inside [`Self::materialized`].
    pub(crate) layer_counts: [usize; CHROME_LAYER_COUNT],
    /// Whether a build has run at least once.
    pub(crate) initialized: bool,
    /// Whether the most recent build used an empty viewport.
    pub(crate) empty: bool,
    pub(crate) stats: ChromeBuildStats,
}

impl ChromeLayerCache {
    /// Replace the items belonging to `layer` in the combined display list.
    ///
    /// Items are moved into the combined list (no cloning of other layers);
    /// the list is only cloned when another holder still references it.
    pub(crate) fn replace_layer(&mut self, layer: usize, items: Vec<DisplayItem>) {
        if layer >= CHROME_LAYER_COUNT {
            return;
        }
        let start: usize = self.layer_counts[..layer].iter().sum();
        let list = Arc::make_mut(&mut self.materialized);
        // Reset DisplayList's lazy clip/scrollbar caches after mutating items.
        let mut fresh = DisplayList::new();
        fresh.items = std::mem::take(&mut list.items);
        *list = fresh;
        let len = list.items.len();
        let start = start.min(len);
        let end = (start + self.layer_counts[layer]).min(len);
        let count = items.len();
        list.items.splice(start..end, items);
        self.layer_counts[layer] = count;
    }

    /// Shared reference to the combined display list, without cloning items.
    pub(crate) fn materialized_arc(&self) -> Arc<DisplayList> {
        Arc::clone(&self.materialized)
    }
}

/// Incremental signature builder for a layer's render inputs.
struct Sig(DefaultHasher);

impl Sig {
    fn base(theme: Theme, width: f32, height: f32) -> Self {
        let mut sig = Self(DefaultHasher::new());
        theme.hash(&mut sig.0);
        sig.f32(width);
        sig.f32(height);
        sig
    }

    fn finish(self) -> u64 {
        self.0.finish()
    }

    fn u8(&mut self, value: u8) {
        self.0.write_u8(value);
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn u32(&mut self, value: u32) {
        self.0.write_u32(value);
    }

    fn usize(&mut self, value: usize) {
        self.0.write_usize(value);
    }

    fn f32(&mut self, value: f32) {
        self.0.write_u32(value.to_bits());
    }

    fn str(&mut self, value: &str) {
        self.usize(value.len());
        self.0.write(value.as_bytes());
    }

    fn opt_str(&mut self, value: Option<&str>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.str(value);
            }
            None => self.u8(0),
        }
    }

    fn opt_usize(&mut self, value: Option<usize>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.usize(value);
            }
            None => self.u8(0),
        }
    }

    fn opt_f32(&mut self, value: Option<f32>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.f32(value);
            }
            None => self.u8(0),
        }
    }

    fn opt_range(&mut self, value: Option<(usize, usize)>) {
        match value {
            Some((a, b)) => {
                self.u8(1);
                self.usize(a);
                self.usize(b);
            }
            None => self.u8(0),
        }
    }

    fn tab_id(&mut self, id: TabId) {
        self.0.write_u64(id.0);
    }

    fn opt_tab_id(&mut self, id: Option<TabId>) {
        match id {
            Some(id) => {
                self.u8(1);
                self.tab_id(id);
            }
            None => self.u8(0),
        }
    }

    fn opt_image_id(&mut self, id: Option<ImageId>) {
        match id {
            Some(id) => {
                self.u8(1);
                self.0.write_u64(id.0);
            }
            None => self.u8(0),
        }
    }

    fn hover(&mut self, hover: Hover) {
        hover.hash(&mut self.0);
    }

    /// Hash `hover` only when it is a variant that affects the layer.
    fn layer_hover(&mut self, hover: Hover, relevant: fn(Hover) -> bool) {
        if relevant(hover) {
            self.u8(1);
            self.hover(hover);
        } else {
            self.u8(0);
        }
    }

    fn action(&mut self, action: &UiAction) {
        action.hash(&mut self.0);
    }

    fn opt_action(&mut self, action: Option<&UiAction>) {
        match action {
            Some(action) => {
                self.u8(1);
                self.action(action);
            }
            None => self.u8(0),
        }
    }
}

pub(crate) fn bars_signature(theme: Theme, width: f32, height: f32) -> u64 {
    Sig::base(theme, width, height).finish()
}

pub(crate) fn tabs_signature(
    theme: Theme,
    width: f32,
    height: f32,
    state: &UiState,
    ui: &BrowserUi,
) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    sig.opt_tab_id(state.active_tab);
    let hover_relevant = match ui.hover {
        Hover::NewTab => true,
        Hover::Tab(id) | Hover::TabClose(id) => state.tabs.iter().any(|tab| tab.id == id),
        _ => false,
    };
    if hover_relevant {
        sig.u8(1);
        sig.hover(ui.hover);
    } else {
        sig.u8(0);
    }
    // Only an active drag over an existing tab changes rendered pixels; the
    // press origin (`start`) and a non-dragging press are not painted.
    let drag = ui
        .tab_drag
        .as_ref()
        .filter(|drag| drag.dragging && state.tabs.iter().any(|tab| tab.id == drag.tab_id));
    match drag {
        Some(drag) => {
            sig.u8(1);
            sig.tab_id(drag.tab_id);
            sig.opt_tab_id(drag.target_id);
        }
        None => sig.u8(0),
    }
    sig.usize(state.tabs.len());
    for tab in &state.tabs {
        sig.tab_id(tab.id);
        sig.str(tab.display_title());
        sig.opt_image_id(tab.favicon);
        sig.bool(tab.loading);
        if tab.loading {
            sig.f32(tab.loading_progress);
        }
        sig.bool(tab.suspended);
        sig.bool(tab.pinned);
        sig.bool(tab.crashed);
    }
    sig.finish()
}

pub(crate) fn nav_signature(
    theme: Theme,
    width: f32,
    height: f32,
    state: &UiState,
    ui: &BrowserUi,
) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    if height <= crate::state::TAB_BAR_HEIGHT {
        return sig.finish();
    }
    let show_nav_buttons = width >= 200.0;
    let show_badges = width >= 460.0;
    let hover_relevant = match ui.hover {
        Hover::Back | Hover::Forward | Hover::Reload => show_nav_buttons,
        Hover::Blocker | Hover::Js | Hover::Bookmark | Hover::Downloads | Hover::Menu => {
            show_badges
        }
        _ => false,
    };
    if hover_relevant {
        sig.u8(1);
        sig.hover(ui.hover);
    } else {
        sig.u8(0);
    }
    sig.bool(state.loading);
    if state.loading {
        sig.f32(state.loading_progress);
    }
    if show_badges {
        sig.u32(state.blocked_count);
        sig.bool(state.js_enabled);
        sig.bool(state.bookmark_active);
        match state.downloads_progress {
            Some((active, total)) if active > 0 => {
                sig.u8(1);
                sig.usize(active);
                sig.usize(total);
            }
            _ => sig.u8(0),
        }
    }
    state.security.hash(&mut sig.0);
    let omnibox = &state.omnibox;
    let focused = omnibox.focused;
    sig.bool(focused);
    sig.str(&omnibox.text);
    let preedit = omnibox.preedit.as_deref().filter(|text| !text.is_empty());
    if focused {
        let char_count = omnibox.text.chars().count();
        sig.usize(omnibox.cursor.min(char_count));
        sig.opt_range(omnibox.selection_range());
        sig.opt_str(preedit);
    }
    let text_empty = omnibox.text.is_empty();
    let placeholder_drawn = text_empty && !(focused && preedit.is_some());
    if placeholder_drawn {
        sig.u8(1);
        sig.str(state.omnibox_placeholder());
    } else {
        sig.u8(0);
    }
    // When unfocused and empty the omnibox displays the active tab URL (except
    // the built-in new-tab page, whose URL is shown as placeholder instead).
    if !focused && text_empty {
        let active_url = state
            .active_tab_info()
            .map(|tab| tab.url.as_str())
            .unwrap_or("");
        let display = if is_new_tab_url(active_url) {
            ""
        } else {
            active_url
        };
        sig.opt_str(Some(display));
    } else {
        sig.opt_str(None);
    }
    sig.finish()
}

pub(crate) fn find_signature(
    theme: Theme,
    width: f32,
    height: f32,
    state: &UiState,
    ui: &BrowserUi,
) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    if height <= CHROME_HEIGHT {
        return sig.finish();
    }
    let Some(find) = state.find.as_ref() else {
        return sig.finish();
    };
    sig.u8(1);
    sig.layer_hover(ui.hover, |hover| {
        matches!(
            hover,
            Hover::FindPrev | Hover::FindNext | Hover::FindCase | Hover::FindClose
        )
    });
    sig.str(&find.query);
    sig.bool(find.case_sensitive);
    sig.usize(find.total);
    let current = if find.total == 0 {
        0
    } else {
        find.current.min(find.total - 1)
    };
    sig.usize(current);
    sig.bool(find.focused);
    if find.focused {
        let char_count = find.query.chars().count();
        sig.usize(find.cursor.min(char_count));
        sig.opt_range(find.selection_range());
        sig.opt_str(find.preedit.as_deref().filter(|text| !text.is_empty()));
    }
    sig.finish()
}

pub(crate) fn suggestions_signature(
    theme: Theme,
    width: f32,
    height: f32,
    state: &UiState,
    ui: &BrowserUi,
) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    let items: &[SuggestionItem] = state.omnibox.visible_suggestions();
    let max_list_h = (height - CHROME_HEIGHT - 8.0).max(0.0);
    let max_w = (width - 16.0).max(0.0);
    let visible = state.omnibox.focused
        && matches!(state.panel, Panel::None | Panel::Suggestions)
        && !items.is_empty()
        && max_list_h >= SUGGESTION_ROW_HEIGHT
        && max_w >= 80.0;
    sig.bool(visible);
    if !visible {
        return sig.finish();
    }
    let hover = match ui.hover {
        Hover::Suggestion(index) if index < items.len() => Some(index),
        _ => None,
    };
    sig.opt_usize(hover);
    let selected = state
        .omnibox
        .selected_suggestion
        .filter(|&index| index < items.len());
    sig.opt_usize(selected);
    sig.usize(items.len());
    for item in items {
        sig.str(&item.url);
        sig.str(&item.title);
        item.kind.hash(&mut sig.0);
    }
    let desired_w = if ui.layout.omnibox.width > 0.0 {
        ui.layout.omnibox.width
    } else {
        360.0
    };
    sig.f32(ui.layout.omnibox.x);
    sig.f32(desired_w);
    sig.finish()
}

pub(crate) fn panel_signature(
    theme: Theme,
    width: f32,
    height: f32,
    state: &UiState,
    ui: &BrowserUi,
) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    let panel = match state.panel {
        Panel::Menu => 1u8,
        Panel::History => 2,
        Panel::Bookmarks => 3,
        Panel::Downloads => 4,
        Panel::None | Panel::Suggestions => 0,
    };
    if panel == 0 {
        return sig.finish();
    }
    let max_h = (height - CHROME_HEIGHT - 8.0).max(0.0);
    let base_w: f32 = if panel == 1 { 240.0 } else { 360.0 };
    let panel_w = base_w.min((width - 16.0).max(0.0));
    if max_h < 24.0 || panel_w < 60.0 {
        return sig.finish();
    }
    sig.u8(panel);
    let anchor_right = if panel == 1 {
        ui.layout.menu_button.right()
    } else if ui.layout.downloads_button.width > 0.0 {
        ui.layout.downloads_button.right()
    } else {
        width - 8.0
    };
    sig.f32(anchor_right);
    sig.f32(ui.panel_scroll);
    let row_count = match panel {
        1 => state.panel_state.menu.len(),
        2 => state.panel_state.history.len(),
        3 => state.panel_state.bookmarks.len(),
        _ => state.panel_state.downloads.len(),
    };
    let hover_relevant = match ui.hover {
        Hover::PanelRow(index) => index < row_count,
        Hover::PanelDelete(index) => match panel {
            2 => state
                .panel_state
                .history
                .get(index)
                .is_some_and(|row| row.delete_action.is_some()),
            3 => state
                .panel_state
                .bookmarks
                .get(index)
                .is_some_and(|row| row.delete_action.is_some()),
            _ => false,
        },
        Hover::DownloadCancel(index) => {
            panel == 4
                && state
                    .panel_state
                    .downloads
                    .get(index)
                    .is_some_and(|row| row.cancel_action.is_some())
        }
        _ => false,
    };
    if hover_relevant {
        sig.u8(1);
        sig.hover(ui.hover);
    } else {
        sig.u8(0);
    }
    match panel {
        1 => {
            let rows = &state.panel_state.menu;
            sig.usize(rows.len());
            for row in rows {
                sig.str(&row.label);
                sig.action(&row.action);
            }
        }
        2 | 3 => {
            let rows = if panel == 2 {
                &state.panel_state.history
            } else {
                &state.panel_state.bookmarks
            };
            hash_panel_rows(&mut sig, rows);
        }
        _ => {
            let rows: &[DownloadRow] = &state.panel_state.downloads;
            sig.usize(rows.len());
            for row in rows {
                sig.str(&row.filename);
                sig.str(&row.status);
                sig.opt_f32(row.progress);
                sig.action(&row.action);
                sig.opt_action(row.cancel_action.as_ref());
            }
        }
    }
    sig.finish()
}

fn hash_panel_rows(sig: &mut Sig, rows: &[PanelRow]) {
    sig.usize(rows.len());
    for row in rows {
        sig.str(&row.label);
        sig.str(&row.detail);
        sig.action(&row.action);
        sig.opt_action(row.delete_action.as_ref());
    }
}

pub(crate) fn status_signature(theme: Theme, width: f32, height: f32, state: &UiState) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    if width <= 32.0 {
        return sig.finish();
    }
    let status = state
        .status_url
        .as_deref()
        .map(str::trim)
        .filter(|status| !status.is_empty());
    sig.opt_str(status);
    sig.finish()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::state::{FindUiState, MenuItem, SuggestionKind, TabInfo};
    use crate::ui::TabDrag;
    use browser_common::Point;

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
        state.security = browser_common::SecurityState::Secure;
        state
    }

    fn ui() -> BrowserUi {
        BrowserUi::new(Theme::Light)
    }

    fn action_hash(action: &UiAction) -> u64 {
        let mut hasher = DefaultHasher::new();
        action.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn ui_action_hash_distinguishes_fields() {
        let base = UiAction::TabContextMenu(TabId(1), Point::new(3.0, 4.0));
        let same = UiAction::TabContextMenu(TabId(1), Point::new(3.0, 4.0));
        let other_point = UiAction::TabContextMenu(TabId(1), Point::new(3.0, 5.0));
        let other_id = UiAction::TabContextMenu(TabId(2), Point::new(3.0, 4.0));
        assert_eq!(action_hash(&base), action_hash(&same));
        assert_ne!(action_hash(&base), action_hash(&other_point));
        assert_ne!(action_hash(&base), action_hash(&other_id));
        assert_ne!(
            action_hash(&UiAction::DownloadAction {
                id: 1,
                action: crate::state::DownloadAction::Cancel,
            }),
            action_hash(&UiAction::DownloadAction {
                id: 2,
                action: crate::state::DownloadAction::Cancel,
            })
        );
        assert_ne!(
            action_hash(&UiAction::NavigateUrl("a".into())),
            action_hash(&UiAction::Navigate("a".into()))
        );
        assert_ne!(
            action_hash(&UiAction::OpenPanel(Panel::History)),
            action_hash(&UiAction::OpenPanel(Panel::Menu))
        );
    }

    #[test]
    fn nav_signature_ignores_unrendered_inputs() {
        let state = sample_state();
        let base = nav_signature(Theme::Light, W, H, &state, &ui());

        // Progress without loading is not painted.
        let mut s = state.clone();
        s.loading_progress = 0.75;
        assert_eq!(base, nav_signature(Theme::Light, W, H, &s, &ui()));

        // Zero active downloads renders identically to no downloads.
        let mut s = state.clone();
        s.downloads_progress = Some((0, 4));
        assert_eq!(base, nav_signature(Theme::Light, W, H, &s, &ui()));

        // Cursor/selection/preedit are not painted while unfocused.
        let mut s = state.clone();
        s.omnibox.cursor = 1;
        s.omnibox.selection = Some((0, 2));
        s.omnibox.preedit = Some("ka".into());
        assert_eq!(base, nav_signature(Theme::Light, W, H, &s, &ui()));

        // Placeholder is not painted when the field has text.
        let mut s = state.clone();
        s.omnibox.focused = true;
        let focused = nav_signature(Theme::Light, W, H, &s, &ui());
        s.omnibox.placeholder = "Other".into();
        assert_eq!(focused, nav_signature(Theme::Light, W, H, &s, &ui()));

        // Focus, loading, security and badge inputs are painted.
        let mut s = state.clone();
        s.omnibox.focused = true;
        assert_ne!(base, nav_signature(Theme::Light, W, H, &s, &ui()));
        let mut s = state.clone();
        s.loading = true;
        assert_ne!(base, nav_signature(Theme::Light, W, H, &s, &ui()));
        let mut s = state.clone();
        s.security = browser_common::SecurityState::Insecure;
        assert_ne!(base, nav_signature(Theme::Light, W, H, &s, &ui()));
        let mut s = state.clone();
        s.blocked_count = 3;
        assert_ne!(base, nav_signature(Theme::Light, W, H, &s, &ui()));

        // Hidden nav buttons ignore their hover state.
        let mut narrow = ui();
        narrow.hover = Hover::Back;
        assert_eq!(
            nav_signature(Theme::Light, 150.0, H, &state, &narrow),
            nav_signature(Theme::Light, 150.0, H, &state, &ui())
        );
        let mut wide = ui();
        wide.hover = Hover::Back;
        assert_ne!(nav_signature(Theme::Light, W, H, &state, &wide), base);
    }

    #[test]
    fn tabs_signature_ignores_unrendered_inputs() {
        let state = sample_state();
        let base = tabs_signature(Theme::Light, W, H, &state, &ui());

        // URL is not painted while a non-empty title is available.
        let mut s = state.clone();
        s.tabs[0].url = "https://other.example/".into();
        assert_eq!(base, tabs_signature(Theme::Light, W, H, &s, &ui()));

        // Progress without loading is not painted.
        let mut s = state.clone();
        s.tabs[1].loading_progress = 0.6;
        assert_eq!(base, tabs_signature(Theme::Light, W, H, &s, &ui()));

        // Hover on a missing tab is not painted.
        let mut u = ui();
        u.hover = Hover::Tab(TabId(99));
        assert_eq!(base, tabs_signature(Theme::Light, W, H, &state, &u));

        // Non-dragging press origin is not painted.
        let mut u = ui();
        u.tab_drag = Some(TabDrag {
            tab_id: TabId(1),
            start: Point::new(1.0, 2.0),
            dragging: false,
            target_id: None,
        });
        assert_eq!(base, tabs_signature(Theme::Light, W, H, &state, &u));

        // Dragging over an existing tab is painted, but start is not.
        u.tab_drag = Some(TabDrag {
            tab_id: TabId(1),
            start: Point::new(1.0, 2.0),
            dragging: true,
            target_id: None,
        });
        let dragged = tabs_signature(Theme::Light, W, H, &state, &u);
        assert_ne!(dragged, base);
        u.tab_drag = Some(TabDrag {
            tab_id: TabId(1),
            start: Point::new(80.0, 90.0),
            dragging: true,
            target_id: None,
        });
        assert_eq!(dragged, tabs_signature(Theme::Light, W, H, &state, &u));

        // Title, loading progress while loading, pinned state are painted.
        let mut s = state.clone();
        s.tabs[0].title = "Rust Language".into();
        assert_ne!(base, tabs_signature(Theme::Light, W, H, &s, &ui()));
        let mut s = state.clone();
        s.tabs[0].loading = true;
        let loading = tabs_signature(Theme::Light, W, H, &s, &ui());
        s.tabs[0].loading_progress = 0.5;
        assert_ne!(loading, tabs_signature(Theme::Light, W, H, &s, &ui()));
        let mut s = state.clone();
        s.tabs[0].pinned = true;
        assert_ne!(base, tabs_signature(Theme::Light, W, H, &s, &ui()));
    }

    #[test]
    fn find_signature_ignores_unrendered_inputs() {
        let state = sample_state();
        let base = find_signature(Theme::Light, W, H, &state, &ui());

        // Closed find bar ignores hover and height-specific content.
        let mut u = ui();
        u.hover = Hover::FindNext;
        assert_eq!(base, find_signature(Theme::Light, W, H, &state, &u));

        let mut s = state.clone();
        s.find = Some(FindUiState {
            query: "rust".into(),
            total: 0,
            current: 0,
            cursor: 4,
            ..FindUiState::new()
        });
        let open = find_signature(Theme::Light, W, H, &s, &ui());
        assert_ne!(base, open);

        // Current match is clamped away when there are no matches.
        let mut s_zero = s.clone();
        s_zero.find.as_mut().unwrap().current = 7;
        assert_eq!(open, find_signature(Theme::Light, W, H, &s_zero, &ui()));

        // Cursor/selection/preedit are not painted while unfocused.
        let mut unfocused = s.clone();
        unfocused.find.as_mut().unwrap().focused = false;
        let unfocused_sig = find_signature(Theme::Light, W, H, &unfocused, &ui());
        let mut tweaked = unfocused.clone();
        let find = tweaked.find.as_mut().unwrap();
        find.cursor = 1;
        find.selection = Some((0, 2));
        find.preedit = Some("ka".into());
        assert_eq!(
            unfocused_sig,
            find_signature(Theme::Light, W, H, &tweaked, &ui())
        );

        // Focused cursor and query changes are painted.
        let mut focused = s.clone();
        focused.find.as_mut().unwrap().cursor = 1;
        assert_ne!(open, find_signature(Theme::Light, W, H, &focused, &ui()));
        let mut query = s.clone();
        query.find.as_mut().unwrap().query = "r".into();
        assert_ne!(open, find_signature(Theme::Light, W, H, &query, &ui()));

        // A viewport too short to paint the bar ignores find content.
        assert_eq!(
            find_signature(Theme::Light, W, 60.0, &s, &ui()),
            find_signature(Theme::Light, W, 60.0, &state, &ui())
        );
    }

    #[test]
    fn suggestions_signature_ignores_unrendered_inputs() {
        let state = sample_state();
        let base = suggestions_signature(Theme::Light, W, H, &state, &ui());

        // Hidden suggestions ignore item and selection changes.
        let mut hidden = state.clone();
        hidden.omnibox.suggestions = vec![
            SuggestionItem::new("https://a/", "A", SuggestionKind::History),
            SuggestionItem::new("https://b/", "B", SuggestionKind::Search),
        ];
        hidden.omnibox.selected_suggestion = Some(1);
        hidden.panel = Panel::History;
        assert_eq!(
            base,
            suggestions_signature(Theme::Light, W, H, &hidden, &ui())
        );

        let mut visible = state.clone();
        visible.omnibox.focused = true;
        visible.omnibox.text = "rust".into();
        visible.omnibox.suggestions = vec![
            SuggestionItem::new("https://a/", "A", SuggestionKind::History),
            SuggestionItem::new("https://b/", "B", SuggestionKind::Search),
        ];
        let open = suggestions_signature(Theme::Light, W, H, &visible, &ui());
        assert_ne!(base, open);

        // None and Suggestions panels paint the same dropdown.
        let mut none_panel = visible.clone();
        none_panel.panel = Panel::None;
        assert_eq!(
            open,
            suggestions_signature(Theme::Light, W, H, &none_panel, &ui())
        );

        // Out-of-range hover/selection behave like no hover/selection.
        let mut u = ui();
        u.hover = Hover::Suggestion(9);
        assert_eq!(
            open,
            suggestions_signature(Theme::Light, W, H, &visible, &u)
        );
        let mut out_of_range = visible.clone();
        out_of_range.omnibox.selected_suggestion = Some(9);
        assert_eq!(
            open,
            suggestions_signature(Theme::Light, W, H, &out_of_range, &ui())
        );

        // In-range hover/selection and item content are painted.
        let mut u = ui();
        u.hover = Hover::Suggestion(1);
        assert_ne!(
            open,
            suggestions_signature(Theme::Light, W, H, &visible, &u)
        );
        let mut selected = visible.clone();
        selected.omnibox.selected_suggestion = Some(1);
        assert_ne!(
            open,
            suggestions_signature(Theme::Light, W, H, &selected, &ui())
        );
        let mut item = visible.clone();
        item.omnibox.suggestions[0].title = "Changed".into();
        assert_ne!(
            open,
            suggestions_signature(Theme::Light, W, H, &item, &ui())
        );
    }

    #[test]
    fn panel_signature_ignores_inactive_panel_data_and_irrelevant_hover() {
        let mut state = sample_state();
        let closed = panel_signature(Theme::Light, W, H, &state, &ui());
        state.panel_state.history = vec![PanelRow::new(
            "Rust",
            "https://rust-lang.org/",
            UiAction::NavigateUrl("https://rust-lang.org/".into()),
        )];
        assert_eq!(closed, panel_signature(Theme::Light, W, H, &state, &ui()));
        let mut suggestions = state.clone();
        suggestions.panel = Panel::Suggestions;
        assert_eq!(
            closed,
            panel_signature(Theme::Light, W, H, &suggestions, &ui())
        );

        // Open history ignores bookmarks/downloads/menu data.
        let mut history = state.clone();
        history.panel = Panel::History;
        let history_sig = panel_signature(Theme::Light, W, H, &history, &ui());
        assert_ne!(closed, history_sig);
        let mut other_data = history.clone();
        other_data.panel_state.bookmarks = vec![PanelRow::new(
            "Other",
            "https://other/",
            UiAction::NavigateUrl("https://other/".into()),
        )];
        other_data.panel_state.menu = vec![MenuItem::new("Quit", UiAction::Quit)];
        assert_eq!(
            history_sig,
            panel_signature(Theme::Light, W, H, &other_data, &ui())
        );

        // Delete hover only matters when the row has a delete button.
        let mut u = ui();
        u.hover = Hover::PanelDelete(0);
        assert_eq!(
            history_sig,
            panel_signature(Theme::Light, W, H, &history, &u)
        );
        history.panel_state.history[0] = history.panel_state.history[0]
            .clone()
            .with_delete(UiAction::DeleteHistory("https://rust-lang.org/".into()));
        let with_delete = panel_signature(Theme::Light, W, H, &history, &ui());
        assert_ne!(history_sig, with_delete);
        assert_ne!(
            with_delete,
            panel_signature(Theme::Light, W, H, &history, &u)
        );

        // Downloads ignore row ids that are not rendered or stored in layout.
        let mut downloads = state.clone();
        downloads.panel = Panel::Downloads;
        downloads.panel_state.downloads = vec![DownloadRow::new(
            7,
            "file.bin",
            Some(0.5),
            "Downloading",
            UiAction::DownloadAction {
                id: 7,
                action: crate::state::DownloadAction::Cancel,
            },
        )];
        let dl_sig = panel_signature(Theme::Light, W, H, &downloads, &ui());
        downloads.panel_state.downloads[0].id = 8;
        assert_eq!(
            dl_sig,
            panel_signature(Theme::Light, W, H, &downloads, &ui())
        );

        // Too-small viewport ignores panel content.
        assert_eq!(
            panel_signature(Theme::Light, W, 80.0, &history, &ui()),
            panel_signature(Theme::Light, W, 80.0, &state, &ui())
        );
    }

    #[test]
    fn status_signature_uses_trimmed_visible_text() {
        let mut state = sample_state();
        let base = status_signature(Theme::Light, W, H, &state);
        state.status_url = Some("   ".into());
        assert_eq!(base, status_signature(Theme::Light, W, H, &state));
        state.status_url = Some(" https://example.com/ ".into());
        let padded = status_signature(Theme::Light, W, H, &state);
        state.status_url = Some("https://example.com/".into());
        assert_eq!(padded, status_signature(Theme::Light, W, H, &state));
        state.status_url = Some("https://example.com/other".into());
        assert_ne!(padded, status_signature(Theme::Light, W, H, &state));
        // Too narrow to paint the status overlay.
        assert_eq!(
            status_signature(Theme::Light, 32.0, H, &state),
            status_signature(Theme::Light, 32.0, H, &sample_state())
        );
    }
}
