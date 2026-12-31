//! Built-in objects and functions installed into the global environment.

mod bigint;
mod binary;
mod collections;
mod date_regexp;
mod generator;
mod promise;
mod proxy;
mod weak;

use std::rc::Rc;

use crate::error::VmError;
use crate::heap::{
    BoundData, IteratorKind, IteratorSource, JsObject, ObjectData, PropValue, Property,
};
use crate::regex::RegexMatch;
use crate::value::{ObjId, PropKey, Value, number_to_string, parse_array_index};
use crate::vm::{
    PropertyDescriptor, SYMBOL_ASYNC_ITERATOR, SYMBOL_HAS_INSTANCE, SYMBOL_ITERATOR,
    SYMBOL_TO_PRIMITIVE, SYMBOL_TO_STRING_TAG, Vm,
};

pub(crate) use date_regexp::date_to_iso_string;

/// Installs all built-ins on a freshly constructed VM.
pub(crate) fn install(vm: &mut Vm) {
    install_object_prototype(vm);
    install_function_prototype(vm);
    install_array_prototype(vm);
    install_string_prototype(vm);
    install_number_prototype(vm);
    install_boolean_prototype(vm);
    install_symbol_prototype(vm);
    install_error_prototype(vm);
    collections::install(vm);
    date_regexp::install(vm);
    generator::install(vm);
    promise::install(vm);
    binary::install(vm);
    bigint::install(vm);
    proxy::install(vm);
    weak::install(vm);
    install_constructors(vm);
    install_math(vm);
    install_json(vm);
    install_console(vm);
    install_globals(vm);
}

pub(super) fn arg(args: &[Value], index: usize) -> Value {
    Vm::arg(args, index)
}

pub(super) fn define_method(
    vm: &mut Vm,
    target: ObjId,
    name: &str,
    func: impl Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError> + 'static,
) {
    vm.define_method(target, name, func);
}

pub(super) fn define_symbol_method(
    vm: &mut Vm,
    target: ObjId,
    symbol: u32,
    name: &str,
    func: impl Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError> + 'static,
) {
    vm.define_symbol_method(target, symbol, name, func);
}

pub(super) fn same_value_zero(a: &Value, b: &Value) -> bool {
    crate::value::strict_eq(a, b)
        || matches!((a, b), (Value::Number(x), Value::Number(y)) if x.is_nan() && y.is_nan())
}

pub(super) fn require_callback(vm: &mut Vm, value: &Value, message: &str) -> Result<(), VmError> {
    if vm.is_callable(value) {
        Ok(())
    } else {
        Err(vm.type_error(message))
    }
}

pub(super) fn require_array(vm: &mut Vm, this: &Value) -> Result<ObjId, VmError> {
    let id = this.as_object();
    let is_array = id
        .map(|id| matches!(vm.heap.get(id), Some(o) if matches!(o.data, ObjectData::Array(_))))
        .unwrap_or(false);
    match id {
        Some(id) if is_array => Ok(id),
        _ => Err(vm.type_error("Array.prototype method called on a non-array")),
    }
}

pub(super) fn array_elements(vm: &Vm, id: ObjId) -> Vec<Value> {
    match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Array(elements) => elements.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

pub(super) fn array_join(vm: &mut Vm, id: ObjId, separator: &str) -> Result<String, VmError> {
    let elements = array_elements(vm, id);
    let mut parts = Vec::with_capacity(elements.len());
    for element in elements {
        if element.is_nullish() {
            parts.push(String::new());
        } else {
            parts.push(vm.coerce_string(&element)?);
        }
    }
    Ok(parts.join(separator))
}

pub(super) fn require_string(vm: &mut Vm, this: &Value) -> Result<String, VmError> {
    if this.is_nullish() {
        return Err(vm.type_error("String.prototype method called on null or undefined"));
    }
    vm.coerce_string(this)
}

pub(super) fn to_integer(vm: &mut Vm, value: &Value) -> Result<i64, VmError> {
    let number = vm.coerce_number(value)?;
    if number.is_nan() {
        return Ok(0);
    }
    if number >= i64::MAX as f64 {
        return Ok(i64::MAX);
    }
    if number <= i64::MIN as f64 {
        return Ok(i64::MIN);
    }
    Ok(number.trunc() as i64)
}

fn to_length(vm: &mut Vm, value: &Value) -> Result<usize, VmError> {
    let number = vm.coerce_number(value)?;
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number >= 10_000_000.0 {
        return Ok(10_000_000);
    }
    Ok(number.trunc() as usize)
}

// -------------------------------------------------------------------------
// Object.prototype
// -------------------------------------------------------------------------

fn install_object_prototype(vm: &mut Vm) {
    let proto = vm.object_proto;
    define_method(vm, proto, "toString", |vm, this, _args| {
        if let Some(id) = this.as_object() {
            let tag = vm.get_prop_obj(id, &PropKey::Sym(SYMBOL_TO_STRING_TAG));
            if let Ok(Value::String(tag)) = tag {
                return Ok(Value::string(format!("[object {tag}]")));
            }
        }
        let text = match &this {
            Value::Undefined => "[object Undefined]",
            Value::Null => "[object Null]",
            Value::Bool(_) => "[object Boolean]",
            Value::Number(_) => "[object Number]",
            Value::String(_) => "[object String]",
            Value::Symbol(_) => "[object Symbol]",
            Value::BigInt(_) => "[object BigInt]",
            Value::Object(id) => match vm.heap.get(*id) {
                Some(object) => match &object.data {
                    ObjectData::Array(_) => "[object Array]",
                    ObjectData::Function(_)
                    | ObjectData::Native(_)
                    | ObjectData::Bound(_)
                    | ObjectData::PromiseResolver(_) => "[object Function]",
                    ObjectData::Promise(_) => "[object Promise]",
                    ObjectData::Map(_) => "[object Map]",
                    ObjectData::Set(_) => "[object Set]",
                    ObjectData::WeakMap(_) => "[object WeakMap]",
                    ObjectData::WeakSet(_) => "[object WeakSet]",
                    ObjectData::RegExp(_) => "[object RegExp]",
                    ObjectData::Date(_) => "[object Date]",
                    ObjectData::ArrayBuffer(_) => "[object ArrayBuffer]",
                    ObjectData::TypedArray(data) => {
                        return Ok(Value::string(format!("[object {}]", data.kind.name())));
                    }
                    ObjectData::DataView(_) => "[object DataView]",
                    ObjectData::Generator(_) => "[object Generator]",
                    _ => "[object Object]",
                },
                None => "[object Object]",
            },
        };
        Ok(Value::string(text))
    });
    define_method(vm, proto, "valueOf", |_vm, this, _args| Ok(this));
    define_method(vm, proto, "hasOwnProperty", |vm, this, args| {
        let key = vm.coerce_property_key(&arg(args, 0))?;
        let has = match &this {
            Value::Object(id) => vm.get_own_descriptor(*id, &key).is_some(),
            Value::String(text) => {
                let name = key.as_str().unwrap_or("");
                name == "length"
                    || parse_array_index(name).is_some_and(|index| index < text.chars().count())
            }
            _ => false,
        };
        Ok(Value::Bool(has))
    });
    define_method(vm, proto, "propertyIsEnumerable", |vm, this, args| {
        let key = vm.coerce_property_key(&arg(args, 0))?;
        let enumerable = match &this {
            Value::Object(id) => vm
                .get_own_descriptor(*id, &key)
                .map(|prop| prop.enumerable)
                .unwrap_or(false),
            Value::String(text) => {
                let name = key.as_str().unwrap_or("");
                parse_array_index(name).is_some_and(|index| index < text.chars().count())
            }
            _ => false,
        };
        Ok(Value::Bool(enumerable))
    });
    define_method(vm, proto, "isPrototypeOf", |vm, this, args| {
        let Some(this_id) = this.as_object() else {
            return Ok(Value::Bool(false));
        };
        let Some(mut target) = arg(args, 0).as_object() else {
            return Ok(Value::Bool(false));
        };
        let mut depth = 0usize;
        loop {
            depth += 1;
            if depth > 256 {
                return Ok(Value::Bool(false));
            }
            let Some(proto_id) = vm.heap.get(target).and_then(|object| object.proto) else {
                return Ok(Value::Bool(false));
            };
            if proto_id == this_id {
                return Ok(Value::Bool(true));
            }
            target = proto_id;
        }
    });
}

// -------------------------------------------------------------------------
// Function.prototype
// -------------------------------------------------------------------------

fn install_function_prototype(vm: &mut Vm) {
    let proto = vm.function_proto;
    define_method(vm, proto, "call", |vm, this, args| {
        if !vm.is_callable(&this) {
            return Err(vm.type_error("Function.prototype.call called on a non-function"));
        }
        let this_arg = arg(args, 0);
        let call_args: Vec<Value> = args.iter().skip(1).cloned().collect();
        vm.call_value(this, this_arg, &call_args)
    });
    define_method(vm, proto, "apply", |vm, this, args| {
        if !vm.is_callable(&this) {
            return Err(vm.type_error("Function.prototype.apply called on a non-function"));
        }
        let this_arg = arg(args, 0);
        let list_arg = arg(args, 1);
        let call_args = if list_arg.is_nullish() {
            Vec::new()
        } else {
            let Some(id) = list_arg.as_object() else {
                return Err(
                    vm.type_error("Function.prototype.apply expects an array-like second argument")
                );
            };
            match vm.heap.get(id) {
                Some(object) => match &object.data {
                    ObjectData::Array(elements) => elements.clone(),
                    _ => {
                        return Err(vm.type_error(
                            "Function.prototype.apply expects an array-like second argument",
                        ));
                    }
                },
                None => {
                    return Err(vm.type_error(
                        "Function.prototype.apply expects an array-like second argument",
                    ));
                }
            }
        };
        vm.call_value(this, this_arg, &call_args)
    });
    define_method(vm, proto, "bind", |vm, this, args| {
        if !vm.is_callable(&this) {
            return Err(vm.type_error("Function.prototype.bind called on a non-function"));
        }
        let this_arg = arg(args, 0);
        let bound_args = if args.len() > 1 {
            args[1..].to_vec()
        } else {
            Vec::new()
        };
        let target_name = vm.get_prop_value(&this, "name")?;
        let target_name = if target_name.is_undefined() {
            String::new()
        } else {
            vm.coerce_string(&target_name)?
        };
        let bound_name = format!("bound {target_name}");
        let target_length = vm.get_prop_value(&this, "length")?;
        let target_length = if target_length.is_undefined() {
            0.0
        } else {
            vm.coerce_number(&target_length)?
        };
        let length = if target_length.is_nan() {
            0.0
        } else {
            (target_length - bound_args.len() as f64).max(0.0)
        };
        let id = vm.heap.alloc(JsObject {
            proto: Some(vm.function_proto),
            props: Vec::new(),
            data: ObjectData::Bound(BoundData {
                target: this,
                this_arg,
                bound_args,
                name: Rc::from(bound_name.as_str()),
            }),
        });
        if let Some(object) = vm.heap.get_mut(id) {
            object.define_data_str("name", Value::string(bound_name), false, false, true);
            object.define_data_str("length", Value::Number(length), false, false, true);
        }
        Ok(Value::Object(id))
    });
    define_method(vm, proto, "toString", |_vm, _this, _args| {
        Ok(Value::string("function () { [native code] }"))
    });
}

// -------------------------------------------------------------------------
// Array.prototype
// -------------------------------------------------------------------------

fn install_array_prototype(vm: &mut Vm) {
    let proto = vm.array_proto;
    define_method(vm, proto, "push", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let mut length = 0usize;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Array(elements) = &mut object.data
        {
            elements.extend(args.iter().cloned());
            length = elements.len();
        }
        Ok(Value::Number(length as f64))
    });
    define_method(vm, proto, "pop", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        let popped = match vm.heap.get_mut(id) {
            Some(object) => match &mut object.data {
                ObjectData::Array(elements) => elements.pop(),
                _ => None,
            },
            None => None,
        };
        Ok(popped.unwrap_or(Value::Undefined))
    });
    define_method(vm, proto, "shift", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        let removed = match vm.heap.get_mut(id) {
            Some(object) => match &mut object.data {
                ObjectData::Array(elements) => {
                    if elements.is_empty() {
                        None
                    } else {
                        Some(elements.remove(0))
                    }
                }
                _ => None,
            },
            None => None,
        };
        Ok(removed.unwrap_or(Value::Undefined))
    });
    define_method(vm, proto, "unshift", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let mut length = 0usize;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Array(elements) = &mut object.data
        {
            let mut combined = args.to_vec();
            combined.append(elements);
            *elements = combined;
            length = elements.len();
        }
        Ok(Value::Number(length as f64))
    });
    define_method(vm, proto, "join", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let separator_arg = arg(args, 0);
        let separator = if separator_arg.is_undefined() {
            ",".to_string()
        } else {
            vm.coerce_string(&separator_arg)?
        };
        let text = array_join(vm, id, &separator)?;
        Ok(Value::string(text))
    });
    define_method(vm, proto, "toString", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        let text = array_join(vm, id, ",")?;
        Ok(Value::string(text))
    });
    define_method(vm, proto, "slice", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let elements = array_elements(vm, id);
        let len = elements.len() as i64;
        let start_arg = arg(args, 0);
        let start = if start_arg.is_undefined() {
            0
        } else {
            to_integer(vm, &start_arg)?
        };
        let end_arg = arg(args, 1);
        let end = if end_arg.is_undefined() {
            len
        } else {
            to_integer(vm, &end_arg)?
        };
        let from = if start < 0 {
            (len + start).max(0)
        } else {
            start.min(len)
        };
        let to = if end < 0 {
            (len + end).max(0)
        } else {
            end.min(len)
        };
        let slice = if from < to {
            elements[from as usize..to as usize].to_vec()
        } else {
            Vec::new()
        };
        Ok(vm.new_array(slice))
    });
    define_method(vm, proto, "indexOf", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let elements = array_elements(vm, id);
        let needle = arg(args, 0);
        let from_arg = arg(args, 1);
        let start = if from_arg.is_undefined() {
            0
        } else {
            to_integer(vm, &from_arg)?.max(0) as usize
        };
        for (index, element) in elements.iter().enumerate().skip(start) {
            if crate::value::strict_eq(element, &needle) {
                return Ok(Value::Number(index as f64));
            }
        }
        Ok(Value::Number(-1.0))
    });
    define_method(vm, proto, "includes", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let elements = array_elements(vm, id);
        let needle = arg(args, 0);
        let found = elements
            .iter()
            .any(|element| same_value_zero(element, &needle));
        Ok(Value::Bool(found))
    });
    define_method(vm, proto, "concat", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let mut result = array_elements(vm, id);
        for item in args {
            let is_array = item
                .as_object()
                .map(|id| matches!(vm.heap.get(id), Some(o) if matches!(o.data, ObjectData::Array(_))))
                .unwrap_or(false);
            if is_array {
                if let Some(item_id) = item.as_object() {
                    result.extend(array_elements(vm, item_id));
                }
            } else {
                result.push(item.clone());
            }
        }
        Ok(vm.new_array(result))
    });
    define_method(vm, proto, "sort", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let mut elements = array_elements(vm, id);
        let comparator = arg(args, 0);
        let has_comparator = !comparator.is_undefined();
        if has_comparator {
            require_callback(
                vm,
                &comparator,
                "Array.prototype.sort comparator is not a function",
            )?;
        }
        for index in 1..elements.len() {
            let mut current = index;
            while current > 0 {
                let comparison = if has_comparator {
                    let left = elements[current - 1].clone();
                    let right = elements[current].clone();
                    let result =
                        vm.call_value(comparator.clone(), Value::Undefined, &[left, right])?;
                    vm.coerce_number(&result)?
                } else {
                    let left = vm.coerce_string(&elements[current - 1])?;
                    let right = vm.coerce_string(&elements[current])?;
                    if left > right {
                        1.0
                    } else if left < right {
                        -1.0
                    } else {
                        0.0
                    }
                };
                if comparison > 0.0 {
                    elements.swap(current - 1, current);
                    current -= 1;
                } else {
                    break;
                }
            }
        }
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Array(slot) = &mut object.data
        {
            *slot = elements;
        }
        Ok(this)
    });
    define_method(vm, proto, "reverse", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Array(elements) = &mut object.data
        {
            elements.reverse();
        }
        Ok(this)
    });
    define_method(vm, proto, "map", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.map callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        let mut result = Vec::with_capacity(elements.len());
        for (index, element) in elements.into_iter().enumerate() {
            let mapped = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element, Value::Number(index as f64), this.clone()],
            )?;
            result.push(mapped);
        }
        Ok(vm.new_array(result))
    });
    define_method(vm, proto, "filter", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.filter callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        let mut result = Vec::new();
        for (index, element) in elements.into_iter().enumerate() {
            let keep = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element.clone(), Value::Number(index as f64), this.clone()],
            )?;
            if keep.truthy() {
                result.push(element);
            }
        }
        Ok(vm.new_array(result))
    });
    define_method(vm, proto, "forEach", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.forEach callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        for (index, element) in elements.into_iter().enumerate() {
            vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element, Value::Number(index as f64), this.clone()],
            )?;
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "reduce", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.reduce callback is not a function",
        )?;
        let elements = array_elements(vm, id);
        let (mut accumulator, start) = if args.len() >= 2 {
            (args[1].clone(), 0)
        } else {
            let Some(first) = elements.first().cloned() else {
                return Err(vm.type_error("Reduce of empty array with no initial value"));
            };
            (first, 1)
        };
        for (index, element) in elements.into_iter().enumerate().skip(start) {
            accumulator = vm.call_value(
                callback.clone(),
                Value::Undefined,
                &[
                    accumulator,
                    element,
                    Value::Number(index as f64),
                    this.clone(),
                ],
            )?;
        }
        Ok(accumulator)
    });
    define_method(vm, proto, "find", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.find callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        for (index, element) in elements.into_iter().enumerate() {
            let matched = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element.clone(), Value::Number(index as f64), this.clone()],
            )?;
            if matched.truthy() {
                return Ok(element);
            }
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "some", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.some callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        for (index, element) in elements.into_iter().enumerate() {
            let matched = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element, Value::Number(index as f64), this.clone()],
            )?;
            if matched.truthy() {
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });
    define_method(vm, proto, "every", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.every callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        for (index, element) in elements.into_iter().enumerate() {
            let matched = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element, Value::Number(index as f64), this.clone()],
            )?;
            if !matched.truthy() {
                return Ok(Value::Bool(false));
            }
        }
        Ok(Value::Bool(true))
    });
    define_method(vm, proto, "findIndex", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.findIndex callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        for (index, element) in elements.into_iter().enumerate() {
            let matched = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element, Value::Number(index as f64), this.clone()],
            )?;
            if matched.truthy() {
                return Ok(Value::Number(index as f64));
            }
        }
        Ok(Value::Number(-1.0))
    });
    define_method(vm, proto, "at", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let elements = array_elements(vm, id);
        let length = elements.len() as i64;
        let index = to_integer(vm, &arg(args, 0))?;
        let resolved = if index < 0 { length + index } else { index };
        if resolved < 0 || resolved >= length {
            return Ok(Value::Undefined);
        }
        Ok(elements
            .get(resolved as usize)
            .cloned()
            .unwrap_or(Value::Undefined))
    });
    define_method(vm, proto, "flat", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let depth_value = arg(args, 0);
        let depth = if depth_value.is_undefined() {
            1usize
        } else {
            let number = vm.coerce_number(&depth_value)?;
            if number.is_nan() || number <= 0.0 {
                0
            } else if number.is_infinite() {
                usize::MAX
            } else {
                number.trunc().min(1000.0) as usize
            }
        };
        let elements = array_elements(vm, id);
        let mut out = Vec::new();
        flatten_array_values(vm, &elements, depth, &mut out);
        Ok(vm.new_array(out))
    });
    define_method(vm, proto, "flatMap", |vm, this, args| {
        let id = require_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Array.prototype.flatMap callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let elements = array_elements(vm, id);
        let mut mapped = Vec::with_capacity(elements.len());
        for (index, element) in elements.into_iter().enumerate() {
            mapped.push(vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[element, Value::Number(index as f64), this.clone()],
            )?);
        }
        let mut out = Vec::new();
        flatten_array_values(vm, &mapped, 1, &mut out);
        Ok(vm.new_array(out))
    });
    define_method(vm, proto, "keys", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        let elements = array_elements(vm, id);
        let keys: Vec<Value> = (0..elements.len())
            .map(|index| Value::Number(index as f64))
            .collect();
        let array = vm.new_array(keys);
        let Some(array_id) = array.as_object() else {
            return Ok(Value::Undefined);
        };
        Ok(vm.new_iterator(IteratorSource::Object(array_id), IteratorKind::ArrayValues))
    });
    define_method(vm, proto, "values", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::ArrayValues))
    });
    define_method(vm, proto, "entries", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::ArrayEntries))
    });
    define_symbol_method(vm, proto, SYMBOL_ITERATOR, "values", |vm, this, _args| {
        let id = require_array(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::ArrayValues))
    });
}

// -------------------------------------------------------------------------
// String.prototype
// -------------------------------------------------------------------------

fn string_pad(
    vm: &mut Vm,
    text: String,
    target_length: i64,
    pad_value: &Value,
    start: bool,
) -> Result<Value, VmError> {
    let current: Vec<char> = text.chars().collect();
    if target_length <= current.len() as i64 {
        return Ok(Value::string(text));
    }
    let pad = if pad_value.is_undefined() {
        " ".to_string()
    } else {
        vm.coerce_string(pad_value)?
    };
    let pad_chars: Vec<char> = pad.chars().collect();
    if pad_chars.is_empty() {
        return Ok(Value::string(text));
    }
    let needed = target_length as usize - current.len();
    let mut fill = Vec::with_capacity(needed);
    while fill.len() < needed {
        for ch in &pad_chars {
            if fill.len() >= needed {
                break;
            }
            fill.push(*ch);
        }
    }
    let mut out = String::new();
    if start {
        for ch in fill {
            out.push(ch);
        }
        out.push_str(&text);
    } else {
        out.push_str(&text);
        for ch in fill {
            out.push(ch);
        }
    }
    Ok(Value::string(out))
}

fn flatten_array_values(vm: &Vm, values: &[Value], depth: usize, out: &mut Vec<Value>) {
    for value in values {
        if depth > 0
            && let Some(id) = value.as_object()
            && let Some(object) = vm.heap.get(id)
            && let ObjectData::Array(elements) = &object.data
        {
            flatten_array_values(vm, elements, depth - 1, out);
        } else {
            out.push(value.clone());
        }
    }
}

fn char_index_of(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return if from <= haystack.len() {
            Some(from)
        } else {
            None
        };
    }
    if needle.len() > haystack.len() || from > haystack.len() - needle.len() {
        return None;
    }
    (from..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()] == needle[..])
}

fn regexp_object_id(vm: &Vm, value: &Value) -> Option<ObjId> {
    let id = value.as_object()?;
    match vm.heap.get(id) {
        Some(object) if matches!(object.data, ObjectData::RegExp(_)) => Some(id),
        _ => None,
    }
}

fn expand_replacement(template: &str, input: &str, found: &RegexMatch) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch != '$' || index + 1 >= chars.len() {
            out.push(ch);
            index += 1;
            continue;
        }
        let next = chars[index + 1];
        match next {
            '$' => {
                out.push('$');
                index += 2;
            }
            '&' => {
                out.push_str(&date_regexp::slice_chars(input, found.start, found.end));
                index += 2;
            }
            '`' => {
                out.push_str(&date_regexp::slice_chars(input, 0, found.start));
                index += 2;
            }
            '\'' => {
                out.push_str(&date_regexp::slice_chars(
                    input,
                    found.end,
                    date_regexp::char_len(input),
                ));
                index += 2;
            }
            '0'..='9' => {
                let mut group = (next as u8 - b'0') as usize;
                let mut consumed = 2usize;
                if index + 2 < chars.len()
                    && chars[index + 2].is_ascii_digit()
                    && (group * 10 + (chars[index + 2] as u8 - b'0') as usize)
                        < found.captures.len()
                {
                    group = group * 10 + (chars[index + 2] as u8 - b'0') as usize;
                    consumed = 3;
                }
                if let Some(Some((start, end))) = found.captures.get(group) {
                    out.push_str(&date_regexp::slice_chars(input, *start, *end));
                }
                index += consumed;
            }
            '<' => {
                let mut close = index + 2;
                while close < chars.len() && chars[close] != '>' {
                    close += 1;
                }
                if close < chars.len() {
                    let name: String = chars[index + 2..close].iter().collect();
                    if let Some((_, Some((start, end)))) =
                        found.named.iter().find(|(key, _)| key.as_ref() == name)
                    {
                        out.push_str(&date_regexp::slice_chars(input, *start, *end));
                    }
                    index = close + 1;
                } else {
                    out.push('$');
                    index += 1;
                }
            }
            _ => {
                out.push('$');
                index += 1;
            }
        }
    }
    out
}

fn string_replace(
    vm: &mut Vm,
    input: String,
    search: &Value,
    replacement: &Value,
) -> Result<Value, VmError> {
    let replacement_callable = vm.is_callable(replacement);
    if let Some(regexp_id) = regexp_object_id(vm, search) {
        let global = date_regexp::regexp_is_global(vm, regexp_id);
        let total = date_regexp::char_len(&input);
        let mut out = String::new();
        let mut pos = 0usize;
        let mut last = 0usize;
        while let Some(found) = date_regexp::regexp_find(vm, regexp_id, &input, pos) {
            out.push_str(&date_regexp::slice_chars(&input, last, found.start));
            let replaced = if replacement_callable {
                let mut call_args = vec![Value::string(date_regexp::slice_chars(
                    &input,
                    found.start,
                    found.end,
                ))];
                for capture in found.captures.iter().skip(1) {
                    call_args.push(match capture {
                        Some((start, end)) => {
                            Value::string(date_regexp::slice_chars(&input, *start, *end))
                        }
                        None => Value::Undefined,
                    });
                }
                call_args.push(Value::Number(found.start as f64));
                call_args.push(Value::string(input.clone()));
                let result = vm.call_value(replacement.clone(), Value::Undefined, &call_args)?;
                vm.coerce_string(&result)?
            } else {
                let template = vm.coerce_string(replacement)?;
                expand_replacement(&template, &input, &found)
            };
            out.push_str(&replaced);
            last = found.end;
            if !global {
                break;
            }
            if found.end == found.start {
                pos = found.end + 1;
                if pos > total {
                    break;
                }
            } else {
                pos = found.end;
            }
        }
        out.push_str(&date_regexp::slice_chars(&input, last, total));
        Ok(Value::string(out))
    } else {
        let needle = vm.coerce_string(search)?;
        let Some(byte_index) = input.find(&needle) else {
            return Ok(Value::string(input));
        };
        let char_index = input[..byte_index].chars().count();
        let replaced = if replacement_callable {
            let result = vm.call_value(
                replacement.clone(),
                Value::Undefined,
                &[
                    Value::string(needle.clone()),
                    Value::Number(char_index as f64),
                    Value::string(input.clone()),
                ],
            )?;
            vm.coerce_string(&result)?
        } else {
            let template = vm.coerce_string(replacement)?;
            template.replace("$&", &needle).replace("$$", "$")
        };
        let mut out = String::new();
        out.push_str(&input[..byte_index]);
        out.push_str(&replaced);
        out.push_str(&input[byte_index + needle.len()..]);
        Ok(Value::string(out))
    }
}

fn split_with_regexp(vm: &mut Vm, input: &str, regexp_id: ObjId, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let total = date_regexp::char_len(input);
    let mut parts = Vec::new();
    let mut pos = 0usize;
    let mut last = 0usize;
    while parts.len() < limit {
        let Some(found) = date_regexp::regexp_find(vm, regexp_id, input, pos) else {
            break;
        };
        if found.start == found.end && found.start == last && pos == found.start {
            pos = found.end + 1;
            if pos > total {
                break;
            }
            continue;
        }
        parts.push(Value::string(date_regexp::slice_chars(
            input,
            last,
            found.start,
        )));
        for capture in found.captures.iter().skip(1) {
            if parts.len() >= limit {
                break;
            }
            parts.push(match capture {
                Some((start, end)) => Value::string(date_regexp::slice_chars(input, *start, *end)),
                None => Value::Undefined,
            });
        }
        last = found.end;
        pos = if found.end == found.start {
            found.end + 1
        } else {
            found.end
        };
        if pos > total {
            break;
        }
    }
    if parts.len() < limit {
        parts.push(Value::string(date_regexp::slice_chars(input, last, total)));
    }
    parts
}

fn install_string_prototype(vm: &mut Vm) {
    let proto = vm.string_proto;
    define_method(vm, proto, "toString", |vm, this, _args| {
        if !this.is_string() {
            return Err(vm.type_error("String.prototype.toString requires a string"));
        }
        Ok(this)
    });
    define_method(vm, proto, "valueOf", |vm, this, _args| {
        if !this.is_string() {
            return Err(vm.type_error("String.prototype.valueOf requires a string"));
        }
        Ok(this)
    });
    define_method(vm, proto, "charAt", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let index = to_integer(vm, &arg(args, 0))?;
        if index < 0 {
            return Ok(Value::string(""));
        }
        match text.chars().nth(index as usize) {
            Some(ch) => Ok(Value::string(ch.to_string())),
            None => Ok(Value::string("")),
        }
    });
    define_method(vm, proto, "charCodeAt", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let index = to_integer(vm, &arg(args, 0))?;
        if index < 0 {
            return Ok(Value::Number(f64::NAN));
        }
        match text.chars().nth(index as usize) {
            Some(ch) => Ok(Value::Number(ch as u32 as f64)),
            None => Ok(Value::Number(f64::NAN)),
        }
    });
    define_method(vm, proto, "indexOf", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let search = vm.coerce_string(&arg(args, 0))?;
        let from_arg = arg(args, 1);
        let from = if from_arg.is_undefined() {
            0
        } else {
            to_integer(vm, &from_arg)?.max(0) as usize
        };
        let haystack: Vec<char> = text.chars().collect();
        let needle: Vec<char> = search.chars().collect();
        match char_index_of(&haystack, &needle, from) {
            Some(index) => Ok(Value::Number(index as f64)),
            None => Ok(Value::Number(-1.0)),
        }
    });
    define_method(vm, proto, "includes", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let search = vm.coerce_string(&arg(args, 0))?;
        let haystack: Vec<char> = text.chars().collect();
        let needle: Vec<char> = search.chars().collect();
        Ok(Value::Bool(char_index_of(&haystack, &needle, 0).is_some()))
    });
    define_method(vm, proto, "startsWith", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let search = vm.coerce_string(&arg(args, 0))?;
        let pos_arg = arg(args, 1);
        let pos = if pos_arg.is_undefined() {
            0
        } else {
            to_integer(vm, &pos_arg)?.max(0) as usize
        };
        let haystack: Vec<char> = text.chars().collect();
        let needle: Vec<char> = search.chars().collect();
        let matches = pos <= haystack.len()
            && needle.len() <= haystack.len() - pos
            && haystack[pos..pos + needle.len()] == needle[..];
        Ok(Value::Bool(matches))
    });
    define_method(vm, proto, "endsWith", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let search = vm.coerce_string(&arg(args, 0))?;
        let haystack: Vec<char> = text.chars().collect();
        let needle: Vec<char> = search.chars().collect();
        let end_arg = arg(args, 1);
        let end = if end_arg.is_undefined() {
            haystack.len()
        } else {
            to_integer(vm, &end_arg)?.clamp(0, haystack.len() as i64) as usize
        };
        let matches = needle.len() <= end && haystack[end - needle.len()..end] == needle[..];
        Ok(Value::Bool(matches))
    });
    define_method(vm, proto, "slice", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len() as i64;
        let start_arg = arg(args, 0);
        let start = if start_arg.is_undefined() {
            0
        } else {
            to_integer(vm, &start_arg)?
        };
        let end_arg = arg(args, 1);
        let end = if end_arg.is_undefined() {
            len
        } else {
            to_integer(vm, &end_arg)?
        };
        let from = if start < 0 {
            (len + start).max(0)
        } else {
            start.min(len)
        };
        let to = if end < 0 {
            (len + end).max(0)
        } else {
            end.min(len)
        };
        if from >= to {
            return Ok(Value::string(""));
        }
        let out: String = chars[from as usize..to as usize].iter().collect();
        Ok(Value::string(out))
    });
    define_method(vm, proto, "substring", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len() as i64;
        let start_arg = arg(args, 0);
        let start = if start_arg.is_undefined() {
            0
        } else {
            to_integer(vm, &start_arg)?.clamp(0, len)
        };
        let end_arg = arg(args, 1);
        let end = if end_arg.is_undefined() {
            len
        } else {
            to_integer(vm, &end_arg)?.clamp(0, len)
        };
        let (from, to) = if start <= end {
            (start as usize, end as usize)
        } else {
            (end as usize, start as usize)
        };
        let out: String = chars[from..to].iter().collect();
        Ok(Value::string(out))
    });
    define_method(vm, proto, "toUpperCase", |vm, this, _args| {
        let text = require_string(vm, &this)?;
        Ok(Value::string(text.to_uppercase()))
    });
    define_method(vm, proto, "toLowerCase", |vm, this, _args| {
        let text = require_string(vm, &this)?;
        Ok(Value::string(text.to_lowercase()))
    });
    define_method(vm, proto, "trim", |vm, this, _args| {
        let text = require_string(vm, &this)?;
        Ok(Value::string(text.trim()))
    });
    define_method(vm, proto, "repeat", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let count = to_integer(vm, &arg(args, 0))?;
        if count < 0 {
            return Err(vm.range_error("Invalid count value for String.prototype.repeat"));
        }
        let count = count as usize;
        if text.len().saturating_mul(count) > 16_000_000 {
            return Err(vm.range_error("String.prototype.repeat result is too large"));
        }
        Ok(Value::string(text.repeat(count)))
    });
    define_method(vm, proto, "padStart", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let target = to_integer(vm, &arg(args, 0))?;
        let pad_value = arg(args, 1);
        string_pad(vm, text, target, &pad_value, true)
    });
    define_method(vm, proto, "padEnd", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let target = to_integer(vm, &arg(args, 0))?;
        let pad_value = arg(args, 1);
        string_pad(vm, text, target, &pad_value, false)
    });
    define_method(vm, proto, "concat", |vm, this, args| {
        let mut text = require_string(vm, &this)?;
        for item in args {
            text.push_str(&vm.coerce_string(item)?);
        }
        Ok(Value::string(text))
    });
    define_method(vm, proto, "replaceAll", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let search = arg(args, 0);
        let replacement = arg(args, 1);
        if let Some(regexp_id) = regexp_object_id(vm, &search) {
            if !date_regexp::regexp_is_global(vm, regexp_id) {
                return Err(vm.type_error("String.prototype.replaceAll requires a global RegExp"));
            }
            return string_replace(vm, text, &search, &replacement);
        }
        let needle = vm.coerce_string(&search)?;
        let callable = vm.is_callable(&replacement);
        if needle.is_empty() {
            let chars: Vec<char> = text.chars().collect();
            let mut out = String::new();
            for index in 0..=chars.len() {
                let replaced = if callable {
                    let result = vm.call_value(
                        replacement.clone(),
                        Value::Undefined,
                        &[
                            Value::string(""),
                            Value::Number(index as f64),
                            Value::string(text.clone()),
                        ],
                    )?;
                    vm.coerce_string(&result)?
                } else {
                    vm.coerce_string(&replacement)?
                };
                out.push_str(&replaced);
                if let Some(ch) = chars.get(index) {
                    out.push(*ch);
                }
            }
            return Ok(Value::string(out));
        }
        let mut out = String::new();
        let mut rest = text.as_str();
        let mut char_offset = 0usize;
        while let Some(position) = rest.find(&needle) {
            out.push_str(&rest[..position]);
            let char_index = char_offset + rest[..position].chars().count();
            let replaced = if callable {
                let result = vm.call_value(
                    replacement.clone(),
                    Value::Undefined,
                    &[
                        Value::string(needle.clone()),
                        Value::Number(char_index as f64),
                        Value::string(text.clone()),
                    ],
                )?;
                vm.coerce_string(&result)?
            } else {
                vm.coerce_string(&replacement)?
            };
            out.push_str(&replaced);
            let advance = position + needle.len();
            rest = &rest[advance..];
            char_offset = char_index + needle.chars().count();
        }
        out.push_str(rest);
        Ok(Value::string(out))
    });
    define_method(vm, proto, "matchAll", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let pattern = arg(args, 0);
        let regexp_id = date_regexp::as_regexp(vm, &pattern, None)?;
        if !date_regexp::regexp_is_global(vm, regexp_id) {
            return Err(vm.type_error("String.prototype.matchAll requires a global RegExp"));
        }
        date_regexp::regexp_set_last_index(vm, regexp_id, 0);
        let total = date_regexp::char_len(&text);
        let has_indices = vm
            .regexp_data(regexp_id)
            .map(|(regex, _, _)| regex.has_indices)
            .unwrap_or(false);
        let mut matches = Vec::new();
        let mut position = 0usize;
        while position <= total {
            let Some(found) = date_regexp::regexp_find(vm, regexp_id, &text, position) else {
                break;
            };
            let array = date_regexp::build_match_array(vm, &text, &found, has_indices)?;
            matches.push(array);
            position = if found.end == found.start {
                found.end + 1
            } else {
                found.end
            };
        }
        let result = vm.new_array(matches);
        let Some(array_id) = result.as_object() else {
            return Ok(Value::Undefined);
        };
        Ok(vm.new_iterator(IteratorSource::Object(array_id), IteratorKind::ArrayValues))
    });
    define_method(vm, proto, "match", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let pattern = arg(args, 0);
        let regexp_id = date_regexp::as_regexp(vm, &pattern, None)?;
        if date_regexp::regexp_is_global(vm, regexp_id) {
            date_regexp::regexp_set_last_index(vm, regexp_id, 0);
            let total = date_regexp::char_len(&text);
            let mut matches = Vec::new();
            let mut pos = 0usize;
            while pos <= total {
                let Some(found) = date_regexp::regexp_find(vm, regexp_id, &text, pos) else {
                    break;
                };
                matches.push(Value::string(date_regexp::slice_chars(
                    &text,
                    found.start,
                    found.end,
                )));
                pos = if found.end == found.start {
                    found.end + 1
                } else {
                    found.end
                };
            }
            if matches.is_empty() {
                Ok(Value::Null)
            } else {
                Ok(vm.new_array(matches))
            }
        } else {
            let Some(found) = date_regexp::regexp_find(vm, regexp_id, &text, 0) else {
                return Ok(Value::Null);
            };
            let has_indices = vm
                .regexp_data(regexp_id)
                .map(|(regex, _, _)| regex.has_indices)
                .unwrap_or(false);
            date_regexp::build_match_array(vm, &text, &found, has_indices)
        }
    });
    define_method(vm, proto, "search", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let pattern = arg(args, 0);
        let regexp_id = date_regexp::as_regexp(vm, &pattern, None)?;
        match date_regexp::regexp_find(vm, regexp_id, &text, 0) {
            Some(found) => Ok(Value::Number(found.start as f64)),
            None => Ok(Value::Number(-1.0)),
        }
    });
    define_method(vm, proto, "replace", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let search = arg(args, 0);
        let replacement = arg(args, 1);
        string_replace(vm, text, &search, &replacement)
    });
    define_method(vm, proto, "split", |vm, this, args| {
        let text = require_string(vm, &this)?;
        let separator_arg = arg(args, 0);
        let limit_arg = arg(args, 1);
        let limit = if limit_arg.is_undefined() {
            usize::MAX
        } else {
            let n = vm.coerce_number(&limit_arg)?;
            if n.is_nan() || n < 0.0 {
                0
            } else if n >= usize::MAX as f64 {
                usize::MAX
            } else {
                n.trunc() as usize
            }
        };
        if limit == 0 {
            return Ok(vm.new_array(Vec::new()));
        }
        if separator_arg.is_undefined() {
            return Ok(vm.new_array(vec![Value::string(text)]));
        }
        if let Some(regexp_id) = regexp_object_id(vm, &separator_arg) {
            let parts = split_with_regexp(vm, &text, regexp_id, limit);
            return Ok(vm.new_array(parts));
        }
        let separator = vm.coerce_string(&separator_arg)?;
        let mut parts = Vec::new();
        if separator.is_empty() {
            for ch in text.chars().take(limit) {
                parts.push(Value::string(ch.to_string()));
            }
        } else {
            for piece in text.split(&separator) {
                if parts.len() >= limit {
                    break;
                }
                parts.push(Value::string(piece));
            }
        }
        Ok(vm.new_array(parts))
    });
    define_symbol_method(
        vm,
        proto,
        SYMBOL_ITERATOR,
        "[Symbol.iterator]",
        |vm, this, _args| {
            let text = require_string(vm, &this)?;
            Ok(vm.new_iterator(
                IteratorSource::String(Rc::from(text)),
                IteratorKind::StringValues,
            ))
        },
    );
}

// -------------------------------------------------------------------------
// Number / Boolean / Symbol / Error prototypes
// -------------------------------------------------------------------------

fn format_radix_integer(mut value: i64, radix: u32) -> String {
    if value == 0 {
        return "0".to_string();
    }
    let negative = value < 0;
    let mut digits = Vec::new();
    if negative {
        let mut magnitude = (value as i128).unsigned_abs();
        while magnitude > 0 {
            let digit = (magnitude % radix as u128) as u32;
            digits.push(char::from_digit(digit, radix).unwrap_or('0'));
            magnitude /= radix as u128;
        }
    } else {
        let radix_i64 = i64::from(radix);
        while value != 0 {
            let digit = (value % radix_i64) as u32;
            digits.push(char::from_digit(digit, radix).unwrap_or('0'));
            value /= radix_i64;
        }
    }
    if negative {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

fn install_number_prototype(vm: &mut Vm) {
    let proto = vm.number_proto;
    define_method(vm, proto, "toString", |vm, this, args| {
        let Value::Number(number) = this else {
            return Err(vm.type_error("Number.prototype.toString requires a number"));
        };
        let radix_arg = arg(args, 0);
        let radix = if radix_arg.is_undefined() {
            10.0
        } else {
            vm.coerce_number(&radix_arg)?
        };
        if !(2.0..=36.0).contains(&radix) || radix.fract() != 0.0 {
            return Err(vm.range_error("toString() radix argument must be between 2 and 36"));
        }
        let radix = radix as u32;
        if radix == 10 {
            return Ok(Value::string(number_to_string(number)));
        }
        if number.is_nan() || number.is_infinite() {
            return Ok(Value::string(number_to_string(number)));
        }
        if number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
            return Ok(Value::string(number_to_string(number)));
        }
        Ok(Value::string(format_radix_integer(number as i64, radix)))
    });
    define_method(vm, proto, "toFixed", |vm, this, args| {
        let Value::Number(number) = this else {
            return Err(vm.type_error("Number.prototype.toFixed requires a number"));
        };
        let digits = to_integer(vm, &arg(args, 0))?;
        if !(0..=100).contains(&digits) {
            return Err(vm.range_error("toFixed() digits argument must be between 0 and 100"));
        }
        if number.is_nan() || number.is_infinite() {
            return Ok(Value::string(number_to_string(number)));
        }
        Ok(Value::string(format!("{:.*}", digits as usize, number)))
    });
    define_method(vm, proto, "valueOf", |vm, this, _args| match &this {
        Value::Number(_) => Ok(this),
        _ => Err(vm.type_error("Number.prototype.valueOf requires a number")),
    });
}

fn install_boolean_prototype(vm: &mut Vm) {
    let proto = vm.boolean_proto;
    define_method(vm, proto, "toString", |vm, this, _args| match this {
        Value::Bool(value) => Ok(Value::string(if value { "true" } else { "false" })),
        _ => Err(vm.type_error("Boolean.prototype.toString requires a boolean")),
    });
    define_method(vm, proto, "valueOf", |vm, this, _args| match this {
        Value::Bool(_) => Ok(this),
        _ => Err(vm.type_error("Boolean.prototype.valueOf requires a boolean")),
    });
}

fn install_symbol_prototype(vm: &mut Vm) {
    let proto = vm.symbol_proto;
    define_method(vm, proto, "toString", |vm, this, _args| match &this {
        Value::Symbol(id) => Ok(Value::string(vm.symbol_to_string(*id))),
        _ => Err(vm.type_error("Symbol.prototype.toString requires a symbol")),
    });
    define_method(vm, proto, "valueOf", |vm, this, _args| match &this {
        Value::Symbol(_) => Ok(this),
        _ => Err(vm.type_error("Symbol.prototype.valueOf requires a symbol")),
    });
}

fn install_error_prototype(vm: &mut Vm) {
    let proto = vm.error_proto;
    if let Some(object) = vm.heap.get_mut(proto) {
        object.define_data_str("name", Value::string("Error"), true, false, true);
        object.define_data_str("message", Value::string(""), true, false, true);
        object.define_data_str("stack", Value::string(""), true, false, true);
    }
    define_method(vm, proto, "toString", |vm, this, _args| {
        let name_value = vm.get_prop_value(&this, "name")?;
        let message_value = vm.get_prop_value(&this, "message")?;
        let name = if name_value.is_undefined() {
            "Error".to_string()
        } else {
            vm.coerce_string(&name_value)?
        };
        let message = if message_value.is_undefined() {
            String::new()
        } else {
            vm.coerce_string(&message_value)?
        };
        if message.is_empty() {
            Ok(Value::string(name))
        } else {
            Ok(Value::string(format!("{name}: {message}")))
        }
    });
}

// -------------------------------------------------------------------------
// Constructors: Object, Array, String, Number, Boolean, Symbol, Error
// -------------------------------------------------------------------------

fn parse_descriptor(vm: &mut Vm, value: &Value) -> Result<PropertyDescriptor, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Property description must be an object"));
    };
    let has_value = vm.has_property(id, &PropKey::string("value"))?;
    let has_writable = vm.has_property(id, &PropKey::string("writable"))?;
    let has_get = vm.has_property(id, &PropKey::string("get"))?;
    let has_set = vm.has_property(id, &PropKey::string("set"))?;
    let has_enumerable = vm.has_property(id, &PropKey::string("enumerable"))?;
    let has_configurable = vm.has_property(id, &PropKey::string("configurable"))?;
    if (has_get || has_set) && (has_value || has_writable) {
        return Err(vm.type_error(
            "Invalid property descriptor: cannot specify both accessors and value/writable",
        ));
    }
    let mut descriptor = PropertyDescriptor::default();
    if has_value {
        descriptor.value = Some(vm.get_prop_obj(id, &PropKey::string("value"))?);
    }
    if has_writable {
        descriptor.writable = Some(vm.get_prop_obj(id, &PropKey::string("writable"))?.truthy());
    }
    if has_enumerable {
        descriptor.enumerable = Some(
            vm.get_prop_obj(id, &PropKey::string("enumerable"))?
                .truthy(),
        );
    }
    if has_configurable {
        descriptor.configurable = Some(
            vm.get_prop_obj(id, &PropKey::string("configurable"))?
                .truthy(),
        );
    }
    if has_get {
        let getter = vm.get_prop_obj(id, &PropKey::string("get"))?;
        if !getter.is_undefined() && !vm.is_callable(&getter) {
            return Err(vm.type_error("Getter must be a function"));
        }
        descriptor.get = Some(if getter.is_undefined() {
            None
        } else {
            Some(getter)
        });
    }
    if has_set {
        let setter = vm.get_prop_obj(id, &PropKey::string("set"))?;
        if !setter.is_undefined() && !vm.is_callable(&setter) {
            return Err(vm.type_error("Setter must be a function"));
        }
        descriptor.set = Some(if setter.is_undefined() {
            None
        } else {
            Some(setter)
        });
    }
    Ok(descriptor)
}

fn descriptor_to_object(vm: &mut Vm, prop: &Property) -> Value {
    let object = vm.new_object();
    if let Some(id) = object.as_object() {
        match &prop.value {
            PropValue::Data(value) => {
                let _ = vm.set_prop_obj(id, &PropKey::string("value"), value.clone(), false);
                let _ = vm.set_prop_obj(
                    id,
                    &PropKey::string("writable"),
                    Value::Bool(prop.writable),
                    false,
                );
            }
            PropValue::Accessor { get, set } => {
                let _ = vm.set_prop_obj(
                    id,
                    &PropKey::string("get"),
                    get.clone().unwrap_or(Value::Undefined),
                    false,
                );
                let _ = vm.set_prop_obj(
                    id,
                    &PropKey::string("set"),
                    set.clone().unwrap_or(Value::Undefined),
                    false,
                );
            }
        }
        let _ = vm.set_prop_obj(
            id,
            &PropKey::string("enumerable"),
            Value::Bool(prop.enumerable),
            false,
        );
        let _ = vm.set_prop_obj(
            id,
            &PropKey::string("configurable"),
            Value::Bool(prop.configurable),
            false,
        );
    }
    object
}

fn object_keys(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(vm.new_array(Vec::new()));
    };
    let keys = vm.own_property_keys(id, true, false)?;
    let values = keys
        .into_iter()
        .filter_map(|key| key.as_str().map(Value::string))
        .collect();
    Ok(vm.new_array(values))
}

fn object_values(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(vm.new_array(Vec::new()));
    };
    let keys = vm.own_property_keys(id, true, false)?;
    let mut values = Vec::with_capacity(keys.len());
    for key in keys {
        values.push(vm.get_prop_obj(id, &key)?);
    }
    Ok(vm.new_array(values))
}

fn object_entries(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(vm.new_array(Vec::new()));
    };
    let keys = vm.own_property_keys(id, true, false)?;
    let mut entries = Vec::with_capacity(keys.len());
    for key in keys {
        let value = vm.get_prop_obj(id, &key)?;
        let key_value = match &key {
            PropKey::Str(text) => Value::string(text.clone()),
            PropKey::Sym(id) => Value::Symbol(*id),
        };
        entries.push(vm.new_array(vec![key_value, value]));
    }
    Ok(vm.new_array(entries))
}

fn object_create(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let proto_arg = arg(args, 0);
    let proto = match proto_arg {
        Value::Null => None,
        Value::Object(id) => Some(id),
        _ => return Err(vm.type_error("Object prototype may only be an Object or null")),
    };
    let object = vm.new_object_with_optional_proto(proto);
    if let Some(properties) = args.get(1)
        && !properties.is_nullish()
        && let Some(properties_id) = properties.as_object()
    {
        let keys = vm.own_property_keys(properties_id, true, true)?;
        let Some(object_id) = object.as_object() else {
            return Err(vm.type_error("failed to create object"));
        };
        for key in keys {
            let descriptor_value = vm.get_prop_obj(properties_id, &key)?;
            let descriptor = parse_descriptor(vm, &descriptor_value)?;
            vm.define_own_property(object_id, key, descriptor)?;
        }
    }
    Ok(object)
}

fn object_assign(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    if target.is_nullish() {
        return Err(vm.type_error("Cannot convert undefined or null to object"));
    }
    for source in args.iter().skip(1) {
        if source.is_nullish() {
            continue;
        }
        let Some(source_id) = source.as_object() else {
            continue;
        };
        let keys = vm.own_property_keys(source_id, true, true)?;
        for key in keys {
            let value = vm.get_prop_obj(source_id, &key)?;
            vm.set_prop_value_key(&target, &key, value, true)?;
        }
    }
    Ok(target)
}

fn object_from_entries(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let iterable = arg(args, 0);
    let entries = vm.collect_iterable(&iterable)?;
    let object = vm.new_object();
    for entry in entries {
        if !entry.is_object() {
            return Err(vm.type_error("Iterator value is not an entry object"));
        }
        let key_value = vm.get_prop_value(&entry, "0")?;
        let value = vm.get_prop_value(&entry, "1")?;
        let key = vm.coerce_property_key(&key_value)?;
        vm.set_prop_value_key(&object, &key, value, true)?;
    }
    Ok(object)
}

fn object_define_property(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        return Err(vm.type_error("Object.defineProperty called on non-object"));
    };
    let key = vm.coerce_property_key(&arg(args, 1))?;
    let descriptor = parse_descriptor(vm, &arg(args, 2))?;
    vm.define_own_property(id, key, descriptor)?;
    Ok(target)
}

fn object_define_properties(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        return Err(vm.type_error("Object.defineProperties called on non-object"));
    };
    let Some(properties_id) = arg(args, 1).as_object() else {
        return Err(vm.type_error("Properties argument must be an object"));
    };
    let keys = vm.own_property_keys(properties_id, true, true)?;
    for key in keys {
        let descriptor_value = vm.get_prop_obj(properties_id, &key)?;
        let descriptor = parse_descriptor(vm, &descriptor_value)?;
        vm.define_own_property(id, key, descriptor)?;
    }
    Ok(target)
}

fn object_get_own_property_descriptor(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(Value::Undefined);
    };
    let key = vm.coerce_property_key(&arg(args, 1))?;
    match vm.get_own_descriptor(id, &key) {
        Some(prop) => Ok(descriptor_to_object(vm, &prop)),
        None => Ok(Value::Undefined),
    }
}

fn object_get_own_property_names(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(vm.new_array(Vec::new()));
    };
    let keys = vm.own_property_keys(id, false, false)?;
    let names = keys
        .into_iter()
        .filter_map(|key| key.as_str().map(Value::string))
        .collect();
    Ok(vm.new_array(names))
}

fn object_get_own_property_symbols(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(vm.new_array(Vec::new()));
    };
    let keys = vm.own_property_keys(id, false, true)?;
    let symbols = keys
        .into_iter()
        .filter_map(|key| match key {
            PropKey::Sym(id) => Some(Value::Symbol(id)),
            PropKey::Str(_) => None,
        })
        .collect();
    Ok(vm.new_array(symbols))
}

fn object_get_prototype_of(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(Value::Object(vm.object_proto));
    };
    match vm.heap.get(id).and_then(|object| object.proto) {
        Some(proto) => Ok(Value::Object(proto)),
        None => Ok(Value::Null),
    }
}

fn object_set_prototype_of(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let target = arg(args, 0);
    let Some(id) = target.as_object() else {
        if target.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        return Ok(target);
    };
    let proto = match arg(args, 1) {
        Value::Null => None,
        Value::Object(proto) => Some(proto),
        _ => return Err(vm.type_error("Object prototype may only be an Object or null")),
    };
    if let Some(object) = vm.heap.get_mut(id) {
        object.proto = proto;
    }
    Ok(target)
}

fn array_is_array(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let is_array = arg(args, 0)
        .as_object()
        .map(|id| matches!(vm.heap.get(id), Some(o) if matches!(o.data, ObjectData::Array(_))))
        .unwrap_or(false);
    Ok(Value::Bool(is_array))
}

fn array_from(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let items = arg(args, 0);
    let map_fn = arg(args, 1);
    let has_map = !map_fn.is_undefined();
    if has_map {
        require_callback(vm, &map_fn, "Array.from mapper is not a function")?;
    }
    let this_arg = arg(args, 2);
    let mut values = Vec::new();
    let iterator = vm.get_prop_value_key(&items, &PropKey::Sym(SYMBOL_ITERATOR));
    let iterable = matches!(&iterator, Ok(value) if vm.is_callable(value));
    if iterable {
        values = vm.collect_iterable(&items)?;
    } else {
        if items.is_nullish() {
            return Err(vm.type_error("Cannot convert undefined or null to object"));
        }
        let length_value = vm.get_prop_value(&items, "length")?;
        let length = to_length(vm, &length_value)?;
        for index in 0..length {
            let value = vm.get_prop_value(&items, &index.to_string())?;
            values.push(value);
        }
    }
    if has_map {
        let mut mapped = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            mapped.push(vm.call_value(
                map_fn.clone(),
                this_arg.clone(),
                &[value, Value::Number(index as f64)],
            )?);
        }
        values = mapped;
    }
    Ok(vm.new_array(values))
}

fn array_of(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    Ok(vm.new_array(args.to_vec()))
}

fn string_from_char_code(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let mut out = String::new();
    for item in args {
        let code = to_integer(vm, item)?;
        let code = code.rem_euclid(65536) as u32;
        out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
    }
    Ok(Value::string(out))
}

fn install_constructors(vm: &mut Vm) {
    // Object
    let object_ctor = vm.alloc_native(
        "Object",
        |vm, _this, args| {
            let first = arg(args, 0);
            match first {
                Value::Object(_) => Ok(first),
                Value::Undefined | Value::Null => Ok(vm.new_object()),
                _ => Ok(vm.new_object()),
            }
        },
        true,
    );
    let keys_fn = vm.alloc_native("keys", object_keys, false);
    let values_fn = vm.alloc_native("values", object_values, false);
    let entries_fn = vm.alloc_native("entries", object_entries, false);
    let create_fn = vm.alloc_native("create", object_create, false);
    let assign_fn = vm.alloc_native("assign", object_assign, false);
    let from_entries_fn = vm.alloc_native("fromEntries", object_from_entries, false);
    let define_property_fn = vm.alloc_native("defineProperty", object_define_property, false);
    let define_properties_fn = vm.alloc_native("defineProperties", object_define_properties, false);
    let get_descriptor_fn = vm.alloc_native(
        "getOwnPropertyDescriptor",
        object_get_own_property_descriptor,
        false,
    );
    let get_names_fn = vm.alloc_native("getOwnPropertyNames", object_get_own_property_names, false);
    let get_symbols_fn = vm.alloc_native(
        "getOwnPropertySymbols",
        object_get_own_property_symbols,
        false,
    );
    let get_proto_fn = vm.alloc_native("getPrototypeOf", object_get_prototype_of, false);
    let set_proto_fn = vm.alloc_native("setPrototypeOf", object_set_prototype_of, false);
    if let Some(object) = vm.heap.get_mut(object_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.object_proto),
            false,
            false,
            false,
        );
        for (name, value) in [
            ("keys", keys_fn),
            ("values", values_fn),
            ("entries", entries_fn),
            ("create", create_fn),
            ("assign", assign_fn),
            ("fromEntries", from_entries_fn),
            ("defineProperty", define_property_fn),
            ("defineProperties", define_properties_fn),
            ("getOwnPropertyDescriptor", get_descriptor_fn),
            ("getOwnPropertyNames", get_names_fn),
            ("getOwnPropertySymbols", get_symbols_fn),
            ("getPrototypeOf", get_proto_fn),
            ("setPrototypeOf", set_proto_fn),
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
    vm.define_global("Object", Value::Object(object_ctor), true);

    // Array
    let array_ctor = vm.alloc_native(
        "Array",
        |vm, _this, args| {
            if args.len() == 1
                && let Value::Number(length) = args[0]
            {
                if length < 0.0 || length.fract() != 0.0 || length > 4_294_967_295.0 {
                    return Err(vm.range_error("Invalid array length"));
                }
                return Ok(vm.new_array(vec![Value::Undefined; length as usize]));
            }
            Ok(vm.new_array(args.to_vec()))
        },
        true,
    );
    let is_array_fn = vm.alloc_native("isArray", array_is_array, false);
    let from_fn = vm.alloc_native("from", array_from, false);
    let of_fn = vm.alloc_native("of", array_of, false);
    if let Some(object) = vm.heap.get_mut(array_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.array_proto),
            false,
            false,
            false,
        );
        for (name, value) in [("isArray", is_array_fn), ("from", from_fn), ("of", of_fn)] {
            object.define_data(
                PropKey::string(name),
                Value::Object(value),
                true,
                false,
                true,
            );
        }
    }
    vm.define_global("Array", Value::Object(array_ctor), true);

    // String
    let string_ctor = vm.alloc_native(
        "String",
        |vm, _this, args| {
            if args.is_empty() {
                Ok(Value::string(""))
            } else if let Value::Symbol(id) = args[0] {
                Ok(Value::string(vm.symbol_to_string(id)))
            } else {
                Ok(Value::string(vm.coerce_string(&args[0])?))
            }
        },
        true,
    );
    let from_char_code_fn = vm.alloc_native("fromCharCode", string_from_char_code, false);
    if let Some(object) = vm.heap.get_mut(string_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.string_proto),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("fromCharCode"),
            Value::Object(from_char_code_fn),
            true,
            false,
            true,
        );
    }
    vm.define_global("String", Value::Object(string_ctor), true);

    // Number
    let number_ctor = vm.alloc_native(
        "Number",
        |vm, _this, args| {
            if args.is_empty() {
                Ok(Value::Number(0.0))
            } else if let Value::BigInt(value) = args[0] {
                Ok(Value::Number(value as f64))
            } else if matches!(args[0], Value::Object(_)) {
                let primitive = vm.coerce_primitive_hint(&args[0], "number")?;
                if let Value::BigInt(value) = primitive {
                    Ok(Value::Number(value as f64))
                } else {
                    Ok(Value::Number(vm.coerce_number(&primitive)?))
                }
            } else {
                Ok(Value::Number(vm.coerce_number(&args[0])?))
            }
        },
        true,
    );
    let number_is_nan = vm.alloc_native(
        "isNaN",
        |_vm, _this, args| {
            Ok(Value::Bool(
                matches!(arg(args, 0), Value::Number(n) if n.is_nan()),
            ))
        },
        false,
    );
    let number_is_finite = vm.alloc_native(
        "isFinite",
        |_vm, _this, args| {
            Ok(Value::Bool(
                matches!(arg(args, 0), Value::Number(n) if n.is_finite()),
            ))
        },
        false,
    );
    let number_is_integer = vm.alloc_native(
        "isInteger",
        |_vm, _this, args| {
            Ok(Value::Bool(
                matches!(arg(args, 0), Value::Number(n) if n.is_finite() && n.fract() == 0.0),
            ))
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(number_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.number_proto),
            false,
            false,
            false,
        );
        for (name, value) in [
            ("isNaN", number_is_nan),
            ("isFinite", number_is_finite),
            ("isInteger", number_is_integer),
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
    vm.define_global("Number", Value::Object(number_ctor), true);

    // Boolean
    let boolean_ctor = vm.alloc_native(
        "Boolean",
        |_vm, _this, args| Ok(Value::Bool(arg(args, 0).truthy())),
        true,
    );
    if let Some(object) = vm.heap.get_mut(boolean_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.boolean_proto),
            false,
            false,
            false,
        );
    }
    vm.define_global("Boolean", Value::Object(boolean_ctor), true);

    // Function
    let function_ctor = vm.alloc_native(
        "Function",
        |vm, _this, args| {
            let (params, body) = if args.is_empty() {
                (String::new(), String::new())
            } else {
                let body = vm.coerce_string(&args[args.len() - 1])?;
                let mut parts = Vec::with_capacity(args.len().saturating_sub(1));
                for item in &args[..args.len() - 1] {
                    parts.push(vm.coerce_string(item)?);
                }
                (parts.join(","), body)
            };
            let source = format!("(function anonymous({params}) {{\n{body}\n}})");
            vm.eval_source_in_global(&source)
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(function_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.function_proto),
            false,
            false,
            false,
        );
    }
    vm.define_global("Function", Value::Object(function_ctor), true);

    // Symbol
    let symbol_ctor = vm.alloc_native(
        "Symbol",
        |vm, _this, args| {
            let description = if args.is_empty() || args[0].is_undefined() {
                None
            } else {
                Some(vm.coerce_string(&args[0])?)
            };
            let id = vm.new_symbol(description.as_deref());
            Ok(Value::Symbol(id))
        },
        false,
    );
    let symbol_for = vm.alloc_native(
        "for",
        |vm, _this, args| {
            let key = vm.coerce_string(&arg(args, 0))?;
            if let Some((_, id)) = vm
                .symbol_registry
                .iter()
                .find(|(name, _)| name.as_ref() == key.as_str())
            {
                return Ok(Value::Symbol(*id));
            }
            let id = vm.new_symbol(Some(&key));
            vm.symbol_registry.push((Rc::from(key.as_str()), id));
            Ok(Value::Symbol(id))
        },
        false,
    );
    let symbol_key_for = vm.alloc_native(
        "keyFor",
        |vm, _this, args| match arg(args, 0) {
            Value::Symbol(id) => {
                let key = vm
                    .symbol_registry
                    .iter()
                    .find(|(_, symbol)| *symbol == id)
                    .map(|(name, _)| Value::string(name.as_ref()))
                    .unwrap_or(Value::Undefined);
                Ok(key)
            }
            _ => Err(vm.type_error("Symbol.keyFor requires a symbol")),
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(symbol_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(vm.symbol_proto),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("for"),
            Value::Object(symbol_for),
            true,
            false,
            true,
        );
        object.define_data(
            PropKey::string("keyFor"),
            Value::Object(symbol_key_for),
            true,
            false,
            true,
        );
        object.define_data(
            PropKey::string("iterator"),
            Value::Symbol(SYMBOL_ITERATOR),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("toStringTag"),
            Value::Symbol(SYMBOL_TO_STRING_TAG),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("toPrimitive"),
            Value::Symbol(SYMBOL_TO_PRIMITIVE),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("hasInstance"),
            Value::Symbol(SYMBOL_HAS_INSTANCE),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("asyncIterator"),
            Value::Symbol(SYMBOL_ASYNC_ITERATOR),
            false,
            false,
            false,
        );
    }
    vm.define_global("Symbol", Value::Object(symbol_ctor), true);

    // Error constructors share Error.prototype.
    for name in [
        "Error",
        "TypeError",
        "ReferenceError",
        "RangeError",
        "SyntaxError",
    ] {
        let error_name = name.to_string();
        let constructor = vm.alloc_native(
            name,
            move |vm, _this, args| {
                let message = if args.is_empty() || args[0].is_undefined() {
                    String::new()
                } else {
                    vm.coerce_string(&args[0])?
                };
                Ok(vm.make_error(&error_name, &message))
            },
            true,
        );
        if let Some(object) = vm.heap.get_mut(constructor) {
            object.define_data(
                PropKey::string("prototype"),
                Value::Object(vm.error_proto),
                false,
                false,
                false,
            );
        }
        vm.define_global(name, Value::Object(constructor), true);
    }
}

// -------------------------------------------------------------------------
// Math
// -------------------------------------------------------------------------

fn unary_math(vm: &mut Vm, args: &[Value], func: impl Fn(f64) -> f64) -> Result<Value, VmError> {
    let number = vm.coerce_number(&arg(args, 0))?;
    Ok(Value::Number(func(number)))
}

fn install_math(vm: &mut Vm) {
    let math = vm.new_object();
    let Some(math_id) = math.as_object() else {
        return;
    };
    if let Some(object) = vm.heap.get_mut(math_id) {
        object.define_data_str(
            "PI",
            Value::Number(std::f64::consts::PI),
            false,
            false,
            false,
        );
        object.define_data_str("E", Value::Number(std::f64::consts::E), false, false, false);
    }
    define_method(vm, math_id, "abs", |vm, _t, args| {
        unary_math(vm, args, f64::abs)
    });
    define_method(vm, math_id, "floor", |vm, _t, args| {
        unary_math(vm, args, f64::floor)
    });
    define_method(vm, math_id, "ceil", |vm, _t, args| {
        unary_math(vm, args, f64::ceil)
    });
    define_method(vm, math_id, "trunc", |vm, _t, args| {
        unary_math(vm, args, f64::trunc)
    });
    define_method(vm, math_id, "sqrt", |vm, _t, args| {
        unary_math(vm, args, f64::sqrt)
    });
    define_method(vm, math_id, "log", |vm, _t, args| {
        unary_math(vm, args, f64::ln)
    });
    define_method(vm, math_id, "exp", |vm, _t, args| {
        unary_math(vm, args, f64::exp)
    });
    define_method(vm, math_id, "sin", |vm, _t, args| {
        unary_math(vm, args, f64::sin)
    });
    define_method(vm, math_id, "cos", |vm, _t, args| {
        unary_math(vm, args, f64::cos)
    });
    define_method(vm, math_id, "round", |vm, _t, args| {
        unary_math(vm, args, |x| {
            if x.is_nan() || x.is_infinite() || x == 0.0 {
                x
            } else {
                (x + 0.5).floor()
            }
        })
    });
    define_method(vm, math_id, "sign", |vm, _t, args| {
        unary_math(vm, args, |x| {
            if x.is_nan() || x == 0.0 {
                x
            } else if x > 0.0 {
                1.0
            } else {
                -1.0
            }
        })
    });
    define_method(vm, math_id, "pow", |vm, _t, args| {
        let base = vm.coerce_number(&arg(args, 0))?;
        let exponent = vm.coerce_number(&arg(args, 1))?;
        Ok(Value::Number(base.powf(exponent)))
    });
    define_method(vm, math_id, "min", |vm, _t, args| {
        let mut result = f64::INFINITY;
        for item in args {
            let number = vm.coerce_number(item)?;
            if number.is_nan() {
                return Ok(Value::Number(f64::NAN));
            }
            if number < result {
                result = number;
            }
        }
        Ok(Value::Number(result))
    });
    define_method(vm, math_id, "max", |vm, _t, args| {
        let mut result = f64::NEG_INFINITY;
        for item in args {
            let number = vm.coerce_number(item)?;
            if number.is_nan() {
                return Ok(Value::Number(f64::NAN));
            }
            if number > result {
                result = number;
            }
        }
        Ok(Value::Number(result))
    });
    vm.define_global("Math", math, true);
}

// -------------------------------------------------------------------------
// JSON
// -------------------------------------------------------------------------

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn write_json(
    vm: &mut Vm,
    value: &Value,
    out: &mut String,
    stack: &mut Vec<ObjId>,
) -> Result<bool, VmError> {
    match value {
        Value::Undefined => Ok(false),
        Value::Null => {
            out.push_str("null");
            Ok(true)
        }
        Value::Bool(true) => {
            out.push_str("true");
            Ok(true)
        }
        Value::Bool(false) => {
            out.push_str("false");
            Ok(true)
        }
        Value::Number(number) => {
            if number.is_finite() {
                out.push_str(&number_to_string(*number));
            } else {
                out.push_str("null");
            }
            Ok(true)
        }
        Value::String(text) => {
            out.push_str(&json_escape(text));
            Ok(true)
        }
        Value::Symbol(_) => Ok(false),
        Value::BigInt(_) => Err(vm.type_error("Do not know how to serialize a BigInt")),
        Value::Object(id) => {
            enum JsonKind {
                Omit,
                Date(f64),
                Array(Vec<Value>),
                Object(Vec<PropKey>),
            }
            let kind = match vm.heap.get(*id) {
                Some(object) => match &object.data {
                    ObjectData::Function(_)
                    | ObjectData::Native(_)
                    | ObjectData::Bound(_)
                    | ObjectData::PromiseResolver(_) => JsonKind::Omit,
                    ObjectData::Array(elements) => JsonKind::Array(elements.clone()),
                    ObjectData::Date(time) => JsonKind::Date(*time),
                    _ => JsonKind::Object(vm.own_property_keys(*id, true, false)?),
                },
                None => return Err(vm.type_error("invalid object reference")),
            };
            match kind {
                JsonKind::Omit => Ok(false),
                JsonKind::Date(time) => {
                    if time.is_finite() {
                        out.push_str(&json_escape(&date_regexp::date_to_iso_string(time)));
                    } else {
                        out.push_str("null");
                    }
                    Ok(true)
                }
                JsonKind::Array(elements) => {
                    if stack.contains(id) {
                        return Err(vm.type_error("Converting circular structure to JSON"));
                    }
                    if stack.len() >= 128 {
                        return Err(vm.range_error("Maximum call stack size exceeded"));
                    }
                    stack.push(*id);
                    out.push('[');
                    for (index, element) in elements.iter().enumerate() {
                        if index > 0 {
                            out.push(',');
                        }
                        if !write_json(vm, element, out, stack)? {
                            out.push_str("null");
                        }
                    }
                    out.push(']');
                    stack.pop();
                    Ok(true)
                }
                JsonKind::Object(keys) => {
                    if stack.contains(id) {
                        return Err(vm.type_error("Converting circular structure to JSON"));
                    }
                    if stack.len() >= 128 {
                        return Err(vm.range_error("Maximum call stack size exceeded"));
                    }
                    stack.push(*id);
                    out.push('{');
                    let mut first = true;
                    for key in keys {
                        let Some(name) = key.as_str() else {
                            continue;
                        };
                        let value = vm.get_prop_obj(*id, &key)?;
                        let mut piece = String::new();
                        if !write_json(vm, &value, &mut piece, stack)? {
                            continue;
                        }
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        out.push_str(&json_escape(name));
                        out.push(':');
                        out.push_str(&piece);
                    }
                    out.push('}');
                    stack.pop();
                    Ok(true)
                }
            }
        }
    }
}

fn json_stringify(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let value = arg(args, 0);
    let mut out = String::new();
    let mut stack = Vec::new();
    if write_json(vm, &value, &mut out, &mut stack)? {
        Ok(Value::string(out))
    } else {
        Ok(Value::Undefined)
    }
}

struct JsonReader {
    chars: Vec<char>,
    pos: usize,
}

impl JsonReader {
    fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
            pos: 0,
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.chars.get(self.pos) {
            if matches!(ch, ' ' | '\t' | '\n' | '\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_value(&mut self, vm: &mut Vm) -> Result<Value, VmError> {
        self.skip_whitespace();
        match self.peek() {
            Some('{') => self.parse_object(vm),
            Some('[') => self.parse_array(vm),
            Some('"') => Ok(Value::string(self.parse_string(vm)?)),
            Some('t') => {
                self.expect_literal("true", vm)?;
                Ok(Value::Bool(true))
            }
            Some('f') => {
                self.expect_literal("false", vm)?;
                Ok(Value::Bool(false))
            }
            Some('n') => {
                self.expect_literal("null", vm)?;
                Ok(Value::Null)
            }
            Some(ch) if ch == '-' || ch.is_ascii_digit() => self.parse_number(vm),
            _ => Err(vm.syntax_error("JSON.parse: unexpected token")),
        }
    }

    fn expect_literal(&mut self, literal: &str, vm: &mut Vm) -> Result<(), VmError> {
        for expected in literal.chars() {
            if self.bump() != Some(expected) {
                return Err(vm.syntax_error("JSON.parse: invalid literal"));
            }
        }
        Ok(())
    }

    fn parse_object(&mut self, vm: &mut Vm) -> Result<Value, VmError> {
        self.bump();
        let mut props = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(vm.new_object());
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some('"') {
                return Err(vm.syntax_error("JSON.parse: expected string key"));
            }
            let key = self.parse_string(vm)?;
            self.skip_whitespace();
            if self.bump() != Some(':') {
                return Err(vm.syntax_error("JSON.parse: expected ':'"));
            }
            let value = self.parse_value(vm)?;
            props.push((key, value));
            self.skip_whitespace();
            match self.bump() {
                Some(',') => continue,
                Some('}') => break,
                _ => return Err(vm.syntax_error("JSON.parse: expected ',' or '}'")),
            }
        }
        let object = vm.new_object();
        if let Some(id) = object.as_object() {
            for (key, value) in props {
                vm.set_prop_obj(id, &PropKey::string(key), value, false)?;
            }
        }
        Ok(object)
    }

    fn parse_array(&mut self, vm: &mut Vm) -> Result<Value, VmError> {
        self.bump();
        let mut elements = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(vm.new_array(elements));
        }
        loop {
            let value = self.parse_value(vm)?;
            elements.push(value);
            self.skip_whitespace();
            match self.bump() {
                Some(',') => continue,
                Some(']') => break,
                _ => return Err(vm.syntax_error("JSON.parse: expected ',' or ']'")),
            }
        }
        Ok(vm.new_array(elements))
    }

    fn parse_string(&mut self, vm: &mut Vm) -> Result<String, VmError> {
        if self.bump() != Some('"') {
            return Err(vm.syntax_error("JSON.parse: expected string"));
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(vm.syntax_error("JSON.parse: unterminated string"));
            };
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        return Err(vm.syntax_error("JSON.parse: unterminated escape"));
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let mut code = 0u32;
                            for _ in 0..4 {
                                let Some(digit_ch) = self.bump() else {
                                    return Err(
                                        vm.syntax_error("JSON.parse: invalid unicode escape")
                                    );
                                };
                                let Some(digit) = digit_ch.to_digit(16) else {
                                    return Err(
                                        vm.syntax_error("JSON.parse: invalid unicode escape")
                                    );
                                };
                                code = code * 16 + digit;
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(vm.syntax_error("JSON.parse: invalid escape")),
                    }
                }
                c if (c as u32) < 0x20 => {
                    return Err(vm.syntax_error("JSON.parse: control character in string"));
                }
                c => out.push(c),
            }
        }
    }

    fn parse_number(&mut self, vm: &mut Vm) -> Result<Value, VmError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        match self.peek() {
            Some('0') => {
                self.bump();
            }
            Some(ch) if ch.is_ascii_digit() => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.bump();
                }
            }
            _ => return Err(vm.syntax_error("JSON.parse: invalid number")),
        }
        if self.peek() == Some('.') {
            self.bump();
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(vm.syntax_error("JSON.parse: invalid number"));
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return Err(vm.syntax_error("JSON.parse: invalid number"));
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        match text.parse::<f64>() {
            Ok(number) => Ok(Value::Number(number)),
            Err(_) => Err(vm.syntax_error("JSON.parse: invalid number")),
        }
    }
}

fn json_parse(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let text = vm.coerce_string(&arg(args, 0))?;
    let mut reader = JsonReader::new(&text);
    let value = reader.parse_value(vm)?;
    reader.skip_whitespace();
    if reader.pos != reader.chars.len() {
        return Err(vm.syntax_error("JSON.parse: unexpected trailing characters"));
    }
    Ok(value)
}

fn install_json(vm: &mut Vm) {
    let json = vm.new_object();
    let Some(id) = json.as_object() else {
        return;
    };
    define_method(vm, id, "stringify", json_stringify);
    define_method(vm, id, "parse", json_parse);
    vm.define_global("JSON", json, true);
}

// -------------------------------------------------------------------------
// console / globals
// -------------------------------------------------------------------------

fn console_log(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let mut parts = Vec::with_capacity(args.len());
    for item in args {
        if let Value::Symbol(id) = item {
            parts.push(vm.symbol_to_string(*id));
        } else {
            parts.push(vm.coerce_string(item)?);
        }
    }
    vm.print_line(&parts.join(" "));
    Ok(Value::Undefined)
}

fn install_console(vm: &mut Vm) {
    let console = vm.new_object();
    let Some(id) = console.as_object() else {
        return;
    };
    define_method(vm, id, "log", console_log);
    define_method(vm, id, "info", console_log);
    define_method(vm, id, "warn", console_log);
    define_method(vm, id, "error", console_log);
    vm.define_global("console", console, true);
}

fn global_is_nan(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let number = vm.coerce_number(&arg(args, 0))?;
    Ok(Value::Bool(number.is_nan()))
}

fn global_is_finite(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let number = vm.coerce_number(&arg(args, 0))?;
    Ok(Value::Bool(number.is_finite()))
}

fn global_parse_int(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let text = vm.coerce_string(&arg(args, 0))?;
    let trimmed = text.trim_start();
    let (negative, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let radix_arg = arg(args, 1);
    let mut radix = if radix_arg.is_undefined() {
        0
    } else {
        let number = vm.coerce_number(&radix_arg)?;
        if number.is_nan() {
            0
        } else {
            number.trunc() as i64
        }
    };
    if radix != 0 && !(2..=36).contains(&radix) {
        return Ok(Value::Number(f64::NAN));
    }
    let mut digits = rest;
    if radix == 0 {
        if let Some(hex) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            radix = 16;
            digits = hex;
        } else {
            radix = 10;
        }
    } else if radix == 16
        && let Some(hex) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
    {
        digits = hex;
    }
    let radix = radix as u32;
    let mut value = 0.0_f64;
    let mut count = 0usize;
    for ch in digits.chars() {
        match ch.to_digit(radix) {
            Some(digit) => {
                value = value * f64::from(radix) + f64::from(digit);
                count += 1;
            }
            None => break,
        }
    }
    if count == 0 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(if negative { -value } else { value }))
}

fn global_parse_float(vm: &mut Vm, _this: Value, args: &[Value]) -> Result<Value, VmError> {
    let text = vm.coerce_string(&arg(args, 0))?;
    let trimmed = text.trim_start();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut pos = 0usize;
    if pos < chars.len() && (chars[pos] == '+' || chars[pos] == '-') {
        pos += 1;
    }
    let mut digits = 0usize;
    while pos < chars.len() && chars[pos].is_ascii_digit() {
        pos += 1;
        digits += 1;
    }
    if pos < chars.len() && chars[pos] == '.' {
        let dot = pos;
        pos += 1;
        let mut frac_digits = 0usize;
        while pos < chars.len() && chars[pos].is_ascii_digit() {
            pos += 1;
            frac_digits += 1;
        }
        if frac_digits == 0 && digits == 0 {
            pos = dot;
        } else {
            digits += frac_digits;
        }
    }
    if digits == 0 {
        if trimmed.starts_with("Infinity") || trimmed.starts_with("+Infinity") {
            return Ok(Value::Number(f64::INFINITY));
        }
        if trimmed.starts_with("-Infinity") {
            return Ok(Value::Number(f64::NEG_INFINITY));
        }
        return Ok(Value::Number(f64::NAN));
    }
    if pos < chars.len() && (chars[pos] == 'e' || chars[pos] == 'E') {
        let exp_start = pos;
        pos += 1;
        if pos < chars.len() && (chars[pos] == '+' || chars[pos] == '-') {
            pos += 1;
        }
        let mut exp_digits = 0usize;
        while pos < chars.len() && chars[pos].is_ascii_digit() {
            pos += 1;
            exp_digits += 1;
        }
        if exp_digits == 0 {
            pos = exp_start;
        }
    }
    let slice: String = chars[..pos].iter().collect();
    Ok(Value::Number(crate::value::string_to_number(&slice)))
}

fn install_globals(vm: &mut Vm) {
    vm.define_global("undefined", Value::Undefined, false);
    vm.define_global("NaN", Value::Number(f64::NAN), false);
    vm.define_global("Infinity", Value::Number(f64::INFINITY), false);
    let global = Value::Object(vm.global_env);
    vm.define_global("globalThis", global, true);
    vm.define_global_method("print", console_log);
    vm.define_global_method("isNaN", global_is_nan);
    vm.define_global_method("isFinite", global_is_finite);
    vm.define_global_method("parseInt", global_parse_int);
    vm.define_global_method("parseFloat", global_parse_float);
}
