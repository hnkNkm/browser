//! Public runtime API: evaluation, host functions, microtasks, timers and
//! GC rooting for values held by the embedding host.

use crate::compiler::compile_program;
use crate::error::{JsError, VmError};
use crate::parser::parse_program;
use crate::value::Value;
use crate::vm::Vm;

/// A JavaScript runtime holding one global environment and heap.
///
/// [`Engine`] is a type alias for this type.
pub struct Runtime {
    vm: Vm,
}

/// Alias matching the name used by the browser's `JsEngine` abstraction.
pub type Engine = Runtime;

/// Result returned by a host module loader: a resolved module URL and its
/// source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModule {
    /// Canonical URL used as the module cache key and for `import.meta.url`.
    pub url: String,
    /// Module source text.
    pub source: String,
}

/// Snapshot of garbage-collector and event-loop statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeapStats {
    /// Number of currently allocated heap objects.
    pub live_objects: usize,
    /// Total number of allocations since the runtime was created.
    pub total_allocations: usize,
    /// Number of mark-and-sweep collections performed.
    pub gc_runs: usize,
    /// Number of objects pinned by the host root table.
    pub rooted_objects: usize,
    /// Number of queued microtasks.
    pub pending_microtasks: usize,
    /// Number of scheduled timers.
    pub pending_timers: usize,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// Creates a new runtime with all built-ins installed.
    pub fn new() -> Self {
        Self { vm: Vm::new() }
    }

    /// Parses, compiles and evaluates a classic script.
    ///
    /// The completion value of the script (the value of the last expression
    /// statement) is returned. Microtasks queued by the script are not drained
    /// automatically; call [`Runtime::drain_microtasks`].
    ///
    /// If the result is an object, its heap handle is automatically pinned in
    /// the host root table so it stays valid across later evaluations and GC
    /// runs. Use [`Runtime::release_value`] when done with it.
    pub fn eval(&mut self, source: &str, filename: &str) -> Result<Value, JsError> {
        let statements = parse_program(source, filename)?;
        let chunk = compile_program(&statements, filename);
        let value = self.vm.run_script(chunk)?;
        if let Value::Object(id) = &value
            && !self.vm.extra_roots.contains(id)
        {
            self.vm.extra_roots.push(*id);
        }
        Ok(value)
    }

    /// Installs the host module resolver used by static imports and dynamic
    /// `import()`.
    ///
    /// The callback receives `(specifier, importer_url)` and returns the
    /// resolved module URL plus source text.
    pub fn set_module_loader<F>(&mut self, loader: F)
    where
        F: FnMut(&str, &str) -> Result<LoadedModule, JsError> + 'static,
    {
        self.vm.module_loader = Some(Box::new(loader));
    }

    /// Parses, links and evaluates an ES module and returns its namespace
    /// object.
    pub fn eval_module(&mut self, source: &str, filename: &str) -> Result<Value, JsError> {
        let namespace = self
            .vm
            .eval_module_source(source, filename)
            .map_err(|error| vm_error_to_js(&self.vm, error))?;
        let value = Value::Object(namespace);
        if !self.vm.extra_roots.contains(&namespace) {
            self.vm.extra_roots.push(namespace);
        }
        Ok(value)
    }

    /// Installs a callback that receives lines printed by `console.log`/`print`.
    pub fn set_print(&mut self, callback: impl FnMut(&str) + 'static) {
        self.vm.print = Some(Box::new(callback));
    }

    /// Registers a host function as a global binding.
    pub fn register_function<F>(&mut self, name: &str, function: F)
    where
        F: Fn(&mut CallContext<'_>, &[Value]) -> Result<Value, JsError> + 'static,
    {
        let native = self.vm.alloc_native(
            name,
            move |vm, _this, args| {
                let mut context = CallContext { vm };
                function(&mut context, args).map_err(VmError::Fatal)
            },
            false,
        );
        self.vm.define_global(name, Value::Object(native), true);
    }

    /// Sets or creates a global binding from Rust.
    pub fn set_global(&mut self, name: &str, value: Value) {
        self.vm.set_global_binding(name, value);
    }

    /// Reads a global binding, if it exists and is initialised.
    pub fn get_global(&self, name: &str) -> Option<Value> {
        self.vm.get_global_binding(name)
    }

    /// Returns the global object (the top-level `this` value).
    pub fn global_object(&self) -> Value {
        Value::Object(self.vm.global_env)
    }

    /// Calls a JavaScript function value from Rust.
    pub fn call(&mut self, callee: &Value, this: &Value, args: &[Value]) -> Result<Value, JsError> {
        let result = self.vm.call_value(callee.clone(), this.clone(), args);
        result.map_err(|error| vm_error_to_js(&self.vm, error))
    }

    /// Converts a value to its JavaScript string representation.
    pub fn to_string(&mut self, value: &Value) -> Result<String, JsError> {
        let result = self.vm.coerce_string(value);
        result.map_err(|error| vm_error_to_js(&self.vm, error))
    }

    /// Reads a property from a value (host-side access).
    pub fn get_property(&mut self, target: &Value, key: &str) -> Result<Value, JsError> {
        let result = self.vm.get_prop_value(target, key);
        result.map_err(|error| vm_error_to_js(&self.vm, error))
    }

    /// Writes a property on a value (host-side access, sloppy-mode semantics).
    pub fn set_property(&mut self, target: &Value, key: &str, value: Value) -> Result<(), JsError> {
        let result = self.vm.set_prop_value(target, key, value, false);
        result.map_err(|error| vm_error_to_js(&self.vm, error))
    }

    /// Pins an object value in the host root table so GC keeps it alive.
    ///
    /// Returns `true` when the value was newly pinned.
    pub fn root_value(&mut self, value: &Value) -> bool {
        let Value::Object(id) = value else {
            return false;
        };
        if self.vm.extra_roots.contains(id) {
            return false;
        }
        self.vm.extra_roots.push(*id);
        true
    }

    /// Releases a previously pinned object value from the host root table.
    pub fn release_value(&mut self, value: &Value) -> bool {
        let Value::Object(id) = value else {
            return false;
        };
        let Some(index) = self.vm.extra_roots.iter().position(|root| root == id) else {
            return false;
        };
        self.vm.extra_roots.remove(index);
        true
    }

    /// Removes every host-pinned object from the root table.
    pub fn clear_roots(&mut self) {
        self.vm.extra_roots.clear();
    }

    /// Number of objects currently pinned by the host root table.
    pub fn rooted_count(&self) -> usize {
        self.vm.extra_roots.len()
    }

    /// Runs a full mark-and-sweep collection.
    pub fn collect_garbage(&mut self) {
        self.vm.collect_garbage();
    }

    /// Returns garbage-collector and event-loop statistics.
    pub fn heap_stats(&self) -> HeapStats {
        HeapStats {
            live_objects: self.vm.heap.live_count(),
            total_allocations: self.vm.heap.total_allocations,
            gc_runs: self.vm.heap.gc_runs,
            rooted_objects: self.vm.extra_roots.len(),
            pending_microtasks: self.vm.microtasks.len(),
            pending_timers: self.vm.timers.len(),
        }
    }

    /// Returns the reasons of promises that were rejected without a rejection
    /// handler attached.
    pub fn unhandled_rejections(&self) -> Vec<Value> {
        self.vm
            .unhandled_rejections
            .iter()
            .map(|(_, reason)| reason.clone())
            .collect()
    }

    /// Removes and returns all currently tracked unhandled rejections.
    ///
    /// Object reasons are pinned in the host root table so they remain valid
    /// after the tracking list is cleared.
    pub fn take_unhandled_rejections(&mut self) -> Vec<Value> {
        let items = std::mem::take(&mut self.vm.unhandled_rejections);
        let mut reasons = Vec::with_capacity(items.len());
        for (_, reason) in items {
            if let Value::Object(id) = &reason
                && !self.vm.extra_roots.contains(id)
            {
                self.vm.extra_roots.push(*id);
            }
            reasons.push(reason);
        }
        reasons
    }

    /// Clears the unhandled-rejection tracking list without pinning values.
    pub fn clear_unhandled_rejections(&mut self) {
        self.vm.unhandled_rejections.clear();
    }

    /// Drains the microtask queue (Promise reactions and `queueMicrotask`
    /// callbacks), returning the number of jobs executed.
    ///
    /// If a job throws, the error is returned and remaining jobs stay queued.
    pub fn drain_microtasks(&mut self) -> Result<usize, JsError> {
        let mut count = 0usize;
        loop {
            match self.vm.run_next_microtask() {
                Ok(true) => count += 1,
                Ok(false) => return Ok(count),
                Err(VmError::Thrown { value, stack }) => {
                    return Err(self.vm.thrown_to_error(value, stack));
                }
                Err(VmError::Fatal(error)) => return Err(error),
            }
        }
    }

    /// Schedules a timer callback from Rust.
    pub fn schedule_timer(
        &mut self,
        callback: Value,
        delay_ms: f64,
        args: Vec<Value>,
    ) -> Result<u64, JsError> {
        let result = self.vm.schedule_timer(callback, delay_ms, args);
        result.map_err(|error| vm_error_to_js(&self.vm, error))
    }

    /// Schedules a repeating interval callback from Rust.
    pub fn schedule_interval(
        &mut self,
        callback: Value,
        delay_ms: f64,
        args: Vec<Value>,
    ) -> Result<u64, JsError> {
        let result = self.vm.schedule_interval(callback, delay_ms, args);
        result.map_err(|error| vm_error_to_js(&self.vm, error))
    }

    /// Cancels a scheduled timer or interval by id.
    pub fn cancel_timer(&mut self, id: u64) -> bool {
        self.vm.cancel_timer(id)
    }

    /// Runs all timers whose due time has passed, draining microtasks after
    /// each callback. Returns the number of timer callbacks invoked.
    pub fn run_timers(&mut self) -> Result<usize, JsError> {
        let mut count = 0usize;
        loop {
            match self.vm.run_next_due_timer() {
                Ok(Some(_)) => {
                    count += 1;
                    self.drain_microtasks()?;
                }
                Ok(None) => return Ok(count),
                Err(VmError::Thrown { value, stack }) => {
                    return Err(self.vm.thrown_to_error(value, stack));
                }
                Err(VmError::Fatal(error)) => return Err(error),
            }
        }
    }

    /// Whether the runtime has pending microtasks or timers.
    pub fn has_pending_work(&self) -> bool {
        !self.vm.microtasks.is_empty() || self.vm.has_pending_timers()
    }

    /// Milliseconds until the earliest scheduled timer is due.
    pub fn next_timer_delay_ms(&self) -> Option<u64> {
        self.vm.next_timer_delay_ms()
    }
}

fn vm_error_to_js(vm: &Vm, error: VmError) -> JsError {
    match error {
        VmError::Thrown { value, stack } => vm.thrown_to_error(value, stack),
        VmError::Fatal(error) => error,
    }
}

/// Context passed to host functions registered with
/// [`Runtime::register_function`].
pub struct CallContext<'a> {
    pub(crate) vm: &'a mut Vm,
}

impl CallContext<'_> {
    /// Returns argument `index`, or `undefined` when it was not supplied.
    pub fn arg(&self, args: &[Value], index: usize) -> Value {
        Vm::arg(args, index)
    }

    /// Allocates a new plain object.
    pub fn new_object(&mut self) -> Value {
        self.vm.new_object()
    }

    /// Allocates a new array with the given elements.
    pub fn new_array(&mut self, elements: Vec<Value>) -> Value {
        self.vm.new_array(elements)
    }

    /// Converts a value to a JavaScript string.
    pub fn to_string(&mut self, value: &Value) -> Result<String, JsError> {
        let result = self.vm.coerce_string(value);
        result.map_err(|error| vm_error_to_js(self.vm, error))
    }

    /// Converts a value to a JavaScript number.
    pub fn to_number(&mut self, value: &Value) -> Result<f64, JsError> {
        let result = self.vm.coerce_number(value);
        result.map_err(|error| vm_error_to_js(self.vm, error))
    }

    /// Calls a JavaScript function value.
    pub fn call(&mut self, callee: &Value, this: &Value, args: &[Value]) -> Result<Value, JsError> {
        let result = self.vm.call_value(callee.clone(), this.clone(), args);
        result.map_err(|error| vm_error_to_js(self.vm, error))
    }

    /// Reads a property from a value.
    pub fn get_property(&mut self, target: &Value, key: &str) -> Result<Value, JsError> {
        let result = self.vm.get_prop_value(target, key);
        result.map_err(|error| vm_error_to_js(self.vm, error))
    }

    /// Writes a property on a value.
    pub fn set_property(&mut self, target: &Value, key: &str, value: Value) -> Result<(), JsError> {
        let result = self.vm.set_prop_value(target, key, value, false);
        result.map_err(|error| vm_error_to_js(self.vm, error))
    }

    /// Emits a line through the runtime's print callback.
    pub fn print(&mut self, text: &str) {
        self.vm.print_line(text);
    }
}
