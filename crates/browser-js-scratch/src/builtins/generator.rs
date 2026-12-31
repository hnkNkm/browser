//! Generator prototype methods (`next`, `return`, `throw`).

use crate::error::VmError;
use crate::heap::ObjectData;
use crate::value::{ObjId, Value};
use crate::vm::{GeneratorResume, SYMBOL_ASYNC_ITERATOR, SYMBOL_ITERATOR, Vm};

use super::{arg, define_method, define_symbol_method};

fn require_generator(vm: &mut Vm, this: &Value) -> Result<ObjId, VmError> {
    let Some(id) = this.as_object() else {
        return Err(vm.type_error("Generator method called on a non-generator"));
    };
    match vm.heap.get(id) {
        Some(object) if matches!(object.data, ObjectData::Generator(_)) => Ok(id),
        _ => Err(vm.type_error("Generator method called on a non-generator")),
    }
}

pub(super) fn install(vm: &mut Vm) {
    let proto = vm.generator_proto;
    define_method(vm, proto, "next", |vm, this, args| {
        let id = require_generator(vm, &this)?;
        vm.resume_generator(id, GeneratorResume::Next, arg(args, 0))
    });
    define_method(vm, proto, "return", |vm, this, args| {
        let id = require_generator(vm, &this)?;
        vm.resume_generator(id, GeneratorResume::Return, arg(args, 0))
    });
    define_method(vm, proto, "throw", |vm, this, args| {
        let id = require_generator(vm, &this)?;
        vm.resume_generator(id, GeneratorResume::Throw, arg(args, 0))
    });
    define_symbol_method(
        vm,
        proto,
        SYMBOL_ITERATOR,
        "[Symbol.iterator]",
        |_vm, this, _args| Ok(this),
    );

    let async_proto = vm.async_generator_proto;
    define_method(vm, async_proto, "next", |vm, this, args| {
        let id = require_generator(vm, &this)?;
        vm.async_generator_resume(id, GeneratorResume::Next, arg(args, 0))
    });
    define_method(vm, async_proto, "return", |vm, this, args| {
        let id = require_generator(vm, &this)?;
        vm.async_generator_resume(id, GeneratorResume::Return, arg(args, 0))
    });
    define_method(vm, async_proto, "throw", |vm, this, args| {
        let id = require_generator(vm, &this)?;
        vm.async_generator_resume(id, GeneratorResume::Throw, arg(args, 0))
    });
    define_symbol_method(
        vm,
        async_proto,
        SYMBOL_ASYNC_ITERATOR,
        "[Symbol.asyncIterator]",
        |_vm, this, _args| Ok(this),
    );
}
