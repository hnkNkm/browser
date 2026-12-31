//! Tab worker thread actor wrapping a [`PageEngine`] behind channels.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use browser_common::{EngineToUi, Size, TabId, TabSnapshot, UiToEngine, Url};
use browser_net::{CancellationToken, NetClient};
use browser_storage::Storage;

use crate::config::EngineConfig;
use crate::page::PageEngine;
use crate::util::{about_blank_url, unix_now_ms};

const TICK_INTERVAL: Duration = Duration::from_millis(50);
/// Maximum time `shutdown` waits for the worker thread to exit before
/// detaching it. Keeps UI-thread shutdown bounded even if a worker is busy.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(150);
/// Tolerance for treating two queued pointer positions as the same stationary
/// pointer during scroll-burst coalescing.
const POINTER_POSITION_EPSILON: f32 = 0.01;

/// Callback invoked after the worker sends events so the UI event loop can
/// wake immediately instead of waiting for its polling timer.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Handle to a tab engine running on a dedicated OS thread.
///
/// Commands are sent through [`TabWorker::commands`]; notifications arrive on
/// [`TabWorker::events`]. The worker ticks the engine every ~50 ms so
/// JavaScript timers and microtasks advance even without UI commands.
pub struct TabWorker {
    /// Tab this worker serves.
    pub tab_id: TabId,
    /// Channel for sending commands to the engine thread.
    pub commands: Sender<UiToEngine>,
    /// Channel receiving engine notifications.
    pub events: Receiver<EngineToUi>,
    wake: Arc<Mutex<Option<WakeCallback>>>,
    cancel: Arc<Mutex<Option<CancellationToken>>>,
    snapshot: Arc<Mutex<Option<(u64, TabSnapshot)>>>,
    next_snapshot_id: AtomicU64,
    recycled: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

impl TabWorker {
    /// Spawn a worker thread that owns a fresh [`PageEngine`] for `tab_id`.
    ///
    /// The engine starts at `about:blank`; send
    /// [`UiToEngine::Navigate`] to load a page.
    pub fn spawn(
        tab_id: TabId,
        cfg: EngineConfig,
        net: NetClient,
        storage: Option<Arc<Mutex<Storage>>>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<UiToEngine>();
        let (evt_tx, evt_rx) = mpsc::channel::<EngineToUi>();
        let spawn_cfg = cfg.clone();
        let spawn_net = net.clone();
        let spawn_storage = storage.clone();
        let worker_cmd_tx = cmd_tx.clone();
        let wake: Arc<Mutex<Option<WakeCallback>>> = Arc::new(Mutex::new(None));
        let thread_wake = Arc::clone(&wake);
        let cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
        let thread_cancel = Arc::clone(&cancel);
        let snapshot: Arc<Mutex<Option<(u64, TabSnapshot)>>> = Arc::new(Mutex::new(None));
        let thread_snapshot = Arc::clone(&snapshot);
        let recycled: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
        let thread_recycled = Arc::clone(&recycled);
        let join = std::thread::Builder::new()
            .name(format!("tab-engine-{}", tab_id.raw()))
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                run_worker_loop(
                    tab_id,
                    spawn_cfg,
                    spawn_net,
                    spawn_storage,
                    worker_cmd_tx,
                    cmd_rx,
                    evt_tx,
                    thread_wake,
                    thread_cancel,
                    thread_snapshot,
                    thread_recycled,
                );
            })
            .ok();
        Self {
            tab_id,
            commands: cmd_tx,
            events: evt_rx,
            wake,
            cancel,
            snapshot,
            next_snapshot_id: AtomicU64::new(1),
            recycled,
            join,
        }
    }

    /// Number of `RecycleFrameBuffer` commands processed by this worker.
    pub fn recycled_frame_buffers(&self) -> u64 {
        self.recycled.load(Ordering::Relaxed)
    }

    /// Register a callback invoked after the worker sends events.
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        let callback: WakeCallback = Arc::new(wake);
        *self
            .wake
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(callback);
    }

    /// Cancel the in-flight navigation fetch immediately, if any.
    pub fn cancel_active(&self) -> bool {
        let token = self
            .cancel
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        if let Some(token) = token {
            token.cancel();
            true
        } else {
            false
        }
    }

    /// Ask the engine thread for a live snapshot, waiting at most `timeout`.
    ///
    /// Returns `None` when the worker is busy/unresponsive or disconnected.
    pub fn capture_snapshot(&self, timeout: Duration) -> Option<TabSnapshot> {
        let request_id = self.next_snapshot_id.fetch_add(1, Ordering::Relaxed);
        *self
            .snapshot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
        if self
            .commands
            .send(UiToEngine::CaptureSnapshot {
                tab_id: self.tab_id,
                request_id,
            })
            .is_err()
        {
            return None;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let mut slot = self
                .snapshot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some((got_id, snapshot)) = slot.take() {
                if got_id == request_id {
                    return Some(snapshot);
                }
                continue;
            }
            drop(slot);
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn signal_close(&self) {
        self.cancel_active();
        let _ = self.commands.send(UiToEngine::CloseTab {
            tab_id: self.tab_id,
        });
    }

    /// Close the worker and wait a bounded time for the thread to exit.
    ///
    /// The active fetch is cancelled first and `CloseTab` is queued so the
    /// worker normally exits immediately; if it is still busy after the
    /// timeout the thread is detached instead of stalling the UI thread.
    pub fn shutdown(mut self) {
        self.signal_close();
        if let Some(handle) = self.join.take() {
            let (done_tx, done_rx) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("tab-engine-reaper".to_string())
                .spawn(move || {
                    let _ = handle.join();
                    let _ = done_tx.send(());
                });
            if spawned.is_ok() {
                let _ = done_rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT);
            }
        }
    }
}

impl Drop for TabWorker {
    fn drop(&mut self) {
        self.signal_close();
    }
}

fn send_events(sender: &Sender<EngineToUi>, events: Vec<EngineToUi>) -> bool {
    for event in events {
        if sender.send(event).is_err() {
            return false;
        }
    }
    true
}

fn send_events_and_wake(
    sender: &Sender<EngineToUi>,
    wake: &Mutex<Option<WakeCallback>>,
    events: Vec<EngineToUi>,
) -> bool {
    let had_events = !events.is_empty();
    if !send_events(sender, events) {
        return false;
    }
    if had_events {
        let callback = wake
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Some(callback) = callback {
            callback();
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn recover_page(
    tab_id: TabId,
    cfg: &EngineConfig,
    net: &NetClient,
    storage: &Option<Arc<Mutex<Storage>>>,
    cancel: &Arc<Mutex<Option<CancellationToken>>>,
    cmd_tx: &Sender<UiToEngine>,
    page: &mut PageEngine,
    sender: &Sender<EngineToUi>,
) -> bool {
    let last_url: Url =
        catch_unwind(AssertUnwindSafe(|| page.url().clone())).unwrap_or_else(|_| about_blank_url());
    *page = PageEngine::new(tab_id, cfg.clone(), net.clone(), storage.clone());
    page.set_retain_last_frame(false);
    page.set_cancel_handle(Arc::clone(cancel));
    page.set_stream_wake_sender(cmd_tx.clone());
    page.set_cancellation(None);
    let events = page.crash_page(&last_url, "The tab crashed while rendering this page.");
    send_events(sender, events)
}

/// Track the latest viewport/scale from `Resize` commands so crash recovery
/// recreates the engine with the current geometry instead of spawn defaults.
fn record_resize_config(cfg: &mut EngineConfig, command: &UiToEngine) {
    if let UiToEngine::Resize {
        width,
        height,
        scale_factor,
        ..
    } = command
    {
        cfg.viewport = Size::new(
            (*width).clamp(1, 16_384) as f32,
            (*height).clamp(1, 16_384) as f32,
        );
        if scale_factor.is_finite() && *scale_factor > 0.0 {
            cfg.scale_factor = scale_factor.clamp(0.25, 8.0);
        }
    }
}

fn is_scroll_command(command: &UiToEngine) -> bool {
    matches!(command, UiToEngine::Scroll { .. })
}

fn is_resize_command(command: &UiToEngine) -> bool {
    matches!(command, UiToEngine::Resize { .. })
}

fn is_pointer_move_command(command: &UiToEngine) -> bool {
    matches!(command, UiToEngine::PointerMove { .. })
}

fn pointer_position_matches(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() <= POINTER_POSITION_EPSILON && (a.1 - b.1).abs() <= POINTER_POSITION_EPSILON
}

/// Whether a queued command is already available to process before an early
/// (zero-delay hover) tick. Any command pulled from `rx` is moved to
/// `pending` so channel ordering is preserved.
fn queued_command_ready(pending: &mut VecDeque<UiToEngine>, rx: &Receiver<UiToEngine>) -> bool {
    if !pending.is_empty() {
        return true;
    }
    match rx.try_recv() {
        Ok(command) => {
            pending.push_back(command);
            true
        }
        Err(TryRecvError::Empty | TryRecvError::Disconnected) => false,
    }
}

/// Whether a due tick is the periodic ~50 ms tick (rather than an early
/// zero-delay hover wake). Periodic ticks are bounded even during continuous
/// scrolling so JS timers/lifecycle work cannot starve.
fn tick_is_periodic(now: Instant, last_tick: Option<Instant>) -> bool {
    last_tick.is_none_or(|last| now.saturating_duration_since(last) >= TICK_INTERVAL)
}

/// Decide whether a due tick should run now or yield to queued commands.
///
/// Early hover wakes must not block queued `Scroll`/`PointerMove` commands;
/// otherwise every wheel event pays a full hover style recomputation before
/// the next scroll frame, or a pointer-move burst restyles between moves.
/// Periodic ticks still run at their cadence so timers cannot starve.
fn should_run_tick(
    now: Instant,
    deadline: Instant,
    last_tick: Option<Instant>,
    command_ready: bool,
) -> bool {
    if now < deadline {
        return false;
    }
    tick_is_periodic(now, last_tick) || !command_ready
}

/// Merge consecutive queued `Scroll` commands into the first one. The first
/// non-scroll command encountered is moved to `pending` so command ordering is
/// preserved.
///
/// Stationary `PointerMove` commands interleaved with scrolls (matching the
/// last pointer position already processed) are deferred after the merged
/// scroll burst: the scroll target cannot change for an unchanged pointer and
/// hover is refreshed once at the final offset instead of between every
/// command. Any other command preserves exact ordering.
fn merge_queued_scrolls(
    first: UiToEngine,
    rx: &Receiver<UiToEngine>,
    pending: &mut VecDeque<UiToEngine>,
    last_pointer: Option<(f32, f32)>,
) -> UiToEngine {
    let UiToEngine::Scroll {
        tab_id,
        delta_x: mut total_x,
        delta_y: mut total_y,
    } = first
    else {
        return first;
    };
    let mut deferred_pointer: Option<UiToEngine> = None;
    loop {
        match rx.try_recv() {
            Ok(UiToEngine::Scroll {
                tab_id: next_tab,
                delta_x,
                delta_y,
            }) if next_tab == tab_id => {
                total_x += delta_x;
                total_y += delta_y;
            }
            Ok(UiToEngine::PointerMove {
                tab_id: next_tab,
                x,
                y,
            }) if next_tab == tab_id
                && x.is_finite()
                && y.is_finite()
                && last_pointer.is_some_and(|prev| pointer_position_matches(prev, (x, y))) =>
            {
                deferred_pointer = Some(UiToEngine::PointerMove {
                    tab_id: next_tab,
                    x,
                    y,
                });
            }
            Ok(other) => {
                if let Some(pointer) = deferred_pointer.take() {
                    pending.push_back(pointer);
                }
                pending.push_back(other);
                break;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => {
                if let Some(pointer) = deferred_pointer.take() {
                    pending.push_back(pointer);
                }
                break;
            }
        }
    }
    UiToEngine::Scroll {
        tab_id,
        delta_x: total_x,
        delta_y: total_y,
    }
}

/// Merge consecutive queued `Resize` commands for the same tab, keeping the
/// latest viewport/scale. The first non-resize command is moved to `pending`
/// so command ordering is preserved.
fn merge_queued_resizes(
    first: UiToEngine,
    rx: &Receiver<UiToEngine>,
    pending: &mut VecDeque<UiToEngine>,
) -> UiToEngine {
    let UiToEngine::Resize {
        tab_id,
        width: mut latest_width,
        height: mut latest_height,
        scale_factor: mut latest_scale,
    } = first
    else {
        return first;
    };
    loop {
        match rx.try_recv() {
            Ok(UiToEngine::Resize {
                tab_id: next_tab,
                width,
                height,
                scale_factor,
            }) if next_tab == tab_id => {
                latest_width = width;
                latest_height = height;
                latest_scale = scale_factor;
            }
            Ok(other) => {
                pending.push_back(other);
                break;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    UiToEngine::Resize {
        tab_id,
        width: latest_width,
        height: latest_height,
        scale_factor: latest_scale,
    }
}

/// Merge consecutive queued `PointerMove` commands for the same tab, keeping
/// the latest pointer position. The first non-move command is moved to
/// `pending` so command ordering is preserved.
fn merge_queued_pointer_moves(
    first: UiToEngine,
    rx: &Receiver<UiToEngine>,
    pending: &mut VecDeque<UiToEngine>,
) -> UiToEngine {
    let UiToEngine::PointerMove {
        tab_id,
        x: mut latest_x,
        y: mut latest_y,
    } = first
    else {
        return first;
    };
    loop {
        match rx.try_recv() {
            Ok(UiToEngine::PointerMove {
                tab_id: next_tab,
                x,
                y,
            }) if next_tab == tab_id => {
                latest_x = x;
                latest_y = y;
            }
            Ok(other) => {
                pending.push_back(other);
                break;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    UiToEngine::PointerMove {
        tab_id,
        x: latest_x,
        y: latest_y,
    }
}

#[allow(clippy::too_many_arguments)]
/// Keep the earlier of an existing wake deadline and a freshly computed one.
///
/// Handling a command must not push out a previously scheduled JS timer tick:
/// `PageEngine::next_wake_deadline` reports timer delays relative to the last
/// tick, so recomputing it on every media/timeupdate command would otherwise
/// starve timers while media is playing.
fn earlier_deadline(existing: Option<Instant>, recomputed: Option<Instant>) -> Option<Instant> {
    match (existing, recomputed) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn tick_page(
    tab_id: TabId,
    cfg: &EngineConfig,
    net: &NetClient,
    storage: &Option<Arc<Mutex<Storage>>>,
    cancel: &Arc<Mutex<Option<CancellationToken>>>,
    cmd_tx: &Sender<UiToEngine>,
    page: &mut PageEngine,
    tx: &Sender<EngineToUi>,
    wake: &Mutex<Option<WakeCallback>>,
) -> bool {
    let now_ms = unix_now_ms();
    let result = catch_unwind(AssertUnwindSafe(|| page.tick(now_ms)));
    match result {
        Ok(events) => send_events_and_wake(tx, wake, events),
        Err(_) => recover_page(tab_id, cfg, net, storage, cancel, cmd_tx, page, tx),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker_loop(
    tab_id: TabId,
    cfg: EngineConfig,
    net: NetClient,
    storage: Option<Arc<Mutex<Storage>>>,
    cmd_tx: Sender<UiToEngine>,
    rx: Receiver<UiToEngine>,
    tx: Sender<EngineToUi>,
    wake: Arc<Mutex<Option<WakeCallback>>>,
    cancel: Arc<Mutex<Option<CancellationToken>>>,
    snapshot: Arc<Mutex<Option<(u64, TabSnapshot)>>>,
    recycled: Arc<AtomicU64>,
) {
    let mut live_cfg = cfg;
    let mut page = PageEngine::new(tab_id, live_cfg.clone(), net.clone(), storage.clone());
    page.set_retain_last_frame(false);
    page.set_cancel_handle(Arc::clone(&cancel));
    page.set_stream_wake_sender(cmd_tx.clone());
    let mut pending: VecDeque<UiToEngine> = VecDeque::new();
    let mut next_tick: Option<Instant> = Some(Instant::now() + TICK_INTERVAL);
    let mut last_tick: Option<Instant> = None;
    let mut last_pointer: Option<(f32, f32)> = None;
    loop {
        let now = Instant::now();
        if let Some(deadline) = next_tick
            && now >= deadline
        {
            let command_ready =
                !tick_is_periodic(now, last_tick) && queued_command_ready(&mut pending, &rx);
            if should_run_tick(now, deadline, last_tick, command_ready) {
                if !tick_page(
                    tab_id, &live_cfg, &net, &storage, &cancel, &cmd_tx, &mut page, &tx, &wake,
                ) {
                    break;
                }
                last_tick = Some(Instant::now());
                next_tick = page.next_wake_deadline();
            }
        }
        let command = if let Some(command) = pending.pop_front() {
            command
        } else if let Some(deadline) = next_tick {
            let timeout = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(timeout) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(command) => command,
                Err(_) => break,
            }
        };
        if matches!(command, UiToEngine::RecycleFrameBuffer { .. }) {
            recycled.fetch_add(1, Ordering::Relaxed);
        }
        if matches!(command, UiToEngine::CloseTab { .. }) {
            let events = match catch_unwind(AssertUnwindSafe(|| page.handle_command(command))) {
                Ok(events) => events,
                Err(_) => page.crash_page(&about_blank_url(), "tab crashed"),
            };
            let _ = send_events(&tx, events);
            break;
        }
        let command = if is_scroll_command(&command) {
            merge_queued_scrolls(command, &rx, &mut pending, last_pointer)
        } else if is_resize_command(&command) {
            merge_queued_resizes(command, &rx, &mut pending)
        } else if is_pointer_move_command(&command) {
            merge_queued_pointer_moves(command, &rx, &mut pending)
        } else {
            command
        };
        if let UiToEngine::PointerMove { x, y, .. } = &command
            && x.is_finite()
            && y.is_finite()
        {
            last_pointer = Some((*x, *y));
        }
        if let UiToEngine::CaptureSnapshot { request_id, .. } = &command {
            let request_id = *request_id;
            let captured = catch_unwind(AssertUnwindSafe(|| page.snapshot())).ok();
            match captured {
                Some(captured) => {
                    *snapshot.lock().unwrap_or_else(|poison| poison.into_inner()) =
                        Some((request_id, captured));
                    let callback = wake
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .clone();
                    if let Some(callback) = callback {
                        callback();
                    }
                }
                None => {
                    if !recover_page(
                        tab_id, &live_cfg, &net, &storage, &cancel, &cmd_tx, &mut page, &tx,
                    ) {
                        break;
                    }
                }
            }
            continue;
        }
        record_resize_config(&mut live_cfg, &command);
        let result = catch_unwind(AssertUnwindSafe(|| page.handle_command(command)));
        match result {
            Ok(events) => {
                if !send_events_and_wake(&tx, &wake, events) {
                    break;
                }
            }
            Err(_) => {
                if !recover_page(
                    tab_id, &live_cfg, &net, &storage, &cancel, &cmd_tx, &mut page, &tx,
                ) {
                    break;
                }
            }
        }
        next_tick = earlier_deadline(next_tick, page.next_wake_deadline());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn scroll(delta_x: f32, delta_y: f32) -> UiToEngine {
        UiToEngine::Scroll {
            tab_id: TabId(1),
            delta_x,
            delta_y,
        }
    }

    #[test]
    fn earlier_deadline_keeps_scheduled_timer_against_recomputed_delay() {
        let now = Instant::now();
        let scheduled = now + Duration::from_millis(100);
        let recomputed = now + Duration::from_millis(1200);
        assert_eq!(
            earlier_deadline(Some(scheduled), Some(recomputed)),
            Some(scheduled)
        );
        assert_eq!(earlier_deadline(None, Some(recomputed)), Some(recomputed));
        assert_eq!(earlier_deadline(Some(scheduled), None), Some(scheduled));
        assert_eq!(earlier_deadline(None, None), None);
        let sooner = now + Duration::from_millis(10);
        assert_eq!(
            earlier_deadline(Some(scheduled), Some(sooner)),
            Some(sooner)
        );
    }

    #[test]
    fn merge_queued_scrolls_combines_and_preserves_order() {
        let (tx, rx) = mpsc::channel();
        tx.send(scroll(1.0, 2.0)).unwrap();
        tx.send(scroll(3.0, 4.5)).unwrap();
        tx.send(UiToEngine::SetZoom {
            tab_id: TabId(1),
            zoom: 1.5,
        })
        .unwrap();
        tx.send(scroll(5.0, 6.0)).unwrap();

        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_scrolls(first, &rx, &mut pending, None);
        match merged {
            UiToEngine::Scroll {
                tab_id,
                delta_x,
                delta_y,
            } => {
                assert_eq!(tab_id, TabId(1));
                assert_eq!(delta_x, 4.0);
                assert_eq!(delta_y, 6.5);
            }
            other => panic!("expected merged scroll, got {other:?}"),
        }
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            pending.front(),
            Some(UiToEngine::SetZoom { zoom, .. }) if (*zoom - 1.5).abs() < f32::EPSILON
        ));
        // The scroll after the non-scroll command stays queued in order.
        assert!(matches!(
            rx.try_recv(),
            Ok(UiToEngine::Scroll { delta_x, delta_y, .. })
                if delta_x == 5.0 && delta_y == 6.0
        ));
    }

    #[test]
    fn recover_page_preserves_latest_viewport_and_scale() {
        let config = browser_storage::Config::default();
        let net =
            NetClient::new(browser_net::NetConfig::from_config(&config).with_caches_disabled())
                .unwrap();
        let mut cfg = EngineConfig::from_config(config);
        let mut page = PageEngine::new(TabId(1), cfg.clone(), net.clone(), None);
        record_resize_config(
            &mut cfg,
            &UiToEngine::Resize {
                tab_id: TabId(1),
                width: 640,
                height: 480,
                scale_factor: 2.0,
            },
        );
        let cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
        page.set_cancel_handle(Arc::clone(&cancel));
        let (tx, rx) = mpsc::channel();
        let (cmd_tx, _cmd_rx) = mpsc::channel();
        assert!(recover_page(
            TabId(1),
            &cfg,
            &net,
            &None,
            &cancel,
            &cmd_tx,
            &mut page,
            &tx,
        ));
        assert_eq!(page.viewport(), Size::new(640.0, 480.0));
        assert!((page.scale_factor() - 2.0).abs() < f32::EPSILON);
        let events: Vec<EngineToUi> = rx.try_iter().collect();
        let frame = events.iter().find_map(|event| match event {
            EngineToUi::FrameReady { frame, .. } => Some(frame),
            _ => None,
        });
        let frame = frame.expect("crash page frame");
        assert_eq!((frame.width, frame.height), (1280, 960));
    }

    #[test]
    fn merge_queued_scrolls_coalesces_across_stationary_pointer_moves() {
        let (tx, rx) = mpsc::channel();
        tx.send(scroll(1.0, 2.0)).unwrap();
        tx.send(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: 10.0,
            y: 20.0,
        })
        .unwrap();
        tx.send(scroll(3.0, 4.0)).unwrap();
        tx.send(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: 10.005,
            y: 19.998,
        })
        .unwrap();
        tx.send(scroll(5.0, 6.0)).unwrap();
        tx.send(UiToEngine::SetZoom {
            tab_id: TabId(1),
            zoom: 1.5,
        })
        .unwrap();

        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_scrolls(first, &rx, &mut pending, Some((10.0, 20.0)));
        assert!(matches!(
            merged,
            UiToEngine::Scroll {
                delta_x,
                delta_y,
                ..
            } if (delta_x - 9.0).abs() < f32::EPSILON && (delta_y - 12.0).abs() < f32::EPSILON
        ));
        assert_eq!(pending.len(), 2);
        assert!(matches!(
            pending.front(),
            Some(UiToEngine::PointerMove { x, y, .. })
                if (*x - 10.005).abs() < f32::EPSILON && (*y - 19.998).abs() < f32::EPSILON
        ));
        assert!(matches!(
            pending.get(1),
            Some(UiToEngine::SetZoom { zoom, .. }) if (*zoom - 1.5).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn merge_queued_scrolls_preserves_order_across_moved_pointer() {
        let (tx, rx) = mpsc::channel();
        tx.send(scroll(1.0, 2.0)).unwrap();
        tx.send(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: 30.0,
            y: 40.0,
        })
        .unwrap();
        tx.send(scroll(3.0, 4.0)).unwrap();
        tx.send(UiToEngine::PointerDown {
            tab_id: TabId(1),
            x: 30.0,
            y: 40.0,
            button: browser_common::MouseButton::Left,
            modifiers: browser_common::Modifiers::NONE,
        })
        .unwrap();

        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_scrolls(first, &rx, &mut pending, Some((10.0, 20.0)));
        assert!(matches!(
            merged,
            UiToEngine::Scroll {
                delta_x,
                delta_y,
                ..
            } if (delta_x - 1.0).abs() < f32::EPSILON && (delta_y - 2.0).abs() < f32::EPSILON
        ));
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            pending.front(),
            Some(UiToEngine::PointerMove { x, y, .. }) if *x == 30.0 && *y == 40.0
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiToEngine::Scroll { delta_x, delta_y, .. })
                if (delta_x - 3.0).abs() < f32::EPSILON && (delta_y - 4.0).abs() < f32::EPSILON
        ));
        assert!(matches!(rx.try_recv(), Ok(UiToEngine::PointerDown { .. })));
    }

    #[test]
    fn queued_command_ready_preserves_order_without_consuming_when_pending() {
        let (tx, rx) = mpsc::channel();
        let mut pending = VecDeque::new();
        assert!(!queued_command_ready(&mut pending, &rx));

        tx.send(UiToEngine::SetZoom {
            tab_id: TabId(1),
            zoom: 1.25,
        })
        .unwrap();
        tx.send(scroll(1.0, 2.0)).unwrap();
        assert!(queued_command_ready(&mut pending, &rx));
        assert_eq!(pending.len(), 1);
        assert!(matches!(pending.front(), Some(UiToEngine::SetZoom { .. })));
        // While `pending` is non-empty no channel command is pulled out.
        assert!(queued_command_ready(&mut pending, &rx));
        assert_eq!(pending.len(), 1);
        pending.pop_front();
        assert!(queued_command_ready(&mut pending, &rx));
        assert!(matches!(pending.front(), Some(UiToEngine::Scroll { .. })));
        pending.pop_front();
        assert!(!queued_command_ready(&mut pending, &rx));
    }

    #[test]
    fn should_run_tick_yields_early_hover_to_queued_commands() {
        let now = Instant::now();
        let deadline = now;
        let recent_tick = Some(now.checked_sub(Duration::from_millis(10)).unwrap());
        assert!(
            !should_run_tick(now, deadline, recent_tick, true),
            "early hover tick must wait for queued commands"
        );
        assert!(should_run_tick(now, deadline, recent_tick, false));
        assert!(
            !should_run_tick(now, now + Duration::from_millis(1), recent_tick, false),
            "not due yet"
        );
        let old_tick = Some(now.checked_sub(TICK_INTERVAL).unwrap());
        assert!(
            should_run_tick(now, deadline, old_tick, true),
            "periodic ticks must still run during continuous commands"
        );
        assert!(should_run_tick(now, deadline, None, true));
        assert!(!tick_is_periodic(
            now,
            Some(now.checked_sub(Duration::from_millis(49)).unwrap())
        ));
        assert!(tick_is_periodic(
            now,
            Some(now.checked_sub(Duration::from_millis(50)).unwrap())
        ));
    }

    #[test]
    fn merge_queued_scrolls_handles_empty_queue() {
        let (tx, rx) = mpsc::channel::<UiToEngine>();
        tx.send(scroll(7.0, -3.0)).unwrap();
        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_scrolls(first, &rx, &mut pending, None);
        assert!(pending.is_empty());
        assert!(matches!(
            merged,
            UiToEngine::Scroll { delta_x, delta_y, .. }
                if delta_x == 7.0 && delta_y == -3.0
        ));
    }

    fn resize(width: u32, height: u32, scale_factor: f32) -> UiToEngine {
        UiToEngine::Resize {
            tab_id: TabId(1),
            width,
            height,
            scale_factor,
        }
    }

    #[test]
    fn merge_queued_resizes_keeps_latest_and_preserves_order() {
        let (tx, rx) = mpsc::channel();
        tx.send(resize(800, 600, 1.0)).unwrap();
        tx.send(resize(1280, 720, 1.0)).unwrap();
        tx.send(resize(1920, 1080, 1.5)).unwrap();
        tx.send(scroll(0.0, 40.0)).unwrap();
        tx.send(UiToEngine::SetZoom {
            tab_id: TabId(1),
            zoom: 1.25,
        })
        .unwrap();
        tx.send(resize(3840, 2160, 1.0)).unwrap();

        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_resizes(first, &rx, &mut pending);
        match merged {
            UiToEngine::Resize {
                tab_id,
                width,
                height,
                scale_factor,
            } => {
                assert_eq!(tab_id, TabId(1));
                assert_eq!((width, height), (1920, 1080));
                assert!((scale_factor - 1.5).abs() < f32::EPSILON);
            }
            other => panic!("expected merged resize, got {other:?}"),
        }
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            pending.front(),
            Some(UiToEngine::Scroll { delta_y, .. }) if (*delta_y - 40.0).abs() < f32::EPSILON
        ));
        // Commands after the first non-resize stay queued in order.
        assert!(matches!(
            rx.try_recv(),
            Ok(UiToEngine::SetZoom { zoom, .. }) if (zoom - 1.25).abs() < f32::EPSILON
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiToEngine::Resize {
                width: 3840,
                height: 2160,
                ..
            })
        ));
    }

    #[test]
    fn merge_queued_resizes_stops_before_close_and_snapshot() {
        let (tx, rx) = mpsc::channel();
        tx.send(resize(800, 600, 1.0)).unwrap();
        tx.send(resize(900, 700, 2.0)).unwrap();
        tx.send(UiToEngine::CaptureSnapshot {
            tab_id: TabId(1),
            request_id: 7,
        })
        .unwrap();
        tx.send(UiToEngine::CloseTab { tab_id: TabId(1) }).unwrap();

        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_resizes(first, &rx, &mut pending);
        assert!(matches!(
            merged,
            UiToEngine::Resize {
                width: 900,
                height: 700,
                ..
            }
        ));
        assert!(matches!(
            pending.front(),
            Some(UiToEngine::CaptureSnapshot { request_id: 7, .. })
        ));
        assert!(matches!(rx.try_recv(), Ok(UiToEngine::CloseTab { .. })));
    }

    #[test]
    fn merge_queued_pointer_moves_keeps_latest_and_preserves_order() {
        let (tx, rx) = mpsc::channel();
        tx.send(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: 1.0,
            y: 2.0,
        })
        .unwrap();
        tx.send(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: 10.0,
            y: 20.0,
        })
        .unwrap();
        tx.send(UiToEngine::PointerDown {
            tab_id: TabId(1),
            x: 30.0,
            y: 40.0,
            button: browser_common::MouseButton::Left,
            modifiers: browser_common::Modifiers::NONE,
        })
        .unwrap();
        tx.send(UiToEngine::PointerMove {
            tab_id: TabId(1),
            x: 99.0,
            y: 100.0,
        })
        .unwrap();

        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_pointer_moves(first, &rx, &mut pending);
        assert!(matches!(
            merged,
            UiToEngine::PointerMove { x, y, .. } if x == 10.0 && y == 20.0
        ));
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            pending.front(),
            Some(UiToEngine::PointerDown { .. })
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiToEngine::PointerMove { x, y, .. }) if x == 99.0 && y == 100.0
        ));
    }
}
