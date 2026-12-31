//! `WeakMap` and `WeakSet` built-ins.
//!
//! Keys must be objects. Garbage collection uses conservative semantics:
//! entries keep their keys and values alive while the weak collection itself
//! is reachable (documented in README).

use crate::error::VmError;
use crate::heap::{JsObject, ObjectData};
use crate::value::{ObjId, PropKey, Value};
use crate::vm::Vm;

use super::{arg, define_method};

fn require_weak_map(vm: &mut Vm, this: &Value) -> Result<ObjId, VmError> {
    let Some(id) = this.as_object() else {
        return Err(vm.type_error("WeakMap method called on a non-WeakMap"));
    };
    if !matches!(
        vm.heap.get(id),
        Some(object) if matches!(object.data, ObjectData::WeakMap(_))
    ) {
        return Err(vm.type_error("WeakMap method called on a non-WeakMap"));
    }
    Ok(id)
}

fn require_weak_set(vm: &mut Vm, this: &Value) -> Result<ObjId, VmError> {
    let Some(id) = this.as_object() else {
        return Err(vm.type_error("WeakSet method called on a non-WeakSet"));
    };
    if !matches!(
        vm.heap.get(id),
        Some(object) if matches!(object.data, ObjectData::WeakSet(_))
    ) {
        return Err(vm.type_error("WeakSet method called on a non-WeakSet"));
    }
    Ok(id)
}

fn entry_pair(vm: &mut Vm, entry: &Value) -> Result<(Value, Value), VmError> {
    if !entry.is_object() {
        return Err(vm.type_error("Iterator value is not an entry object"));
    }
    let key = vm.get_prop_value(entry, "0")?;
    let value = vm.get_prop_value(entry, "1")?;
    Ok((key, value))
}

pub(super) fn install(vm: &mut Vm) {
    let weakmap_proto = vm.weakmap_proto;
    let weakmap_ctor = vm.alloc_native(
        "WeakMap",
        |vm, _this, args| {
            let id = vm.heap.alloc(JsObject {
                proto: Some(vm.weakmap_proto),
                props: Vec::new(),
                data: ObjectData::WeakMap(Vec::new()),
            });
            let iterable = arg(args, 0);
            if !iterable.is_nullish() {
                let entries = vm.collect_iterable(&iterable)?;
                for entry in entries {
                    let (key, value) = entry_pair(vm, &entry)?;
                    let Some(key_id) = key.as_object() else {
                        return Err(vm.type_error("WeakMap keys must be objects"));
                    };
                    if let Some(object) = vm.heap.get_mut(id)
                        && let ObjectData::WeakMap(entries) = &mut object.data
                    {
                        if let Some(slot) =
                            entries.iter_mut().find(|(existing, _)| *existing == key_id)
                        {
                            slot.1 = value;
                        } else {
                            entries.push((key_id, value));
                        }
                    }
                }
            }
            Ok(Value::Object(id))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(weakmap_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(weakmap_proto),
            false,
            false,
            false,
        );
    }
    define_method(vm, weakmap_proto, "get", |vm, this, args| {
        let id = require_weak_map(vm, &this)?;
        let Some(key) = arg(args, 0).as_object() else {
            return Ok(Value::Undefined);
        };
        let value = match vm.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::WeakMap(entries) => entries
                    .iter()
                    .find(|(existing, _)| *existing == key)
                    .map(|(_, value)| value.clone())
                    .unwrap_or(Value::Undefined),
                _ => Value::Undefined,
            },
            None => Value::Undefined,
        };
        Ok(value)
    });
    define_method(vm, weakmap_proto, "set", |vm, this, args| {
        let id = require_weak_map(vm, &this)?;
        let key_value = arg(args, 0);
        let Some(key) = key_value.as_object() else {
            return Err(vm.type_error("WeakMap keys must be objects"));
        };
        let value = arg(args, 1);
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::WeakMap(entries) = &mut object.data
        {
            if let Some(slot) = entries.iter_mut().find(|(existing, _)| *existing == key) {
                slot.1 = value;
            } else {
                entries.push((key, value));
            }
        }
        Ok(this)
    });
    define_method(vm, weakmap_proto, "has", |vm, this, args| {
        let id = require_weak_map(vm, &this)?;
        let Some(key) = arg(args, 0).as_object() else {
            return Ok(Value::Bool(false));
        };
        let has = match vm.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::WeakMap(entries) => {
                    entries.iter().any(|(existing, _)| *existing == key)
                }
                _ => false,
            },
            None => false,
        };
        Ok(Value::Bool(has))
    });
    define_method(vm, weakmap_proto, "delete", |vm, this, args| {
        let id = require_weak_map(vm, &this)?;
        let Some(key) = arg(args, 0).as_object() else {
            return Ok(Value::Bool(false));
        };
        let removed = match vm.heap.get_mut(id) {
            Some(object) => match &mut object.data {
                ObjectData::WeakMap(entries) => {
                    if let Some(index) = entries.iter().position(|(existing, _)| *existing == key) {
                        entries.remove(index);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            },
            None => false,
        };
        Ok(Value::Bool(removed))
    });
    vm.define_global("WeakMap", Value::Object(weakmap_ctor), true);

    let weakset_proto = vm.weakset_proto;
    let weakset_ctor = vm.alloc_native(
        "WeakSet",
        |vm, _this, args| {
            let id = vm.heap.alloc(JsObject {
                proto: Some(vm.weakset_proto),
                props: Vec::new(),
                data: ObjectData::WeakSet(Vec::new()),
            });
            let iterable = arg(args, 0);
            if !iterable.is_nullish() {
                let values = vm.collect_iterable(&iterable)?;
                for value in values {
                    let Some(key) = value.as_object() else {
                        return Err(vm.type_error("WeakSet values must be objects"));
                    };
                    if let Some(object) = vm.heap.get_mut(id)
                        && let ObjectData::WeakSet(entries) = &mut object.data
                        && !entries.contains(&key)
                    {
                        entries.push(key);
                    }
                }
            }
            Ok(Value::Object(id))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(weakset_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(weakset_proto),
            false,
            false,
            false,
        );
    }
    define_method(vm, weakset_proto, "add", |vm, this, args| {
        let id = require_weak_set(vm, &this)?;
        let Some(key) = arg(args, 0).as_object() else {
            return Err(vm.type_error("WeakSet values must be objects"));
        };
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::WeakSet(entries) = &mut object.data
            && !entries.contains(&key)
        {
            entries.push(key);
        }
        Ok(this)
    });
    define_method(vm, weakset_proto, "has", |vm, this, args| {
        let id = require_weak_set(vm, &this)?;
        let Some(key) = arg(args, 0).as_object() else {
            return Ok(Value::Bool(false));
        };
        let has = match vm.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::WeakSet(entries) => entries.contains(&key),
                _ => false,
            },
            None => false,
        };
        Ok(Value::Bool(has))
    });
    define_method(vm, weakset_proto, "delete", |vm, this, args| {
        let id = require_weak_set(vm, &this)?;
        let Some(key) = arg(args, 0).as_object() else {
            return Ok(Value::Bool(false));
        };
        let removed = match vm.heap.get_mut(id) {
            Some(object) => match &mut object.data {
                ObjectData::WeakSet(entries) => {
                    if let Some(index) = entries.iter().position(|existing| *existing == key) {
                        entries.remove(index);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            },
            None => false,
        };
        Ok(Value::Bool(removed))
    });
    vm.define_global("WeakSet", Value::Object(weakset_ctor), true);
}
