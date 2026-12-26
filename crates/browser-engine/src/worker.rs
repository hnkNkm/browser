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
        let wake: Arc<Mutex<Option<WakeCallback>>> = Arc::new(Mutex::new(None));
        let thread_wake = Arc::clone(&wake);
        let cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));
        let thread_cancel = Arc::clone(&cancel);
        let snapshot: Arc<Mutex<Option<(u64, TabSnapshot)>>> = Arc::new(Mutex::new(None));
        let thread_snapshot = Arc::clone(&snapshot);
        let join = std::thread::Builder::new()
            .name(format!("tab-engine-{}", tab_id.raw()))
            .spawn(move || {
                run_worker_loop(
                    tab_id,
                    spawn_cfg,
                    spawn_net,
                    spawn_storage,
                    cmd_rx,
                    evt_tx,
                    thread_wake,
                    thread_cancel,
                    thread_snapshot,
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
            join,
        }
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

fn recover_page(
    tab_id: TabId,
    cfg: &EngineConfig,
    net: &NetClient,
    storage: &Option<Arc<Mutex<Storage>>>,
    cancel: &Arc<Mutex<Option<CancellationToken>>>,
    page: &mut PageEngine,
    sender: &Sender<EngineToUi>,
) -> bool {
    let last_url: Url =
        catch_unwind(AssertUnwindSafe(|| page.url().clone())).unwrap_or_else(|_| about_blank_url());
    *page = PageEngine::new(tab_id, cfg.clone(), net.clone(), storage.clone());
    page.set_cancel_handle(Arc::clone(cancel));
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

/// Merge consecutive queued `Scroll` commands into the first one. The first
/// non-scroll command encountered is moved to `pending` so command ordering is
/// preserved.
fn merge_queued_scrolls(
    first: UiToEngine,
    rx: &Receiver<UiToEngine>,
    pending: &mut VecDeque<UiToEngine>,
) -> UiToEngine {
    let UiToEngine::Scroll {
        tab_id,
        delta_x: mut total_x,
        delta_y: mut total_y,
    } = first
    else {
        return first;
    };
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
            Ok(other) => {
                pending.push_back(other);
                break;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    UiToEngine::Scroll {
        tab_id,
        delta_x: total_x,
        delta_y: total_y,
    }
}

#[allow(clippy::too_many_arguments)]
fn tick_page(
    tab_id: TabId,
    cfg: &EngineConfig,
    net: &NetClient,
    storage: &Option<Arc<Mutex<Storage>>>,
    cancel: &Arc<Mutex<Option<CancellationToken>>>,
    page: &mut PageEngine,
    tx: &Sender<EngineToUi>,
    wake: &Mutex<Option<WakeCallback>>,
) -> bool {
    let now_ms = unix_now_ms();
    let result = catch_unwind(AssertUnwindSafe(|| page.tick(now_ms)));
    match result {
        Ok(events) => send_events_and_wake(tx, wake, events),
        Err(_) => recover_page(tab_id, cfg, net, storage, cancel, page, tx),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker_loop(
    tab_id: TabId,
    cfg: EngineConfig,
    net: NetClient,
    storage: Option<Arc<Mutex<Storage>>>,
    rx: Receiver<UiToEngine>,
    tx: Sender<EngineToUi>,
    wake: Arc<Mutex<Option<WakeCallback>>>,
    cancel: Arc<Mutex<Option<CancellationToken>>>,
    snapshot: Arc<Mutex<Option<(u64, TabSnapshot)>>>,
) {
    let mut live_cfg = cfg;
    let mut page = PageEngine::new(tab_id, live_cfg.clone(), net.clone(), storage.clone());
    page.set_cancel_handle(Arc::clone(&cancel));
    let mut pending: VecDeque<UiToEngine> = VecDeque::new();
    let mut next_tick = Instant::now() + TICK_INTERVAL;
    loop {
        if Instant::now() >= next_tick {
            if !tick_page(
                tab_id, &live_cfg, &net, &storage, &cancel, &mut page, &tx, &wake,
            ) {
                break;
            }
            next_tick = Instant::now() + TICK_INTERVAL;
        }
        let command = if let Some(command) = pending.pop_front() {
            command
        } else {
            let timeout = next_tick.saturating_duration_since(Instant::now());
            match rx.recv_timeout(timeout) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };
        if matches!(command, UiToEngine::CloseTab { .. }) {
            let events = match catch_unwind(AssertUnwindSafe(|| page.handle_command(command))) {
                Ok(events) => events,
                Err(_) => page.crash_page(&about_blank_url(), "tab crashed"),
            };
            let _ = send_events(&tx, events);
            break;
        }
        let command = if is_scroll_command(&command) {
            merge_queued_scrolls(command, &rx, &mut pending)
        } else {
            command
        };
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
                    if !recover_page(tab_id, &live_cfg, &net, &storage, &cancel, &mut page, &tx) {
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
                if !recover_page(tab_id, &live_cfg, &net, &storage, &cancel, &mut page, &tx) {
                    break;
                }
            }
        }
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
        let merged = merge_queued_scrolls(first, &rx, &mut pending);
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
        assert!(recover_page(
            TabId(1),
            &cfg,
            &net,
            &None,
            &cancel,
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
    fn merge_queued_scrolls_handles_empty_queue() {
        let (tx, rx) = mpsc::channel::<UiToEngine>();
        tx.send(scroll(7.0, -3.0)).unwrap();
        let first = rx.try_recv().unwrap();
        let mut pending = VecDeque::new();
        let merged = merge_queued_scrolls(first, &rx, &mut pending);
        assert!(pending.is_empty());
        assert!(matches!(
            merged,
            UiToEngine::Scroll { delta_x, delta_y, .. }
                if delta_x == 7.0 && delta_y == -3.0
        ));
    }
}
