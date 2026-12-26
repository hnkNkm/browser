//! Tab worker thread actor wrapping a [`PageEngine`] behind channels.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use browser_common::{EngineToUi, TabId, UiToEngine, Url};
use browser_net::NetClient;
use browser_storage::Storage;

use crate::config::EngineConfig;
use crate::page::PageEngine;
use crate::util::{about_blank_url, unix_now_ms};

const TICK_INTERVAL: Duration = Duration::from_millis(50);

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
        let join = std::thread::Builder::new()
            .name(format!("tab-engine-{}", tab_id.raw()))
            .spawn(move || {
                run_worker_loop(tab_id, spawn_cfg, spawn_net, spawn_storage, cmd_rx, evt_tx);
            })
            .ok();
        Self {
            tab_id,
            commands: cmd_tx,
            events: evt_rx,
            join,
        }
    }

    /// Close the command channel, wait for the worker thread to exit and
    /// release resources.
    pub fn shutdown(self) {
        let Self {
            tab_id: _,
            commands,
            events,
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

fn run_worker_loop(
    tab_id: TabId,
    cfg: EngineConfig,
    net: NetClient,
    storage: Option<Arc<Mutex<Storage>>>,
    rx: Receiver<UiToEngine>,
    tx: Sender<EngineToUi>,
) {
    let mut page = PageEngine::new(tab_id, cfg.clone(), net.clone(), storage.clone());
    loop {
        match rx.recv_timeout(TICK_INTERVAL) {
            Ok(cmd) => {
                if matches!(cmd, UiToEngine::CloseTab { .. }) {
                    let events = match catch_unwind(AssertUnwindSafe(|| page.handle_command(cmd))) {
                        Ok(events) => events,
                        Err(_) => page.crash_page(&about_blank_url(), "tab crashed"),
                    };
                    let _ = send_events(&tx, events);
                    break;
                }
                let result = catch_unwind(AssertUnwindSafe(|| page.handle_command(cmd)));
                match result {
                    Ok(events) => {
                        if !send_events(&tx, events) {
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
            Err(RecvTimeoutError::Timeout) => {
                let now_ms = unix_now_ms();
                let result = catch_unwind(AssertUnwindSafe(|| page.tick(now_ms)));
                match result {
                    Ok(events) => {
                        if !send_events(&tx, events) {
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
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}
