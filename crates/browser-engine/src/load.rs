//! Navigation and document loading pipeline: fetch, parse, stylesheets,
//! scripts, images, layout, paint, history and site-policy helpers.

use browser_common::url::{is_local_host, is_private_ipv4, origin_of, site_key};
use browser_common::{
    Color, EngineToUi, FrameId, ImageId, LoadError, NodeId, Point, ResourceType, SecurityState,
    SessionHistoryEntry, Size, Url,
};
use browser_css::{
    BackgroundImage, BorderStyle, BoxSizing, Display, FontFace, FontFaceSource, LengthValue,
    MediaContext, Origin, StyleSheet, Token,
};
use browser_dom::DomTree;
use browser_gfx::Rasterizer;
use browser_html::{ParseOptions, decode_html_bytes, parse_document_with_options};
use browser_js::{DomEvent, JsEngine, JsError, JsLimits, LifecyclePhase};
use browser_net::about::{AboutContext, about_page};
use browser_net::{CancellationToken, CspPolicy, FetchRequest, NetClient, NetError};
use browser_storage::JsMode;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::forms;
use crate::js_host::{ImportMap, JsHost, NavRequest, local_storage_key};
use crate::page::{LoadMode, LoadedWebFont, PageEngine, PostRequest};
use crate::util::{
    decode_text_bytes, escape_html, media_query_to_css, normalize_host, percent_decode, unix_now_ms,
};

pub(crate) const MAX_STYLESHEET_BYTES: usize = 10 * 1024 * 1024;
const MAX_IMPORT_DEPTH: usize = 8;
pub(crate) const MAX_IMAGES: usize = 500;
/// Upper bound on per-node `<img>` load state entries (connected document
/// images plus detached `new Image()` preloaders).
const MAX_IMAGE_STATES: usize = 1024;
pub(crate) const MAX_BACKGROUND_IMAGES: usize = 200;
const MAX_JS_DEPTH: usize = 256;
/// A single script may time out (watchdog) without discarding the runtime;
/// repeated timeouts on the same document disable JavaScript for the load.
const MAX_JS_TIMEOUTS_PER_LOAD: u32 = 3;

impl PageEngine {
    /// Navigate the tab to `url`, replacing the current document.
    pub fn navigate(&mut self, url: Url, referrer: Option<Url>) -> Vec<EngineToUi> {
        self.navigate_internal(url, referrer, false, None, LoadMode::Normal)
    }

    /// Reload the current document. `bypass_cache` skips the HTTP cache lookup.
    pub fn reload(&mut self, bypass_cache: bool) -> Vec<EngineToUi> {
        let url = self.url.clone();
        self.navigate_internal(url, None, bypass_cache, None, LoadMode::Reload)
    }

    /// Toggle the content blocker for `host`, updating the shared network
    /// allowlist and persisting the site override when storage is available.
    pub fn set_host_blocker_enabled(&mut self, host: &str, enabled: bool) {
        let key = normalize_host(host);
        if key.is_empty() {
            return;
        }
        self.site_blocker.insert(key.clone(), enabled);
        self.applied_blocker.insert(key.clone());
        self.net.set_host_allowlisted(&key, !enabled);
        let global_default = self.cfg.config.blocker.enabled;
        let override_value = if enabled == global_default {
            None
        } else {
            Some(enabled)
        };
        self.persist_site_blocker(&key, override_value);
    }

    /// Toggle JavaScript for `host`. Persists the site override and reloads the
    /// current page when the host matches (emitted events are buffered and
    /// returned by the next `handle_command` / `tick` or
    /// [`PageEngine::take_pending_events`]).
    pub fn set_host_js_enabled(&mut self, host: &str, enabled: bool) {
        let key = normalize_host(host);
        self.site_js.insert(key.clone(), enabled);
        let global_default = matches!(self.cfg.config.javascript.mode, JsMode::Enabled);
        let override_value = if enabled == global_default {
            None
        } else {
            Some(enabled)
        };
        self.persist_site_js(&key, override_value);
        if site_key(&self.url) == key && self.url.scheme() != "about" {
            let events = self.reload(false);
            self.pending_events.extend(events);
        }
    }

    /// Whether JavaScript should run for `host` under the configured mode and
    /// per-site override (in-memory map first, then storage).
    pub fn js_enabled_for_host(&self, host: &str) -> bool {
        self.js_enabled_for_site_key(&normalize_host(host))
    }

    fn js_enabled_for_site_key(&self, key: &str) -> bool {
        let override_value = if let Some(value) = self.site_js.get(key) {
            Some(*value)
        } else {
            self.storage_site_js(key)
        };
        match self.cfg.config.javascript.mode {
            JsMode::Disabled => false,
            JsMode::Enabled => override_value != Some(false),
            JsMode::Allowlist => override_value == Some(true),
        }
    }

    fn storage_site_js(&self, host: &str) -> Option<bool> {
        let storage = self.storage.as_ref()?;
        let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        let settings = guard.site_settings(host).ok().flatten()?;
        settings.js_enabled
    }

    fn storage_site_blocker(&self, host: &str) -> Option<bool> {
        let storage = self.storage.as_ref()?;
        let guard = storage.lock().unwrap_or_else(|poison| poison.into_inner());
        let settings = guard.site_settings(host).ok().flatten()?;
        settings.blocker_enabled
    }

    fn js_allowed_for_url(&self, url: &Url) -> bool {
        if url.scheme() == "about" {
            return false;
        }
        self.js_enabled_for_site_key(&site_key(url))
    }

    fn sync_blocker_override(&mut self, host: &str) {
        let key = normalize_host(host);
        if key.is_empty() {
            return;
        }
        let value = self
            .site_blocker
            .get(&key)
            .copied()
            .or_else(|| self.storage_site_blocker(&key));
        match value {
            Some(enabled) => {
                self.net.set_host_allowlisted(&key, !enabled);
                self.applied_blocker.insert(key);
            }
            None => {
                if self.applied_blocker.remove(&key) {
                    self.net.set_host_allowlisted(&key, false);
                }
            }
        }
    }

    fn history_event(&self) -> EngineToUi {
        EngineToUi::HistoryStateChanged {
            tab_id: self.tab_id,
            can_go_back: !self.history.is_empty() && self.history_index > 0,
            can_go_forward: !self.history.is_empty() && self.history_index + 1 < self.history.len(),
        }
    }

    fn go_history(&mut self, delta: i32) -> Vec<EngineToUi> {
        if self.history.is_empty() {
            return Vec::new();
        }
        let current = self.history_index as i64;
        let target = current + i64::from(delta);
        if target < 0 || target >= self.history.len() as i64 {
            return Vec::new();
        }
        self.update_history_scroll();
        self.sync_current_history_frames();
        self.sync_current_history_inner_scroll();
        let index = target as usize;
        let entry = self.history[index].clone();
        let current_doc = self
            .history
            .get(self.history_index)
            .map(|entry| entry.document_id)
            .unwrap_or(0);
        if entry.document_id != 0 && entry.document_id == current_doc {
            self.history_index = index;
            self.url = entry.url.clone();
            if !self.has_base_element {
                self.base_url = entry.url.clone();
            }
            let old_scroll = self.scroll;
            let max = self.max_scroll();
            self.scroll = Point::new(
                entry.scroll_x.clamp(0.0, max.x),
                entry.scroll_y.clamp(0.0, max.y),
            );
            if self.scroll != old_scroll {
                self.queue_page_scroll_event(FrameId::ROOT);
            }
            self.inner_scroll =
                crate::page::restore_inner_scroll(&self.dom, &mut self.layout, &entry.inner_scroll);
            let mut events = Vec::new();
            self.clear_selection_without_repaint(&mut events);
            let mut pop = DomEvent::new("popstate");
            pop.cancelable = false;
            pop.target = NodeId::ROOT;
            let (_, mut side) = self.dispatch_js_event(NodeId::ROOT, &pop);
            events.append(&mut side);
            if events
                .iter()
                .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
            {
                return events;
            }
            if self.dom.generation() != self.last_built_generation {
                forms::ensure_form_states(&mut self.dom);
                self.rebuild_styles();
                self.rebuild_layout();
            }
            self.restore_frame_history(&entry.frames);
            self.rebuild_display_list();
            let frame = self.paint_frame_on_load();
            self.last_built_generation = self.dom.generation();
            events.push(self.history_event());
            if let Some(find) = self.find_results_event() {
                events.push(find);
            }
            events.push(EngineToUi::LoadFinished {
                tab_id: self.tab_id,
                final_url: self.url.clone(),
                security: self.security,
                same_document: true,
            });
            if let Some(frame) = frame {
                events.push(EngineToUi::FrameReady {
                    tab_id: self.tab_id,
                    frame,
                });
            }
            events.push(self.memory_event());
            return events;
        }
        self.navigate_internal(
            entry.url.clone(),
            None,
            false,
            None,
            LoadMode::History {
                index,
                scroll: Point::new(entry.scroll_x, entry.scroll_y),
            },
        )
    }

    pub(crate) fn go_back(&mut self) -> Vec<EngineToUi> {
        self.go_history(-1)
    }

    pub(crate) fn go_forward(&mut self) -> Vec<EngineToUi> {
        self.go_history(1)
    }

    pub(crate) fn process_nav_requests(&mut self, requests: Vec<NavRequest>) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        for request in requests {
            let mut produced = match request {
                NavRequest::Navigate(url) => {
                    let referrer = Some(self.url.clone());
                    self.navigate(url, referrer)
                }
                NavRequest::Replace(url) => {
                    let referrer = Some(self.url.clone());
                    self.navigate_internal(url, referrer, false, None, LoadMode::Replace)
                }
                NavRequest::Reload => self.reload(false),
                NavRequest::Back => self.go_back(),
                NavRequest::Forward => self.go_forward(),
                NavRequest::PushState(url, state) => self.apply_state_url(url, state, true),
                NavRequest::ReplaceState(url, state) => self.apply_state_url(url, state, false),
                NavRequest::OpenTab(url) => {
                    events.push(EngineToUi::OpenNewTab {
                        url,
                        background: false,
                    });
                    Vec::new()
                }
                NavRequest::FormSubmit { form, submitter } => self.form_submit(form, submitter),
            };
            events.append(&mut produced);
        }
        events
    }

    fn apply_state_url(&mut self, url: Url, state: String, push: bool) -> Vec<EngineToUi> {
        if !same_origin(&self.url, &url) {
            return Vec::new();
        }
        self.url = url.clone();
        if !self.has_base_element {
            self.base_url = url.clone();
        }
        let existing_doc = self
            .history
            .get(self.history_index)
            .map(|entry| entry.document_id)
            .unwrap_or(0);
        let document_id = if existing_doc == 0 {
            self.allocate_document_id()
        } else {
            existing_doc
        };
        if push {
            let entry =
                SessionHistoryEntry::new(url, self.title.clone(), self.scroll.x, self.scroll.y)
                    .with_state(state)
                    .with_document_id(document_id)
                    .with_frames(self.frames.history_entries())
                    .with_inner_scroll(crate::page::inner_scroll_entries(&self.inner_scroll));
            if self.history.is_empty() {
                self.history.push(entry);
                self.history_index = 0;
            } else {
                let keep = (self.history_index + 1).min(self.history.len());
                self.history.truncate(keep);
                self.history.push(entry);
                self.history_index = self.history.len().saturating_sub(1);
            }
        } else if !self.history.is_empty() {
            if let Some(entry) = self.history.get_mut(self.history_index) {
                entry.url = url;
                entry.title = self.title.clone();
                entry.state = state;
                entry.frames = self.frames.history_entries();
                entry.inner_scroll = crate::page::inner_scroll_entries(&self.inner_scroll);
            }
        } else {
            let entry =
                SessionHistoryEntry::new(url, self.title.clone(), self.scroll.x, self.scroll.y)
                    .with_state(state)
                    .with_document_id(document_id)
                    .with_frames(self.frames.history_entries())
                    .with_inner_scroll(crate::page::inner_scroll_entries(&self.inner_scroll));
            self.history.push(entry);
            self.history_index = 0;
        }
        vec![self.history_event()]
    }

    /// Main synchronous navigation pipeline.
    pub(crate) fn navigate_internal(
        &mut self,
        url: Url,
        referrer: Option<Url>,
        bypass_cache: bool,
        post: Option<PostRequest>,
        mode: LoadMode,
    ) -> Vec<EngineToUi> {
        // The old document leaves before the new navigation commits: fire
        // visibilitychange, beforeunload, pagehide and unload while its JS
        // runtime and DOM are still intact (beacons are sent synchronously).
        self.dispatch_unload_events();
        if let Some(old) = self.take_cancellation() {
            old.cancel();
        }
        let token = CancellationToken::new();
        self.set_cancellation(Some(token.clone()));
        self.loading = true;
        self.suspended = false;
        self.blocked_count = 0;
        self.pending_file_input = None;

        let mut events = Vec::new();
        events.push(EngineToUi::LoadStarted {
            tab_id: self.tab_id,
            url: url.clone(),
        });
        events.push(EngineToUi::LoadProgress {
            tab_id: self.tab_id,
            progress: 0.05,
        });

        if let Some(referrer) = &referrer
            && web_to_local_blocked(referrer, &url)
        {
            self.show_error_page(
                "Error",
                "Navigation from a web page to a local or internal page was blocked.",
                &url,
                LoadError::Security(
                    "web content may not navigate to file: or about: URLs".to_string(),
                ),
                &mode,
                &mut events,
            );
            return events;
        }

        // A new document drops the old JS runtime and per-load state.
        self.js = None;
        self.js_enabled = false;
        self.js_disabled_for_load = false;
        self.unload_events_dispatched = false;
        self.timer_origin = None;
        self.pending_js_nav.clear();
        self.pending_js_title = None;
        self.pending_js_scroll.clear();
        self.js_scrolled_during_load = false;
        self.js_inner_scrolled_during_load = false;
        self.pending_inner_scroll_events.clear();
        self.pending_page_scroll_events.clear();
        self.import_map = ImportMap::default();
        self.cached_sheets = None;
        self.cached_style_index = None;
        self.cached_stylesheet_generation = None;
        self.container_sizes.clear();
        self.handled_scripts.clear();
        self.pending_dynamic_scripts.clear();
        self.pending_dynamic_images.clear();
        self.pending_dynamic_stylesheets.clear();
        self.handled_dynamic_stylesheets.clear();
        self.pending_frame_messages.clear();
        self.pending_frame_navs.clear();
        self.pending_frame_focus.clear();
        self.child_js_init_guard = false;
        self.child_js_init_depth = 0;
        self.js_timeout_count = 0;

        let host = normalize_host(url.host_str().unwrap_or(""));
        self.sync_blocker_override(&host);

        let about_stats = Some(self.memory_stats());
        let response = if url.scheme() == "about" {
            let context = AboutContext {
                config: Some(self.cfg.config.clone()),
                stats: about_stats,
                rss_bytes: None,
                cache_stats: Some(self.net.cache_stats()),
                suffix: None,
            };
            about_page(&url, &context)
                .ok_or_else(|| NetError::InvalidUrl(format!("unsupported about page: {url}")))
        } else if let Some(post) = post {
            let mut request = FetchRequest::post(url.clone(), post.body, &post.content_type)
                .with_resource_type(ResourceType::Document)
                .with_bypass_cache(bypass_cache)
                .with_upgrade_https(false)
                .with_cancellation(token.clone());
            if let Some(referrer) = referrer {
                request = request.with_referrer(referrer);
            }
            self.net.fetch_blocking(request)
        } else {
            let mut request = FetchRequest::document(url.clone())
                .with_bypass_cache(bypass_cache)
                .with_cancellation(token.clone());
            if let Some(referrer) = referrer {
                request = request.with_referrer(referrer);
            }
            self.net.fetch_blocking(request)
        };

        let response = match response {
            Ok(response) => {
                if token.is_cancelled() {
                    self.loading = false;
                    self.set_cancellation(None);
                    events.push(EngineToUi::LoadFailed {
                        tab_id: self.tab_id,
                        url: self.url.clone(),
                        error: LoadError::Cancelled,
                        security: self.security,
                    });
                    return events;
                }
                response
            }
            Err(NetError::Cancelled) => {
                self.loading = false;
                self.set_cancellation(None);
                events.push(EngineToUi::LoadFailed {
                    tab_id: self.tab_id,
                    url: self.url.clone(),
                    error: LoadError::Cancelled,
                    security: self.security,
                });
                return events;
            }
            Err(NetError::Blocked { .. }) => {
                self.blocked_count = self.blocked_count.saturating_add(1);
                self.show_error_page(
                    "Blocked",
                    "This page was blocked by the content blocker.",
                    &url,
                    LoadError::Blocked,
                    &mode,
                    &mut events,
                );
                return events;
            }
            Err(error) => {
                let load_error: LoadError = error.clone().into();
                let message = error.to_string();
                self.show_error_page("Error", &message, &url, load_error, &mode, &mut events);
                return events;
            }
        };

        if response.content_disposition_is_attachment() {
            let final_url = response.url.clone();
            let suggested_filename = response.content_disposition_filename();
            self.loading = false;
            self.set_cancellation(None);
            events.push(EngineToUi::StartDownload {
                tab_id: self.tab_id,
                url: final_url,
                suggested_filename,
            });
            events.push(EngineToUi::LoadProgress {
                tab_id: self.tab_id,
                progress: 1.0,
            });
            events.push(EngineToUi::LoadFinished {
                tab_id: self.tab_id,
                final_url: self.url.clone(),
                security: self.security,
                same_document: true,
            });
            events.push(self.memory_event());
            return events;
        }

        if response.body.len() > self.cfg.max_html_bytes {
            self.show_error_page(
                "Error",
                "The document exceeded the maximum allowed size.",
                &url,
                LoadError::TooLarge,
                &mode,
                &mut events,
            );
            return events;
        }

        let final_url = response.url.clone();
        let security = security_for_url(&final_url, response.https_fallback);
        events.push(EngineToUi::LoadProgress {
            tab_id: self.tab_id,
            progress: 0.25,
        });

        // Reset the per-document state.
        let had_find = !self.find_query.is_empty();
        let history_frames_to_restore = match &mode {
            LoadMode::History { index, .. } => self
                .history
                .get(*index)
                .map(|entry| entry.frames.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let history_inner_scroll_to_restore = match &mode {
            LoadMode::History { index, .. } => self
                .history
                .get(*index)
                .map(|entry| entry.inner_scroll.clone())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        self.url = final_url.clone();
        self.base_url = final_url.clone();
        self.has_base_element = false;
        self.security = security;
        self.favicon_png = None;
        self.csp = browser_net::CspPolicy::from_response_headers(&response.headers);
        self.images.clear();
        self.url_images.clear();
        self.image_states.clear();
        self.media_reset_document();
        self.clear_streams();
        self.failed_background_urls.clear();
        self.next_image_id = 1;
        self.external_css.clear();
        self.adopted_stylesheets.clear();
        self.document_font_faces.clear();
        self.blocker_css.clear();
        // `rebuild_layout` clamps the scroll offset and writes it back to the
        // current history entry. Save the entry we are leaving so that
        // Back/Forward can still restore its scroll position.
        let preserved_history = if self.history.is_empty() {
            None
        } else {
            self.update_history_scroll();
            self.sync_current_history_frames();
            self.sync_current_history_inner_scroll();
            Some((self.history_index, self.scroll))
        };
        self.frames.clear();
        self.focused_frame = FrameId::ROOT;
        self.hover_frame = FrameId::ROOT;
        self.selection_frame = FrameId::ROOT;
        self.pointer_target = None;
        self.pressed_target = None;
        self.pending_file_input_frame = FrameId::ROOT;
        self.user_activated = false;
        self.scroll = Point::ZERO;
        self.inner_scroll.clear();
        self.pending_inner_scroll_events.clear();
        self.pending_page_scroll_events.clear();
        self.hover_chain.clear();
        self.hover_url = None;
        self.cursor = browser_common::CursorIcon::Default;
        self.focused = None;
        self.pressed = None;
        self.selection = None;
        self.last_observer_key = None;
        self.selection_drag = false;
        self.scrollbar_drag = None;
        self.loading_history_state = Some(match &mode {
            LoadMode::Normal | LoadMode::Replace => "null".to_string(),
            LoadMode::Reload => self
                .history
                .get(self.history_index)
                .map(|entry| entry.state.clone())
                .unwrap_or_else(|| "null".to_string()),
            LoadMode::History { index, .. } => self
                .history
                .get(*index)
                .map(|entry| entry.state.clone())
                .unwrap_or_else(|| "null".to_string()),
            LoadMode::Restore => "null".to_string(),
        });
        self.pending_file_input = None;
        self.find_query.clear();
        self.find_case_sensitive = false;
        self.find_matches.clear();
        self.find_match_frames.clear();
        self.find_current = None;
        if had_find {
            events.push(EngineToUi::FindResults {
                tab_id: self.tab_id,
                current: 0,
                total: 0,
            });
        }

        let js_allowed = self.js_allowed_for_url(&final_url);
        self.js_enabled = js_allowed;
        self.js_disabled_for_load = false;

        let html = decode_html_bytes(&response.body, response.charset.as_deref());
        let parsed = parse_document_with_options(
            &html,
            &ParseOptions {
                scripting_enabled: js_allowed,
                ..ParseOptions::default()
            },
        );
        self.dom = parsed.dom;
        self.resolve_base_url();
        self.import_map = ImportMap::parse(&self.dom, &self.base_url);
        forms::ensure_form_states(&mut self.dom);

        let mut parsed_title = extract_title(&self.dom);

        // Cosmetic blocker CSS + author stylesheets.
        let media = self.media_context();
        if self.cfg.config.blocker.enabled && self.cfg.config.blocker.cosmetic_filtering {
            let host = final_url.host_str().unwrap_or("");
            if !host.is_empty() && !self.net.is_host_allowlisted(host) {
                self.blocker_css = self.net.cosmetic_css_for(host);
            }
        }
        self.load_document_stylesheets(&final_url, &token, &media);
        self.load_document_web_fonts(&final_url, &token);

        // JavaScript runtime + inline/external scripts.
        if js_allowed && !self.js_disabled_for_load {
            let limits = JsLimits {
                max_heap_bytes: crate::config::mib(self.cfg.config.javascript.max_heap_mb),
                max_execution_ms: self.cfg.config.javascript.max_execution_ms,
                max_call_stack_depth: MAX_JS_DEPTH,
                user_agent: self.cfg.user_agent.clone(),
            };
            match browser_js::create_engine(limits) {
                Ok(engine) => {
                    self.js = Some(engine);
                    self.timer_origin = Some(unix_now_ms());
                }
                Err(error) => {
                    tracing::warn!(%error, "failed to create JavaScript engine; running without JS");
                    self.disable_js_for_load();
                }
            }
        }
        // Classic scripts run while parsing/loading before initial layout.
        // Module and `defer` scripts are held until after the first layout so
        // they can observe real geometry (`getBoundingClientRect`, etc.).
        let (mut js_events, deferred_scripts) =
            self.run_classic_document_scripts(&final_url, &token);
        js_events.extend(self.load_dynamic_images(&final_url, Some(&token)));
        if let Some(script_title) = self.pending_js_title.take() {
            parsed_title = script_title;
        }
        let mut script_navs = std::mem::take(&mut self.pending_js_nav);
        self.pending_js_nav.clear();
        self.pending_js_title = None;

        forms::ensure_form_states(&mut self.dom);

        // Resolve styles before subresources so inline SVG and CSS
        // background images see the script-updated DOM and computed styles.
        self.rebuild_styles();

        // Subresources: images, CSS backgrounds and favicon.
        self.load_document_images(&final_url, &token);
        self.load_background_images(&final_url, &token);
        self.media_sync_elements();
        let favicon = self.load_favicon(&final_url, &token);

        // Initial layout and paint.
        self.rebuild_layout();
        if let Some((index, scroll)) = preserved_history
            && let Some(entry) = self.history.get_mut(index)
        {
            entry.scroll_x = scroll.x;
            entry.scroll_y = scroll.y;
        }
        self.display_list_valid = false;

        // Apply classic-script scroll requests against the initial layout so
        // deferred/module scripts observe the requested scroll offset.
        self.apply_pending_js_scroll();

        // Document lifecycle: readyState loading -> interactive-ready
        // (deferred/module scripts) -> interactive (DOMContentLoaded) ->
        // complete (load at window).
        if self.js.is_some() && self.js_enabled && !self.js_disabled_for_load {
            let ready = self.with_js_host(|js, host| {
                js.dispatch_lifecycle(LifecyclePhase::InteractiveReady, host)
            });
            if let Some(Err(error)) = ready {
                self.note_js_error_with_context(error, "lifecycle interactive-ready");
            }
            if !deferred_scripts.is_empty() {
                js_events.extend(self.run_deferred_document_scripts(
                    deferred_scripts,
                    &final_url,
                    &token,
                ));
                js_events.extend(self.load_dynamic_images(&final_url, Some(&token)));
                if let Some(script_title) = self.pending_js_title.take() {
                    parsed_title = script_title;
                }
                script_navs.extend(std::mem::take(&mut self.pending_js_nav));
                if self.dom.generation() != self.last_built_generation {
                    forms::ensure_form_states(&mut self.dom);
                    self.rebuild_styles();
                    self.rebuild_layout();
                    self.display_list_valid = false;
                }
                self.apply_pending_js_scroll();
            }
            let interactive = self
                .with_js_host(|js, host| js.dispatch_lifecycle(LifecyclePhase::Interactive, host));
            if let Some(Err(error)) = interactive {
                self.note_js_error_with_context(error, "lifecycle interactive");
            }
            js_events.extend(self.drain_dynamic_scripts(&final_url, Some(&token)));
            js_events.extend(self.load_dynamic_images(&final_url, Some(&token)));
            if self.js.is_some() && !self.js_disabled_for_load {
                let micro = self.with_js_host(|js, host| js.run_microtasks(host));
                if let Some(Err(error)) = micro {
                    self.note_js_error_with_context(error, "microtasks");
                }
            }
            if let Some(script_title) = self.pending_js_title.take() {
                parsed_title = script_title;
            }
            script_navs.extend(std::mem::take(&mut self.pending_js_nav));
            if self.dom.generation() != self.last_built_generation {
                forms::ensure_form_states(&mut self.dom);
                self.rebuild_styles();
                self.rebuild_layout();
                self.display_list_valid = false;
            }
            self.apply_pending_js_scroll();
            if self.js.is_some() && !self.js_disabled_for_load {
                let complete = self
                    .with_js_host(|js, host| js.dispatch_lifecycle(LifecyclePhase::Complete, host));
                if let Some(Err(error)) = complete {
                    self.note_js_error_with_context(error, "lifecycle complete");
                }
                js_events.extend(self.drain_dynamic_scripts(&final_url, Some(&token)));
                js_events.extend(self.load_dynamic_images(&final_url, Some(&token)));
                if self.js.is_some() && !self.js_disabled_for_load {
                    let micro = self.with_js_host(|js, host| js.run_microtasks(host));
                    if let Some(Err(error)) = micro {
                        self.note_js_error_with_context(error, "microtasks");
                    }
                }
                if let Some(script_title) = self.pending_js_title.take() {
                    parsed_title = script_title;
                }
                script_navs.extend(std::mem::take(&mut self.pending_js_nav));
            }
        }
        // Drain image/style work queued by lifecycle scripts even if the
        // runtime was paused or disabled during them.
        js_events.extend(self.load_dynamic_images(&final_url, Some(&token)));
        self.settle_js_observers(3);
        self.ensure_backgrounds_loaded(&final_url, Some(&token));
        if self.dom.generation() != self.last_built_generation {
            forms::ensure_form_states(&mut self.dom);
            self.rebuild_styles();
            self.rebuild_layout();
            self.display_list_valid = false;
        }
        self.apply_pending_js_scroll();

        let dom_title = extract_title(&self.dom);
        self.title = if dom_title.is_empty() && !parsed_title.is_empty() {
            parsed_title
        } else {
            dom_title
        };

        // Session history and scroll restoration.
        let fragment_scroll = self.fragment_scroll(&final_url);
        let is_reload = matches!(&mode, LoadMode::Reload);
        let is_history = matches!(&mode, LoadMode::History { .. });
        let loaded_frame_entries = self.frames.history_entries();
        let target_scroll = match &mode {
            LoadMode::Normal => {
                let document_id = self.allocate_document_id();
                let entry =
                    SessionHistoryEntry::new(final_url.clone(), self.title.clone(), 0.0, 0.0)
                        .with_document_id(document_id)
                        .with_frames(loaded_frame_entries.clone());
                if self.history.is_empty() {
                    self.history.push(entry);
                    self.history_index = 0;
                } else {
                    let keep = (self.history_index + 1).min(self.history.len());
                    self.history.truncate(keep);
                    self.history.push(entry);
                    self.history_index = self.history.len().saturating_sub(1);
                }
                fragment_scroll.unwrap_or(Point::ZERO)
            }
            LoadMode::Reload | LoadMode::Replace => {
                let document_id = self.allocate_document_id();
                if self.history.is_empty() {
                    let entry =
                        SessionHistoryEntry::new(final_url.clone(), self.title.clone(), 0.0, 0.0)
                            .with_document_id(document_id)
                            .with_frames(loaded_frame_entries.clone());
                    self.history.push(entry);
                    self.history_index = 0;
                } else if let Some(entry) = self.history.get_mut(self.history_index) {
                    entry.url = final_url.clone();
                    entry.title = self.title.clone();
                    entry.scroll_x = 0.0;
                    entry.scroll_y = 0.0;
                    entry.document_id = document_id;
                    entry.frames = loaded_frame_entries.clone();
                    if !is_reload {
                        entry.state = "null".to_string();
                    }
                }
                fragment_scroll.unwrap_or(Point::ZERO)
            }
            LoadMode::History { index, scroll } => {
                let bounded = (*index).min(self.history.len().saturating_sub(1));
                let needs_document_id = self
                    .history
                    .get(bounded)
                    .is_some_and(|entry| entry.document_id == 0);
                let fallback_document_id = if needs_document_id {
                    self.allocate_document_id()
                } else {
                    0
                };
                self.history_index = bounded;
                if let Some(entry) = self.history.get_mut(bounded) {
                    entry.url = final_url.clone();
                    entry.title = self.title.clone();
                    if entry.document_id == 0 {
                        entry.document_id = fallback_document_id;
                    }
                }
                *scroll
            }
            LoadMode::Restore => Point::ZERO,
        };
        self.loading_history_state = None;
        let old_scroll = self.scroll;
        if !self.js_scrolled_during_load {
            self.scroll = target_scroll;
        }
        self.clamp_scroll();
        if self.apply_pending_js_scroll() {
            self.clamp_scroll();
        }
        if self.scroll != old_scroll {
            self.queue_page_scroll_event(FrameId::ROOT);
        }
        if is_history {
            if !self.js_inner_scrolled_during_load {
                self.inner_scroll = crate::page::restore_inner_scroll(
                    &self.dom,
                    &mut self.layout,
                    &history_inner_scroll_to_restore,
                );
            }
            if !history_frames_to_restore.is_empty() {
                self.restore_frame_history(&history_frames_to_restore);
            }
            let entries = self.frames.history_entries();
            if let Some(entry) = self.history.get_mut(self.history_index) {
                entry.frames = entries;
            }
        }
        let mut pop_events = Vec::new();
        if is_history {
            let mut pop = DomEvent::new("popstate");
            pop.cancelable = false;
            pop.target = NodeId::ROOT;
            let (_, mut side) = self.dispatch_js_event(NodeId::ROOT, &pop);
            pop_events.append(&mut side);
            if pop_events
                .iter()
                .any(|event| matches!(event, EngineToUi::LoadStarted { .. }))
            {
                events.extend(pop_events);
                return events;
            }
            if self.dom.generation() != self.last_built_generation {
                forms::ensure_form_states(&mut self.dom);
                self.rebuild_styles();
                self.rebuild_layout();
            }
        }
        let mut frame_messages = self.deliver_pending_frame_messages();
        let mut frame_navs = self.process_pending_frame_navs();
        let root_navigated = frame_messages
            .iter()
            .chain(frame_navs.iter())
            .any(|event| matches!(event, EngineToUi::LoadStarted { .. }));
        events.append(&mut frame_messages);
        events.append(&mut frame_navs);
        self.process_pending_frame_focus();
        if root_navigated {
            events.extend(std::mem::take(&mut self.pending_events));
            return events;
        }
        if self.dom.generation() != self.last_built_generation {
            forms::ensure_form_states(&mut self.dom);
            self.rebuild_styles();
            self.rebuild_layout();
        }
        self.rebuild_display_list();

        let frame = self.paint_frame_on_load();
        self.loading = false;
        self.set_cancellation(None);
        self.last_built_generation = self.dom.generation();
        self.record_visit(&final_url, &self.title);

        events.push(EngineToUi::TitleChanged {
            tab_id: self.tab_id,
            title: self.title.clone(),
        });
        if let Some((rgba, width, height)) = favicon {
            events.push(EngineToUi::FaviconChanged {
                tab_id: self.tab_id,
                rgba,
                width,
                height,
            });
        }
        self.blocked_event_if_changed(&mut events);
        events.push(EngineToUi::LoadProgress {
            tab_id: self.tab_id,
            progress: 1.0,
        });
        events.push(EngineToUi::LoadFinished {
            tab_id: self.tab_id,
            final_url: final_url.clone(),
            security,
            same_document: false,
        });
        if !matches!(mode, LoadMode::Restore) {
            events.push(self.history_event());
        }
        events.push(self.memory_event());
        if let Some(frame) = frame {
            events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
        }
        events.extend(js_events);
        events.extend(pop_events);
        self.flush_scroll_events(&mut events);

        if !script_navs.is_empty() {
            let mut extra = self.process_nav_requests(script_navs);
            events.append(&mut extra);
        }
        events.extend(std::mem::take(&mut self.pending_events));
        let media_dispatched = self.flush_media(&mut events);
        if media_dispatched {
            let _ = self.process_js_side_effects(&mut events);
            let _ = self.flush_media(&mut events);
        }
        events
    }

    fn resolve_base_url(&mut self) {
        for node in self.dom.descendants(NodeId::ROOT) {
            if self
                .dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("base"))
                && let Some(href) = self.dom.get_attribute(node, "href")
            {
                let href = href.trim();
                if !href.is_empty()
                    && let Ok(base) = self.base_url.join(href)
                {
                    self.base_url = base;
                    self.has_base_element = true;
                    break;
                }
            }
        }
    }

    fn load_document_stylesheets(
        &mut self,
        doc_url: &Url,
        token: &CancellationToken,
        media: &MediaContext,
    ) {
        load_document_stylesheets_into(StylesheetLoadInput {
            net: &self.net,
            dom: &self.dom,
            base_url: &self.base_url,
            csp: self.csp.as_ref(),
            doc_url,
            token,
            media,
            external_css: &mut self.external_css,
            document_font_faces: &mut self.document_font_faces,
            blocked_count: &mut self.blocked_count,
        });
    }

    /// Fetch, decode and register `@font-face` sources for the current
    /// document before scripts or layout measure text.
    fn load_document_web_fonts(&mut self, doc_url: &Url, token: &CancellationToken) {
        let faces = std::mem::take(&mut self.document_font_faces);
        let budget = crate::config::mib(self.cfg.config.memory.web_font_cache_mb);
        load_document_web_fonts_into(WebFontLoadInput {
            load_web_fonts: self.cfg.config.general.load_web_fonts,
            budget_bytes: budget,
            net: &self.net,
            csp: self.csp.as_ref(),
            doc_url,
            token,
            rasterizer: &mut self.rasterizer,
            loaded_web_fonts: &mut self.loaded_web_fonts,
            web_font_bytes: &mut self.web_font_bytes,
            blocked_count: &mut self.blocked_count,
            faces,
        });
    }

    fn image_loader<'a>(
        &'a mut self,
        doc_url: &'a Url,
        token: Option<&'a CancellationToken>,
    ) -> DocumentImageLoader<'a> {
        DocumentImageLoader {
            dom: &self.dom,
            styles: &self.styles,
            sheets: self.cached_sheets.as_deref(),
            media: self.media_context(),
            base_url: &self.base_url,
            csp: self.csp.as_ref(),
            doc_url,
            token,
            net: &self.net,
            rasterizer: &mut self.rasterizer,
            next_image_id: &mut self.next_image_id,
            blocked_count: &mut self.blocked_count,
            images: &mut self.images,
            url_images: &mut self.url_images,
            image_states: &mut self.image_states,
            failed_background_urls: &mut self.failed_background_urls,
            device_pixel_ratio: self.scale_factor,
        }
    }

    fn apply_canvas_commits(&mut self, commits: Vec<(NodeId, u32, u32, Vec<u8>)>) {
        if commits.is_empty() {
            return;
        }
        let mut layout_changed = false;
        for (node, width, height, pixels) in commits {
            if self.dom.node(node).is_none() || !self.tag_is_node(node, "canvas") {
                continue;
            }
            if width == 0 || height == 0 {
                if let Some((id, _)) = self.images.remove(&node) {
                    self.rasterizer.image_cache_mut().remove(id);
                    layout_changed = true;
                }
                continue;
            }
            let Some(expected) = (width as usize)
                .checked_mul(height as usize)
                .and_then(|count| count.checked_mul(4))
            else {
                continue;
            };
            if pixels.len() != expected
                || width > browser_gfx::MAX_IMAGE_DIMENSION
                || height > browser_gfx::MAX_IMAGE_DIMENSION
                || expected > browser_gfx::MAX_IMAGE_BYTES
            {
                continue;
            }
            let new_size = Size::new(width as f32, height as f32);
            let prev = self.images.get(&node).copied();
            let id = if let Some((id, _)) = prev {
                id
            } else {
                let id = browser_common::ImageId(self.next_image_id.max(1));
                self.next_image_id = id.0.wrapping_add(1).max(1);
                id
            };
            self.rasterizer.insert_image(
                id,
                browser_gfx::ImageData {
                    width,
                    height,
                    pixels,
                },
            );
            let same_size = prev.is_some_and(|(_, old)| {
                (old.width - new_size.width).abs() < 0.01
                    && (old.height - new_size.height).abs() < 0.01
            });
            self.images.insert(node, (id, new_size));
            if same_size {
                if let Some(rect) = self.layout.node_rect(node) {
                    let shift = self.layout.node_scroll_shift(node);
                    let shifted = browser_common::Rect::new(
                        rect.x - shift.x,
                        rect.y - shift.y,
                        rect.width,
                        rect.height,
                    );
                    self.scroll_tiles.invalidate_content_rect(
                        shifted,
                        self.zoom,
                        self.scale_factor,
                    );
                } else {
                    self.scroll_tiles.reset();
                }
            } else {
                layout_changed = true;
            }
        }
        if layout_changed {
            self.dom.bump_generation();
            self.display_list_valid = false;
        }
    }

    fn load_document_images(&mut self, doc_url: &Url, token: &CancellationToken) {
        let outcomes = self.image_loader(doc_url, Some(token)).load_images();
        for (node, loaded) in outcomes {
            if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
                break;
            }
            let mut event = DomEvent::new(if loaded { "load" } else { "error" });
            event.bubbles = false;
            event.cancelable = false;
            event.target = node;
            let _ = self.dispatch_js_event_queued(node, &event);
        }
    }

    /// Fetch and decode unique CSS `background-image` / `mask-image` URL
    /// resources referenced by the current computed style tree.
    fn load_background_images(&mut self, doc_url: &Url, token: &CancellationToken) {
        self.image_loader(doc_url, Some(token)).load_backgrounds();
    }

    /// Scan computed styles, stylesheets and inline style attributes for new
    /// background/mask URLs after DOM or stylesheet mutations.
    fn ensure_backgrounds_loaded(&mut self, doc_url: &Url, token: Option<&CancellationToken>) {
        if self.dom.generation() == self.last_built_generation {
            return;
        }
        if self.image_loader(doc_url, token).load_backgrounds() {
            self.dom.bump_generation();
        }
    }

    pub(crate) fn load_dynamic_images(
        &mut self,
        doc_url: &Url,
        token: Option<&CancellationToken>,
    ) -> Vec<EngineToUi> {
        self.load_dynamic_stylesheets(doc_url, token);
        self.ensure_backgrounds_loaded(doc_url, token);
        let mut seen = rustc_hash::FxHashSet::default();
        let mut budget = 200u32;
        let mut svg_styles_refreshed = false;
        loop {
            if self.pending_dynamic_images.is_empty() || budget == 0 {
                break;
            }
            let queued = std::mem::take(&mut self.pending_dynamic_images);
            for node in queued {
                if budget == 0 {
                    break;
                }
                if self.dom.node(node).is_none() {
                    continue;
                }
                if self.tag_is_node(node, "video") {
                    // Poster images load silently through the image pipeline
                    // (no `load`/`error` event on the media element itself).
                    budget -= 1;
                    let connected = self.is_node_connected(node);
                    let outcome = {
                        let mut loader = self.image_loader(doc_url, token);
                        loader.load_image_element(node)
                    };
                    match outcome {
                        ImageLoadOutcome::Loaded | ImageLoadOutcome::Failed => {
                            if connected {
                                self.dom.bump_generation();
                            }
                        }
                        ImageLoadOutcome::NoSource => {
                            if connected {
                                self.image_loader(doc_url, token).clear_image_element(node);
                                self.dom.bump_generation();
                            }
                        }
                        ImageLoadOutcome::AlreadyAttempted => {}
                    }
                    continue;
                }
                if self.tag_is_node(node, "img") {
                    // Detached `new Image()` preloaders load and fire
                    // load/error just like connected images; sites commonly
                    // wait for that event before assigning the visible src.
                    // Images are fetched/decoded without JS, so this must run
                    // even after the heap guard paused the runtime.
                    budget -= 1;
                    let connected = self.is_node_connected(node);
                    let outcome = {
                        let mut loader = self.image_loader(doc_url, token);
                        loader.load_image_element(node)
                    };
                    match outcome {
                        ImageLoadOutcome::Loaded | ImageLoadOutcome::Failed => {
                            if connected {
                                // Intrinsic size/paint may have changed; mark
                                // layout dirty so the next paint includes it.
                                self.dom.bump_generation();
                            }
                            let loaded = outcome == ImageLoadOutcome::Loaded;
                            let mut event = DomEvent::new(if loaded { "load" } else { "error" });
                            event.bubbles = false;
                            event.cancelable = false;
                            event.target = node;
                            let _ = self.dispatch_js_event_queued(node, &event);
                        }
                        ImageLoadOutcome::NoSource => {
                            if connected {
                                self.image_loader(doc_url, token).clear_image_element(node);
                                self.dom.bump_generation();
                            } else {
                                self.image_loader(doc_url, token).clear_image_element(node);
                            }
                        }
                        ImageLoadOutcome::AlreadyAttempted => {}
                    }
                    continue;
                }
                if !seen.insert(node) || !self.is_node_connected(node) {
                    continue;
                }
                budget -= 1;
                if self.tag_is_node(node, "canvas") {
                    let changed = self
                        .image_loader(doc_url, token)
                        .ensure_canvas_image(node, false);
                    if changed {
                        self.dom.bump_generation();
                    }
                    continue;
                }
                if self.tag_is_node(node, "svg") {
                    if self.image_loader(doc_url, token).has_svg_ancestor(node) {
                        continue;
                    }
                    if !svg_styles_refreshed {
                        self.rebuild_styles();
                        svg_styles_refreshed = true;
                    }
                    if !self.images.contains_key(&node)
                        && self
                            .image_loader(doc_url, token)
                            .load_inline_svg_element(node)
                            .is_some()
                    {
                        self.dom.bump_generation();
                    }
                    continue;
                }
            }
        }
        self.load_dynamic_stylesheets(doc_url, token);
        self.ensure_backgrounds_loaded(doc_url, token);
        Vec::new()
    }

    fn load_dynamic_stylesheets(&mut self, doc_url: &Url, token: Option<&CancellationToken>) {
        let mut budget = 32u32;
        while !self.pending_dynamic_stylesheets.is_empty() && budget > 0 {
            let queued = std::mem::take(&mut self.pending_dynamic_stylesheets);
            for node in queued {
                if budget == 0 {
                    break;
                }
                if self.dom.node(node).is_none() || !self.is_node_connected(node) {
                    continue;
                }
                if !self.tag_is_node(node, "link") {
                    continue;
                }
                let rel = self.dom.get_attribute(node, "rel").unwrap_or("");
                if !rel
                    .split_whitespace()
                    .any(|part| part.eq_ignore_ascii_case("stylesheet"))
                {
                    continue;
                }
                let Some(href) = self.dom.get_attribute(node, "href") else {
                    continue;
                };
                if href.trim().is_empty() {
                    continue;
                }
                let Some(abs) = resolve_url(&self.base_url, href) else {
                    continue;
                };
                let abs_str = abs.to_string();
                if self
                    .handled_dynamic_stylesheets
                    .get(&node)
                    .is_some_and(|previous| previous == &abs_str)
                {
                    continue;
                }
                budget -= 1;
                self.handled_dynamic_stylesheets
                    .insert(node, abs_str.clone());
                let mut loaded = false;
                let csp_blocked = self
                    .csp
                    .as_ref()
                    .is_some_and(|csp| !csp.allows(ResourceType::Stylesheet, &abs, doc_url));
                if csp_blocked {
                    tracing::warn!(url = %abs, "dynamic stylesheet blocked by CSP");
                } else {
                    let mut request = FetchRequest::document(abs.clone())
                        .with_resource_type(ResourceType::Stylesheet)
                        .with_source_url(doc_url.clone());
                    if let Some(token) = token {
                        request = request.with_cancellation(token.clone());
                    }
                    match self.net.fetch_blocking(request) {
                        Ok(response) if (200..300).contains(&response.status) => {
                            let css =
                                decode_text_bytes(&response.body, response.charset.as_deref());
                            if !css.trim().is_empty() {
                                self.external_css.push((css, Origin::Author, Some(abs_str)));
                                self.cached_stylesheet_generation = None;
                                self.dom.bump_stylesheet_generation();
                                // Restyle/repaint on the next tick even if the
                                // stylesheet loaded after the DOM mutation was
                                // already built (for example after a JS pause).
                                self.dom.bump_generation();
                                self.display_list_valid = false;
                            }
                            loaded = true;
                        }
                        Ok(_) => {}
                        Err(NetError::Blocked { .. }) => {
                            self.blocked_count = self.blocked_count.saturating_add(1);
                        }
                        Err(error) => {
                            tracing::debug!(url = %abs, %error, "dynamic stylesheet fetch failed");
                        }
                    }
                }
                let mut event = DomEvent::new(if loaded { "load" } else { "error" });
                event.bubbles = false;
                event.cancelable = false;
                event.target = node;
                let _ = self.dispatch_js_event_queued(node, &event);
            }
        }
    }

    fn load_favicon(
        &mut self,
        doc_url: &Url,
        token: &CancellationToken,
    ) -> Option<(Vec<u8>, u32, u32)> {
        let candidates: Vec<NodeId> = self
            .dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom
                    .tag_name(*node)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case("link"))
            })
            .collect();
        for node in candidates {
            if token.is_cancelled() {
                return None;
            }
            let rel = self
                .dom
                .get_attribute(node, "rel")
                .unwrap_or("")
                .to_string();
            if !rel
                .split_whitespace()
                .any(|token| token.eq_ignore_ascii_case("icon"))
            {
                continue;
            }
            let Some(href) = self
                .dom
                .get_attribute(node, "href")
                .map(str::trim)
                .filter(|href| !href.is_empty())
                .map(str::to_string)
            else {
                continue;
            };
            let Some(abs) = resolve_url(&self.base_url, &href) else {
                continue;
            };
            if let Some(csp) = &self.csp
                && !csp.allows(ResourceType::Image, &abs, doc_url)
            {
                continue;
            }
            let request = FetchRequest::document(abs.clone())
                .with_resource_type(ResourceType::Image)
                .with_source_url(doc_url.clone())
                .with_cancellation(token.clone());
            match self.net.fetch_blocking(request) {
                Ok(response) => {
                    let mime = response.mime().to_ascii_lowercase();
                    let is_svg =
                        mime.contains("svg") || abs.path().to_ascii_lowercase().ends_with(".svg");
                    let decoded = if is_svg {
                        browser_gfx::decode_svg(&response.body, Some(512), Some(512))
                    } else {
                        browser_gfx::decode_image(&response.body)
                    };
                    if let Ok(image) = decoded {
                        return Some((image.pixels, image.width, image.height));
                    }
                }
                Err(NetError::Blocked { .. }) => {
                    self.blocked_count = self.blocked_count.saturating_add(1);
                }
                Err(_) => {}
            }
            break;
        }
        None
    }

    // ------------------------------------------------------------------
    // Fragment navigation
    // ------------------------------------------------------------------

    /// Same-document `#fragment` navigation: update URL/history and scroll to
    /// the anchor without reloading the document.
    pub(crate) fn navigate_fragment(&mut self, url: Url) -> Vec<EngineToUi> {
        if let Some(old) = self.take_cancellation() {
            old.cancel();
        }
        self.loading = false;
        self.pending_file_input = None;
        self.loading_history_state = None;
        let mut events = Vec::new();
        self.clear_selection_without_repaint(&mut events);
        self.url = url.clone();
        if !self.has_base_element {
            self.base_url = url.clone();
        }
        let old_scroll = self.scroll;
        let target = self.fragment_scroll(&url);
        if let Some(target) = target {
            let max = self.max_scroll();
            self.scroll = Point::new(target.x.clamp(0.0, max.x), target.y.clamp(0.0, max.y));
        }
        if self.scroll != old_scroll {
            self.queue_page_scroll_event(FrameId::ROOT);
        }
        let document_id = self
            .history
            .get(self.history_index)
            .map(|entry| entry.document_id)
            .unwrap_or(0);
        let document_id = if document_id == 0 {
            self.allocate_document_id()
        } else {
            document_id
        };
        let entry = SessionHistoryEntry::new(
            url.clone(),
            self.title.clone(),
            self.scroll.x,
            self.scroll.y,
        )
        .with_document_id(document_id)
        .with_frames(self.frames.history_entries())
        .with_inner_scroll(crate::page::inner_scroll_entries(&self.inner_scroll));
        if self.history.is_empty() {
            self.history.push(entry);
            self.history_index = 0;
        } else {
            let keep = (self.history_index + 1).min(self.history.len());
            self.history.truncate(keep);
            self.history.push(entry);
            self.history_index = self.history.len().saturating_sub(1);
        }
        self.rebuild_display_list();
        let frame = self.paint_frame_on_load();
        self.last_built_generation = self.dom.generation();
        events.push(self.history_event());
        if let Some(find) = self.find_results_event() {
            events.push(find);
        }
        events.push(EngineToUi::LoadFinished {
            tab_id: self.tab_id,
            final_url: url,
            security: self.security,
            same_document: true,
        });
        events.push(self.memory_event());
        if let Some(frame) = frame {
            events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
        }
        events
    }

    /// Scroll offset for the fragment of `url`, when it names an anchor.
    fn fragment_scroll(&self, url: &Url) -> Option<Point> {
        let fragment = url.fragment()?;
        if fragment.is_empty() {
            return Some(Point::ZERO);
        }
        self.anchor_scroll(fragment)
    }

    fn anchor_scroll(&self, fragment: &str) -> Option<Point> {
        let decoded = percent_decode(fragment);
        let node = self
            .dom
            .get_element_by_id(fragment)
            .or_else(|| self.dom.get_element_by_id(&decoded))
            .or_else(|| {
                self.dom.descendants(NodeId::ROOT).into_iter().find(|node| {
                    self.dom
                        .tag_name(*node)
                        .is_some_and(|tag| tag.eq_ignore_ascii_case("a"))
                        && self
                            .dom
                            .get_attribute(*node, "name")
                            .is_some_and(|name| name == fragment || name == decoded)
                })
            })?;
        let rect = self.layout.node_rect(node)?;
        let header = self.layout.sticky_top_extent();
        Some(Point::new(0.0, (rect.y - header).max(0.0)))
    }

    // ------------------------------------------------------------------
    // Internal error / crash pages
    // ------------------------------------------------------------------

    pub(crate) fn show_error_page(
        &mut self,
        title: &str,
        message: &str,
        url: &Url,
        error: LoadError,
        mode: &LoadMode,
        events: &mut Vec<EngineToUi>,
    ) {
        self.js = None;
        self.js_enabled = false;
        self.js_disabled_for_load = false;
        self.handled_scripts.clear();
        self.pending_dynamic_scripts.clear();
        self.pending_dynamic_images.clear();
        self.pending_dynamic_stylesheets.clear();
        self.handled_dynamic_stylesheets.clear();
        self.js_timeout_count = 0;
        self.current_script = None;
        self.loading = false;
        self.set_cancellation(None);
        self.pending_file_input = None;
        self.url = url.clone();
        self.base_url = url.clone();
        self.has_base_element = false;
        self.security = SecurityState::Internal;
        self.csp = None;
        self.external_css.clear();
        self.adopted_stylesheets.clear();
        self.document_font_faces.clear();
        self.blocker_css.clear();
        self.images.clear();
        self.url_images.clear();
        self.image_states.clear();
        self.media_reset_document();
        self.clear_streams();
        self.failed_background_urls.clear();
        self.next_image_id = 1;
        self.title = title.to_string();
        self.favicon_png = None;
        self.frames.clear();
        self.focused_frame = FrameId::ROOT;
        self.hover_frame = FrameId::ROOT;
        self.selection_frame = FrameId::ROOT;
        self.pointer_target = None;
        self.pressed_target = None;
        self.pending_file_input_frame = FrameId::ROOT;
        self.user_activated = false;
        self.scroll = Point::ZERO;
        self.inner_scroll.clear();
        self.pending_inner_scroll_events.clear();
        self.pending_page_scroll_events.clear();
        self.hover_chain.clear();
        self.hover_url = None;
        self.cursor = browser_common::CursorIcon::Default;
        self.focused = None;
        self.pressed = None;
        self.selection = None;
        self.last_observer_key = None;
        self.selection_drag = false;
        self.scrollbar_drag = None;
        self.loading_history_state = None;
        let had_find = !self.find_query.is_empty();
        self.find_query.clear();
        self.find_case_sensitive = false;
        self.find_matches.clear();
        self.find_match_frames.clear();
        self.find_current = None;

        match mode {
            LoadMode::Normal => {
                let document_id = self.allocate_document_id();
                let entry = SessionHistoryEntry::new(url.clone(), self.title.clone(), 0.0, 0.0)
                    .with_document_id(document_id);
                if self.history.is_empty() {
                    self.history.push(entry);
                    self.history_index = 0;
                } else {
                    let keep = (self.history_index + 1).min(self.history.len());
                    self.history.truncate(keep);
                    self.history.push(entry);
                    self.history_index = self.history.len().saturating_sub(1);
                }
            }
            LoadMode::Reload | LoadMode::Replace => {
                let document_id = self.allocate_document_id();
                let is_reload = matches!(mode, LoadMode::Reload);
                if self.history.is_empty() {
                    let entry = SessionHistoryEntry::new(url.clone(), self.title.clone(), 0.0, 0.0)
                        .with_document_id(document_id);
                    self.history.push(entry);
                    self.history_index = 0;
                } else if let Some(entry) = self.history.get_mut(self.history_index) {
                    entry.url = url.clone();
                    entry.title = self.title.clone();
                    entry.scroll_x = 0.0;
                    entry.scroll_y = 0.0;
                    entry.document_id = document_id;
                    if !is_reload {
                        entry.state = "null".to_string();
                    }
                }
            }
            LoadMode::History { index, .. } => {
                if self.history.is_empty() {
                    let document_id = self.allocate_document_id();
                    let entry = SessionHistoryEntry::new(url.clone(), self.title.clone(), 0.0, 0.0)
                        .with_document_id(document_id);
                    self.history.push(entry);
                    self.history_index = 0;
                } else {
                    let bounded = (*index).min(self.history.len() - 1);
                    let needs_id = self
                        .history
                        .get(bounded)
                        .is_some_and(|entry| entry.document_id == 0);
                    let fallback = if needs_id {
                        self.allocate_document_id()
                    } else {
                        0
                    };
                    self.history_index = bounded;
                    if let Some(entry) = self.history.get_mut(bounded) {
                        entry.url = url.clone();
                        entry.title = self.title.clone();
                        entry.scroll_x = 0.0;
                        entry.scroll_y = 0.0;
                        if entry.document_id == 0 {
                            entry.document_id = fallback;
                        }
                    }
                }
            }
            LoadMode::Restore => {}
        }

        let html = error_html(title, message, url);
        let parsed = parse_document_with_options(&html, &ParseOptions::default());
        self.dom = parsed.dom;
        forms::ensure_form_states(&mut self.dom);
        self.rebuild_styles();
        self.rebuild_layout();
        self.rebuild_display_list();
        let frame = self.paint_frame_on_load();
        self.last_built_generation = self.dom.generation();

        events.push(EngineToUi::TitleChanged {
            tab_id: self.tab_id,
            title: self.title.clone(),
        });
        if had_find {
            events.push(EngineToUi::FindResults {
                tab_id: self.tab_id,
                current: 0,
                total: 0,
            });
        }
        events.push(self.history_event());
        self.blocked_event_if_changed(events);
        events.push(EngineToUi::LoadFailed {
            tab_id: self.tab_id,
            url: url.clone(),
            error,
            security: self.security,
        });
        events.push(self.memory_event());
        if let Some(frame) = frame {
            events.push(EngineToUi::FrameReady {
                tab_id: self.tab_id,
                frame,
            });
        }
    }

    /// Render the tab crash fallback page after a caught panic in the worker.
    pub(crate) fn crash_page(&mut self, url: &Url, message: &str) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        self.show_error_page(
            "Tab crashed",
            message,
            url,
            LoadError::Other("tab crashed".to_string()),
            &LoadMode::Reload,
            &mut events,
        );
        events
    }

    // ------------------------------------------------------------------
    // JavaScript integration
    // ------------------------------------------------------------------

    pub(crate) fn with_js_host<R>(
        &mut self,
        f: impl FnOnce(&mut dyn JsEngine, &mut JsHost<'_>) -> R,
    ) -> Option<R> {
        let key = local_storage_key(&self.url);
        let history_state = self.history_state_json();
        let local_origin = crate::frames::FrameOrigin::from_url(&self.url);
        let local_url = self.url.to_string();
        let local_title = self.title.clone();
        let layout_valid = self.dom.generation() == self.last_built_generation;
        let generation_before = self.dom.generation();
        let js = self.js.as_mut()?;
        let storage_map = self.local_storage.entry(key).or_default();
        let mut host = JsHost {
            dom: &mut self.dom,
            net: self.net.clone(),
            current_url: self.url.clone(),
            nav_requests: Vec::new(),
            title: None,
            active: self.focused,
            local_storage: storage_map,
            import_map: &self.import_map,
            layout: &self.layout,
            styles: &self.styles,
            image_states: &mut self.image_states,
            media: Some(crate::media::MediaHostRefs {
                states: &mut self.media_states,
                nodes: &mut self.media_nodes,
                next_id: &mut self.next_media_id,
                commands: &mut self.pending_media_commands,
                events: &mut self.pending_media_dom_events,
                capabilities: self.cfg.media_capabilities,
                mse: &mut self.mse,
            }),
            dynamic_media: Vec::new(),
            stream: Some(crate::stream::StreamHostRefs {
                streams: &mut self.streams,
                next_id: &mut self.next_stream_id,
                queue: &self.stream_queue,
            }),
            csp: self.csp.clone(),
            cancellation: self.cancellation.clone(),
            viewport: self.viewport,
            scale_factor: self.scale_factor,
            zoom: self.zoom,
            prefers_dark: self.cfg.prefers_dark,
            scroll: self.scroll,
            inner_scroll: &self.inner_scroll,
            pending_inner_scroll: FxHashMap::default(),
            layout_valid,
            scroll_requests: Vec::new(),
            dynamic_scripts: Vec::new(),
            dynamic_images: Vec::new(),
            dynamic_stylesheets: Vec::new(),
            canvas_commits: Vec::new(),
            history_length: self.history.len(),
            history_state,
            adopted_stylesheets: &mut self.adopted_stylesheets,
            base_url: self.base_url.to_string(),
            current_script: self.current_script,
            selection: &mut self.selection,
            frame_id: FrameId::ROOT,
            opaque_origin: false,
            security: self.security,
            world: Some(crate::js_host::HostWorld {
                root: None,
                frames: &mut self.frames,
                local_frame: FrameId::ROOT,
                local_parent: None,
                local_owner: None,
                local_origin,
                local_url,
                local_name: String::new(),
                local_title,
                local_sandbox: None,
                local_children: None,
                local_child_order: None,
                messages: Vec::new(),
                remote_navs: Vec::new(),
                focus_requests: Vec::new(),
                dirty_root: false,
                dirty_frames: Vec::new(),
                inner_scroll_events: Vec::new(),
                scroll_into_view_requests: Vec::new(),
            }),
        };
        let result = f(js.as_mut(), &mut host);
        let world = host.world.take();
        let active = host.active;
        let generation_after = host.dom.generation();
        let navs = std::mem::take(&mut host.nav_requests);
        let title = host.title.take();
        let dynamic_scripts = std::mem::take(&mut host.dynamic_scripts);
        let dynamic_images = std::mem::take(&mut host.dynamic_images);
        let dynamic_stylesheets = std::mem::take(&mut host.dynamic_stylesheets);
        let dynamic_media = std::mem::take(&mut host.dynamic_media);
        let scroll_requests = std::mem::take(&mut host.scroll_requests);
        let canvas_commits = std::mem::take(&mut host.canvas_commits);
        drop(host);
        if active != self.focused {
            let only_focus = layout_valid && generation_after == generation_before.wrapping_add(1);
            self.focused = active;
            self.pending_focus_generation = only_focus.then_some(generation_after);
        }
        let world_side = world.map(|mut world| {
            let messages = std::mem::take(&mut world.messages);
            let remote_navs = std::mem::take(&mut world.remote_navs);
            let focus_requests = std::mem::take(&mut world.focus_requests);
            let dirty_root = world.dirty_root;
            let dirty_frames = std::mem::take(&mut world.dirty_frames);
            let inner_scroll_events = std::mem::take(&mut world.inner_scroll_events);
            let scroll_into_view_requests = std::mem::take(&mut world.scroll_into_view_requests);
            (
                messages,
                remote_navs,
                focus_requests,
                dirty_root,
                dirty_frames,
                inner_scroll_events,
                scroll_into_view_requests,
            )
        });
        if let Some((
            messages,
            remote_navs,
            focus_requests,
            dirty_root,
            dirty_frames,
            inner_scroll_events,
            scroll_into_view_requests,
        )) = world_side
        {
            self.pending_frame_messages.extend(messages);
            self.pending_frame_navs.extend(remote_navs);
            self.pending_frame_focus.extend(focus_requests);
            let mut scroll_root_nodes: Vec<NodeId> = Vec::new();
            let mut scroll_child_frames: Vec<FrameId> = Vec::new();
            for (frame, node) in inner_scroll_events {
                if frame == FrameId::ROOT {
                    scroll_root_nodes.push(node);
                } else if !scroll_child_frames.contains(&frame) {
                    scroll_child_frames.push(frame);
                }
                self.queue_inner_scroll_event(frame, node);
            }
            let mut full_invalid = false;
            if !dirty_frames.is_empty() {
                for frame in dirty_frames {
                    self.relayout_child_frame(frame);
                }
                // Signal a composition pass to the caller without resetting
                // the root display list/tiles; the root partial mutation path
                // invalidates only the mapped child viewport(s).
                self.dom.bump_generation();
            }
            if dirty_root {
                self.display_list_valid = false;
                self.invalidate_frame_composition();
                full_invalid = true;
            }
            if !scroll_child_frames.is_empty() {
                let mut tree = std::mem::take(&mut self.frames);
                for &frame in &scroll_child_frames {
                    if let Some(doc) = tree.get_mut(frame) {
                        doc.display_list_valid = false;
                    }
                }
                self.frames = tree;
            }
            if !scroll_root_nodes.is_empty() || !scroll_child_frames.is_empty() {
                if !full_invalid
                    && self.display_list_valid
                    && self.dom.generation() == self.last_built_generation
                {
                    self.rebuild_display_list_for_scroll_changes(
                        &scroll_root_nodes,
                        &scroll_child_frames,
                        false,
                    );
                } else if !full_invalid {
                    self.display_list_valid = false;
                }
            }
            for (frame, node, block, inline) in scroll_into_view_requests {
                self.scroll_into_view_node(frame, node, block, inline);
            }
        }
        self.apply_canvas_commits(canvas_commits);
        self.pending_js_nav.extend(navs);
        if title.is_some() {
            self.pending_js_title = title;
        }
        self.pending_dynamic_scripts.extend(dynamic_scripts);
        self.pending_dynamic_images.extend(dynamic_images);
        self.pending_dynamic_stylesheets.extend(dynamic_stylesheets);
        self.pending_dynamic_media.extend(dynamic_media);
        self.pending_js_scroll.extend(scroll_requests);
        Some(result)
    }

    pub(crate) fn note_js_error(&mut self, error: JsError) {
        self.note_js_error_with_context(error, "js");
    }

    pub(crate) fn note_js_error_with_context(&mut self, error: JsError, context: &str) {
        tracing::warn!(%error, context, "JavaScript error");
        match error {
            JsError::Timeout => {
                self.js_timeout_count = self.js_timeout_count.saturating_add(1);
                if self.js_timeout_count >= MAX_JS_TIMEOUTS_PER_LOAD {
                    tracing::warn!(
                        "disabling JavaScript for this load after {} timeouts",
                        self.js_timeout_count
                    );
                    self.disable_js_for_load();
                }
            }
            JsError::OutOfMemory => {
                self.disable_js_for_load();
            }
            _ => {}
        }
    }

    fn is_node_connected(&self, node: NodeId) -> bool {
        self.dom.is_connected(node)
    }

    fn tag_is_node(&self, node: NodeId, want: &str) -> bool {
        self.dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(want))
    }

    /// `Some(false)` for classic scripts, `Some(true)` for modules, `None`
    /// for unsupported script types / `nomodule` classic scripts.
    fn script_kind(&self, node: NodeId) -> Option<bool> {
        let script_type = self
            .dom
            .get_attribute(node, "type")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match script_type.as_str() {
            "module" => Some(true),
            ""
            | "text/javascript"
            | "application/javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "application/x-javascript"
            | "text/js" => {
                if self.dom.has_attribute(node, "nomodule") {
                    None
                } else {
                    Some(false)
                }
            }
            _ => None,
        }
    }

    fn load_script_source(
        &mut self,
        node: NodeId,
        final_url: &Url,
        token: Option<&CancellationToken>,
        inline_index: usize,
    ) -> Result<(String, String), ()> {
        let src = self
            .dom
            .get_attribute(node, "src")
            .map(str::trim)
            .filter(|src| !src.is_empty())
            .map(str::to_string);
        let nonce = self.dom.get_attribute(node, "nonce").map(str::to_string);
        if let Some(src) = src {
            let abs = resolve_url(&self.base_url, &src).ok_or(())?;
            if let Some(csp) = &self.csp
                && !csp.allows_script(&abs, final_url, nonce.as_deref())
            {
                tracing::warn!(url = %abs, "script blocked by CSP");
                return Err(());
            }
            let mut request = FetchRequest::document(abs.clone())
                .with_resource_type(ResourceType::Script)
                .with_source_url(final_url.clone());
            if let Some(token) = token {
                request = request.with_cancellation(token.clone());
            }
            match self.net.fetch_blocking(request) {
                Ok(response) if (200..300).contains(&response.status) => Ok((
                    decode_text_bytes(&response.body, response.charset.as_deref()),
                    abs.to_string(),
                )),
                Ok(_) => Err(()),
                Err(NetError::Blocked { .. }) => {
                    self.blocked_count = self.blocked_count.saturating_add(1);
                    Err(())
                }
                Err(_) => Err(()),
            }
        } else {
            let text = self.dom.text_content(node);
            if let Some(csp) = &self.csp
                && !csp.allows_inline_script_with(nonce.as_deref(), &text)
            {
                tracing::warn!(
                    inline = inline_index,
                    "inline script blocked by CSP (missing unsafe-inline/nonce/hash match)"
                );
                return Err(());
            }
            Ok((text, format!("{final_url}#inline-{inline_index}")))
        }
    }

    fn eval_script_source(
        &mut self,
        source: &str,
        filename: &str,
        is_module: bool,
        script_node: Option<NodeId>,
    ) -> Result<(), JsError> {
        self.current_script = if is_module { None } else { script_node };
        let result = match self.with_js_host(|js, host| {
            if is_module {
                js.eval_module(source, filename, host)
            } else {
                js.eval_script(source, filename, host)
            }
        }) {
            Some(result) => result,
            None => Ok(()),
        };
        self.current_script = None;
        result
    }

    fn execute_initial_script(
        &mut self,
        node: NodeId,
        final_url: &Url,
        token: &CancellationToken,
        inline_index: usize,
        is_module: bool,
    ) {
        if self.js_disabled_for_load || self.js.is_none() || token.is_cancelled() {
            return;
        }
        let Ok((source, filename)) =
            self.load_script_source(node, final_url, Some(token), inline_index)
        else {
            return;
        };
        let has_src = self
            .dom
            .get_attribute(node, "src")
            .is_some_and(|src| !src.trim().is_empty());
        if !has_src && source.trim().is_empty() {
            return;
        }
        let result = self.eval_script_source(&source, &filename, is_module, Some(node));
        if let Err(error) = result {
            self.note_js_error_with_context(error, &format!("script {filename}"));
        }
    }

    fn dispatch_script_event(&mut self, node: NodeId, event_type: &str) -> Vec<EngineToUi> {
        let mut event = DomEvent::new(event_type);
        event.bubbles = false;
        event.cancelable = false;
        event.target = node;
        // Side effects (title/navigation) queued by load/error handlers are
        // processed by the enclosing navigate/tick/dispatch turn so a script
        // event cannot recursively replace the document mid-drain.
        let _ = self.dispatch_js_event_queued(node, &event);
        Vec::new()
    }

    pub(crate) fn drain_dynamic_scripts(
        &mut self,
        final_url: &Url,
        token: Option<&CancellationToken>,
    ) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        let mut budget = 256u32;
        loop {
            if self.pending_dynamic_scripts.is_empty() {
                break;
            }
            let queued = std::mem::take(&mut self.pending_dynamic_scripts);
            for node in queued {
                if self.js_disabled_for_load || self.js.is_none() {
                    self.pending_dynamic_scripts.clear();
                    return events;
                }
                if token.is_some_and(CancellationToken::is_cancelled) {
                    self.pending_dynamic_scripts.clear();
                    return events;
                }
                if budget == 0 {
                    tracing::warn!("dynamic script execution budget exceeded");
                    self.pending_dynamic_scripts.clear();
                    break;
                }
                if !self.handled_scripts.insert(node) {
                    continue;
                }
                budget -= 1;
                if self.dom.node(node).is_none()
                    || !self.tag_is_node(node, "script")
                    || !self.is_node_connected(node)
                {
                    continue;
                }
                let Some(is_module) = self.script_kind(node) else {
                    continue;
                };
                let source = self.load_script_source(node, final_url, token, node.0 as usize);
                let (source, filename) = match source {
                    Ok(pair) => pair,
                    Err(()) => {
                        events.extend(self.dispatch_script_event(node, "error"));
                        continue;
                    }
                };
                if let Err(error) =
                    self.eval_script_source(&source, &filename, is_module, Some(node))
                {
                    self.note_js_error_with_context(error, &format!("dynamic script {filename}"));
                }
                events.extend(self.dispatch_script_event(node, "load"));
            }
        }
        events
    }

    fn drain_script_work(&mut self, final_url: &Url, token: &CancellationToken) -> Vec<EngineToUi> {
        let mut events = self.drain_dynamic_scripts(final_url, Some(token));
        if self.js.is_some() && !self.js_disabled_for_load {
            let micro = self.with_js_host(|js, host| js.run_microtasks(host));
            if let Some(Err(error)) = micro {
                self.note_js_error_with_context(error, "microtasks");
            }
            events.extend(self.drain_dynamic_scripts(final_url, Some(token)));
        }
        events
    }

    fn run_classic_document_scripts(
        &mut self,
        final_url: &Url,
        token: &CancellationToken,
    ) -> (Vec<EngineToUi>, Vec<(NodeId, bool, usize)>) {
        let mut events = Vec::new();
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return (events, Vec::new());
        }
        let script_nodes: Vec<NodeId> = self
            .dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| self.tag_is_node(*node, "script"))
            .collect();
        for node in &script_nodes {
            self.handled_scripts.insert(*node);
        }
        let mut deferred = Vec::new();
        for (index, node) in script_nodes.into_iter().enumerate() {
            if self.js_disabled_for_load || self.js.is_none() || token.is_cancelled() {
                break;
            }
            let Some(is_module) = self.script_kind(node) else {
                continue;
            };
            let is_deferred = is_module || self.dom.has_attribute(node, "defer");
            if is_deferred {
                deferred.push((node, is_module, index));
                continue;
            }
            self.execute_initial_script(node, final_url, token, index, is_module);
        }
        events.extend(self.drain_script_work(final_url, token));
        (events, deferred)
    }

    fn run_deferred_document_scripts(
        &mut self,
        deferred: Vec<(NodeId, bool, usize)>,
        final_url: &Url,
        token: &CancellationToken,
    ) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        for (node, is_module, index) in deferred {
            if self.js_disabled_for_load || self.js.is_none() || token.is_cancelled() {
                break;
            }
            self.execute_initial_script(node, final_url, token, index, is_module);
        }
        events.extend(self.drain_script_work(final_url, token));
        events
    }

    /// Apply side effects queued by the JS host (document.title, navigations
    /// and history changes). Returns `true` when a navigation/history action
    /// ran (new page events were appended).
    pub(crate) fn process_js_side_effects(&mut self, events: &mut Vec<EngineToUi>) -> bool {
        if let Some(title) = self.pending_js_title.take()
            && title != self.title
        {
            self.title = title.clone();
            events.push(EngineToUi::TitleChanged {
                tab_id: self.tab_id,
                title,
            });
            if !self.history.is_empty()
                && let Some(entry) = self.history.get_mut(self.history_index)
            {
                entry.title = self.title.clone();
            }
        }
        let navs = std::mem::take(&mut self.pending_js_nav);
        if !navs.is_empty() {
            // Only actions that replace or navigate the document interrupt
            // the current JS turn. Same-document history updates and new-tab
            // requests must let the settle/tick loop continue draining fetch
            // streams and other queued work.
            let has_document_nav = navs.iter().any(|request| {
                matches!(
                    request,
                    NavRequest::Navigate(_)
                        | NavRequest::Replace(_)
                        | NavRequest::Reload
                        | NavRequest::Back
                        | NavRequest::Forward
                        | NavRequest::FormSubmit { .. }
                )
            });
            if has_document_nav {
                // Navigation replaces the document, so queued scroll requests no
                // longer apply to the current page.
                self.pending_js_scroll.clear();
            }
            let mut produced = self.process_nav_requests(navs);
            events.append(&mut produced);
            if has_document_nav {
                return true;
            }
        }
        if self.apply_pending_js_scroll() {
            self.settle_js_observers(1);
            if self.visible && self.dom.generation() == self.last_built_generation {
                let frame = self.paint_scroll_frame();
                events.push(EngineToUi::FrameReady {
                    tab_id: self.tab_id,
                    frame,
                });
            }
        }
        self.flush_scroll_events(events);
        false
    }

    /// Dispatch queued `scroll` events for inner containers (non-bubbling at
    /// the element) and documents whose page offset changed (targeted at the
    /// document so both `document` and `window` listeners observe it). Bounded
    /// to avoid scroll-handler feedback loops.
    pub(crate) fn flush_scroll_events(&mut self, events: &mut Vec<EngineToUi>) {
        if self.dispatching_scroll_events {
            return;
        }
        let mut rounds = 0u32;
        while (!self.pending_inner_scroll_events.is_empty()
            || !self.pending_page_scroll_events.is_empty())
            && rounds < 4
        {
            rounds += 1;
            let pending_inner = std::mem::take(&mut self.pending_inner_scroll_events);
            let pending_pages = std::mem::take(&mut self.pending_page_scroll_events);
            self.dispatching_scroll_events = true;
            for (frame, node) in pending_inner {
                let mut event = DomEvent::new("scroll");
                event.bubbles = false;
                event.cancelable = false;
                event.target = node;
                if frame == FrameId::ROOT {
                    let (_prevented, mut side) = self.dispatch_js_event(node, &event);
                    events.append(&mut side);
                } else {
                    let (_prevented, mut side) = self.dispatch_child_js_event(frame, node, &event);
                    events.append(&mut side);
                }
            }
            for frame in pending_pages {
                let mut event = DomEvent::new("scroll");
                event.bubbles = true;
                event.cancelable = false;
                event.target = NodeId::ROOT;
                if frame == FrameId::ROOT {
                    let (_prevented, mut side) = self.dispatch_js_event(NodeId::ROOT, &event);
                    events.append(&mut side);
                } else {
                    let (_prevented, mut side) =
                        self.dispatch_child_js_event(frame, NodeId::ROOT, &event);
                    events.append(&mut side);
                }
            }
            self.dispatching_scroll_events = false;
        }
        if rounds >= 4 {
            self.pending_inner_scroll_events.clear();
            self.pending_page_scroll_events.clear();
        }
    }

    /// Dispatches an internal script/image event and leaves its title/nav
    /// side effects queued on the engine for the enclosing turn.
    pub(crate) fn dispatch_js_event_queued(&mut self, target: NodeId, event: &DomEvent) -> bool {
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return false;
        }
        let result = self.with_js_host(|js, host| js.dispatch_event(target, event, host));
        match result {
            Some(Ok(prevented)) => prevented,
            Some(Err(error)) => {
                self.note_js_error_with_context(error, &format!("event {}", event.event_type));
                false
            }
            None => false,
        }
    }

    /// Dispatch a DOM event into JavaScript without draining dynamic script or
    /// image work queued by the listeners.
    fn dispatch_js_event_raw(
        &mut self,
        target: NodeId,
        event: &DomEvent,
    ) -> (bool, Vec<EngineToUi>) {
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return (false, Vec::new());
        }
        let result = self.with_js_host(|js, host| js.dispatch_event(target, event, host));
        let prevented = match result {
            Some(Ok(prevented)) => prevented,
            Some(Err(error)) => {
                self.note_js_error_with_context(error, &format!("event {}", event.event_type));
                false
            }
            None => false,
        };
        let mut events = Vec::new();
        self.process_js_side_effects(&mut events);
        (prevented, events)
    }

    /// Dispatch a DOM event into JavaScript if the runtime is active. Returns
    /// `(default_prevented, events)`.
    pub(crate) fn dispatch_js_event(
        &mut self,
        target: NodeId,
        event: &DomEvent,
    ) -> (bool, Vec<EngineToUi>) {
        let (prevented, mut events) = self.dispatch_js_event_raw(target, event);
        let final_url = self.url.clone();
        let js_active = self.js.is_some() && self.js_enabled && !self.js_disabled_for_load;
        if js_active {
            events.extend(self.drain_dynamic_scripts(&final_url, None));
        } else {
            self.pending_dynamic_scripts.clear();
        }
        if js_active
            || !self.pending_dynamic_images.is_empty()
            || !self.pending_dynamic_stylesheets.is_empty()
        {
            events.extend(self.load_dynamic_images(&final_url, None));
            self.process_js_side_effects(&mut events);
        }
        let mut frame_navs = self.process_pending_frame_navs();
        events.append(&mut frame_navs);
        let mut frame_messages = self.deliver_pending_frame_messages();
        events.append(&mut frame_messages);
        self.process_pending_frame_focus();
        (prevented, events)
    }

    /// Dispatch `visibilitychange` for the root document when tab visibility
    /// changes.
    pub(crate) fn dispatch_visibility(&mut self, visible: bool) {
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return;
        }
        let result = self.with_js_host(|js, host| js.set_visibility(visible, host));
        if let Some(Err(error)) = result {
            self.note_js_error_with_context(error, "visibilitychange");
        }
    }

    /// Dispatch `visibilitychange` (hidden), `beforeunload`, `pagehide` and
    /// `unload` once for the current document before navigation/tab close.
    pub(crate) fn dispatch_unload_events(&mut self) {
        if self.unload_events_dispatched {
            return;
        }
        self.unload_events_dispatched = true;
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return;
        }
        self.dispatch_visibility(false);
        for phase in [
            LifecyclePhase::BeforeUnload,
            LifecyclePhase::PageHide,
            LifecyclePhase::Unload,
        ] {
            let result = self.with_js_host(|js, host| js.dispatch_lifecycle(phase, host));
            if let Some(Err(error)) = result {
                self.note_js_error_with_context(error, phase.as_str());
            }
        }
        // Ignore navigations requested by unload handlers: this document is
        // already being torn down/replaced.
        self.pending_js_nav.clear();
    }

    /// Disables the root JS runtime for the remainder of this load while
    /// preserving the DOM. Pending scripts can no longer execute and are
    /// dropped; queued images are still loaded by [`Self::load_dynamic_images`].
    fn disable_js_for_load(&mut self) {
        self.js_disabled_for_load = true;
        self.js = None;
        self.pending_dynamic_scripts.clear();
    }

    /// Stops JavaScript gracefully before QuickJS hits its hard heap limit.
    ///
    /// Large SPA hydration (for example YouTube watch pages) can approach the
    /// configured cap; disabling JS for this load preserves the DOM/content
    /// rendered so far instead of tripping an OOM and leaving an unusable tab.
    pub(crate) fn guard_js_heap_pressure(&mut self) {
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            return;
        }
        let limit = self.js.as_ref().map_or(0, |js| js.max_heap_bytes());
        if limit == 0 {
            return;
        }
        let used = self.js.as_ref().map_or(0, |js| js.memory_usage_bytes());
        if used.saturating_mul(100) < limit.saturating_mul(85) {
            return;
        }
        if let Some(js) = self.js.as_mut() {
            js.trigger_gc();
        }
        let used = self.js.as_ref().map_or(0, |js| js.memory_usage_bytes());
        if used.saturating_mul(100) < limit.saturating_mul(85) {
            return;
        }
        tracing::warn!(
            used,
            limit,
            "pausing JavaScript for this load to stay below the heap limit"
        );
        self.disable_js_for_load();
    }

    /// Run microtasks and due timers for `now_ms` (Unix epoch milliseconds),
    /// then process dynamic scripts/images queued by timers or handlers.
    ///
    /// Image fetches/decodes do not need JavaScript, so queued
    /// `pending_dynamic_images` are still drained when the runtime is paused
    /// (heap-pressure guard, OOM or watchdog) or absent.
    pub(crate) fn run_tick_js(&mut self, now_ms: u64) -> Vec<EngineToUi> {
        let mut events = Vec::new();
        self.pump_stream_events();
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            self.clear_streams();
            self.pending_dynamic_scripts.clear();
            if !self.pending_dynamic_images.is_empty()
                || !self.pending_dynamic_stylesheets.is_empty()
            {
                let final_url = self.url.clone();
                events.extend(self.load_dynamic_images(&final_url, None));
            }
            return events;
        }
        let origin = match self.timer_origin {
            Some(origin) if now_ms >= origin => origin,
            _ => {
                self.timer_origin = Some(now_ms);
                now_ms
            }
        };
        let relative = now_ms.saturating_sub(origin);
        let micro = self.with_js_host(|js, host| js.run_microtasks(host));
        if let Some(Err(error)) = micro {
            self.note_js_error_with_context(error, "microtasks");
        }
        self.guard_js_heap_pressure();
        if self.js.is_some() && !self.js_disabled_for_load {
            let timers = self.with_js_host(|js, host| js.run_due_timers(relative, host));
            if let Some(Err(error)) = timers {
                self.note_js_error_with_context(error, "timers");
            }
        }
        self.guard_js_heap_pressure();
        if self.js.is_some() && !self.js_disabled_for_load {
            let final_url = self.url.clone();
            events.extend(self.drain_dynamic_scripts(&final_url, None));
            events.extend(self.load_dynamic_images(&final_url, None));
            self.guard_js_heap_pressure();
            if self.js.is_some() && !self.js_disabled_for_load {
                let micro = self.with_js_host(|js, host| js.run_microtasks(host));
                if let Some(Err(error)) = micro {
                    self.note_js_error_with_context(error, "microtasks");
                }
                self.guard_js_heap_pressure();
            }
            if self.js.is_some() && !self.js_disabled_for_load {
                events.extend(self.drain_dynamic_scripts(&final_url, None));
                events.extend(self.load_dynamic_images(&final_url, None));
            }
        }
        self.guard_js_heap_pressure();
        if self.js.is_none() || self.js_disabled_for_load {
            self.pending_dynamic_scripts.clear();
        }
        // A heap-pressure pause above (or a load handler during the drain)
        // must not strand queued/visible images: load them without JS.
        if !self.pending_dynamic_images.is_empty() || !self.pending_dynamic_stylesheets.is_empty() {
            let final_url = self.url.clone();
            events.extend(self.load_dynamic_images(&final_url, None));
        }
        events
    }
}

/// Input for the shared document stylesheet loader (root and child frames).
pub(crate) struct StylesheetLoadInput<'a> {
    pub net: &'a NetClient,
    pub dom: &'a DomTree,
    pub base_url: &'a Url,
    pub csp: Option<&'a CspPolicy>,
    pub doc_url: &'a Url,
    pub token: &'a CancellationToken,
    pub media: &'a MediaContext,
    pub external_css: &'a mut Vec<(String, Origin, Option<String>)>,
    pub document_font_faces: &'a mut Vec<(FontFace, Url)>,
    pub blocked_count: &'a mut u32,
}

/// Collect external stylesheets, `@import`s and inline `<style>` font faces
/// for one document (root or child frame).
pub(crate) fn load_document_stylesheets_into(input: StylesheetLoadInput<'_>) {
    let StylesheetLoadInput {
        net,
        dom,
        base_url,
        csp,
        doc_url,
        token,
        media,
        external_css,
        document_font_faces,
        blocked_count,
    } = input;
    let link_nodes: Vec<NodeId> = dom
        .descendants(NodeId::ROOT)
        .into_iter()
        .filter(|node| {
            dom.tag_name(*node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("link"))
        })
        .collect();
    let mut link_urls: Vec<Url> = Vec::new();
    for node in link_nodes {
        if token.is_cancelled() {
            break;
        }
        let rel = dom.get_attribute(node, "rel").unwrap_or("").to_string();
        if !rel
            .split_whitespace()
            .any(|part| part.eq_ignore_ascii_case("stylesheet"))
        {
            continue;
        }
        if let Some(media_attr) = dom.get_attribute(node, "media")
            && !media_attr_matches(media_attr, media)
        {
            continue;
        }
        let Some(href) = dom
            .get_attribute(node, "href")
            .map(str::trim)
            .filter(|href| !href.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let Some(abs) = resolve_url(base_url, &href) else {
            continue;
        };
        if let Some(csp) = csp
            && !csp.allows(ResourceType::Stylesheet, &abs, doc_url)
        {
            continue;
        }
        link_urls.push(abs);
    }
    // Prefetch all top-level external stylesheets concurrently while
    // preserving cascade order when processing responses below.
    let mut visited = FxHashSet::default();
    let mut total_bytes = 0usize;
    let mut prefetched: Vec<Option<Result<browser_net::ResourceResponse, NetError>>> =
        if link_urls.len() > 1 && !token.is_cancelled() {
            let mut batch_reqs = Vec::with_capacity(link_urls.len());
            let mut seen_req = FxHashSet::default();
            let mut idx_map: Vec<Option<usize>> = Vec::with_capacity(link_urls.len());
            for abs in &link_urls {
                if seen_req.insert(abs.as_str().to_string()) {
                    idx_map.push(Some(batch_reqs.len()));
                    batch_reqs.push(
                        FetchRequest::document(abs.clone())
                            .with_resource_type(ResourceType::Stylesheet)
                            .with_source_url(doc_url.clone())
                            .with_cancellation(token.clone()),
                    );
                } else {
                    idx_map.push(None);
                }
            }
            let responses = net.fetch_many_blocking(batch_reqs, 8);
            let mut slots: Vec<Option<Result<browser_net::ResourceResponse, NetError>>> =
                responses.into_iter().map(Some).collect();
            idx_map
                .into_iter()
                .map(|m| m.and_then(|i| slots.get_mut(i).and_then(Option::take)))
                .collect()
        } else {
            vec![None; link_urls.len()]
        };
    for (abs, pre) in link_urls.into_iter().zip(prefetched.drain(..)) {
        if token.is_cancelled() {
            break;
        }
        if let Some(sheets) = load_stylesheet_recursive_into(
            net,
            csp,
            doc_url,
            token,
            abs,
            0,
            &mut visited,
            &mut total_bytes,
            document_font_faces,
            blocked_count,
            pre,
        ) {
            for (css, base) in sheets {
                if !css.trim().is_empty() {
                    external_css.push((css, Origin::Author, Some(base.as_str().to_string())));
                }
            }
        }
    }

    // Inline `<style>` blocks: their base URL is the document base URL.
    let style_nodes: Vec<NodeId> = dom
        .descendants(NodeId::ROOT)
        .into_iter()
        .filter(|node| {
            dom.tag_name(*node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("style"))
        })
        .collect();
    let style_base = base_url.clone();
    for node in style_nodes {
        if token.is_cancelled() {
            break;
        }
        if let Some(media_attr) = dom.get_attribute(node, "media")
            && !media_attr_matches(media_attr, media)
        {
            continue;
        }
        let css = dom.text_content(node);
        if css.trim().is_empty() {
            continue;
        }
        let sheet = browser_css::parse_stylesheet(&css, Origin::Author);
        for face in sheet.font_faces {
            document_font_faces.push((face, style_base.clone()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn load_stylesheet_recursive_into(
    net: &NetClient,
    csp: Option<&CspPolicy>,
    doc_url: &Url,
    token: &CancellationToken,
    url: Url,
    depth: usize,
    visited: &mut FxHashSet<String>,
    total_bytes: &mut usize,
    document_font_faces: &mut Vec<(FontFace, Url)>,
    blocked_count: &mut u32,
    prefetched: Option<Result<browser_net::ResourceResponse, NetError>>,
) -> Option<Vec<(String, Url)>> {
    if depth > MAX_IMPORT_DEPTH {
        return None;
    }
    if !visited.insert(url.as_str().to_string()) {
        return None;
    }
    if let Some(csp) = csp
        && !csp.allows(ResourceType::Stylesheet, &url, doc_url)
    {
        return None;
    }
    let fetched = match prefetched {
        Some(res) => res,
        None => {
            let request = FetchRequest::document(url.clone())
                .with_resource_type(ResourceType::Stylesheet)
                .with_source_url(doc_url.clone())
                .with_cancellation(token.clone());
            net.fetch_blocking(request)
        }
    };
    let response = match fetched {
        Ok(response) => response,
        Err(NetError::Blocked { .. }) => {
            *blocked_count = blocked_count.saturating_add(1);
            return None;
        }
        Err(_) => return None,
    };
    if token.is_cancelled() {
        return None;
    }
    let css = decode_text_bytes(&response.body, response.charset.as_deref());
    if css.len() > MAX_STYLESHEET_BYTES.saturating_sub(*total_bytes) {
        return None;
    }
    *total_bytes = total_bytes.saturating_add(css.len());
    let final_url = response.url.clone();
    let sheet = browser_css::parse_stylesheet(&css, Origin::Author);
    for face in &sheet.font_faces {
        document_font_faces.push((face.clone(), final_url.clone()));
    }
    let imports: Vec<(String, Option<browser_css::MediaQuery>)> = sheet.imports().to_vec();
    let mut resolved_imports: Vec<(Url, Option<browser_css::MediaQuery>)> =
        Vec::with_capacity(imports.len());
    if depth < MAX_IMPORT_DEPTH {
        for (import_url, media_query) in imports {
            if let Some(abs) = resolve_url(&final_url, &import_url) {
                if visited.contains(abs.as_str()) {
                    continue;
                }
                if let Some(csp) = csp
                    && !csp.allows(ResourceType::Stylesheet, &abs, doc_url)
                {
                    continue;
                }
                resolved_imports.push((abs, media_query));
            }
        }
    }
    let import_prefs: Vec<Option<Result<browser_net::ResourceResponse, NetError>>> =
        if resolved_imports.len() > 1 && !token.is_cancelled() {
            let mut reqs = Vec::with_capacity(resolved_imports.len());
            let mut seen_batch = FxHashSet::default();
            let mut idx_map: Vec<Option<usize>> = Vec::with_capacity(resolved_imports.len());
            for (abs, _) in &resolved_imports {
                if seen_batch.insert(abs.as_str().to_string()) {
                    idx_map.push(Some(reqs.len()));
                    reqs.push(
                        FetchRequest::document(abs.clone())
                            .with_resource_type(ResourceType::Stylesheet)
                            .with_source_url(doc_url.clone())
                            .with_cancellation(token.clone()),
                    );
                } else {
                    idx_map.push(None);
                }
            }
            let responses = net.fetch_many_blocking(reqs, 8);
            let mut slots: Vec<Option<Result<browser_net::ResourceResponse, NetError>>> =
                responses.into_iter().map(Some).collect();
            idx_map
                .into_iter()
                .map(|m| m.and_then(|i| slots.get_mut(i).and_then(Option::take)))
                .collect()
        } else {
            (0..resolved_imports.len()).map(|_| None).collect()
        };
    let mut out: Vec<(String, Url)> = Vec::new();
    for ((abs, media_query), pre) in resolved_imports.into_iter().zip(import_prefs) {
        let Some(imported) = load_stylesheet_recursive_into(
            net,
            csp,
            doc_url,
            token,
            abs,
            depth + 1,
            visited,
            total_bytes,
            document_font_faces,
            blocked_count,
            pre,
        ) else {
            continue;
        };
        for (imported_css, imported_base) in imported {
            if imported_css.trim().is_empty() {
                continue;
            }
            let wrapped = match &media_query {
                Some(query) => format!(
                    "@media {} {{\n{}\n}}\n",
                    media_query_to_css(query),
                    imported_css
                ),
                None => format!("{imported_css}\n"),
            };
            out.push((wrapped, imported_base));
        }
    }
    if !css.trim().is_empty() {
        out.push((css, final_url));
    }
    Some(out)
}

/// Input for the shared `@font-face` loader.
pub(crate) struct WebFontLoadInput<'a> {
    pub load_web_fonts: bool,
    pub budget_bytes: usize,
    pub net: &'a NetClient,
    pub csp: Option<&'a CspPolicy>,
    pub doc_url: &'a Url,
    pub token: &'a CancellationToken,
    pub rasterizer: &'a mut Rasterizer,
    pub loaded_web_fonts: &'a mut FxHashMap<String, LoadedWebFont>,
    pub web_font_bytes: &'a mut usize,
    pub blocked_count: &'a mut u32,
    pub faces: Vec<(FontFace, Url)>,
}

/// Fetch, decode and register `@font-face` sources for one document using the
/// tab-shared web font cache and byte budget.
pub(crate) fn load_document_web_fonts_into(input: WebFontLoadInput<'_>) {
    if !input.load_web_fonts {
        return;
    }
    let WebFontLoadInput {
        budget_bytes,
        net,
        csp,
        doc_url,
        token,
        rasterizer,
        loaded_web_fonts,
        web_font_bytes,
        blocked_count,
        faces,
        ..
    } = input;
    for (face, base) in faces {
        if token.is_cancelled() {
            break;
        }
        let Some(family) = face
            .family
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        for source in &face.sources {
            if token.is_cancelled() {
                break;
            }
            match source {
                FontFaceSource::Local(local_name) => {
                    let key = format!("local\0{family}\0{local_name}");
                    if let Some(entry) = loaded_web_fonts.get(&key).cloned()
                        && let Some(actual) = entry.family.as_deref()
                    {
                        let _ = rasterizer
                            .text_engine_mut()
                            .register_font_family_alias(family, actual);
                        break;
                    }
                    let Some(actual) = rasterizer
                        .text_engine_mut()
                        .register_local_font(family, local_name)
                    else {
                        continue;
                    };
                    loaded_web_fonts.insert(
                        key,
                        LoadedWebFont {
                            family: Some(actual),
                        },
                    );
                    break;
                }
                FontFaceSource::Url { url, format } => {
                    if !web_font_format_supported(format.as_deref(), url) {
                        continue;
                    }
                    let Some(url) = resolve_url(&base, url) else {
                        continue;
                    };
                    let key = url.as_str().to_string();
                    if let Some(entry) = loaded_web_fonts.get(&key).cloned() {
                        if let Some(actual) = entry.family.as_deref() {
                            let _ = rasterizer
                                .text_engine_mut()
                                .register_font_family_alias(family, actual);
                            break;
                        }
                        continue;
                    }
                    if let Some(csp) = csp
                        && !csp.allows(ResourceType::Font, &url, doc_url)
                    {
                        continue;
                    }
                    let remaining = budget_bytes.saturating_sub(*web_font_bytes);
                    if remaining == 0 {
                        continue;
                    }
                    let request = FetchRequest::get(url.clone())
                        .with_resource_type(ResourceType::Font)
                        .with_source_url(doc_url.clone())
                        .with_cancellation(token.clone());
                    let response = match net.fetch_blocking(request) {
                        Ok(response) => response,
                        Err(NetError::Blocked { .. }) => {
                            *blocked_count = blocked_count.saturating_add(1);
                            continue;
                        }
                        Err(_) => continue,
                    };
                    if token.is_cancelled() {
                        break;
                    }
                    let body = response.body;
                    let decoded = if body.starts_with(b"wOFF") {
                        browser_gfx::decode_woff1(&body, remaining)
                    } else if body.starts_with(b"wOF2") {
                        browser_gfx::decode_woff2(&body, remaining)
                    } else if is_sfnt_magic(&body) {
                        if body.len() > remaining {
                            continue;
                        }
                        Ok(body)
                    } else {
                        continue;
                    };
                    let Ok(font_bytes) = decoded else {
                        continue;
                    };
                    let byte_len = font_bytes.len();
                    if byte_len == 0 || byte_len > remaining {
                        continue;
                    }
                    let Some(actual) = rasterizer
                        .text_engine_mut()
                        .register_web_font(family, font_bytes)
                    else {
                        continue;
                    };
                    *web_font_bytes = web_font_bytes.saturating_add(byte_len);
                    loaded_web_fonts.insert(
                        key,
                        LoadedWebFont {
                            family: Some(actual),
                        },
                    );
                    break;
                }
            }
        }
    }
}

/// Per-node `<img>` load state exposed to `naturalWidth`/`complete`/
/// `currentSrc` and used to avoid re-fetching an unchanged source.
#[derive(Debug, Clone)]
pub(crate) struct ImageState {
    pub src: String,
    pub loaded: bool,
    pub width: u32,
    pub height: u32,
}

/// Result of attempting to load one `<img>` element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageLoadOutcome {
    Loaded,
    Failed,
    AlreadyAttempted,
    NoSource,
}

/// Shared image/background loader for a document (root or child frame).
pub(crate) struct DocumentImageLoader<'a> {
    pub dom: &'a DomTree,
    pub styles: &'a browser_css::StyleTree,
    /// Parsed stylesheets used to prefetch `background-image` URLs declared by
    /// rules that are not currently matched (for example `:hover` rules) so
    /// paint-only hover can resolve them without network access.
    pub sheets: Option<&'a [StyleSheet]>,
    pub media: MediaContext,
    pub base_url: &'a Url,
    pub csp: Option<&'a CspPolicy>,
    pub doc_url: &'a Url,
    pub token: Option<&'a CancellationToken>,
    pub net: &'a NetClient,
    pub rasterizer: &'a mut Rasterizer,
    pub next_image_id: &'a mut u64,
    pub blocked_count: &'a mut u32,
    pub images: &'a mut FxHashMap<NodeId, (ImageId, Size)>,
    pub url_images: &'a mut FxHashMap<String, (ImageId, Size)>,
    pub image_states: &'a mut FxHashMap<NodeId, ImageState>,
    pub failed_background_urls: &'a mut FxHashSet<String>,
    pub device_pixel_ratio: f32,
}

impl DocumentImageLoader<'_> {
    fn tag_is_node(&self, node: NodeId, want: &str) -> bool {
        self.dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case(want))
    }

    fn image_src_for_node(&self, node: NodeId) -> Option<String> {
        image_source_attribute(
            self.dom,
            node,
            self.media.viewport_width,
            self.media.viewport_height,
            self.device_pixel_ratio,
        )
    }

    fn record_image_failure(&mut self, node: NodeId, src: String) {
        if let Some((id, _)) = self.images.remove(&node) {
            self.rasterizer.image_cache_mut().remove(id);
        }
        self.image_states.insert(
            node,
            ImageState {
                src,
                loaded: false,
                width: 0,
                height: 0,
            },
        );
    }

    pub(crate) fn clear_image_element(&mut self, node: NodeId) {
        if let Some((id, _)) = self.images.remove(&node) {
            self.rasterizer.image_cache_mut().remove(id);
        }
        self.image_states.remove(&node);
    }

    pub(crate) fn load_image_element(&mut self, node: NodeId) -> ImageLoadOutcome {
        let Some(src) = self.image_src_for_node(node) else {
            return ImageLoadOutcome::NoSource;
        };
        if src.to_ascii_lowercase().starts_with("javascript:") {
            self.record_image_failure(node, src);
            return ImageLoadOutcome::Failed;
        }
        let Some(abs) = resolve_url(self.base_url, &src) else {
            self.record_image_failure(node, src);
            return ImageLoadOutcome::Failed;
        };
        let abs_str = abs.as_str().to_string();
        if self
            .image_states
            .get(&node)
            .is_some_and(|state| state.src == abs_str)
        {
            return ImageLoadOutcome::AlreadyAttempted;
        }
        if !self.image_states.contains_key(&node) && self.image_states.len() >= MAX_IMAGE_STATES {
            return ImageLoadOutcome::Failed;
        }
        if let Some(csp) = self.csp
            && !csp.allows(ResourceType::Image, &abs, self.doc_url)
        {
            self.record_image_failure(node, abs_str);
            return ImageLoadOutcome::Failed;
        }
        let mut request = FetchRequest::document(abs.clone())
            .with_resource_type(ResourceType::Image)
            .with_source_url(self.doc_url.clone());
        if let Some(token) = self.token {
            request = request.with_cancellation(token.clone());
        }
        match self.net.fetch_blocking(request) {
            Ok(response) => {
                let mime = response.mime().to_ascii_lowercase();
                let is_svg =
                    mime.contains("svg") || abs.path().to_ascii_lowercase().ends_with(".svg");
                let decoded = if is_svg {
                    browser_gfx::decode_svg(&response.body, Some(4096), Some(4096))
                } else {
                    browser_gfx::decode_image(&response.body)
                };
                match decoded {
                    Ok(image) => {
                        let id = match self.images.get(&node) {
                            Some((id, _)) => *id,
                            None => {
                                let id = ImageId((*self.next_image_id).max(1));
                                *self.next_image_id = id.0.wrapping_add(1).max(1);
                                id
                            }
                        };
                        let width = image.width;
                        let height = image.height;
                        let size = Size::new(width as f32, height as f32);
                        self.rasterizer.insert_image(id, image);
                        self.images.insert(node, (id, size));
                        self.image_states.insert(
                            node,
                            ImageState {
                                src: abs_str,
                                loaded: true,
                                width,
                                height,
                            },
                        );
                        ImageLoadOutcome::Loaded
                    }
                    Err(_) => {
                        self.record_image_failure(node, abs_str);
                        ImageLoadOutcome::Failed
                    }
                }
            }
            Err(NetError::Blocked { .. }) => {
                *self.blocked_count = self.blocked_count.saturating_add(1);
                self.record_image_failure(node, abs_str);
                ImageLoadOutcome::Failed
            }
            Err(_) => {
                self.record_image_failure(node, abs_str);
                ImageLoadOutcome::Failed
            }
        }
    }

    pub(crate) fn has_svg_ancestor(&self, node: NodeId) -> bool {
        let mut current = self.dom.parent(node);
        while let Some(parent) = current {
            if self
                .dom
                .tag_name(parent)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("svg"))
            {
                return true;
            }
            current = self.dom.parent(parent);
        }
        false
    }

    fn svg_attr(&self, node: NodeId, name: &str) -> Option<String> {
        self.dom
            .get_attribute(node, name)
            .map(str::to_string)
            .or_else(|| {
                self.dom
                    .attributes(node)
                    .iter()
                    .find(|attr| self.dom.resolve(attr.name).eq_ignore_ascii_case(name))
                    .map(|attr| attr.value.clone())
            })
    }

    pub(crate) fn load_inline_svg_element(&mut self, node: NodeId) -> Option<bool> {
        if self.token.is_some_and(CancellationToken::is_cancelled) {
            return None;
        }
        let style = self.styles.get(node).cloned();
        let mut extra: Vec<(&str, String)> = Vec::new();
        let width_attr = self
            .svg_attr(node, "width")
            .and_then(|s| parse_svg_len_attr(&s));
        let height_attr = self
            .svg_attr(node, "height")
            .and_then(|s| parse_svg_len_attr(&s));
        let view_box = self
            .svg_attr(node, "viewBox")
            .and_then(|s| parse_view_box(&s));
        let mut css_w = style.as_ref().and_then(|s| fixed_px_length(s.width()));
        let mut css_h = style.as_ref().and_then(|s| fixed_px_length(s.height()));
        if let Some(s) = style.as_ref()
            && matches!(s.box_sizing(), BoxSizing::BorderBox)
        {
            // `width`/`height` with `box-sizing: border-box` include padding
            // and borders; an inline SVG's viewport is its content box, so
            // strip them before choosing the rasterization size. This matters
            // for SVGs without a root viewBox (YouTube's icon markup relies on
            // a 24px content box inside a 40px padded border box).
            let pad = s.padding();
            let pad_x = fixed_px_length(&pad.left).unwrap_or(0.0)
                + fixed_px_length(&pad.right).unwrap_or(0.0);
            let pad_y = fixed_px_length(&pad.top).unwrap_or(0.0)
                + fixed_px_length(&pad.bottom).unwrap_or(0.0);
            let bw = s.border_width();
            let bs = s.border_style();
            let border_px = |width: f32, style: BorderStyle| {
                if matches!(style, BorderStyle::None | BorderStyle::Hidden)
                    || !width.is_finite()
                    || width < 0.0
                {
                    0.0
                } else {
                    width
                }
            };
            let border_x = border_px(bw.left, bs.left) + border_px(bw.right, bs.right);
            let border_y = border_px(bw.top, bs.top) + border_px(bw.bottom, bs.bottom);
            css_w = css_w
                .map(|width| (width - pad_x - border_x).max(0.0))
                .filter(|width| *width > 0.0);
            css_h = css_h
                .map(|height| (height - pad_y - border_y).max(0.0))
                .filter(|height| *height > 0.0);
        }
        let mut w = css_w.or(width_attr);
        let mut h = css_h.or(height_attr);
        if let Some((_, _, vb_w, vb_h)) = view_box {
            match (css_w, css_h) {
                (Some(cw), None) => {
                    w = Some(cw);
                    h = Some(cw * vb_h / vb_w);
                }
                (None, Some(ch)) => {
                    h = Some(ch);
                    w = Some(ch * vb_w / vb_h);
                }
                _ => {
                    if w.is_none() && h.is_none() {
                        w = Some(vb_w);
                        h = Some(vb_h);
                    } else if let (Some(width), None) = (w, h) {
                        h = Some(width * vb_h / vb_w);
                    } else if let (None, Some(height)) = (w, h) {
                        w = Some(height * vb_w / vb_h);
                    }
                }
            }
        } else if let (Some(cw), None, Some(aw), Some(ah)) = (css_w, css_h, width_attr, height_attr)
        {
            w = Some(cw);
            h = Some(cw * ah / aw);
        } else if let (None, Some(ch), Some(aw), Some(ah)) = (css_w, css_h, width_attr, height_attr)
        {
            h = Some(ch);
            w = Some(ch * aw / ah);
        }
        if let Some(width) = w {
            extra.push(("width", format!("{width}")));
        }
        if let Some(height) = h {
            extra.push(("height", format!("{height}")));
        }
        if let Some(style) = style.as_ref() {
            let color = style.color();
            // The initial CSS fill (black) matches SVG's default; omit it so
            // root `fill="..."` presentation attributes (for example on
            // standalone SVG documents) are not overridden.
            let fill_css = match style.fill() {
                Some(c) if c != Color::BLACK => {
                    format!("fill:#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
                }
                Some(_) => String::new(),
                None => "fill:none".to_string(),
            };
            let stroke_css = match style.stroke() {
                Some(c) => format!("stroke:#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
                None => String::new(),
            };
            let mut injected = format!("color:#{:02x}{:02x}{:02x}", color.r, color.g, color.b);
            if !fill_css.is_empty() {
                injected.push(';');
                injected.push_str(&fill_css);
            }
            if !stroke_css.is_empty() {
                injected.push(';');
                injected.push_str(&stroke_css);
            }
            let existing = self.svg_attr(node, "style").unwrap_or_default();
            let existing = existing.trim().trim_end_matches(';');
            let merged = if existing.is_empty() {
                injected
            } else {
                format!("{injected};{existing}")
            };
            extra.push(("style", merged));
        }
        let attr_refs: Vec<(&str, &str)> = extra
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let xml = self.dom.to_xml_subtree_with_attrs(node, &attr_refs)?;
        let image = browser_gfx::decode_svg(xml.as_bytes(), Some(4096), Some(4096)).ok()?;
        let id = ImageId((*self.next_image_id).max(1));
        *self.next_image_id = id.0.wrapping_add(1).max(1);
        let size = Size::new(image.width as f32, image.height as f32);
        self.rasterizer.insert_image(id, image);
        self.images.insert(node, (id, size));
        Some(true)
    }

    fn canvas_dimension_attr(&self, node: NodeId, name: &str, default: u32) -> u32 {
        let raw = self.dom.get_attribute(node, name).unwrap_or("");
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return default;
        }
        match trimmed.parse::<u32>() {
            Ok(value) => value,
            Err(_) => default,
        }
    }

    fn canvas_dimensions(&self, node: NodeId) -> (u32, u32) {
        (
            self.canvas_dimension_attr(node, "width", 300),
            self.canvas_dimension_attr(node, "height", 150),
        )
    }

    pub(crate) fn ensure_canvas_image(&mut self, node: NodeId, reset: bool) -> bool {
        if !self.tag_is_node(node, "canvas") {
            return false;
        }
        let (width, height) = self.canvas_dimensions(node);
        let valid = width > 0
            && height > 0
            && width <= browser_gfx::MAX_IMAGE_DIMENSION
            && height <= browser_gfx::MAX_IMAGE_DIMENSION
            && (width as usize)
                .checked_mul(height as usize)
                .and_then(|count| count.checked_mul(4))
                .is_some_and(|bytes| bytes <= browser_gfx::MAX_IMAGE_BYTES);
        if !valid {
            if let Some((id, _)) = self.images.remove(&node) {
                self.rasterizer.image_cache_mut().remove(id);
                return true;
            }
            return false;
        }
        let size = Size::new(width as f32, height as f32);
        if let Some((id, existing)) = self.images.get(&node).copied() {
            if !reset && existing.width == size.width && existing.height == size.height {
                return false;
            }
            let pixels = vec![0u8; (width as usize) * (height as usize) * 4];
            self.rasterizer.insert_image(
                id,
                browser_gfx::ImageData {
                    width,
                    height,
                    pixels,
                },
            );
            self.images.insert(node, (id, size));
            return true;
        }
        let id = ImageId((*self.next_image_id).max(1));
        *self.next_image_id = id.0.wrapping_add(1).max(1);
        let pixels = vec![0u8; (width as usize) * (height as usize) * 4];
        self.rasterizer.insert_image(
            id,
            browser_gfx::ImageData {
                width,
                height,
                pixels,
            },
        );
        self.images.insert(node, (id, size));
        true
    }

    /// Loads document images (including images inside shadow trees) and
    /// returns `(node, loaded)` outcomes for newly attempted `<img>` elements
    /// so callers can dispatch static `load`/`error` events.
    pub(crate) fn load_images(&mut self) -> Vec<(NodeId, bool)> {
        let mut outcomes = Vec::new();
        let nodes: Vec<NodeId> = collect_nodes_with_shadows(self.dom, NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom.tag_name(*node).is_some_and(|tag| {
                    tag.eq_ignore_ascii_case("canvas")
                        || tag.eq_ignore_ascii_case("img")
                        || (tag.eq_ignore_ascii_case("video")
                            && self
                                .dom
                                .get_attribute(*node, "poster")
                                .is_some_and(|poster| !poster.trim().is_empty()))
                        || (tag.eq_ignore_ascii_case("svg") && !self.has_svg_ancestor(*node))
                        || (tag.eq_ignore_ascii_case("input")
                            && self
                                .dom
                                .get_attribute(*node, "type")
                                .is_some_and(|t| t.trim().eq_ignore_ascii_case("image")))
                })
            })
            .collect();
        let mut count = 0usize;
        for node in nodes {
            if count >= MAX_IMAGES || self.token.is_some_and(CancellationToken::is_cancelled) {
                break;
            }
            if self.tag_is_node(node, "canvas") {
                if self.ensure_canvas_image(node, false) {
                    count += 1;
                }
                continue;
            }
            if self.image_states.contains_key(&node) {
                continue;
            }
            let is_svg = self
                .dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("svg"));
            if is_svg && self.has_svg_ancestor(node) {
                continue;
            }
            if is_svg {
                count += 1;
                let _ = self.load_inline_svg_element(node);
                continue;
            }
            if self.image_src_for_node(node).is_none() {
                continue;
            }
            count += 1;
            let is_img = self.tag_is_node(node, "img");
            match self.load_image_element(node) {
                ImageLoadOutcome::Loaded if is_img => outcomes.push((node, true)),
                ImageLoadOutcome::Failed if is_img => outcomes.push((node, false)),
                ImageLoadOutcome::Loaded
                | ImageLoadOutcome::Failed
                | ImageLoadOutcome::AlreadyAttempted
                | ImageLoadOutcome::NoSource => {}
            }
        }
        outcomes
    }

    pub(crate) fn load_backgrounds(&mut self) -> bool {
        let mut seen = FxHashSet::default();
        let mut pending: Vec<(String, Url)> = Vec::new();
        let mut candidates: Vec<(String, Option<String>)> = Vec::new();
        for style in self
            .styles
            .iter()
            .map(|(_, style)| style)
            .chain(self.styles.iter_pseudo().map(|(_, style)| style))
        {
            if matches!(style.display(), Display::None | Display::Contents) {
                continue;
            }
            for layer in style
                .box_model
                .background_layers
                .iter()
                .chain(style.box_model.mask_layers.iter())
            {
                if let BackgroundImage::Url { url, base } = layer {
                    candidates.push((url.clone(), base.clone()));
                }
            }
        }
        for node in collect_nodes_with_shadows(self.dom, NodeId::ROOT) {
            let Some(style_attr) = self.dom.get_attribute(node, "style") else {
                continue;
            };
            if !style_attr.contains("url(") && !style_attr.contains("URL(") {
                continue;
            }
            let toks = browser_css::tokenize(style_attr);
            for decl in browser_css::parse_declaration_list(&toks) {
                if !is_image_url_declaration(&decl.name) {
                    continue;
                }
                let mut urls = Vec::new();
                collect_background_urls(&decl.value, &mut urls);
                for raw in urls {
                    candidates.push((raw, None));
                }
            }
        }
        for (url, base) in candidates {
            if pending.len() >= MAX_BACKGROUND_IMAGES {
                break;
            }
            let base_url = base
                .as_deref()
                .and_then(|b| Url::parse(b).ok())
                .unwrap_or_else(|| self.base_url.clone());
            let Some(abs) = resolve_url(&base_url, &url) else {
                continue;
            };
            let key = abs.as_str().to_string();
            if self.url_images.contains_key(&key)
                || self.failed_background_urls.contains(&key)
                || !seen.insert(key.clone())
            {
                continue;
            }
            pending.push((key, abs));
        }
        if pending.len() < MAX_BACKGROUND_IMAGES
            && let Some(sheets) = self.sheets
        {
            'sheets: for sheet in sheets {
                let sheet_base = sheet
                    .base_url
                    .as_deref()
                    .and_then(|base| Url::parse(base).ok());
                for rule in &sheet.rules {
                    if rule
                        .media
                        .as_ref()
                        .is_some_and(|query| !query.matches(&self.media))
                    {
                        continue;
                    }
                    for decl in &rule.declarations {
                        if !is_image_url_declaration(&decl.name) {
                            continue;
                        }
                        let base_url = sheet_base.clone().unwrap_or_else(|| self.base_url.clone());
                        let mut urls = Vec::new();
                        collect_background_urls(&decl.value, &mut urls);
                        for raw in urls {
                            let Some(abs) = resolve_url(&base_url, &raw) else {
                                continue;
                            };
                            let key = abs.as_str().to_string();
                            if self.url_images.contains_key(&key)
                                || self.failed_background_urls.contains(&key)
                                || !seen.insert(key.clone())
                            {
                                continue;
                            }
                            pending.push((key, abs));
                            if pending.len() >= MAX_BACKGROUND_IMAGES {
                                break 'sheets;
                            }
                        }
                    }
                }
            }
        }
        let mut loaded_any = false;
        let mut eligible: Vec<(String, Url, FetchRequest)> = Vec::new();
        for (count, (key, abs)) in pending.into_iter().enumerate() {
            if count >= MAX_BACKGROUND_IMAGES
                || self.token.is_some_and(CancellationToken::is_cancelled)
            {
                break;
            }
            if let Some(csp) = self.csp
                && !csp.allows(ResourceType::Image, &abs, self.doc_url)
            {
                self.failed_background_urls.insert(key);
                continue;
            }
            let mut request = FetchRequest::document(abs.clone())
                .with_resource_type(ResourceType::Image)
                .with_source_url(self.doc_url.clone());
            if let Some(token) = self.token {
                request = request.with_cancellation(token.clone());
            }
            eligible.push((key, abs, request));
        }
        let responses = if eligible.len() > 1 {
            let reqs: Vec<FetchRequest> = eligible.iter().map(|(_, _, r)| r.clone()).collect();
            self.net.fetch_many_blocking(reqs, 8)
        } else {
            eligible
                .iter()
                .map(|(_, _, r)| self.net.fetch_blocking(r.clone()))
                .collect()
        };
        for ((key, abs, _), result) in eligible.into_iter().zip(responses) {
            if self.token.is_some_and(CancellationToken::is_cancelled) {
                break;
            }
            match result {
                Ok(response) => {
                    let mime = response.mime().to_ascii_lowercase();
                    let is_svg =
                        mime.contains("svg") || abs.path().to_ascii_lowercase().ends_with(".svg");
                    let decoded = if is_svg {
                        browser_gfx::decode_svg(&response.body, Some(4096), Some(4096))
                    } else {
                        browser_gfx::decode_image(&response.body)
                    };
                    match decoded {
                        Ok(image) => {
                            let id = ImageId((*self.next_image_id).max(1));
                            *self.next_image_id = id.0.wrapping_add(1).max(1);
                            let size = Size::new(image.width as f32, image.height as f32);
                            self.rasterizer.insert_image(id, image);
                            self.url_images.insert(key, (id, size));
                            loaded_any = true;
                        }
                        Err(_) => {
                            self.failed_background_urls.insert(key);
                        }
                    }
                }
                Err(NetError::Blocked { .. }) => {
                    *self.blocked_count = self.blocked_count.saturating_add(1);
                    self.failed_background_urls.insert(key);
                }
                Err(_) => {
                    self.failed_background_urls.insert(key);
                }
            }
        }
        loaded_any
    }
}

/// Whether a web page is forbidden from navigating to a local/internal URL.
pub(crate) fn web_to_local_blocked(from: &Url, to: &Url) -> bool {
    matches!(from.scheme(), "http" | "https") && matches!(to.scheme(), "file" | "about")
}

pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    match (origin_of(a), origin_of(b)) {
        (Some(left), Some(right)) => left == right,
        (None, None) => a.scheme() == b.scheme(),
        _ => false,
    }
}

/// Whether two URLs identify the same document (ignoring the fragment).
pub(crate) fn same_document_url(a: &Url, b: &Url) -> bool {
    if a == b {
        return true;
    }
    let mut a = a.clone();
    let mut b = b.clone();
    a.set_fragment(None);
    b.set_fragment(None);
    a == b
}

fn parse_svg_len_attr(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let num = s.strip_suffix("px").unwrap_or(s).trim();
    let v: f32 = num.parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

fn parse_view_box(raw: &str) -> Option<(f32, f32, f32, f32)> {
    let vals: Vec<f32> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if vals.len() != 4 {
        return None;
    }
    if vals.iter().all(|v| v.is_finite()) && vals[2] > 0.0 && vals[3] > 0.0 {
        Some((vals[0], vals[1], vals[2], vals[3]))
    } else {
        None
    }
}

fn fixed_px_length(lv: &LengthValue) -> Option<f32> {
    let v = match lv {
        LengthValue::Px(px) => *px,
        LengthValue::Calc(c) if c.percent == 0.0 => c.px,
        LengthValue::Math(_) => {
            let a = lv.resolve_px(0.0)?;
            let b = lv.resolve_px(100.0)?;
            if (a - b).abs() > 0.01 {
                return None;
            }
            a
        }
        _ => return None,
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

/// Whether a declaration can carry an image URL loaded for backgrounds or
/// CSS masks.
fn is_image_url_declaration(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "background"
            | "background-image"
            | "mask"
            | "mask-image"
            | "-webkit-mask"
            | "-webkit-mask-image"
    )
}

/// Extract raw URL arguments from a `background`/`background-image`/`mask`
/// declaration value token stream (`url(...)` or function form).
fn collect_background_urls(tokens: &[Token], out: &mut Vec<String>) {
    let mut index = 0usize;
    while index < tokens.len() {
        match &tokens[index] {
            Token::Url(url) => {
                let trimmed = url.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
                index += 1;
            }
            Token::Function(name) if name.eq_ignore_ascii_case("url") => {
                let mut next = index + 1;
                while tokens.get(next).is_some_and(Token::is_whitespace) {
                    next += 1;
                }
                match tokens.get(next) {
                    Some(Token::String(url)) | Some(Token::Url(url)) => {
                        let trimmed = url.trim();
                        if !trimmed.is_empty() {
                            out.push(trimmed.to_string());
                        }
                        index = next + 1;
                    }
                    _ => index += 1,
                }
            }
            _ => index += 1,
        }
    }
}

pub(crate) fn resolve_url(base: &Url, raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(abs) = Url::parse(raw) {
        return Some(abs);
    }
    base.join(raw).ok()
}

/// Collects descendants of `root` in preorder, including nodes inside
/// shadow roots (light children plus shadow trees).
fn collect_nodes_with_shadows(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let max = dom.len().saturating_mul(2).saturating_add(16);
    let mut stack: Vec<NodeId> = dom.child_ids(root);
    stack.reverse();
    while let Some(cur) = stack.pop() {
        if out.len() >= max {
            break;
        }
        out.push(cur);
        if let Some(shadow) = dom.shadow_root(cur) {
            let mut shadow_children = dom.child_ids(shadow);
            shadow_children.reverse();
            stack.extend(shadow_children);
        }
        let mut children = dom.child_ids(cur);
        children.reverse();
        stack.extend(children);
    }
    out
}

/// One parsed `srcset` candidate.
#[derive(Debug, Clone)]
struct SrcsetCandidate {
    url: String,
    width: Option<f32>,
    density: Option<f32>,
}

/// Parses a `srcset` attribute without splitting inside `data:` URLs.
fn parse_srcset(srcset: &str) -> Vec<SrcsetCandidate> {
    let bytes = srcset.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < len && out.len() < 64 {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let start = i;
        let is_data = srcset[start..]
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"));
        if is_data {
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        } else {
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
                i += 1;
            }
        }
        let mut url = &srcset[start..i];
        while url.ends_with(',') {
            url = &url[..url.len() - 1];
        }
        if url.is_empty() {
            continue;
        }
        let desc_start = i;
        while i < len && bytes[i] != b',' {
            i += 1;
        }
        let desc = &srcset[desc_start..i];
        if i < len && bytes[i] == b',' {
            i += 1;
        }
        let mut width = None;
        let mut density = None;
        for token in desc.split_whitespace() {
            if let Some(raw) = token.strip_suffix('w')
                && let Ok(w) = raw.parse::<f32>()
                && w > 0.0
                && w.is_finite()
            {
                width = Some(w);
            } else if let Some(raw) = token.strip_suffix('x')
                && let Ok(x) = raw.parse::<f32>()
                && x > 0.0
                && x.is_finite()
            {
                density = Some(x);
            }
        }
        out.push(SrcsetCandidate {
            url: url.to_string(),
            width,
            density,
        });
    }
    out
}

fn parse_css_length_px(token: &str, viewport_width: f32, viewport_height: f32) -> Option<f32> {
    let token = token.trim();
    let parse = |raw: &str| {
        raw.trim()
            .parse::<f32>()
            .ok()
            .filter(|value| *value > 0.0 && value.is_finite())
    };
    if let Some(raw) = token.strip_suffix("px") {
        return parse(raw);
    }
    if let Some(raw) = token.strip_suffix("vw") {
        return parse(raw).map(|v| v * viewport_width / 100.0);
    }
    if let Some(raw) = token.strip_suffix("vh") {
        return parse(raw).map(|v| v * viewport_height / 100.0);
    }
    if let Some(raw) = token
        .strip_suffix("rem")
        .or_else(|| token.strip_suffix("em"))
    {
        return parse(raw).map(|v| v * 16.0);
    }
    parse(token)
}

/// Extracts a viewport width hint from a `sizes` attribute, honoring simple
/// `(max-width: Npx)` / `(min-width: Npx)` conditions.
fn parse_sizes_px(sizes: &str, viewport_width: f32, viewport_height: f32) -> Option<f32> {
    let mut fallback = None;
    for part in sizes.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(last) = trimmed.split_whitespace().last() else {
            continue;
        };
        let Some(px) = parse_css_length_px(last, viewport_width, viewport_height) else {
            continue;
        };
        let lower = trimmed.to_ascii_lowercase();
        let mut matches = true;
        if let Some(rest) = lower.split("max-width:").nth(1)
            && let Some(num) = rest
                .split(')')
                .next()
                .and_then(|v| v.trim().strip_suffix("px"))
                .and_then(|v| v.trim().parse::<f32>().ok())
            && viewport_width > num
        {
            matches = false;
        }
        if let Some(rest) = lower.split("min-width:").nth(1)
            && let Some(num) = rest
                .split(')')
                .next()
                .and_then(|v| v.trim().strip_suffix("px"))
                .and_then(|v| v.trim().parse::<f32>().ok())
            && viewport_width < num
        {
            matches = false;
        }
        if matches {
            return Some(px);
        }
        if fallback.is_none() {
            fallback = Some(px);
        }
    }
    fallback
}

/// Chooses the best `srcset` candidate for the given slot width and DPR:
/// the smallest density at or above the target, otherwise the largest.
fn select_srcset_url(
    srcset: &str,
    sizes: Option<&str>,
    viewport_width: f32,
    viewport_height: f32,
    dpr: f32,
) -> Option<String> {
    let candidates = parse_srcset(srcset);
    if candidates.is_empty() {
        return None;
    }
    let slot = sizes
        .and_then(|value| parse_sizes_px(value, viewport_width, viewport_height))
        .unwrap_or(viewport_width)
        .max(1.0);
    let dpr = if dpr.is_finite() && dpr > 0.0 {
        dpr
    } else {
        1.0
    };
    let mut chosen: Option<(&str, f32)> = None;
    let mut fallback: Option<(&str, f32)> = None;
    for candidate in &candidates {
        let density = if let Some(density) = candidate.density {
            density
        } else if let Some(width) = candidate.width {
            width / slot
        } else {
            1.0
        };
        if density >= dpr && chosen.is_none_or(|(_, best)| density < best) {
            chosen = Some((candidate.url.as_str(), density));
        }
        if fallback.is_none_or(|(_, best)| density > best) {
            fallback = Some((candidate.url.as_str(), density));
        }
    }
    chosen.or(fallback).map(|(url, _)| url.to_string())
}

fn media_matches_width_simple(media: &str, viewport_width: f32) -> bool {
    let lower = media.to_ascii_lowercase();
    if let Some(rest) = lower.split("max-width:").nth(1)
        && let Some(num) = rest
            .split(')')
            .next()
            .and_then(|v| v.trim().strip_suffix("px"))
            .and_then(|v| v.trim().parse::<f32>().ok())
        && viewport_width > num
    {
        return false;
    }
    if let Some(rest) = lower.split("min-width:").nth(1)
        && let Some(num) = rest
            .split(')')
            .next()
            .and_then(|v| v.trim().strip_suffix("px"))
            .and_then(|v| v.trim().parse::<f32>().ok())
        && viewport_width < num
    {
        return false;
    }
    true
}

/// Resolves the image URL for an `<img>`: `<picture><source>` candidates
/// first, then the element's `srcset` (selected by DPR/sizes), then `src`.
pub(crate) fn image_source_attribute(
    dom: &DomTree,
    node: NodeId,
    viewport_width: f32,
    viewport_height: f32,
    dpr: f32,
) -> Option<String> {
    if dom
        .tag_name(node)
        .is_some_and(|tag| tag.eq_ignore_ascii_case("video"))
    {
        return dom
            .get_attribute(node, "poster")
            .map(str::trim)
            .filter(|poster| !poster.is_empty())
            .map(str::to_string);
    }
    if let Some(parent) = dom.parent(node)
        && dom
            .tag_name(parent)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("picture"))
    {
        for child in dom.child_ids(parent) {
            if child == node {
                break;
            }
            if !dom
                .tag_name(child)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("source"))
            {
                continue;
            }
            if let Some(media) = dom.get_attribute(child, "media")
                && !media.trim().is_empty()
                && !media_matches_width_simple(media, viewport_width)
            {
                continue;
            }
            if let Some(kind) = dom.get_attribute(child, "type") {
                let kind = kind.trim().to_ascii_lowercase();
                let supported = kind.is_empty()
                    || kind.contains("png")
                    || kind.contains("jpeg")
                    || kind.contains("jpg")
                    || kind.contains("webp")
                    || kind.contains("gif")
                    || kind.contains("svg");
                if !supported {
                    continue;
                }
            }
            let Some(srcset) = dom.get_attribute(child, "srcset") else {
                continue;
            };
            let sizes = dom.get_attribute(child, "sizes");
            if let Some(url) =
                select_srcset_url(srcset, sizes, viewport_width, viewport_height, dpr)
            {
                return Some(url);
            }
        }
    }
    if let Some(srcset) = dom.get_attribute(node, "srcset") {
        let sizes = dom.get_attribute(node, "sizes");
        if let Some(url) = select_srcset_url(srcset, sizes, viewport_width, viewport_height, dpr) {
            return Some(url);
        }
    }
    dom.get_attribute(node, "src")
        .map(str::trim)
        .filter(|src| !src.is_empty())
        .map(str::to_string)
}

fn web_font_format_supported(format: Option<&str>, _raw_url: &str) -> bool {
    if let Some(format) = format.map(str::trim).filter(|value| !value.is_empty()) {
        return matches!(
            format.to_ascii_lowercase().as_str(),
            "woff" | "woff2" | "truetype" | "ttf" | "opentype" | "otf"
        );
    }
    true
}

fn is_sfnt_magic(data: &[u8]) -> bool {
    let Some(magic) = data.get(0..4) else {
        return false;
    };
    matches!(magic, [0x00, 0x01, 0x00, 0x00])
        || magic == b"OTTO".as_slice()
        || magic == b"true".as_slice()
        || magic == b"ttcf".as_slice()
}

fn media_attr_matches(media_attr: &str, media: &MediaContext) -> bool {
    let tokens = browser_css::tokenize(media_attr);
    match browser_css::parse_media_query_list(&tokens) {
        Some(query) => query.matches(media),
        None => true,
    }
}

pub(crate) fn extract_title(dom: &DomTree) -> String {
    for node in dom.descendants(NodeId::ROOT) {
        if dom
            .tag_name(node)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("title"))
        {
            let text = dom.text_content(node);
            return text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    String::new()
}

pub(crate) fn security_for_url(url: &Url, https_fallback: bool) -> SecurityState {
    match url.scheme() {
        "https" => SecurityState::Secure,
        "http" => {
            let host = url.host_str().unwrap_or("");
            if is_local_host(host) || is_private_ipv4(host) {
                SecurityState::Local
            } else {
                let _ = https_fallback;
                SecurityState::Insecure
            }
        }
        "file" => SecurityState::Local,
        "about" => SecurityState::Internal,
        "data" => SecurityState::Internal,
        _ => SecurityState::Insecure,
    }
}

fn error_html(title: &str, message: &str, url: &Url) -> String {
    let title_escaped = escape_html(title);
    let message_escaped = escape_html(message);
    let url_escaped = escape_html(url.as_str());
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>{title_escaped}</title>\n<style>\nhtml,body{{margin:0;padding:0;background:#f5f6f8;color:#1f2328;font-family:system-ui,-apple-system,'Segoe UI',sans-serif;}}\nbody{{min-height:100vh;}}\nmain{{box-sizing:border-box;width:44rem;max-width:calc(100% - 2rem);margin:10vh auto 0;padding:1.5rem 2rem;background:#fff;border:1px solid #d0d7de;border-radius:8px;}}\nh1{{font-size:1.4rem;margin:0 0 .75rem;}}\np{{margin:.5rem 0;line-height:1.5;}}\ncode{{display:block;margin-top:1rem;padding:.5rem .75rem;background:#eef1f4;border-radius:4px;font-size:.85rem;word-break:break-all;}}\n</style>\n</head>\n<body>\n<main>\n<h1>{title_escaped}</h1>\n<p>{message_escaped}</p>\n<code>{url_escaped}</code>\n</main>\n</body>\n</html>\n"
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::config::EngineConfig;
    use crate::js_host::NavRequest;
    use browser_common::{TabId, Url};
    use browser_net::{NetClient, NetConfig};
    use browser_storage::Config;

    fn http_page_engine() -> PageEngine {
        let config = Config::default();
        let net = NetClient::new(NetConfig::from_config(&config).with_caches_disabled()).unwrap();
        let cfg = EngineConfig::from_config(config);
        let mut engine = PageEngine::new(TabId(1), cfg, net, None);
        engine.url = Url::parse("http://example.com/page").unwrap();
        engine.base_url = engine.url.clone();
        engine.security = SecurityState::Insecure;
        engine
    }

    #[test]
    fn js_navigate_from_web_page_to_file_or_about_is_blocked() {
        for target in ["file:///etc/hostname", "about:blank"] {
            let mut engine = http_page_engine();
            let target = Url::parse(target).unwrap();
            let events = engine.process_nav_requests(vec![NavRequest::Navigate(target.clone())]);
            let failed = events
                .iter()
                .find_map(|event| match event {
                    EngineToUi::LoadFailed {
                        error, security, ..
                    } => Some((error.clone(), *security)),
                    _ => None,
                })
                .expect("blocked JS navigation should emit LoadFailed");
            assert!(matches!(failed.0, LoadError::Security(_)), "{failed:?}");
            assert_eq!(failed.1, SecurityState::Internal);
            assert_eq!(engine.security(), SecurityState::Internal);
            assert_eq!(engine.url(), &target);
            assert!(engine.dump_dom().contains("blocked"));
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, EngineToUi::LoadFinished { .. }))
            );
        }
    }

    #[test]
    fn js_state_url_requests_must_keep_origin() {
        let mut engine = http_page_engine();
        let before = engine.url.clone();
        let events = engine.process_nav_requests(vec![
            NavRequest::PushState(Url::parse("file:///tmp/evil.html").unwrap(), "null".into()),
            NavRequest::ReplaceState(Url::parse("about:blank").unwrap(), "null".into()),
        ]);
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(engine.url(), &before);
        assert!(engine.snapshot().history_stack.is_empty());

        let same = Url::parse("http://example.com/other?x=1#frag").unwrap();
        let events = engine.process_nav_requests(vec![NavRequest::PushState(
            same.clone(),
            "{\"n\":1}".into(),
        )]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, EngineToUi::HistoryStateChanged { .. }))
        );
        assert_eq!(engine.url(), &same);
        let replaced = Url::parse("http://example.com/replaced").unwrap();
        let events = engine.process_nav_requests(vec![NavRequest::ReplaceState(
            replaced.clone(),
            "{\"n\":2}".into(),
        )]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, EngineToUi::HistoryStateChanged { .. }))
        );
        assert_eq!(engine.url(), &replaced);
        assert_eq!(engine.snapshot().history_stack.len(), 1);
    }
    #[test]
    fn srcset_parser_handles_data_urls_and_dpr_selection() {
        let candidates = parse_srcset("data:image/png;base64,AAAA,BBBB 1x, /img/two.png 2x");
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].url, "data:image/png;base64,AAAA,BBBB");
        assert_eq!(candidates[0].density, Some(1.0));
        assert_eq!(candidates[1].url, "/img/two.png");
        assert_eq!(candidates[1].density, Some(2.0));
        assert_eq!(
            select_srcset_url(
                "data:image/png;base64,AAAA,BBBB 1x, /img/two.png 2x",
                None,
                1024.0,
                768.0,
                1.0
            )
            .as_deref(),
            Some("data:image/png;base64,AAAA,BBBB")
        );
        assert_eq!(
            select_srcset_url(
                "/img/small.png 320w, /img/large.png 1280w",
                Some("640px"),
                1024.0,
                768.0,
                1.0
            )
            .as_deref(),
            Some("/img/large.png")
        );
        assert_eq!(
            select_srcset_url(
                "/img/small.png 320w, /img/large.png 1280w",
                Some("(max-width: 600px) 100vw, 640px"),
                1024.0,
                768.0,
                1.0
            )
            .as_deref(),
            Some("/img/large.png")
        );
    }
}
