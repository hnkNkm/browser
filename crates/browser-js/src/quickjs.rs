//! QuickJS-ng backend built on `rquickjs`.
//!
//! The Rust side owns the runtime/context, maps resource limits and errors,
//! and exposes a compact native boundary (`__browser_native`) to a bootstrap
//! script that implements the browser API surface (`window`, `document`, Node
//! wrappers, events, timers, `fetch`, storage, location, history, console).

use crate::{
    DomEvent, DomHostBridge, FetchBridgeRequest, FetchBridgeResponse, FetchStreamEvent, JsEngine,
    JsError, JsLimits, LifecyclePhase,
};
use browser_common::url::origin_of;
use browser_common::{MouseButton, NodeId, Url};
use rquickjs::context::EvalOptions;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{
    ArrayBuffer, Coerced, Context, Ctx, Error as RqError, FromJs, Function, JobError, Module,
    Object, Runtime, TypedArray, Value, qjs,
};
use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const BOOTSTRAP_JS: &str = include_str!("bootstrap.js");

/// Refreshes QuickJS's native stack base so deep JS recursion throws a
/// catchable stack overflow instead of overflowing the OS thread stack.
/// rquickjs only calls `JS_UpdateStackTop` automatically with its `parallel`
/// feature, which this workspace does not enable.
fn refresh_stack_top(ctx: &Ctx<'_>) {
    // SAFETY: `ctx` is a live QuickJS context for the duration of the call.
    unsafe {
        qjs::JS_UpdateStackTop(qjs::JS_GetRuntime(ctx.as_raw().as_ptr()));
    }
}

/// Precompiled QuickJS bytecode for `BOOTSTRAP_JS`, built once per process.
///
/// Falls back to source evaluation if compilation fails on any platform.
static BOOTSTRAP_BYTECODE: LazyLock<Option<Vec<u8>>> = LazyLock::new(|| {
    let rt = Runtime::new().ok()?;
    let ctx = Context::full(&rt).ok()?;
    ctx.with(|ctx| {
        let filename = CString::new("browser-bootstrap.js").ok()?;
        let source = BOOTSTRAP_JS.as_bytes();
        // SAFETY: `ctx` is live, `source` and `filename` are valid pointers for
        // the duration of `JS_Eval`. Returned JSValue is owned and freed below.
        let func = unsafe {
            qjs::JS_Eval(
                ctx.as_raw().as_ptr(),
                source.as_ptr() as *const core::ffi::c_char,
                source.len() as qjs::size_t,
                filename.as_ptr(),
                qjs::JS_EVAL_FLAG_COMPILE_ONLY as core::ffi::c_int,
            )
        };
        if unsafe { qjs::JS_IsException(func) } {
            let _ = ctx.catch();
            return None;
        }
        let mut size: qjs::size_t = 0;
        // SAFETY: `func` is a compiled QuickJS function object belonging to `ctx`.
        let ptr = unsafe {
            qjs::JS_WriteObject(
                ctx.as_raw().as_ptr(),
                &mut size,
                func,
                qjs::JS_WRITE_OBJ_BYTECODE as core::ffi::c_int,
            )
        };
        let out = if !ptr.is_null() && size > 0 {
            // SAFETY: `ptr` is valid for `size` bytes until `js_free`.
            let slice = unsafe { std::slice::from_raw_parts(ptr, size as usize) };
            let vec = slice.to_vec();
            unsafe { qjs::js_free(ctx.as_raw().as_ptr(), ptr as *mut core::ffi::c_void) };
            Some(vec)
        } else {
            if !ptr.is_null() {
                unsafe { qjs::js_free(ctx.as_raw().as_ptr(), ptr as *mut core::ffi::c_void) };
            }
            None
        };
        unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), func) };
        out
    })
});

#[cfg(unix)]
static FALLBACK_URANDOM: LazyLock<Option<Mutex<std::fs::File>>> =
    LazyLock::new(|| std::fs::File::open("/dev/urandom").ok().map(Mutex::new));

// ---------------------------------------------------------------------------
// Scoped host borrow for synchronous JS callbacks
// ---------------------------------------------------------------------------

type ErasedHost = *mut (dyn DomHostBridge + 'static);

thread_local! {
    static ACTIVE_HOST: Cell<Option<ErasedHost>> = const { Cell::new(None) };
    static ACTIVE_DEADLINE: RefCell<Option<Rc<Cell<Option<Instant>>>>> =
        const { RefCell::new(None) };
    static ACTIVE_LAST_CHECK: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

/// Scheduling stalls longer than this are treated as OS preemption rather
/// than script execution time, so a loaded machine does not falsely trip the
/// watchdog while an infinite loop still reaches the deadline.
const WATCHDOG_PREEMPTION_GRACE: Duration = Duration::from_millis(1);

fn account_watchdog_gap(deadline: &Rc<Cell<Option<Instant>>>) {
    let Some(end) = deadline.get() else {
        return;
    };
    let now = Instant::now();
    ACTIVE_LAST_CHECK.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(last) = *slot {
            let gap = now.saturating_duration_since(last);
            if gap > WATCHDOG_PREEMPTION_GRACE {
                deadline.set(Some(end + (gap - WATCHDOG_PREEMPTION_GRACE)));
            }
        }
        *slot = Some(now);
    });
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

fn with_host_pausing_watchdog<R>(f: impl FnOnce(&mut dyn DomHostBridge) -> R) -> Option<R> {
    let ptr = ACTIVE_HOST.with(Cell::get)?;
    // SAFETY: same as `with_host`. Used only around blocking host I/O calls
    // (network fetch, module loading) so non-JS wait time is credited back to
    // the watchdog without calling `Instant::now()` on every tiny DOM access.
    let host: &mut (dyn DomHostBridge + 'static) = unsafe { &mut *ptr };
    let started = Instant::now();
    let result = f(host);
    pause_watchdog_for_host_call(started.elapsed());
    Some(result)
}

/// Host bridge calls (network fetches, module loading, file I/O) run outside
/// QuickJS bytecode execution. Extend the active watchdog deadline by the time
/// spent in the host so slow network requests do not count as a JS infinite
/// loop.
fn pause_watchdog_for_host_call(elapsed: Duration) {
    if !elapsed.is_zero() {
        ACTIVE_DEADLINE.with(|slot| {
            if let Some(deadline) = slot.borrow().as_ref()
                && let Some(end) = deadline.get()
            {
                deadline.set(Some(end + elapsed));
            }
        });
    }
    ACTIVE_LAST_CHECK.with(|slot| {
        *slot.borrow_mut() = Some(Instant::now());
    });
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
///   network I/O happens in [`DomHostBridge::fetch`] during the call. Response
///   bodies are available as `ArrayBuffer`/`Blob` and UTF-8 text.
/// - ES modules support static `import`/`export`, `import.meta.url` and
///   `import.meta.resolve`. Relative/absolute specifiers resolve against the
///   module URL and are fetched through [`DomHostBridge::fetch_module`]
///   (same-origin, CSP `script-src` and blocker aware). Bare specifiers/import
///   maps are not supported, and an async top-level `await` that stays pending
///   returns a runtime error.
///   Because rquickjs 0.15 only exposes `Module::meta()` after evaluation, a
///   first-line `import.meta.url`/`resolve` initialization statement is
///   prepended to every module source.
/// - The execution watchdog uses `max_execution_ms` as the base budget and
///   grants large script/module sources an extra 1 ms per 512 bytes (capped at
///   8 s) so multi-megabyte bundles are not aborted at the small-script
///   default.
///   The embedding engine keeps the runtime alive after a single timeout and
///   disables it after repeated timeouts; heap-limit errors still discard it.
///   When an explicit positive `max_heap_bytes` is configured, the embedding
///   engine pauses JS gracefully at 85% heap usage to preserve the rendered
///   DOM instead of tripping QuickJS's hard OOM limit; the default (`0`) is
///   unlimited and leaves QuickJS's memory limit unset.
/// - The bootstrap API surface may use up to 8 MiB while initializing; a
///   configured positive `max_heap_bytes` is applied once bootstrap completes.
/// - Timer scheduling is driven by the caller-provided `now_ms` passed to
///   [`JsEngine::run_due_timers`]; timers scheduled between calls are relative
///   to the previous `now_ms` (0 before the first call).
/// - The QuickJS native stack guard is fixed at 1 MiB (`JS_UpdateStackTop` is
///   refreshed at every JS entry point) so runaway recursion throws a
///   catchable `RangeError` before the 2 MiB test-thread / 8 MiB worker-thread
///   stack overflows; `max_call_stack_depth` remains the logical depth budget.
/// - `eval_script` performs a microtask checkpoint after successful script
///   evaluation; `dispatch_event` and `run_due_timers` leave promise jobs for
///   [`JsEngine::run_microtasks`].
pub struct QuickJsEngine {
    runtime: Runtime,
    context: Context,
    limits: JsLimits,
    interrupted: Rc<Cell<bool>>,
    deadline: Rc<Cell<Option<Instant>>>,
    canvas_dirty: Rc<Cell<bool>>,
    next_timer_due_ms: Rc<Cell<Option<u64>>>,
    last_timer_now_ms: Rc<Cell<u64>>,
}

impl QuickJsEngine {
    /// Creates a QuickJS runtime with the given limits and installs the
    /// browser API bindings.
    pub fn new(limits: JsLimits) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(map_setup_error)?;
        // The browser bootstrap itself needs a few MiB to compile and install
        // the Web API surface. Apply the configured (possibly tiny) user-script
        // heap cap once the bootstrap has run so a 1 MiB cap still boots and
        // then constrains page scripts.
        const BOOTSTRAP_HEAP_FLOOR: usize = 8 * 1024 * 1024;
        if limits.max_heap_bytes > 0 {
            runtime.set_memory_limit(limits.max_heap_bytes.max(BOOTSTRAP_HEAP_FLOOR));
        }
        // QuickJS allocates each JS frame's locals/operand stack on the C
        // stack via alloca; keep the guard at 1 MiB so deep recursion throws a
        // catchable RangeError before the 2 MiB test-thread / 8 MiB worker and
        // main-thread stacks overflow.
        const QUICKJS_STACK_BYTES: usize = 1024 * 1024;
        runtime.set_max_stack_size(QUICKJS_STACK_BYTES);
        runtime.set_loader(BrowserModuleResolver, BrowserModuleLoader);
        let context = Context::full(&runtime).map_err(map_setup_error)?;

        let interrupted = Rc::new(Cell::new(false));
        let deadline = Rc::new(Cell::new(None::<Instant>));
        let canvas_dirty = Rc::new(Cell::new(false));
        let next_timer_due_ms = Rc::new(Cell::new(None::<u64>));
        let last_timer_now_ms = Rc::new(Cell::new(0u64));
        {
            let handler_deadline = deadline.clone();
            let handler_interrupted = interrupted.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || {
                account_watchdog_gap(&handler_deadline);
                if let Some(end) = handler_deadline.get()
                    && Instant::now() >= end
                {
                    handler_interrupted.set(true);
                    return true;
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
            canvas_dirty,
            next_timer_due_ms,
            last_timer_now_ms,
        };
        engine.install_bindings()?;
        engine
            .runtime
            .set_host_promise_rejection_tracker(Some(Box::new(
                |ctx, promise, reason, is_handled| {
                    let Ok(hook) = ctx
                        .globals()
                        .get::<_, Function>("__browser_rejection_tracker")
                    else {
                        return;
                    };
                    if hook.call::<_, ()>((promise, reason, is_handled)).is_err() {
                        let _ = ctx.catch();
                    }
                },
            )));
        if engine.limits.max_heap_bytes > 0 {
            engine
                .runtime
                .set_memory_limit(engine.limits.max_heap_bytes);
        }
        engine.runtime.run_gc();
        Ok(engine)
    }

    /// Returns the resource limits configured for this engine.
    pub fn limits(&self) -> &JsLimits {
        &self.limits
    }

    fn install_bindings(&self) -> Result<(), JsError> {
        let context = self.context.clone();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let next_timer_due_ms = self.next_timer_due_ms.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            let native = Object::new(ctx.clone()).map_err(map_setup_error)?;
            register_native(
                &ctx,
                &native,
                Instant::now(),
                canvas_dirty,
                next_timer_due_ms,
            )
            .map_err(map_setup_error)?;
            let globals = ctx.globals();
            globals
                .set("__browser_native", native)
                .map_err(map_setup_error)?;
            globals
                .set("__browser_user_agent", self.limits.user_agent.as_str())
                .map_err(map_setup_error)?;
            globals
                .set("__browser_platform", platform_string())
                .map_err(map_setup_error)?;
            globals
                .set("__browser_hardware_concurrency", hardware_concurrency())
                .map_err(map_setup_error)?;
            let mut ran_bytecode = false;
            if let Some(bytes) = BOOTSTRAP_BYTECODE.as_deref() {
                // SAFETY: `bytes` was emitted by `JS_WriteObject(JS_WRITE_OBJ_BYTECODE)`
                // from the same QuickJS build in this process.
                let func = unsafe {
                    qjs::JS_ReadObject(
                        ctx.as_raw().as_ptr(),
                        bytes.as_ptr(),
                        bytes.len() as qjs::size_t,
                        qjs::JS_READ_OBJ_BYTECODE as core::ffi::c_int,
                    )
                };
                if unsafe { !qjs::JS_IsException(func) } {
                    ran_bytecode = true;
                    let res = unsafe { qjs::JS_EvalFunction(ctx.as_raw().as_ptr(), func) };
                    if unsafe { qjs::JS_IsException(res) } {
                        unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), res) };
                        return Err(map_eval_error(&ctx, RqError::Exception, interrupted.get()));
                    }
                    unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), res) };
                } else {
                    let _ = ctx.catch();
                }
            }
            if !ran_bytecode {
                let mut options = EvalOptions::default();
                options.global = true;
                options.strict = false;
                options.filename = Some("browser-bootstrap.js".to_string());
                if let Err(err) = ctx.eval_with_options::<(), _>(BOOTSTRAP_JS, options) {
                    return Err(map_eval_error(&ctx, err, interrupted.get()));
                }
            }
            globals
                .remove("__browser_native")
                .map_err(map_setup_error)?;
            globals
                .remove("__browser_user_agent")
                .map_err(map_setup_error)?;
            globals
                .remove("__browser_platform")
                .map_err(map_setup_error)?;
            globals
                .remove("__browser_hardware_concurrency")
                .map_err(map_setup_error)?;
            Ok(())
        })
    }

    /// QuickJS can surface an allocation failure as a `null`/`undefined`
    /// exception when the heap limit is reached during compilation. Report it
    /// as `OutOfMemory` when the runtime is near its configured heap limit.
    fn reclassify_oom(&self, result: Result<(), JsError>) -> Result<(), JsError> {
        if let Err(JsError::Runtime(message)) = &result
            && (message == "null" || message == "undefined")
            && self.limits.max_heap_bytes > 0
            && self.memory_usage_bytes().saturating_mul(100)
                >= self.limits.max_heap_bytes.saturating_mul(80)
        {
            return Err(JsError::OutOfMemory);
        }
        result
    }

    fn begin_execution(&self) -> ExecutionGuard {
        self.begin_execution_with_extra(0)
    }

    /// Starts a watchdog window with the configured base budget plus an
    /// optional per-call allowance.
    fn begin_execution_with_extra(&self, extra_ms: u64) -> ExecutionGuard {
        self.interrupted.set(false);
        let deadline = if self.limits.max_execution_ms == 0 {
            None
        } else {
            Some(
                Instant::now()
                    + Duration::from_millis(self.limits.max_execution_ms.saturating_add(extra_ms)),
            )
        };
        self.deadline.set(deadline);
        ACTIVE_DEADLINE.with(|slot| {
            *slot.borrow_mut() = Some(self.deadline.clone());
        });
        ACTIVE_LAST_CHECK.with(|slot| {
            *slot.borrow_mut() = Some(Instant::now());
        });
        ExecutionGuard {
            deadline: self.deadline.clone(),
        }
    }
}

/// Per-script watchdog allowance for large scripts.
///
/// `max_execution_ms` remains the base budget for small scripts and all
/// non-script turns, but parsing + evaluating a multi-megabyte bundle (for
/// example YouTube's 1.26 MB Polymer/Closure base bundle) legitimately takes
/// far longer than 100 ms. Grant one extra millisecond per 512 bytes of source
/// (roughly 2 KiB/ms), capped at 8 seconds, so large scripts get a proportional
/// budget while tiny infinite loops still abort at the configured limit.
fn script_extra_budget(source_len: usize) -> u64 {
    u64::try_from(source_len / 512)
        .unwrap_or(u64::MAX)
        .min(8_000)
}

fn platform_string() -> &'static str {
    if cfg!(target_os = "macos") {
        "MacIntel"
    } else if cfg!(target_os = "windows") {
        "Win32"
    } else {
        "Linux x86_64"
    }
}

fn hardware_concurrency() -> u32 {
    std::thread::available_parallelism()
        .map(|count| u32::try_from(count.get()).unwrap_or(4))
        .unwrap_or(4)
}

struct ExecutionGuard {
    deadline: Rc<Cell<Option<Instant>>>,
}

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.deadline.set(None);
        ACTIVE_DEADLINE.with(|slot| {
            *slot.borrow_mut() = None;
        });
        ACTIVE_LAST_CHECK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

// ---------------------------------------------------------------------------
// ES module resolution, loading and import.meta
// ---------------------------------------------------------------------------

fn resolve_module_specifier(base: &str, name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    if let Ok(abs) = Url::parse(name) {
        return Some(abs.to_string());
    }
    if !(name.starts_with('/') || name.starts_with('.') || name.starts_with('#')) {
        // Bare specifiers are not supported by browsers without an import map.
        return None;
    }
    let base = Url::parse(base).ok()?;
    base.join(name).ok().map(|url| url.to_string())
}

fn js_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// rquickjs 0.15 only exposes `Module::meta()` after evaluation, which is too
/// late for module bodies that read `import.meta.url`. Prepending a tiny
/// statement on the first line initializes `import.meta.url`/`resolve` before
/// the module body executes without shifting line numbers.
fn prepend_module_meta(filename: &str, source: &str) -> String {
    let literal = js_string_literal(filename);
    format!(
        "import.meta.url={literal};import.meta.resolve=function(s){{return typeof __browser_resolve_module==='function'?__browser_resolve_module(import.meta.url,String(s)):String(s);}};{source}"
    )
}

struct BrowserModuleResolver;

impl Resolver for BrowserModuleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let mapped = with_host(|host| host.resolve_import_specifier(name, base)).flatten();
        if let Some(resolved) = mapped {
            return Ok(resolved);
        }
        resolve_module_specifier(base, name).ok_or_else(|| {
            RqError::new_resolving_message(base, name, "unable to resolve module specifier")
        })
    }
}

struct BrowserModuleLoader;

impl Loader for BrowserModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js>> {
        let fetched = with_host_pausing_watchdog(|host| {
            let source_url = host.current_url();
            host.fetch_module(name, &source_url)
        });
        let response = match fetched {
            Some(Ok(response)) => response,
            Some(Err(message)) => return Err(RqError::new_loading_message(name, message)),
            None => {
                return Err(RqError::new_loading_message(
                    name,
                    "host bridge unavailable",
                ));
            }
        };
        if !(200..300).contains(&response.status) {
            return Err(RqError::new_loading_message(
                name,
                format!("module request failed with HTTP status {}", response.status),
            ));
        }
        let source = String::from_utf8_lossy(&response.body);
        let source = source.strip_prefix('\u{feff}').unwrap_or(&source);
        let patched = prepend_module_meta(name, source);
        Module::declare(ctx.clone(), name, patched)
    }
}

// ---------------------------------------------------------------------------
// Native fetch/URL helpers
// ---------------------------------------------------------------------------

fn fetch_result_object<'js>(
    ctx: &Ctx<'js>,
    result: Result<FetchBridgeResponse, String>,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    match result {
        Ok(response) => {
            obj.set("ok", response.ok)?;
            obj.set("status", i32::from(response.status))?;
            obj.set("statusText", response.status_text)?;
            obj.set("url", response.url)?;
            obj.set("contentType", response.content_type)?;
            let mut flat_headers = Vec::with_capacity(response.headers.len() * 2);
            for (name, value) in &response.headers {
                flat_headers.push(name.clone());
                flat_headers.push(value.clone());
            }
            obj.set("headers", flat_headers)?;
            obj.set("type", response.response_type)?;
            obj.set("redirected", response.redirected)?;
            let buffer = ArrayBuffer::new(ctx.clone(), response.body)?;
            obj.set("body", buffer)?;
        }
        Err(message) => {
            obj.set("error", message)?;
        }
    }
    Ok(obj)
}

fn parse_packed_headers(raw: &str) -> Vec<(String, String)> {
    raw.split(char::from(0x1e))
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| entry.split_once(char::from(0x1f)))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len().saturating_mul(3) / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        if byte == b'=' {
            break;
        }
        if byte.is_ascii_whitespace() {
            continue;
        }
        let value: u32 = match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("invalid base64 request body".to_string()),
        };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = bytes.get(i + 1).copied();
        let b2 = bytes.get(i + 2).copied();
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1.unwrap_or(0) >> 4)) as usize] as char);
        if b1.is_some() {
            out.push(
                TABLE[(((b1.unwrap_or(0) & 0x0f) << 2) | (b2.unwrap_or(0) >> 6)) as usize] as char,
            );
        } else {
            out.push('=');
        }
        if b2.is_some() {
            out.push(TABLE[(b2.unwrap_or(0) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn parse_url_parts(input: &str, base: Option<&str>) -> Option<Vec<String>> {
    let url = match base {
        Some(base) => Url::parse(base).ok()?.join(input).ok()?,
        None => Url::parse(input).ok()?,
    };
    let origin = origin_of(&url).unwrap_or_else(|| "null".to_string());
    let host = match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_string(),
        (None, _) => String::new(),
    };
    Some(vec![
        url.as_str().to_string(),
        format!("{}:", url.scheme()),
        url.username().to_string(),
        url.password().unwrap_or("").to_string(),
        host,
        url.host_str().unwrap_or("").to_string(),
        url.port().map(|port| port.to_string()).unwrap_or_default(),
        url.path().to_string(),
        url.query()
            .map(|query| format!("?{query}"))
            .unwrap_or_default(),
        url.fragment()
            .map(|fragment| format!("#{fragment}"))
            .unwrap_or_default(),
        origin,
    ])
}

impl JsEngine for QuickJsEngine {
    fn eval_script(
        &mut self,
        source: &str,
        filename: &str,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution_with_extra(script_extra_budget(source.len()));
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        let result = context.with(|ctx| {
            refresh_stack_top(&ctx);
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(filename.to_string());
            match ctx.eval_with_options::<(), _>(source, options) {
                Ok(()) => {
                    drain_jobs(&ctx, &interrupted)?;
                    flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
                }
                Err(err) => Err(map_eval_error(&ctx, err, interrupted.get())),
            }
        });
        self.reclassify_oom(result)
    }

    fn eval_module(
        &mut self,
        source: &str,
        filename: &str,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution_with_extra(script_extra_budget(source.len()));
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        let patched = prepend_module_meta(filename, source);
        let result = context.with(|ctx| {
            refresh_stack_top(&ctx);
            let module = match Module::declare(ctx.clone(), filename, patched) {
                Ok(module) => module,
                Err(err) => return Err(map_eval_error(&ctx, err, interrupted.get())),
            };
            let (module, promise) = match module.eval() {
                Ok(evaluated) => evaluated,
                Err(err) => return Err(map_eval_error(&ctx, err, interrupted.get())),
            };
            match promise.finish::<()>() {
                Ok(()) => {}
                Err(RqError::WouldBlock) => {
                    return Err(JsError::Runtime(
                        "module evaluation is still pending (async top-level await is not supported)"
                            .to_string(),
                    ));
                }
                Err(err) => return Err(map_eval_error(&ctx, err, interrupted.get())),
            }
            let _ = module;
            drain_jobs(&ctx, &interrupted)?;
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
        });
        self.reclassify_oom(result)
    }

    fn dispatch_lifecycle(
        &mut self,
        phase: LifecyclePhase,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        let result = context.with(|ctx| {
            refresh_stack_top(&ctx);
            let hook: Function = ctx
                .globals()
                .get("__browser_lifecycle")
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            match hook.call::<_, ()>((phase.as_str(),)) {
                Ok(()) => {
                    drain_jobs(&ctx, &interrupted)?;
                    flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
                }
                Err(err) => Err(map_eval_error(&ctx, err, interrupted.get())),
            }
        });
        self.reclassify_oom(result)
    }

    fn set_visibility(
        &mut self,
        visible: bool,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        let result = context.with(|ctx| {
            refresh_stack_top(&ctx);
            let hook: Function = match ctx.globals().get("__browser_visibility_change") {
                Ok(hook) => hook,
                Err(_) => return Ok(()),
            };
            match hook.call::<_, ()>((visible,)) {
                Ok(()) => {
                    drain_jobs(&ctx, &interrupted)?;
                    flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
                }
                Err(err) => Err(map_eval_error(&ctx, err, interrupted.get())),
            }
        });
        self.reclassify_oom(result)
    }

    fn has_pending_work(&self) -> bool {
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            let hook: Function = match ctx.globals().get("__browser_has_pending_work") {
                Ok(hook) => hook,
                Err(_) => return false,
            };
            match hook.call::<_, bool>(()) {
                Ok(pending) => pending,
                Err(_) => {
                    let _ = ctx.catch();
                    false
                }
            }
        })
    }

    fn next_timer_delay_ms(&self) -> Option<u64> {
        let due = self.next_timer_due_ms.get()?;
        Some(due.saturating_sub(self.last_timer_now_ms.get()))
    }

    fn run_observers(&mut self, host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            let hook: Function = match ctx.globals().get("__browser_run_observers") {
                Ok(hook) => hook,
                Err(_) => return Ok(()),
            };
            match hook.call::<_, bool>(()) {
                Ok(true) => drain_jobs(&ctx, &interrupted)?,
                Ok(false) => {}
                Err(err) => return Err(map_eval_error(&ctx, err, interrupted.get())),
            }
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
        })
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
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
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
            let prevented = result.map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)?;
            Ok(prevented)
        })
    }

    fn stream_event(
        &mut self,
        stream_id: u64,
        event: &FetchStreamEvent,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            match event {
                FetchStreamEvent::Headers(headers) => {
                    let hook: Function = ctx
                        .globals()
                        .get("__browser_stream_headers")
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                    let mut flat = Vec::with_capacity(headers.headers.len() * 2);
                    for (name, value) in &headers.headers {
                        flat.push(name.clone());
                        flat.push(value.clone());
                    }
                    let meta = format!(
                        "{}\x1f{}\x1f{}",
                        headers.response_type,
                        u8::from(headers.redirected),
                        u8::from(headers.ok)
                    );
                    hook.call::<_, ()>((
                        stream_id as f64,
                        i32::from(headers.status),
                        headers.status_text.clone(),
                        headers.url.clone(),
                        headers.content_type.clone(),
                        flat,
                        meta,
                    ))
                    .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                }
                FetchStreamEvent::Chunk(bytes) => {
                    let hook: Function = ctx
                        .globals()
                        .get("__browser_stream_chunk")
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                    let buffer = ArrayBuffer::new(ctx.clone(), bytes.clone())
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                    hook.call::<_, ()>((stream_id as f64, buffer))
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                }
                FetchStreamEvent::End => {
                    let hook: Function = ctx
                        .globals()
                        .get("__browser_stream_end")
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                    hook.call::<_, ()>((stream_id as f64,))
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                }
                FetchStreamEvent::Error { message, aborted } => {
                    let hook: Function = ctx
                        .globals()
                        .get("__browser_stream_error")
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                    hook.call::<_, ()>((stream_id as f64, message.clone(), *aborted))
                        .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
                }
            }
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
        })
    }

    fn mse_event(
        &mut self,
        source_id: u64,
        sb_id: Option<u64>,
        event_type: &str,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            let hook: Function = match ctx.globals().get("__browser_mse_event") {
                Ok(hook) => hook,
                Err(_) => return Ok(()),
            };
            let sb_id = sb_id.map_or(-1.0, |id| id as f64);
            hook.call::<_, ()>((source_id as f64, sb_id, event_type.to_string()))
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
        })
    }

    fn run_microtasks(&mut self, host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            drain_jobs(&ctx, &interrupted)?;
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
        })
    }

    fn run_due_timers(&mut self, now_ms: u64, host: &mut dyn DomHostBridge) -> Result<(), JsError> {
        self.last_timer_now_ms.set(now_ms);
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution();
        let interrupted = self.interrupted.clone();
        let canvas_dirty = self.canvas_dirty.clone();
        let context = self.context.clone();
        context.with(|ctx| {
            refresh_stack_top(&ctx);
            let hook: Function = ctx
                .globals()
                .get("__browser_run_timers")
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            hook.call::<_, ()>((now_ms as f64,))
                .map_err(|err| map_eval_error(&ctx, err, interrupted.get()))?;
            flush_canvas_hook(&ctx, &interrupted, &canvas_dirty)
        })
    }

    fn max_heap_bytes(&self) -> usize {
        self.limits.max_heap_bytes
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

    fn set_max_heap_bytes(&mut self, bytes: usize) {
        if self.limits.max_heap_bytes == bytes {
            return;
        }
        self.limits.max_heap_bytes = bytes;
        // QuickJS treats a 0 memory limit as unlimited.
        self.runtime.set_memory_limit(bytes);
    }

    fn dispatch_message(
        &mut self,
        data_json: &str,
        origin: &str,
        source_frame: u32,
        host: &mut dyn DomHostBridge,
    ) -> Result<(), JsError> {
        let _scope = HostScope::new(host);
        let _guard = self.begin_execution_with_extra(script_extra_budget(data_json.len()));
        let result = self.context.with(|ctx| {
            refresh_stack_top(&ctx);
            let globals = ctx.globals();
            let Ok(func) = globals.get::<_, Function>("__browser_dispatch_message") else {
                return Ok(());
            };
            func.call::<_, ()>((data_json.to_string(), origin.to_string(), source_frame))
                .map_err(|err| map_eval_error(&ctx, err, self.interrupted.get()))
        });
        self.deadline.set(None);
        result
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

fn flush_canvas_hook<'js>(
    ctx: &Ctx<'js>,
    interrupted: &Rc<Cell<bool>>,
    canvas_dirty: &Rc<Cell<bool>>,
) -> Result<(), JsError> {
    if !canvas_dirty.get() {
        return Ok(());
    }
    canvas_dirty.set(false);
    let hook: Function = match ctx.globals().get("__browser_flush_canvases") {
        Ok(hook) => hook,
        Err(_) => return Ok(()),
    };
    match hook.call::<_, ()>(()) {
        Ok(()) => Ok(()),
        Err(err) => Err(map_eval_error(ctx, err, interrupted.get())),
    }
}

fn mse_status(result: Result<(), String>) -> String {
    match result {
        Ok(()) => "ok".to_string(),
        Err(err) => format!("err:{err}"),
    }
}

fn value_to_bytes<'js>(val: &Value<'js>) -> Option<Vec<u8>> {
    if let Some(ab) = val
        .as_object()
        .and_then(|o| ArrayBuffer::from_object(o.clone()))
    {
        // SAFETY: synchronous native callback; JS cannot mutate/free the buffer
        // while we copy it into a Vec<u8>.
        return unsafe { ab.as_bytes() }.map(|s| s.to_vec());
    }
    if let Some(ta) = val
        .as_object()
        .and_then(|o| TypedArray::<u8>::from_object(o.clone()).ok())
    {
        // SAFETY: same as above.
        return unsafe { ta.as_bytes() }.map(|s| s.to_vec());
    }
    if let Some(s) = val.as_string().and_then(|s| s.to_string().ok()) {
        return decode_base64(&s).ok();
    }
    None
}

fn with_buffer_bytes_mut<'js>(ctx: &Ctx<'js>, val: &Value<'js>, f: impl FnOnce(&mut [u8])) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let mut size: qjs::size_t = 0;
    let raw_val = obj.as_raw();
    // SAFETY: `obj` is a live JS object belonging to `ctx`; `JS_GetArrayBuffer`
    // returns NULL if it is not an ArrayBuffer.
    let ptr = unsafe { qjs::JS_GetArrayBuffer(ctx.as_raw().as_ptr(), &mut size, raw_val) };
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `ptr` points to `size` writable bytes owned by the ArrayBuffer,
    // and we do not re-enter JS during `f`.
    let slice = unsafe { std::slice::from_raw_parts_mut(ptr, size as usize) };
    f(slice);
    true
}

fn fill_random_bytes_fallback(buf: &mut [u8]) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Some(mutex) = FALLBACK_URANDOM.as_ref() {
            let mut file = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
            return file.read_exact(buf).map_err(|e| e.to_string());
        }
        let mut file = std::fs::File::open("/dev/urandom").map_err(|e| e.to_string())?;
        file.read_exact(buf).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        Err("random bytes unavailable".to_string())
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
        if value.is_null() {
            message = "null".to_string();
        } else if value.is_undefined() {
            message = "undefined".to_string();
        } else if value.is_object() {
            let json = match ctx.json_stringify(value.clone()) {
                Ok(Some(text)) => String::from_js(ctx, text.into()).ok(),
                Ok(None) => None,
                Err(_) => {
                    let _ = ctx.catch();
                    None
                }
            };
            message = json
                .or_else(|| {
                    Coerced::<String>::from_js(ctx, value.clone())
                        .ok()
                        .map(|c| c.0)
                })
                .unwrap_or_else(|| "<exception>".to_string());
        } else {
            message = String::from_js(ctx, value.clone())
                .ok()
                .or_else(|| {
                    Coerced::<String>::from_js(ctx, value.clone())
                        .ok()
                        .map(|c| c.0)
                })
                .unwrap_or_else(|| "<exception>".to_string());
        }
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

fn register_native<'js>(
    ctx: &Ctx<'js>,
    native: &Object<'js>,
    start: Instant,
    canvas_dirty: Rc<Cell<bool>>,
    next_timer_due_ms: Rc<Cell<Option<u64>>>,
) -> rquickjs::Result<()> {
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

    let f = Function::new(ctx.clone(), |ctx: Ctx, obj: Object| -> bool {
        // SAFETY: `ctx` is live and `obj` is a valid JS object owned by it.
        // Marks `document.all` with the Annex B [[IsHTMLDDA]] exotic behavior.
        unsafe { qjs::JS_SetIsHTMLDDA(ctx.as_raw().as_ptr(), obj.as_raw()) };
        true
    })?;
    native.set("markHTMLDDA", f)?;

    let f = Function::new(
        ctx.clone(),
        |frame: u32, op: String, args: String| -> String {
            host_or("null".to_string(), |h| h.frame_op(frame, &op, &args))
        },
    )?;
    native.set("frameOp", f)?;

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
        host_or(-1, |h| id_or_none(h.first_child(node_id(node))))
    })?;
    native.set("firstChild", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none(h.last_child(node_id(node))))
    })?;
    native.set("lastChild", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, node: u32| -> rquickjs::Result<Option<Object<'js>>> {
            let Some((kind, tag)) = host_or(None, |h| h.node_meta(node_id(node))) else {
                return Ok(None);
            };
            let obj = Object::new(ctx)?;
            obj.set("kind", i32::from(kind))?;
            obj.set("tag", tag)?;
            Ok(Some(obj))
        },
    )?;
    native.set("nodeMeta", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<Vec<f64>> {
        host_or(None, |h| h.node_metrics(node_id(node)))
            .map(|m| m.into_iter().map(f64::from).collect())
    })?;
    native.set("nodeMetrics", f)?;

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

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<f64> {
        host_or(None, |h| h.image_dimensions(node_id(node)))
            .map(|(width, height)| vec![f64::from(width), f64::from(height)])
            .unwrap_or_default()
    })?;
    native.set("imageDimensions", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(true, |h| h.image_complete(node_id(node)))
    })?;
    native.set("imageComplete", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.image_current_src(node_id(node)))
    })?;
    native.set("imageCurrentSrc", f)?;

    let f = Function::new(ctx.clone(), |media_type: String| -> String {
        host_or(String::new(), |h| h.media_can_play_type(&media_type))
    })?;
    native.set("mediaCanPlayType", f)?;

    let f = Function::new(
        ctx.clone(),
        |url: String, body_base64: String, content_type: Option<String>| -> bool {
            let body = decode_base64(&body_base64).unwrap_or_default();
            host_or(false, |h| {
                h.send_beacon(&url, &body, content_type.as_deref())
            })
        },
    )?;
    native.set("sendBeacon", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.element_click(node_id(node)))
    })?;
    native.set("elementClick", f)?;

    let f = Function::new(
        ctx.clone(),
        |node: u32, property: String| -> Option<String> {
            host_or(None, |h| h.media_property(node_id(node), &property))
        },
    )?;
    native.set("mediaProperty", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> String {
        host_or("not_supported".to_string(), |h| h.media_play(node_id(node)))
    })?;
    native.set("mediaPlay", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.media_pause(node_id(node)))
    })?;
    native.set("mediaPause", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.media_load(node_id(node)))
    })?;
    native.set("mediaLoad", f)?;

    let f = Function::new(ctx.clone(), |node: u32, time: f64| -> bool {
        host_or(false, |h| h.media_set_current_time(node_id(node), time))
    })?;
    native.set("mediaSetCurrentTime", f)?;

    let f = Function::new(ctx.clone(), |node: u32, volume: f64| -> bool {
        host_or(false, |h| h.media_set_volume(node_id(node), volume))
    })?;
    native.set("mediaSetVolume", f)?;

    let f = Function::new(ctx.clone(), |node: u32, rate: f64| -> bool {
        host_or(false, |h| h.media_set_rate(node_id(node), rate))
    })?;
    native.set("mediaSetRate", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.mse_supported())
    })?;
    native.set("mseSupported", f)?;

    let f = Function::new(ctx.clone(), |media_type: String| -> bool {
        host_or(false, |h| h.mse_is_type_supported(&media_type))
    })?;
    native.set("mseIsTypeSupported", f)?;

    let f = Function::new(ctx.clone(), || -> f64 {
        host_or(0, |h| h.mse_create()) as f64
    })?;
    native.set("mseCreate", f)?;

    let f = Function::new(ctx.clone(), |source_id: f64| -> String {
        host_or(String::new(), |h| h.mse_create_object_url(source_id as u64))
    })?;
    native.set("mseCreateObjectUrl", f)?;

    let f = Function::new(ctx.clone(), |url: String| {
        host_or((), |h| h.mse_revoke_object_url(&url));
    })?;
    native.set("mseRevokeObjectUrl", f)?;

    let f = Function::new(
        ctx.clone(),
        |source_id: f64, name: String| -> Option<String> {
            host_or(None, |h| h.mse_source_property(source_id as u64, &name))
        },
    )?;
    native.set("mseSourceProperty", f)?;

    let f = Function::new(ctx.clone(), |source_id: f64, duration: f64| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_set_duration(source_id as u64, duration)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSetDuration", f)?;

    let f = Function::new(
        ctx.clone(),
        |source_id: f64, media_type: String| -> String {
            match host_or(Err("invalid_state".to_string()), |h| {
                h.mse_add_source_buffer(source_id as u64, &media_type)
                    .map_err(|e| e.to_string())
            }) {
                Ok(id) => format!("ok:{id}"),
                Err(err) => format!("err:{err}"),
            }
        },
    )?;
    native.set("mseAddSourceBuffer", f)?;

    let f = Function::new(ctx.clone(), |source_id: f64, sb_id: f64| -> bool {
        host_or(false, |h| {
            h.mse_remove_source_buffer(source_id as u64, sb_id as u64)
        })
    })?;
    native.set("mseRemoveSourceBuffer", f)?;

    let f = Function::new(
        ctx.clone(),
        |source_id: f64, error: Option<String>| -> String {
            mse_status(host_or(Err("invalid_state".to_string()), |h| {
                h.mse_end_of_stream(source_id as u64, error)
                    .map_err(|e| e.to_string())
            }))
        },
    )?;
    native.set("mseEndOfStream", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, name: String| -> Option<String> {
        host_or(None, |h| h.mse_sb_property(sb_id as u64, &name))
    })?;
    native.set("mseSbProperty", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, mode: String| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_set_mode(sb_id as u64, &mode)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbSetMode", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, offset: f64| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_set_timestamp_offset(sb_id as u64, offset)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbSetTimestampOffset", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, start: f64, end: f64| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_set_append_window(sb_id as u64, start, end)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbSetAppendWindow", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, data: Value| -> String {
        let Some(bytes) = value_to_bytes(&data) else {
            return "err:type".to_string();
        };
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_append(sb_id as u64, bytes)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbAppend", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_abort(sb_id as u64).map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbAbort", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, start: f64, end: f64| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_remove(sb_id as u64, start, end)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbRemove", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64, media_type: String| -> String {
        mse_status(host_or(Err("invalid_state".to_string()), |h| {
            h.mse_sb_change_type(sb_id as u64, &media_type)
                .map_err(|e| e.to_string())
        }))
    })?;
    native.set("mseSbChangeType", f)?;

    let f = Function::new(ctx.clone(), |sb_id: f64| -> Vec<f64> {
        host_or(Vec::new(), |h| h.mse_sb_buffered(sb_id as u64))
    })?;
    native.set("mseSbBuffered", f)?;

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

    // Layout geometry.
    let f = Function::new(ctx.clone(), |node: u32| -> Vec<f64> {
        host_or(Vec::new(), |h| {
            h.node_rect(node_id(node))
                .map(|rect| {
                    vec![
                        f64::from(rect.x),
                        f64::from(rect.y),
                        f64::from(rect.width),
                        f64::from(rect.height),
                    ]
                })
                .unwrap_or_default()
        })
    })?;
    native.set("nodeRect", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.node_has_box(node_id(node)))
    })?;
    native.set("nodeHasBox", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<f64> {
        host_or(Vec::new(), |h| {
            h.node_content_rect(node_id(node))
                .map(|rect| {
                    vec![
                        f64::from(rect.x),
                        f64::from(rect.y),
                        f64::from(rect.width),
                        f64::from(rect.height),
                    ]
                })
                .unwrap_or_default()
        })
    })?;
    native.set("nodeContentRect", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<f64> {
        host_or(Vec::new(), |h| {
            let mut out = Vec::new();
            for rect in h.node_client_rects(node_id(node)) {
                out.extend_from_slice(&[
                    f64::from(rect.x),
                    f64::from(rect.y),
                    f64::from(rect.width),
                    f64::from(rect.height),
                ]);
            }
            out
        })
    })?;
    native.set("nodeRects", f)?;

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

    let f = Function::new(ctx.clone(), |form: u32, submitter: i32| -> bool {
        host_or(false, |h| {
            h.form_submit(
                node_id(form),
                (submitter >= 0).then(|| node_id(submitter as u32)),
            )
        })
    })?;
    native.set("formSubmit", f)?;

    let f = Function::new(ctx.clone(), |form: u32| -> bool {
        host_or(false, |h| h.form_reset(node_id(form)))
    })?;
    native.set("formReset", f)?;

    // Window / Web APIs.
    let f = Function::new(ctx.clone(), || -> String {
        host_or(String::new(), |h| h.current_url())
    })?;
    native.set("currentUrl", f)?;

    let f = Function::new(ctx.clone(), || -> String {
        host_or(String::new(), |h| h.base_url())
    })?;
    native.set("baseURL", f)?;

    let f = Function::new(ctx.clone(), || -> i32 {
        host_or(-1, |h| id_or_none_opt(h.current_script()))
    })?;
    native.set("currentScript", f)?;

    let f = Function::new(ctx.clone(), || -> String {
        host_or(String::new(), |h| h.selection_text())
    })?;
    native.set("selectionText", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.clear_selection())
    })?;
    native.set("clearSelection", f)?;

    let f = Function::new(ctx.clone(), |url: String| -> bool {
        host_or(false, |h| h.navigate(&url))
    })?;
    native.set("navigate", f)?;

    let f = Function::new(ctx.clone(), || -> String {
        host_or("null".to_string(), |h| h.history_state())
    })?;
    native.set("historyState", f)?;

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

    let f = Function::new(ctx.clone(), || -> u32 {
        host_or(1, |h| h.history_length().min(u32::MAX as usize) as u32)
    })?;
    native.set("historyLength", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.reload_document())
    })?;
    native.set("reloadPage", f)?;

    let f = Function::new(ctx.clone(), |url: String| -> bool {
        host_or(false, |h| h.replace_location(&url))
    })?;
    native.set("replaceLocation", f)?;

    let f = Function::new(ctx.clone(), |url: String| -> bool {
        host_or(false, |h| h.open_new_tab(&url))
    })?;
    native.set("openNewTab", f)?;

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

    let f = Function::new(ctx.clone(), || -> Vec<String> {
        host_or(Vec::new(), |h| h.local_storage_keys())
    })?;
    native.set("storageKeys", f)?;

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
        |ctx: Ctx<'js>,
         url: String,
         method: String,
         body_base64: Option<String>,
         packed_headers: String,
         packed_options: String|
         -> rquickjs::Result<Object<'js>> {
            let body = match body_base64 {
                Some(encoded) => match decode_base64(&encoded) {
                    Ok(bytes) => Some(bytes),
                    Err(message) => {
                        return fetch_result_object(&ctx, Err(message));
                    }
                },
                None => None,
            };
            let headers = parse_packed_headers(&packed_headers);
            let mut options = packed_options.split(char::from(0x1f));
            let credentials = options.next().unwrap_or("same-origin").to_string();
            let mode = options.next().unwrap_or("cors").to_string();
            let redirect = options.next().unwrap_or("follow").to_string();
            let content_type = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.clone());
            let result = with_host_pausing_watchdog(|h| {
                let source_url = h.current_url();
                let request = FetchBridgeRequest {
                    url,
                    method,
                    headers,
                    body,
                    content_type,
                    source_url: Some(source_url),
                    credentials,
                    mode,
                    redirect,
                };
                h.fetch(&request)
            })
            .unwrap_or_else(|| Err("host bridge unavailable".to_string()));
            fetch_result_object(&ctx, result)
        },
    )?;
    native.set("fetch", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, url: String, source_url: String| -> rquickjs::Result<Object<'js>> {
            let result = with_host_pausing_watchdog(|h| h.fetch_module(&url, &source_url))
                .unwrap_or_else(|| Err("host bridge unavailable".to_string()));
            fetch_result_object(&ctx, result)
        },
    )?;
    native.set("fetchModule", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.streaming_fetch_supported())
    })?;
    native.set("streamingFetchSupported", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         url: String,
         method: String,
         body_base64: Option<String>,
         packed_headers: String,
         packed_options: String|
         -> rquickjs::Result<Object<'js>> {
            let obj = Object::new(ctx.clone())?;
            let body = match body_base64 {
                Some(encoded) => match decode_base64(&encoded) {
                    Ok(bytes) => Some(bytes),
                    Err(message) => {
                        obj.set("error", message)?;
                        return Ok(obj);
                    }
                },
                None => None,
            };
            let headers = parse_packed_headers(&packed_headers);
            let mut options = packed_options.split(char::from(0x1f));
            let credentials = options.next().unwrap_or("same-origin").to_string();
            let mode = options.next().unwrap_or("cors").to_string();
            let redirect = options.next().unwrap_or("follow").to_string();
            let content_type = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.clone());
            let result = host_or(Err("host bridge unavailable".to_string()), |h| {
                let source_url = h.current_url();
                let request = FetchBridgeRequest {
                    url,
                    method,
                    headers,
                    body,
                    content_type,
                    source_url: Some(source_url),
                    credentials,
                    mode,
                    redirect,
                };
                h.fetch_start(&request)
            });
            match result {
                Ok(id) => obj.set("id", id as f64)?,
                Err(message) => obj.set("error", message)?,
            }
            Ok(obj)
        },
    )?;
    native.set("fetchStart", f)?;

    let f = Function::new(ctx.clone(), |id: f64| {
        host_or((), |h| h.stream_cancel(id as u64));
    })?;
    native.set("streamCancel", f)?;

    let f = Function::new(ctx.clone(), |id: f64| {
        host_or((), |h| h.stream_pull(id as u64));
    })?;
    native.set("streamPull", f)?;

    // Viewport, performance and platform APIs.
    let f = Function::new(ctx.clone(), || -> f64 {
        host_or(1024.0, |h| f64::from(h.viewport_size().0))
    })?;
    native.set("viewportWidth", f)?;

    let f = Function::new(ctx.clone(), || -> f64 {
        host_or(768.0, |h| f64::from(h.viewport_size().1))
    })?;
    native.set("viewportHeight", f)?;

    let f = Function::new(ctx.clone(), |x: f64, y: f64| -> i32 {
        host_or(-1, |h| {
            id_or_none_opt(h.element_from_point(x as f32, y as f32))
        })
    })?;
    native.set("elementFromPoint", f)?;

    let f = Function::new(ctx.clone(), || -> f64 {
        host_or(0.0, |h| f64::from(h.scroll_offset().0))
    })?;
    native.set("scrollX", f)?;

    let f = Function::new(ctx.clone(), || -> f64 {
        host_or(0.0, |h| f64::from(h.scroll_offset().1))
    })?;
    native.set("scrollY", f)?;

    let f = Function::new(ctx.clone(), |x: f64, y: f64| -> bool {
        host_or(false, |h| h.scroll_to(x as f32, y as f32))
    })?;
    native.set("scrollTo", f)?;

    let f = Function::new(ctx.clone(), |dx: f64, dy: f64| -> bool {
        host_or(false, |h| h.scroll_by(dx as f32, dy as f32))
    })?;
    native.set("scrollBy", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<f64> {
        host_or(Vec::new(), |h| {
            let (x, y) = h.element_scroll_offset(node_id(node));
            vec![f64::from(x), f64::from(y)]
        })
    })?;
    native.set("elementScrollOffset", f)?;

    let f = Function::new(ctx.clone(), |node: u32, x: f64, y: f64| -> bool {
        host_or(false, |h| {
            h.element_scroll_to(node_id(node), x as f32, y as f32)
        })
    })?;
    native.set("elementScrollTo", f)?;

    let f = Function::new(ctx.clone(), |node: u32, dx: f64, dy: f64| -> bool {
        host_or(false, |h| {
            h.element_scroll_by(node_id(node), dx as f32, dy as f32)
        })
    })?;
    native.set("elementScrollBy", f)?;

    let f = Function::new(
        ctx.clone(),
        |node: u32, block: String, inline: String| -> bool {
            host_or(false, |h| {
                h.element_scroll_into_view(node_id(node), &block, &inline)
            })
        },
    )?;
    native.set("elementScrollIntoView", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<f64> {
        host_or(Vec::new(), |h| {
            h.element_max_scroll(node_id(node))
                .map(|(x, y)| vec![f64::from(x), f64::from(y)])
                .unwrap_or_default()
        })
    })?;
    native.set("elementMaxScroll", f)?;

    let f = Function::new(ctx.clone(), || -> Vec<f64> {
        host_or(Vec::new(), |h| {
            let (w, h) = h.content_size();
            vec![f64::from(w), f64::from(h)]
        })
    })?;
    native.set("contentSize", f)?;

    let f = Function::new(ctx.clone(), || -> f64 {
        host_or(1.0, |h| f64::from(h.device_pixel_ratio()))
    })?;
    native.set("devicePixelRatio", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.prefers_dark())
    })?;
    native.set("prefersDark", f)?;

    let f = Function::new(ctx.clone(), || -> bool {
        host_or(false, |h| h.prefers_reduced_motion())
    })?;
    native.set("prefersReducedMotion", f)?;

    let f = Function::new(ctx.clone(), move || -> f64 {
        start.elapsed().as_secs_f64() * 1000.0
    })?;
    native.set("performanceNow", f)?;

    let f = Function::new(
        ctx.clone(),
        |input: String, base: Option<String>| -> Option<Vec<String>> {
            parse_url_parts(&input, base.as_deref())
        },
    )?;
    native.set("parseUrl", f)?;

    let f = Function::new(ctx.clone(), |tag: String, namespace: String| -> u32 {
        host_or(0, |h| h.create_element_ns(&tag, &namespace).0)
    })?;
    native.set("createElementNS", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.namespace_uri(node_id(node)))
    })?;
    native.set("namespaceURI", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.doctype_name(node_id(node)))
    })?;
    native.set("doctypeName", f)?;

    let f = Function::new(
        ctx.clone(),
        |base: String, specifier: String| -> Option<String> {
            let mapped: Option<String> =
                host_or(None, |h| h.resolve_import_specifier(&specifier, &base));
            mapped.or_else(|| resolve_module_specifier(&base, &specifier))
        },
    )?;
    native.set("resolveModule", f)?;

    let f = Function::new(ctx.clone(), || -> String {
        host_or(String::new(), |h| h.get_document_cookie())
    })?;
    native.set("getCookie", f)?;

    let f = Function::new(ctx.clone(), |value: String| -> bool {
        host_or(false, |h| h.set_document_cookie(&value))
    })?;
    native.set("setCookie", f)?;

    let f = Function::new(
        ctx.clone(),
        |node: u32, pseudo: String, property: String| -> Option<String> {
            let pseudo = pseudo.trim();
            let pseudo = if pseudo.is_empty() {
                None
            } else {
                Some(pseudo)
            };
            host_or(None, |h| {
                h.computed_style_value_with_pseudo(node_id(node), pseudo, &property)
            })
        },
    )?;
    native.set("computedStyle", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, len: u32| -> rquickjs::Result<ArrayBuffer<'js>> {
            let len = usize::try_from(len).unwrap_or(0).min(1_048_576);
            let mut bytes = vec![0u8; len];
            if len > 0 {
                let host_res = with_host(|h| h.fill_random_bytes(&mut bytes));
                let res = match host_res {
                    Some(Ok(())) => Ok(()),
                    Some(Err(_)) | None => fill_random_bytes_fallback(&mut bytes),
                };
                res.map_err(|error| RqError::new_from_js_message("crypto", "randomBytes", error))?;
            }
            ArrayBuffer::new(ctx, bytes)
        },
    )?;
    native.set("randomBytes", f)?;

    // Phase 1 DOM platform bridge: documents, fragments, templates, custom
    // elements, scoped selectors and CSSOM helpers.
    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(0, |h| i32::from(h.node_kind(node_id(node))))
    })?;
    native.set("nodeKind", f)?;

    let f = Function::new(ctx.clone(), || -> i32 {
        host_or(-1, |h| id_or_none_opt(h.create_fragment()))
    })?;
    native.set("createFragment", f)?;

    let f = Function::new(ctx.clone(), |owner: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.create_fragment_in(node_id(owner))))
    })?;
    native.set("createFragmentIn", f)?;

    let f = Function::new(ctx.clone(), || -> i32 {
        host_or(-1, |h| id_or_none_opt(h.create_document()))
    })?;
    native.set("createDocument", f)?;

    let f = Function::new(ctx.clone(), |html: String| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.parse_html_document(&html)))
    })?;
    native.set("parseHtmlDocument", f)?;

    let f = Function::new(ctx.clone(), |text: String, content_type: String| -> i32 {
        host_or(-1, |h| {
            id_or_none_opt(h.parse_xml_document(&text, &content_type))
        })
    })?;
    native.set("parseXmlDocument", f)?;

    let f = Function::new(ctx.clone(), |title: String| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.create_html_document(&title)))
    })?;
    native.set("createHtmlDocument", f)?;

    let f = Function::new(ctx.clone(), |owner: u32, tag: String| -> u32 {
        host_or(0, |h| h.create_element_in(node_id(owner), &tag).0)
    })?;
    native.set("createElementIn", f)?;

    let f = Function::new(
        ctx.clone(),
        |owner: u32, tag: String, namespace: String| -> u32 {
            host_or(0, |h| {
                h.create_element_ns_in(node_id(owner), &tag, &namespace).0
            })
        },
    )?;
    native.set("createElementNSIn", f)?;

    let f = Function::new(ctx.clone(), |owner: u32, text: String| -> u32 {
        host_or(0, |h| h.create_text_in(node_id(owner), &text).0)
    })?;
    native.set("createTextNodeIn", f)?;

    let f = Function::new(ctx.clone(), |owner: u32, text: String| -> i32 {
        host_or(-1, |h| {
            id_or_none_opt(h.create_comment_in(node_id(owner), &text))
        })
    })?;
    native.set("createCommentIn", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.template_content(node_id(node))))
    })?;
    native.set("templateContent", f)?;

    let f = Function::new(ctx.clone(), |host: u32, mode: String| -> i32 {
        host_or(-1, |h| {
            id_or_none_opt(h.attach_shadow(node_id(host), &mode))
        })
    })?;
    native.set("attachShadow", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.shadow_root(node_id(node))))
    })?;
    native.set("shadowRoot", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.shadow_root_of(node_id(node))))
    })?;
    native.set("shadowRootOf", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.shadow_host(node_id(node))))
    })?;
    native.set("shadowHost", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.shadow_root_mode(node_id(node)))
    })?;
    native.set("shadowRootMode", f)?;

    let f = Function::new(ctx.clone(), || -> Vec<u32> {
        host_or(Vec::new(), |h| ids(h.shadow_roots()))
    })?;
    native.set("shadowRoots", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.is_shadow_root(node_id(node)))
    })?;
    native.set("isShadowRoot", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Vec<u32> {
        host_or(Vec::new(), |h| ids(h.assigned_nodes(node_id(node))))
    })?;
    native.set("assignedNodes", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.assigned_slot(node_id(node))))
    })?;
    native.set("assignedSlot", f)?;

    let f = Function::new(ctx.clone(), |scope: u32, sheets: Vec<String>| -> bool {
        host_or(false, |h| {
            h.set_adopted_style_sheets(node_id(scope), sheets)
        })
    })?;
    native.set("setAdoptedStyleSheets", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.is_defined(node_id(node)))
    })?;
    native.set("isDefined", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.mark_defined(node_id(node)))
    })?;
    native.set("markDefined", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.owner_document(node_id(node))))
    })?;
    native.set("ownerDocument", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> bool {
        host_or(false, |h| h.is_connected_node(node_id(node)))
    })?;
    native.set("isConnected", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> i32 {
        host_or(-1, |h| id_or_none_opt(h.tree_root(node_id(node))))
    })?;
    native.set("treeRoot", f)?;

    let f = Function::new(ctx.clone(), |a: u32, b: u32| -> i32 {
        host_or(0, |h| h.compare_document_position(node_id(a), node_id(b)))
    })?;
    native.set("compareDocumentPosition", f)?;

    let f = Function::new(ctx.clone(), |node: u32, selector: String| -> bool {
        host_or(false, |h| h.matches_selector(node_id(node), &selector))
    })?;
    native.set("matchesSelector", f)?;

    let f = Function::new(ctx.clone(), |root: u32, selector: String| -> i32 {
        host_or(-1, |h| {
            id_or_none_opt(h.query_selector_in(node_id(root), &selector))
        })
    })?;
    native.set("querySelectorIn", f)?;

    let f = Function::new(ctx.clone(), |root: u32, selector: String| -> Vec<u32> {
        host_or(Vec::new(), |h| {
            ids(h.query_selector_all_in(node_id(root), &selector))
        })
    })?;
    native.set("querySelectorAllIn", f)?;

    let f = Function::new(ctx.clone(), |root: u32, id: String| -> i32 {
        host_or(-1, |h| {
            id_or_none_opt(h.get_element_by_id_in(node_id(root), &id))
        })
    })?;
    native.set("getElementByIdIn", f)?;

    let f = Function::new(ctx.clone(), |root: u32, tag: String| -> Vec<u32> {
        host_or(Vec::new(), |h| {
            ids(h.get_elements_by_tag_name_in(node_id(root), &tag))
        })
    })?;
    native.set("getElementsByTagNameIn", f)?;

    let f = Function::new(ctx.clone(), |root: u32, class: String| -> Vec<u32> {
        host_or(Vec::new(), |h| {
            ids(h.get_elements_by_class_name_in(node_id(root), &class))
        })
    })?;
    native.set("getElementsByClassNameIn", f)?;

    let f = Function::new(ctx.clone(), |node: u32| -> Option<String> {
        host_or(None, |h| h.outer_html(node_id(node)))
    })?;
    native.set("outerHtml", f)?;

    let f = Function::new(ctx.clone(), |property: String, value: String| -> bool {
        host_or(false, |h| h.css_supports(&property, &value))
    })?;
    native.set("cssSupports", f)?;

    let f = Function::new(ctx.clone(), || {
        host_or((), |h| h.bump_generation());
    })?;
    native.set("bumpGeneration", f)?;

    let f = Function::new(ctx.clone(), |node: u32, doc: u32| -> bool {
        host_or(false, |h| h.adopt_node(node_id(node), node_id(doc)))
    })?;
    native.set("adoptNode", f)?;

    let f = Function::new(ctx.clone(), |node: i32| -> bool {
        let target = if node < 0 {
            None
        } else {
            Some(node_id(node as u32))
        };
        host_or(false, |h| h.set_active_element(target))
    })?;
    native.set("setActiveElement", f)?;

    let dirty_flag = canvas_dirty;
    let f = Function::new(ctx.clone(), move || {
        dirty_flag.set(true);
    })?;
    native.set("markCanvasDirty", f)?;

    let timer_due = next_timer_due_ms;
    let f = Function::new(ctx.clone(), move |due_ms: Option<f64>| {
        timer_due.set(due_ms.and_then(|v| {
            if v.is_finite() && v >= 0.0 {
                Some(v as u64)
            } else {
                None
            }
        }));
    })?;
    native.set("setNextTimerDue", f)?;

    let f = Function::new(
        ctx.clone(),
        |node: u32, width: u32, height: u32, pixels_val: Value<'js>| -> bool {
            let Some(pixels) = value_to_bytes(&pixels_val) else {
                return false;
            };
            host_or(false, |h| {
                h.commit_canvas(node_id(node), width, height, pixels)
            })
        },
    )?;
    native.set("commitCanvas", f)?;

    let f = Function::new(
        ctx.clone(),
        |width: u32, height: u32, pixels_val: Value<'js>| -> Option<String> {
            let pixels = value_to_bytes(&pixels_val)?;
            let encoded = host_or(None, |h| h.encode_png(width, height, &pixels))?;
            Some(encode_base64(&encoded))
        },
    )?;
    native.set("encodePng", f)?;

    // Native Canvas 2D software rasterization kernels operating directly on
    // the canvas ArrayBuffer backing store. Each packs scalar arguments so it
    // stays within rquickjs's IntoJsFunc arity limit.
    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, buf: Value<'js>, ints: Vec<i32>, color: Vec<f64>| -> bool {
            if ints.len() < 7 || color.len() < 4 {
                return false;
            }
            let width = ints[0].max(0) as usize;
            let height = ints[1].max(0) as usize;
            let op = ints[6].clamp(0, 2) as u8;
            with_buffer_bytes_mut(&ctx, &buf, |pixels| {
                crate::canvas2d::fill_device_rect(
                    pixels,
                    width,
                    height,
                    ints[2],
                    ints[3],
                    ints[4],
                    ints[5],
                    color[0].clamp(0.0, 255.0) as u8,
                    color[1].clamp(0.0, 255.0) as u8,
                    color[2].clamp(0.0, 255.0) as u8,
                    color[3] as f32,
                    op,
                );
            })
        },
    )?;
    native.set("canvasFillRect", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         buf: Value<'js>,
         meta: Vec<i32>,
         coords: Vec<f64>,
         counts: Vec<u32>,
         color: Vec<f64>|
         -> bool {
            if meta.len() < 7 || color.len() < 4 {
                return false;
            }
            let width = meta[0].max(0) as usize;
            let height = meta[1].max(0) as usize;
            let clip_arr = [meta[2], meta[3], meta[4], meta[5]];
            let op = meta[6].clamp(0, 2) as u8;
            with_buffer_bytes_mut(&ctx, &buf, |pixels| {
                crate::canvas2d::fill_polygons_device(
                    pixels,
                    width,
                    height,
                    clip_arr,
                    &coords,
                    &counts,
                    color[0].clamp(0.0, 255.0) as u8,
                    color[1].clamp(0.0, 255.0) as u8,
                    color[2].clamp(0.0, 255.0) as u8,
                    color[3] as f32,
                    op,
                );
            })
        },
    )?;
    native.set("canvasFillPolygons", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         buf: Value<'js>,
         meta: Vec<i32>,
         segments: Vec<f64>,
         style: Vec<f64>|
         -> bool {
            if meta.len() < 7 || style.len() < 5 {
                return false;
            }
            let width = meta[0].max(0) as usize;
            let height = meta[1].max(0) as usize;
            let clip_arr = [meta[2], meta[3], meta[4], meta[5]];
            let op = meta[6].clamp(0, 2) as u8;
            with_buffer_bytes_mut(&ctx, &buf, |pixels| {
                crate::canvas2d::stroke_segments_device(
                    pixels,
                    width,
                    height,
                    clip_arr,
                    &segments,
                    style[0],
                    style[1].clamp(0.0, 255.0) as u8,
                    style[2].clamp(0.0, 255.0) as u8,
                    style[3].clamp(0.0, 255.0) as u8,
                    style[4] as f32,
                    op,
                );
            })
        },
    )?;
    native.set("canvasStrokeSegments", f)?;

    let f = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         dst_buf: Value<'js>,
         src_val: Value<'js>,
         ints: Vec<i32>,
         params: Vec<f64>,
         alpha: f64|
         -> bool {
            if ints.len() < 13 || params.len() < 14 {
                return false;
            }
            let Some(src_bytes) = value_to_bytes(&src_val) else {
                return false;
            };
            let dst_w = ints[0].max(0) as usize;
            let dst_h = ints[1].max(0) as usize;
            let src_w = ints[2].max(0) as usize;
            let src_h = ints[3].max(0) as usize;
            let clip_arr = [ints[4], ints[5], ints[6], ints[7]];
            let bounds_arr = [ints[8], ints[9], ints[10], ints[11]];
            let op = ints[12].clamp(0, 2) as u8;
            let inv_m = [
                params[8], params[9], params[10], params[11], params[12], params[13],
            ];
            with_buffer_bytes_mut(&ctx, &dst_buf, |dst| {
                crate::canvas2d::blit_image_device(
                    dst,
                    dst_w,
                    dst_h,
                    clip_arr,
                    &src_bytes,
                    src_w,
                    src_h,
                    params[0],
                    params[1],
                    params[2],
                    params[3],
                    params[4],
                    params[5],
                    params[6],
                    params[7],
                    bounds_arr,
                    inv_m,
                    alpha as f32,
                    op,
                );
            })
        },
    )?;
    native.set("canvasBlitImage", f)?;

    Ok(())
}

fn id_or_none_opt(id: Option<NodeId>) -> i32 {
    id_or_none(id)
}
