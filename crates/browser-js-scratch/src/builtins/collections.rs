//! `Map`, `Set` and the built-in iterator protocol.

use crate::error::VmError;
use crate::heap::{IteratorKind, IteratorSource, JsObject, ObjectData};
use crate::value::{ObjId, PropKey, Value};
use crate::vm::{SYMBOL_ITERATOR, Vm};

use super::{arg, define_method, define_symbol_method, require_callback, same_value_zero};

pub(super) fn install(vm: &mut Vm) {
    install_iterator_prototype(vm);
    install_map(vm);
    install_set(vm);
}

// -------------------------------------------------------------------------
// Iterator prototype
// -------------------------------------------------------------------------

fn iterator_next_value(vm: &mut Vm, this: &Value) -> Result<Value, VmError> {
    let Some(id) = this.as_object() else {
        return Err(vm.type_error("Iterator.prototype.next called on a non-iterator"));
    };
    let (source, kind, index) = match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Iterator(data) => (data.source.clone(), data.kind, data.index),
            _ => return Err(vm.type_error("Iterator.prototype.next called on a non-iterator")),
        },
        None => return Err(vm.type_error("invalid iterator reference")),
    };
    enum Item {
        Array(Vec<Value>),
        Map(Vec<(Value, Value)>),
        Set(Vec<Value>),
        String(String),
    }
    let item = match &source {
        IteratorSource::Object(target) => match vm.heap.get(*target) {
            Some(object) => match &object.data {
                ObjectData::Array(elements) => Item::Array(elements.clone()),
                ObjectData::Map(entries) => Item::Map(entries.clone()),
                ObjectData::Set(values) => Item::Set(values.clone()),
                _ => Item::Array(Vec::new()),
            },
            None => Item::Array(Vec::new()),
        },
        IteratorSource::String(text) => Item::String(text.to_string()),
    };
    let len = match &item {
        Item::Array(elements) => elements.len(),
        Item::Map(entries) => entries.len(),
        Item::Set(values) => values.len(),
        Item::String(text) => text.chars().count(),
    };
    let done = index >= len;
    let value = if done {
        Value::Undefined
    } else {
        match (&item, kind) {
            (Item::Array(elements), IteratorKind::ArrayValues) => {
                elements.get(index).cloned().unwrap_or(Value::Undefined)
            }
            (Item::Array(elements), IteratorKind::ArrayEntries) => {
                let element = elements.get(index).cloned().unwrap_or(Value::Undefined);
                vm.new_array(vec![Value::Number(index as f64), element])
            }
            (Item::Map(entries), IteratorKind::MapEntries) => {
                let (key, value) = entries
                    .get(index)
                    .cloned()
                    .unwrap_or((Value::Undefined, Value::Undefined));
                vm.new_array(vec![key, value])
            }
            (Item::Map(entries), IteratorKind::MapKeys) => entries
                .get(index)
                .map(|(key, _)| key.clone())
                .unwrap_or(Value::Undefined),
            (Item::Map(entries), IteratorKind::MapValues) => entries
                .get(index)
                .map(|(_, value)| value.clone())
                .unwrap_or(Value::Undefined),
            (Item::Set(values), IteratorKind::SetValues) => {
                values.get(index).cloned().unwrap_or(Value::Undefined)
            }
            (Item::Set(values), IteratorKind::SetEntries) => {
                let value = values.get(index).cloned().unwrap_or(Value::Undefined);
                vm.new_array(vec![value.clone(), value])
            }
            (Item::String(text), IteratorKind::StringValues) => text
                .chars()
                .nth(index)
                .map(|ch| Value::string(ch.to_string()))
                .unwrap_or(Value::Undefined),
            _ => Value::Undefined,
        }
    };
    if !done
        && let Some(object) = vm.heap.get_mut(id)
        && let ObjectData::Iterator(data) = &mut object.data
    {
        data.index = index + 1;
    }
    let result = vm.new_object();
    if let Some(result_id) = result.as_object() {
        vm.set_prop_obj(result_id, &PropKey::string("value"), value, false)?;
        vm.set_prop_obj(
            result_id,
            &PropKey::string("done"),
            Value::Bool(done),
            false,
        )?;
    }
    Ok(result)
}

fn install_iterator_prototype(vm: &mut Vm) {
    let proto = vm.iterator_proto;
    define_method(vm, proto, "next", |vm, this, _args| {
        iterator_next_value(vm, &this)
    });
    define_symbol_method(
        vm,
        proto,
        SYMBOL_ITERATOR,
        "[Symbol.iterator]",
        |_vm, this, _args| Ok(this),
    );
}

// -------------------------------------------------------------------------
// Map
// -------------------------------------------------------------------------

fn require_map(vm: &mut Vm, this: &Value) -> Result<ObjId, VmError> {
    let id = this.as_object();
    let ok = id
        .map(|id| matches!(vm.heap.get(id), Some(o) if matches!(o.data, ObjectData::Map(_))))
        .unwrap_or(false);
    match id {
        Some(id) if ok => Ok(id),
        _ => Err(vm.type_error("Map.prototype method called on a non-Map")),
    }
}

fn map_entries(vm: &Vm, id: ObjId) -> Vec<(Value, Value)> {
    match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Map(entries) => entries.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

fn map_set(vm: &mut Vm, id: ObjId, key: Value, value: Value) {
    if let Some(object) = vm.heap.get_mut(id)
        && let ObjectData::Map(entries) = &mut object.data
    {
        if let Some(entry) = entries
            .iter_mut()
            .find(|(existing, _)| same_value_zero(existing, &key))
        {
            entry.1 = value;
        } else {
            entries.push((key, value));
        }
    }
}

fn entry_pair(vm: &mut Vm, entry: &Value) -> Result<(Value, Value), VmError> {
    if !entry.is_object() {
        return Err(vm.type_error("Iterator value is not an entry object"));
    }
    let key = vm.get_prop_value(entry, "0")?;
    let value = vm.get_prop_value(entry, "1")?;
    Ok((key, value))
}

fn install_map(vm: &mut Vm) {
    let proto = vm.map_proto;
    define_method(vm, proto, "set", |vm, this, args| {
        let id = require_map(vm, &this)?;
        map_set(vm, id, arg(args, 0), arg(args, 1));
        Ok(this)
    });
    define_method(vm, proto, "get", |vm, this, args| {
        let id = require_map(vm, &this)?;
        let key = arg(args, 0);
        let entries = map_entries(vm, id);
        Ok(entries
            .into_iter()
            .find(|(existing, _)| same_value_zero(existing, &key))
            .map(|(_, value)| value)
            .unwrap_or(Value::Undefined))
    });
    define_method(vm, proto, "has", |vm, this, args| {
        let id = require_map(vm, &this)?;
        let key = arg(args, 0);
        let entries = map_entries(vm, id);
        Ok(Value::Bool(
            entries
                .iter()
                .any(|(existing, _)| same_value_zero(existing, &key)),
        ))
    });
    define_method(vm, proto, "delete", |vm, this, args| {
        let id = require_map(vm, &this)?;
        let key = arg(args, 0);
        let mut removed = false;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Map(entries) = &mut object.data
            && let Some(index) = entries
                .iter()
                .position(|(existing, _)| same_value_zero(existing, &key))
        {
            entries.remove(index);
            removed = true;
        }
        Ok(Value::Bool(removed))
    });
    define_method(vm, proto, "clear", |vm, this, _args| {
        let id = require_map(vm, &this)?;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Map(entries) = &mut object.data
        {
            entries.clear();
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "forEach", |vm, this, args| {
        let id = require_map(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Map.prototype.forEach callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let entries = map_entries(vm, id);
        for (key, value) in entries {
            vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value, key, this.clone()],
            )?;
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "keys", |vm, this, _args| {
        let id = require_map(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::MapKeys))
    });
    define_method(vm, proto, "values", |vm, this, _args| {
        let id = require_map(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::MapValues))
    });
    define_method(vm, proto, "entries", |vm, this, _args| {
        let id = require_map(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::MapEntries))
    });
    define_symbol_method(vm, proto, SYMBOL_ITERATOR, "entries", |vm, this, _args| {
        let id = require_map(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::MapEntries))
    });

    let constructor = vm.alloc_native(
        "Map",
        |vm, _this, args| {
            let id = vm.heap.alloc(JsObject {
                proto: Some(vm.map_proto),
                props: Vec::new(),
                data: ObjectData::Map(Vec::new()),
            });
            let iterable = arg(args, 0);
            if !iterable.is_nullish() {
                let entries = vm.collect_iterable(&iterable)?;
                for entry in entries {
                    let (key, value) = entry_pair(vm, &entry)?;
                    map_set(vm, id, key, value);
                }
            }
            Ok(Value::Object(id))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
    }
    vm.define_global("Map", Value::Object(constructor), true);
}

// -------------------------------------------------------------------------
// Set
// -------------------------------------------------------------------------

fn require_set(vm: &mut Vm, this: &Value) -> Result<ObjId, VmError> {
    let id = this.as_object();
    let ok = id
        .map(|id| matches!(vm.heap.get(id), Some(o) if matches!(o.data, ObjectData::Set(_))))
        .unwrap_or(false);
    match id {
        Some(id) if ok => Ok(id),
        _ => Err(vm.type_error("Set.prototype method called on a non-Set")),
    }
}

fn set_values(vm: &Vm, id: ObjId) -> Vec<Value> {
    match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Set(values) => values.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

fn set_add(vm: &mut Vm, id: ObjId, value: Value) {
    if let Some(object) = vm.heap.get_mut(id)
        && let ObjectData::Set(values) = &mut object.data
        && !values
            .iter()
            .any(|existing| same_value_zero(existing, &value))
    {
        values.push(value);
    }
}

fn install_set(vm: &mut Vm) {
    let proto = vm.set_proto;
    define_method(vm, proto, "add", |vm, this, args| {
        let id = require_set(vm, &this)?;
        set_add(vm, id, arg(args, 0));
        Ok(this)
    });
    define_method(vm, proto, "has", |vm, this, args| {
        let id = require_set(vm, &this)?;
        let value = arg(args, 0);
        let values = set_values(vm, id);
        Ok(Value::Bool(
            values
                .iter()
                .any(|existing| same_value_zero(existing, &value)),
        ))
    });
    define_method(vm, proto, "delete", |vm, this, args| {
        let id = require_set(vm, &this)?;
        let value = arg(args, 0);
        let mut removed = false;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Set(values) = &mut object.data
            && let Some(index) = values
                .iter()
                .position(|existing| same_value_zero(existing, &value))
        {
            values.remove(index);
            removed = true;
        }
        Ok(Value::Bool(removed))
    });
    define_method(vm, proto, "clear", |vm, this, _args| {
        let id = require_set(vm, &this)?;
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::Set(values) = &mut object.data
        {
            values.clear();
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "forEach", |vm, this, args| {
        let id = require_set(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(
            vm,
            &callback,
            "Set.prototype.forEach callback is not a function",
        )?;
        let this_arg = arg(args, 1);
        let values = set_values(vm, id);
        for value in values {
            vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value.clone(), value, this.clone()],
            )?;
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "values", |vm, this, _args| {
        let id = require_set(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::SetValues))
    });
    define_method(vm, proto, "keys", |vm, this, _args| {
        let id = require_set(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::SetValues))
    });
    define_method(vm, proto, "entries", |vm, this, _args| {
        let id = require_set(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::SetEntries))
    });
    define_symbol_method(vm, proto, SYMBOL_ITERATOR, "values", |vm, this, _args| {
        let id = require_set(vm, &this)?;
        Ok(vm.new_iterator(IteratorSource::Object(id), IteratorKind::SetValues))
    });

    let constructor = vm.alloc_native(
        "Set",
        |vm, _this, args| {
            let id = vm.heap.alloc(JsObject {
                proto: Some(vm.set_proto),
                props: Vec::new(),
                data: ObjectData::Set(Vec::new()),
            });
            let iterable = arg(args, 0);
            if !iterable.is_nullish() {
                let values = vm.collect_iterable(&iterable)?;
                for value in values {
                    set_add(vm, id, value);
                }
            }
            Ok(Value::Object(id))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(constructor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
    }
    vm.define_global("Set", Value::Object(constructor), true);
}
