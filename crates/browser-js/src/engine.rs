//! Pluggable JavaScript engine trait, no-op implementation and factory.

use crate::{DomEvent, DomHostBridge, FetchStreamEvent, JsError, JsLimits, LifecyclePhase};
use browser_common::NodeId;

/// Whether this crate was compiled with the `js-engine` feature (QuickJS-ng).
pub const JS_ENGINE_AVAILABLE: bool = cfg!(feature = "js-engine");

/// A tab-local JavaScript engine.
///
/// # `Send` deviation from docs/05 §3.2
/// The design document specifies `pub trait JsEngine: Send`, but the selected
/// `rquickjs` backend is single-threaded (`Rc`/`RefCell` internally) unless the
/// upstream `parallel` feature is enabled (which is currently broken in
/// rquickjs 0.15 because it references a non-existent optional `tokio`
/// dependency). Rather than faking `Send` with `unsafe`, this trait omits the
/// bound: the engine worker owns one engine per tab on one worker thread at a
/// time, so the engine never crosses threads. `NoopJsEngine` is trivially
/// `Send`; `QuickJsEngine` is intentionally confined to the thread that owns
/// it.
///
/// Every method taking `host` invokes JavaScript synchronously. The supplied
/// [`DomHostBridge`] is borrowed for the duration of the call and must not be
/// re-entered from inside a bridge callback.
pub trait JsEngine {
    /// Compiles and evaluates a classic script with the given filename.
    ///
    /// After a successful evaluation the engine runs a microtask checkpoint
    /// (so promise reactions scheduled by the script execute before returning).
    fn eval_script(
        &mut self,
        source: &str,
        filename: &str,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError>;

    /// Compiles and evaluates an ES module script with the given module URL
    /// (or module name).
    ///
    /// `filename` is exposed as `import.meta.url`. Static `import` specifiers
    /// are resolved relative to it and loaded through
    /// [`DomHostBridge::fetch_module`]. Engines without module support fall
    /// back to [`JsEngine::eval_script`].
    fn eval_module(
        &mut self,
        source: &str,
        filename: &str,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        self.eval_script(source, filename, host)
    }

    /// Drives a document lifecycle transition: updates `document.readyState`
    /// and dispatches `DOMContentLoaded`/`load` with microtask checkpoints
    /// between listeners.
    fn dispatch_lifecycle(
        &mut self,
        _phase: LifecyclePhase,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }

    /// Whether the engine still has queued work (timers, dynamic scripts,
    /// pending jobs) that a headless settle loop should tick.
    fn has_pending_work(&self) -> bool {
        false
    }

    /// Milliseconds until the earliest scheduled timer is due, or `None` when
    /// no timers are pending.
    fn next_timer_delay_ms(&self) -> Option<u64> {
        None
    }

    /// Checks active `ResizeObserver` / `IntersectionObserver` registrations
    /// against the current layout and delivers any changed entries. The
    /// embedding engine calls this after layout/geometry changes.
    fn run_observers(&mut self, _host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        Ok(())
    }

    /// Dispatches `event` at `target`: capture phase (window/document down to
    /// the parent), target phase, bubble phase (parent up to document/window).
    ///
    /// Returns `true` when the event's default action was prevented by a
    /// listener. Promise jobs queued by listeners are not drained here; call
    /// [`JsEngine::run_microtasks`] afterwards.
    fn dispatch_event(
        &mut self,
        target: NodeId,
        event: &DomEvent,
        host: &mut dyn DomHostBridge,
    ) -> Result<bool, JsError>;

    /// Drains the microtask (promise job) queue, stopping at the first job
    /// that throws and returning its exception as [`JsError::Runtime`] (or
    /// `Syntax`/`OutOfMemory`/`Timeout` when applicable).
    fn run_microtasks(&mut self, host: &mut dyn DomHostBridge) -> Result<(), JsError>;

    /// Runs timers whose due time is `<= now_ms`.
    ///
    /// `now_ms` is a caller-provided monotonic millisecond clock. Timers
    /// scheduled between calls are relative to the last `now_ms` passed here
    /// (0 before the first call). Callbacks execute in due-time order, ties
    /// broken by registration order. Promise jobs queued by callbacks are left
    /// queued for [`JsEngine::run_microtasks`].
    fn run_due_timers(&mut self, now_ms: u64, host: &mut dyn DomHostBridge) -> Result<(), JsError>;

    /// Estimated JS heap usage in bytes (`0` for the no-op engine).
    fn memory_usage_bytes(&self) -> usize;

    /// Current configured JS heap limit in bytes (`0` if unknown).
    fn max_heap_bytes(&self) -> usize {
        0
    }

    /// Requests a garbage collection cycle.
    fn trigger_gc(&mut self);

    /// Adjusts the runtime heap limit after creation (used by the tab-level
    /// root/child frame JS budget). No-op for engines that cannot resize.
    fn set_max_heap_bytes(&mut self, _bytes: usize) {}

    /// Updates the document visibility state (`visibilityState` / `hidden`)
    /// and dispatches `visibilitychange`.
    fn set_visibility(
        &mut self,
        _visible: bool,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }

    /// Delivers one event for a streaming `fetch()` response to the page's
    /// `ReadableStream` / fetch Promise (headers, chunk, end or error).
    fn stream_event(
        &mut self,
        _stream_id: u64,
        _event: &FetchStreamEvent,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }

    /// Delivers a MediaSource/SourceBuffer event to the JS objects created by
    /// the bootstrap. `sb_id` is `None` for MediaSource events.
    fn mse_event(
        &mut self,
        _source_id: u64,
        _sb_id: Option<u64>,
        _event_type: &str,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }

    /// Dispatches a cross-frame `message` event on `window`.
    fn dispatch_message(
        &mut self,
        _data_json: &str,
        _origin: &str,
        _source_frame: u32,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }
}

/// Default engine used when JavaScript is disabled (Stage 0 / no-JS builds).
///
/// It accepts scripts and dispatches as no-ops, consumes no memory and never
/// invokes the host bridge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NoopJsEngine {
    limits: JsLimits,
}

impl NoopJsEngine {
    /// Creates a no-op engine with default limits.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a no-op engine retaining the requested limits.
    pub fn with_limits(limits: JsLimits) -> Self {
        Self { limits }
    }

    /// Returns the limits configured for this engine.
    pub fn limits(&self) -> &JsLimits {
        &self.limits
    }
}

impl JsEngine for NoopJsEngine {
    fn eval_script(
        &mut self,
        _source: &str,
        _filename: &str,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }

    fn dispatch_event(
        &mut self,
        _target: NodeId,
        _event: &DomEvent,
        _host: &mut dyn DomHostBridge,
    ) -> Result<bool, JsError> {
        Ok(false)
    }

    fn run_microtasks(&mut self, _host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        Ok(())
    }

    fn run_due_timers(
        &mut self,
        _now_ms: u64,
        _host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        Ok(())
    }

    fn memory_usage_bytes(&self) -> usize {
        0
    }

    fn trigger_gc(&mut self) {}
}

/// Creates the best available engine for the current feature set.
///
/// With `js-engine` enabled this constructs a [`crate::QuickJsEngine`];
/// otherwise it returns a [`NoopJsEngine`] carrying `limits`.
pub fn create_engine(limits: JsLimits) -> Result<Box<dyn JsEngine>, JsError> {
    #[cfg(feature = "js-engine")]
    {
        Ok(Box::new(crate::QuickJsEngine::new(limits)?))
    }
    #[cfg(not(feature = "js-engine"))]
    {
        Ok(Box::new(NoopJsEngine::with_limits(limits)))
    }
}
