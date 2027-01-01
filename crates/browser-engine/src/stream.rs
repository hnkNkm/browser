//! Engine-side streaming fetch event queue and JS delivery.
//!
//! Network callbacks run on the browser-net Tokio runtime and push
//! [`NetStreamEvent`]s into a shared queue; the tab worker is woken through
//! `UiToEngine::StreamWake` and delivers them to QuickJS on its own thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use browser_common::{TabId, UiToEngine};
use browser_js::{FetchStreamEvent, FetchStreamHeaders};
use browser_net::{NetStreamEvent, StreamControl};
use rustc_hash::FxHashMap;

use crate::page::PageEngine;

pub(crate) struct QueuedStreamEvent {
    pub stream_id: u64,
    pub event: NetStreamEvent,
}

/// Shared queue between browser-net callback threads and the tab engine.
pub(crate) struct StreamQueue {
    events: Mutex<VecDeque<QueuedStreamEvent>>,
    wake_pending: AtomicBool,
    wake_tx: Mutex<Option<Sender<UiToEngine>>>,
    tab_id: TabId,
}

impl StreamQueue {
    pub fn new(tab_id: TabId) -> Self {
        Self {
            events: Mutex::new(VecDeque::new()),
            wake_pending: AtomicBool::new(false),
            wake_tx: Mutex::new(None),
            tab_id,
        }
    }

    pub fn set_wake_sender(&self, tx: Sender<UiToEngine>) {
        *self.wake_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    }

    pub fn push(&self, stream_id: u64, event: NetStreamEvent) {
        {
            let mut events = self.events.lock().unwrap_or_else(|p| p.into_inner());
            events.push_back(QueuedStreamEvent { stream_id, event });
        }
        if !self.wake_pending.swap(true, Ordering::SeqCst) {
            let tx = self
                .wake_tx
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let sent = tx.is_some_and(|tx| {
                tx.send(UiToEngine::StreamWake {
                    tab_id: self.tab_id,
                })
                .is_ok()
            });
            if !sent {
                self.wake_pending.store(false, Ordering::SeqCst);
            }
        }
    }

    pub fn take_events(&self) -> Vec<QueuedStreamEvent> {
        // Hold the queue lock while clearing `wake_pending` so a concurrent
        // push either lands before the drain (and is taken here) or after the
        // flag is cleared (and sends a fresh wake).
        let mut events = self.events.lock().unwrap_or_else(|p| p.into_inner());
        let drained: Vec<QueuedStreamEvent> = events.drain(..).collect();
        self.wake_pending.store(false, Ordering::SeqCst);
        drained
    }

    pub fn has_pending(&self) -> bool {
        !self
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
    }
}

pub(crate) struct ActiveStream {
    pub control: StreamControl,
    pub redirect: String,
}

impl Drop for ActiveStream {
    fn drop(&mut self) {
        // Dropping an active stream (navigation, suspend, close, crash
        // recovery) must release the network task and its connection.
        self.control.cancel();
    }
}

/// Mutable streaming fields borrowed by the root-document JS host.
pub(crate) struct StreamHostRefs<'a> {
    pub streams: &'a mut FxHashMap<u64, ActiveStream>,
    pub next_id: &'a mut u64,
    pub queue: &'a Arc<StreamQueue>,
}

impl PageEngine {
    pub(crate) fn set_stream_wake_sender(&self, tx: Sender<UiToEngine>) {
        self.stream_queue.set_wake_sender(tx);
    }

    /// Cancel every in-flight streaming fetch (navigation, suspend, close,
    /// crash recovery).
    pub(crate) fn clear_streams(&mut self) {
        for (_, active) in self.streams.drain() {
            active.control.cancel();
        }
        let _ = self.stream_queue.take_events();
    }

    pub(crate) fn has_active_streams(&self) -> bool {
        !self.streams.is_empty() || self.stream_queue.has_pending()
    }

    fn deliver_stream_event(&mut self, stream_id: u64, event: &FetchStreamEvent) {
        if let Some(Err(error)) =
            self.with_js_host(|js, host| js.stream_event(stream_id, event, host))
        {
            self.note_js_error_with_context(error, "stream event");
        }
    }

    /// Deliver queued streaming fetch events to JS (headers/chunks/end/error)
    /// and apply redirect-mode rules. Called from `run_tick_js` and the
    /// `StreamWake` command handler.
    pub(crate) fn pump_stream_events(&mut self) {
        let queued = self.stream_queue.take_events();
        if queued.is_empty() {
            return;
        }
        if self.js.is_none() || !self.js_enabled || self.js_disabled_for_load {
            self.clear_streams();
            return;
        }
        for queued in queued {
            let stream_id = queued.stream_id;
            let Some(redirect) = self
                .streams
                .get(&stream_id)
                .map(|active| active.redirect.clone())
            else {
                continue;
            };
            match queued.event {
                NetStreamEvent::Headers(headers) => {
                    let is_redirect =
                        headers.redirected || matches!(headers.status, 301 | 302 | 303 | 307 | 308);
                    if is_redirect && redirect.eq_ignore_ascii_case("error") {
                        if let Some(active) = self.streams.remove(&stream_id) {
                            active.control.cancel();
                        }
                        self.deliver_stream_event(
                            stream_id,
                            &FetchStreamEvent::Error {
                                message: "Failed to fetch: redirect blocked by redirect mode"
                                    .to_string(),
                                aborted: false,
                            },
                        );
                        continue;
                    }
                    if is_redirect && redirect.eq_ignore_ascii_case("manual") {
                        if let Some(active) = self.streams.remove(&stream_id) {
                            active.control.cancel();
                        }
                        let opaque = FetchStreamHeaders {
                            status: 0,
                            status_text: String::new(),
                            url: String::new(),
                            content_type: None,
                            headers: Vec::new(),
                            ok: false,
                            response_type: "opaqueredirect".to_string(),
                            redirected: true,
                        };
                        self.deliver_stream_event(stream_id, &FetchStreamEvent::Headers(opaque));
                        self.deliver_stream_event(stream_id, &FetchStreamEvent::End);
                        continue;
                    }
                    let event = FetchStreamEvent::Headers(FetchStreamHeaders {
                        status: headers.status,
                        status_text: headers.status_text,
                        url: headers.url,
                        content_type: headers.content_type,
                        headers: headers.headers,
                        ok: headers.ok,
                        response_type: headers.response_type,
                        redirected: headers.redirected,
                    });
                    self.deliver_stream_event(stream_id, &event);
                }
                NetStreamEvent::Chunk(bytes) => {
                    self.deliver_stream_event(stream_id, &FetchStreamEvent::Chunk(bytes));
                }
                NetStreamEvent::End => {
                    self.streams.remove(&stream_id);
                    self.deliver_stream_event(stream_id, &FetchStreamEvent::End);
                }
                NetStreamEvent::Error { message, aborted } => {
                    self.streams.remove(&stream_id);
                    self.deliver_stream_event(
                        stream_id,
                        &FetchStreamEvent::Error { message, aborted },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn stream_wake_is_coalesced_until_events_are_drained() {
        let queue = StreamQueue::new(TabId(1));
        let (tx, rx) = std::sync::mpsc::channel();
        queue.set_wake_sender(tx);
        queue.push(7, NetStreamEvent::End);
        queue.push(8, NetStreamEvent::End);
        let wake = rx.try_recv().expect("first push wakes worker");
        assert!(matches!(wake, UiToEngine::StreamWake { tab_id } if tab_id == TabId(1)));
        assert!(
            rx.try_recv().is_err(),
            "wake must be coalesced while pending"
        );
        assert_eq!(queue.take_events().len(), 2);
        queue.push(9, NetStreamEvent::End);
        assert!(matches!(rx.try_recv(), Ok(UiToEngine::StreamWake { .. })));
    }
}
