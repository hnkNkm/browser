//! QuickJS-ng backend built on `rquickjs`.
//!
//! The Rust side owns the runtime/context, maps resource limits and errors,
//! and exposes a compact native boundary (`__browser_native`) to a bootstrap
//! script that implements the browser API surface (`window`, `document`, Node
//! wrappers, events, timers, `fetch`, storage, location, history, console).

use crate::{
    DomEvent, DomHostBridge, FetchBridgeRequest, FetchBridgeResponse, JsEngine, JsError, JsLimits,
};
use browser_common::{MouseButton, NodeId, app_info};
use rquickjs::context::EvalOptions;
use rquickjs::{
    Coerced, Context, Ctx, Error as RqError, FromJs, Function, JobError, Object, Runtime, Value,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

const BOOTSTRAP_JS: &str = include_str!("bootstrap.js");

// ---------------------------------------------------------------------------
// Scoped host borrow for synchronous JS callbacks
// ---------------------------------------------------------------------------

type ErasedHost = *mut (dyn DomHostBridge + 'static);

thread_local! {
    static ACTIVE_HOST: Cell<Option<ErasedHost>> = const { Cell::new(None) };
}

/// Installs the borrowed host for the duration of one engine operation so
/// `'static` native callbacks can reach it while JavaScript executes
/// synchronously on this thread.
struct HostScope {
    prev: Option<ErasedHost>,
}

impl HostScope {
    fn new(host: &mut dyn DomHostBridge) -> Self {
        let ptr = erase_host(host);
        let prev = ACTIVE_HOST.with(|cell| cell.replace(Some(ptr)));
        Self { prev }
    }
}

impl Drop for HostScope {
    fn drop(&mut self) {
        ACTIVE_HOST.with(|cell| cell.set(self.prev));
    }
}

fn erase_host<'a>(host: &'a mut dyn DomHostBridge) -> ErasedHost {
    // SAFETY: the erased pointer is only stored in ACTIVE_HOST while the
    // matching `HostScope` is alive, and callbacks run synchronously on this
    // thread before the scope drops. The host outlives the scope.
    unsafe { std::mem::transmute::<&'a mut (dyn DomHostBridge + 'a), ErasedHost>(host) }
}

fn with_host<R>(f: impl FnOnce(&mut dyn DomHostBridge) -> R) -> Option<R> {
    let ptr = ACTIVE_HOST.with(Cell::get)?;
    // SAFETY: `ptr` was installed by a live `HostScope` on this thread. The
    // engine never re-enters JS from inside a host callback, so no second
    // mutable borrow of the same host is created.
    let host: &mut (dyn DomHostBridge + 'static) = unsafe { &mut *ptr };
    Some(f(host))
}

fn host_or<R>(default: R, f: impl FnOnce(&mut dyn DomHostBridge) -> R) -> R {
    with_host(f).unwrap_or(default)
}

fn node_id(raw: u32) -> NodeId {
    NodeId(raw)
}

fn id_or_none(id: Option<NodeId>) -> i32 {
    id.map_or(-1, |n| n.0 as i32)
}

fn ids(list: Vec<NodeId>) -> Vec<u32> {
    list.into_iter().map(|n| n.0).collect()
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// QuickJS-ng JavaScript engine (feature `js-engine`).
///
/// Each instance owns one QuickJS runtime and one context. Dropping the engine
/// releases all JS heap memory, listeners and timers, which is how tab
/// suspend/close disposal works.
///
/// # Limitations
/// - `fetch()` is implemented as a synchronously-resolved (or synchronously
///   rejected) `Promise` because the engine has no async event-loop hook; the
///   network I/O happens in [`DomHostBridge::fetch`] during the call.
/// - `Response.arrayBuffer()` is not provided; bodies are exposed as UTF-8
///   lossy text (`text()` / `json()`).
/// - Timer scheduling is driven by the caller-provided `now_ms` passed to
///   [`JsEngine::run_due_timers`]; timers scheduled between calls are relative
///   to the previous `now_ms` (0 before the first call).
/// - `max_call_stack_depth` is mapped to QuickJS's stack byte budget at
///   roughly 1 KiB per frame.
/// - `eval_script` performs a microtask checkpoint after successful script
///   evaluation; `dispatch_event` and `run_due_timers` leave promise jobs for
///   [`JsEngine::run_microtasks`].
pub struct QuickJsEngine {
    runtime: Runtime,
    context: Context,
    limits: JsLimits,
    interrupted: Rc<Cell<bool>>,
    deadline: Rc<Cell<Option<Instant>>>,
}

impl QuickJsEngine {
    /// Creates a QuickJS runtime with the given limits and installs the
    /// browser API bindings.
    pub fn new(limits: JsLimits) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(map_setup_error)?;
        runtime.set_memory_limit(limits.max_heap_bytes);
        let stack_bytes = limits
            .max_call_stack_depth
            .saturating_mul(1024)
            .max(8 * 1024);
        runtime.set_max_stack_size(stack_bytes);
        let context = Context::full(&runtime).map_err(map_setup_error)?;

        let interrupted = Rc::new(Cell::new(false));
        let deadline = Rc::new(Cell::new(None::<Instant>));
        {
            let handler_deadline = deadline.clone();
            let handler_interrupted = interrupted.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || {
                if let Some(end) = handler_deadline.get() {
                    if Instant::now() >= end {
                        handler_interrupted.set(true);
                        return true;
                    }
                }
                false
            })));
        }

        let engine = Self {
            runtime,
            context,
            limits,
            interrupted,
            deadline,
        };
        engine.install_bindings()?;
        Ok(engine)
    }

    /// Returns the resource limits configured for this engine.
    pub fn limits(&self) -> &JsLimits {
        &self.limits
    }

    fn install_bindings(&self) -> Result<(), JsError> {
        let context = self.context.clone();
        let interrupted = self.interrupted.clone();
        context.with(|ctx| {
            let native = Object::new(ctx.clone()).map_err(map_setup_error)?;
            register_native(&ctx, &native).map_err(map_setup_error)?;
            let globals = ctx.globals();
            globals
                .set("__browser_native", native)
                .map_err(map_setup_error)?;
            globals
                .set("__browser_user_agent", app_info::USER_AGENT)
                .map_err(map_setup_error)?;
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some("browser-bootstrap.js".to_string());
            if let Err(err) = ctx.eval_with_options::<(), _>(BOOTSTRAP_JS, options) {
                return Err(map_eval_error(&ctx, err, interrupted.get()));
            }
            globals
                .remove("__browser_native")
                .map_err(map_setup_error)?;
            globals
                .remove("__browser_user_agent")
                .map_err(map_setup_error)?;
            Ok(())
        })
    }

    /// QuickJS can surface an allocation failure as a `null`/`undefined`
    /// exception when the heap limit is reached during compilation. Report it
    /// as `OutOfMemory` when the runtime is near its configured heap limit.
    fn reclassify_oom(&self, result: Result<(), JsError>) -> Result<(), JsError> {
        if let Err(JsError::Runtime(message)) = &result {
            if (message == "null" || message == "undefined")
                && self.limits.max_heap_bytes > 0
                && self.memory_usage_bytes().saturating_mul(100)
                    >= self.limits.max_heap_bytes.saturating_mul(80)
            {
                return Err(JsError::OutOfMemory);
            }
        }
        result
    }

    fn begin_execution(&self) -> ExecutionGuard {
        self.interrupted.set(false);
        let deadline = if self.limits.max_execution_ms == 0 {
            None
        } else {
            Some(Instant::now() + Duration::from_millis(self.limits.max_execution_ms))
        };
        self.deadline.set(deadline);
        ExecutionGuard {
            deadline: self.deadline.clone(),
        }
    }
}

struct ExecutionGuard {
    deadline: Rc<Cell<Option<Instant>>>,
}

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.deadline.set(None);
    }
}

impl JsEngine for QuickJsEngine {
    fn eval_script(
        &mut self,
        source: &str,
        filename: &str,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let context = self.context.clone();
        let result = context.with(|ctx| {
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(filename.to_string());
            match ctx.eval_with_options::<(), _>(source, options) {
                Ok(()) => drain_jobs(&ctx, &interrupted),
                Err(err) => Err(map_eval_error(&ctx, err, interrupted.get())),
            }
        });
        self.reclassify_oom(result)
    }

    fn dispatch_event(
        &mut self,
        target: NodeId,
        event: &DomEvent,
        host: &mut dyn DomHostBridge,
    ) -> Result<bool, JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            let hook: Function = ctx
                .globals()
                .get("__browser_dispatch")
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            let detail = build_event_detail(&ctx, event)
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            let result = hook.call::<_, bool>((
                target.0 as i32,
                event.event_type.as_str(),
                event.bubbles,
                event.cancelable,
                detail,
            ));
            result.map_err(|err| map_eval_error(&ctx, err, interrupted.get()))
        })
    }

    fn run_microtasks(&mut self, host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let context = self.context.clone();
        context.with(|ctx| drain_jobs(&ctx, &interrupted))
    }

    fn run_due_timers(&mut self, now_ms: u64, host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            let hook: Function = ctx
                .globals()
                .get("__browser_run_timers")
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            hook.call::<_, ()>((now_ms as f64,))
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))
        })
    }

    fn memory_usage_bytes(&self) -> usize {
        let usage = self.runtime.memory_usage();
        let bytes = if usage.malloc_size > 0 {
            usage.malloc_size
        } else {
            usage.memory_used_size
        };
        usize::try_from(bytes.max(0)).unwrap_or(0)
    }

    fn trigger_gc(&mut self) {
        self.runtime.run_gc();
    }
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

fn map_setup_error(err: RqError) -> JsError {
    match err {
        RqError::Allocation => JsError::OutOfMemory,
        other => JsError::Runtime(other.to_string()),
    }
}

fn drain_jobs<'js>(ctx: &Ctx<'js>, interrupted: &Rc<Cell<bool>>) -> Result<(), JsError> {
    match ctx.drain_jobs() {
        Ok(()) => Ok(()),
        Err(job) => Err(map_job_error(ctx, job, interrupted.get())),
    }
}

fn map_job_error<'js>(ctx: &Ctx<'js>, job: JobError, interrupted: bool) -> JsError {
    if interrupted {
        return JsError::Timeout;
    }
    match job.into_value(ctx) {
        Ok(value) => classify_exception(ctx, &value),
        Err(err) => JsError::Runtime(err.to_string()),
    }
}

fn map_eval_error<'js>(ctx: &Ctx<'js>, err: RqError, interrupted: bool) -> JsError {
    if interrupted {
        return JsError::Timeout;
    }
    match err {
        RqError::Allocation => JsError::OutOfMemory,
        RqError::Exception => {
            let value = ctx.catch();
            classify_exception(ctx, &value)
        }
        other => {
            let message = other.to_string();
            if message.to_ascii_lowercase().contains("out of memory") {
                JsError::OutOfMemory
            } else {
                JsError::Runtime(message)
            }
        }
    }
}

fn object_string<'js>(ctx: &Ctx<'js>, obj: &Object<'js>, key: &str) -> Option<String> {
    let value: Value<'js> = obj.get(key).ok()?;
    if value.is_string() {
        String::from_js(ctx, value).ok()
    } else if value.is_undefined() || value.is_null() {
        None
    } else {
        Coerced::<String>::from_js(ctx, value).ok().map(|c| c.0)
    }
}

fn classify_exception<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> JsError {
    let mut name = String::new();
    let mut message = String::new();
    let mut stack = String::new();
    if let Some(obj) = value.as_object() {
        if let Some(found) = object_string(ctx, obj, "name") {
            name = found;
        }
        if let Some(found) = object_string(ctx, obj, "message") {
            message = found;
        }
        if let Some(found) = object_string(ctx, obj, "stack") {
            stack = found;
        }
    }
    if name.is_empty() && message.is_empty() {
        message = if let Ok(text) = String::from_js(ctx, value.clone()) {
            text
        } else if let Ok(coerced) = Coerced::<String>::from_js(ctx, value.clone()) {
            coerced.0
        } else {
            "<exception>".to_string()
        };
    }
    let lowered = format!("{name} {message}").to_ascii_lowercase();
    if lowered.contains("out of memory") {
        return JsError::OutOfMemory;
    }
    let text = if !name.is_empty() && !message.is_empty() {
        format!("{name}: {message}")
    } else if !message.is_empty() {
        message
    } else if !name.is_empty() {
        name
    } else {
        "<exception>".to_string()
    };
    if text.starts_with("SyntaxError") {
        return JsError::Syntax(text);
    }
    if stack.is_empty() {
        JsError::Runtime(text)
    } else {
        JsError::Runtime(format!("{text}\n{stack}"))
    }
}

// ---------------------------------------------------------------------------
// Event detail construction
// ---------------------------------------------------------------------------

fn mouse_button_code(button: MouseButton) -> i32 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
        MouseButton::Other(code) => i32::from(code),
    }
}

fn build_event_detail<'js>(ctx: &Ctx<'js>, event: &DomEvent) -> rquickjs::Result<Object<'js>> {
    let detail = Object::new(ctx.clone())?;
    if let Some(mouse) = &event.mouse {
        let obj = Object::new(ctx.clone())?;
        obj.set("x", mouse.x as f64)?;
        obj.set("y", mouse.y as f64)?;
        obj.set("button", mouse_button_code(mouse.button))?;
        obj.set("shiftKey", mouse.modifiers.shift)?;
        obj.set("ctrlKey", mouse.modifiers.ctrl)?;
        obj.set("altKey", mouse.modifiers.alt)?;
        obj.set("metaKey", mouse.modifiers.meta)?;
        detail.set("mouse", obj)?;
    }
    if let Some(key) = &event.key {
        let obj = Object::new(ctx.clone())?;
        obj.set("key", key.key.as_str())?;
        obj.set("code", key.code.as_str())?;
        obj.set("text", key.text.as_deref())?;
        obj.set("shiftKey", key.modifiers.shift)?;
        obj.set("ctrlKey", key.modifiers.ctrl)?;
        obj.set("altKey", key.modifiers.alt)?;
        obj.set("metaKey", key.modifiers.meta)?;
        detail.set("key", obj)?;
    }
    Ok(detail)
}

// ---------------------------------------------------------------------------
// Native boundary registration
// ---------------------------------------------------------------------------

fn register_native<'js>(ctx: &Ctx<'js>, native: &Object<'js>) -> rquickjs::Result<()> {
    // DOM queries.
    let f = Function::new(ctx.clone(), |id: String| {
        host_or(-1, |h| id_or_none(h.get_element_by_id(&id)))
    })?;
    native.set("getElementById", f)?;

    let f = Function::new(ctx.clone(), |selector: String| {
        host_or(-1, |h| id_or_none(h.query_selector(&selector)))
    })?;
    native.set("querySelector", f)?;

    let f = Function::new(ctx.clone(), |selector: String| -> Vec<u32> {
        host_or(Vec::new(), |h| ids(h.query_selector_all(&selector)))
    })?;
    native.set("querySelectorAll", f)?;

    let f = Function::new(ctx.clone(), |class: String| -> Vec<u32> {
        host_or(Vec::new(), |h| ids(h.get_elements_by_class_name(&class)))
    })?;
    native.set("getElementsByClassName", f)?;

    let f = Function::new(ctx.clone(), |tag: String| -> Vec<u32> {
        host_or(Vec::new(), |h| ids(h.get_elements_by_tag_name(&tag)))
    })?;
    native.set("getElementsByTagName", f)?;

    let f = Function::new(ctx.clone(), || -> i32 {
        host_or(0, |h| h.document_node().0 as i32)
    })?;
    native.set("documentNode", f)?;

    let f = Function::new(ctx.clone(), || -> i32 {
        host_or(-1, |h| id_or_none(h.active_element()))
    })?;
    native.set("activeElement", f)?;

    // DOM construction / mutation.
    let f = Function::new(ctx.clone(), |tag: String| -> u32 {
        host_or(0, |h| h.create_element(&tag).0)
    })?;
    native.set("createElement", f)?;

    let f = Function::new(ctx.clone(), |text: String| -> u32 {
        host_or(0, |h| h.create_text_node(&text).0)
    })?;
    native.set("createTextNode", f)?;

    let f = Function::new(ctx.clone(), |parent: u32, child: u32| -> bool {
        host_or(false, |h| h.append_child(node_id(parent), node_id(child)))
    })?;
    native.set("appendChild", f)?;

    let f = Function::new(
        ctx.clone(),
        |parent: u32, child: u32, reference: Option<u32>| -> bool {
            host_or(false, |h| {
                h.insert_before(node_id(parent), node_id(child), reference.map(NodeId))
            })
        },
    )?;
    native.set("insertBefore", f)?;

    let f = Function::new(ctx.clone(), |parent: u32, child: u32| -> bool {
        host_or(false, |h| h.remove_child(node_id(parent), node_id(child)))
    })?;
    native.set("removeChild", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.remove_node(node_id(node)))
    })?;
    native.set("removeNode", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none(h.parent_node(node_id(node))))
    })?;
    native.set("parentNode", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<u32> {
        host_or(Vec::new(), |h| ids(h.child_nodes(node_id(node))))
    })?;
    native.set("childNodes", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none(h.next_sibling(node_id(node))))
    })?;
    native.set("nextSibling", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none(h.previous_sibling(node_id(node))))
    })?;
    native.set("previousSibling", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.text_content(node_id(node)))
    })?;
    native.set("textContent", f)?;

    let f = Function::new(ctx.clone(), |node: u32, text: String| -> bool {
        host_or(false, |h| h.set_text_content(node_id(node), &text))
    })?;
    native.set("setTextContent", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.tag_name(node_id(node)))
    })?;
    native.set("tagName", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.tag_name(node_id(node)).is_some())
    })?;
    native.set("isElement", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.inner_html(node_id(node)))
    })?;
    native.set("innerHTML", f)?;

    let f = Function::new(ctx.clone(), |node: u32, html: String| -> bool {
        host_or(false, |h| h.set_inner_html(node_id(node), &html))
    })?;
    native.set("setInnerHTML", f)?;

    let f = Function::new(ctx.clone(), |node: u32, name: String| -> Option<String> {
        host_or(None, |h| h.get_attribute(node_id(node), &name))
    })?;
    native.set("getAttribute", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<String> {
        host_or(Vec::new(), |h| h.get_attribute_names(node_id(node)))
    })?;
    native.set("getAttributeNames", f)?;

    let f = Function::new(
        ctx.clone(),
        |node: u32, name: String, value: String| -> bool {
            host_or(false, |h| h.set_attribute(node_id(node), &name, &value))
        },
    )?;
    native.set("setAttribute", f)?;

    let f = Function::new(ctx.clone(), |node: u32, name: String| -> bool {
        host_or(false, |h| h.remove_attribute(node_id(node), &name))
    })?;
    native.set("removeAttribute", f)?;

    let f = Function::new(ctx.clone(), |node: u32, name: String| -> bool {
        host_or(false, |h| h.get_attribute(node_id(node), &name).is_some())
    })?;
    native.set("hasAttribute", f)?;

    let f = Function::new(ctx.clone(), |node: u32, prop: String| -> Option<String> {
        host_or(None, |h| h.get_style(node_id(node), &prop))
    })?;
    native.set("getStyle", f)?;

    let f = Function::new(
        ctx.clone(),
        |node: u32, prop: String, value: String| -> bool {
            host_or(false, |h| h.set_style(node_id(node), &prop, &value))
        },
    )?;
    native.set("setStyle", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.get_class_list(node_id(node)))
    })?;
    native.set("getClassList", f)?;

    let f = Function::new(ctx.clone(), |node: u32, classes: String| -> bool {
        host_or(false, |h| h.set_class_list(node_id(node), &classes))
    })?;
    native.set("setClassList", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none(h.event_parent(node_id(node))))
    })?;
    native.set("eventParent", f)?;

    // Form control values.
    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.get_value(node_id(node)))
    })?;
    native.set("getValue", f)?;

    let f = Function::new(ctx.clone(), |node: u32, value: String| -> bool {
        host_or(false, |h| h.set_value(node_id(node), &value))
    })?;
    native.set("setValue", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.get_checked(node_id(node)))
    })?;
    native.set("getChecked", f)?;

    let f = Function::new(ctx.clone(), |node: u32, checked: bool| -> bool {
        host_or(false, |h| h.set_checked(node_id(node), checked))
    })?;
    native.set("setChecked", f)?;

    // Window / Web APIs.
    let f = Function::new(ctx.clone(), || -> String {
        host_or(String::new(), |h| h.current_url())
    })?;
    native.set("currentUrl", f)?;

    let f = Function::new(ctx.clone(), |url: String| -> bool {
        host_or(false, |h| h.navigate(&url))
    })?;
    native.set("navigate", f)?;

    let f = Function::new(
        ctx.clone(),
        |state_json: String, url: Option<String>| -> bool {
            host_or(false, |h| h.push_state(&state_json, url.as_deref()))
        },
    )?;
    native.set("pushState", f)?;

    let f = Function::new(
        ctx.clone(),
        |state_json: String, url: Option<String>| -> bool {
            host_or(false, |h| h.replace_state(&state_json, url.as_deref()))
        },
    )?;
    native.set("replaceState", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.history_back())
    })?;
    native.set("historyBack", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.history_forward())
    })?;
    native.set("historyForward", f)?;

    let f = Function::new(ctx.clone(), |key: String| -> Option<String> {
        host_or(None, |h| h.local_storage_get(&key))
    })?;
    native.set("storageGet", f)?;

    let f = Function::new(ctx.clone(), |key: String, value: String| -> bool {
        host_or(false, |h| h.local_storage_set(&key, &value))
    })?;
    native.set("storageSet", f)?;

    let f = Function::new(ctx.clone(), |key: String| -> bool {
        host_or(false, |h| h.local_storage_remove(&key))
    })?;
    native.set("storageRemove", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.local_storage_clear())
    })?;
    native.set("storageClear", f)?;

    let f = Function::new(ctx.clone(), |level: String, message: String| {
        host_or((), |h| h.console_log(&level, &message));
    })?;
    native.set("consoleLog", f)?;

    let f = Function::new(ctx.clone(), |title: String| -> bool {
        host_or(false, |h| h.set_document_title(&title))
    })?;
    native.set("setDocumentTitle", f)?;

    let f = Function::new(
        ctx.clone(),
        |url: String,
         method: String,
         body: Option<String>,
         content_type: Option<String>|
         -> Vec<String> {
            let default = vec![
                "error".to_string(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "host bridge unavailable".to_string(),
            ];
            host_or(default, |h| {
                let source_url = h.current_url();
                let request = FetchBridgeRequest {
                    url,
                    method,
                    body: body.map(String::into_bytes),
                    content_type,
                    source_url: Some(source_url),
                };
                match h.fetch(&request) {
                    Ok(response) => fetch_ok_vec(&response),
                    Err(message) => vec![
                        "error".to_string(),
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                        message,
                    ],
                }
            })
        },
    )?;
    native.set("fetch", f)?;

    Ok(())
}

fn fetch_ok_vec(response: &FetchBridgeResponse) -> Vec<String> {
    vec![
        "ok".to_string(),
        if response.ok { "1" } else { "0" }.to_string(),
        response.status.to_string(),
        response.url.clone(),
        response.content_type.clone().unwrap_or_default(),
        String::from_utf8_lossy(&response.body).into_owned(),
    ]
}
