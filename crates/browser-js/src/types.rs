//! Core JavaScript engine types shared by every backend.
//!
//! These types are always compiled, including the default no-JS build where
//! only [`crate::NoopJsEngine`] is available.

use browser_common::{KeyEvent, Modifiers, MouseButton, NodeId};

/// Default User-Agent exposed to scripts; matches the browser default.
pub const DEFAULT_USER_AGENT: &str = browser_common::app_info::USER_AGENT;

/// Default JavaScript heap cap per tab (`0` = unlimited).
pub const DEFAULT_MAX_HEAP_BYTES: usize = 0;
/// Default watchdog limit for one script/event/timer turn (2000 ms).
///
/// Large SPA bundles spend most of their time in timer/microtask/event turns
/// (for example Polymer rendering), where the source-proportional script
/// allowance does not apply. The 2000 ms base keeps such work alive while
/// still bounding infinite loops; the 3-strike rule disables JS after
/// repeated timeouts.
pub const DEFAULT_MAX_EXECUTION_MS: u64 = 2_000;
/// Default call-stack depth guard (256 frames).
pub const DEFAULT_MAX_CALL_STACK_DEPTH: usize = 256;

/// Resource limits applied to a JavaScript runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsLimits {
    /// Maximum QuickJS heap allocation in bytes. `0` means unlimited (default).
    pub max_heap_bytes: usize,
    /// Maximum wall-clock time for one script, event dispatch, microtask
    /// drain or timer turn, in milliseconds. `0` disables the watchdog.
    pub max_execution_ms: u64,
    /// Maximum JavaScript call-stack depth. Backends that only expose a byte
    /// budget (QuickJS) map each frame to roughly 1 KiB, with a 16 MiB floor
    /// for deeply recursive SPA template/render code.
    pub max_call_stack_depth: usize,
    /// User-Agent exposed to scripts as `navigator.userAgent`.
    pub user_agent: String,
}

impl JsLimits {
    /// Creates limits with the documented defaults (unlimited heap / 2000 ms /
    /// 256 call-stack depth).
    pub fn new() -> Self {
        Self {
            max_heap_bytes: DEFAULT_MAX_HEAP_BYTES,
            max_execution_ms: DEFAULT_MAX_EXECUTION_MS,
            max_call_stack_depth: DEFAULT_MAX_CALL_STACK_DEPTH,
            user_agent: crate::types::DEFAULT_USER_AGENT.to_string(),
        }
    }

    /// Builder-style override of the User-Agent exposed to scripts.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Builder-style override of [`JsLimits::max_heap_bytes`].
    pub const fn with_max_heap_bytes(mut self, bytes: usize) -> Self {
        self.max_heap_bytes = bytes;
        self
    }

    /// Builder-style override of [`JsLimits::max_execution_ms`].
    pub const fn with_max_execution_ms(mut self, ms: u64) -> Self {
        self.max_execution_ms = ms;
        self
    }

    /// Builder-style override of [`JsLimits::max_call_stack_depth`].
    pub const fn with_max_call_stack_depth(mut self, depth: usize) -> Self {
        self.max_call_stack_depth = depth;
        self
    }
}

impl Default for JsLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// Error returned by a [`crate::JsEngine`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JsError {
    /// The script failed to parse (JavaScript `SyntaxError`).
    #[error("JavaScript syntax error: {0}")]
    Syntax(String),
    /// The script threw an exception or the engine failed at runtime.
    #[error("JavaScript runtime error: {0}")]
    Runtime(String),
    /// The execution watchdog interrupted a script (for example an infinite loop).
    #[error("JavaScript execution timed out")]
    Timeout,
    /// The runtime exceeded its heap limit.
    #[error("JavaScript heap limit exceeded")]
    OutOfMemory,
    /// The engine does not support the requested operation.
    #[error("Unsupported JavaScript operation: {0}")]
    Unsupported(String),
}

/// Mouse-specific payload attached to a [`DomEvent`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEventData {
    /// Viewport x coordinate in CSS pixels.
    pub x: f32,
    /// Viewport y coordinate in CSS pixels.
    pub y: f32,
    /// Mouse button that triggered the event.
    pub button: MouseButton,
    /// Modifier keys held at the time of the event.
    pub modifiers: Modifiers,
}

/// A DOM event to dispatch into the JavaScript engine.
///
/// The engine clones this description and creates a fresh JavaScript `Event`
/// object for every dispatch. The mutable flags on the supplied value are not
/// modified by [`crate::JsEngine::dispatch_event`]; the return value reports
/// whether the default action was prevented by JavaScript.
#[derive(Debug, Clone, PartialEq)]
pub struct DomEvent {
    /// Event type, e.g. `"click"`, `"input"`, `"keydown"`.
    pub event_type: String,
    /// Whether the event bubbles from the target up to the document/window.
    pub bubbles: bool,
    /// Whether `preventDefault()` has an effect.
    pub cancelable: bool,
    /// Node the event is targeted at. Overridden by the `target` passed to
    /// `dispatch_event` when it differs.
    pub target: NodeId,
    /// Current listener target while dispatching, if known by the host.
    pub current_target: Option<NodeId>,
    /// Whether a listener called `preventDefault()`.
    pub default_prevented: bool,
    /// Whether a listener called `stopPropagation()`.
    pub propagation_stopped: bool,
    /// Mouse details for mouse events.
    pub mouse: Option<MouseEventData>,
    /// Keyboard details for keyboard events.
    pub key: Option<KeyEvent>,
}

impl DomEvent {
    /// Creates a generic bubbling, cancelable event of `event_type`.
    pub fn new(event_type: impl Into<String>) -> Self {
        Self {
            event_type: event_type.into(),
            bubbles: true,
            cancelable: true,
            target: NodeId::ROOT,
            current_target: None,
            default_prevented: false,
            propagation_stopped: false,
            mouse: None,
            key: None,
        }
    }

    /// Creates a bubbling, cancelable `"click"` event with mouse coordinates.
    pub fn click(x: f32, y: f32, button: MouseButton) -> Self {
        let mut event = Self::new("click");
        event.mouse = Some(MouseEventData {
            x,
            y,
            button,
            modifiers: Modifiers::NONE,
        });
        event
    }

    /// Creates a bubbling, non-cancelable `"input"` event.
    pub fn input() -> Self {
        let mut event = Self::new("input");
        event.cancelable = false;
        event
    }

    /// Creates a bubbling, cancelable `"keydown"` event carrying `key`.
    pub fn keydown(key: KeyEvent) -> Self {
        let mut event = Self::new("keydown");
        event.key = Some(key);
        event
    }

    /// Creates a bubbling, cancelable `"keyup"` event carrying `key`.
    pub fn keyup(key: KeyEvent) -> Self {
        let mut event = Self::new("keyup");
        event.key = Some(key);
        event
    }

    /// Builder-style override of [`DomEvent::bubbles`].
    pub fn with_bubbles(mut self, bubbles: bool) -> Self {
        self.bubbles = bubbles;
        self
    }

    /// Builder-style override of [`DomEvent::cancelable`].
    pub fn with_cancelable(mut self, cancelable: bool) -> Self {
        self.cancelable = cancelable;
        self
    }

    /// Marks the event as default-prevented when it is cancelable.
    pub fn prevent_default(&mut self) {
        if self.cancelable {
            self.default_prevented = true;
        }
    }

    /// Stops further propagation of the event.
    pub fn stop_propagation(&mut self) {
        self.propagation_stopped = true;
    }
}

/// Request handed to [`crate::DomHostBridge::fetch`].
///
/// The host is responsible for resolving relative URLs against
/// `source_url`, enforcing same-origin/CORS rules and performing the blocking
/// network request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchBridgeRequest {
    /// Request URL as written by the page (may be relative).
    pub url: String,
    /// HTTP method (`GET`, `HEAD`, `POST`, `PUT`, `DELETE`, `PATCH`, `OPTIONS`).
    pub method: String,
    /// Request headers in wire order.
    pub headers: Vec<(String, String)>,
    /// Optional request body bytes.
    pub body: Option<Vec<u8>>,
    /// Optional `Content-Type` header for the request body (legacy convenience).
    pub content_type: Option<String>,
    /// Document URL used to resolve relative URLs and check same-origin rules.
    pub source_url: Option<String>,
    /// Credentials mode: `"omit"`, `"same-origin"` or `"include"`.
    pub credentials: String,
    /// Request mode: `"cors"`, `"no-cors"` or `"same-origin"`.
    pub mode: String,
    /// Redirect mode: `"follow"`, `"error"` or `"manual"`.
    pub redirect: String,
}

impl Default for FetchBridgeRequest {
    fn default() -> Self {
        Self {
            url: String::new(),
            method: "GET".to_string(),
            headers: Vec::new(),
            body: None,
            content_type: None,
            source_url: None,
            credentials: "same-origin".to_string(),
            mode: "cors".to_string(),
            redirect: "follow".to_string(),
        }
    }
}

impl FetchBridgeRequest {
    /// Builds a `GET` request for `url`.
    pub fn get(url: impl Into<String>, source_url: Option<String>) -> Self {
        Self {
            url: url.into(),
            source_url,
            ..Self::default()
        }
    }

    /// Builds a `POST` request with a byte body.
    pub fn post(
        url: impl Into<String>,
        body: Vec<u8>,
        content_type: Option<String>,
        source_url: Option<String>,
    ) -> Self {
        let mut headers = Vec::new();
        if let Some(content_type) = &content_type {
            headers.push(("content-type".to_string(), content_type.clone()));
        }
        Self {
            url: url.into(),
            method: "POST".to_string(),
            headers,
            body: Some(body),
            content_type,
            source_url,
            ..Self::default()
        }
    }
}

/// Response returned by [`crate::DomHostBridge::fetch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchBridgeResponse {
    /// HTTP status code (0 for opaque/network-error responses).
    pub status: u16,
    /// HTTP reason phrase (e.g. `"OK"`).
    pub status_text: String,
    /// Final URL after redirects.
    pub url: String,
    /// Value of the `Content-Type` header, if any.
    pub content_type: Option<String>,
    /// Response headers after CORS filtering (never includes `Set-Cookie`).
    pub headers: Vec<(String, String)>,
    /// Raw response body bytes.
    pub body: Vec<u8>,
    /// Whether the request succeeded (2xx).
    pub ok: bool,
    /// Response type: `"basic"`, `"cors"`, `"opaque"`, `"opaqueredirect"` or `"error"`.
    pub response_type: String,
    /// Whether at least one redirect was followed.
    pub redirected: bool,
}

/// Response metadata for a streaming fetch response (`fetchStart`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchStreamHeaders {
    pub status: u16,
    pub status_text: String,
    pub url: String,
    pub content_type: Option<String>,
    pub headers: Vec<(String, String)>,
    pub ok: bool,
    pub response_type: String,
    pub redirected: bool,
}

/// Event delivered to JS for an in-flight streaming fetch response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchStreamEvent {
    Headers(FetchStreamHeaders),
    Chunk(Vec<u8>),
    End,
    Error { message: String, aborted: bool },
}

/// Document lifecycle transition driven by the embedding engine.
///
/// `Interactive` transitions `document.readyState` to `"interactive"` and
/// dispatches `DOMContentLoaded` at the document. `Complete` transitions it to
/// `"complete"` and dispatches `load` at the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecyclePhase {
    /// Parsing finished: `document.readyState` becomes `"interactive"` before
    /// deferred/module scripts run. Does not dispatch `DOMContentLoaded`.
    InteractiveReady,
    /// Deferred/module scripts have run (`DOMContentLoaded`).
    Interactive,
    /// Document and subresources finished loading (`load`).
    Complete,
    /// Navigation is leaving the document (`beforeunload`).
    BeforeUnload,
    /// Document is being hidden/unloaded (`pagehide`).
    PageHide,
    /// Document is being unloaded (`unload`).
    Unload,
}

impl LifecyclePhase {
    /// Lowercase wire name used by the bootstrap lifecycle hook.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InteractiveReady => "interactive-ready",
            Self::Interactive => "interactive",
            Self::Complete => "complete",
            Self::BeforeUnload => "beforeunload",
            Self::PageHide => "pagehide",
            Self::Unload => "unload",
        }
    }
}

/// Kind of scheduled callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimerKind {
    /// One-shot timer scheduled by `setTimeout`.
    Timeout,
    /// Repeating timer scheduled by `setInterval`.
    Interval,
    /// Frame callback scheduled by `requestAnimationFrame`.
    AnimationFrame,
}
