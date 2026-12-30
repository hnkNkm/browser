//! Per-layer chrome display-list caching and render-input signatures.
//!
//! The chrome display list is split into independently rendered layers (bars,
//! tab strip, navigation bar, find bar, suggestions, panels, status overlay).
//! Each layer stores its display-list items and the hit-test geometry it
//! produced, keyed by a signature of every UI state input that layer reads.
//! Rebuilding the chrome only re-renders layers whose signature changed.

use std::collections::hash_map::DefaultHasher;
use std::fmt::{self, Write as _};
use std::hash::{Hash, Hasher};

use browser_common::{ImageId, Rect, TabId};
use browser_gfx::DisplayList;
use browser_platform::theme::Theme;

use crate::layout::{FindLayout, PanelLayout, SuggestionsLayout, TabLayout};
use crate::state::{DownloadRow, Panel, PanelRow, SuggestionItem, UiAction, UiState};
use crate::ui::{BrowserUi, Hover};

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
    pub(crate) list: DisplayList,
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

/// Per-layer display-list and layout cache owned by [`BrowserUi`].
#[derive(Clone, Debug, Default)]
pub(crate) struct ChromeLayerCache {
    pub(crate) bars: LayerEntry<BarsSnapshot>,
    pub(crate) tabs: LayerEntry<TabsSnapshot>,
    pub(crate) nav: LayerEntry<NavSnapshot>,
    pub(crate) find: LayerEntry<FindSnapshot>,
    pub(crate) suggestions: LayerEntry<SuggestionsSnapshot>,
    pub(crate) panel: LayerEntry<PanelSnapshot>,
    pub(crate) status: LayerEntry<StatusSnapshot>,
    /// Whether a build has run at least once.
    pub(crate) initialized: bool,
    /// Whether the most recent build used an empty viewport.
    pub(crate) empty: bool,
    pub(crate) stats: ChromeBuildStats,
}

/// Incremental signature builder for a layer's render inputs.
struct Sig(DefaultHasher);

struct DebugSink<'a>(&'a mut DefaultHasher);

impl fmt::Write for DebugSink<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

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

    fn rect(&mut self, rect: Rect) {
        self.f32(rect.x);
        self.f32(rect.y);
        self.f32(rect.width);
        self.f32(rect.height);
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

    fn panel(&mut self, panel: Panel) {
        panel.hash(&mut self.0);
    }

    fn debug<T: fmt::Debug>(&mut self, value: &T) {
        let _ = write!(DebugSink(&mut self.0), "{value:?}");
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
    sig.layer_hover(ui.hover, |hover| {
        matches!(hover, Hover::Tab(_) | Hover::TabClose(_) | Hover::NewTab)
    });
    match ui.tab_drag.as_ref() {
        Some(drag) => {
            sig.u8(1);
            sig.tab_id(drag.tab_id);
            sig.f32(drag.start.x);
            sig.f32(drag.start.y);
            sig.bool(drag.dragging);
            sig.opt_tab_id(drag.target_id);
        }
        None => sig.u8(0),
    }
    sig.usize(state.tabs.len());
    for tab in &state.tabs {
        sig.tab_id(tab.id);
        sig.str(&tab.title);
        sig.str(&tab.url);
        sig.opt_image_id(tab.favicon);
        sig.bool(tab.loading);
        sig.f32(tab.loading_progress);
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
    sig.layer_hover(ui.hover, |hover| {
        matches!(
            hover,
            Hover::Back
                | Hover::Forward
                | Hover::Reload
                | Hover::Blocker
                | Hover::Js
                | Hover::Bookmark
                | Hover::Downloads
                | Hover::Menu
        )
    });
    sig.bool(state.loading);
    sig.f32(state.loading_progress);
    sig.u32(state.blocked_count);
    sig.bool(state.js_enabled);
    sig.bool(state.bookmark_active);
    match state.downloads_progress {
        Some((active, total)) => {
            sig.u8(1);
            sig.usize(active);
            sig.usize(total);
        }
        None => sig.u8(0),
    }
    state.security.hash(&mut sig.0);
    sig.opt_tab_id(state.active_tab);
    let active_url = state
        .active_tab_info()
        .map(|tab| tab.url.as_str())
        .unwrap_or("");
    sig.str(active_url);
    let omnibox = &state.omnibox;
    sig.bool(omnibox.focused);
    sig.str(&omnibox.text);
    sig.usize(omnibox.cursor);
    sig.opt_range(omnibox.selection);
    sig.opt_str(omnibox.preedit.as_deref());
    sig.str(&omnibox.placeholder);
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
    sig.layer_hover(ui.hover, |hover| {
        matches!(
            hover,
            Hover::FindPrev | Hover::FindNext | Hover::FindCase | Hover::FindClose
        )
    });
    match state.find.as_ref() {
        Some(find) => {
            sig.u8(1);
            sig.str(&find.query);
            sig.bool(find.case_sensitive);
            sig.usize(find.current);
            sig.usize(find.total);
            sig.bool(find.focused);
            sig.usize(find.cursor);
            sig.opt_range(find.selection);
            sig.opt_str(find.preedit.as_deref());
        }
        None => sig.u8(0),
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
    sig.panel(state.panel);
    let items: &[SuggestionItem] = state.omnibox.visible_suggestions();
    let visible = state.omnibox.focused
        && matches!(state.panel, Panel::None | Panel::Suggestions)
        && !items.is_empty();
    sig.bool(visible);
    if visible {
        sig.layer_hover(ui.hover, |hover| matches!(hover, Hover::Suggestion(_)));
        sig.opt_usize(state.omnibox.selected_suggestion);
        sig.usize(items.len());
        for item in items {
            sig.str(&item.url);
            sig.str(&item.title);
            item.kind.hash(&mut sig.0);
        }
        sig.rect(ui.layout.omnibox);
    }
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
    sig.panel(state.panel);
    match state.panel {
        Panel::Menu => {
            hash_panel_geometry(&mut sig, ui);
            let rows = &state.panel_state.menu;
            sig.usize(rows.len());
            for row in rows {
                sig.str(&row.label);
                sig.debug(&row.action);
            }
        }
        Panel::History => {
            hash_panel_geometry(&mut sig, ui);
            hash_panel_rows(&mut sig, &state.panel_state.history);
        }
        Panel::Bookmarks => {
            hash_panel_geometry(&mut sig, ui);
            hash_panel_rows(&mut sig, &state.panel_state.bookmarks);
        }
        Panel::Downloads => {
            hash_panel_geometry(&mut sig, ui);
            let rows: &[DownloadRow] = &state.panel_state.downloads;
            sig.usize(rows.len());
            for row in rows {
                sig.str(&row.filename);
                sig.str(&row.status);
                sig.opt_f32(row.progress);
                sig.debug(&row.action);
                sig.debug(&row.cancel_action);
            }
        }
        Panel::None | Panel::Suggestions => {}
    }
    sig.finish()
}

fn hash_panel_geometry(sig: &mut Sig, ui: &BrowserUi) {
    sig.layer_hover(ui.hover, |hover| {
        matches!(
            hover,
            Hover::PanelRow(_) | Hover::PanelDelete(_) | Hover::DownloadCancel(_)
        )
    });
    sig.rect(ui.layout.menu_button);
    sig.rect(ui.layout.downloads_button);
    sig.f32(ui.panel_scroll);
}

fn hash_panel_rows(sig: &mut Sig, rows: &[PanelRow]) {
    sig.usize(rows.len());
    for row in rows {
        sig.str(&row.label);
        sig.str(&row.detail);
        hash_action(sig, &row.action);
        hash_opt_action(sig, row.delete_action.as_ref());
    }
}

fn hash_action(sig: &mut Sig, action: &UiAction) {
    sig.debug(action);
}

fn hash_opt_action(sig: &mut Sig, action: Option<&UiAction>) {
    match action {
        Some(action) => {
            sig.u8(1);
            sig.debug(action);
        }
        None => sig.u8(0),
    }
}

pub(crate) fn status_signature(theme: Theme, width: f32, height: f32, state: &UiState) -> u64 {
    let mut sig = Sig::base(theme, width, height);
    sig.opt_str(state.status_url.as_deref());
    sig.finish()
}
