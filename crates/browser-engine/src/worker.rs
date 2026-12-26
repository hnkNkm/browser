//! Tab worker thread actor wrapping a [`PageEngine`] behind channels.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use browser_common::{EngineToUi, TabId, UiToEngine, Url};
use browser_net::NetClient;
use browser_storage::Storage;

use crate::config::EngineConfig;
use crate::page::PageEngine;
use crate::util::{about_blank_url, unix_now_ms};

const TICK_INTERVAL: Duration = Duration::from_millis(50);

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
                );
            })
            .ok();
        Self {
            tab_id,
            commands: cmd_tx,
            events: evt_rx,
            wake,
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

    /// Close the command channel, wait for the worker thread to exit and
    /// release resources.
    pub fn shutdown(self) {
        let Self {
            tab_id: _,
            commands,
            events,
            wake: _,
            join,
        } = self;
        drop(commands);
        if let Some(handle) = join {
            let _ = handle.join();
        }
        drop(events);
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
    page: &mut PageEngine,
    sender: &Sender<EngineToUi>,
) -> bool {
    let last_url: Url =
        catch_unwind(AssertUnwindSafe(|| page.url().clone())).unwrap_or_else(|_| about_blank_url());
    *page = PageEngine::new(tab_id, cfg.clone(), net.clone(), storage.clone());
    let events = page.crash_page(&last_url, "The tab crashed while rendering this page.");
    send_events(sender, events)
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

fn tick_page(
    tab_id: TabId,
    cfg: &EngineConfig,
    net: &NetClient,
    storage: &Option<Arc<Mutex<Storage>>>,
    page: &mut PageEngine,
    tx: &Sender<EngineToUi>,
    wake: &Mutex<Option<WakeCallback>>,
) -> bool {
    let now_ms = unix_now_ms();
    let result = catch_unwind(AssertUnwindSafe(|| page.tick(now_ms)));
    match result {
        Ok(events) => send_events_and_wake(tx, wake, events),
        Err(_) => recover_page(tab_id, cfg, net, storage, page, tx),
    }
}

fn run_worker_loop(
    tab_id: TabId,
    cfg: EngineConfig,
    net: NetClient,
    storage: Option<Arc<Mutex<Storage>>>,
    rx: Receiver<UiToEngine>,
    tx: Sender<EngineToUi>,
    wake: Arc<Mutex<Option<WakeCallback>>>,
) {
    let mut page = PageEngine::new(tab_id, cfg.clone(), net.clone(), storage.clone());
    let mut pending: VecDeque<UiToEngine> = VecDeque::new();
    let mut next_tick = Instant::now() + TICK_INTERVAL;
    loop {
        if Instant::now() >= next_tick {
            if !tick_page(tab_id, &cfg, &net, &storage, &mut page, &tx, &wake) {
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
        let result = catch_unwind(AssertUnwindSafe(|| page.handle_command(command)));
        match result {
            Ok(events) => {
                if !send_events_and_wake(&tx, &wake, events) {
                    break;
                }
            }
            Err(_) => {
                if !recover_page(tab_id, &cfg, &net, &storage, &mut page, &tx) {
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
