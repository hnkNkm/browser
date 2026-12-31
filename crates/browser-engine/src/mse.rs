//! Media Source Extensions (MSE) engine state and fragmented MP4 parser.
//!
//! The engine owns the MediaSource/SourceBuffer state exposed to JavaScript,
//! copies appended bytes out of QuickJS, parses fragmented MP4 boxes
//! (`ftyp`/`moov` init segments and `moof`/`mdat` media fragments) and sends
//! init/media segments to the main-thread platform media service as plain
//! [`MediaCommand`] IPC. The platform serves them to AVPlayer through an
//! internal HLS playlist; see `docs/adr/0010-mse-media-source.md`.
//!
//! Only H.264/AAC fragmented MP4 is accepted. WebM/VP9/AV1/Opus and unknown
//! codecs are rejected up front by `MediaCapabilities::is_mse_type_supported`.

use browser_common::media::{MediaCapabilities, MediaCommand, MediaKind, MseStreamKind};
use rustc_hash::FxHashMap;

/// Maximum bytes accepted by a single `appendBuffer()` call.
pub(crate) const MAX_APPEND_BYTES: usize = 64 * 1024 * 1024;
/// Maximum aggregate segment bytes retained per MediaSource.
pub(crate) const MAX_SOURCE_BYTES: usize = 256 * 1024 * 1024;
/// Maximum segments per SourceBuffer.
pub(crate) const MAX_SEGMENTS: usize = 20_000;
/// Maximum tracks in an init segment.
pub(crate) const MAX_TRACKS: usize = 8;
/// Maximum buffered incomplete box bytes per SourceBuffer.
const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;

/// `MediaSource.readyState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MseReadyState {
    Closed,
    Open,
    Ended,
}

impl MseReadyState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open => "open",
            Self::Ended => "ended",
        }
    }
}

/// `SourceBuffer.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MseMode {
    Segments,
    Sequence,
}

impl MseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Segments => "segments",
            Self::Sequence => "sequence",
        }
    }
}

/// Event queued for the JS MediaSource/SourceBuffer objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MsePendingEvent {
    pub source_id: u64,
    pub sb_id: Option<u64>,
    pub name: &'static str,
}

/// Parsed segment metadata kept for `buffered`/`remove`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SegmentMeta {
    pub start_ms: u64,
    pub duration_ms: u64,
    pub bytes_len: usize,
}

impl SegmentMeta {
    fn end_ms(self) -> u64 {
        self.start_ms.saturating_add(self.duration_ms)
    }
}

/// Pending SourceBuffer operation processed by the engine flush loop.
#[derive(Debug)]
pub(crate) enum PendingSbOp {
    Append(Vec<u8>),
    Remove { start_ms: u64, end_ms: u64 },
}

/// Per-SourceBuffer state.
pub(crate) struct MseSourceBuffer {
    pub id: u64,
    pub mime_type: String,
    pub mode: MseMode,
    pub updating: bool,
    pub removed: bool,
    pub parser: Mp4Parser,
    pub role: Option<MseStreamKind>,
    pub init_sent: bool,
    pub pending: Option<PendingSbOp>,
    pub segments: Vec<SegmentMeta>,
    pub buffered: Vec<(f64, f64)>,
    pub total_bytes: usize,
    pub init_width: u32,
    pub init_height: u32,
    pub init_duration_ms: Option<u64>,
    pub timestamp_offset: f64,
    pub append_window_start: f64,
    pub append_window_end: f64,
}

/// Per-MediaSource state.
pub(crate) struct MseSource {
    pub ready_state: MseReadyState,
    pub duration: Option<f64>,
    pub buffers: Vec<MseSourceBuffer>,
    pub attached_media_id: Option<u64>,
    pub media_kind: Option<MediaKind>,
    pub end_error: Option<String>,
    pub segment_bytes: usize,
}

/// All MSE state owned by a [`crate::page::PageEngine`].
pub(crate) struct MseState {
    pub sources: FxHashMap<u64, MseSource>,
    pub blob_urls: FxHashMap<String, u64>,
    pub next_source_id: u64,
    pub next_sb_id: u64,
    pub next_blob_id: u64,
    pub pending_events: Vec<MsePendingEvent>,
    pub pending_commands: Vec<(u64, MediaCommand)>,
}

impl Default for MseState {
    fn default() -> Self {
        Self::new()
    }
}

impl MseState {
    pub fn new() -> Self {
        Self {
            sources: FxHashMap::default(),
            blob_urls: FxHashMap::default(),
            next_source_id: 1,
            next_sb_id: 1,
            next_blob_id: 1,
            pending_events: Vec::new(),
            pending_commands: Vec::new(),
        }
    }

    pub fn has_pending_work(&self) -> bool {
        !self.pending_events.is_empty()
            || !self.pending_commands.is_empty()
            || self
                .sources
                .values()
                .any(|source| source.buffers.iter().any(|sb| sb.pending.is_some()))
    }

    pub fn clear(&mut self) {
        self.sources.clear();
        self.blob_urls.clear();
        self.pending_events.clear();
        self.pending_commands.clear();
    }

    pub fn purge_commands_for(&mut self, media_id: u64) {
        self.pending_commands.retain(|(id, _)| *id != media_id);
    }

    pub fn create_source(&mut self) -> u64 {
        let id = self.next_source_id.max(1);
        self.next_source_id = id.wrapping_add(1).max(1);
        self.sources.insert(
            id,
            MseSource {
                ready_state: MseReadyState::Closed,
                duration: None,
                buffers: Vec::new(),
                attached_media_id: None,
                media_kind: None,
                end_error: None,
                segment_bytes: 0,
            },
        );
        id
    }

    pub fn create_object_url(&mut self, source_id: u64) -> Option<String> {
        if !self.sources.contains_key(&source_id) {
            return None;
        }
        let seq = self.next_blob_id.max(1);
        self.next_blob_id = seq.wrapping_add(1).max(1);
        let url = format!("blob:browser-mse/{source_id}-{seq}");
        self.blob_urls.insert(url.clone(), source_id);
        Some(url)
    }

    pub fn revoke_object_url(&mut self, url: &str) {
        self.blob_urls.remove(url);
    }

    pub fn lookup_blob_url(&self, url: &str) -> Option<u64> {
        self.blob_urls.get(url).copied()
    }

    pub fn attach_source(&mut self, source_id: u64, media_id: u64, kind: MediaKind) {
        let Some(source) = self.sources.get_mut(&source_id) else {
            return;
        };
        source.attached_media_id = Some(media_id);
        source.media_kind = Some(kind);
        if source.ready_state == MseReadyState::Closed {
            source.ready_state = MseReadyState::Open;
            source.duration = None;
            source.end_error = None;
            self.pending_events.push(MsePendingEvent {
                source_id,
                sb_id: None,
                name: "sourceopen",
            });
        }
    }

    pub fn detach_source(&mut self, source_id: u64, media_id: u64) {
        let Some(source) = self.sources.get_mut(&source_id) else {
            return;
        };
        if source.attached_media_id != Some(media_id) {
            return;
        }
        source.attached_media_id = None;
        source.media_kind = None;
        for sb in &mut source.buffers {
            sb.removed = true;
            sb.updating = false;
            sb.pending = None;
        }
        source.buffers.clear();
        source.segment_bytes = 0;
        if source.ready_state != MseReadyState::Closed {
            source.ready_state = MseReadyState::Closed;
            source.duration = None;
            source.end_error = None;
            self.pending_events.push(MsePendingEvent {
                source_id,
                sb_id: None,
                name: "sourceclose",
            });
        }
    }

    fn find_source_mut(&mut self, source_id: u64) -> Option<&mut MseSource> {
        self.sources.get_mut(&source_id)
    }

    fn sb_location(&self, sb_id: u64) -> Option<(u64, usize)> {
        for (sid, source) in &self.sources {
            if let Some(idx) = source.buffers.iter().position(|sb| sb.id == sb_id) {
                return Some((*sid, idx));
            }
        }
        None
    }

    pub fn source_property(&self, source_id: u64, name: &str) -> Option<String> {
        let source = self.sources.get(&source_id)?;
        let value = match name {
            "readyState" => source.ready_state.as_str().to_string(),
            "duration" => match source.duration {
                Some(d) if d.is_finite() => format!("{d}"),
                Some(_) => "Infinity".to_string(),
                None => "NaN".to_string(),
            },
            _ => return None,
        };
        Some(value)
    }

    pub fn set_duration(&mut self, source_id: u64, duration: f64) -> Result<(), &'static str> {
        if duration.is_nan() || duration < 0.0 {
            return Err("type");
        }
        let Some(source) = self.find_source_mut(source_id) else {
            return Err("invalid_state");
        };
        if source.ready_state == MseReadyState::Closed {
            return Err("invalid_state");
        }
        if source.buffers.iter().any(|sb| sb.updating) {
            return Err("invalid_state");
        }
        source.duration = Some(duration);
        Ok(())
    }

    pub fn add_source_buffer(
        &mut self,
        source_id: u64,
        media_type: &str,
        capabilities: MediaCapabilities,
    ) -> Result<u64, &'static str> {
        if !capabilities.is_mse_type_supported(media_type) {
            return Err("not_supported");
        }
        let role = mime_role(media_type).ok_or("not_supported")?;
        let Some(source) = self.sources.get_mut(&source_id) else {
            return Err("invalid_state");
        };
        if source.ready_state != MseReadyState::Open {
            return Err("invalid_state");
        }
        if source.buffers.iter().any(|sb| {
            !sb.removed
                && sb
                    .role
                    .is_some_and(|existing| roles_conflict(existing, role))
        }) {
            return Err("not_supported");
        }
        let sb_id = self.next_sb_id.max(1);
        self.next_sb_id = sb_id.wrapping_add(1).max(1);
        source.buffers.push(MseSourceBuffer {
            id: sb_id,
            mime_type: media_type.to_string(),
            mode: MseMode::Segments,
            updating: false,
            removed: false,
            parser: Mp4Parser::new(),
            role: Some(role),
            init_sent: false,
            pending: None,
            segments: Vec::new(),
            buffered: Vec::new(),
            total_bytes: 0,
            init_width: 0,
            init_height: 0,
            init_duration_ms: None,
            timestamp_offset: 0.0,
            append_window_start: 0.0,
            append_window_end: f64::INFINITY,
        });
        Ok(sb_id)
    }

    pub fn remove_source_buffer(&mut self, source_id: u64, sb_id: u64) -> bool {
        let Some(source) = self.sources.get_mut(&source_id) else {
            return false;
        };
        let Some(idx) = source.buffers.iter().position(|sb| sb.id == sb_id) else {
            return false;
        };
        let sb = source.buffers.remove(idx);
        source.segment_bytes = source.segment_bytes.saturating_sub(sb.total_bytes);
        if let Some(role) = sb.role
            && let Some(media_id) = source.attached_media_id
        {
            self.pending_commands.push((
                media_id,
                MediaCommand::MseRemove {
                    stream: role,
                    start_ms: 0,
                    end_ms: u64::MAX,
                },
            ));
        }
        true
    }

    pub fn end_of_stream(
        &mut self,
        source_id: u64,
        error: Option<String>,
    ) -> Result<(), &'static str> {
        let media_id = {
            let Some(source) = self.find_source_mut(source_id) else {
                return Err("invalid_state");
            };
            if source.ready_state != MseReadyState::Open {
                return Err("invalid_state");
            }
            source.ready_state = MseReadyState::Ended;
            source.end_error = error.clone();
            if source.duration.is_none() {
                let max_end = source
                    .buffers
                    .iter()
                    .flat_map(|sb| sb.segments.iter())
                    .map(|seg| seg.end_ms())
                    .max()
                    .unwrap_or(0);
                let init_duration = source
                    .buffers
                    .iter()
                    .filter_map(|sb| sb.init_duration_ms)
                    .max()
                    .unwrap_or(0);
                let duration_ms = max_end.max(init_duration);
                if duration_ms > 0 {
                    source.duration = Some(duration_ms as f64 / 1000.0);
                }
            }
            source.attached_media_id
        };
        self.pending_events.push(MsePendingEvent {
            source_id,
            sb_id: None,
            name: "sourceended",
        });
        if let Some(media_id) = media_id {
            self.pending_commands
                .push((media_id, MediaCommand::MseEnd { error }));
        }
        Ok(())
    }

    pub fn sb_property(&self, sb_id: u64, name: &str) -> Option<String> {
        let (sid, idx) = self.sb_location(sb_id)?;
        let source = self.sources.get(&sid)?;
        let sb = source.buffers.get(idx)?;
        let value = match name {
            "updating" => sb.updating.to_string(),
            "mode" => sb.mode.as_str().to_string(),
            "type" => sb.mime_type.clone(),
            "buffered" => format_ranges(&sb.buffered),
            "timestampOffset" => format!("{}", sb.timestamp_offset),
            "appendWindowStart" => format!("{}", sb.append_window_start),
            "appendWindowEnd" => {
                if sb.append_window_end.is_infinite() {
                    "Infinity".to_string()
                } else {
                    format!("{}", sb.append_window_end)
                }
            }
            _ => return None,
        };
        Some(value)
    }

    pub fn sb_buffered(&self, sb_id: u64) -> Vec<f64> {
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Vec::new();
        };
        let Some(sb) = self
            .sources
            .get(&sid)
            .and_then(|source| source.buffers.get(idx))
        else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(sb.buffered.len() * 2);
        for (start, end) in &sb.buffered {
            out.push(*start);
            out.push(*end);
        }
        out
    }

    pub fn sb_set_timestamp_offset(&mut self, sb_id: u64, offset: f64) -> Result<(), &'static str> {
        if !offset.is_finite() {
            return Err("type");
        }
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state == MseReadyState::Closed {
            return Err("invalid_state");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        if sb.updating {
            return Err("invalid_state");
        }
        sb.timestamp_offset = offset;
        sb.parser
            .set_timestamp_offset_ms((offset * 1000.0).round() as i64);
        Ok(())
    }

    pub fn sb_set_append_window(
        &mut self,
        sb_id: u64,
        start: f64,
        end: f64,
    ) -> Result<(), &'static str> {
        if !start.is_finite() || start < 0.0 || end.is_nan() || end < start {
            return Err("type");
        }
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state == MseReadyState::Closed {
            return Err("invalid_state");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        if sb.updating {
            return Err("invalid_state");
        }
        sb.append_window_start = start;
        sb.append_window_end = end;
        Ok(())
    }

    pub fn sb_set_mode(&mut self, sb_id: u64, mode: &str) -> Result<(), &'static str> {
        let new_mode = match mode {
            "segments" => MseMode::Segments,
            "sequence" => MseMode::Sequence,
            _ => return Err("type"),
        };
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state == MseReadyState::Closed {
            return Err("invalid_state");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        if sb.updating {
            return Err("invalid_state");
        }
        sb.mode = new_mode;
        let buffered_end = sb
            .segments
            .iter()
            .map(|seg| seg.end_ms())
            .max()
            .unwrap_or(0);
        sb.parser
            .set_sequence_mode(new_mode == MseMode::Sequence, buffered_end);
        Ok(())
    }

    pub fn sb_append(&mut self, sb_id: u64, bytes: Vec<u8>) -> Result<(), &'static str> {
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state != MseReadyState::Open {
            return Err("invalid_state");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        if sb.updating {
            return Err("invalid_state");
        }
        if bytes.len() > MAX_APPEND_BYTES
            || source.segment_bytes.saturating_add(bytes.len()) > MAX_SOURCE_BYTES
        {
            return Err("quota");
        }
        sb.pending = Some(PendingSbOp::Append(bytes));
        sb.updating = true;
        Ok(())
    }

    pub fn sb_remove(&mut self, sb_id: u64, start: f64, end: f64) -> Result<(), &'static str> {
        if !start.is_finite() || start < 0.0 || end.is_nan() || end <= start {
            return Err("type");
        }
        let start_ms = (start * 1000.0).round().clamp(0.0, u64::MAX as f64) as u64;
        let end_ms = if end.is_infinite() {
            u64::MAX
        } else {
            (end * 1000.0).round().clamp(0.0, u64::MAX as f64) as u64
        };
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state != MseReadyState::Open {
            return Err("invalid_state");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        if sb.updating {
            return Err("invalid_state");
        }
        sb.pending = Some(PendingSbOp::Remove { start_ms, end_ms });
        sb.updating = true;
        Ok(())
    }

    pub fn sb_abort(&mut self, sb_id: u64) -> Result<(), &'static str> {
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state == MseReadyState::Closed {
            return Err("invalid_state");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        let was_updating = sb.updating;
        sb.pending = None;
        sb.updating = false;
        sb.parser.reset_partial();
        if was_updating {
            self.pending_events.push(MsePendingEvent {
                source_id: sid,
                sb_id: Some(sb_id),
                name: "abort",
            });
            self.pending_events.push(MsePendingEvent {
                source_id: sid,
                sb_id: Some(sb_id),
                name: "updateend",
            });
        }
        Ok(())
    }

    pub fn sb_change_type(
        &mut self,
        sb_id: u64,
        media_type: &str,
        capabilities: MediaCapabilities,
    ) -> Result<(), &'static str> {
        if !capabilities.is_mse_type_supported(media_type) {
            return Err("not_supported");
        }
        let new_role = mime_role(media_type).ok_or("not_supported")?;
        let Some((sid, idx)) = self.sb_location(sb_id) else {
            return Err("invalid_state");
        };
        let Some(source) = self.sources.get_mut(&sid) else {
            return Err("invalid_state");
        };
        if source.ready_state == MseReadyState::Closed {
            return Err("invalid_state");
        }
        if source.buffers.iter().enumerate().any(|(i, sb)| {
            i != idx && !sb.removed && sb.role.is_some_and(|role| roles_conflict(role, new_role))
        }) {
            return Err("not_supported");
        }
        let Some(sb) = source.buffers.get_mut(idx) else {
            return Err("invalid_state");
        };
        if sb.updating {
            return Err("invalid_state");
        }
        sb.mime_type = media_type.to_string();
        if sb.role != Some(new_role) {
            sb.role = Some(new_role);
            sb.init_sent = false;
        }
        Ok(())
    }

    /// Process every queued SourceBuffer operation once. New operations queued
    /// by event listeners are handled by a later flush round.
    pub fn process_pending(&mut self) {
        let mut source_ids: Vec<u64> = self.sources.keys().copied().collect();
        source_ids.sort_unstable();
        let mut generated: Vec<(u64, MediaCommand)> = Vec::new();
        for sid in source_ids {
            let sb_ids: Vec<u64> = self
                .sources
                .get(&sid)
                .map(|source| source.buffers.iter().map(|sb| sb.id).collect())
                .unwrap_or_default();
            for sbid in sb_ids {
                let op = self
                    .sources
                    .get_mut(&sid)
                    .and_then(|source| source.buffers.iter_mut().find(|sb| sb.id == sbid))
                    .and_then(|sb| sb.pending.take());
                let Some(op) = op else {
                    continue;
                };
                match op {
                    PendingSbOp::Append(bytes) => {
                        generated.extend(self.process_append(sid, sbid, bytes));
                    }
                    PendingSbOp::Remove { start_ms, end_ms } => {
                        generated.extend(self.process_remove(sid, sbid, start_ms, end_ms));
                    }
                }
            }
        }
        if !generated.is_empty() {
            generated.append(&mut self.pending_commands);
            self.pending_commands = generated;
        }
    }

    fn process_append(
        &mut self,
        source_id: u64,
        sb_id: u64,
        bytes: Vec<u8>,
    ) -> Vec<(u64, MediaCommand)> {
        let mut commands: Vec<(u64, MediaCommand)> = Vec::new();
        let mut events: Vec<MsePendingEvent> = Vec::new();
        let mut error: Option<String> = None;
        {
            let Some(source) = self.sources.get_mut(&source_id) else {
                return Vec::new();
            };
            let Some(idx) = source.buffers.iter().position(|sb| sb.id == sb_id) else {
                return Vec::new();
            };
            let other_roles: Vec<MseStreamKind> = source
                .buffers
                .iter()
                .enumerate()
                .filter(|(i, sb)| *i != idx && !sb.removed)
                .filter_map(|(_, sb)| sb.role)
                .collect();
            let media_id = source.attached_media_id;
            let sb = &mut source.buffers[idx];
            match sb.parser.append(&bytes) {
                Ok(units) => {
                    for unit in units {
                        match unit {
                            ParsedUnit::Init(info) => {
                                let has_video = info.has_video();
                                let has_audio = info.has_audio();
                                sb.init_width = info.width;
                                sb.init_height = info.height;
                                sb.init_duration_ms = info.duration_ms;
                                let role = role_from_tracks(has_video, has_audio);
                                if other_roles
                                    .iter()
                                    .any(|existing| roles_conflict(*existing, role))
                                {
                                    error = Some("conflicting track layout".to_string());
                                    break;
                                }
                                sb.role = Some(role);
                                sb.init_sent = true;
                                if let Some(media_id) = media_id {
                                    commands.push((
                                        media_id,
                                        MediaCommand::MseInit {
                                            stream: role,
                                            data: info.bytes,
                                            has_video,
                                            has_audio,
                                            codecs: extract_codecs(&sb.mime_type),
                                        },
                                    ));
                                }
                            }
                            ParsedUnit::Segment(segment) => {
                                let Some(role) = sb.role else {
                                    error = Some("media segment before init segment".to_string());
                                    break;
                                };
                                let window_start_ms = (sb.append_window_start * 1000.0)
                                    .round()
                                    .clamp(0.0, u64::MAX as f64)
                                    as u64;
                                let window_end_ms = if sb.append_window_end.is_infinite() {
                                    u64::MAX
                                } else {
                                    (sb.append_window_end * 1000.0)
                                        .round()
                                        .clamp(0.0, u64::MAX as f64)
                                        as u64
                                };
                                let seg_end = segment.start_ms.saturating_add(segment.duration_ms);
                                if seg_end <= window_start_ms || segment.start_ms >= window_end_ms {
                                    continue;
                                }
                                if sb.segments.len() >= MAX_SEGMENTS {
                                    error = Some("too many buffered segments".to_string());
                                    break;
                                }
                                let bytes_len = segment.bytes.len();
                                source.segment_bytes =
                                    source.segment_bytes.saturating_add(bytes_len);
                                sb.total_bytes = sb.total_bytes.saturating_add(bytes_len);
                                sb.segments.push(SegmentMeta {
                                    start_ms: segment.start_ms,
                                    duration_ms: segment.duration_ms,
                                    bytes_len,
                                });
                                recompute_buffered(sb);
                                if let Some(media_id) = media_id {
                                    commands.push((
                                        media_id,
                                        MediaCommand::MseAppend {
                                            stream: role,
                                            data: segment.bytes,
                                            start_ms: segment.start_ms,
                                            duration_ms: segment.duration_ms,
                                        },
                                    ));
                                }
                            }
                        }
                    }
                    if let Some(message) = error {
                        sb.parser.reset_partial();
                        events.push(MsePendingEvent {
                            source_id,
                            sb_id: Some(sb_id),
                            name: "error",
                        });
                        let _ = message;
                        sb.updating = false;
                        events.push(MsePendingEvent {
                            source_id,
                            sb_id: Some(sb_id),
                            name: "updateend",
                        });
                    } else {
                        sb.updating = false;
                        events.push(MsePendingEvent {
                            source_id,
                            sb_id: Some(sb_id),
                            name: "updateend",
                        });
                    }
                }
                Err(_message) => {
                    sb.parser.reset_partial();
                    sb.updating = false;
                    events.push(MsePendingEvent {
                        source_id,
                        sb_id: Some(sb_id),
                        name: "error",
                    });
                    events.push(MsePendingEvent {
                        source_id,
                        sb_id: Some(sb_id),
                        name: "updateend",
                    });
                }
            }
        }
        self.pending_events.extend(events);
        commands
    }

    fn process_remove(
        &mut self,
        source_id: u64,
        sb_id: u64,
        start_ms: u64,
        end_ms: u64,
    ) -> Vec<(u64, MediaCommand)> {
        let mut commands: Vec<(u64, MediaCommand)> = Vec::new();
        let mut events: Vec<MsePendingEvent> = Vec::new();
        {
            let Some(source) = self.sources.get_mut(&source_id) else {
                return Vec::new();
            };
            let Some(sb) = source.buffers.iter_mut().find(|sb| sb.id == sb_id) else {
                return Vec::new();
            };
            let before = sb.segments.len();
            let mut removed_bytes = 0usize;
            sb.segments.retain(|seg| {
                let seg_end = seg.end_ms();
                let overlap = seg.start_ms < end_ms && seg_end > start_ms;
                if overlap {
                    removed_bytes = removed_bytes.saturating_add(seg.bytes_len);
                    false
                } else {
                    true
                }
            });
            if sb.segments.len() != before {
                source.segment_bytes = source.segment_bytes.saturating_sub(removed_bytes);
                sb.total_bytes = sb.total_bytes.saturating_sub(removed_bytes);
                recompute_buffered(sb);
            }
            if let (Some(media_id), Some(role)) = (source.attached_media_id, sb.role) {
                commands.push((
                    media_id,
                    MediaCommand::MseRemove {
                        stream: role,
                        start_ms,
                        end_ms,
                    },
                ));
            }
            sb.updating = false;
            events.push(MsePendingEvent {
                source_id,
                sb_id: Some(sb_id),
                name: "updateend",
            });
        }
        self.pending_events.extend(events);
        commands
    }

    /// Merged buffered ranges (seconds) across all SourceBuffers of a source.
    pub fn media_buffered_ranges(&self, source_id: u64) -> Vec<(f64, f64)> {
        let Some(source) = self.sources.get(&source_id) else {
            return Vec::new();
        };
        let mut ranges: Vec<(f64, f64)> = source
            .buffers
            .iter()
            .flat_map(|sb| sb.buffered.iter().copied())
            .collect();
        merge_ranges(&mut ranges);
        ranges
    }
}

fn roles_conflict(a: MseStreamKind, b: MseStreamKind) -> bool {
    match (a, b) {
        (MseStreamKind::Muxed, _) | (_, MseStreamKind::Muxed) => true,
        (x, y) => x == y,
    }
}

fn extract_codecs(media_type: &str) -> String {
    for part in media_type.split(';').skip(1) {
        let part = part.trim();
        if part.len() >= 7 && part[..7].eq_ignore_ascii_case("codecs=") {
            return part[7..]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_string();
        }
    }
    String::new()
}

fn role_from_tracks(has_video: bool, has_audio: bool) -> MseStreamKind {
    match (has_video, has_audio) {
        (true, true) => MseStreamKind::Muxed,
        (true, false) => MseStreamKind::Video,
        _ => MseStreamKind::Audio,
    }
}

/// Initial stream role implied by the MIME type. The init segment's actual
/// track layout is validated when it is parsed.
fn mime_role(media_type: &str) -> Option<MseStreamKind> {
    let lower = media_type.to_ascii_lowercase();
    let mime = lower.split(';').next().unwrap_or("").trim();
    if mime == "audio/mp4" {
        return Some(MseStreamKind::Audio);
    }
    if mime == "video/mp4" {
        let has_audio = lower.split(';').skip(1).any(|part| {
            part.trim_start()
                .to_ascii_lowercase()
                .starts_with("codecs=")
                && part.contains("mp4a")
        });
        return Some(if has_audio {
            MseStreamKind::Muxed
        } else {
            MseStreamKind::Video
        });
    }
    None
}

fn recompute_buffered(sb: &mut MseSourceBuffer) {
    let mut ranges: Vec<(f64, f64)> = sb
        .segments
        .iter()
        .map(|seg| (seg.start_ms as f64 / 1000.0, seg.end_ms() as f64 / 1000.0))
        .collect();
    merge_ranges(&mut ranges);
    sb.buffered = ranges;
}

fn merge_ranges(ranges: &mut Vec<(f64, f64)>) {
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges.drain(..) {
        if end <= start {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && start <= last.1 + 0.001
        {
            if end > last.1 {
                last.1 = end;
            }
            continue;
        }
        merged.push((start, end));
    }
    *ranges = merged;
}

fn format_ranges(ranges: &[(f64, f64)]) -> String {
    let mut out = String::new();
    for (i, (start, end)) in ranges.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{start},{end}");
    }
    out
}

// ---------------------------------------------------------------------------
// Fragmented MP4 parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone)]
pub(crate) struct TrackInfo {
    pub id: u32,
    pub kind: TrackKind,
    pub timescale: u32,
    pub default_sample_duration: u32,
}

#[derive(Debug, Clone)]
struct InitState {
    tracks: Vec<TrackInfo>,
    duration_ms: Option<u64>,
    width: u32,
    height: u32,
}

/// Complete init segment emitted by the parser.
pub(crate) struct InitInfo {
    pub bytes: Vec<u8>,
    pub tracks: Vec<TrackInfo>,
    pub duration_ms: Option<u64>,
    pub width: u32,
    pub height: u32,
}

impl InitInfo {
    pub fn has_video(&self) -> bool {
        self.tracks
            .iter()
            .any(|track| track.kind == TrackKind::Video)
    }

    pub fn has_audio(&self) -> bool {
        self.tracks
            .iter()
            .any(|track| track.kind == TrackKind::Audio)
    }
}

/// Complete media fragment emitted by the parser.
pub(crate) struct ParsedSegment {
    pub bytes: Vec<u8>,
    pub start_ms: u64,
    pub duration_ms: u64,
}

pub(crate) enum ParsedUnit {
    Init(InitInfo),
    Segment(ParsedSegment),
}

#[derive(Debug)]
struct TfdtPatch {
    value_offset: usize,
    version: u8,
    timescale: u32,
    start_ticks: u64,
}

struct PendingMoof {
    bytes: Vec<u8>,
    start_ms: u64,
    duration_ms: u64,
    patches: Vec<TfdtPatch>,
}

/// Streaming parser for one SourceBuffer's fragmented MP4 byte stream.
///
/// Arbitrary chunk boundaries are supported: incomplete boxes stay buffered
/// until their full bytes arrive. `moof` boxes are paired with the following
/// `mdat` before a media segment is emitted.
pub(crate) struct Mp4Parser {
    pending: Vec<u8>,
    init: Option<InitState>,
    pending_ftyp: Option<Vec<u8>>,
    pending_styp: Vec<u8>,
    pending_moof: Option<PendingMoof>,
    sequence_mode: bool,
    sequence_next_ms: Option<u64>,
    timestamp_offset_ms: i64,
}

impl Mp4Parser {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            init: None,
            pending_ftyp: None,
            pending_styp: Vec::new(),
            pending_moof: None,
            sequence_mode: false,
            sequence_next_ms: None,
            timestamp_offset_ms: 0,
        }
    }

    pub fn set_sequence_mode(&mut self, enabled: bool, buffered_end_ms: u64) {
        self.sequence_mode = enabled;
        self.sequence_next_ms = enabled.then_some(buffered_end_ms);
    }

    pub fn set_timestamp_offset_ms(&mut self, offset_ms: i64) {
        self.timestamp_offset_ms = offset_ms;
    }

    /// Reset incomplete box state (append error / abort). Already parsed init
    /// and sequence timeline state are kept.
    pub fn reset_partial(&mut self) {
        self.pending.clear();
        self.pending_ftyp = None;
        self.pending_styp.clear();
        self.pending_moof = None;
    }

    pub fn append(&mut self, data: &[u8]) -> Result<Vec<ParsedUnit>, String> {
        if self.pending.len().saturating_add(data.len()) > MAX_PENDING_BYTES {
            return Err("pending append data exceeds limit".to_string());
        }
        self.pending.extend_from_slice(data);
        let mut units = Vec::new();
        let mut offset = 0usize;
        loop {
            let remaining = &self.pending[offset..];
            if remaining.len() < 8 {
                break;
            }
            let size32 = read_u32(remaining, 0).ok_or("truncated box header")?;
            let typ = [remaining[4], remaining[5], remaining[6], remaining[7]];
            let (size, header) = match size32 {
                1 => {
                    if remaining.len() < 16 {
                        break;
                    }
                    (read_u64(remaining, 8).ok_or("truncated box size")?, 16usize)
                }
                0 => return Err("unsupported box size 0".to_string()),
                n => (u64::from(n), 8usize),
            };
            if size < header as u64 || size > MAX_PENDING_BYTES as u64 {
                return Err(format!("invalid box size {size}"));
            }
            let size = size as usize;
            if remaining.len() < size {
                break;
            }
            if matches!(
                &typ,
                b"sidx" | b"free" | b"skip" | b"emsg" | b"prft" | b"uuid" | b"udta"
            ) {
                offset += size;
                continue;
            }
            let box_bytes = remaining[..size].to_vec();
            match &typ {
                b"ftyp" => {
                    if self.pending_moof.is_some() {
                        return Err("ftyp inside media fragment".to_string());
                    }
                    self.pending_ftyp = Some(box_bytes);
                }
                b"styp" => {
                    if self.pending_moof.is_none() {
                        self.pending_styp = box_bytes;
                    }
                }
                b"moov" => {
                    if self.pending_moof.is_some() {
                        return Err("moov inside media fragment".to_string());
                    }
                    let ftyp = self.pending_ftyp.take();
                    let init = parse_moov(&box_bytes, ftyp)?;
                    let info = InitInfo {
                        bytes: init.bytes,
                        tracks: init.state.tracks.clone(),
                        duration_ms: init.state.duration_ms,
                        width: init.state.width,
                        height: init.state.height,
                    };
                    self.init = Some(init.state);
                    units.push(ParsedUnit::Init(info));
                }
                b"moof" => {
                    if self.pending_moof.is_some() {
                        return Err("moof without mdat".to_string());
                    }
                    let init = self.init.as_ref().ok_or("moof before init segment")?;
                    let parsed = parse_moof(&box_bytes, init)?;
                    self.pending_moof = Some(PendingMoof {
                        bytes: box_bytes,
                        start_ms: parsed.start_ms,
                        duration_ms: parsed.duration_ms,
                        patches: parsed.patches,
                    });
                }
                b"mdat" => {
                    let Some(mut moof) = self.pending_moof.take() else {
                        return Err("mdat without moof".to_string());
                    };
                    let mut start_ms = moof.start_ms;
                    let duration_ms = moof.duration_ms;
                    if self.sequence_mode {
                        let expected = self.sequence_next_ms.unwrap_or(0);
                        let delta_ms = i64::try_from(expected)
                            .ok()
                            .and_then(|e| i64::try_from(moof.start_ms).ok().map(|s| e - s))
                            .unwrap_or(0);
                        if delta_ms != 0 {
                            apply_tfdt_patches(&mut moof.bytes, &moof.patches, delta_ms)?;
                        }
                        start_ms = expected;
                        self.sequence_next_ms = Some(expected.saturating_add(duration_ms));
                    } else if self.timestamp_offset_ms != 0 {
                        apply_tfdt_patches(
                            &mut moof.bytes,
                            &moof.patches,
                            self.timestamp_offset_ms,
                        )?;
                        start_ms = u64::try_from(
                            i64::try_from(start_ms).unwrap_or(0) + self.timestamp_offset_ms,
                        )
                        .map_err(|_| "timestampOffset produced a negative time".to_string())?;
                    }
                    let styp = std::mem::take(&mut self.pending_styp);
                    let mut bytes =
                        Vec::with_capacity(styp.len() + moof.bytes.len() + box_bytes.len());
                    bytes.extend_from_slice(&styp);
                    bytes.extend_from_slice(&moof.bytes);
                    bytes.extend_from_slice(&box_bytes);
                    units.push(ParsedUnit::Segment(ParsedSegment {
                        bytes,
                        start_ms,
                        duration_ms,
                    }));
                }
                _ => {}
            }
            offset += size;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
        Ok(units)
    }
}

fn apply_tfdt_patches(
    moof_bytes: &mut [u8],
    patches: &[TfdtPatch],
    delta_ms: i64,
) -> Result<(), String> {
    for patch in patches {
        let delta_ticks = (i128::from(delta_ms) * i128::from(patch.timescale)) / 1000;
        let new_ticks = i128::from(patch.start_ticks) + delta_ticks;
        if new_ticks < 0 {
            return Err("sequence timeline underflow".to_string());
        }
        let offset = patch.value_offset;
        if patch.version == 1 {
            let value = u64::try_from(new_ticks).map_err(|_| "tfdt overflow".to_string())?;
            let slice = moof_bytes
                .get_mut(offset..offset + 8)
                .ok_or("tfdt out of bounds")?;
            slice.copy_from_slice(&value.to_be_bytes());
        } else {
            let value = u32::try_from(new_ticks).map_err(|_| "tfdt overflow".to_string())?;
            let slice = moof_bytes
                .get_mut(offset..offset + 4)
                .ok_or("tfdt out of bounds")?;
            slice.copy_from_slice(&value.to_be_bytes());
        }
    }
    Ok(())
}

struct ParsedInit {
    bytes: Vec<u8>,
    state: InitState,
}

fn parse_moov(moov_bytes: &[u8], ftyp: Option<Vec<u8>>) -> Result<ParsedInit, String> {
    let mut movie_timescale = 0u32;
    let mut movie_duration = 0u64;
    let mut mehd_duration: Option<u64> = None;
    let mut tracks: Vec<TrackInfo> = Vec::new();
    let mut trex_defaults: FxHashMap<u32, u32> = FxHashMap::default();
    let mut width = 0u32;
    let mut height = 0u32;
    let mut offset = 8usize;
    while let Some((start, typ, header, size)) = next_box(moov_bytes, offset, moov_bytes.len())? {
        let payload = &moov_bytes[start + header..start + size];
        match &typ {
            b"mvhd" => {
                let (ts, dur) = parse_mvhd(payload)?;
                if ts > 0 {
                    movie_timescale = ts;
                    movie_duration = dur;
                }
            }
            b"trak" => {
                if tracks.len() >= MAX_TRACKS {
                    return Err("too many tracks".to_string());
                }
                let (track, tw, th) = parse_trak(payload)?;
                if let Some(track) = track {
                    if track.kind == TrackKind::Video {
                        if width == 0 && tw > 0 {
                            width = tw;
                        }
                        if height == 0 && th > 0 {
                            height = th;
                        }
                    }
                    tracks.push(track);
                }
            }
            b"mvex" => {
                let mut inner = 0usize;
                while let Some((cs, ctyp, ch, csiz)) = next_box(payload, inner, payload.len())? {
                    let cpayload = &payload[cs + ch..cs + csiz];
                    match &ctyp {
                        b"trex" => {
                            if cpayload.len() >= 24 {
                                let track_id = read_u32(cpayload, 4).unwrap_or(0);
                                let default_duration = read_u32(cpayload, 12).unwrap_or(0);
                                trex_defaults.insert(track_id, default_duration);
                            }
                        }
                        b"mehd" => {
                            if let Some(version) = cpayload.first() {
                                if *version == 1 {
                                    mehd_duration = read_u64(cpayload, 4);
                                } else {
                                    mehd_duration = read_u32(cpayload, 4).map(u64::from);
                                }
                            }
                        }
                        _ => {}
                    }
                    inner = cs + csiz;
                }
            }
            _ => {}
        }
        offset = start + size;
    }
    if tracks.is_empty() {
        return Err("init segment has no audio/video tracks".to_string());
    }
    let video_tracks = tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .count();
    let audio_tracks = tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .count();
    if video_tracks > 1 || audio_tracks > 1 {
        return Err("multiple tracks of one kind are unsupported".to_string());
    }
    for track in &mut tracks {
        if let Some(default_duration) = trex_defaults.get(&track.id) {
            track.default_sample_duration = *default_duration;
        }
    }
    let duration_ms = mehd_duration
        .or((movie_duration > 0 && movie_duration != u64::from(u32::MAX)).then_some(movie_duration))
        .filter(|_| movie_timescale > 0)
        .map(|ticks| ticks_to_ms(ticks, movie_timescale))
        .filter(|ms| *ms > 0);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&ftyp.unwrap_or_else(synth_ftyp));
    bytes.extend_from_slice(moov_bytes);
    Ok(ParsedInit {
        bytes,
        state: InitState {
            tracks,
            duration_ms,
            width,
            height,
        },
    })
}

fn synth_ftyp() -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(&24u32.to_be_bytes());
    out.extend_from_slice(b"ftyp");
    out.extend_from_slice(b"isom");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"isomiso6mp41");
    out
}

fn parse_mvhd(payload: &[u8]) -> Result<(u32, u64), String> {
    let version = *payload.first().ok_or("truncated mvhd")?;
    if version == 1 {
        let ts = read_u32(payload, 20).ok_or("truncated mvhd")?;
        let dur = read_u64(payload, 24).ok_or("truncated mvhd")?;
        Ok((ts, dur))
    } else {
        let ts = read_u32(payload, 12).ok_or("truncated mvhd")?;
        let dur = read_u32(payload, 16)
            .map(u64::from)
            .ok_or("truncated mvhd")?;
        Ok((ts, dur))
    }
}

fn parse_trak(trak_payload: &[u8]) -> Result<(Option<TrackInfo>, u32, u32), String> {
    let mut track_id = 0u32;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut timescale = 0u32;
    let mut handler: Option<[u8; 4]> = None;
    let mut codec = String::new();
    let mut offset = 0usize;
    while let Some((start, typ, header, size)) = next_box(trak_payload, offset, trak_payload.len())?
    {
        let payload = &trak_payload[start + header..start + size];
        match &typ {
            b"tkhd" => {
                let version = *payload.first().ok_or("truncated tkhd")?;
                track_id = if version == 1 {
                    read_u32(payload, 20).ok_or("truncated tkhd")?
                } else {
                    read_u32(payload, 12).ok_or("truncated tkhd")?
                };
                let len = payload.len();
                if len >= 8 {
                    let w = read_u32(payload, len - 8).unwrap_or(0);
                    let h = read_u32(payload, len - 4).unwrap_or(0);
                    width = (w as f64 / 65536.0).round() as u32;
                    height = (h as f64 / 65536.0).round() as u32;
                }
            }
            b"mdia" => {
                let mut inner = 0usize;
                while let Some((cs, ctyp, ch, csiz)) = next_box(payload, inner, payload.len())? {
                    let cpayload = &payload[cs + ch..cs + csiz];
                    match &ctyp {
                        b"mdhd" => {
                            let version = *cpayload.first().ok_or("truncated mdhd")?;
                            timescale = if version == 1 {
                                read_u32(cpayload, 20).ok_or("truncated mdhd")?
                            } else {
                                read_u32(cpayload, 12).ok_or("truncated mdhd")?
                            };
                        }
                        b"hdlr" => {
                            if cpayload.len() >= 12 {
                                handler =
                                    Some([cpayload[8], cpayload[9], cpayload[10], cpayload[11]]);
                            }
                        }
                        b"minf" => {
                            let mut minf_off = 0usize;
                            while let Some((ms, mtyp, mh, msz)) =
                                next_box(cpayload, minf_off, cpayload.len())?
                            {
                                if &mtyp == b"stbl" {
                                    let stbl = &cpayload[ms + mh..ms + msz];
                                    if let Some(entry) = first_stsd_entry(stbl)? {
                                        codec = entry;
                                    }
                                }
                                minf_off = ms + msz;
                            }
                        }
                        _ => {}
                    }
                    inner = cs + csiz;
                }
            }
            _ => {}
        }
        offset = start + size;
    }
    let Some(handler) = handler else {
        return Ok((None, width, height));
    };
    let kind = match &handler {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        _ => return Ok((None, width, height)),
    };
    if timescale == 0 {
        return Err("track timescale is zero".to_string());
    }
    let codec = codec.to_ascii_lowercase();
    let codec_ok = match kind {
        TrackKind::Video => codec == "avc1" || codec == "avc3",
        TrackKind::Audio => codec == "mp4a",
    };
    if !codec_ok {
        return Err(format!("unsupported codec in init segment: {codec}"));
    }
    if track_id == 0 {
        return Err("track id is zero".to_string());
    }
    Ok((
        Some(TrackInfo {
            id: track_id,
            kind,
            timescale,
            default_sample_duration: 0,
        }),
        width,
        height,
    ))
}

fn first_stsd_entry(stbl_payload: &[u8]) -> Result<Option<String>, String> {
    let mut offset = 0usize;
    while let Some((start, typ, header, size)) = next_box(stbl_payload, offset, stbl_payload.len())?
    {
        if &typ == b"stsd" {
            let payload = &stbl_payload[start + header..start + size];
            let count = read_u32(payload, 4).unwrap_or(0);
            if count == 0 {
                return Ok(None);
            }
            let entry_type = payload.get(12..16).ok_or("truncated stsd entry")?;
            let text: String = entry_type
                .iter()
                .map(|b| char::from(*b))
                .collect::<String>();
            return Ok(Some(text));
        }
        offset = start + size;
    }
    Ok(None)
}

struct ParsedMoof {
    start_ms: u64,
    duration_ms: u64,
    patches: Vec<TfdtPatch>,
}

fn parse_moof(moof_bytes: &[u8], init: &InitState) -> Result<ParsedMoof, String> {
    let mut offset = 8usize;
    // Prefer the video track's timeline for muxed fragments (HLS segment
    // durations follow the video track; audio-only streams use audio).
    let mut primary: Option<(TrackKind, u64, u64)> = None;
    let mut patches = Vec::new();
    let mut saw_track = false;
    while let Some((start, typ, header, size)) = next_box(moof_bytes, offset, moof_bytes.len())? {
        if &typ == b"traf" {
            let traf_payload = &moof_bytes[start + header..start + size];
            let traf = parse_traf(traf_payload, init, start + header)?;
            if let Some(traf) = traf {
                saw_track = true;
                let replace = match primary {
                    None => true,
                    Some((TrackKind::Video, _, _)) => false,
                    Some((TrackKind::Audio, _, _)) => traf.kind == TrackKind::Video,
                };
                if replace {
                    primary = Some((traf.kind, traf.start_ms, traf.duration_ms));
                }
                patches.extend(traf.patches);
            }
        }
        offset = start + size;
    }
    if !saw_track {
        return Err("moof has no known tracks".to_string());
    }
    let (start_ms, duration_ms) = primary
        .map(|(_, start, duration)| (start, duration.max(1)))
        .unwrap_or((0, 1));
    Ok(ParsedMoof {
        start_ms,
        duration_ms,
        patches,
    })
}

struct ParsedTraf {
    kind: TrackKind,
    start_ms: u64,
    duration_ms: u64,
    patches: Vec<TfdtPatch>,
}

fn parse_traf(
    traf_payload: &[u8],
    init: &InitState,
    traf_box_start: usize,
) -> Result<Option<ParsedTraf>, String> {
    let mut track_id = 0u32;
    let mut default_duration = 0u32;
    let mut base_decode_time = 0u64;
    let mut tfdt_version = 0u8;
    let mut tfdt_value_offset = None;
    let mut duration_ticks = 0u64;
    let mut sample_count = 0u64;
    let mut has_trun = false;
    let mut offset = 0usize;
    while let Some((start, typ, header, size)) = next_box(traf_payload, offset, traf_payload.len())?
    {
        let payload = &traf_payload[start + header..start + size];
        match &typ {
            b"tfhd" => {
                let flags = payload
                    .get(1..4)
                    .map(|b| (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]))
                    .unwrap_or(0);
                track_id = read_u32(payload, 4).ok_or("truncated tfhd")?;
                let mut cursor = 8usize;
                if flags & 0x000001 != 0 {
                    cursor += 8;
                }
                if flags & 0x000002 != 0 {
                    cursor += 4;
                }
                if flags & 0x000008 != 0 {
                    default_duration = read_u32(payload, cursor).ok_or("truncated tfhd")?;
                    cursor += 4;
                }
                if flags & 0x000010 != 0 {
                    cursor += 4;
                }
                if flags & 0x000020 != 0 {
                    cursor += 4;
                }
                if cursor > payload.len() {
                    return Err("truncated tfhd fields".to_string());
                }
            }
            b"tfdt" => {
                tfdt_version = *payload.first().ok_or("truncated tfdt")?;
                if tfdt_version == 1 {
                    base_decode_time = read_u64(payload, 4).ok_or("truncated tfdt")?;
                } else {
                    base_decode_time = read_u32(payload, 4)
                        .map(u64::from)
                        .ok_or("truncated tfdt")?;
                }
                tfdt_value_offset = Some(traf_box_start + start + header + 4);
            }
            b"trun" => {
                has_trun = true;
                let version = *payload.first().ok_or("truncated trun")?;
                let flags = payload
                    .get(1..4)
                    .map(|b| (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]))
                    .unwrap_or(0);
                let count = read_u32(payload, 4).ok_or("truncated trun")? as usize;
                if count > 1_000_000 {
                    return Err("trun sample count too large".to_string());
                }
                sample_count = sample_count.saturating_add(count as u64);
                let mut cursor = 8usize;
                if flags & 0x000001 != 0 {
                    cursor += 4;
                }
                if flags & 0x000004 != 0 {
                    cursor += 4;
                }
                let mut entry_size = 0usize;
                if flags & 0x000100 != 0 {
                    entry_size += 4;
                }
                if flags & 0x000200 != 0 {
                    entry_size += 4;
                }
                if flags & 0x000400 != 0 {
                    entry_size += 4;
                }
                if flags & 0x000800 != 0 {
                    entry_size += 4;
                }
                let needed = cursor
                    .checked_add(count.saturating_mul(entry_size))
                    .ok_or("trun size overflow")?;
                if needed > payload.len() {
                    return Err("truncated trun samples".to_string());
                }
                if flags & 0x000100 != 0 {
                    for _ in 0..count {
                        let dur = read_u32(payload, cursor).ok_or("truncated trun duration")?;
                        duration_ticks = duration_ticks.saturating_add(u64::from(dur));
                        cursor += entry_size;
                    }
                } else {
                    let _ = version;
                }
            }
            _ => {}
        }
        offset = start + size;
    }
    if track_id == 0 {
        return Ok(None);
    }
    let Some(track) = init.tracks.iter().find(|track| track.id == track_id) else {
        return Ok(None);
    };
    if !has_trun {
        return Ok(None);
    }
    if duration_ticks == 0 {
        let default = if default_duration > 0 {
            default_duration
        } else {
            track.default_sample_duration
        };
        if default > 0 {
            duration_ticks = u64::from(default).saturating_mul(sample_count);
        }
    }
    if duration_ticks == 0 {
        return Err("fragment has no sample duration".to_string());
    }
    let start_ms = ticks_to_ms(base_decode_time, track.timescale);
    let duration_ms = ticks_to_ms(duration_ticks, track.timescale).max(1);
    let patches = tfdt_value_offset
        .map(|value_offset| TfdtPatch {
            value_offset,
            version: tfdt_version,
            timescale: track.timescale,
            start_ticks: base_decode_time,
        })
        .into_iter()
        .collect();
    Ok(Some(ParsedTraf {
        kind: track.kind,
        start_ms,
        duration_ms,
        patches,
    }))
}

fn ticks_to_ms(ticks: u64, timescale: u32) -> u64 {
    if timescale == 0 {
        return 0;
    }
    let value = (u128::from(ticks) * 1000 + u128::from(timescale) / 2) / u128::from(timescale);
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    let bytes = data.get(offset..offset + 8)?;
    Some(u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

/// Return the next box as `(start, type, header_len, size)`.
type BoxHeader = (usize, [u8; 4], usize, usize);

fn next_box(data: &[u8], offset: usize, end: usize) -> Result<Option<BoxHeader>, String> {
    if offset >= end {
        return Ok(None);
    }
    let remaining = end - offset;
    if remaining < 8 {
        return Err("truncated box header".to_string());
    }
    let size32 = read_u32(data, offset).ok_or("truncated box header")?;
    let typ = [
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ];
    let (size, header) = match size32 {
        0 => return Err("unsupported box size 0".to_string()),
        1 => {
            if remaining < 16 {
                return Err("truncated box size".to_string());
            }
            (
                read_u64(data, offset + 8).ok_or("truncated box size")?,
                16usize,
            )
        }
        n => (u64::from(n), 8usize),
    };
    if size < header as u64 || size > remaining as u64 {
        return Err("box size out of bounds".to_string());
    }
    Ok(Some((offset, typ, header, size as usize)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_mime_helpers() {
        assert_eq!(role_from_tracks(true, true), MseStreamKind::Muxed);
        assert_eq!(role_from_tracks(true, false), MseStreamKind::Video);
        assert_eq!(role_from_tracks(false, true), MseStreamKind::Audio);
        assert_eq!(
            mime_role("video/mp4; codecs=\"avc1.42E01E\""),
            Some(MseStreamKind::Video)
        );
        assert_eq!(
            mime_role("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\""),
            Some(MseStreamKind::Muxed)
        );
        assert_eq!(
            mime_role("audio/mp4; codecs=\"mp4a.40.2\""),
            Some(MseStreamKind::Audio)
        );
    }

    #[test]
    fn merge_ranges_unions_overlapping_and_adjacent() {
        let mut ranges = vec![(2.0, 3.0), (0.0, 1.0), (1.0, 2.0), (5.0, 6.0)];
        merge_ranges(&mut ranges);
        assert_eq!(ranges, vec![(0.0, 3.0), (5.0, 6.0)]);
    }

    #[test]
    fn parser_handles_arbitrary_chunk_splits() {
        let init = include_bytes!("../tests/fixtures/mse_video_init.mp4");
        let seg0 = include_bytes!("../tests/fixtures/mse_video_seg0.m4s");
        let mut stream = Vec::new();
        stream.extend_from_slice(init);
        stream.extend_from_slice(seg0);
        let mut parser = Mp4Parser::new();
        let mut units = Vec::new();
        for chunk in stream.chunks(7) {
            units.extend(parser.append(chunk).unwrap());
        }
        assert_eq!(units.len(), 2);
        match &units[0] {
            ParsedUnit::Init(info) => {
                assert!(info.has_video());
                assert!(!info.has_audio());
                assert_eq!(info.width, 640);
                assert_eq!(info.height, 360);
            }
            _ => panic!("expected init"),
        }
        match &units[1] {
            ParsedUnit::Segment(seg) => {
                assert_eq!(seg.start_ms, 0);
                assert!((seg.duration_ms as i64 - 500).abs() <= 2);
            }
            _ => panic!("expected segment"),
        }
    }
}
