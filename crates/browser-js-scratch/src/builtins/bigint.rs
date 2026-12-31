//! `BigInt` built-in (signed 128-bit supported range).

use crate::error::VmError;
use crate::value::{PropKey, Value};
use crate::vm::{Vm, bigint_as_int_n, bigint_as_uint_n, parse_bigint_string};

use super::{arg, define_method};

fn to_bigint(vm: &mut Vm, value: &Value) -> Result<i128, VmError> {
    match value {
        Value::BigInt(value) => Ok(*value),
        Value::Bool(value) => Ok(i128::from(*value)),
        Value::Number(number) => {
            if !number.is_finite() || number.fract() != 0.0 {
                return Err(vm.range_error(
                    "The number cannot be converted to a BigInt because it is not an integer",
                ));
            }
            if *number < i128::MIN as f64 || *number > i128::MAX as f64 {
                return Err(vm.range_error("BigInt result is out of supported range"));
            }
            Ok(*number as i128)
        }
        Value::String(text) => parse_bigint_string(text)
            .ok_or_else(|| vm.syntax_error("Cannot convert string to a BigInt")),
        Value::Null | Value::Undefined => {
            Err(vm.type_error("Cannot convert undefined or null to a BigInt"))
        }
        Value::Symbol(_) => Err(vm.type_error("Cannot convert a Symbol value to a BigInt")),
        Value::Object(_) => {
            let primitive = vm.coerce_primitive(value, false)?;
            to_bigint(vm, &primitive)
        }
    }
}

fn format_bigint_radix(value: i128, radix: u32) -> String {
    if radix == 10 {
        return value.to_string();
    }
    let negative = value < 0;
    let mut magnitude = value.unsigned_abs();
    if magnitude == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while magnitude > 0 {
        let digit = (magnitude % u128::from(radix)) as u32;
        digits.push(char::from_digit(digit, radix).unwrap_or('0'));
        magnitude /= u128::from(radix);
    }
    if negative {
        digits.push('-');
    }
    digits.iter().rev().collect()
}

fn parse_bits(vm: &mut Vm, value: &Value) -> Result<usize, VmError> {
    let number = vm.coerce_number(value)?;
    if number.is_nan() || number < 0.0 || !number.is_finite() {
        return Err(vm.range_error("Invalid bit count"));
    }
    let bits = number.trunc();
    if bits >= 128.0 {
        Ok(128)
    } else {
        Ok(bits as usize)
    }
}

pub(super) fn install(vm: &mut Vm) {
    let proto = vm.bigint_proto;
    define_method(vm, proto, "toString", |vm, this, args| {
        let Value::BigInt(value) = this else {
            return Err(vm.type_error("BigInt.prototype.toString requires a BigInt"));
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
        Ok(Value::string(format_bigint_radix(value, radix as u32)))
    });
    define_method(vm, proto, "valueOf", |_vm, this, _args| {
        if matches!(this, Value::BigInt(_)) {
            Ok(this)
        } else {
            Err(VmError::Fatal(crate::error::JsError::runtime(
                "TypeError",
                "BigInt.prototype.valueOf requires a BigInt",
            )))
        }
    });

    let constructor = vm.alloc_native(
        "BigInt",
        |vm, _this, args| {
            let value = arg(args, 0);
            let converted = to_bigint(vm, &value)?;
            Ok(Value::BigInt(converted))
        },
        false,
    );
    let as_int_n = vm.alloc_native(
        "asIntN",
        |vm, _this, args| {
            let bits = parse_bits(vm, &arg(args, 0))?;
            let value = arg(args, 1);
            let Value::BigInt(value) = value else {
                return Err(vm.type_error("BigInt.asIntN requires a BigInt"));
            };
            Ok(Value::BigInt(bigint_as_int_n(bits, value)?))
        },
        false,
    );
    let as_uint_n = vm.alloc_native(
        "asUintN",
        |vm, _this, args| {
            let bits = parse_bits(vm, &arg(args, 0))?;
            let value = arg(args, 1);
            let Value::BigInt(value) = value else {
                return Err(vm.type_error("BigInt.asUintN requires a BigInt"));
            };
            Ok(Value::BigInt(bigint_as_uint_n(bits, value)?))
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
            PropKey::string("asIntN"),
            Value::Object(as_int_n),
            true,
            false,
            true,
        );
        object.define_data(
            PropKey::string("asUintN"),
            Value::Object(as_uint_n),
            true,
            false,
            true,
        );
    }
    vm.define_global("BigInt", Value::Object(constructor), true);
}
