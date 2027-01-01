//! Tab slots, engine worker ownership and the tab lifecycle state machine.
//!
//! States per tab (docs/06 §3): `Active` (visible worker + frame),
//! `BackgroundWarm` (worker without frame), `Suspended` (snapshot only, worker
//! dropped) and `Restoring` (worker re-created from the snapshot).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use browser_common::url::normalize_user_input;
use browser_common::{
    ImageId, RenderedFrame, SecurityState, Size, TabId, TabMemoryStats, TabSnapshot, UiToEngine,
    Url,
};
use browser_engine::{EngineConfig, TabWorker};
use browser_net::NetClient;
use browser_storage::{Config, SessionTabRecord, Storage};
use browser_ui::TabInfo;

use crate::session::{
    minimal_snapshot, record_from_snapshot, snapshot_from_record, unix_now, unix_now_ms,
};

/// Maximum number of closed tabs kept for Undo (`Mod+Shift+T`).
pub const MAX_CLOSED_TABS: usize = 10;

/// Upper bound on waiting for a live engine snapshot on session persist /
/// close. Keeps the UI thread responsive if a worker is busy.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(50);

/// Discrete page zoom steps (0.25x .. 5.0x).
pub const ZOOM_STEPS: [f32; 16] = [
    0.25, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// Minimum supported zoom factor (matches the engine clamp).
pub const MIN_ZOOM: f32 = 0.25;
/// Maximum supported zoom factor (matches the engine clamp).
pub const MAX_ZOOM: f32 = 5.0;

/// Clamp/sanitize a zoom factor; non-finite/non-positive values become 1.0.
pub fn sanitize_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

/// Next larger zoom step, or the maximum.
pub fn zoom_in(current: f32) -> f32 {
    let current = sanitize_zoom(current);
    ZOOM_STEPS
        .iter()
        .copied()
        .find(|step| *step > current + 1.0e-4)
        .unwrap_or(MAX_ZOOM)
}

/// Next smaller zoom step, or the minimum.
pub fn zoom_out(current: f32) -> f32 {
    let current = sanitize_zoom(current);
    ZOOM_STEPS
        .iter()
        .rev()
        .copied()
        .find(|step| *step < current - 1.0e-4)
        .unwrap_or(MIN_ZOOM)
}

/// Reset zoom factor.
pub fn zoom_reset() -> f32 {
    1.0
}

/// One open tab managed by the UI.
pub struct TabSlot {
    /// Stable tab identifier.
    pub id: TabId,
    /// Document title.
    pub title: String,
    /// Current URL.
    pub url: Url,
    /// Transport security state.
    pub security: SecurityState,
    /// Whether a load is in progress.
    pub loading: bool,
    /// Load progress in `0.0..=1.0`.
    pub loading_progress: f32,
    /// Requests blocked on this tab.
    pub blocked_count: u32,
    /// Pinned to the left edge and exempt from automatic suspend.
    pub pinned: bool,
    /// Suspended: only `snapshot` is retained; `worker` is `None`.
    pub suspended: bool,
    /// Engine reported a crash error page.
    pub crashed: bool,
    /// Engine worker thread handle.
    pub worker: Option<TabWorker>,
    /// Last rendered frame (kept only for the active tab).
    pub frame: Option<RenderedFrame>,
    /// Decoded favicon handle in the chrome rasterizer cache.
    pub favicon: Option<ImageId>,
    /// Last engine memory report.
    pub last_memory: TabMemoryStats,
    /// Lightweight snapshot for suspended tabs (and pending restore).
    pub snapshot: Option<TabSnapshot>,
    /// Last live snapshot captured from this tab's worker (fallback cache).
    pub cached_snapshot: Option<TabSnapshot>,
    /// Last time this tab was active or backgrounded.
    pub last_active: Instant,
    /// Warm resources (tiles/rasters) already trimmed after backgrounding.
    pub warm_trimmed: bool,
    /// A `SuspendTab` command is in flight.
    pub suspending: bool,
    /// Whether JavaScript is enabled for this tab's host.
    pub js_enabled: bool,
    /// Page zoom factor.
    pub zoom: f32,
    /// Engine history back availability.
    pub can_go_back: bool,
    /// Engine history forward availability.
    pub can_go_forward: bool,
    /// Viewport size last sent to this tab's worker.
    pub viewport: Size,
    /// Scale factor last sent to this tab's worker.
    pub scale_factor: f32,
}

impl TabSlot {
    /// Convert to the chrome UI tab model.
    pub fn tab_info(&self) -> TabInfo {
        TabInfo {
            id: self.id,
            title: self.title.clone(),
            url: self.url.to_string(),
            favicon: self.favicon,
            loading: self.loading,
            loading_progress: self.loading_progress,
            suspended: self.suspended,
            pinned: self.pinned,
            crashed: self.crashed,
        }
    }

    /// Send a command to this tab's worker, if still alive.
    pub fn send(&self, command: UiToEngine) -> bool {
        match &self.worker {
            Some(worker) => worker.commands.send(command).is_ok(),
            None => false,
        }
    }

    /// Cancel any in-flight navigation fetch immediately.
    pub fn cancel_active(&self) -> bool {
        self.worker.as_ref().is_some_and(TabWorker::cancel_active)
    }

    /// Return a rendered frame's pixel buffer to this tab's worker for reuse.
    ///
    /// Empty buffers and slots without a live worker drop the buffer and
    /// return `false`.
    pub fn recycle_frame(&self, frame: RenderedFrame) -> bool {
        if frame.pixels.is_empty() {
            return false;
        }
        self.send(UiToEngine::RecycleFrameBuffer {
            tab_id: self.id,
            pixels: frame.pixels,
        })
    }

    /// Recycle the stored frame, if any, and clear the slot's frame.
    pub fn recycle_stored_frame(&mut self) {
        if let Some(frame) = self.frame.take() {
            let _ = self.recycle_frame(frame);
        }
    }

    /// Replace the stored frame, recycling the previous buffer to the worker
    /// when it matches the new frame's byte length.
    ///
    /// A length mismatch means the viewport changed: recycling the old buffer
    /// would leave a stale ~14 MiB allocation in the worker pool that cannot
    /// satisfy the new frame size.
    pub fn replace_frame(&mut self, frame: RenderedFrame) {
        if let Some(old) = self.frame.take()
            && old.pixels.len() == frame.pixels.len()
        {
            let _ = self.recycle_frame(old);
        }
        self.frame = Some(frame);
    }
}

/// Closed tab entry kept for Undo close.
#[derive(Debug, Clone)]
pub struct ClosedTab {
    /// URL at close time.
    pub url: Url,
    /// Whether the tab was pinned.
    pub pinned: bool,
    /// Snapshot used to restore the tab.
    pub snapshot: TabSnapshot,
}

/// Result of opening a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnResult {
    /// Index of the new tab in the tab list.
    pub index: usize,
    /// Whether the new tab became the active tab.
    pub became_active: bool,
}

/// Result of closing a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseOutcome {
    /// The closed tab was the active tab.
    pub was_active: bool,
    /// No tabs remain open.
    pub emptied: bool,
    /// New active tab index, when one remains and the closed tab was active.
    pub new_active: Option<usize>,
}

/// Owns all tabs, their workers and session persistence helpers.
pub struct TabManager {
    /// Open tabs in display order.
    pub slots: Vec<TabSlot>,
    /// Active tab index (valid whenever `slots` is non-empty).
    pub active: usize,
    /// Closed-tab stack (most recent last, capped at [`MAX_CLOSED_TABS`]).
    pub closed: Vec<ClosedTab>,
    next_id: u64,
    /// Current page viewport size (logical pixels).
    pub viewport: Size,
    /// Current device scale factor.
    pub scale_factor: f32,
    /// Whether the engine should prefer dark colors.
    pub prefers_dark: bool,
    /// Initial zoom for newly opened tabs.
    pub default_zoom: f32,
    /// Browser configuration clone used to build engine configs.
    pub config: Config,
    /// Shared network client.
    pub net: NetClient,
    /// Shared application storage.
    pub storage: Arc<Mutex<Storage>>,
}

impl TabManager {
    /// Create an empty tab manager.
    pub fn new(
        config: Config,
        net: NetClient,
        storage: Arc<Mutex<Storage>>,
        viewport: Size,
        scale_factor: f32,
        prefers_dark: bool,
        default_zoom: f32,
    ) -> Self {
        Self {
            slots: Vec::new(),
            active: 0,
            closed: Vec::new(),
            next_id: 1,
            viewport,
            scale_factor,
            prefers_dark,
            default_zoom: sanitize_zoom(default_zoom),
            config,
            net,
            storage,
        }
    }

    /// Update the current viewport and scale factor for future workers.
    pub fn set_viewport(&mut self, viewport: Size, scale_factor: f32) {
        self.viewport = viewport;
        self.scale_factor = scale_factor;
    }

    /// Active tab slot, if any.
    pub fn active_slot(&self) -> Option<&TabSlot> {
        self.slots.get(self.active)
    }

    /// Mutable active tab slot, if any.
    pub fn active_slot_mut(&mut self) -> Option<&mut TabSlot> {
        let active = self.active;
        self.slots.get_mut(active)
    }

    /// Locate a tab by id.
    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.slots.iter().position(|slot| slot.id == id)
    }

    /// Homepage URL resolved through the omnibox rules.
    pub fn homepage_url(&self) -> Url {
        normalize_user_input(
            &self.config.general.homepage,
            &self.config.general.search_engine_url,
        )
    }

    fn next_tab_id(&mut self) -> TabId {
        let id = TabId(self.next_id);
        self.next_id = self.next_id.saturating_add(1).max(1);
        id
    }

    fn build_worker(&self, id: TabId, zoom: f32) -> TabWorker {
        let cfg = EngineConfig::from_config(self.config.clone())
            .with_viewport(self.viewport)
            .with_scale_factor(self.scale_factor)
            .with_prefers_dark(self.prefers_dark)
            .with_zoom(sanitize_zoom(zoom))
            .with_media_capabilities(browser_platform::media::capabilities());
        TabWorker::spawn(id, cfg, self.net.clone(), Some(self.storage.clone()))
    }

    fn resize_command(tab_id: TabId, viewport: Size, scale_factor: f32) -> UiToEngine {
        let width = viewport.width.ceil().clamp(1.0, 16_384.0) as u32;
        let height = viewport.height.ceil().clamp(1.0, 16_384.0) as u32;
        UiToEngine::Resize {
            tab_id,
            width,
            height,
            scale_factor,
        }
    }

    /// Send a `Resize` to the active tab if its worker's viewport/scale differ.
    pub fn resize_active(&mut self) {
        let Some(slot) = self.slots.get_mut(self.active) else {
            return;
        };
        let viewport = self.viewport;
        let scale = self.scale_factor;
        if slot.viewport == viewport && (slot.scale_factor - scale).abs() <= 1.0e-6 {
            return;
        }
        let id = slot.id;
        slot.viewport = viewport;
        slot.scale_factor = scale;
        let _ = slot.send(Self::resize_command(id, viewport, scale));
    }

    /// Join a (suspended/idle) worker after asking it to close. Used when the
    /// caller needs the engine state dropped before returning (suspend/restore),
    /// so memory can be collected immediately.
    fn shutdown_slot(slot: &mut TabSlot) {
        if let Some(worker) = slot.worker.take() {
            let _ = worker
                .commands
                .send(UiToEngine::CloseTab { tab_id: slot.id });
            worker.shutdown();
        }
    }

    /// Ask a worker to close without joining. Used for tab close and exit so a
    /// slow network fetch in the worker never blocks the UI thread; dropping
    /// the command/event channels makes the worker exit after its current task.
    fn detach_slot(slot: &mut TabSlot) {
        if let Some(worker) = slot.worker.take() {
            let _ = worker
                .commands
                .send(UiToEngine::CloseTab { tab_id: slot.id });
            drop(worker);
        }
    }

    fn activate_slot(&mut self, idx: usize) {
        if idx >= self.slots.len() {
            return;
        }
        let now = Instant::now();
        let viewport = self.viewport;
        let scale = self.scale_factor;
        let (needs_restore, suspending) = {
            let slot = &self.slots[idx];
            (slot.worker.is_none() || slot.suspended, slot.suspending)
        };
        if suspending {
            // Wait for `TabSuspended`, then restore from the returned snapshot.
            return;
        }
        if needs_restore {
            self.restore_slot(idx);
        } else {
            let id = self.slots[idx].id;
            let mut resize_cmd = None;
            {
                let slot = &mut self.slots[idx];
                if slot.viewport != viewport || (slot.scale_factor - scale).abs() > 1.0e-6 {
                    slot.viewport = viewport;
                    slot.scale_factor = scale;
                    resize_cmd = Some(Self::resize_command(id, viewport, scale));
                }
            }
            if let Some(cmd) = resize_cmd {
                let _ = self.slots[idx].send(cmd);
            }
            let _ = self.slots[idx].send(UiToEngine::SetVisibility {
                tab_id: id,
                visible: true,
            });
        }
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.last_active = now;
            slot.warm_trimmed = false;
        }
    }

    /// Open a new tab.
    ///
    /// * `snapshot` restores a suspended/closed tab via `RestoreTab`.
    /// * Otherwise the tab navigates to `url` or the configured homepage.
    /// * Background tabs do not steal the active selection.
    pub fn spawn_tab(
        &mut self,
        url: Option<Url>,
        snapshot: Option<TabSnapshot>,
        background: bool,
    ) -> SpawnResult {
        let id = self.next_tab_id();
        let had_tabs = !self.slots.is_empty();
        let old_active = self.active;
        let (target_url, target_title, zoom) = if let Some(snap) = &snapshot {
            (
                snap.url.clone(),
                snap.title.clone(),
                sanitize_zoom(snap.zoom),
            )
        } else {
            let target = url.unwrap_or_else(|| self.homepage_url());
            let title = String::new();
            (target, title, sanitize_zoom(self.default_zoom))
        };
        let worker = self.build_worker(id, zoom);
        let now = Instant::now();
        let loading = snapshot.is_none();
        let progress = if loading { 0.05 } else { 1.0 };
        let cached_snapshot = snapshot.clone();

        let slot = TabSlot {
            id,
            title: target_title,
            url: target_url.clone(),
            security: SecurityState::Internal,
            loading,
            loading_progress: progress,
            blocked_count: 0,
            pinned: false,
            suspended: false,
            crashed: false,
            worker: Some(worker),
            frame: None,
            favicon: None,
            last_memory: TabMemoryStats::default(),
            snapshot: None,
            cached_snapshot,
            last_active: now,
            warm_trimmed: false,
            suspending: false,
            js_enabled: false,
            zoom,
            can_go_back: false,
            can_go_forward: false,
            viewport: self.viewport,
            scale_factor: self.scale_factor,
        };
        match snapshot {
            Some(snap) => {
                let _ = slot.send(UiToEngine::RestoreTab {
                    tab_id: id,
                    snapshot: snap,
                });
            }
            None => {
                let _ = slot.send(UiToEngine::Navigate {
                    tab_id: id,
                    url: target_url,
                    referrer: None,
                });
            }
        }
        let became_active = !background || !had_tabs;
        self.slots.push(slot);
        let index = self.slots.len() - 1;

        if became_active {
            if had_tabs && old_active < index {
                let old_id = self.slots[old_active].id;
                let old = &mut self.slots[old_active];
                old.recycle_stored_frame();
                old.last_active = now;
                old.warm_trimmed = false;
                let _ = old.send(UiToEngine::SetVisibility {
                    tab_id: old_id,
                    visible: false,
                });
            }
            self.active = index;
        } else {
            // Background tabs start hidden so the engine trims raster state.
            let _ = self.slots[index].send(UiToEngine::SetVisibility {
                tab_id: id,
                visible: false,
            });
        }

        SpawnResult {
            index,
            became_active,
        }
    }

    /// Switch the active tab to `idx` (wrapping handled by the caller).
    ///
    /// Returns the previous active index when the active tab changed.
    pub fn select_tab(&mut self, idx: usize) -> Option<usize> {
        if idx >= self.slots.len() || idx == self.active {
            return None;
        }
        let now = Instant::now();
        let old = self.active;
        {
            let old_slot = &mut self.slots[old];
            let old_id = old_slot.id;
            old_slot.recycle_stored_frame();
            old_slot.last_active = now;
            old_slot.warm_trimmed = false;
            let _ = old_slot.send(UiToEngine::SetVisibility {
                tab_id: old_id,
                visible: false,
            });
        }
        self.active = idx;
        self.activate_slot(idx);
        Some(old)
    }

    /// Recreate the worker for a suspended tab from its snapshot and send
    /// `RestoreTab` (or `Navigate` when no snapshot is available).
    pub fn restore_slot(&mut self, idx: usize) -> bool {
        if idx >= self.slots.len() {
            return false;
        }
        let viewport = self.viewport;
        let scale = self.scale_factor;
        let (id, old_worker, snapshot, old_frame) = {
            let slot = &mut self.slots[idx];
            if slot.worker.is_some() && !slot.suspended && !slot.suspending {
                return false;
            }
            (
                slot.id,
                slot.worker.take(),
                slot.snapshot.take(),
                slot.frame.take(),
            )
        };
        if let Some(worker) = old_worker {
            if let Some(frame) = old_frame
                && !frame.pixels.is_empty()
            {
                let _ = worker.commands.send(UiToEngine::RecycleFrameBuffer {
                    tab_id: id,
                    pixels: frame.pixels,
                });
            }
            let _ = worker.commands.send(UiToEngine::CloseTab { tab_id: id });
            worker.shutdown();
        }
        let snapshot_zoom = snapshot.as_ref().map(|snap| sanitize_zoom(snap.zoom));
        let (zoom, url_for_nav) = {
            let slot = &self.slots[idx];
            (
                snapshot_zoom.unwrap_or_else(|| sanitize_zoom(slot.zoom)),
                slot.url.clone(),
            )
        };
        let worker = self.build_worker(id, zoom);
        let loading = snapshot.is_none();
        let progress = if loading { 0.05 } else { 1.0 };
        let now = Instant::now();
        let slot = &mut self.slots[idx];
        slot.zoom = zoom;
        slot.suspended = false;
        slot.suspending = false;
        slot.loading = loading;
        slot.loading_progress = progress;
        slot.frame = None;
        slot.crashed = false;
        slot.last_memory = TabMemoryStats::default();
        slot.cached_snapshot = snapshot.clone();
        slot.viewport = viewport;
        slot.scale_factor = scale;
        slot.last_active = now;
        slot.warm_trimmed = false;
        let command = match snapshot {
            Some(snap) => {
                slot.url = snap.url.clone();
                if !snap.title.is_empty() {
                    slot.title = snap.title.clone();
                }
                UiToEngine::RestoreTab {
                    tab_id: id,
                    snapshot: snap,
                }
            }
            None => UiToEngine::Navigate {
                tab_id: id,
                url: url_for_nav,
                referrer: None,
            },
        };
        slot.worker = Some(worker);
        let _ = slot.send(command);
        true
    }

    /// Close the tab at `idx`, pushing it onto the closed-tab stack.
    pub fn close_slot(&mut self, idx: usize) -> CloseOutcome {
        if idx >= self.slots.len() {
            return CloseOutcome {
                was_active: false,
                emptied: self.slots.is_empty(),
                new_active: None,
            };
        }
        let was_active = idx == self.active;
        let closed = {
            let slot = &mut self.slots[idx];
            let pinned = slot.pinned;
            let url = slot.url.clone();
            let snapshot = Self::snapshot_for_slot(slot, SNAPSHOT_TIMEOUT);
            ClosedTab {
                url,
                pinned,
                snapshot,
            }
        };
        self.closed.push(closed);
        if self.closed.len() > MAX_CLOSED_TABS {
            self.closed.remove(0);
        }

        let mut removed = self.slots.remove(idx);
        removed.recycle_stored_frame();
        Self::detach_slot(&mut removed);

        if self.slots.is_empty() {
            self.active = 0;
            return CloseOutcome {
                was_active,
                emptied: true,
                new_active: None,
            };
        }
        if was_active {
            let new_idx = idx.min(self.slots.len() - 1);
            self.active = new_idx;
            self.activate_slot(new_idx);
            CloseOutcome {
                was_active,
                emptied: false,
                new_active: Some(new_idx),
            }
        } else {
            if idx < self.active {
                self.active -= 1;
            }
            CloseOutcome {
                was_active: false,
                emptied: false,
                new_active: None,
            }
        }
    }

    /// Reopen the most recently closed tab as the active tab.
    pub fn undo_close(&mut self) -> Option<SpawnResult> {
        let closed = self.closed.pop()?;
        let result = self.spawn_tab(Some(closed.url), Some(closed.snapshot), false);
        let id = self.slots.get(result.index)?.id;
        if closed.pinned {
            self.set_pinned(id, true);
        }
        let index = self.index_of(id).unwrap_or(result.index);
        Some(SpawnResult {
            index,
            became_active: result.became_active,
        })
    }

    /// Pin/unpin the tab with `id`.
    ///
    /// Pinning moves the tab to the left end after existing pinned tabs;
    /// unpinning moves it to the start of the unpinned region.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        if self.slots[idx].pinned == pinned {
            return false;
        }
        let active_id = self.slots.get(self.active).map(|slot| slot.id);
        let mut slot = self.slots.remove(idx);
        slot.pinned = pinned;
        let target = self.slots.iter().take_while(|slot| slot.pinned).count();
        let target = target.min(self.slots.len());
        self.slots.insert(target, slot);
        if let Some(active_id) = active_id
            && let Some(position) = self.slots.iter().position(|slot| slot.id == active_id)
        {
            self.active = position;
        }
        true
    }

    /// Move the active tab to zero-based position `pos`.
    ///
    /// Pinned tabs only reorder within the pinned prefix; unpinned tabs only
    /// reorder within the unpinned suffix after the pinned tabs.
    pub fn move_active_to(&mut self, pos: usize) -> bool {
        if self.slots.is_empty() || self.active >= self.slots.len() {
            return false;
        }
        let from = self.active;
        let last = self.slots.len() - 1;
        let pinned_prefix = self.slots.iter().take_while(|slot| slot.pinned).count();
        let to = if self.slots[from].pinned {
            pos.min(pinned_prefix.saturating_sub(1))
        } else {
            pos.max(pinned_prefix).min(last)
        };
        if from == to {
            return false;
        }
        let slot = self.slots.remove(from);
        self.slots.insert(to, slot);
        self.active = to;
        true
    }

    /// Ask an idle background tab to suspend; completion arrives as
    /// `EngineToUi::TabSuspended`.
    pub fn suspend_slot(&mut self, idx: usize) -> bool {
        if idx == self.active || idx >= self.slots.len() {
            return false;
        }
        let slot = &mut self.slots[idx];
        if slot.worker.is_none() || slot.suspending || slot.suspended {
            return false;
        }
        let id = slot.id;
        slot.suspending = true;
        if slot.send(UiToEngine::SuspendTab { tab_id: id }) {
            true
        } else {
            slot.suspending = false;
            false
        }
    }

    /// Apply a `TabSuspended` notification: keep the snapshot and drop the
    /// worker thread (releasing DOM/layout/JS memory).
    pub fn finish_suspend(&mut self, idx: usize, snapshot: TabSnapshot) {
        let Some(slot) = self.slots.get_mut(idx) else {
            return;
        };
        slot.url = snapshot.url.clone();
        if !snapshot.title.is_empty() {
            slot.title = snapshot.title.clone();
        }
        slot.zoom = sanitize_zoom(snapshot.zoom);
        slot.snapshot = Some(snapshot);
        slot.cached_snapshot = None;
        slot.suspended = true;
        slot.suspending = false;
        slot.loading = false;
        slot.loading_progress = 1.0;
        slot.recycle_stored_frame();
        slot.last_memory = TabMemoryStats::default();
        Self::shutdown_slot(slot);
    }

    /// Capture a live snapshot for a slot, falling back to the cached snapshot
    /// or a minimal single-entry snapshot when the worker cannot respond in
    /// time.
    fn snapshot_for_slot(slot: &mut TabSlot, timeout: Duration) -> TabSnapshot {
        if let Some(snapshot) = &slot.snapshot {
            return snapshot.clone();
        }
        if let Some(worker) = &slot.worker
            && let Some(snapshot) = worker.capture_snapshot(timeout)
        {
            slot.cached_snapshot = Some(snapshot.clone());
            return snapshot;
        }
        if let Some(mut snapshot) = slot.cached_snapshot.clone() {
            snapshot.tab_id = slot.id;
            snapshot.url = slot.url.clone();
            snapshot.title = slot.title.clone();
            snapshot.zoom = slot.zoom;
            snapshot.suspended_at = unix_now_ms();
            return snapshot;
        }
        minimal_snapshot(slot.id, &slot.url, &slot.title, slot.zoom, unix_now_ms())
    }

    /// Build persisted session rows in tab-bar order, capturing live engine
    /// snapshots (scroll, history, form drafts, zoom) for non-suspended tabs.
    pub fn session_rows(&mut self) -> Vec<SessionTabRecord> {
        let now = unix_now();
        let mut rows = Vec::with_capacity(self.slots.len());
        for position in 0..self.slots.len() {
            let is_active = position == self.active;
            let slot = &mut self.slots[position];
            let pinned = slot.pinned;
            let snapshot = Self::snapshot_for_slot(slot, SNAPSHOT_TIMEOUT);
            rows.push(record_from_snapshot(
                position as i32,
                &snapshot,
                pinned,
                is_active,
                now,
            ));
        }
        rows
    }

    /// Restore a saved session lazily: all tabs are created suspended, then
    /// only the active row gets a worker (via `RestoreTab`).
    ///
    /// Returns the active index when rows were restored.
    pub fn restore_session(&mut self, rows: Vec<SessionTabRecord>) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let active_idx = rows
            .iter()
            .position(|row| row.is_active)
            .unwrap_or(0)
            .min(rows.len() - 1);
        let now = Instant::now();
        let suspended_at = unix_now_ms();
        let viewport = self.viewport;
        let scale = self.scale_factor;
        for row in rows {
            let id = self.next_tab_id();
            let snapshot = snapshot_from_record(&row, id, suspended_at);
            let slot = TabSlot {
                id,
                title: snapshot.title.clone(),
                url: snapshot.url.clone(),
                security: SecurityState::Internal,
                loading: false,
                loading_progress: 1.0,
                blocked_count: 0,
                pinned: row.pinned,
                suspended: true,
                crashed: false,
                worker: None,
                frame: None,
                favicon: None,
                last_memory: TabMemoryStats::default(),
                snapshot: Some(snapshot),
                cached_snapshot: None,
                last_active: now,
                warm_trimmed: false,
                suspending: false,
                js_enabled: false,
                zoom: sanitize_zoom(row.zoom_level as f32),
                can_go_back: false,
                can_go_forward: false,
                viewport,
                scale_factor: scale,
            };
            self.slots.push(slot);
        }
        self.active = active_idx;
        self.restore_slot(active_idx);
        Some(active_idx)
    }

    /// Stop all workers (called on exit).
    ///
    /// Joins each worker for a short bounded time so the queued `CloseTab`
    /// command can dispatch `pagehide`/`unload` and flush `sendBeacon`
    /// requests before the process exits.
    pub fn shutdown_all(&mut self) {
        for slot in &mut self.slots {
            slot.recycle_stored_frame();
            Self::shutdown_slot(slot);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use browser_common::EngineToUi;
    use browser_common::SessionHistoryEntry;
    use browser_net::NetConfig;
    use std::path::PathBuf;
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "browser-app-tabs-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wait_events(
        manager: &TabManager,
        idx: usize,
        mut done: impl FnMut(&EngineToUi) -> bool,
    ) -> Vec<EngineToUi> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        loop {
            if let Some(worker) = manager.slots.get(idx).and_then(|slot| slot.worker.as_ref()) {
                while let Ok(event) = worker.events.try_recv() {
                    let finished = done(&event);
                    seen.push(event);
                    if finished {
                        return seen;
                    }
                }
            } else {
                return seen;
            }
            if Instant::now() >= deadline {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_recycled(manager: &TabManager, idx: usize, expected: u64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let seen = manager
                .slots
                .get(idx)
                .and_then(|slot| slot.worker.as_ref())
                .map_or(0, TabWorker::recycled_frame_buffers);
            if seen >= expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "worker {idx} did not process {expected} recycled frames (saw {seen})"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn frame_from(events: &[EngineToUi]) -> Option<(u32, u32, bool)> {
        events.iter().find_map(|event| match event {
            EngineToUi::FrameReady { frame, .. } => {
                Some((frame.width, frame.height, frame.is_valid()))
            }
            _ => None,
        })
    }

    fn title_from(events: &[EngineToUi]) -> Option<String> {
        events.iter().find_map(|event| match event {
            EngineToUi::TitleChanged { title, .. } => Some(title.clone()),
            _ => None,
        })
    }

    #[test]
    fn tab_lifecycle_suspend_restore_session_and_undo() {
        let dir = TempDir::new("lifecycle");
        let file_a = dir.write("a.html", "<title>Page A</title><h1>Alpha</h1>");
        let file_b = dir.write("b.html", "<title>Page B</title><h1>Beta</h1>");
        let url_a = Url::from_file_path(&file_a).unwrap();
        let url_b = Url::from_file_path(&file_b).unwrap();

        let config = Config::default();
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let net = NetClient::new(NetConfig::default().with_caches_disabled()).unwrap();
        let mut manager = TabManager::new(
            config.clone(),
            net.clone(),
            storage.clone(),
            Size::new(800.0, 600.0),
            1.0,
            false,
            1.0,
        );

        // First tab becomes active and renders at the 800x600 viewport.
        let first = manager.spawn_tab(Some(url_a.clone()), None, false);
        assert_eq!(first.index, 0);
        assert!(first.became_active);
        let events = wait_events(&manager, 0, |event| {
            matches!(event, EngineToUi::FrameReady { .. })
        });
        assert_eq!(title_from(&events).as_deref(), Some("Page A"));
        assert_eq!(frame_from(&events), Some((800, 600, true)));

        // Second foreground tab backgrounds the first and discards its frame.
        let second = manager.spawn_tab(Some(url_b.clone()), None, false);
        assert_eq!(second.index, 1);
        assert!(second.became_active);
        assert_eq!(manager.active, 1);
        assert!(manager.slots[0].frame.is_none());
        let events = wait_events(&manager, 1, |event| {
            matches!(event, EngineToUi::FrameReady { .. })
        });
        assert_eq!(title_from(&events).as_deref(), Some("Page B"));

        // Suspend the background tab: snapshot returned, worker dropped.
        assert!(manager.suspend_slot(0));
        let events = wait_events(&manager, 0, |event| {
            matches!(event, EngineToUi::TabSuspended { .. })
        });
        let snapshot = events
            .iter()
            .find_map(|event| match event {
                EngineToUi::TabSuspended { snapshot, .. } => Some(snapshot.clone()),
                _ => None,
            })
            .expect("TabSuspended event with snapshot");
        manager.finish_suspend(0, snapshot);
        assert!(manager.slots[0].suspended);
        assert!(manager.slots[0].worker.is_none());
        assert!(manager.slots[0].snapshot.is_some());
        assert!(manager.slots[0].frame.is_none());

        // Persisted session rows preserve suspended history index and active flag.
        if let Some(snapshot) = manager.slots[0].snapshot.as_mut() {
            snapshot.history_stack.push(SessionHistoryEntry::new(
                url_b.clone(),
                "Page B",
                0.0,
                0.0,
            ));
            snapshot.history_index = 0;
        }
        let rows = manager.session_rows();
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].is_active);
        assert!(rows[1].is_active);
        assert!(rows[0].history_json.contains("\"index\":0"));
        assert_eq!(rows[0].url, url_a.as_str());

        // Lazy session restore: background rows start suspended; active row
        // gets a worker via RestoreTab.
        let mut restored = TabManager::new(
            config,
            net,
            storage,
            Size::new(640.0, 480.0),
            1.0,
            false,
            1.0,
        );
        assert_eq!(restored.restore_session(rows), Some(1));
        assert!(restored.slots[0].suspended);
        assert!(restored.slots[0].worker.is_none());
        assert!(restored.slots[1].worker.is_some());
        let events = wait_events(&restored, 1, |event| {
            matches!(event, EngineToUi::FrameReady { .. })
        });
        assert_eq!(title_from(&events).as_deref(), Some("Page B"));
        assert_eq!(frame_from(&events), Some((640, 480, true)));

        // Selecting the suspended tab restores it from its snapshot.
        assert_eq!(restored.select_tab(0), Some(1));
        assert_eq!(restored.active, 0);
        assert!(!restored.slots[0].suspended);
        assert!(restored.slots[0].worker.is_some());
        assert!(restored.slots[0].snapshot.is_none());
        assert!(restored.slots[1].frame.is_none());
        let events = wait_events(&restored, 0, |event| {
            matches!(event, EngineToUi::FrameReady { .. })
        });
        assert_eq!(title_from(&events).as_deref(), Some("Page A"));
        assert_eq!(frame_from(&events), Some((640, 480, true)));

        // Close a background tab, then the last active tab, then undo.
        let outcome = restored.close_slot(1);
        assert!(!outcome.was_active);
        assert!(!outcome.emptied);
        assert_eq!(restored.slots.len(), 1);
        assert_eq!(restored.active, 0);
        assert_eq!(restored.closed.len(), 1);

        let outcome = restored.close_slot(0);
        assert!(outcome.was_active);
        assert!(outcome.emptied);
        assert!(restored.slots.is_empty());

        let reopened = restored.undo_close().expect("closed tab is restored");
        assert_eq!(reopened.index, 0);
        assert!(reopened.became_active);
        assert_eq!(restored.slots[0].url, url_a);
        let events = wait_events(&restored, 0, |event| {
            matches!(event, EngineToUi::FrameReady { .. })
        });
        assert_eq!(title_from(&events).as_deref(), Some("Page A"));

        manager.shutdown_all();
        restored.shutdown_all();
    }

    #[test]
    fn zoom_steps_and_sanitization() {
        assert_eq!(sanitize_zoom(1.0), 1.0);
        assert_eq!(sanitize_zoom(0.0), 1.0);
        assert_eq!(sanitize_zoom(f32::NAN), 1.0);
        assert_eq!(sanitize_zoom(f32::INFINITY), 1.0);
        assert_eq!(sanitize_zoom(0.01), 0.25);
        assert_eq!(sanitize_zoom(99.0), 5.0);
    }

    #[test]
    fn zoom_in_and_out_follow_step_table() {
        assert_eq!(zoom_in(1.0), 1.1);
        assert_eq!(zoom_in(1.1), 1.25);
        assert_eq!(zoom_in(2.0), 2.5);
        assert_eq!(zoom_in(4.0), 5.0);
        assert_eq!(zoom_in(5.0), 5.0);
        assert_eq!(zoom_in(99.0), 5.0);

        assert_eq!(zoom_out(1.0), 0.9);
        assert_eq!(zoom_out(0.9), 0.8);
        assert_eq!(zoom_out(2.0), 1.75);
        assert_eq!(zoom_out(0.25), 0.25);
        assert_eq!(zoom_out(0.01), 0.25);
        assert_eq!(zoom_reset(), 1.0);
    }

    #[test]
    fn zoom_steps_are_strictly_increasing() {
        for pair in ZOOM_STEPS.windows(2) {
            assert!(pair[1] > pair[0], "steps must be strictly increasing");
        }
        assert_eq!(ZOOM_STEPS[0], MIN_ZOOM);
        assert_eq!(ZOOM_STEPS[ZOOM_STEPS.len() - 1], MAX_ZOOM);
    }

    #[test]
    fn session_and_undo_capture_live_snapshots() {
        use browser_common::{KeyEvent, Modifiers};

        let dir = TempDir::new("live-snapshots");
        let file_a = dir.write("a.html", "<title>Page A</title><p>a</p>");
        let file_b = dir.write(
            "b.html",
            "<title>Form B</title><input id='name' name='n'><div style='height:2400px'></div>",
        );
        let url_a = Url::from_file_path(&file_a).unwrap();
        let url_b = Url::from_file_path(&file_b).unwrap();

        let config = Config::default();
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let net = NetClient::new(NetConfig::default().with_caches_disabled()).unwrap();
        let mut manager = TabManager::new(
            config,
            net,
            storage,
            Size::new(800.0, 600.0),
            1.0,
            false,
            1.0,
        );
        manager.spawn_tab(Some(url_a.clone()), None, false);
        manager.spawn_tab(Some(url_a.clone()), None, false);
        let tab_id = manager.slots[1].id;
        manager.slots[1].send(UiToEngine::Navigate {
            tab_id,
            url: url_b.clone(),
            referrer: None,
        });
        let events = wait_events(&manager, 1, |event| match event {
            EngineToUi::LoadFinished { final_url, .. } => *final_url == url_b,
            _ => false,
        });
        assert!(
            events.iter().any(|event| matches!(
                event,
                EngineToUi::LoadFinished { final_url, .. } if *final_url == url_b
            )),
            "form page did not load"
        );

        manager.slots[1].send(UiToEngine::KeyInput {
            tab_id,
            key: KeyEvent::new("Tab", "Tab", None, Modifiers::NONE),
        });
        manager.slots[1].send(UiToEngine::TextInput {
            tab_id,
            text: "saved".to_string(),
        });
        manager.slots[1].send(UiToEngine::Scroll {
            tab_id,
            delta_x: 0.0,
            delta_y: 450.0,
        });
        manager.slots[1].send(UiToEngine::SetZoom { tab_id, zoom: 1.25 });
        let live = manager.slots[1]
            .worker
            .as_ref()
            .unwrap()
            .capture_snapshot(Duration::from_secs(5))
            .expect("live snapshot");
        assert!(live.scroll_y > 400.0, "scroll {}", live.scroll_y);
        assert!((live.zoom - 1.25).abs() < 1.0e-4);
        assert_eq!(live.history_stack.len(), 2);
        assert_eq!(live.history_index, 1);
        assert!(
            live.form_drafts.iter().any(|draft| draft.value == "saved"),
            "drafts {:?}",
            live.form_drafts
        );

        let rows = manager.session_rows();
        assert_eq!(rows.len(), 2);
        assert!(rows[1].scroll_y > 400.0, "row scroll {}", rows[1].scroll_y);
        assert!((rows[1].zoom_level - 1.25).abs() < 1.0e-4);
        assert!(
            rows[1].history_json.contains("\"index\":1"),
            "{}",
            rows[1].history_json
        );
        assert!(rows[1].form_drafts_json.contains("saved"));

        let outcome = manager.close_slot(1);
        assert!(outcome.was_active);
        assert_eq!(manager.closed.len(), 1);
        let closed_snapshot = manager.closed[0].snapshot.clone();
        assert!(closed_snapshot.scroll_y > 400.0);
        assert_eq!(closed_snapshot.history_stack.len(), 2);
        assert_eq!(closed_snapshot.history_index, 1);
        assert!((closed_snapshot.zoom - 1.25).abs() < 1.0e-4);
        assert!(
            closed_snapshot
                .form_drafts
                .iter()
                .any(|draft| draft.value == "saved")
        );

        let reopened = manager.undo_close().expect("undo restores tab");
        assert_eq!(reopened.index, 1);
        let restored = manager.slots[1]
            .worker
            .as_ref()
            .unwrap()
            .capture_snapshot(Duration::from_secs(5))
            .expect("restored snapshot");
        assert!(
            restored.scroll_y > 400.0,
            "restored scroll {}",
            restored.scroll_y
        );
        assert_eq!(restored.history_stack.len(), 2);
        assert_eq!(restored.history_index, 1);
        assert!((restored.zoom - 1.25).abs() < 1.0e-4);
        assert!(
            restored
                .form_drafts
                .iter()
                .any(|draft| draft.value == "saved"),
            "restored drafts {:?}",
            restored.form_drafts
        );
        manager.shutdown_all();
    }

    #[test]
    fn pinned_tabs_move_after_existing_pinned_and_persist_order() {
        let dir = TempDir::new("pinned-order");
        let file_a = dir.write("a.html", "<title>A</title>");
        let file_b = dir.write("b.html", "<title>B</title>");
        let file_c = dir.write("c.html", "<title>C</title>");
        let url_a = Url::from_file_path(&file_a).unwrap();
        let url_b = Url::from_file_path(&file_b).unwrap();
        let url_c = Url::from_file_path(&file_c).unwrap();

        let config = Config::default();
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let net = NetClient::new(NetConfig::default().with_caches_disabled()).unwrap();
        let mut manager = TabManager::new(
            config,
            net,
            storage,
            Size::new(800.0, 600.0),
            1.0,
            false,
            1.0,
        );
        manager.spawn_tab(Some(url_a.clone()), None, false);
        manager.spawn_tab(Some(url_b.clone()), None, true);
        manager.spawn_tab(Some(url_c.clone()), None, true);
        let ids: Vec<TabId> = manager.slots.iter().map(|slot| slot.id).collect();
        assert_eq!(ids, vec![TabId(1), TabId(2), TabId(3)]);
        assert_eq!(manager.active, 0);

        assert!(manager.set_pinned(ids[2], true));
        assert_eq!(
            manager.slots.iter().map(|slot| slot.id).collect::<Vec<_>>(),
            vec![TabId(3), TabId(1), TabId(2)]
        );
        assert_eq!(manager.slots[manager.active].id, TabId(1));

        assert!(manager.set_pinned(ids[1], true));
        assert_eq!(
            manager.slots.iter().map(|slot| slot.id).collect::<Vec<_>>(),
            vec![TabId(3), TabId(2), TabId(1)]
        );
        assert_eq!(manager.slots[manager.active].id, TabId(1));
        assert!(!manager.set_pinned(ids[1], true), "already pinned");

        assert!(manager.set_pinned(ids[2], false));
        assert_eq!(
            manager.slots.iter().map(|slot| slot.id).collect::<Vec<_>>(),
            vec![TabId(2), TabId(3), TabId(1)]
        );
        assert_eq!(manager.slots[manager.active].id, TabId(1));

        let rows = manager.session_rows();
        assert_eq!(
            rows.iter().map(|row| row.url.clone()).collect::<Vec<_>>(),
            vec![url_b.to_string(), url_c.to_string(), url_a.to_string()]
        );
        assert!(rows[0].pinned);
        assert!(!rows[1].pinned);
        assert!(!rows[2].pinned);

        // Undo-close of a pinned tab restores it at the left end.
        let pinned_id = manager.slots[0].id;
        let _ = manager.close_slot(0);
        let reopened = manager.undo_close().expect("pinned tab restored");
        assert_eq!(reopened.index, 0);
        assert!(manager.slots[0].pinned);
        assert_ne!(manager.slots[0].id, pinned_id);
        assert_eq!(manager.slots[manager.active].id, manager.slots[0].id);
        manager.shutdown_all();
    }

    #[test]
    fn move_active_to_respects_pinned_sections() {
        let dir = TempDir::new("move-pinned");
        let mut urls = Vec::new();
        for name in ["a", "b", "c", "d"] {
            let path = dir.write(&format!("{name}.html"), &format!("<title>{name}</title>"));
            urls.push(Url::from_file_path(&path).unwrap());
        }
        let config = Config::default();
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let net = NetClient::new(NetConfig::default().with_caches_disabled()).unwrap();
        let mut manager = TabManager::new(
            config,
            net,
            storage,
            Size::new(800.0, 600.0),
            1.0,
            false,
            1.0,
        );
        for (index, url) in urls.into_iter().enumerate() {
            manager.spawn_tab(Some(url), None, index != 0);
        }
        let order = |manager: &TabManager| -> Vec<TabId> {
            manager.slots.iter().map(|slot| slot.id).collect()
        };
        assert_eq!(
            order(&manager),
            vec![TabId(1), TabId(2), TabId(3), TabId(4)]
        );
        assert_eq!(manager.active, 0);

        // Pin tab 2 then tab 1: order stays [2,1,3,4], active follows tab 1.
        assert!(manager.set_pinned(TabId(2), true));
        assert!(manager.set_pinned(TabId(1), true));
        assert_eq!(
            order(&manager),
            vec![TabId(2), TabId(1), TabId(3), TabId(4)]
        );
        assert_eq!(manager.slots[manager.active].id, TabId(1));

        // A pinned tab cannot be dragged into the unpinned region.
        assert!(!manager.move_active_to(3));
        assert_eq!(
            order(&manager),
            vec![TabId(2), TabId(1), TabId(3), TabId(4)]
        );
        assert_eq!(manager.active, 1);

        // Pinned tabs reorder within the pinned prefix.
        assert!(manager.move_active_to(0));
        assert_eq!(
            order(&manager),
            vec![TabId(1), TabId(2), TabId(3), TabId(4)]
        );
        assert_eq!(manager.active, 0);

        // Select unpinned tab 3; it cannot be dragged into the pinned prefix.
        manager.select_tab(2);
        assert_eq!(manager.slots[manager.active].id, TabId(3));
        assert!(!manager.move_active_to(0));
        assert_eq!(
            order(&manager),
            vec![TabId(1), TabId(2), TabId(3), TabId(4)]
        );
        assert_eq!(manager.active, 2);

        // Unpinned tabs reorder within the unpinned suffix.
        assert!(manager.move_active_to(3));
        assert_eq!(
            order(&manager),
            vec![TabId(1), TabId(2), TabId(4), TabId(3)]
        );
        assert_eq!(manager.active, 3);
        assert!(manager.move_active_to(2));
        assert_eq!(
            order(&manager),
            vec![TabId(1), TabId(2), TabId(3), TabId(4)]
        );
        assert_eq!(manager.active, 2);
        manager.shutdown_all();
    }

    #[test]
    fn frame_recycling_returns_buffers_to_owning_worker() {
        let config = Config::default();
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let net = NetClient::new(NetConfig::default().with_caches_disabled()).unwrap();
        let mut manager = TabManager::new(
            config,
            net,
            storage,
            Size::new(800.0, 600.0),
            1.0,
            false,
            1.0,
        );
        let blank = Url::parse("about:blank").unwrap();
        manager.spawn_tab(Some(blank.clone()), None, false);
        let frame = || RenderedFrame::new(4, 4, 1.0, vec![0xAA; 64]);

        // Direct recycle reaches the owning worker.
        assert!(manager.slots[0].recycle_frame(frame()));
        wait_recycled(&manager, 0, 1);
        assert!(
            !manager.slots[0].recycle_frame(RenderedFrame::new(0, 0, 1.0, Vec::new())),
            "empty buffers must not be recycled"
        );
        assert_eq!(
            manager.slots[0]
                .worker
                .as_ref()
                .map_or(0, TabWorker::recycled_frame_buffers),
            1
        );

        // Replacing a stored frame recycles the old buffer and keeps the new.
        manager.slots[0].frame = Some(frame());
        let new_frame = RenderedFrame::new(4, 4, 1.0, vec![0xBB; 64]);
        manager.slots[0].replace_frame(new_frame);
        assert_eq!(
            manager.slots[0]
                .frame
                .as_ref()
                .map(|stored| stored.pixels[0]),
            Some(0xBB)
        );
        wait_recycled(&manager, 0, 2);

        // Switching tabs recycles the outgoing tab's frame.
        manager.spawn_tab(Some(blank), None, true);
        manager.slots[0].frame = Some(frame());
        assert!(manager.select_tab(1).is_some());
        assert!(manager.slots[0].frame.is_none());
        wait_recycled(&manager, 0, 3);

        // Closing a tab with a stored frame and a dead worker drops safely.
        manager.slots[1].frame = Some(frame());
        let outcome = manager.close_slot(1);
        assert!(outcome.was_active);
        assert!(manager.slots[0].frame.is_none());

        // Suspended slots without a worker drop frames safely.
        let last = manager.slots.len() - 1;
        manager.slots[last].worker = None;
        manager.slots[last].frame = Some(frame());
        manager.slots[last].recycle_stored_frame();
        assert!(manager.slots[last].frame.is_none());
        manager.shutdown_all();
    }

    #[test]
    fn suspend_slot_resets_suspending_when_send_fails() {
        let dir = TempDir::new("suspend-send-fail");
        let file_a = dir.write("a.html", "<title>A</title>");
        let file_b = dir.write("b.html", "<title>B</title>");
        let url_a = Url::from_file_path(&file_a).unwrap();
        let url_b = Url::from_file_path(&file_b).unwrap();
        let config = Config::default();
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let net = NetClient::new(NetConfig::default().with_caches_disabled()).unwrap();
        let mut manager = TabManager::new(
            config,
            net,
            storage,
            Size::new(800.0, 600.0),
            1.0,
            false,
            1.0,
        );
        manager.spawn_tab(Some(url_a), None, false);
        manager.spawn_tab(Some(url_b), None, true);
        let id = manager.slots[1].id;
        let _ = manager.slots[1].send(UiToEngine::CloseTab { tab_id: id });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let disconnected = matches!(
                manager.slots[1]
                    .worker
                    .as_ref()
                    .map(|worker| worker.events.recv_timeout(Duration::from_millis(10))),
                Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected))
            );
            if disconnected
                && !manager.slots[1].send(UiToEngine::SetVisibility {
                    tab_id: id,
                    visible: false,
                })
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "worker command channel did not close"
            );
        }
        assert!(!manager.suspend_slot(1), "worker channel is closed");
        assert!(!manager.slots[1].suspending);
        manager.shutdown_all();
    }
}
