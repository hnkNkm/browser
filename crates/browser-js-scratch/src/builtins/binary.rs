//! Binary data built-ins: `ArrayBuffer`, typed arrays, `DataView`,
//! `TextEncoder` and `TextDecoder`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::VmError;
use crate::heap::{DataViewData, JsObject, ObjectData, TextDecoderData, TypedArrayKind};
use crate::value::{ObjId, PropKey, Value, strict_eq};
use crate::vm::{SYMBOL_ITERATOR, Vm, to_int32, to_uint32};

use super::{arg, define_method, define_symbol_method, require_callback};

const MAX_BINARY_LENGTH: usize = 512 * 1024 * 1024;

type Getter = fn(&mut Vm, ObjId) -> Result<Value, VmError>;
type SharedBytes = Rc<RefCell<Vec<u8>>>;

fn to_index(vm: &mut Vm, value: &Value) -> Result<usize, VmError> {
    let number = vm.coerce_number(value)?;
    if number.is_nan() || number < 0.0 || !number.is_finite() {
        return Err(vm.range_error("Invalid index or length"));
    }
    let index = number.trunc();
    if index > usize::MAX as f64 {
        return Err(vm.range_error("Invalid index or length"));
    }
    Ok(index as usize)
}

fn to_integer(vm: &mut Vm, value: &Value) -> Result<i64, VmError> {
    let number = vm.coerce_number(value)?;
    if number.is_nan() {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(if number.is_sign_negative() {
            i64::MIN
        } else {
            i64::MAX
        });
    }
    Ok(number.trunc().clamp(i64::MIN as f64, i64::MAX as f64) as i64)
}

fn relative_index(index: i64, length: usize) -> usize {
    let len = length as i64;
    if index < 0 {
        (len + index).max(0) as usize
    } else {
        index.min(len) as usize
    }
}

fn require_array_buffer(vm: &mut Vm, value: &Value) -> Result<ObjId, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Method called on a non-ArrayBuffer"));
    };
    if !matches!(
        vm.heap.get(id),
        Some(object) if matches!(object.data, ObjectData::ArrayBuffer(_))
    ) {
        return Err(vm.type_error("Method called on a non-ArrayBuffer"));
    }
    Ok(id)
}

fn require_typed_array(vm: &mut Vm, value: &Value) -> Result<ObjId, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Method called on a non-typed-array"));
    };
    if vm.typed_array_info(id).is_none() {
        return Err(vm.type_error("Method called on a non-typed-array"));
    }
    Ok(id)
}

fn typed_length(vm: &Vm, id: ObjId) -> usize {
    match vm.typed_array_info(id) {
        Some((_, _, _, length, detached)) if !detached => length,
        _ => 0,
    }
}

fn typed_values(vm: &Vm, id: ObjId) -> Vec<Value> {
    let length = typed_length(vm, id);
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        values.push(vm.typed_array_get(id, index).unwrap_or(Value::Undefined));
    }
    values
}

fn collect_values(vm: &mut Vm, value: &Value) -> Result<Vec<Value>, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Value is not iterable"));
    };
    enum Kind {
        Array(Vec<Value>),
        Typed,
        Other,
    }
    let kind = match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::Array(elements) => Kind::Array(elements.clone()),
            ObjectData::TypedArray(_) => Kind::Typed,
            _ => Kind::Other,
        },
        None => Kind::Other,
    };
    match kind {
        Kind::Array(elements) => Ok(elements),
        Kind::Typed => Ok(typed_values(vm, id)),
        Kind::Other => {
            let iterator_method = vm.get_prop_value_key(value, &PropKey::Sym(SYMBOL_ITERATOR))?;
            if vm.is_callable(&iterator_method) {
                return vm.collect_iterable(value);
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
    }
}

fn make_bytes_typed_array(vm: &mut Vm, bytes: Vec<u8>) -> Result<Value, VmError> {
    let length = bytes.len();
    let buffer = vm.new_array_buffer(bytes);
    Ok(Value::Object(vm.new_typed_array_view(
        TypedArrayKind::Uint8,
        buffer,
        0,
        length,
    )?))
}

pub(super) fn install(vm: &mut Vm) {
    install_array_buffer(vm);
    install_typed_arrays(vm);
    install_data_view(vm);
    install_text_encoding(vm);
}

// -------------------------------------------------------------------------
// ArrayBuffer
// -------------------------------------------------------------------------

fn install_array_buffer(vm: &mut Vm) {
    let proto = vm.array_buffer_proto;
    let ctor = vm.alloc_native(
        "ArrayBuffer",
        |vm, _this, args| {
            let length = if args.is_empty() {
                0
            } else {
                to_index(vm, &args[0])?
            };
            if length > MAX_BINARY_LENGTH {
                return Err(vm.range_error("ArrayBuffer allocation is too large"));
            }
            Ok(Value::Object(vm.new_array_buffer(vec![0u8; length])))
        },
        true,
    );
    let is_view = vm.alloc_native(
        "isView",
        |vm, _this, args| {
            let is_view = arg(args, 0)
                .as_object()
                .map(|id| {
                    matches!(
                        vm.heap.get(id),
                        Some(object)
                            if matches!(
                                object.data,
                                ObjectData::TypedArray(_) | ObjectData::DataView(_)
                            )
                    )
                })
                .unwrap_or(false);
            Ok(Value::Bool(is_view))
        },
        false,
    );
    if let Some(object) = vm.heap.get_mut(ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
        object.define_data(
            PropKey::string("isView"),
            Value::Object(is_view),
            true,
            false,
            true,
        );
    }
    define_method(vm, proto, "slice", |vm, this, args| {
        let id = require_array_buffer(vm, &this)?;
        let bytes = vm.array_buffer_bytes(id)?;
        let len = bytes.borrow().len();
        let start = if args.is_empty() {
            0
        } else {
            relative_index(to_integer(vm, &args[0])?, len)
        };
        let end = if args.len() < 2 || args[1].is_undefined() {
            len
        } else {
            relative_index(to_integer(vm, &args[1])?, len)
        };
        let slice = if start < end {
            bytes.borrow()[start..end].to_vec()
        } else {
            Vec::new()
        };
        Ok(Value::Object(vm.new_array_buffer(slice)))
    });
    define_method(vm, proto, "transfer", |vm, this, args| {
        let id = require_array_buffer(vm, &this)?;
        let old = {
            let Some(object) = vm.heap.get_mut(id) else {
                return Err(vm.type_error("Invalid ArrayBuffer reference"));
            };
            let ObjectData::ArrayBuffer(data) = &mut object.data else {
                return Err(vm.type_error("Method called on a non-ArrayBuffer"));
            };
            if data.detached {
                return Err(vm.type_error("Cannot transfer a detached ArrayBuffer"));
            }
            data.detached = true;
            std::mem::take(&mut *data.bytes.borrow_mut())
        };
        let new_length = if args.is_empty() || args[0].is_undefined() {
            old.len()
        } else {
            to_index(vm, &args[0])?
        };
        if new_length > MAX_BINARY_LENGTH {
            return Err(vm.range_error("ArrayBuffer allocation is too large"));
        }
        let mut bytes = old;
        bytes.resize(new_length, 0);
        Ok(Value::Object(vm.new_array_buffer(bytes)))
    });
    let getter = vm.alloc_native(
        "get byteLength",
        |vm, this, _args| {
            let id = require_array_buffer(vm, &this)?;
            Ok(Value::Number(
                vm.array_buffer_byte_length(id).unwrap_or(0) as f64
            ))
        },
        false,
    );
    vm.define_accessor(
        proto,
        PropKey::string("byteLength"),
        Some(Value::Object(getter)),
        None,
        false,
    );
    vm.define_global("ArrayBuffer", Value::Object(ctor), true);
}

// -------------------------------------------------------------------------
// Typed arrays
// -------------------------------------------------------------------------

fn construct_typed_array(
    vm: &mut Vm,
    kind: TypedArrayKind,
    args: &[Value],
) -> Result<Value, VmError> {
    let first = arg(args, 0);
    match first {
        Value::Undefined => Ok(Value::Object(vm.new_typed_array(kind, 0)?)),
        Value::Number(_) => {
            let length = to_index(vm, &first)?;
            Ok(Value::Object(vm.new_typed_array(kind, length)?))
        }
        Value::Object(id) => {
            let is_buffer = matches!(
                vm.heap.get(id),
                Some(object) if matches!(object.data, ObjectData::ArrayBuffer(_))
            );
            if is_buffer {
                let size = kind.bytes_per_element();
                let offset = if args.len() > 1 && !args[1].is_undefined() {
                    to_index(vm, &args[1])?
                } else {
                    0
                };
                if offset % size != 0 {
                    return Err(vm.range_error("start offset must be a multiple of element size"));
                }
                let buffer_length = vm.array_buffer_byte_length(id).unwrap_or(0);
                let explicit_length = args.len() > 2 && !args[2].is_undefined();
                if !explicit_length && offset == 0 && !buffer_length.is_multiple_of(size) {
                    return Err(vm.range_error(
                        "Byte length of the ArrayBuffer is not a multiple of element size",
                    ));
                }
                let length = if explicit_length {
                    to_index(vm, &args[2])?
                } else if offset <= buffer_length {
                    (buffer_length - offset) / size
                } else {
                    0
                };
                Ok(Value::Object(
                    vm.new_typed_array_view(kind, id, offset, length)?,
                ))
            } else {
                let values = collect_values(vm, &first)?;
                Ok(Value::Object(
                    vm.new_typed_array_from_values(kind, &values)?,
                ))
            }
        }
        _ => Ok(Value::Object(vm.new_typed_array(kind, 0)?)),
    }
}

fn install_typed_arrays(vm: &mut Vm) {
    let proto = vm.typed_array_proto;
    install_typed_array_methods(vm, proto);
    for kind in TypedArrayKind::ALL {
        let kind_proto = vm
            .typed_array_protos
            .get(kind.index())
            .copied()
            .unwrap_or(proto);
        let name = kind.name();
        let ctor = vm.alloc_native(
            name,
            move |vm, _this, args| construct_typed_array(vm, kind, args),
            true,
        );
        let from_fn = vm.alloc_native(
            "from",
            move |vm, _this, args| {
                let source = arg(args, 0);
                let values = collect_values(vm, &source)?;
                let mapper = arg(args, 1);
                let mapped = if mapper.is_undefined() {
                    values
                } else {
                    require_callback(vm, &mapper, "TypedArray.from mapper is not a function")?;
                    let this_arg = arg(args, 2);
                    let mut out = Vec::with_capacity(values.len());
                    for (index, value) in values.into_iter().enumerate() {
                        out.push(vm.call_value(
                            mapper.clone(),
                            this_arg.clone(),
                            &[value, Value::Number(index as f64)],
                        )?);
                    }
                    out
                };
                Ok(Value::Object(
                    vm.new_typed_array_from_values(kind, &mapped)?,
                ))
            },
            false,
        );
        let of_fn = vm.alloc_native(
            "of",
            move |vm, _this, args| Ok(Value::Object(vm.new_typed_array_from_values(kind, args)?)),
            false,
        );
        if let Some(object) = vm.heap.get_mut(ctor) {
            object.define_data(
                PropKey::string("prototype"),
                Value::Object(kind_proto),
                false,
                false,
                false,
            );
            object.define_data(
                PropKey::string("BYTES_PER_ELEMENT"),
                Value::Number(kind.bytes_per_element() as f64),
                false,
                false,
                false,
            );
            object.define_data(
                PropKey::string("from"),
                Value::Object(from_fn),
                true,
                false,
                true,
            );
            object.define_data(
                PropKey::string("of"),
                Value::Object(of_fn),
                true,
                false,
                true,
            );
        }
        if let Some(object) = vm.heap.get_mut(kind_proto) {
            object.define_data(
                PropKey::string("BYTES_PER_ELEMENT"),
                Value::Number(kind.bytes_per_element() as f64),
                false,
                false,
                false,
            );
            object.define_data(
                PropKey::string("constructor"),
                Value::Object(ctor),
                true,
                false,
                true,
            );
        }
        vm.define_global(name, Value::Object(ctor), true);
    }
}

fn install_typed_array_methods(vm: &mut Vm, proto: ObjId) {
    let getters: [(&str, Getter); 4] = [
        (
            "buffer",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                let Some((_, buffer, _, _, _)) = vm.typed_array_info(id) else {
                    return Err(vm.type_error("Method called on a non-typed-array"));
                };
                Ok(Value::Object(buffer))
            },
        ),
        (
            "byteLength",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                let Some((kind, _, _, length, detached)) = vm.typed_array_info(id) else {
                    return Err(vm.type_error("Method called on a non-typed-array"));
                };
                Ok(Value::Number(if detached {
                    0.0
                } else {
                    (length * kind.bytes_per_element()) as f64
                }))
            },
        ),
        (
            "byteOffset",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                let Some((_, _, offset, _, detached)) = vm.typed_array_info(id) else {
                    return Err(vm.type_error("Method called on a non-typed-array"));
                };
                Ok(Value::Number(if detached { 0.0 } else { offset as f64 }))
            },
        ),
        (
            "length",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                if vm.typed_array_info(id).is_none() {
                    return Err(vm.type_error("Method called on a non-typed-array"));
                }
                Ok(Value::Number(typed_length(vm, id) as f64))
            },
        ),
    ];
    for (name, getter) in getters {
        let native = vm.alloc_native(
            &format!("get {name}"),
            move |vm, this, _args| {
                let id = require_typed_array(vm, &this)?;
                getter(vm, id)
            },
            false,
        );
        vm.define_accessor(
            proto,
            PropKey::string(name),
            Some(Value::Object(native)),
            None,
            false,
        );
    }

    define_method(vm, proto, "set", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let source = collect_values(vm, &arg(args, 0))?;
        let offset = if args.len() > 1 && !args[1].is_undefined() {
            to_index(vm, &args[1])?
        } else {
            0
        };
        let length = typed_length(vm, id);
        if offset + source.len() > length {
            return Err(vm.range_error("Typed array set source is too large"));
        }
        for (index, value) in source.into_iter().enumerate() {
            let number = vm.coerce_number(&value)?;
            vm.typed_array_write(id, offset + index, number);
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "subarray", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let Some((kind, buffer, byte_offset, length, _)) = vm.typed_array_info(id) else {
            return Err(vm.type_error("Method called on a non-typed-array"));
        };
        let start = if args.is_empty() {
            0
        } else {
            relative_index(to_integer(vm, &args[0])?, length)
        };
        let end = if args.len() < 2 || args[1].is_undefined() {
            length
        } else {
            relative_index(to_integer(vm, &args[1])?, length)
        };
        let new_length = end.saturating_sub(start);
        let new_offset = byte_offset + start * kind.bytes_per_element();
        Ok(Value::Object(vm.new_typed_array_view(
            kind, buffer, new_offset, new_length,
        )?))
    });
    define_method(vm, proto, "slice", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let Some((kind, _, _, length, _)) = vm.typed_array_info(id) else {
            return Err(vm.type_error("Method called on a non-typed-array"));
        };
        let start = if args.is_empty() {
            0
        } else {
            relative_index(to_integer(vm, &args[0])?, length)
        };
        let end = if args.len() < 2 || args[1].is_undefined() {
            length
        } else {
            relative_index(to_integer(vm, &args[1])?, length)
        };
        let mut values = Vec::new();
        for index in start..end.max(start) {
            values.push(
                vm.typed_array_get(id, index)
                    .unwrap_or(Value::Number(f64::NAN)),
            );
        }
        Ok(Value::Object(
            vm.new_typed_array_from_values(kind, &values)?,
        ))
    });
    define_method(vm, proto, "fill", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let value = vm.coerce_number(&arg(args, 0))?;
        let length = typed_length(vm, id);
        let start = if args.len() > 1 && !args[1].is_undefined() {
            relative_index(to_integer(vm, &args[1])?, length)
        } else {
            0
        };
        let end = if args.len() > 2 && !args[2].is_undefined() {
            relative_index(to_integer(vm, &args[2])?, length)
        } else {
            length
        };
        for index in start..end.max(start) {
            vm.typed_array_write(id, index, value);
        }
        Ok(this)
    });
    define_method(vm, proto, "at", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let length = typed_length(vm, id) as i64;
        let index = to_integer(vm, &arg(args, 0))?;
        let resolved = if index < 0 { length + index } else { index };
        if resolved < 0 || resolved >= length {
            return Ok(Value::Undefined);
        }
        Ok(vm
            .typed_array_get(id, resolved as usize)
            .unwrap_or(Value::Undefined))
    });
    define_method(vm, proto, "join", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let separator = if args.is_empty() || args[0].is_undefined() {
            ",".to_string()
        } else {
            vm.coerce_string(&args[0])?
        };
        let values = typed_values(vm, id);
        let mut parts = Vec::with_capacity(values.len());
        for value in values {
            if value.is_nullish() {
                parts.push(String::new());
            } else {
                parts.push(vm.coerce_string(&value)?);
            }
        }
        Ok(Value::string(parts.join(&separator)))
    });
    define_method(vm, proto, "toString", |vm, this, _args| {
        let id = require_typed_array(vm, &this)?;
        let values = typed_values(vm, id);
        let mut parts = Vec::with_capacity(values.len());
        for value in values {
            parts.push(vm.coerce_string(&value)?);
        }
        Ok(Value::string(parts.join(",")))
    });
    define_method(vm, proto, "indexOf", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let search = arg(args, 0);
        let length = typed_length(vm, id);
        let from = if args.len() > 1 && !args[1].is_undefined() {
            let index = to_integer(vm, &args[1])?;
            if index < 0 {
                (length as i64 + index).max(0) as usize
            } else {
                index.min(length as i64) as usize
            }
        } else {
            0
        };
        for index in from..length {
            if let Some(value) = vm.typed_array_get(id, index)
                && strict_eq(&value, &search)
            {
                return Ok(Value::Number(index as f64));
            }
        }
        Ok(Value::Number(-1.0))
    });
    define_method(vm, proto, "includes", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let search = arg(args, 0);
        let search_number = vm.coerce_number(&search)?;
        let length = typed_length(vm, id);
        let from = if args.len() > 1 && !args[1].is_undefined() {
            let index = to_integer(vm, &args[1])?;
            if index < 0 {
                (length as i64 + index).max(0) as usize
            } else {
                index.min(length as i64) as usize
            }
        } else {
            0
        };
        for index in from..length {
            if let Some(Value::Number(value)) = vm.typed_array_get(id, index)
                && (value == search_number || (value.is_nan() && search_number.is_nan()))
            {
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });
    define_method(vm, proto, "forEach", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(vm, &callback, "callback is not a function")?;
        let this_arg = arg(args, 1);
        let values = typed_values(vm, id);
        for (index, value) in values.into_iter().enumerate() {
            vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value, Value::Number(index as f64), this.clone()],
            )?;
        }
        Ok(Value::Undefined)
    });
    define_method(vm, proto, "map", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let Some((kind, _, _, length, _)) = vm.typed_array_info(id) else {
            return Err(vm.type_error("Method called on a non-typed-array"));
        };
        let callback = arg(args, 0);
        require_callback(vm, &callback, "callback is not a function")?;
        let this_arg = arg(args, 1);
        let values = typed_values(vm, id);
        let result = vm.new_typed_array(kind, length)?;
        for (index, value) in values.into_iter().enumerate() {
            let mapped = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value, Value::Number(index as f64), this.clone()],
            )?;
            let number = vm.coerce_number(&mapped)?;
            vm.typed_array_write(result, index, number);
        }
        Ok(Value::Object(result))
    });
    define_method(vm, proto, "filter", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let Some((kind, _, _, _, _)) = vm.typed_array_info(id) else {
            return Err(vm.type_error("Method called on a non-typed-array"));
        };
        let callback = arg(args, 0);
        require_callback(vm, &callback, "callback is not a function")?;
        let this_arg = arg(args, 1);
        let values = typed_values(vm, id);
        let mut kept = Vec::new();
        for (index, value) in values.into_iter().enumerate() {
            let keep = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value.clone(), Value::Number(index as f64), this.clone()],
            )?;
            if keep.truthy() {
                kept.push(value);
            }
        }
        Ok(Value::Object(vm.new_typed_array_from_values(kind, &kept)?))
    });
    define_method(vm, proto, "reduce", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(vm, &callback, "callback is not a function")?;
        let values = typed_values(vm, id);
        let (mut accumulator, start) = if args.len() >= 2 {
            (args[1].clone(), 0)
        } else {
            let Some(first) = values.first().cloned() else {
                return Err(vm.type_error("Reduce of empty array with no initial value"));
            };
            (first, 1)
        };
        for (index, value) in values.into_iter().enumerate().skip(start) {
            accumulator = vm.call_value(
                callback.clone(),
                Value::Undefined,
                &[
                    accumulator,
                    value,
                    Value::Number(index as f64),
                    this.clone(),
                ],
            )?;
        }
        Ok(accumulator)
    });
    define_method(vm, proto, "some", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(vm, &callback, "callback is not a function")?;
        let this_arg = arg(args, 1);
        let values = typed_values(vm, id);
        for (index, value) in values.into_iter().enumerate() {
            let matched = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value, Value::Number(index as f64), this.clone()],
            )?;
            if matched.truthy() {
                return Ok(Value::Bool(true));
            }
        }
        Ok(Value::Bool(false))
    });
    define_method(vm, proto, "every", |vm, this, args| {
        let id = require_typed_array(vm, &this)?;
        let callback = arg(args, 0);
        require_callback(vm, &callback, "callback is not a function")?;
        let this_arg = arg(args, 1);
        let values = typed_values(vm, id);
        for (index, value) in values.into_iter().enumerate() {
            let matched = vm.call_value(
                callback.clone(),
                this_arg.clone(),
                &[value, Value::Number(index as f64), this.clone()],
            )?;
            if !matched.truthy() {
                return Ok(Value::Bool(false));
            }
        }
        Ok(Value::Bool(true))
    });
    define_method(vm, proto, "reverse", |vm, this, _args| {
        let id = require_typed_array(vm, &this)?;
        let length = typed_length(vm, id);
        for index in 0..length / 2 {
            let other = length - 1 - index;
            let a = vm.typed_array_get(id, index);
            let b = vm.typed_array_get(id, other);
            if let (Some(Value::Number(a)), Some(Value::Number(b))) = (a, b) {
                vm.typed_array_write(id, index, b);
                vm.typed_array_write(id, other, a);
            }
        }
        Ok(this)
    });
    define_method(vm, proto, "values", |vm, this, _args| {
        let id = require_typed_array(vm, &this)?;
        let array = vm.new_array(typed_values(vm, id));
        let Some(array_id) = array.as_object() else {
            return Ok(Value::Undefined);
        };
        Ok(vm.new_iterator(
            crate::heap::IteratorSource::Object(array_id),
            crate::heap::IteratorKind::ArrayValues,
        ))
    });
    define_method(vm, proto, "keys", |vm, this, _args| {
        let id = require_typed_array(vm, &this)?;
        let length = typed_length(vm, id);
        let keys: Vec<Value> = (0..length).map(|i| Value::Number(i as f64)).collect();
        let array = vm.new_array(keys);
        let Some(array_id) = array.as_object() else {
            return Ok(Value::Undefined);
        };
        Ok(vm.new_iterator(
            crate::heap::IteratorSource::Object(array_id),
            crate::heap::IteratorKind::ArrayValues,
        ))
    });
    define_method(vm, proto, "entries", |vm, this, _args| {
        let id = require_typed_array(vm, &this)?;
        let length = typed_length(vm, id);
        let mut entries = Vec::with_capacity(length);
        for index in 0..length {
            let value = vm.typed_array_get(id, index).unwrap_or(Value::Undefined);
            entries.push(vm.new_array(vec![Value::Number(index as f64), value]));
        }
        let array = vm.new_array(entries);
        let Some(array_id) = array.as_object() else {
            return Ok(Value::Undefined);
        };
        Ok(vm.new_iterator(
            crate::heap::IteratorSource::Object(array_id),
            crate::heap::IteratorKind::ArrayValues,
        ))
    });
    define_symbol_method(
        vm,
        proto,
        SYMBOL_ITERATOR,
        "[Symbol.iterator]",
        |vm, this, _args| {
            let id = require_typed_array(vm, &this)?;
            let array = vm.new_array(typed_values(vm, id));
            let Some(array_id) = array.as_object() else {
                return Ok(Value::Undefined);
            };
            Ok(vm.new_iterator(
                crate::heap::IteratorSource::Object(array_id),
                crate::heap::IteratorKind::ArrayValues,
            ))
        },
    );
}

// -------------------------------------------------------------------------
// DataView
// -------------------------------------------------------------------------

fn require_data_view(vm: &mut Vm, value: &Value) -> Result<ObjId, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Method called on a non-DataView"));
    };
    if vm.data_view_info(id).is_none() {
        return Err(vm.type_error("Method called on a non-DataView"));
    }
    Ok(id)
}

fn data_view_slice(
    vm: &mut Vm,
    this: &Value,
    offset_value: &Value,
    size: usize,
) -> Result<(SharedBytes, usize), VmError> {
    let id = require_data_view(vm, this)?;
    let Some((buffer, base, length, detached)) = vm.data_view_info(id) else {
        return Err(vm.type_error("Method called on a non-DataView"));
    };
    if detached {
        return Err(vm.type_error("Cannot perform operation on a detached DataView"));
    }
    let offset = to_index(vm, offset_value)?;
    if offset + size > length {
        return Err(vm.range_error("Offset is outside the bounds of the DataView"));
    }
    let bytes = vm.array_buffer_bytes(buffer)?;
    Ok((bytes, base + offset))
}

fn read_number(
    vm: &mut Vm,
    this: &Value,
    offset_value: &Value,
    size: usize,
    decode: impl Fn(&[u8]) -> f64,
) -> Result<Value, VmError> {
    let (bytes, start) = data_view_slice(vm, this, offset_value, size)?;
    let borrow = bytes.borrow();
    let Some(slice) = borrow.get(start..start + size) else {
        return Err(vm.range_error("Offset is outside the bounds of the DataView"));
    };
    Ok(Value::Number(decode(slice)))
}

fn write_number(
    vm: &mut Vm,
    this: &Value,
    offset_value: &Value,
    size: usize,
    number: f64,
    encode: impl Fn(f64, &mut [u8]),
) -> Result<Value, VmError> {
    let (bytes, start) = data_view_slice(vm, this, offset_value, size)?;
    let mut borrow = bytes.borrow_mut();
    let Some(slice) = borrow.get_mut(start..start + size) else {
        return Err(vm.range_error("Offset is outside the bounds of the DataView"));
    };
    encode(number, slice);
    Ok(Value::Undefined)
}

fn install_data_view(vm: &mut Vm) {
    let proto = vm.data_view_proto;
    let ctor = vm.alloc_native(
        "DataView",
        move |vm, _this, args| {
            let buffer_value = arg(args, 0);
            let Some(buffer) = buffer_value.as_object() else {
                return Err(vm.type_error("DataView requires an ArrayBuffer"));
            };
            if !matches!(
                vm.heap.get(buffer),
                Some(object) if matches!(object.data, ObjectData::ArrayBuffer(_))
            ) {
                return Err(vm.type_error("DataView requires an ArrayBuffer"));
            }
            let _ = vm.array_buffer_bytes(buffer)?;
            let buffer_length = vm.array_buffer_byte_length(buffer).unwrap_or(0);
            let offset = if args.len() > 1 && !args[1].is_undefined() {
                to_index(vm, &args[1])?
            } else {
                0
            };
            if offset > buffer_length {
                return Err(vm.range_error("DataView offset is out of bounds"));
            }
            let length = if args.len() > 2 && !args[2].is_undefined() {
                to_index(vm, &args[2])?
            } else {
                buffer_length - offset
            };
            if offset + length > buffer_length {
                return Err(vm.range_error("DataView length is out of bounds"));
            }
            let id = vm.heap.alloc(JsObject {
                proto: Some(proto),
                props: Vec::new(),
                data: ObjectData::DataView(DataViewData {
                    buffer,
                    byte_offset: offset,
                    byte_length: length,
                }),
            });
            Ok(Value::Object(id))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(proto),
            false,
            false,
            false,
        );
    }
    let getters: [(&str, Getter); 3] = [
        (
            "buffer",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                let Some((buffer, _, _, _)) = vm.data_view_info(id) else {
                    return Err(vm.type_error("Method called on a non-DataView"));
                };
                Ok(Value::Object(buffer))
            },
        ),
        (
            "byteLength",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                let Some((_, _, length, detached)) = vm.data_view_info(id) else {
                    return Err(vm.type_error("Method called on a non-DataView"));
                };
                Ok(Value::Number(if detached { 0.0 } else { length as f64 }))
            },
        ),
        (
            "byteOffset",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                let Some((_, offset, _, detached)) = vm.data_view_info(id) else {
                    return Err(vm.type_error("Method called on a non-DataView"));
                };
                Ok(Value::Number(if detached { 0.0 } else { offset as f64 }))
            },
        ),
    ];
    for (name, getter) in getters {
        let native = vm.alloc_native(
            &format!("get {name}"),
            move |vm, this, _args| {
                let id = require_data_view(vm, &this)?;
                getter(vm, id)
            },
            false,
        );
        vm.define_accessor(
            proto,
            PropKey::string(name),
            Some(Value::Object(native)),
            None,
            false,
        );
    }
    define_method(vm, proto, "getInt8", |vm, this, args| {
        read_number(vm, &this, &arg(args, 0), 1, |b| b[0] as i8 as f64)
    });
    define_method(vm, proto, "getUint8", |vm, this, args| {
        read_number(vm, &this, &arg(args, 0), 1, |b| f64::from(b[0]))
    });
    define_method(vm, proto, "getInt16", |vm, this, args| {
        let little = arg(args, 1).truthy();
        read_number(vm, &this, &arg(args, 0), 2, move |b| {
            let bytes = [b[0], b[1]];
            f64::from(if little {
                i16::from_le_bytes(bytes)
            } else {
                i16::from_be_bytes(bytes)
            })
        })
    });
    define_method(vm, proto, "getUint16", |vm, this, args| {
        let little = arg(args, 1).truthy();
        read_number(vm, &this, &arg(args, 0), 2, move |b| {
            let bytes = [b[0], b[1]];
            f64::from(if little {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            })
        })
    });
    define_method(vm, proto, "getInt32", |vm, this, args| {
        let little = arg(args, 1).truthy();
        read_number(vm, &this, &arg(args, 0), 4, move |b| {
            let bytes = [b[0], b[1], b[2], b[3]];
            f64::from(if little {
                i32::from_le_bytes(bytes)
            } else {
                i32::from_be_bytes(bytes)
            })
        })
    });
    define_method(vm, proto, "getUint32", |vm, this, args| {
        let little = arg(args, 1).truthy();
        read_number(vm, &this, &arg(args, 0), 4, move |b| {
            let bytes = [b[0], b[1], b[2], b[3]];
            f64::from(if little {
                u32::from_le_bytes(bytes)
            } else {
                u32::from_be_bytes(bytes)
            })
        })
    });
    define_method(vm, proto, "getFloat32", |vm, this, args| {
        let little = arg(args, 1).truthy();
        read_number(vm, &this, &arg(args, 0), 4, move |b| {
            let bytes = [b[0], b[1], b[2], b[3]];
            f64::from(if little {
                f32::from_le_bytes(bytes)
            } else {
                f32::from_be_bytes(bytes)
            })
        })
    });
    define_method(vm, proto, "getFloat64", |vm, this, args| {
        let little = arg(args, 1).truthy();
        read_number(vm, &this, &arg(args, 0), 8, move |b| {
            let bytes = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
            if little {
                f64::from_le_bytes(bytes)
            } else {
                f64::from_be_bytes(bytes)
            }
        })
    });
    define_method(vm, proto, "setInt8", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        write_number(vm, &this, &arg(args, 0), 1, number, |v, b| {
            b[0] = to_int32(v) as i8 as u8;
        })
    });
    define_method(vm, proto, "setUint8", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        write_number(vm, &this, &arg(args, 0), 1, number, |v, b| {
            b[0] = to_uint32(v) as u8;
        })
    });
    define_method(vm, proto, "setInt16", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        let little = arg(args, 2).truthy();
        write_number(vm, &this, &arg(args, 0), 2, number, move |v, b| {
            let bytes = (to_int32(v) as i16).to_le_bytes();
            if little {
                b[..2].copy_from_slice(&bytes);
            } else {
                b[..2].copy_from_slice(&bytes.into_iter().rev().collect::<Vec<_>>());
            }
        })
    });
    define_method(vm, proto, "setUint16", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        let little = arg(args, 2).truthy();
        write_number(vm, &this, &arg(args, 0), 2, number, move |v, b| {
            let bytes = (to_uint32(v) as u16).to_le_bytes();
            if little {
                b[..2].copy_from_slice(&bytes);
            } else {
                b[..2].copy_from_slice(&bytes.into_iter().rev().collect::<Vec<_>>());
            }
        })
    });
    define_method(vm, proto, "setInt32", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        let little = arg(args, 2).truthy();
        write_number(vm, &this, &arg(args, 0), 4, number, move |v, b| {
            let bytes = to_int32(v).to_le_bytes();
            if little {
                b[..4].copy_from_slice(&bytes);
            } else {
                b[..4].copy_from_slice(&bytes.into_iter().rev().collect::<Vec<_>>());
            }
        })
    });
    define_method(vm, proto, "setUint32", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        let little = arg(args, 2).truthy();
        write_number(vm, &this, &arg(args, 0), 4, number, move |v, b| {
            let bytes = to_uint32(v).to_le_bytes();
            if little {
                b[..4].copy_from_slice(&bytes);
            } else {
                b[..4].copy_from_slice(&bytes.into_iter().rev().collect::<Vec<_>>());
            }
        })
    });
    define_method(vm, proto, "setFloat32", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        let little = arg(args, 2).truthy();
        write_number(vm, &this, &arg(args, 0), 4, number, move |v, b| {
            let bytes = (v as f32).to_le_bytes();
            if little {
                b[..4].copy_from_slice(&bytes);
            } else {
                b[..4].copy_from_slice(&bytes.into_iter().rev().collect::<Vec<_>>());
            }
        })
    });
    define_method(vm, proto, "setFloat64", |vm, this, args| {
        let number = vm.coerce_number(&arg(args, 1))?;
        let little = arg(args, 2).truthy();
        write_number(vm, &this, &arg(args, 0), 8, number, move |v, b| {
            let bytes = v.to_le_bytes();
            if little {
                b[..8].copy_from_slice(&bytes);
            } else {
                b[..8].copy_from_slice(&bytes.into_iter().rev().collect::<Vec<_>>());
            }
        })
    });
    vm.define_global("DataView", Value::Object(ctor), true);
}

// -------------------------------------------------------------------------
// TextEncoder / TextDecoder
// -------------------------------------------------------------------------

fn value_bytes(vm: &mut Vm, value: &Value) -> Result<Vec<u8>, VmError> {
    let Some(id) = value.as_object() else {
        return Err(vm.type_error("Expected an ArrayBuffer or view"));
    };
    enum Source {
        Buffer,
        TypedArray,
        DataView,
        Other,
    }
    let source = match vm.heap.get(id) {
        Some(object) => match &object.data {
            ObjectData::ArrayBuffer(_) => Source::Buffer,
            ObjectData::TypedArray(_) => Source::TypedArray,
            ObjectData::DataView(_) => Source::DataView,
            _ => Source::Other,
        },
        None => Source::Other,
    };
    match source {
        Source::Buffer => {
            if let Some(object) = vm.heap.get(id)
                && let ObjectData::ArrayBuffer(data) = &object.data
            {
                if data.detached {
                    return Ok(Vec::new());
                }
                return Ok(data.bytes.borrow().clone());
            }
            Ok(Vec::new())
        }
        Source::TypedArray => {
            let Some((kind, buffer, offset, length, detached)) = vm.typed_array_info(id) else {
                return Ok(Vec::new());
            };
            if detached {
                return Ok(Vec::new());
            }
            let byte_length = length * kind.bytes_per_element();
            let bytes = vm.array_buffer_bytes(buffer)?;
            let borrow = bytes.borrow();
            Ok(borrow
                .get(offset..offset + byte_length)
                .map(<[u8]>::to_vec)
                .unwrap_or_default())
        }
        Source::DataView => {
            let Some((buffer, offset, length, detached)) = vm.data_view_info(id) else {
                return Ok(Vec::new());
            };
            if detached {
                return Ok(Vec::new());
            }
            let bytes = vm.array_buffer_bytes(buffer)?;
            let borrow = bytes.borrow();
            Ok(borrow
                .get(offset..offset + length)
                .map(<[u8]>::to_vec)
                .unwrap_or_default())
        }
        Source::Other => Err(vm.type_error("Expected an ArrayBuffer or view")),
    }
}

fn utf8_incomplete_tail(bytes: &[u8]) -> usize {
    let start = bytes.len().saturating_sub(3);
    for index in start..bytes.len() {
        let byte = bytes[index];
        let needed = if byte < 0x80 {
            1
        } else if (0xC2..=0xDF).contains(&byte) {
            2
        } else if (0xE0..=0xEF).contains(&byte) {
            3
        } else if (0xF0..=0xF4).contains(&byte) {
            4
        } else {
            0
        };
        if needed > 1 && index + needed > bytes.len() {
            return bytes.len() - index;
        }
    }
    0
}

fn install_text_encoding(vm: &mut Vm) {
    // TextEncoder
    let encoder_proto = vm.text_encoder_proto;
    let encoder_ctor = vm.alloc_native(
        "TextEncoder",
        |vm, _this, _args| Ok(vm.new_object_with_proto(vm.text_encoder_proto)),
        true,
    );
    if let Some(object) = vm.heap.get_mut(encoder_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(encoder_proto),
            false,
            false,
            false,
        );
    }
    let encoding_getter = vm.alloc_native(
        "get encoding",
        |_vm, _this, _args| Ok(Value::string("utf-8")),
        false,
    );
    vm.define_accessor(
        encoder_proto,
        PropKey::string("encoding"),
        Some(Value::Object(encoding_getter)),
        None,
        false,
    );
    define_method(vm, encoder_proto, "encode", |vm, _this, args| {
        let input = if args.is_empty() {
            String::new()
        } else {
            vm.coerce_string(&args[0])?
        };
        make_bytes_typed_array(vm, input.into_bytes())
    });
    define_method(vm, encoder_proto, "encodeInto", |vm, _this, args| {
        let input = vm.coerce_string(&arg(args, 0))?;
        let destination = arg(args, 1);
        let dest_id = require_typed_array(vm, &destination)?;
        let Some((kind, _, offset, length, detached)) = vm.typed_array_info(dest_id) else {
            return Err(vm.type_error("encodeInto destination must be a Uint8Array"));
        };
        if kind != TypedArrayKind::Uint8 || detached {
            return Err(vm.type_error("encodeInto destination must be a Uint8Array"));
        }
        let mut written = 0usize;
        let mut read = 0usize;
        let mut buffer = [0u8; 4];
        for ch in input.chars() {
            let encoded = ch.encode_utf8(&mut buffer).as_bytes();
            if written + encoded.len() > length {
                break;
            }
            for (index, byte) in encoded.iter().enumerate() {
                let Some((_, buffer_id, _, _, _)) = vm.typed_array_info(dest_id) else {
                    break;
                };
                let Some(buffer_object) = vm.heap.get_mut(buffer_id) else {
                    break;
                };
                if let ObjectData::ArrayBuffer(data) = &mut buffer_object.data {
                    let mut bytes = data.bytes.borrow_mut();
                    let position = offset + written + index;
                    if let Some(slot) = bytes.get_mut(position) {
                        *slot = *byte;
                    }
                }
            }
            written += encoded.len();
            read += 1;
        }
        let result = vm.new_object();
        if let Some(result_id) = result.as_object() {
            vm.set_prop_obj(
                result_id,
                &PropKey::string("read"),
                Value::Number(read as f64),
                false,
            )?;
            vm.set_prop_obj(
                result_id,
                &PropKey::string("written"),
                Value::Number(written as f64),
                false,
            )?;
        }
        Ok(result)
    });
    vm.define_global("TextEncoder", Value::Object(encoder_ctor), true);

    // TextDecoder
    let decoder_proto = vm.text_decoder_proto;
    let decoder_ctor = vm.alloc_native(
        "TextDecoder",
        move |vm, _this, args| {
            let label = if args.is_empty() || args[0].is_undefined() {
                "utf-8".to_string()
            } else {
                vm.coerce_string(&args[0])?.to_ascii_lowercase()
            };
            if !matches!(label.as_str(), "utf-8" | "utf8" | "unicode-1-1-utf-8") {
                return Err(vm.range_error("Unsupported TextDecoder encoding"));
            }
            let options = arg(args, 1);
            let fatal = if options.is_object() {
                vm.get_prop_value(&options, "fatal")?.truthy()
            } else {
                false
            };
            let ignore_bom = if options.is_object() {
                vm.get_prop_value(&options, "ignoreBOM")?.truthy()
            } else {
                false
            };
            let id = vm.heap.alloc(JsObject {
                proto: Some(decoder_proto),
                props: Vec::new(),
                data: ObjectData::TextDecoder(TextDecoderData {
                    encoding: Rc::from("utf-8"),
                    fatal,
                    ignore_bom,
                    pending: Vec::new(),
                }),
            });
            Ok(Value::Object(id))
        },
        true,
    );
    if let Some(object) = vm.heap.get_mut(decoder_ctor) {
        object.define_data(
            PropKey::string("prototype"),
            Value::Object(decoder_proto),
            false,
            false,
            false,
        );
    }
    let decoder_getters: [(&str, Getter); 3] = [
        (
            "encoding",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                match vm.heap.get(id) {
                    Some(object) => match &object.data {
                        ObjectData::TextDecoder(data) => Ok(Value::string(data.encoding.as_ref())),
                        _ => Err(vm.type_error("Method called on a non-TextDecoder")),
                    },
                    None => Err(vm.type_error("Method called on a non-TextDecoder")),
                }
            },
        ),
        (
            "fatal",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                match vm.heap.get(id) {
                    Some(object) => match &object.data {
                        ObjectData::TextDecoder(data) => Ok(Value::Bool(data.fatal)),
                        _ => Err(vm.type_error("Method called on a non-TextDecoder")),
                    },
                    None => Err(vm.type_error("Method called on a non-TextDecoder")),
                }
            },
        ),
        (
            "ignoreBOM",
            |vm: &mut Vm, id: ObjId| -> Result<Value, VmError> {
                match vm.heap.get(id) {
                    Some(object) => match &object.data {
                        ObjectData::TextDecoder(data) => Ok(Value::Bool(data.ignore_bom)),
                        _ => Err(vm.type_error("Method called on a non-TextDecoder")),
                    },
                    None => Err(vm.type_error("Method called on a non-TextDecoder")),
                }
            },
        ),
    ];
    for (name, getter) in decoder_getters {
        let native = vm.alloc_native(
            &format!("get {name}"),
            move |vm, this, _args| {
                let Some(id) = this.as_object() else {
                    return Err(vm.type_error("Method called on a non-TextDecoder"));
                };
                getter(vm, id)
            },
            false,
        );
        vm.define_accessor(
            decoder_proto,
            PropKey::string(name),
            Some(Value::Object(native)),
            None,
            false,
        );
    }
    define_method(vm, decoder_proto, "decode", |vm, this, args| {
        let Some(id) = this.as_object() else {
            return Err(vm.type_error("Method called on a non-TextDecoder"));
        };
        let (fatal, ignore_bom, mut pending) = match vm.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::TextDecoder(data) => {
                    (data.fatal, data.ignore_bom, data.pending.clone())
                }
                _ => return Err(vm.type_error("Method called on a non-TextDecoder")),
            },
            None => return Err(vm.type_error("Method called on a non-TextDecoder")),
        };
        let input = arg(args, 0);
        let stream = if args.len() > 1 && args[1].is_object() {
            vm.get_prop_value(&args[1], "stream")?.truthy()
        } else {
            false
        };
        let mut bytes = pending.clone();
        if !input.is_undefined() {
            bytes.extend(value_bytes(vm, &input)?);
        }
        pending.clear();
        if stream {
            let tail = utf8_incomplete_tail(&bytes);
            let split = bytes.len() - tail;
            pending.extend(&bytes[split..]);
            bytes.truncate(split);
        }
        if !ignore_bom && bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            bytes.drain(..3);
        }
        let decoded = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_error) if fatal => {
                return Err(vm.type_error("The encoded data was not valid for encoding utf-8"));
            }
            Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        };
        if let Some(object) = vm.heap.get_mut(id)
            && let ObjectData::TextDecoder(data) = &mut object.data
        {
            data.pending = pending;
        }
        Ok(Value::string(decoded))
    });
    vm.define_global("TextDecoder", Value::Object(decoder_ctor), true);
}
