//! `Proxy` and `Reflect` built-ins.

use crate::error::VmError;
use crate::heap::{JsObject, ObjectData, ProxyData};
use crate::value::{ObjId, PropKey, Value};
use crate::vm::Vm;

use super::{arg, define_method};

fn require_object(vm: &mut Vm, value: &Value, what: &str) -> Result<ObjId, VmError> {
    value
        .as_object()
        .ok_or_else(|| vm.type_error(&format!("{what} must be an object")))
}

fn list_values(vm: &mut Vm, value: &Value) -> Result<Vec<Value>, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Argument list must be an object"));
    };
    let array = match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Array(elements) => Some(elements.clone()),
            _ => None,
        },
        None => None,
    };
    if let Some(elements) = array {
        return Ok(elements);
    }
    let length_value = vm.get_prop_value(value, "length")?;
    let length_number = vm.coerce_number(&length_value)?;
    let length = if length_number.is_finite() && length_number > 0.0 {
        (length_number.trunc() as usize).min(1_000_000)
    } else {
        0
    };
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        values.push(vm.get_prop_value(value, &index.to_string())?);
    }
    Ok(values)
}

fn keys_to_array(vm: &mut Vm, keys: Vec<PropKey>) -> Value {
    let values: Vec<Value> = keys
        .into_iter()
        .map(|key| match key {
            PropKey::Str(text) => Value::String(text),
            PropKey::Sym(id) => Value::Symbol(id),
        })
        .collect();
    vm.new_array(values)
}

pub(super) fn install(vm: &mut Vm) {
    install_proxy(vm);
    install_reflect(vm);
}

fn install_proxy(vm: &mut Vm) {
    let proxy_ctor = vm.alloc_native(
        "Proxy",
        |vm, _this, args| {
            let target = arg(args, 0);
            let handler = arg(args, 1);
            if !target.is_object() || !handler.is_object() {
                return Err(vm.type_error("Proxy target and handler must be objects"));
            }
            let id = vm.heap.alloc(JsObject {
                proto: Some(vm.object_proto),
                props: Vec::new(),
                data: ObjectData::Proxy(ProxyData {
                    target,
                    handler,
                    revoked: false,
                }),
            });
            Ok(Value::Object(id))
        },
        true,
    );
    let revocable = vm.alloc_native(
        "revocable",
        |vm, _this, args| {
            let target = arg(args, 0);
            let handler = arg(args, 1);
            if !target.is_object() || !handler.is_object() {
                return Err(vm.type_error("Proxy target and handler must be objects"));
            }
            let proxy_id = vm.heap.alloc(JsObject {
                proto: Some(vm.object_proto),
                props: Vec::new(),
                data: ObjectData::Proxy(ProxyData {
                    target,
                    handler,
                    revoked: false,
                }),
            });
            let revoke = vm.alloc_native(
                "revoke",
                move |vm, _this, _args| {
                    if let Some(object) = vm.heap.get_mut(proxy_id)
                        && let ObjectData::Proxy(proxy) = &mut object.data
                    {
                        proxy.revoked = true;
                    }
                    Ok(Value::Undefined)
                },
                false,
            );
            let result = vm.new_object();
            if let Some(result_id) = result.as_object() {
                vm.set_prop_obj(
                    result_id,
                    &PropKey::string("proxy"),
                    Value::Object(proxy_id),
                    false,
                )?;
                vm.set_prop_obj(
                    result_id,
                    &PropKey::string("revoke"),
                    Value::Object(revoke),
                    false,
                )?;
            }
            Ok(result)
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(proxy_ctor) {
        object.define_data(
            PropKey::string("revocable"),
            Value::Object(revocable),
            true,
            false,
            true,
        );
    }
    vm.define_global("Proxy", Value::Object(proxy_ctor), true);
}

fn install_reflect(vm: &mut Vm) {
    let reflect = vm.new_object();
    let Some(reflect_id) = reflect.as_object() else {
        return;
    };

    define_method(vm, reflect_id, "get", |vm, _this, args| {
        let target = arg(args, 0);
        let id = require_object(vm, &target, "Reflect.get target")?;
        let key = vm.coerce_property_key(&arg(args, 1))?;
        let receiver = if args.len() > 2 {
            args[2].clone()
        } else {
            target.clone()
        };
        vm.get_prop_with_receiver(id, &key, &receiver)
    });
    define_method(vm, reflect_id, "set", |vm, _this, args| {
        let target = arg(args, 0);
        let key = vm.coerce_property_key(&arg(args, 1))?;
        let value = arg(args, 2);
        let result = vm.reflect_set(&target, &key, value)?;
        Ok(Value::Bool(result))
    });
    define_method(vm, reflect_id, "has", |vm, _this, args| {
        let target = arg(args, 0);
        let id = require_object(vm, &target, "Reflect.has target")?;
        let key = vm.coerce_property_key(&arg(args, 1))?;
        Ok(Value::Bool(vm.has_property(id, &key)?))
    });
    define_method(vm, reflect_id, "deleteProperty", |vm, _this, args| {
        let target = arg(args, 0);
        let id = require_object(vm, &target, "Reflect.deleteProperty target")?;
        let key = vm.coerce_property_key(&arg(args, 1))?;
        Ok(Value::Bool(vm.delete_prop_obj(id, &key, false)?))
    });
    define_method(vm, reflect_id, "ownKeys", |vm, _this, args| {
        let target = arg(args, 0);
        let id = require_object(vm, &target, "Reflect.ownKeys target")?;
        let keys = vm.own_property_keys(id, false, true)?;
        Ok(keys_to_array(vm, keys))
    });
    define_method(vm, reflect_id, "apply", |vm, _this, args| {
        let target = arg(args, 0);
        if !vm.is_callable(&target) {
            return Err(vm.type_error("Reflect.apply target is not callable"));
        }
        let this_arg = arg(args, 1);
        let arguments = list_values(vm, &arg(args, 2))?;
        vm.call_value(target, this_arg, &arguments)
    });
    define_method(vm, reflect_id, "construct", |vm, _this, args| {
        let target = arg(args, 0);
        if !vm.is_callable(&target) {
            return Err(vm.type_error("Reflect.construct target is not a constructor"));
        }
        let arguments = list_values(vm, &arg(args, 1))?;
        vm.reflect_construct(target, &arguments)
    });
    define_method(vm, reflect_id, "getPrototypeOf", |vm, _this, args| {
        let target = arg(args, 0);
        let id = require_object(vm, &target, "Reflect.getPrototypeOf target")?;
        Ok(match vm.heap.get(id).and_then(|object| object.proto) {
            Some(proto) => Value::Object(proto),
            None => Value::Null,
        })
    });
    define_method(vm, reflect_id, "setPrototypeOf", |vm, _this, args| {
        let target = arg(args, 0);
        let id = require_object(vm, &target, "Reflect.setPrototypeOf target")?;
        let proto = match arg(args, 1) {
            Value::Null => None,
            Value::Object(proto) => Some(proto),
            _ => return Err(vm.type_error("Prototype must be an object or null")),
        };
        if let Some(object) = vm.heap.get_mut(id) {
            object.proto = proto;
        }
        Ok(Value::Bool(true))
    });
    vm.define_global("Reflect", reflect, true);
}
