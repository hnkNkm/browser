//! Phase 1 HTML media element state machine (`<video>`/`<audio>`).
//!
//! The engine owns the DOM/JS-visible state (`currentTime`, `duration`,
//! `readyState`, events, ...) and translates it into [`MediaCommand`] IPC for
//! the main-thread platform media service. It never touches AVFoundation or
//! any OS API; see `docs/adr/0009-media-playback.md`.

use std::fmt::Write as _;

use browser_common::media::{MediaCapabilities, MediaCommand, MediaEventKind, MediaKind};
use browser_common::{EngineToUi, NodeId, Rect, Size, Url};
use browser_dom::DomTree;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::page::PageEngine;

pub(crate) const NETWORK_EMPTY: u16 = 0;
pub(crate) const NETWORK_IDLE: u16 = 1;
pub(crate) const NETWORK_LOADING: u16 = 2;
pub(crate) const NETWORK_NO_SOURCE: u16 = 3;

pub(crate) const HAVE_NOTHING: u16 = 0;
pub(crate) const HAVE_METADATA: u16 = 1;
pub(crate) const HAVE_ENOUGH_DATA: u16 = 4;

pub(crate) const MEDIA_ERR_SRC_NOT_SUPPORTED: u16 = 4;

/// Per-node media element state owned by a [`PageEngine`].
#[derive(Debug, Clone)]
pub(crate) struct MediaElementState {
    pub media_id: u64,
    pub kind: MediaKind,
    pub source_fingerprint: String,
    pub current_src: String,
    pub network_state: u16,
    pub ready_state: u16,
    pub paused: bool,
    pub ended: bool,
    pub seeking: bool,
    pub playing: bool,
    pub current_time: f64,
    pub duration: f64,
    pub volume: f32,
    pub muted: bool,
    pub looped: bool,
    pub autoplay: bool,
    pub playback_rate: f32,
    pub width: u32,
    pub height: u32,
    pub error_code: u16,
    pub error_message: String,
    pub load_issued: bool,
    /// Attached MediaSource id when the element's source is an MSE blob URL.
    pub mse_source: Option<u64>,
    /// Last `(rect, visible)` sent to the UI for the native video overlay.
    pub last_layout: Option<(Rect, bool)>,
}

impl MediaElementState {
    pub fn new(media_id: u64, kind: MediaKind) -> Self {
        Self {
            media_id,
            kind,
            source_fingerprint: String::new(),
            current_src: String::new(),
            network_state: NETWORK_EMPTY,
            ready_state: HAVE_NOTHING,
            paused: true,
            ended: false,
            seeking: false,
            playing: false,
            current_time: 0.0,
            duration: f64::NAN,
            volume: 1.0,
            muted: false,
            looped: false,
            autoplay: false,
            playback_rate: 1.0,
            width: 0,
            height: 0,
            error_code: 0,
            error_message: String::new(),
            load_issued: false,
            mse_source: None,
            last_layout: None,
        }
    }

    pub fn reset_for_load(
        &mut self,
        fingerprint: String,
        muted: bool,
        looped: bool,
        autoplay: bool,
    ) {
        self.source_fingerprint = fingerprint;
        self.current_src.clear();
        self.network_state = NETWORK_EMPTY;
        self.ready_state = HAVE_NOTHING;
        self.paused = true;
        self.ended = false;
        self.seeking = false;
        self.playing = false;
        self.current_time = 0.0;
        self.duration = f64::NAN;
        self.width = 0;
        self.height = 0;
        self.error_code = 0;
        self.error_message.clear();
        self.load_issued = false;
        self.mse_source = None;
        self.muted = muted;
        self.looped = looped;
        self.autoplay = autoplay;
        self.last_layout = None;
    }

    /// Stringified value for the JS bridge (`mediaProperty`).
    pub fn property(&self, name: &str) -> Option<String> {
        let value = match name {
            "currentTime" => format!("{}", self.current_time),
            "duration" => {
                if self.duration.is_finite() {
                    format!("{}", self.duration)
                } else {
                    "NaN".to_string()
                }
            }
            "paused" => self.paused.to_string(),
            "ended" => self.ended.to_string(),
            "readyState" => self.ready_state.to_string(),
            "networkState" => self.network_state.to_string(),
            "videoWidth" => {
                if self.kind == MediaKind::Video {
                    self.width.to_string()
                } else {
                    "0".to_string()
                }
            }
            "videoHeight" => {
                if self.kind == MediaKind::Video {
                    self.height.to_string()
                } else {
                    "0".to_string()
                }
            }
            "errorCode" => self.error_code.to_string(),
            "errorMessage" => self.error_message.clone(),
            "currentSrc" => self.current_src.clone(),
            "volume" => format!("{}", self.volume),
            "playbackRate" => format!("{}", self.playback_rate),
            "seeking" => self.seeking.to_string(),
            "muted" => self.muted.to_string(),
            "loop" => self.looped.to_string(),
            _ => return None,
        };
        Some(value)
    }

    fn load_command(&self, url: String) -> MediaCommand {
        MediaCommand::Load {
            url,
            kind: self.kind,
            volume: self.volume,
            muted: self.muted,
            looped: self.looped,
            rate: self.playback_rate,
        }
    }
}

/// Media kind for an element node, if it is `<video>` or `<audio>`.
pub(crate) fn media_kind_of(dom: &DomTree, node: NodeId) -> Option<MediaKind> {
    let tag = dom.tag_name(node)?;
    if tag.eq_ignore_ascii_case("video") {
        Some(MediaKind::Video)
    } else if tag.eq_ignore_ascii_case("audio") {
        Some(MediaKind::Audio)
    } else {
        None
    }
}

/// Fingerprint of the element's `src` attribute and `<source>` children so
/// source changes trigger a reload.
pub(crate) fn media_fingerprint(dom: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    let _ = write!(out, "src={}", dom.get_attribute(node, "src").unwrap_or(""));
    for child in dom.child_ids(node) {
        if dom
            .tag_name(child)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("source"))
        {
            let _ = write!(
                out,
                "\x1fsrc={}\x1etype={}\x1emedia={}",
                dom.get_attribute(child, "src").unwrap_or(""),
                dom.get_attribute(child, "type").unwrap_or(""),
                dom.get_attribute(child, "media").unwrap_or(""),
            );
        }
    }
    out
}

pub(crate) enum SourceSelection {
    Selected { url: String },
    MediaSource { source_id: u64, url: String },
    Unsupported { fingerprint: String },
    NoSource,
}

/// Select the media resource for `node` (`src` attribute, then the first
/// supported `<source>` child). Never claims unsupported containers: WebM,
/// Ogg, VP9, AV1 and unknown codecs are skipped or reported unsupported.
pub(crate) fn select_media_source(
    dom: &DomTree,
    node: NodeId,
    base_url: &Url,
    capabilities: &MediaCapabilities,
    _kind: MediaKind,
    mse: &crate::mse::MseState,
) -> SourceSelection {
    let fingerprint = media_fingerprint(dom, node);
    let has_candidates = dom
        .get_attribute(node, "src")
        .is_some_and(|src| !src.trim().is_empty())
        || dom.child_ids(node).into_iter().any(|child| {
            dom.tag_name(child)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("source"))
                && dom
                    .get_attribute(child, "src")
                    .is_some_and(|src| !src.trim().is_empty())
        });
    if !capabilities.any() {
        return if has_candidates {
            SourceSelection::Unsupported { fingerprint }
        } else {
            SourceSelection::NoSource
        };
    }
    if let Some(src) = dom.get_attribute(node, "src") {
        let src = src.trim();
        if !src.is_empty() {
            let Some(abs) = crate::load::resolve_url(base_url, src) else {
                return SourceSelection::Unsupported { fingerprint };
            };
            if abs.scheme() == "blob" {
                return match mse.lookup_blob_url(abs.as_str()) {
                    Some(source_id) => SourceSelection::MediaSource {
                        source_id,
                        url: abs.to_string(),
                    },
                    None => SourceSelection::Unsupported { fingerprint },
                };
            }
            if capabilities.supports_path(abs.path()) == Some(false) {
                return SourceSelection::Unsupported { fingerprint };
            }
            return SourceSelection::Selected {
                url: abs.to_string(),
            };
        }
    }
    for child in dom.child_ids(node) {
        if !dom
            .tag_name(child)
            .is_some_and(|tag| tag.eq_ignore_ascii_case("source"))
        {
            continue;
        }
        let Some(src) = dom
            .get_attribute(child, "src")
            .map(str::trim)
            .filter(|src| !src.is_empty())
        else {
            continue;
        };
        if let Some(kind) = dom.get_attribute(child, "type")
            && !kind.trim().is_empty()
            && capabilities.can_play_type(kind).is_empty()
        {
            continue;
        }
        let Some(abs) = crate::load::resolve_url(base_url, src) else {
            continue;
        };
        if abs.scheme() == "blob" {
            if let Some(source_id) = mse.lookup_blob_url(abs.as_str()) {
                return SourceSelection::MediaSource {
                    source_id,
                    url: abs.to_string(),
                };
            }
            continue;
        }
        if dom.get_attribute(child, "type").is_none()
            && capabilities.supports_path(abs.path()) == Some(false)
        {
            continue;
        }
        return SourceSelection::Selected {
            url: abs.to_string(),
        };
    }
    if has_candidates {
        SourceSelection::Unsupported { fingerprint }
    } else {
        SourceSelection::NoSource
    }
}

/// Resolve and apply a fresh load of `node`'s selected resource into `state`.
#[allow(clippy::too_many_arguments)]
fn apply_load(
    dom: &DomTree,
    node: NodeId,
    base_url: &str,
    capabilities: MediaCapabilities,
    state: &mut MediaElementState,
    commands: &mut Vec<(u64, MediaCommand)>,
    events: &mut Vec<(NodeId, &'static str)>,
    mse: &mut crate::mse::MseState,
    emit_emptied: bool,
) {
    let kind = state.kind;
    let base = Url::parse(base_url).ok();
    let selection = match base {
        Some(base) => select_media_source(dom, node, &base, &capabilities, kind, mse),
        None => SourceSelection::NoSource,
    };
    let fingerprint = media_fingerprint(dom, node);
    let muted = dom.has_attribute(node, "muted");
    let looped = dom.has_attribute(node, "loop");
    let autoplay = dom.has_attribute(node, "autoplay");
    let media_id = state.media_id;
    if let Some(old) = state.mse_source.take() {
        mse.detach_source(old, media_id);
    }
    mse.purge_commands_for(media_id);
    state.reset_for_load(fingerprint, muted, looped, autoplay);
    if emit_emptied {
        events.push((node, "emptied"));
    }
    // Tear down any previous platform player for this element (no-op when
    // none exists) before possibly creating a new one.
    commands.push((state.media_id, MediaCommand::Destroy));
    match selection {
        SourceSelection::Selected { url } => {
            state.current_src = url.clone();
            state.network_state = NETWORK_LOADING;
            state.load_issued = true;
            let id = state.media_id;
            commands.push((id, state.load_command(url)));
            events.push((node, "loadstart"));
            if autoplay {
                state.paused = false;
                commands.push((id, MediaCommand::Play));
                events.push((node, "play"));
            }
        }
        SourceSelection::MediaSource { source_id, url } => {
            state.current_src = url;
            state.network_state = NETWORK_LOADING;
            state.load_issued = true;
            state.mse_source = Some(source_id);
            let id = state.media_id;
            commands.push((
                id,
                MediaCommand::MseLoad {
                    kind,
                    volume: state.volume,
                    muted: state.muted,
                    looped: state.looped,
                    rate: state.playback_rate,
                },
            ));
            mse.attach_source(source_id, id, kind);
            events.push((node, "loadstart"));
            if autoplay {
                state.paused = false;
                commands.push((id, MediaCommand::Play));
                events.push((node, "play"));
            }
        }
        SourceSelection::Unsupported { .. } => {
            state.network_state = NETWORK_NO_SOURCE;
            state.error_code = MEDIA_ERR_SRC_NOT_SUPPORTED;
            state.error_message = "no supported media source".to_string();
            state.load_issued = false;
            events.push((node, "loadstart"));
            events.push((node, "error"));
        }
        SourceSelection::NoSource => {
            state.network_state = NETWORK_EMPTY;
            state.load_issued = false;
            if emit_emptied {
                events.push((node, "loadstart"));
            }
        }
    }
}

/// Mutable media fields borrowed by the synchronous JS host bridge.
pub(crate) struct MediaHostRefs<'a> {
    pub states: &'a mut FxHashMap<NodeId, MediaElementState>,
    pub nodes: &'a mut FxHashMap<u64, NodeId>,
    pub next_id: &'a mut u64,
    pub commands: &'a mut Vec<(u64, MediaCommand)>,
    pub events: &'a mut Vec<(NodeId, &'static str)>,
    pub capabilities: MediaCapabilities,
    pub mse: &'a mut crate::mse::MseState,
}

impl MediaHostRefs<'_> {
    fn ensure(&mut self, dom: &DomTree, node: NodeId) -> Option<u64> {
        if let Some(state) = self.states.get(&node) {
            return Some(state.media_id);
        }
        let kind = media_kind_of(dom, node)?;
        let id = (*self.next_id).max(1);
        *self.next_id = id.wrapping_add(1).max(1);
        let mut state = MediaElementState::new(id, kind);
        state.muted = dom.has_attribute(node, "muted");
        state.looped = dom.has_attribute(node, "loop");
        state.autoplay = dom.has_attribute(node, "autoplay");
        self.states.insert(node, state);
        self.nodes.insert(id, node);
        Some(id)
    }

    fn issue_load(&mut self, dom: &DomTree, node: NodeId, base_url: &str, emit_emptied: bool) {
        if self.ensure(dom, node).is_none() {
            return;
        }
        let capabilities = self.capabilities;
        let Some(state) = self.states.get_mut(&node) else {
            return;
        };
        apply_load(
            dom,
            node,
            base_url,
            capabilities,
            state,
            self.commands,
            self.events,
            self.mse,
            emit_emptied,
        );
    }

    /// `play()` host operation: returns `"ok"`, `"no_source"` or
    /// `"not_supported"`.
    pub fn play(&mut self, dom: &DomTree, node: NodeId, base_url: &str) -> &'static str {
        if media_kind_of(dom, node).is_none() {
            return "not_supported";
        }
        if !self.capabilities.any() {
            return "not_supported";
        }
        if self.ensure(dom, node).is_none() {
            return "not_supported";
        }
        let needs_load = self
            .states
            .get(&node)
            .is_some_and(|state| !state.load_issued && state.error_code == 0);
        if needs_load {
            let base = Url::parse(base_url).ok();
            let kind = media_kind_of(dom, node).unwrap_or(MediaKind::Video);
            let selection = match base {
                Some(base) => {
                    select_media_source(dom, node, &base, &self.capabilities, kind, self.mse)
                }
                None => SourceSelection::NoSource,
            };
            match selection {
                SourceSelection::NoSource => return "no_source",
                SourceSelection::Unsupported { fingerprint } => {
                    if let Some(state) = self.states.get_mut(&node) {
                        state.source_fingerprint = fingerprint;
                        state.network_state = NETWORK_NO_SOURCE;
                        state.error_code = MEDIA_ERR_SRC_NOT_SUPPORTED;
                        state.error_message = "no supported media source".to_string();
                        state.paused = true;
                    }
                    self.events.push((node, "error"));
                    return "not_supported";
                }
                SourceSelection::Selected { .. } | SourceSelection::MediaSource { .. } => {
                    self.issue_load(dom, node, base_url, false);
                }
            }
        }
        let Some(state) = self.states.get_mut(&node) else {
            return "not_supported";
        };
        if state.error_code != 0 {
            return "not_supported";
        }
        let id = state.media_id;
        let was_ended = state.ended;
        let was_paused = state.paused;
        state.ended = false;
        state.paused = false;
        state.playing = false;
        if was_ended {
            state.current_time = 0.0;
            state.seeking = true;
            self.commands.push((id, MediaCommand::Seek { time_ms: 0 }));
            self.events.push((node, "seeking"));
        }
        self.commands.push((id, MediaCommand::Play));
        if was_paused {
            self.events.push((node, "play"));
        }
        "ok"
    }

    pub fn pause(&mut self, _dom: &DomTree, node: NodeId) -> bool {
        let Some(state) = self.states.get_mut(&node) else {
            return false;
        };
        if state.paused {
            return false;
        }
        state.paused = true;
        state.playing = false;
        let id = state.media_id;
        self.commands.push((id, MediaCommand::Pause));
        self.events.push((node, "pause"));
        true
    }

    pub fn load(&mut self, dom: &DomTree, node: NodeId, base_url: &str) -> bool {
        if media_kind_of(dom, node).is_none() {
            return false;
        }
        self.issue_load(dom, node, base_url, true);
        true
    }

    pub fn property(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        base_url: &str,
        name: &str,
    ) -> Option<String> {
        if name == "buffered" {
            let source_id = self.states.get(&node).and_then(|state| state.mse_source)?;
            let ranges = self.mse.media_buffered_ranges(source_id);
            let mut out = String::new();
            for (i, (start, end)) in ranges.iter().enumerate() {
                if i > 0 {
                    out.push(';');
                }
                let _ = write!(out, "{start},{end}");
            }
            return Some(out);
        }
        if let Some(state) = self.states.get(&node) {
            return state.property(name);
        }
        // Defaults before the state exists (detached/new elements).
        let value = match name {
            "currentTime" => "0".to_string(),
            "duration" => "NaN".to_string(),
            "paused" => "true".to_string(),
            "ended" => "false".to_string(),
            "readyState" | "networkState" | "videoWidth" | "videoHeight" | "errorCode"
            | "seeking" => "0".to_string(),
            "errorMessage" => String::new(),
            "currentSrc" => {
                let base = Url::parse(base_url).ok();
                dom.get_attribute(node, "src")
                    .map(str::trim)
                    .filter(|src| !src.is_empty())
                    .and_then(|src| {
                        base.as_ref()
                            .and_then(|base| crate::load::resolve_url(base, src))
                    })
                    .map(|url| url.to_string())
                    .unwrap_or_default()
            }
            "volume" | "playbackRate" => "1".to_string(),
            "muted" => dom.has_attribute(node, "muted").to_string(),
            "loop" => dom.has_attribute(node, "loop").to_string(),
            _ => return None,
        };
        Some(value)
    }

    pub fn set_current_time(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        base_url: &str,
        time: f64,
    ) -> bool {
        if !time.is_finite() {
            return false;
        }
        if self.ensure(dom, node).is_none() {
            return false;
        }
        let Some(state) = self.states.get_mut(&node) else {
            return false;
        };
        let mut target = time.max(0.0);
        if state.duration.is_finite() && state.duration >= 0.0 {
            target = target.min(state.duration);
        }
        state.current_time = target;
        state.ended = false;
        state.seeking = true;
        let id = state.media_id;
        let time_ms = (target * 1000.0).round().clamp(0.0, u64::MAX as f64) as u64;
        self.commands.push((id, MediaCommand::Seek { time_ms }));
        self.events.push((node, "seeking"));
        let _ = base_url;
        true
    }

    pub fn set_volume(
        &mut self,
        dom: &DomTree,
        node: NodeId,
        _base_url: &str,
        volume: f64,
    ) -> bool {
        if !volume.is_finite() {
            return false;
        }
        if self.ensure(dom, node).is_none() {
            return false;
        }
        let volume = volume.clamp(0.0, 1.0) as f32;
        let Some(state) = self.states.get_mut(&node) else {
            return false;
        };
        if (state.volume - volume).abs() < 1e-6 {
            return true;
        }
        state.volume = volume;
        let id = state.media_id;
        self.commands.push((id, MediaCommand::SetVolume { volume }));
        self.events.push((node, "volumechange"));
        true
    }

    pub fn set_rate(&mut self, dom: &DomTree, node: NodeId, _base_url: &str, rate: f64) -> bool {
        if !rate.is_finite() || rate <= 0.0 {
            return false;
        }
        if self.ensure(dom, node).is_none() {
            return false;
        }
        let rate = rate.clamp(0.05, 16.0) as f32;
        let Some(state) = self.states.get_mut(&node) else {
            return false;
        };
        if (state.playback_rate - rate).abs() < 1e-6 {
            return true;
        }
        state.playback_rate = rate;
        let id = state.media_id;
        self.commands.push((id, MediaCommand::SetRate { rate }));
        self.events.push((node, "ratechange"));
        true
    }

    // -----------------------------------------------------------------
    // Media Source Extensions host operations
    // -----------------------------------------------------------------

    pub fn mse_supported(&self) -> bool {
        self.capabilities.mse_supported()
    }

    pub fn mse_is_type_supported(&self, media_type: &str) -> bool {
        self.capabilities.is_mse_type_supported(media_type)
    }

    pub fn mse_create(&mut self) -> u64 {
        if !self.capabilities.mse_supported() {
            return 0;
        }
        self.mse.create_source()
    }

    pub fn mse_create_object_url(&mut self, source_id: u64) -> String {
        self.mse.create_object_url(source_id).unwrap_or_default()
    }

    pub fn mse_revoke_object_url(&mut self, url: &str) {
        self.mse.revoke_object_url(url);
    }

    pub fn mse_source_property(&self, source_id: u64, name: &str) -> Option<String> {
        self.mse.source_property(source_id, name)
    }

    pub fn mse_set_duration(&mut self, source_id: u64, duration: f64) -> Result<(), &'static str> {
        self.mse.set_duration(source_id, duration)
    }

    pub fn mse_add_source_buffer(
        &mut self,
        source_id: u64,
        media_type: &str,
    ) -> Result<u64, &'static str> {
        self.mse
            .add_source_buffer(source_id, media_type, self.capabilities)
    }

    pub fn mse_remove_source_buffer(&mut self, source_id: u64, sb_id: u64) -> bool {
        self.mse.remove_source_buffer(source_id, sb_id)
    }

    pub fn mse_end_of_stream(
        &mut self,
        source_id: u64,
        error: Option<String>,
    ) -> Result<(), &'static str> {
        self.mse.end_of_stream(source_id, error)
    }

    pub fn mse_sb_property(&self, sb_id: u64, name: &str) -> Option<String> {
        self.mse.sb_property(sb_id, name)
    }

    pub fn mse_sb_set_mode(&mut self, sb_id: u64, mode: &str) -> Result<(), &'static str> {
        self.mse.sb_set_mode(sb_id, mode)
    }

    pub fn mse_sb_set_timestamp_offset(
        &mut self,
        sb_id: u64,
        offset: f64,
    ) -> Result<(), &'static str> {
        self.mse.sb_set_timestamp_offset(sb_id, offset)
    }

    pub fn mse_sb_set_append_window(
        &mut self,
        sb_id: u64,
        start: f64,
        end: f64,
    ) -> Result<(), &'static str> {
        self.mse.sb_set_append_window(sb_id, start, end)
    }

    pub fn mse_sb_append(&mut self, sb_id: u64, bytes: Vec<u8>) -> Result<(), &'static str> {
        self.mse.sb_append(sb_id, bytes)
    }

    pub fn mse_sb_abort(&mut self, sb_id: u64) -> Result<(), &'static str> {
        self.mse.sb_abort(sb_id)
    }

    pub fn mse_sb_remove(&mut self, sb_id: u64, start: f64, end: f64) -> Result<(), &'static str> {
        self.mse.sb_remove(sb_id, start, end)
    }

    pub fn mse_sb_change_type(&mut self, sb_id: u64, media_type: &str) -> Result<(), &'static str> {
        self.mse
            .sb_change_type(sb_id, media_type, self.capabilities)
    }

    pub fn mse_sb_buffered(&self, sb_id: u64) -> Vec<f64> {
        self.mse.sb_buffered(sb_id)
    }

    /// Attribute-driven updates (`muted`, `loop`, `src`, `poster`, ...).
    pub fn attribute_changed(&mut self, dom: &DomTree, node: NodeId, name: &str) {
        if media_kind_of(dom, node).is_some() {
            if name.eq_ignore_ascii_case("muted") {
                let muted = dom.has_attribute(node, "muted");
                if let Some(state) = self.states.get_mut(&node)
                    && state.muted != muted
                {
                    state.muted = muted;
                    let id = state.media_id;
                    self.commands.push((id, MediaCommand::SetMuted { muted }));
                    self.events.push((node, "volumechange"));
                }
            } else if name.eq_ignore_ascii_case("loop") {
                let looped = dom.has_attribute(node, "loop");
                if let Some(state) = self.states.get_mut(&node)
                    && state.looped != looped
                {
                    state.looped = looped;
                    let id = state.media_id;
                    self.commands.push((id, MediaCommand::SetLoop { looped }));
                }
            }
        }
    }
}

impl PageEngine {
    /// Destroy all media elements of the current document (navigation,
    /// suspend, close). Media IDs stay monotonic for the engine lifetime so
    /// late `MediaEvent`s from the UI can never alias a new document's
    /// element.
    pub(crate) fn media_reset_document(&mut self) {
        let attached: Vec<(u64, u64)> = self
            .media_states
            .values()
            .filter_map(|state| {
                state
                    .mse_source
                    .map(|source_id| (source_id, state.media_id))
            })
            .collect();
        for (source_id, media_id) in attached {
            self.mse.detach_source(source_id, media_id);
        }
        let ids: Vec<u64> = self
            .media_states
            .values()
            .map(|state| state.media_id)
            .collect();
        for id in ids {
            self.pending_media_commands
                .push((id, MediaCommand::Destroy));
            self.mse.purge_commands_for(id);
        }
        self.mse.clear();
        self.media_states.clear();
        self.media_nodes.clear();
        self.pending_dynamic_media.clear();
        self.pending_media_dom_events.clear();
    }

    fn media_ensure_state(&mut self, node: NodeId) -> Option<u64> {
        if let Some(state) = self.media_states.get(&node) {
            return Some(state.media_id);
        }
        let kind = media_kind_of(&self.dom, node)?;
        let id = self.next_media_id.max(1);
        self.next_media_id = id.wrapping_add(1).max(1);
        let mut state = MediaElementState::new(id, kind);
        state.muted = self.dom.has_attribute(node, "muted");
        state.looped = self.dom.has_attribute(node, "loop");
        state.autoplay = self.dom.has_attribute(node, "autoplay");
        self.media_states.insert(node, state);
        self.media_nodes.insert(id, node);
        Some(id)
    }

    pub(crate) fn media_load_node(&mut self, node: NodeId, emit_emptied: bool) {
        if self.media_ensure_state(node).is_none() {
            return;
        }
        let capabilities = self.cfg.media_capabilities;
        let base_url = self.base_url.to_string();
        let Some(state) = self.media_states.get_mut(&node) else {
            return;
        };
        apply_load(
            &self.dom,
            node,
            &base_url,
            capabilities,
            state,
            &mut self.pending_media_commands,
            &mut self.pending_media_dom_events,
            &mut self.mse,
            emit_emptied,
        );
    }

    /// Scan the root document for `<video>`/`<audio>` elements, create state
    /// and issue loads for new or changed sources. Runs after document load
    /// and on ticks.
    pub(crate) fn media_sync_elements(&mut self) {
        let nodes: Vec<NodeId> = self
            .dom
            .descendants(NodeId::ROOT)
            .into_iter()
            .filter(|node| {
                self.dom.is_connected(*node) && media_kind_of(&self.dom, *node).is_some()
            })
            .collect();
        for node in nodes {
            let fingerprint = media_fingerprint(&self.dom, node);
            match self.media_states.get(&node) {
                None => self.media_load_node(node, false),
                Some(state) => {
                    if state.source_fingerprint != fingerprint {
                        self.media_load_node(node, true);
                    }
                }
            }
        }
        let removed: Vec<NodeId> = self
            .media_states
            .keys()
            .copied()
            .filter(|node| !self.dom.is_connected(*node))
            .collect();
        for node in removed {
            self.media_destroy_node(node);
        }
    }

    fn media_destroy_node(&mut self, node: NodeId) {
        if let Some(state) = self.media_states.remove(&node) {
            self.media_nodes.remove(&state.media_id);
            if let Some(source_id) = state.mse_source {
                self.mse.detach_source(source_id, state.media_id);
            }
            self.mse.purge_commands_for(state.media_id);
            self.pending_media_commands
                .push((state.media_id, MediaCommand::Destroy));
        }
    }

    /// Process media nodes queued by JS DOM mutations (`src` changes, dynamic
    /// elements, `<source>` children) and destroy players whose elements were
    /// detached from the document.
    pub(crate) fn media_sync_dynamic(&mut self) {
        // Whole-subtree removal during SPA navigation does not queue the
        // individual media node, so prune disconnected elements on every
        // flush. Otherwise the old AVPlayer keeps playing audio behind a
        // hidden layer and leaks its platform entry.
        let removed: Vec<NodeId> = self
            .media_states
            .keys()
            .copied()
            .filter(|node| !self.dom.is_connected(*node))
            .collect();
        for node in removed {
            self.media_destroy_node(node);
        }
        let queued = std::mem::take(&mut self.pending_dynamic_media);
        if queued.is_empty() {
            return;
        }
        let mut seen: FxHashSet<NodeId> = FxHashSet::default();
        let mut budget = 128u32;
        let mut candidates: Vec<NodeId> = Vec::new();
        for root in queued {
            if budget == 0 {
                break;
            }
            if self.dom.node(root).is_none() || !seen.insert(root) {
                continue;
            }
            budget = budget.saturating_sub(1);
            if media_kind_of(&self.dom, root).is_some() {
                candidates.push(root);
            }
            for desc in self.dom.descendants(root) {
                if budget == 0 {
                    break;
                }
                if media_kind_of(&self.dom, desc).is_some() && seen.insert(desc) {
                    budget = budget.saturating_sub(1);
                    candidates.push(desc);
                }
            }
        }
        for node in candidates {
            let fingerprint = media_fingerprint(&self.dom, node);
            match self.media_states.get(&node) {
                None => self.media_load_node(node, false),
                Some(state) => {
                    if state.source_fingerprint != fingerprint {
                        self.media_load_node(node, true);
                    } else {
                        self.media_sync_attributes(node);
                    }
                }
            }
        }
    }

    fn media_sync_attributes(&mut self, node: NodeId) {
        let muted = self.dom.has_attribute(node, "muted");
        let looped = self.dom.has_attribute(node, "loop");
        let Some(state) = self.media_states.get_mut(&node) else {
            return;
        };
        if state.muted != muted {
            state.muted = muted;
            let id = state.media_id;
            self.pending_media_commands
                .push((id, MediaCommand::SetMuted { muted }));
            self.pending_media_dom_events.push((node, "volumechange"));
        }
        if state.looped != looped {
            state.looped = looped;
            let id = state.media_id;
            self.pending_media_commands
                .push((id, MediaCommand::SetLoop { looped }));
        }
    }

    /// Toggle play/pause for a `<video controls>` / `<audio controls>` click
    /// (Phase 1 minimal native-controls handling).
    pub(crate) fn media_toggle_playback(&mut self, node: NodeId) {
        let base_url = self.base_url.to_string();
        let capabilities = self.cfg.media_capabilities;
        let dom = &self.dom;
        let mut media = MediaHostRefs {
            states: &mut self.media_states,
            nodes: &mut self.media_nodes,
            next_id: &mut self.next_media_id,
            commands: &mut self.pending_media_commands,
            events: &mut self.pending_media_dom_events,
            capabilities,
            mse: &mut self.mse,
        };
        let playing = media.states.get(&node).is_some_and(|state| !state.paused);
        if playing {
            media.pause(dom, node);
        } else {
            let _ = media.play(dom, node, &base_url);
        }
    }

    /// Apply a media event reported by the main-thread platform service.
    pub(crate) fn handle_media_event(&mut self, media_id: u64, event: MediaEventKind) {
        let Some(&node) = self.media_nodes.get(&media_id) else {
            return;
        };
        if !self.media_states.contains_key(&node) {
            return;
        }
        let mut queue: Vec<&'static str> = Vec::new();
        let mut bump_layout = false;
        {
            let Some(state) = self.media_states.get_mut(&node) else {
                return;
            };
            match event {
                MediaEventKind::Ready {
                    duration_ms,
                    width,
                    height,
                } => {
                    if state.error_code != 0 {
                        return;
                    }
                    let new_duration = duration_ms as f64 / 1000.0;
                    let apply_duration = duration_ms > 0 || state.mse_source.is_none();
                    let duration_changed = apply_duration
                        && (!state.duration.is_finite()
                            || (new_duration - state.duration).abs() > 1e-6);
                    if apply_duration {
                        state.duration = new_duration;
                    }
                    let size_changed = state.width != width || state.height != height;
                    state.width = width;
                    state.height = height;
                    state.ready_state = HAVE_ENOUGH_DATA;
                    state.network_state = NETWORK_IDLE;
                    state.load_issued = true;
                    if duration_changed {
                        queue.push("durationchange");
                    }
                    queue.push("progress");
                    queue.push("loadedmetadata");
                    queue.push("loadeddata");
                    queue.push("canplay");
                    queue.push("canplaythrough");
                    if size_changed {
                        bump_layout = true;
                    }
                }
                MediaEventKind::DurationChanged { duration_ms } => {
                    let new_duration = duration_ms as f64 / 1000.0;
                    let duration_changed =
                        !state.duration.is_finite() || (new_duration - state.duration).abs() > 1e-6;
                    state.duration = new_duration;
                    if duration_changed {
                        queue.push("durationchange");
                        queue.push("progress");
                    }
                }
                MediaEventKind::Playing => {
                    state.paused = false;
                    state.ended = false;
                    if !state.playing {
                        state.playing = true;
                        queue.push("playing");
                    }
                }
                MediaEventKind::TimeUpdate { time_ms } => {
                    let time = time_ms as f64 / 1000.0;
                    if (time - state.current_time).abs() > 1e-6 {
                        state.current_time = time;
                        queue.push("timeupdate");
                    }
                    if state.ended && state.duration.is_finite() && time + 0.05 < state.duration {
                        state.ended = false;
                    }
                }
                MediaEventKind::Seeked { time_ms } => {
                    state.current_time = time_ms as f64 / 1000.0;
                    state.seeking = false;
                    queue.push("seeked");
                    queue.push("timeupdate");
                }
                MediaEventKind::Ended => {
                    let was_paused = state.paused;
                    state.ended = true;
                    state.paused = true;
                    state.playing = false;
                    state.seeking = false;
                    if state.duration.is_finite() {
                        state.current_time = state.duration;
                    }
                    queue.push("timeupdate");
                    if !was_paused {
                        queue.push("pause");
                    }
                    queue.push("ended");
                }
                MediaEventKind::Error { code, message } => {
                    state.error_code = code;
                    state.error_message = message;
                    state.ready_state = HAVE_NOTHING;
                    state.network_state = NETWORK_NO_SOURCE;
                    state.paused = true;
                    state.playing = false;
                    state.seeking = false;
                    queue.push("error");
                }
            }
        }
        if bump_layout {
            self.dom.bump_generation();
            self.display_list_valid = false;
        }
        for name in queue {
            self.pending_media_dom_events.push((node, name));
        }
    }

    /// Emit queued media commands, dispatch media DOM events into JS (bounded
    /// rounds) and sync native video overlay rectangles. Returns whether any
    /// DOM event was dispatched so callers can run JS side effects.
    pub(crate) fn flush_media(&mut self, events: &mut Vec<EngineToUi>) -> bool {
        self.media_sync_dynamic();
        self.mse.process_pending();
        self.sync_mse_media_state();
        self.emit_media_commands(events);
        let mut dispatched = false;
        if !self.dispatching_media_events {
            self.dispatching_media_events = true;
            let mut rounds = 0u32;
            while (!self.pending_media_dom_events.is_empty() || !self.mse.pending_events.is_empty())
                && rounds < 32
            {
                rounds += 1;
                let batch = std::mem::take(&mut self.pending_media_dom_events);
                for (node, name) in batch {
                    if self.dom.node(node).is_none() {
                        continue;
                    }
                    let mut event = browser_js::DomEvent::new(name);
                    event.bubbles = false;
                    event.cancelable = false;
                    event.target = node;
                    let _ = self.dispatch_js_event_queued(node, &event);
                    dispatched = true;
                }
                let mse_batch = std::mem::take(&mut self.mse.pending_events);
                for event in mse_batch {
                    self.dispatch_mse_event(event);
                    dispatched = true;
                }
                self.mse.process_pending();
                self.sync_mse_media_state();
                self.emit_media_commands(events);
            }
            self.dispatching_media_events = false;
            if rounds >= 32 {
                self.pending_media_dom_events.clear();
                self.mse.pending_events.clear();
            }
        }
        self.mse.process_pending();
        self.sync_mse_media_state();
        self.emit_media_commands(events);
        self.sync_media_layout(events);
        dispatched
    }

    fn emit_media_commands(&mut self, events: &mut Vec<EngineToUi>) {
        for (media_id, command) in std::mem::take(&mut self.pending_media_commands) {
            events.push(EngineToUi::MediaCommand {
                tab_id: self.tab_id,
                media_id,
                command,
            });
        }
        for (media_id, command) in std::mem::take(&mut self.mse.pending_commands) {
            events.push(EngineToUi::MediaCommand {
                tab_id: self.tab_id,
                media_id,
                command,
            });
        }
    }

    fn dispatch_mse_event(&mut self, event: crate::mse::MsePendingEvent) {
        let result = self
            .with_js_host(|js, host| js.mse_event(event.source_id, event.sb_id, event.name, host));
        if let Some(Err(error)) = result {
            self.note_js_error_with_context(error, "mse event");
        }
    }

    /// Propagate MediaSource duration / end-of-stream errors to the attached
    /// media element's DOM-visible state.
    fn sync_mse_media_state(&mut self) {
        type MseMediaUpdate = (NodeId, Option<f64>, Option<String>, u32, u32);
        let mut updates: Vec<MseMediaUpdate> = Vec::new();
        let source_ids: Vec<u64> = self.mse.sources.keys().copied().collect();
        for sid in source_ids {
            let Some(source) = self.mse.sources.get_mut(&sid) else {
                continue;
            };
            let Some(media_id) = source.attached_media_id else {
                continue;
            };
            let Some(&node) = self.media_nodes.get(&media_id) else {
                continue;
            };
            let duration = source.duration.filter(|d| d.is_finite() && *d >= 0.0);
            let error = source.end_error.take();
            let width = source
                .buffers
                .iter()
                .map(|sb| sb.init_width)
                .max()
                .unwrap_or(0);
            let height = source
                .buffers
                .iter()
                .map(|sb| sb.init_height)
                .max()
                .unwrap_or(0);
            if duration.is_some() || error.is_some() || (width > 0 && height > 0) {
                updates.push((node, duration, error, width, height));
            }
        }
        for (node, duration, error, width, height) in updates {
            let Some(state) = self.media_states.get_mut(&node) else {
                continue;
            };
            if state.width == 0 && state.height == 0 && width > 0 && height > 0 {
                state.width = width;
                state.height = height;
                self.dom.bump_generation();
                self.display_list_valid = false;
            }
            if let Some(duration) = duration
                && (!state.duration.is_finite()
                    || (state.duration == 0.0 && (state.duration - duration).abs() > 1e-6))
            {
                state.duration = duration;
                self.pending_media_dom_events.push((node, "durationchange"));
            }
            if let Some(error) = error {
                let code = match error.as_str() {
                    "network" => 2,
                    "decode" => 3,
                    _ => 4,
                };
                if state.error_code == 0 {
                    state.error_code = code;
                    state.error_message = format!("MediaSource endOfStream error: {error}");
                    state.ready_state = HAVE_NOTHING;
                    state.network_state = NETWORK_NO_SOURCE;
                    state.paused = true;
                    state.playing = false;
                    state.seeking = false;
                    self.pending_media_dom_events.push((node, "error"));
                }
            }
        }
    }

    fn sync_media_layout(&mut self, events: &mut Vec<EngineToUi>) {
        if self.media_states.is_empty() {
            return;
        }
        let viewport = self.viewport;
        let zoom = self.zoom;
        let scroll = self.scroll;
        let tab_visible = self.visible && !self.suspended;
        let visual_viewport = browser_layout::VisualViewport::root(scroll);
        let nodes: Vec<NodeId> = self.media_states.keys().copied().collect();
        for node in nodes {
            let Some((media_id, kind, error_code, ready_state, last)) =
                self.media_states.get(&node).map(|state| {
                    (
                        state.media_id,
                        state.kind,
                        state.error_code,
                        state.ready_state,
                        state.last_layout,
                    )
                })
            else {
                continue;
            };
            if kind != MediaKind::Video {
                continue;
            }
            let rect = if tab_visible
                && error_code == 0
                && ready_state >= HAVE_METADATA
                && self.dom.is_connected(node)
                && self.media_node_painted(node)
            {
                // Use visual bounds (inner scroll, CSS transforms, sticky and
                // fixed translations) rather than the bare layout rect, then
                // map root content coordinates to page-viewport logical px.
                self.layout
                    .node_visual_bounds(node, visual_viewport)
                    .map(|r| {
                        Rect::new(
                            (r.x - scroll.x) * zoom,
                            (r.y - scroll.y) * zoom,
                            r.width * zoom,
                            r.height * zoom,
                        )
                    })
            } else {
                None
            };
            let rect = rect.map(sanitize_layout_rect).unwrap_or(Rect::ZERO);
            let visible = rect.width > 0.0
                && rect.height > 0.0
                && rect.x + rect.width > 0.0
                && rect.y + rect.height > 0.0
                && rect.x < viewport.width
                && rect.y < viewport.height;
            let key = (rect, visible);
            if last == Some(key) {
                continue;
            }
            if let Some(state) = self.media_states.get_mut(&node) {
                state.last_layout = Some(key);
            }
            events.push(EngineToUi::MediaLayout {
                tab_id: self.tab_id,
                media_id,
                rect,
                visible,
            });
        }
    }

    /// Whether the media element's own style and ancestor opacity let it paint.
    /// `display: none` is already handled by `node_visual_bounds` returning
    /// `None`; `visibility: hidden`/`collapse` and `opacity: 0` must hide the
    /// native overlay because it is painted above the page.
    fn media_node_painted(&self, node: NodeId) -> bool {
        if !self.styles.get(node).is_some_and(|style| {
            matches!(style.visibility(), browser_css::Visibility::Visible) && style.opacity() > 0.0
        }) {
            return false;
        }
        let mut current = self.dom.parent(node);
        let mut guard = 0usize;
        while let Some(ancestor) = current {
            guard += 1;
            if guard > 2048 || ancestor == NodeId::ROOT {
                break;
            }
            if self
                .styles
                .get(ancestor)
                .is_some_and(|style| style.opacity() <= 0.0)
            {
                return false;
            }
            current = self.dom.parent(ancestor);
        }
        true
    }
}

fn sanitize_layout_rect(rect: Rect) -> Rect {
    let clamp = |value: f32| {
        if value.is_finite() {
            value.clamp(-1_000_000.0, 1_000_000.0)
        } else {
            0.0
        }
    };
    Rect::new(
        clamp(rect.x),
        clamp(rect.y),
        clamp(rect.width).max(0.0),
        clamp(rect.height).max(0.0),
    )
}

/// Intrinsic video size for the layout [`browser_layout::ImageResolver`].
pub(crate) fn media_dimensions(state: &MediaElementState) -> Option<Size> {
    if state.kind == MediaKind::Video && state.width > 0 && state.height > 0 {
        Some(Size::new(state.width as f32, state.height as f32))
    } else {
        None
    }
}
