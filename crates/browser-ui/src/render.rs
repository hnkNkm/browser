//! Display-list rendering for the chrome UI.

use std::sync::Arc;

use browser_common::{Affine2D, BorderRadii, Color, EdgeSizes, Point, Rect, Size};
use browser_gfx::{
    BorderColors, BorderLineStyle, BorderStyles, DisplayItem, DisplayList, ImageSampling,
    TextDecorations, TextEngine, TextStyle,
};

use crate::cache::{
    self, BarsSnapshot, FindSnapshot, NavSnapshot, PanelSnapshot, StatusSnapshot,
    SuggestionsSnapshot, TabsSnapshot,
};
use crate::layout::{
    ChromeLayout, FindLayout, PanelLayout, PanelRowLayout, SuggestionRowLayout, SuggestionsLayout,
    TabLayout,
};
use crate::state::*;
use crate::text_util::{
    char_prefix, clamp_f32, draw_text_at, draw_text_fitted, fit_text, measure_text, pop_clip,
    push_clip, sanitize_rect, ui_text_style,
};
use crate::theme::Palette;
use crate::ui::{BrowserUi, Hover};

const NEW_TAB_WIDTH: f32 = 30.0;
const TAB_MIN_WIDTH: f32 = 80.0;
const TAB_MAX_WIDTH: f32 = 200.0;
const PINNED_TAB_WIDTH: f32 = 44.0;
const TAB_HEIGHT: f32 = 30.0;
const NAV_BUTTON_SIZE: f32 = 30.0;
const NAV_BUTTON_GAP: f32 = 2.0;
const OMNIBOX_INSET: f32 = 4.0;
pub(crate) const SUGGESTION_ROW_HEIGHT: f32 = 44.0;
const PANEL_ROW_HEIGHT: f32 = 44.0;
const MENU_ROW_HEIGHT: f32 = 32.0;
const DOWNLOAD_ROW_HEIGHT: f32 = 54.0;
const PANEL_PADDING: f32 = 4.0;

impl BrowserUi {
    /// Build the chrome display list and store the layout for pointer
    /// hit-testing. The page viewport area is left untouched so the app can
    /// composite the rendered page frame beneath the chrome.
    ///
    /// Layers whose render inputs are unchanged since the previous build are
    /// reused from the per-layer cache; only changed layers are re-rendered.
    ///
    /// This returns an owned [`DisplayList`], which shallow-clones every cached
    /// item. Hot paths should prefer [`BrowserUi::build_display_list_arc`].
    pub fn build_display_list(
        &mut self,
        state: &UiState,
        viewport: Size,
        text: &mut TextEngine,
    ) -> DisplayList {
        self.update_chrome_layers(state, viewport, text);
        self.owned_display_list()
    }

    /// Like [`BrowserUi::build_display_list`] but returns the cached combined
    /// display list behind an [`Arc`], avoiding a clone of every item.
    pub fn build_display_list_arc(
        &mut self,
        state: &UiState,
        viewport: Size,
        text: &mut TextEngine,
    ) -> Arc<DisplayList> {
        self.update_chrome_layers(state, viewport, text);
        self.current_display_list_arc()
    }

    /// Build the chrome display list only when the chrome state, viewport or
    /// theme changed since the previous build. Returns `None` when the
    /// previously built display list is still current.
    ///
    /// This returns an owned [`DisplayList`], which shallow-clones every cached
    /// item. Hot paths should prefer
    /// [`BrowserUi::build_display_list_if_changed_arc`].
    pub fn build_display_list_if_changed(
        &mut self,
        state: &UiState,
        viewport: Size,
        text: &mut TextEngine,
    ) -> Option<DisplayList> {
        if self.update_chrome_layers(state, viewport, text) {
            Some(self.owned_display_list())
        } else {
            None
        }
    }

    /// Like [`BrowserUi::build_display_list_if_changed`] but returns a shared
    /// display list, avoiding a shallow clone of every cached layer item.
    pub fn build_display_list_if_changed_arc(
        &mut self,
        state: &UiState,
        viewport: Size,
        text: &mut TextEngine,
    ) -> Option<Arc<DisplayList>> {
        if self.update_chrome_layers(state, viewport, text) {
            Some(self.current_display_list_arc())
        } else {
            None
        }
    }

    /// Shared display list for the most recent build (empty for an empty
    /// viewport).
    pub fn current_display_list_arc(&self) -> Arc<DisplayList> {
        if self.layers.empty {
            Arc::new(DisplayList::new())
        } else {
            self.layers.materialized_arc()
        }
    }

    fn owned_display_list(&self) -> DisplayList {
        if self.layers.empty {
            DisplayList::new()
        } else {
            (*self.layers.materialized).clone()
        }
    }

    /// Re-render layers whose signature changed and restore cached layout
    /// geometry for the rest. Returns whether the combined chrome output
    /// changed since the previous build.
    fn update_chrome_layers(
        &mut self,
        state: &UiState,
        viewport: Size,
        text: &mut TextEngine,
    ) -> bool {
        let width = if viewport.width.is_finite() {
            viewport.width.max(0.0)
        } else {
            0.0
        };
        let height = if viewport.height.is_finite() {
            viewport.height.max(0.0)
        } else {
            0.0
        };
        let viewport = Size::new(width, height);
        self.layout = ChromeLayout {
            viewport,
            ..ChromeLayout::default()
        };
        if width <= 0.0 || height <= 0.0 {
            let changed = !self.layers.initialized || !self.layers.empty;
            self.layers.initialized = true;
            self.layers.empty = true;
            return changed;
        }
        let mut changed = self.layers.initialized && self.layers.empty;
        self.layers.initialized = true;
        self.layers.empty = false;

        if state.panel != self.scroll_panel {
            self.scroll_panel = state.panel;
            self.panel_scroll = 0.0;
        }

        let theme = self.theme;
        let palette = Palette::for_theme(theme);
        let ui_font = ui_text_style(14.0, 400, palette.text);

        // Bars (static backgrounds + borders).
        {
            let signature = cache::bars_signature(theme, width, height);
            if self.layers.bars.signature == Some(signature) {
                self.layout.tab_bar = self.layers.bars.snapshot.tab_bar;
                self.layout.nav_bar = self.layers.bars.snapshot.nav_bar;
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_bars(&mut list, state, width, height, &palette, &ui_font);
                self.layers.bars.snapshot = BarsSnapshot {
                    tab_bar: self.layout.tab_bar,
                    nav_bar: self.layout.nav_bar,
                };
                self.layers.bars.signature = Some(signature);
                self.layers.replace_layer(cache::LAYER_BARS, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        // Tab strip.
        {
            let signature = cache::tabs_signature(theme, width, height, state, self);
            if self.layers.tabs.signature == Some(signature) {
                self.layout.tabs = self.layers.tabs.snapshot.tabs.clone();
                self.layout.new_tab = self.layers.tabs.snapshot.new_tab;
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_tab_strip(&mut list, state, text, width, height, &palette);
                self.layers.tabs.snapshot = TabsSnapshot {
                    tabs: self.layout.tabs.clone(),
                    new_tab: self.layout.new_tab,
                };
                self.layers.tabs.signature = Some(signature);
                self.layers.replace_layer(cache::LAYER_TABS, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        // Navigation bar + omnibox.
        {
            let signature = cache::nav_signature(theme, width, height, state, self);
            if self.layers.nav.signature == Some(signature) {
                let snapshot = &self.layers.nav.snapshot;
                self.layout.back = snapshot.back;
                self.layout.forward = snapshot.forward;
                self.layout.reload = snapshot.reload;
                self.layout.menu_button = snapshot.menu_button;
                self.layout.downloads_button = snapshot.downloads_button;
                self.layout.bookmark_button = snapshot.bookmark_button;
                self.layout.js_badge = snapshot.js_badge;
                self.layout.blocker_badge = snapshot.blocker_badge;
                self.layout.omnibox = snapshot.omnibox;
                self.layout.omnibox_text_x = snapshot.omnibox_text_x;
                self.layout.omnibox_char_width = snapshot.omnibox_char_width;
                self.layout.loading_bar = snapshot.loading_bar;
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_nav_bar(&mut list, state, text, width, height, &palette);
                self.layers.nav.snapshot = NavSnapshot {
                    back: self.layout.back,
                    forward: self.layout.forward,
                    reload: self.layout.reload,
                    menu_button: self.layout.menu_button,
                    downloads_button: self.layout.downloads_button,
                    bookmark_button: self.layout.bookmark_button,
                    js_badge: self.layout.js_badge,
                    blocker_badge: self.layout.blocker_badge,
                    omnibox: self.layout.omnibox,
                    omnibox_text_x: self.layout.omnibox_text_x,
                    omnibox_char_width: self.layout.omnibox_char_width,
                    loading_bar: self.layout.loading_bar,
                };
                self.layers.nav.signature = Some(signature);
                self.layers.replace_layer(cache::LAYER_NAV, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        // Find bar.
        {
            let signature = cache::find_signature(theme, width, height, state, self);
            if self.layers.find.signature == Some(signature) {
                self.layout.find_bar = self.layers.find.snapshot.find_bar;
                self.layout.find = self.layers.find.snapshot.find;
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_find_bar(&mut list, state, text, width, height, &palette);
                self.layers.find.snapshot = FindSnapshot {
                    find_bar: self.layout.find_bar,
                    find: self.layout.find,
                };
                self.layers.find.signature = Some(signature);
                self.layers.replace_layer(cache::LAYER_FIND, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        // Omnibox suggestions dropdown.
        {
            let signature = cache::suggestions_signature(theme, width, height, state, self);
            if self.layers.suggestions.signature == Some(signature) {
                self.layout.suggestions = self.layers.suggestions.snapshot.suggestions.clone();
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_suggestions(&mut list, state, text, width, height, &palette);
                self.layers.suggestions.snapshot = SuggestionsSnapshot {
                    suggestions: self.layout.suggestions.clone(),
                };
                self.layers.suggestions.signature = Some(signature);
                self.layers
                    .replace_layer(cache::LAYER_SUGGESTIONS, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        // Popover panels.
        {
            let signature = cache::panel_signature(theme, width, height, state, self);
            if self.layers.panel.signature == Some(signature) {
                self.layout.panel = self.layers.panel.snapshot.panel.clone();
                self.layout.scroll_offset = self.layers.panel.snapshot.scroll_offset;
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_panel(&mut list, state, text, width, height, &palette);
                self.layers.panel.snapshot = PanelSnapshot {
                    panel: self.layout.panel.clone(),
                    scroll_offset: self.layout.scroll_offset,
                };
                self.layers.panel.signature = Some(signature);
                self.layers.replace_layer(cache::LAYER_PANEL, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        // Floating status overlay.
        {
            let signature = cache::status_signature(theme, width, height, state);
            if self.layers.status.signature == Some(signature) {
                self.layout.status = self.layers.status.snapshot.status;
                self.layers.stats.layer_reuses = self.layers.stats.layer_reuses.saturating_add(1);
            } else {
                let mut list = DisplayList::new();
                self.render_status(&mut list, state, text, width, height, &palette);
                self.layers.status.snapshot = StatusSnapshot {
                    status: self.layout.status,
                };
                self.layers.status.signature = Some(signature);
                self.layers.replace_layer(cache::LAYER_STATUS, list.items);
                self.layers.stats.layer_rebuilds =
                    self.layers.stats.layer_rebuilds.saturating_add(1);
                changed = true;
            }
        }

        changed
    }

    fn render_bars(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        width: f32,
        height: f32,
        palette: &Palette,
        ui_font: &TextStyle,
    ) {
        let _ = (state, ui_font);
        let tab_h = height.min(TAB_BAR_HEIGHT);
        let tab_bar = Rect::new(0.0, 0.0, width, tab_h);
        self.layout.tab_bar = tab_bar;
        fill(list, tab_bar, palette.tab_bar_bg);

        let nav_y = TAB_BAR_HEIGHT.min(height);
        let nav_h = (height - nav_y).clamp(0.0, NAV_BAR_HEIGHT);
        let nav_bar = Rect::new(0.0, nav_y, width, nav_h);
        self.layout.nav_bar = nav_bar;
        fill(list, nav_bar, palette.nav_bg);
        if nav_h >= 2.0 {
            fill(
                list,
                Rect::new(0.0, nav_y + nav_h - 1.0, width, 1.0),
                palette.border,
            );
        }
    }

    fn render_tab_strip(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        text: &mut TextEngine,
        width: f32,
        height: f32,
        palette: &Palette,
    ) {
        let tab_bar_h = height.min(TAB_BAR_HEIGHT);
        if tab_bar_h <= 0.0 {
            return;
        }
        // Drop drag state if the tab list changed underneath the gesture.
        let drag_stale = self.tab_drag.as_ref().is_some_and(|drag| {
            !state.tabs.iter().any(|tab| tab.id == drag.tab_id)
                || drag
                    .target_id
                    .is_some_and(|target| !state.tabs.iter().any(|tab| tab.id == target))
        });
        if drag_stale {
            self.tab_drag = None;
        }
        let available = (width - NEW_TAB_WIDTH).max(0.0);
        let n_pinned = state.tabs.iter().filter(|tab| tab.pinned).count();
        let n_normal = state.tabs.len() - n_pinned;
        let pinned_total = n_pinned as f32 * PINNED_TAB_WIDTH;
        let normal_w = if n_normal == 0 {
            0.0
        } else {
            let remaining = (available - pinned_total).max(0.0);
            let mut w = remaining / n_normal as f32;
            if w > 0.0 && pinned_total + w * n_normal as f32 <= available + 0.5 {
                // Prefer at least TAB_MIN_WIDTH when everything fits; grow up to max.
                if pinned_total + TAB_MIN_WIDTH * n_normal as f32 <= available {
                    w = w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH);
                }
            }
            w
        };
        let mut widths: Vec<f32> = state
            .tabs
            .iter()
            .map(|tab| {
                if tab.pinned {
                    PINNED_TAB_WIDTH
                } else {
                    normal_w
                }
            })
            .collect();
        let total: f32 = widths.iter().sum();
        if total > available && total > 0.0 && available > 0.0 {
            let scale = available / total;
            for w in &mut widths {
                *w *= scale;
            }
        }

        let mut xs = Vec::with_capacity(widths.len());
        let mut cursor_x = 0.0f32;
        for w in &widths {
            xs.push(cursor_x);
            cursor_x += *w;
        }
        let total_after: f32 = widths.iter().sum();
        // Keep the active tab visible when the strip overflows.
        let mut offset = 0.0f32;
        if let Some(active_idx) = state.active_tab_index() {
            let active_right = xs[active_idx] + widths[active_idx];
            if active_right > available && active_right > 0.0 {
                offset = (active_right - available).min((total_after - available).max(0.0));
            }
        }

        let tab_area = Rect::new(0.0, 0.0, available, tab_bar_h);
        push_clip(list, tab_area);
        let tab_y = 1.0;
        let tab_h = (tab_bar_h - 1.0).clamp(0.0, TAB_HEIGHT);
        let active_id = state.active_tab;
        let (drag_source_id, drag_source_idx, drag_target_idx) = match self.tab_drag.as_ref() {
            Some(drag) if drag.dragging => (
                Some(drag.tab_id),
                state.tabs.iter().position(|tab| tab.id == drag.tab_id),
                drag.target_id
                    .and_then(|target| state.tabs.iter().position(|tab| tab.id == target)),
            ),
            _ => (None, None, None),
        };
        for (idx, tab) in state.tabs.iter().enumerate() {
            let rect = Rect::new(xs[idx] - offset, tab_y, widths[idx], tab_h);
            let Some(visible_rect) = rect.intersect(tab_area) else {
                continue;
            };
            if visible_rect.width <= 1.0 || visible_rect.height <= 1.0 {
                continue;
            }
            let active = active_id == Some(tab.id);
            let hovered_tab =
                matches!(self.hover, Hover::Tab(id) | Hover::TabClose(id) if id == tab.id);
            let dragged = drag_source_id == Some(tab.id);
            let bg = if dragged {
                palette.accent.with_alpha(48)
            } else if active {
                palette.tab_active_bg
            } else if hovered_tab {
                palette.tab_hover_bg
            } else {
                Color::TRANSPARENT
            };
            if bg.a > 0 {
                let radii = BorderRadii {
                    top_left: browser_common::CornerRadii::new(6.0, 6.0),
                    top_right: browser_common::CornerRadii::new(6.0, 6.0),
                    bottom_right: browser_common::CornerRadii::ZERO,
                    bottom_left: browser_common::CornerRadii::ZERO,
                };
                fill_rounded(list, rect, bg, radii);
            }
            if active && tab_h > 4.0 {
                fill(
                    list,
                    Rect::new(
                        rect.x + 8.0,
                        rect.bottom() - 2.0,
                        (rect.width - 16.0).max(0.0),
                        2.0,
                    ),
                    palette.accent,
                );
            }
            if let (Some(source_idx), Some(target_idx)) = (drag_source_idx, drag_target_idx)
                && target_idx != source_idx
                && target_idx == idx
            {
                let marker_x = if target_idx < source_idx {
                    rect.x
                } else {
                    rect.right() - 2.0
                };
                fill(
                    list,
                    Rect::new(marker_x, rect.y + 2.0, 2.0, (rect.height - 4.0).max(0.0)),
                    palette.accent,
                );
            }

            let content_opacity = if tab.suspended { 0.55 } else { 1.0 };
            if tab.suspended {
                list.push(DisplayItem::PushOpacity { alpha: 0.55 });
            }

            let mut title_x = rect.x + 8.0;
            if tab.pinned {
                let icon_size = 16.0f32.min((rect.width - 8.0).max(0.0));
                let icon = Rect::new(
                    rect.x + (rect.width - icon_size) * 0.5,
                    rect.y + (rect.height - icon_size) * 0.5,
                    icon_size,
                    icon_size,
                );
                draw_favicon_or_placeholder(
                    list,
                    text,
                    icon,
                    tab.favicon,
                    tab.display_title(),
                    palette,
                );
                if tab.suspended {
                    draw_ring(
                        list,
                        Point::new(rect.right() - 6.0, rect.y + 7.0),
                        2.5,
                        palette,
                        bg,
                    );
                }
                if tab.crashed {
                    draw_warning_dot(list, Point::new(rect.right() - 6.0, rect.y + 7.0), palette);
                }
                if tab.loading {
                    draw_tab_progress(list, rect, tab.loading_progress, palette);
                }
                list.push(DisplayItem::PopOpacity);
                self.layout.tabs.push(TabLayout {
                    id: tab.id,
                    rect: visible_rect,
                    close_rect: None,
                    pinned: true,
                    active,
                });
                continue;
            }

            // Icon (if the tab is wide enough).
            let icon_size = 16.0f32;
            if rect.width >= 40.0 {
                let icon = Rect::new(
                    title_x,
                    rect.y + (rect.height - icon_size) * 0.5,
                    icon_size,
                    icon_size,
                );
                draw_favicon_or_placeholder(
                    list,
                    text,
                    icon,
                    tab.favicon,
                    tab.display_title(),
                    palette,
                );
                title_x = icon.right() + 6.0;
            }

            // Suspended / crashed markers reserve a little space before the title.
            if tab.crashed {
                draw_warning_dot(
                    list,
                    Point::new(title_x + 4.0, rect.y + rect.height * 0.5),
                    palette,
                );
                title_x += 12.0;
            } else if tab.suspended {
                draw_ring(
                    list,
                    Point::new(title_x + 4.0, rect.y + rect.height * 0.5),
                    3.0,
                    palette,
                    bg,
                );
                title_x += 12.0;
            }

            // Close button: always laid out when wide enough; only painted when
            // active or hovered per docs.
            let close_size = 18.0f32;
            let close_rect = if rect.width >= 72.0 {
                Some(Rect::new(
                    rect.right() - 6.0 - close_size,
                    rect.y + (rect.height - close_size) * 0.5,
                    close_size,
                    close_size,
                ))
            } else {
                None
            };
            let close_hover = matches!(self.hover, Hover::TabClose(id) if id == tab.id);
            if let Some(close) = close_rect
                && (active || hovered_tab || close_hover)
            {
                if close_hover {
                    fill_rounded(
                        list,
                        close,
                        palette.danger.with_alpha(40),
                        BorderRadii::uniform(4.0),
                    );
                }
                draw_x(
                    list,
                    Point::new(close.x + close.width * 0.5, close.y + close.height * 0.5),
                    8.0,
                    1.6,
                    if close_hover {
                        palette.danger
                    } else {
                        palette.text_muted
                    },
                );
            }
            let title_right = close_rect
                .map(|close| close.x - 4.0)
                .unwrap_or(rect.right() - 6.0);
            let max_title_w = (title_right - title_x).max(0.0);
            let title_style = ui_text_style(
                12.5,
                if active { 600 } else { 400 },
                if active {
                    palette.text
                } else {
                    palette.text_muted
                },
            );
            if max_title_w > 4.0 {
                draw_text_fitted(
                    list,
                    text,
                    tab.display_title(),
                    &title_style,
                    title_x,
                    rect.y,
                    rect.height,
                    max_title_w,
                );
            }
            if tab.loading {
                draw_tab_progress(list, rect, tab.loading_progress, palette);
            }
            list.push(DisplayItem::PopOpacity);
            let _ = content_opacity;

            self.layout.tabs.push(TabLayout {
                id: tab.id,
                rect: visible_rect,
                close_rect,
                pinned: false,
                active,
            });
        }
        pop_clip(list);

        // New tab "+" button.
        let plus_size = 28.0f32;
        let new_tab = clip_x(
            Rect::new(
                available + (NEW_TAB_WIDTH - plus_size) * 0.5,
                (tab_bar_h - plus_size) * 0.5,
                plus_size,
                plus_size.min(tab_bar_h),
            ),
            width,
        );
        if new_tab.width > 0.0 && new_tab.height > 0.0 {
            if self.hover == Hover::NewTab {
                fill_rounded(list, new_tab, palette.hover, BorderRadii::uniform(6.0));
            }
            draw_plus(
                list,
                Point::new(
                    new_tab.x + new_tab.width * 0.5,
                    new_tab.y + new_tab.height * 0.5,
                ),
                11.0,
                1.8,
                palette.text_muted,
            );
            self.layout.new_tab = new_tab;
        }
    }

    fn render_nav_bar(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        text: &mut TextEngine,
        width: f32,
        height: f32,
        palette: &Palette,
    ) {
        if height <= TAB_BAR_HEIGHT {
            return;
        }
        let btn_y = TAB_BAR_HEIGHT + (NAV_BAR_HEIGHT - NAV_BUTTON_SIZE) * 0.5;
        let right_pad = 6.0f32;
        let show_nav_buttons = width >= 200.0;
        let show_badges = width >= 460.0;

        if show_nav_buttons {
            let back = Rect::new(6.0, btn_y, NAV_BUTTON_SIZE, NAV_BUTTON_SIZE);
            let forward = Rect::new(
                back.right() + NAV_BUTTON_GAP,
                btn_y,
                NAV_BUTTON_SIZE,
                NAV_BUTTON_SIZE,
            );
            let reload = Rect::new(
                forward.right() + NAV_BUTTON_GAP,
                btn_y,
                NAV_BUTTON_SIZE,
                NAV_BUTTON_SIZE,
            );
            self.layout.back = clip_x(back, width);
            self.layout.forward = clip_x(forward, width);
            self.layout.reload = clip_x(reload, width);

            for (rect, hover, kind) in [
                (self.layout.back, Hover::Back, NavIcon::Back),
                (self.layout.forward, Hover::Forward, NavIcon::Forward),
                (self.layout.reload, Hover::Reload, NavIcon::Reload),
            ] {
                if rect.width <= 0.0 {
                    continue;
                }
                if self.hover == hover {
                    fill_rounded(list, rect, palette.hover, BorderRadii::uniform(6.0));
                }
                let center = Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
                match kind {
                    NavIcon::Back => {
                        draw_chevron(list, center, 9.0, std::f32::consts::PI, 1.8, palette.text)
                    }
                    NavIcon::Forward => draw_chevron(list, center, 9.0, 0.0, 1.8, palette.text),
                    NavIcon::Reload => {
                        if state.loading {
                            draw_x(list, center, 10.0, 2.0, palette.text);
                        } else {
                            draw_centered_text(
                                list,
                                text,
                                "↻",
                                &ui_text_style(18.0, 600, palette.text),
                                center.x,
                                rect.y,
                                rect.height,
                                24.0,
                            );
                        }
                    }
                }
            }
        }

        let mut right_edge = width - right_pad;
        if show_badges {
            let menu = Rect::new(right_edge - 30.0, btn_y, 30.0, 30.0);
            let downloads = Rect::new(menu.x - 4.0 - 30.0, btn_y, 30.0, 30.0);
            let bookmark = Rect::new(downloads.x - 4.0 - 28.0, btn_y, 28.0, 30.0);
            let js = Rect::new(bookmark.x - 4.0 - 32.0, btn_y, 32.0, 30.0);
            let blocker_text = if state.blocked_count > 0 {
                format!("AD {}", state.blocked_count)
            } else {
                "AD".to_string()
            };
            let blocker_style = ui_text_style(11.0, 600, palette.accent);
            let blocker_w =
                (measure_text(text, &blocker_text, &blocker_style).width + 14.0).clamp(36.0, 68.0);
            let blocker = Rect::new(js.x - 4.0 - blocker_w, btn_y, blocker_w, 30.0);
            self.layout.menu_button = menu;
            self.layout.downloads_button = downloads;
            self.layout.bookmark_button = bookmark;
            self.layout.js_badge = js;
            self.layout.blocker_badge = blocker;
            right_edge = blocker.x - 6.0;

            // Blocker badge.
            if self.hover == Hover::Blocker {
                fill_rounded(list, blocker, palette.hover, BorderRadii::uniform(6.0));
            } else if state.blocked_count > 0 {
                fill_rounded(list, blocker, palette.selected, BorderRadii::uniform(6.0));
            }
            draw_centered_text(
                list,
                text,
                &blocker_text,
                &blocker_style,
                blocker.x + blocker.width * 0.5,
                blocker.y,
                blocker.height,
                blocker.width - 4.0,
            );

            // JS badge.
            if self.hover == Hover::Js {
                fill_rounded(
                    list,
                    js,
                    if state.js_enabled {
                        palette.ok
                    } else {
                        palette.hover
                    },
                    BorderRadii::uniform(6.0),
                );
            } else if state.js_enabled {
                fill_rounded(list, js, palette.ok, BorderRadii::uniform(6.0));
            }
            let js_color = if state.js_enabled {
                palette.nav_bg
            } else {
                palette.text_muted
            };
            draw_centered_text(
                list,
                text,
                "JS",
                &ui_text_style(11.0, 700, js_color),
                js.x + js.width * 0.5,
                js.y,
                js.height,
                js.width - 4.0,
            );

            // Bookmark star.
            if self.hover == Hover::Bookmark {
                fill_rounded(list, bookmark, palette.hover, BorderRadii::uniform(6.0));
            }
            draw_centered_text(
                list,
                text,
                if state.bookmark_active { "★" } else { "☆" },
                &ui_text_style(
                    17.0,
                    400,
                    if state.bookmark_active {
                        palette.accent
                    } else {
                        palette.text_muted
                    },
                ),
                bookmark.x + bookmark.width * 0.5,
                bookmark.y,
                bookmark.height,
                bookmark.width,
            );

            // Downloads button with progress indicator.
            if self.hover == Hover::Downloads {
                fill_rounded(list, downloads, palette.hover, BorderRadii::uniform(6.0));
            }
            draw_down_arrow(
                list,
                Point::new(
                    downloads.x + downloads.width * 0.5,
                    downloads.y + downloads.height * 0.5,
                ),
                13.0,
                1.8,
                palette.text,
            );
            if let Some((active, total)) = state.downloads_progress
                && active > 0
            {
                let track = Rect::new(
                    downloads.x + 5.0,
                    downloads.bottom() - 6.0,
                    downloads.width - 10.0,
                    2.0,
                );
                fill_rounded(list, track, palette.track, BorderRadii::uniform(1.0));
                let frac = if total > 0 {
                    (active as f32 / total as f32).clamp(0.1, 1.0)
                } else {
                    0.5
                };
                fill_rounded(
                    list,
                    Rect::new(track.x, track.y, track.width * frac, track.height),
                    palette.accent,
                    BorderRadii::uniform(1.0),
                );
            }

            // Menu button: three horizontal lines.
            if self.hover == Hover::Menu {
                fill_rounded(list, menu, palette.hover, BorderRadii::uniform(6.0));
            }
            let menu_cx = menu.x + menu.width * 0.5;
            let menu_cy = menu.y + menu.height * 0.5;
            for dy in [-5.0f32, 0.0, 5.0] {
                fill(
                    list,
                    Rect::new(menu_cx - 8.0, menu_cy + dy - 1.0, 16.0, 2.0),
                    palette.text,
                );
            }
        }

        // Omnibox geometry.
        let omni_x = if show_nav_buttons { 106.0 } else { 6.0 };
        let omni_w = (right_edge - omni_x).max(0.0);
        let omni = Rect::new(omni_x, TAB_BAR_HEIGHT + OMNIBOX_INSET, omni_w, 30.0);
        if omni.width < 8.0 || omni.width > width {
            self.layout.omnibox = clip_x(omni, width);
            return;
        }
        self.layout.omnibox = omni;
        let radii = BorderRadii::uniform(8.0);
        fill_rounded(list, omni, palette.field_bg, radii);
        stroke_box(
            list,
            omni,
            if state.omnibox.focused { 2.0 } else { 1.0 },
            if state.omnibox.focused {
                palette.accent
            } else {
                palette.border
            },
            radii,
        );

        let inner = Rect::new(
            omni.x + 2.0,
            omni.y + 2.0,
            (omni.width - 4.0).max(0.0),
            (omni.height - 4.0).max(0.0),
        );
        // Security label.
        let (sec_label, sec_color) = match state.security {
            browser_common::SecurityState::Secure => ("https", palette.ok),
            browser_common::SecurityState::Insecure => ("http", palette.warning),
            browser_common::SecurityState::Local => ("local", palette.text_muted),
            browser_common::SecurityState::Internal => ("about", palette.text_muted),
        };
        let sec_style = ui_text_style(10.5, 600, sec_color);
        let sec_w = draw_text_fitted(
            list,
            text,
            sec_label,
            &sec_style,
            inner.x + 8.0,
            inner.y,
            inner.height,
            48.0,
        );
        let text_x = inner.x + 8.0 + sec_w + 6.0;
        let text_area = Rect::new(
            text_x,
            inner.y,
            (inner.right() - 6.0 - text_x).max(0.0),
            inner.height,
        );

        let active_url = state
            .active_tab_info()
            .map(|tab| tab.url.as_str())
            .unwrap_or("");
        let display_text: &str = if state.omnibox.focused || !state.omnibox.text.is_empty() {
            &state.omnibox.text
        } else if is_new_tab_url(active_url) {
            ""
        } else {
            active_url
        };
        let field_style = ui_text_style(14.0, 400, palette.text);
        let placeholder_style = ui_text_style(14.0, 400, palette.text_muted);
        let char_width = draw_input_contents(
            list,
            text,
            text_area,
            text_x,
            display_text,
            state.omnibox.cursor,
            state.omnibox.selection_range(),
            state.omnibox.preedit.as_deref(),
            state.omnibox.focused,
            state.omnibox_placeholder(),
            &field_style,
            &placeholder_style,
            palette,
            palette.accent,
        );
        self.layout.omnibox_text_x = text_x;
        self.layout.omnibox_char_width = char_width;

        // Loading progress line under the navigation bar.
        if state.loading {
            let progress = clamp_f32(
                if state.loading_progress.is_finite() {
                    state.loading_progress
                } else {
                    0.0
                },
                0.02,
                1.0,
            );
            let bar = Rect::new(0.0, CHROME_HEIGHT - 2.0, width * progress, 2.0);
            fill(list, bar, palette.accent);
            self.layout.loading_bar = bar;
        }
    }

    fn render_find_bar(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        text: &mut TextEngine,
        width: f32,
        height: f32,
        palette: &Palette,
    ) {
        let Some(find) = state.find.as_ref() else {
            return;
        };
        if height <= CHROME_HEIGHT {
            return;
        }
        let y = CHROME_HEIGHT;
        let bar_h = FIND_BAR_HEIGHT.min(height - CHROME_HEIGHT);
        let bar = Rect::new(0.0, y, width, bar_h);
        self.layout.find_bar = Some(bar);
        fill(list, bar, palette.panel_bg);
        fill(
            list,
            Rect::new(0.0, bar.bottom() - 1.0, width, 1.0),
            palette.border,
        );

        let control_y = y + (FIND_BAR_HEIGHT - 24.0) * 0.5;
        let mut right = width - 8.0;
        let close = Rect::new((right - 24.0).max(0.0), control_y, 24.0, 24.0);
        right -= 28.0;
        let case_toggle = Rect::new((right - 28.0).max(0.0), control_y, 28.0, 24.0);
        right -= 32.0;
        let next = Rect::new((right - 24.0).max(0.0), control_y, 24.0, 24.0);
        right -= 28.0;
        let prev = Rect::new((right - 24.0).max(0.0), control_y, 24.0, 24.0);
        right -= 30.0;
        let count_w = 64.0f32.min((right - 8.0).max(0.0));
        let count_rect = Rect::new((right - count_w).max(0.0), y, count_w, bar_h);
        right -= count_w + 6.0;
        let input_w = (right - 8.0).clamp(0.0, 300.0);
        let input = Rect::new((right - input_w).max(8.0), y + 4.0, input_w, 24.0);

        // Hover highlights.
        for (rect, hover) in [
            (close, Hover::FindClose),
            (prev, Hover::FindPrev),
            (next, Hover::FindNext),
            (case_toggle, Hover::FindCase),
        ] {
            if rect.width > 0.0 && self.hover == hover {
                fill_rounded(list, rect, palette.hover, BorderRadii::uniform(5.0));
            }
        }
        if find.case_sensitive {
            let case_bg = palette.selected;
            fill_rounded(list, case_toggle, case_bg, BorderRadii::uniform(5.0));
        }

        let input_style = ui_text_style(13.0, 400, palette.text);
        let placeholder_style = ui_text_style(13.0, 400, palette.text_muted);
        let mut text_x = input.x + 6.0;
        let mut char_width = 8.0f32;
        if input.width > 8.0 {
            fill_rounded(list, input, palette.field_bg, BorderRadii::uniform(5.0));
            stroke_box(
                list,
                input,
                if find.focused { 1.5 } else { 1.0 },
                if find.focused {
                    palette.accent
                } else {
                    palette.border
                },
                BorderRadii::uniform(5.0),
            );
            let text_area = Rect::new(
                input.x + 2.0,
                input.y + 2.0,
                (input.width - 4.0).max(0.0),
                (input.height - 4.0).max(0.0),
            );
            text_x = text_area.x + 4.0;
            let area = Rect::new(
                text_x,
                text_area.y,
                (text_area.right() - 4.0 - text_x).max(0.0),
                text_area.height,
            );
            char_width = draw_input_contents(
                list,
                text,
                area,
                text_x,
                &find.query,
                find.cursor,
                find.selection_range(),
                find.preedit.as_deref(),
                find.focused,
                "Find in page",
                &input_style,
                &placeholder_style,
                palette,
                palette.accent,
            );
        }

        // Match counter.
        let count_label = if find.total == 0 {
            "0 / 0".to_string()
        } else {
            let current = (find.current.min(find.total - 1) + 1).min(find.total);
            format!("{current} / {}", find.total)
        };
        draw_centered_text(
            list,
            text,
            &count_label,
            &ui_text_style(12.0, 400, palette.text_muted),
            count_rect.x + count_rect.width * 0.5,
            count_rect.y,
            count_rect.height,
            count_rect.width,
        );

        // Prev / next chevrons, case toggle, close.
        draw_chevron(
            list,
            Point::new(prev.x + prev.width * 0.5, prev.y + prev.height * 0.5),
            7.0,
            -std::f32::consts::FRAC_PI_2,
            1.6,
            palette.text,
        );
        draw_chevron(
            list,
            Point::new(next.x + next.width * 0.5, next.y + next.height * 0.5),
            7.0,
            std::f32::consts::FRAC_PI_2,
            1.6,
            palette.text,
        );
        draw_centered_text(
            list,
            text,
            "Aa",
            &ui_text_style(
                12.0,
                600,
                if find.case_sensitive {
                    palette.accent
                } else {
                    palette.text_muted
                },
            ),
            case_toggle.x + case_toggle.width * 0.5,
            case_toggle.y,
            case_toggle.height,
            case_toggle.width,
        );
        draw_x(
            list,
            Point::new(close.x + close.width * 0.5, close.y + close.height * 0.5),
            8.0,
            1.6,
            palette.text_muted,
        );

        self.layout.find = Some(FindLayout {
            bar,
            input,
            prev,
            next,
            case_toggle,
            close,
            text_x,
            char_width,
        });
    }

    fn render_suggestions(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        text: &mut TextEngine,
        width: f32,
        height: f32,
        palette: &Palette,
    ) {
        if !state.omnibox.focused {
            return;
        }
        if !matches!(state.panel, Panel::None | Panel::Suggestions) {
            return;
        }
        let items = state.omnibox.visible_suggestions();
        if items.is_empty() {
            return;
        }
        let y = CHROME_HEIGHT;
        let max_list_h = (height - y - 8.0).max(0.0);
        if max_list_h < SUGGESTION_ROW_HEIGHT {
            return;
        }
        let max_w = (width - 16.0).max(0.0);
        if max_w < 80.0 {
            return;
        }
        let desired_w = if self.layout.omnibox.width > 0.0 {
            self.layout.omnibox.width
        } else {
            360.0
        };
        let panel_w = desired_w.clamp(220.0, 480.0).min(max_w);
        let x = clamp_f32(self.layout.omnibox.x, 8.0, (width - panel_w - 8.0).max(8.0));
        let content_h = items.len() as f32 * SUGGESTION_ROW_HEIGHT + PANEL_PADDING * 2.0;
        let panel_h = content_h.min(max_list_h);
        if panel_h <= PANEL_PADDING * 2.0 {
            return;
        }
        let rect = Rect::new(x, y, panel_w, panel_h);
        push_panel_chrome(list, rect, palette);

        let inner = Rect::new(
            rect.x + PANEL_PADDING,
            rect.y + PANEL_PADDING,
            (rect.width - PANEL_PADDING * 2.0).max(0.0),
            (rect.height - PANEL_PADDING * 2.0).max(0.0),
        );
        push_clip(list, inner);
        let mut rows = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let row_rect = Rect::new(
                inner.x,
                inner.y + idx as f32 * SUGGESTION_ROW_HEIGHT,
                inner.width,
                SUGGESTION_ROW_HEIGHT,
            );
            rows.push(SuggestionRowLayout {
                rect: row_rect,
                index: idx,
                url: item.url.clone(),
            });
            let hovered = self.hover == Hover::Suggestion(idx);
            let selected = state.omnibox.selected_suggestion == Some(idx);
            if selected || hovered {
                fill_rounded(
                    list,
                    row_rect,
                    if selected {
                        palette.selected
                    } else {
                        palette.hover
                    },
                    BorderRadii::uniform(6.0),
                );
            }
            // Kind tag.
            let tag_rect = Rect::new(row_rect.x + 8.0, row_rect.y + 12.0, 30.0, 20.0);
            fill_rounded(
                list,
                tag_rect,
                if selected {
                    palette.accent
                } else {
                    palette.hover
                },
                BorderRadii::uniform(4.0),
            );
            draw_centered_text(
                list,
                text,
                item.kind.tag(),
                &ui_text_style(
                    10.0,
                    700,
                    if selected {
                        palette.accent_text
                    } else {
                        palette.text_muted
                    },
                ),
                tag_rect.x + tag_rect.width * 0.5,
                tag_rect.y,
                tag_rect.height,
                tag_rect.width - 2.0,
            );
            let content_x = tag_rect.right() + 8.0;
            let content_w = (row_rect.right() - 8.0 - content_x).max(0.0);
            let title = if item.title.trim().is_empty() {
                &item.url
            } else {
                &item.title
            };
            draw_text_fitted(
                list,
                text,
                title,
                &ui_text_style(13.5, 500, palette.text),
                content_x,
                row_rect.y + 3.0,
                20.0,
                content_w,
            );
            draw_text_fitted(
                list,
                text,
                &item.url,
                &ui_text_style(11.5, 400, palette.text_muted),
                content_x,
                row_rect.y + 21.0,
                20.0,
                content_w,
            );
        }
        pop_clip(list);
        self.layout.suggestions = Some(SuggestionsLayout { rect, rows });
    }

    fn render_panel(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        text: &mut TextEngine,
        width: f32,
        height: f32,
        palette: &Palette,
    ) {
        if !matches!(
            state.panel,
            Panel::Menu | Panel::History | Panel::Bookmarks | Panel::Downloads
        ) {
            return;
        }
        // Suggestions take precedence while the omnibox is focused and no
        // other panel was explicitly opened.
        if state.omnibox.focused
            && matches!(state.panel, Panel::None | Panel::Suggestions)
            && !state.omnibox.visible_suggestions().is_empty()
        {
            self.layout.panel = None;
            return;
        }
        let y = CHROME_HEIGHT;
        let max_h = (height - y - 8.0).max(0.0);
        if max_h < 24.0 {
            return;
        }
        let base_w: f32 = if state.panel == Panel::Menu {
            240.0
        } else {
            360.0
        };
        let panel_w = base_w.min((width - 16.0).max(0.0));
        if panel_w < 60.0 {
            return;
        }
        let anchor_right = match state.panel {
            Panel::Menu => self.layout.menu_button.right(),
            _ => {
                if self.layout.downloads_button.width > 0.0 {
                    self.layout.downloads_button.right()
                } else {
                    width - 8.0
                }
            }
        };
        let x = clamp_f32(
            anchor_right - panel_w,
            8.0,
            (width - panel_w - 8.0).max(8.0),
        );

        let row_count = match state.panel {
            Panel::Menu => state.panel_state.menu.len(),
            Panel::History => state.panel_state.history.len(),
            Panel::Bookmarks => state.panel_state.bookmarks.len(),
            Panel::Downloads => state.panel_state.downloads.len(),
            _ => 0,
        };
        let row_h = match state.panel {
            Panel::Menu => MENU_ROW_HEIGHT,
            Panel::Downloads => DOWNLOAD_ROW_HEIGHT,
            _ => PANEL_ROW_HEIGHT,
        };
        let empty_h = 56.0f32;
        let content_h = if row_count == 0 {
            empty_h + PANEL_PADDING * 2.0
        } else {
            row_count as f32 * row_h + PANEL_PADDING * 2.0
        };
        let max_panel_h = max_h.min(if state.panel == Panel::Menu {
            400.0
        } else {
            420.0
        });
        let panel_h = content_h.min(max_panel_h);
        if panel_h <= PANEL_PADDING * 2.0 {
            return;
        }
        let rect = Rect::new(x, y, panel_w, panel_h);
        push_panel_chrome(list, rect, palette);

        let list_rect = Rect::new(
            rect.x + PANEL_PADDING,
            rect.y + PANEL_PADDING,
            (rect.width - PANEL_PADDING * 2.0).max(0.0),
            (rect.height - PANEL_PADDING * 2.0).max(0.0),
        );
        let content_inner_h = if row_count == 0 {
            empty_h
        } else {
            row_count as f32 * row_h
        };
        let max_scroll = (content_inner_h - list_rect.height).max(0.0);
        self.panel_scroll = clamp_f32(self.panel_scroll, 0.0, max_scroll);
        let scroll = self.panel_scroll;
        self.layout.scroll_offset = scroll;

        let mut rows = Vec::with_capacity(row_count);
        if row_count == 0 {
            let message = match state.panel {
                Panel::Menu => "No menu items",
                Panel::History => "No history yet",
                Panel::Bookmarks => "No bookmarks yet",
                Panel::Downloads => "No downloads yet",
                _ => "",
            };
            draw_centered_text(
                list,
                text,
                message,
                &ui_text_style(13.0, 400, palette.text_muted),
                list_rect.x + list_rect.width * 0.5,
                list_rect.y,
                list_rect.height,
                list_rect.width - 12.0,
            );
        } else {
            push_clip(list, list_rect);
            match state.panel {
                Panel::Menu => {
                    let label_style = ui_text_style(13.5, 500, palette.text);
                    for (idx, item) in state.panel_state.menu.iter().enumerate() {
                        let row_rect = Rect::new(
                            list_rect.x,
                            list_rect.y + idx as f32 * row_h - scroll,
                            list_rect.width,
                            row_h,
                        );
                        rows.push(PanelRowLayout {
                            rect: row_rect,
                            index: idx,
                            action: item.action.clone(),
                            delete_rect: None,
                            delete_action: None,
                            cancel_rect: None,
                            cancel_action: None,
                        });
                        if row_rect.intersect(list_rect).is_none() {
                            continue;
                        }
                        if self.hover == Hover::PanelRow(idx) {
                            fill_rounded(
                                list,
                                row_rect.inset(EdgeSizes::new(0.0, 4.0, 0.0, 4.0)),
                                palette.hover,
                                BorderRadii::uniform(5.0),
                            );
                        }
                        draw_text_fitted(
                            list,
                            text,
                            &item.label,
                            &label_style,
                            row_rect.x + 12.0,
                            row_rect.y,
                            row_rect.height,
                            (row_rect.width - 24.0).max(0.0),
                        );
                    }
                }
                Panel::History | Panel::Bookmarks => {
                    let source = if state.panel == Panel::History {
                        &state.panel_state.history
                    } else {
                        &state.panel_state.bookmarks
                    };
                    let label_style = ui_text_style(13.5, 500, palette.text);
                    let detail_style = ui_text_style(11.5, 400, palette.text_muted);
                    for (idx, item) in source.iter().enumerate() {
                        let row_rect = Rect::new(
                            list_rect.x,
                            list_rect.y + idx as f32 * row_h - scroll,
                            list_rect.width,
                            row_h,
                        );
                        let delete_rect = item.delete_action.as_ref().map(|_| {
                            Rect::new(
                                row_rect.right() - 8.0 - 22.0,
                                row_rect.y + (row_rect.height - 22.0) * 0.5,
                                22.0,
                                22.0,
                            )
                        });
                        rows.push(PanelRowLayout {
                            rect: row_rect,
                            index: idx,
                            action: item.action.clone(),
                            delete_rect,
                            delete_action: item.delete_action.clone(),
                            cancel_rect: None,
                            cancel_action: None,
                        });
                        if row_rect.intersect(list_rect).is_none() {
                            continue;
                        }
                        if self.hover == Hover::PanelRow(idx) {
                            fill_rounded(
                                list,
                                row_rect.inset(EdgeSizes::new(0.0, 4.0, 0.0, 4.0)),
                                palette.hover,
                                BorderRadii::uniform(6.0),
                            );
                        }
                        let delete_hover = self.hover == Hover::PanelDelete(idx);
                        if let Some(delete) = delete_rect {
                            if delete_hover {
                                fill_rounded(
                                    list,
                                    delete,
                                    palette.danger.with_alpha(40),
                                    BorderRadii::uniform(4.0),
                                );
                            }
                            draw_x(
                                list,
                                Point::new(
                                    delete.x + delete.width * 0.5,
                                    delete.y + delete.height * 0.5,
                                ),
                                8.0,
                                1.6,
                                if delete_hover {
                                    palette.danger
                                } else {
                                    palette.text_muted
                                },
                            );
                        }
                        let text_right = delete_rect
                            .map(|d| d.x - 6.0)
                            .unwrap_or(row_rect.right() - 8.0);
                        let max_w = (text_right - (row_rect.x + 10.0)).max(0.0);
                        let label = if item.label.trim().is_empty() {
                            &item.detail
                        } else {
                            &item.label
                        };
                        draw_text_fitted(
                            list,
                            text,
                            label,
                            &label_style,
                            row_rect.x + 10.0,
                            row_rect.y + 3.0,
                            21.0,
                            max_w,
                        );
                        if !item.detail.trim().is_empty() {
                            draw_text_fitted(
                                list,
                                text,
                                &item.detail,
                                &detail_style,
                                row_rect.x + 10.0,
                                row_rect.y + 22.0,
                                19.0,
                                max_w,
                            );
                        }
                    }
                }
                Panel::Downloads => {
                    let name_style = ui_text_style(13.5, 500, palette.text);
                    let status_style = ui_text_style(11.5, 400, palette.text_muted);
                    for (idx, item) in state.panel_state.downloads.iter().enumerate() {
                        let row_rect = Rect::new(
                            list_rect.x,
                            list_rect.y + idx as f32 * row_h - scroll,
                            list_rect.width,
                            row_h,
                        );
                        let cancel_rect = item.cancel_action.as_ref().map(|_| {
                            Rect::new(
                                row_rect.right() - 6.0 - 22.0,
                                row_rect.y + (row_rect.height - 22.0) * 0.5,
                                22.0,
                                22.0,
                            )
                        });
                        rows.push(PanelRowLayout {
                            rect: row_rect,
                            index: idx,
                            action: item.action.clone(),
                            delete_rect: None,
                            delete_action: None,
                            cancel_rect,
                            cancel_action: item.cancel_action.clone(),
                        });
                        if row_rect.intersect(list_rect).is_none() {
                            continue;
                        }
                        if self.hover == Hover::PanelRow(idx) {
                            fill_rounded(
                                list,
                                row_rect.inset(EdgeSizes::new(0.0, 4.0, 0.0, 4.0)),
                                palette.hover,
                                BorderRadii::uniform(6.0),
                            );
                        }
                        let cancel_hover = self.hover == Hover::DownloadCancel(idx);
                        if let Some(cancel) = cancel_rect {
                            if cancel_hover {
                                fill_rounded(
                                    list,
                                    cancel,
                                    palette.danger.with_alpha(40),
                                    BorderRadii::uniform(4.0),
                                );
                            }
                            draw_x(
                                list,
                                Point::new(
                                    cancel.x + cancel.width * 0.5,
                                    cancel.y + cancel.height * 0.5,
                                ),
                                8.0,
                                1.6,
                                if cancel_hover {
                                    palette.danger
                                } else {
                                    palette.text_muted
                                },
                            );
                        }
                        let text_right = cancel_rect
                            .map(|c| c.x - 6.0)
                            .unwrap_or(row_rect.right() - 10.0);
                        let max_w = (text_right - (row_rect.x + 10.0)).max(0.0);
                        draw_text_fitted(
                            list,
                            text,
                            &item.filename,
                            &name_style,
                            row_rect.x + 10.0,
                            row_rect.y + 3.0,
                            21.0,
                            max_w,
                        );
                        draw_text_fitted(
                            list,
                            text,
                            &item.status,
                            &status_style,
                            row_rect.x + 10.0,
                            row_rect.y + 22.0,
                            18.0,
                            max_w,
                        );
                        // Progress bar.
                        let progress_w = ((text_right - 4.0) - (row_rect.x + 10.0)).max(0.0);
                        if progress_w > 4.0 {
                            let track =
                                Rect::new(row_rect.x + 10.0, row_rect.y + 43.0, progress_w, 4.0);
                            fill_rounded(list, track, palette.track, BorderRadii::uniform(2.0));
                            match item.progress {
                                Some(p) => {
                                    let frac = clamp_f32(p, 0.0, 1.0);
                                    if frac > 0.0 {
                                        fill_rounded(
                                            list,
                                            Rect::new(
                                                track.x,
                                                track.y,
                                                track.width * frac,
                                                track.height,
                                            ),
                                            if frac >= 1.0 {
                                                palette.ok
                                            } else {
                                                palette.accent
                                            },
                                            BorderRadii::uniform(2.0),
                                        );
                                    }
                                }
                                None => {
                                    let w = (track.width * 0.33).max(4.0);
                                    fill_rounded(
                                        list,
                                        Rect::new(track.x, track.y, w, track.height),
                                        palette.accent,
                                        BorderRadii::uniform(2.0),
                                    );
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            pop_clip(list);

            // Scrollbar thumb.
            if max_scroll > 0.0 && list_rect.height > 8.0 {
                let track = Rect::new(rect.right() - 5.0, list_rect.y, 3.0, list_rect.height);
                fill_rounded(
                    list,
                    track,
                    palette.track.with_alpha(120),
                    BorderRadii::uniform(1.5),
                );
                let ratio = (list_rect.height / content_inner_h).clamp(0.1, 1.0);
                let thumb_h = (list_rect.height * ratio).max(8.0);
                let thumb_y = track.y + (track.height - thumb_h) * (scroll / max_scroll);
                fill_rounded(
                    list,
                    Rect::new(track.x, thumb_y, track.width, thumb_h),
                    palette.text_muted.with_alpha(160),
                    BorderRadii::uniform(1.5),
                );
            }
        }

        self.layout.panel = Some(PanelLayout {
            rect,
            list_rect,
            rows,
            scroll_offset: scroll,
            max_scroll,
        });
    }

    fn render_status(
        &mut self,
        list: &mut DisplayList,
        state: &UiState,
        text: &mut TextEngine,
        width: f32,
        height: f32,
        palette: &Palette,
    ) {
        let Some(status) = state
            .status_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let max_w = (width - 16.0).max(0.0);
        if max_w <= 16.0 {
            return;
        }
        let style = ui_text_style(12.0, 400, palette.status_text);
        let measured = measure_text(text, status, &style);
        let box_w = (measured.width + 16.0).min(max_w).max(24.0).min(max_w);
        let box_h = 24.0f32.min(height);
        let y = (height - box_h - 8.0).max(0.0);
        let rect = Rect::new(8.0, y, box_w, box_h);
        fill_rounded(list, rect, palette.status_bg, BorderRadii::uniform(4.0));
        draw_text_fitted(
            list,
            text,
            status,
            &style,
            rect.x + 8.0,
            rect.y,
            rect.height,
            rect.width - 16.0,
        );
        self.layout.status = Some(rect);
    }
}

#[derive(Clone, Copy)]
enum NavIcon {
    Back,
    Forward,
    Reload,
}

fn clip_x(rect: Rect, width: f32) -> Rect {
    if rect.x >= width || rect.width <= 0.0 {
        Rect::ZERO
    } else {
        Rect::new(rect.x, rect.y, rect.width.min(width - rect.x), rect.height)
    }
}

fn fill(list: &mut DisplayList, rect: Rect, color: Color) {
    let rect = sanitize_rect(rect);
    if rect.is_empty() || color.a == 0 {
        return;
    }
    list.push(DisplayItem::FillRect {
        rect,
        color,
        border_radius: BorderRadii::ZERO,
    });
}

fn fill_rounded(list: &mut DisplayList, rect: Rect, color: Color, radii: BorderRadii) {
    let rect = sanitize_rect(rect);
    if rect.is_empty() || color.a == 0 {
        return;
    }
    list.push(DisplayItem::FillRect {
        rect,
        color,
        border_radius: radii,
    });
}

fn stroke_box(list: &mut DisplayList, rect: Rect, width: f32, color: Color, radii: BorderRadii) {
    let rect = sanitize_rect(rect);
    if rect.is_empty() || !width.is_finite() || width <= 0.0 || color.a == 0 {
        return;
    }
    list.push(DisplayItem::StrokeBorder {
        rect,
        widths: EdgeSizes::uniform(width),
        colors: BorderColors::uniform(color),
        styles: BorderStyles::uniform(BorderLineStyle::Solid),
        radii,
    });
}

fn push_panel_chrome(list: &mut DisplayList, rect: Rect, palette: &Palette) {
    list.push(DisplayItem::BoxShadow {
        rect,
        offset: Point::new(0.0, 2.0),
        blur: 8.0,
        spread: 0.0,
        color: palette.shadow,
        inset: false,
    });
    fill_rounded(list, rect, palette.panel_bg, BorderRadii::uniform(8.0));
    stroke_box(list, rect, 1.0, palette.border, BorderRadii::uniform(8.0));
}

fn push_transform_bar(
    list: &mut DisplayList,
    matrix: Affine2D,
    length: f32,
    thickness: f32,
    color: Color,
) {
    list.push(DisplayItem::PushTransform { matrix });
    fill_rounded(
        list,
        Rect::new(0.0, 0.0, length, thickness),
        color,
        BorderRadii::uniform(thickness * 0.5),
    );
    list.push(DisplayItem::PopTransform);
}

/// Draw a chevron centered at `center`. `angle` 0 points right, PI left,
/// -PI/2 up, PI/2 down.
fn draw_chevron(
    list: &mut DisplayList,
    center: Point,
    size: f32,
    angle: f32,
    thickness: f32,
    color: Color,
) {
    let half = size * 0.5;
    let vertex = Point::new(half, 0.0);
    let base = Affine2D::translate(center.x, center.y).mul(Affine2D::rotate(angle));
    for end in [Point::new(-half, -half), Point::new(-half, half)] {
        let dx = vertex.x - end.x;
        let dy = vertex.y - end.y;
        let len = (dx * dx + dy * dy).sqrt().max(0.1);
        let mid = Point::new((vertex.x + end.x) * 0.5, (vertex.y + end.y) * 0.5);
        let arm_angle = dy.atan2(dx);
        let matrix = base
            .mul(Affine2D::translate(mid.x, mid.y))
            .mul(Affine2D::rotate(arm_angle))
            .mul(Affine2D::translate(-len * 0.5, -thickness * 0.5));
        push_transform_bar(list, matrix, len, thickness, color);
    }
}

/// Draw an "X" / close / stop glyph centered at `center`.
fn draw_x(list: &mut DisplayList, center: Point, size: f32, thickness: f32, color: Color) {
    let half = size * 0.5;
    for angle in [std::f32::consts::FRAC_PI_4, -std::f32::consts::FRAC_PI_4] {
        let matrix = Affine2D::translate(center.x, center.y)
            .mul(Affine2D::rotate(angle))
            .mul(Affine2D::translate(-half, -thickness * 0.5));
        push_transform_bar(list, matrix, size, thickness, color);
    }
}

/// Draw a "+" glyph centered at `center`.
fn draw_plus(list: &mut DisplayList, center: Point, size: f32, thickness: f32, color: Color) {
    let half = size * 0.5;
    let radius = BorderRadii::uniform(thickness * 0.5);
    fill_rounded(
        list,
        Rect::new(center.x - half, center.y - thickness * 0.5, size, thickness),
        color,
        radius,
    );
    fill_rounded(
        list,
        Rect::new(center.x - thickness * 0.5, center.y - half, thickness, size),
        color,
        radius,
    );
}

/// Draw a downward arrow (download button) centered at `center`.
fn draw_down_arrow(list: &mut DisplayList, center: Point, size: f32, thickness: f32, color: Color) {
    let shaft_h = size * 0.62;
    fill_rounded(
        list,
        Rect::new(
            center.x - thickness * 0.5,
            center.y - size * 0.45,
            thickness,
            shaft_h,
        ),
        color,
        BorderRadii::uniform(thickness * 0.5),
    );
    draw_chevron(
        list,
        Point::new(center.x, center.y + size * 0.12),
        size * 0.58,
        std::f32::consts::FRAC_PI_2,
        thickness,
        color,
    );
}

fn draw_tab_progress(list: &mut DisplayList, rect: Rect, progress: f32, palette: &Palette) {
    let frac = clamp_f32(if progress.is_finite() { progress } else { 0.0 }, 0.05, 1.0);
    let track = Rect::new(
        rect.x + 6.0,
        rect.bottom() - 3.0,
        (rect.width - 12.0).max(0.0),
        2.0,
    );
    fill(list, track, palette.track);
    fill(
        list,
        Rect::new(track.x, track.y, track.width * frac, track.height),
        palette.accent,
    );
}

fn draw_ring(list: &mut DisplayList, center: Point, radius: f32, palette: &Palette, bg: Color) {
    let size = radius * 2.0;
    fill_rounded(
        list,
        Rect::new(center.x - radius, center.y - radius, size, size),
        palette.text_muted,
        BorderRadii::uniform(radius),
    );
    let inner = radius * 0.5;
    let fill_color = if bg.a > 0 { bg } else { palette.tab_bar_bg };
    fill_rounded(
        list,
        Rect::new(center.x - inner, center.y - inner, inner * 2.0, inner * 2.0),
        fill_color,
        BorderRadii::uniform(inner),
    );
}

fn draw_warning_dot(list: &mut DisplayList, center: Point, palette: &Palette) {
    let r = 5.0;
    fill_rounded(
        list,
        Rect::new(center.x - r, center.y - r, r * 2.0, r * 2.0),
        palette.danger,
        BorderRadii::uniform(r),
    );
    fill(
        list,
        Rect::new(center.x - 0.9, center.y - 3.0, 1.8, 3.6),
        palette.accent_text,
    );
    fill_rounded(
        list,
        Rect::new(center.x - 0.9, center.y + 1.4, 1.8, 1.8),
        palette.accent_text,
        BorderRadii::uniform(0.9),
    );
}

fn draw_favicon_or_placeholder(
    list: &mut DisplayList,
    engine: &mut TextEngine,
    rect: Rect,
    favicon: Option<browser_common::ImageId>,
    title: &str,
    palette: &Palette,
) {
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }
    if let Some(image_id) = favicon {
        list.push(DisplayItem::DrawImage {
            dest: rect,
            image_id,
            sampling: ImageSampling::Linear,
        });
        return;
    }
    fill_rounded(list, rect, palette.track, BorderRadii::uniform(4.0));
    let initial = title
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().next().unwrap_or(c));
    if let Some(ch) = initial {
        let text = ch.to_string();
        draw_centered_text(
            list,
            engine,
            &text,
            &ui_text_style(10.0, 700, palette.text_muted),
            rect.x + rect.width * 0.5,
            rect.y,
            rect.height,
            rect.width,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_input_contents(
    list: &mut DisplayList,
    engine: &mut TextEngine,
    area: Rect,
    text_x: f32,
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    focused: bool,
    placeholder: &str,
    text_style: &TextStyle,
    placeholder_style: &TextStyle,
    palette: &Palette,
    cursor_color: Color,
) -> f32 {
    let area = sanitize_rect(area);
    if area.is_empty() {
        return 8.0;
    }
    let char_count = text.chars().count();
    let cursor = cursor.min(char_count);
    let preedit_text = if focused { preedit.unwrap_or("") } else { "" };
    let preedit_style = TextStyle {
        color: palette.accent,
        decoration: TextDecorations::UNDERLINE,
        ..text_style.clone()
    };
    let preedit_w = measure_text(engine, preedit_text, &preedit_style).width;

    if text.is_empty() && preedit_text.is_empty() {
        let (ph, _) = fit_text(engine, placeholder, placeholder_style, area.width)
            .unwrap_or_else(|| (String::new(), 0.0));
        if !ph.is_empty() {
            draw_text_at(
                list,
                engine,
                &ph,
                placeholder_style,
                text_x,
                area.y,
                area.height,
                None,
            );
        }
        if focused {
            fill(
                list,
                Rect::new(text_x, area.y + 4.0, 1.5, (area.height - 8.0).max(2.0)),
                cursor_color,
            );
        }
        return 8.0;
    }

    let full_w = measure_text(engine, text, text_style).width + preedit_w;
    let cursor_prefix_w = measure_text(engine, char_prefix(text, cursor), text_style).width;
    let cursor_px = cursor_prefix_w + preedit_w;
    let scroll = if focused {
        let want = cursor_px - (area.width - 2.0).max(0.0);
        clamp_f32(want, 0.0, (full_w - area.width).max(0.0))
    } else {
        0.0
    };

    push_clip(list, area);
    if focused && let Some((a, b)) = selection {
        let len = char_count;
        let a = a.min(len);
        let b = b.min(len);
        if a < b {
            let x1 = text_x + measure_text(engine, char_prefix(text, a), text_style).width - scroll;
            let x2 = text_x + measure_text(engine, char_prefix(text, b), text_style).width - scroll;
            fill(
                list,
                Rect::new(
                    x1,
                    area.y + 2.0,
                    (x2 - x1).max(0.0),
                    (area.height - 4.0).max(0.0),
                ),
                palette.selection,
            );
        }
    }
    if !text.is_empty() {
        draw_text_at(
            list,
            engine,
            text,
            text_style,
            text_x - scroll,
            area.y,
            area.height,
            None,
        );
    }
    if focused && !preedit_text.is_empty() {
        let px = text_x + cursor_prefix_w - scroll;
        draw_text_at(
            list,
            engine,
            preedit_text,
            &preedit_style,
            px,
            area.y,
            area.height,
            None,
        );
    }
    if focused {
        let cursor_x = text_x + cursor_px - scroll;
        fill(
            list,
            Rect::new(cursor_x, area.y + 3.0, 1.5, (area.height - 6.0).max(2.0)),
            cursor_color,
        );
    }
    pop_clip(list);

    if char_count == 0 {
        8.0
    } else {
        (full_w / char_count as f32).max(1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_centered_text(
    list: &mut DisplayList,
    engine: &mut TextEngine,
    text: &str,
    style: &TextStyle,
    center_x: f32,
    row_y: f32,
    row_height: f32,
    max_width: f32,
) {
    let Some((fitted, width)) = fit_text(engine, text, style, max_width) else {
        return;
    };
    draw_text_at(
        list,
        engine,
        &fitted,
        style,
        center_x - width * 0.5,
        row_y,
        row_height,
        None,
    );
}
