//! `Promise`, `queueMicrotask` and timer built-ins.

use crate::error::VmError;
use crate::heap::{JsObject, ObjectData, PromiseResolverData};
use crate::value::{PropKey, Value};
use crate::vm::Vm;

use super::{arg, define_method, require_callback};

fn make_resolver(vm: &mut Vm, promise: crate::value::ObjId, reject: bool) -> Value {
    let id = vm.heap.alloc(JsObject {
        proto: Some(vm.function_proto),
        props: Vec::new(),
        data: ObjectData::PromiseResolver(PromiseResolverData { promise, reject }),
    });
    if let Some(object) = vm.heap.get_mut(id) {
        let name = if reject { "reject" } else { "resolve" };
        object.define_data_str("name", Value::string(name), false, false, true);
        object.define_data_str("length", Value::Number(1.0), false, false, true);
    }
    Value::Object(id)
}

fn require_promise(vm: &mut Vm, this: &Value) -> Result<crate::value::ObjId, VmError> {
    let Some(id) = this.as_object() else {
        return Err(vm.type_error("Promise method called on a non-Promise"));
    };
    match vm.heap.get(id) {
        Some(object) if matches!(object.data, ObjectData::Promise(_)) => Ok(id),
        _ => Err(vm.type_error("Promise method called on a non-Promise")),
    }
}

pub(super) fn install(vm: &mut Vm) {
    let proto = vm.promise_proto;
    define_method(vm, proto, "then", |vm, this, args| {
        let id = require_promise(vm, &this)?;
        let on_fulfilled = callable_or_none(vm, arg(args, 0));
        let on_rejected = callable_or_none(vm, arg(args, 1));
        let derived = vm.promise_then(id, on_fulfilled, on_rejected, None)?;
        Ok(Value::Object(derived))
    });
    define_method(vm, proto, "catch", |vm, this, args| {
        let id = require_promise(vm, &this)?;
        let on_rejected = callable_or_none(vm, arg(args, 0));
        let derived = vm.promise_then(id, None, on_rejected, None)?;
        Ok(Value::Object(derived))
    });
    define_method(vm, proto, "finally", |vm, this, args| {
        let id = require_promise(vm, &this)?;
        let callback = callable_or_none(vm, arg(args, 0));
        let derived = vm.promise_then(id, None, None, callback)?;
        Ok(Value::Object(derived))
    });

    let constructor = vm.alloc_native(
        "Promise",
        |vm, _this, args| {
            let executor = arg(args, 0);
            require_callback(
                vm,
                &executor,
                "Promise constructor requires an executor function",
            )?;
            let promise = vm.new_promise();
            let resolve = make_resolver(vm, promise, false);
            let reject = make_resolver(vm, promise, true);
            match vm.call_value(executor, Value::Undefined, &[resolve, reject]) {
                Ok(_) => {}
                Err(VmError::Thrown { value, .. }) => vm.reject_promise(promise, value),
                Err(error @ VmError::Fatal(_)) => return Err(error),
            }
            Ok(Value::Object(promise))
        },
        true,
    );
    let resolve_fn = vm.alloc_native(
        "resolve",
        |vm, _this, args| {
            let value = arg(args, 0);
            if vm.is_promise(&value).is_some() {
                return Ok(value);
            }
            let promise = vm.new_promise();
            vm.resolve_promise(promise, value);
            Ok(Value::Object(promise))
        },
        false,
    );
    let reject_fn = vm.alloc_native(
        "reject",
        |vm, _this, args| {
            let promise = vm.new_promise();
            vm.reject_promise(promise, arg(args, 0));
            Ok(Value::Object(promise))
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("resolve"),
            Value::Object(resolve_fn),
            true,
            false,
            true,
        );
        object.define_data(
            PropKey::string("reject"),
            Value::Object(reject_fn),
            true,
            false,
            true,
        );
    }
    install_combinators(vm, constructor);
    vm.define_global("Promise", Value::Object(constructor), true);
    vm.define_global_method("queueMicrotask", |vm, _this, args| {
        let callback = arg(args, 0);
        vm.queue_microtask(callback, Vec::new())?;
        Ok(Value::Undefined)
    });
    vm.define_global_method("setTimeout", |vm, _this, args| {
        let callback = arg(args, 0);
        let delay = vm.coerce_number(&arg(args, 1))?;
        let extra = if args.len() > 2 {
            args[2..].to_vec()
        } else {
            Vec::new()
        };
        let id = vm.schedule_timer(callback, delay, extra)?;
        Ok(Value::Number(id as f64))
    });
    vm.define_global_method("clearTimeout", |vm, _this, args| {
        let id = vm.coerce_number(&arg(args, 0))?;
        if id.is_finite() && id >= 0.0 {
            vm.cancel_timer(id as u64);
        }
        Ok(Value::Undefined)
    });
    vm.define_global_method("setInterval", |vm, _this, args| {
        let callback = arg(args, 0);
        let delay = vm.coerce_number(&arg(args, 1))?;
        let extra = if args.len() > 2 {
            args[2..].to_vec()
        } else {
            Vec::new()
        };
        let id = vm.schedule_interval(callback, delay, extra)?;
        Ok(Value::Number(id as f64))
    });
    vm.define_global_method("clearInterval", |vm, _this, args| {
        let id = vm.coerce_number(&arg(args, 0))?;
        if id.is_finite() && id >= 0.0 {
            vm.cancel_timer(id as u64);
        }
        Ok(Value::Undefined)
    });
}

fn callable_or_none(vm: &mut Vm, value: Value) -> Option<Value> {
    if vm.is_callable(&value) {
        Some(value)
    } else {
        None
    }
}

// -------------------------------------------------------------------------
// Promise combinators
// -------------------------------------------------------------------------

use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CombineMode {
    All,
    AllSettled,
    Race,
    Any,
}

struct CombineState {
    mode: CombineMode,
    remaining: usize,
    results: Vec<Option<Value>>,
    settled: bool,
    promise: crate::value::ObjId,
}

enum CombineAction {
    None,
    Resolve(Value),
    ResolveArray(Vec<Value>),
    Reject(Value),
    RejectAggregate(Vec<Value>),
}

struct RaceState {
    settled: bool,
    promise: crate::value::ObjId,
}

fn aggregate_error(vm: &mut Vm, errors: Vec<Value>) -> Result<Value, VmError> {
    let error = vm.make_error("AggregateError", "All promises were rejected");
    if let Some(id) = error.as_object() {
        let array = vm.new_array(errors);
        vm.set_prop_obj(id, &PropKey::string("errors"), array, false)?;
    }
    Ok(error)
}

fn settled_entry(vm: &mut Vm, fulfilled: bool, argument: &Value) -> Result<Value, VmError> {
    let entry = vm.new_object();
    if let Some(id) = entry.as_object() {
        if fulfilled {
            vm.set_prop_obj(
                id,
                &PropKey::string("status"),
                Value::string("fulfilled"),
                false,
            )?;
            vm.set_prop_obj(id, &PropKey::string("value"), argument.clone(), false)?;
        } else {
            vm.set_prop_obj(
                id,
                &PropKey::string("status"),
                Value::string("rejected"),
                false,
            )?;
            vm.set_prop_obj(id, &PropKey::string("reason"), argument.clone(), false)?;
        }
    }
    Ok(entry)
}

fn make_combine_handler(
    vm: &mut Vm,
    state: Rc<RefCell<CombineState>>,
    index: usize,
    fulfilled: bool,
) -> Value {
    let name = if fulfilled {
        "combineFulfill"
    } else {
        "combineReject"
    };
    let native = vm.alloc_native(
        name,
        move |vm, _this, args| {
            let argument = arg(args, 0);
            let all_settled_entry = if state
                .try_borrow()
                .map(|state| state.mode == CombineMode::AllSettled && !state.settled)
                .unwrap_or(false)
            {
                Some(settled_entry(vm, fulfilled, &argument)?)
            } else {
                None
            };
            let action = {
                let Ok(mut state) = state.try_borrow_mut() else {
                    return Ok(Value::Undefined);
                };
                if state.settled {
                    CombineAction::None
                } else {
                    match state.mode {
                        CombineMode::All => {
                            if fulfilled {
                                state.results[index] = Some(argument);
                                state.remaining = state.remaining.saturating_sub(1);
                                if state.remaining == 0 {
                                    state.settled = true;
                                    let values = state
                                        .results
                                        .iter()
                                        .map(|value| value.clone().unwrap_or(Value::Undefined))
                                        .collect();
                                    CombineAction::ResolveArray(values)
                                } else {
                                    CombineAction::None
                                }
                            } else {
                                state.settled = true;
                                CombineAction::Reject(argument)
                            }
                        }
                        CombineMode::AllSettled => {
                            state.results[index] = all_settled_entry;
                            state.remaining = state.remaining.saturating_sub(1);
                            if state.remaining == 0 {
                                state.settled = true;
                                let values = state
                                    .results
                                    .iter()
                                    .map(|value| value.clone().unwrap_or(Value::Undefined))
                                    .collect();
                                CombineAction::ResolveArray(values)
                            } else {
                                CombineAction::None
                            }
                        }
                        CombineMode::Any => {
                            if fulfilled {
                                state.settled = true;
                                CombineAction::Resolve(argument)
                            } else {
                                state.results[index] = Some(argument);
                                state.remaining = state.remaining.saturating_sub(1);
                                if state.remaining == 0 {
                                    state.settled = true;
                                    let errors = state
                                        .results
                                        .iter()
                                        .map(|value| value.clone().unwrap_or(Value::Undefined))
                                        .collect();
                                    CombineAction::RejectAggregate(errors)
                                } else {
                                    CombineAction::None
                                }
                            }
                        }
                        CombineMode::Race => CombineAction::None,
                    }
                }
            };
            let promise = match state.try_borrow() {
                Ok(state) => state.promise,
                Err(_) => return Ok(Value::Undefined),
            };
            match action {
                CombineAction::None => {}
                CombineAction::Resolve(value) => vm.resolve_promise(promise, value),
                CombineAction::ResolveArray(values) => {
                    let array = vm.new_array(values);
                    vm.resolve_promise(promise, array);
                }
                CombineAction::Reject(value) => vm.reject_promise(promise, value),
                CombineAction::RejectAggregate(errors) => {
                    let error = aggregate_error(vm, errors)?;
                    vm.reject_promise(promise, error);
                }
            }
            Ok(Value::Undefined)
        },
        false,
    );
    Value::Object(native)
}

fn make_race_handler(vm: &mut Vm, state: Rc<RefCell<RaceState>>, fulfilled: bool) -> Value {
    let name = if fulfilled {
        "raceFulfill"
    } else {
        "raceReject"
    };
    let native = vm.alloc_native(
        name,
        move |vm, _this, args| {
            let argument = arg(args, 0);
            let promise = {
                let Ok(mut state) = state.try_borrow_mut() else {
                    return Ok(Value::Undefined);
                };
                if state.settled {
                    None
                } else {
                    state.settled = true;
                    Some(state.promise)
                }
            };
            if let Some(promise) = promise {
                if fulfilled {
                    vm.resolve_promise(promise, argument);
                } else {
                    vm.reject_promise(promise, argument);
                }
            }
            Ok(Value::Undefined)
        },
        false,
    );
    Value::Object(native)
}

fn combine(vm: &mut Vm, iterable: Value, mode: CombineMode) -> Result<Value, VmError> {
    let items = match vm.collect_iterable(&iterable) {
        Ok(items) => items,
        Err(VmError::Thrown { value, .. }) => {
            let promise = vm.new_promise();
            vm.reject_promise(promise, value);
            return Ok(Value::Object(promise));
        }
        Err(error @ VmError::Fatal(_)) => return Err(error),
    };
    let promise = vm.new_promise();
    if items.is_empty() {
        match mode {
            CombineMode::All | CombineMode::AllSettled => {
                let array = vm.new_array(Vec::new());
                vm.resolve_promise(promise, array);
            }
            CombineMode::Any => {
                let error = aggregate_error(vm, Vec::new())?;
                vm.reject_promise(promise, error);
            }
            CombineMode::Race => {}
        }
        return Ok(Value::Object(promise));
    }
    if mode == CombineMode::Race {
        let state = Rc::new(RefCell::new(RaceState {
            settled: false,
            promise,
        }));
        for item in items {
            let inner = vm.promise_resolve_value(item)?;
            let on_fulfilled = make_race_handler(vm, Rc::clone(&state), true);
            let on_rejected = make_race_handler(vm, Rc::clone(&state), false);
            vm.promise_then(inner, Some(on_fulfilled), Some(on_rejected), None)?;
        }
        return Ok(Value::Object(promise));
    }
    let count = items.len();
    let state = Rc::new(RefCell::new(CombineState {
        mode,
        remaining: count,
        results: vec![None; count],
        settled: false,
        promise,
    }));
    for (index, item) in items.into_iter().enumerate() {
        let inner = vm.promise_resolve_value(item)?;
        let on_fulfilled = make_combine_handler(vm, Rc::clone(&state), index, true);
        let on_rejected = make_combine_handler(vm, Rc::clone(&state), index, false);
        vm.promise_then(inner, Some(on_fulfilled), Some(on_rejected), None)?;
    }
    Ok(Value::Object(promise))
}

pub(super) fn install_combinators(vm: &mut Vm, constructor: crate::value::ObjId) {
    let all = vm.alloc_native(
        "all",
        |vm, _this, args| combine(vm, arg(args, 0), CombineMode::All),
        false,
    );
    let all_settled = vm.alloc_native(
        "allSettled",
        |vm, _this, args| combine(vm, arg(args, 0), CombineMode::AllSettled),
        false,
    );
    let race = vm.alloc_native(
        "race",
        |vm, _this, args| combine(vm, arg(args, 0), CombineMode::Race),
        false,
    );
    let any = vm.alloc_native(
        "any",
        |vm, _this, args| combine(vm, arg(args, 0), CombineMode::Any),
        false,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        for (name, value) in [
            ("all", all),
            ("allSettled", all_settled),
            ("race", race),
            ("any", any),
        ] {
            object.define_data(
                PropKey::string(name),
                Value::Object(value),
                true,
                false,
                true,
            );
        }
    }
}
