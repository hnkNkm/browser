//! Stack-machine virtual machine, object model operations and GC roots.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::ast::{ImportedBinding, Module};
use crate::bytecode::{Chunk, FunctionProto, Op};
use crate::compiler::compile_module;
use crate::error::{JsError, StackFrame, VmError};
use crate::heap::{
    ArrayBufferData, AsyncGenRequest, AsyncResumeData, Binding, FunctionData, GeneratorData,
    GeneratorState, Heap, IteratorData, IteratorKind, IteratorSource, JsObject, NativeFn,
    ObjectData, PromiseData, PromiseReaction, PromiseState, PropValue, Property, RegExpData,
    TypedArrayData, TypedArrayKind,
};
use crate::regex;
use crate::runtime::LoadedModule;
use crate::value::{
    ObjId, PropKey, Value, bigint_to_string, number_to_string, parse_array_index,
    primitive_property_key, strict_eq, string_to_number,
};

/// Maximum number of nested JavaScript calls before a RangeError is raised.
pub(crate) const MAX_CALL_DEPTH: usize = 512;

/// Maximum nesting of native-to-JavaScript re-entrant calls (bounds Rust stack use).
pub(crate) const MAX_NATIVE_DEPTH: usize = 8;

/// Well-known symbol ids.
pub(crate) const SYMBOL_ITERATOR: u32 = 0;
pub(crate) const SYMBOL_TO_STRING_TAG: u32 = 1;
pub(crate) const SYMBOL_TO_PRIMITIVE: u32 = 2;
pub(crate) const SYMBOL_HAS_INSTANCE: u32 = 3;
pub(crate) const SYMBOL_ASYNC_ITERATOR: u32 = 4;

const ARGS_BINDING: &str = "\0args";
const HOME_BINDING: &str = "\0home";

type PrintCallback = Box<dyn FnMut(&str)>;

pub(crate) struct Frame {
    pub chunk: Rc<Chunk>,
    pub ip: usize,
    pub env: ObjId,
    pub base: usize,
    pub handlers: Vec<Handler>,
    pub construct: Option<Value>,
    pub strict: bool,
    pub function_name: Rc<str>,
    pub is_generator: bool,
    pub is_async: bool,
    pub async_promise: Option<ObjId>,
    pub generator: Option<ObjId>,
    pub pending_throw: Option<Value>,
}

#[derive(Clone)]
pub(crate) struct Handler {
    pub catch_ip: usize,
    pub stack_len: usize,
    pub env: ObjId,
}

/// Saved execution state of a suspended generator or async function.
#[derive(Clone)]
pub(crate) struct FrameSnapshot {
    pub chunk: Rc<Chunk>,
    pub ip: usize,
    pub env: ObjId,
    pub handlers: Vec<Handler>,
    pub strict: bool,
    pub function_name: Rc<str>,
    pub stack: Vec<Value>,
    pub async_promise: Option<ObjId>,
    pub is_generator: bool,
    pub generator: Option<ObjId>,
}

pub(crate) enum Microtask {
    Reaction {
        handler: Option<Value>,
        finally: Option<Value>,
        derived: ObjId,
        argument: Value,
        fulfilled: bool,
    },
    Callback {
        callback: Value,
        args: Vec<Value>,
    },
    Thenable {
        then: Value,
        thenable: Value,
        resolve: Value,
        reject: Value,
    },
    DynamicImport {
        specifier: String,
        importer: String,
        promise: ObjId,
    },
    AsyncGeneratorStep {
        gen_id: ObjId,
    },
}

pub(crate) struct TimerEntry {
    pub id: u64,
    pub due: Instant,
    pub callback: Value,
    pub args: Vec<Value>,
    pub repeat_ms: Option<u64>,
}

enum Step {
    Continue,
    Jump(usize),
    Return(Value),
    Yield(Value),
    Await(Value),
}

enum Unwind {
    Handled,
    Async(Value),
    Propagate,
}

enum InvokeResult {
    Value(Value),
    Frame,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GeneratorResume {
    Next,
    Return,
    Throw,
}

#[derive(Clone, Copy)]
enum NumericOp {
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
}

/// Result of parsing a property descriptor for `Object.defineProperty`.
#[derive(Debug, Default, Clone)]
pub(crate) struct PropertyDescriptor {
    pub value: Option<Value>,
    pub writable: Option<bool>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
    pub get: Option<Option<Value>>,
    pub set: Option<Option<Value>>,
}

impl PropertyDescriptor {
    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }
}

pub(crate) type ModuleLoader = Box<dyn FnMut(&str, &str) -> Result<LoadedModule, JsError>>;

pub(crate) struct Vm {
    pub heap: Heap,
    pub stack: Vec<Value>,
    pub frames: Vec<Frame>,
    pub global_env: ObjId,
    pub object_proto: ObjId,
    pub array_proto: ObjId,
    pub function_proto: ObjId,
    pub string_proto: ObjId,
    pub number_proto: ObjId,
    pub boolean_proto: ObjId,
    pub error_proto: ObjId,
    pub iterator_proto: ObjId,
    pub promise_proto: ObjId,
    pub generator_proto: ObjId,
    pub async_generator_proto: ObjId,
    pub map_proto: ObjId,
    pub set_proto: ObjId,
    pub regexp_proto: ObjId,
    pub date_proto: ObjId,
    pub symbol_proto: ObjId,
    pub bigint_proto: ObjId,
    pub array_buffer_proto: ObjId,
    pub typed_array_proto: ObjId,
    pub typed_array_protos: Vec<ObjId>,
    pub data_view_proto: ObjId,
    pub weakmap_proto: ObjId,
    pub weakset_proto: ObjId,
    pub text_encoder_proto: ObjId,
    pub text_decoder_proto: ObjId,
    pub completion: Value,
    pub yielded: Option<Value>,
    pub print: Option<PrintCallback>,
    pub gc_pause: usize,
    native_depth: usize,
    conversion_depth: usize,
    pub symbols: Vec<Option<Rc<str>>>,
    pub microtasks: VecDeque<Microtask>,
    pub timers: Vec<TimerEntry>,
    pub next_timer_id: u64,
    pub extra_roots: Vec<ObjId>,
    pub symbol_registry: Vec<(Rc<str>, u32)>,
    pub unhandled_rejections: Vec<(ObjId, Value)>,
    pub module_loader: Option<ModuleLoader>,
    pub module_cache: HashMap<String, (ObjId, ObjId)>,
    pub module_loading: Vec<String>,
}

impl Vm {
    pub(crate) fn new() -> Self {
        let mut heap = Heap::new();
        let object_proto = heap.alloc(JsObject::ordinary(None));
        let function_proto = heap.alloc(JsObject::native(
            Some(object_proto),
            "",
            Rc::new(|_, _, _| Ok(Value::Undefined)),
            false,
        ));
        let array_proto = heap.alloc(JsObject::array(Some(object_proto), Vec::new()));
        let string_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let number_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let boolean_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let error_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let iterator_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let promise_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let generator_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let async_generator_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let map_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let set_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let regexp_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let date_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let symbol_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let bigint_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let array_buffer_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let typed_array_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let mut typed_array_protos = Vec::with_capacity(9);
        for _ in 0..9 {
            typed_array_protos.push(heap.alloc(JsObject::ordinary(Some(typed_array_proto))));
        }
        let data_view_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let weakmap_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let weakset_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let text_encoder_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let text_decoder_proto = heap.alloc(JsObject::ordinary(Some(object_proto)));
        let global_env = heap.alloc(JsObject::env(None, None));
        if let Some(env) = heap.get_mut(global_env)
            && let ObjectData::Environment(data) = &mut env.data
        {
            data.this_value = Some(Value::Object(global_env));
        }
        let mut vm = Self {
            heap,
            stack: Vec::new(),
            frames: Vec::new(),
            global_env,
            object_proto,
            array_proto,
            function_proto,
            string_proto,
            number_proto,
            boolean_proto,
            error_proto,
            iterator_proto,
            promise_proto,
            generator_proto,
            async_generator_proto,
            map_proto,
            set_proto,
            regexp_proto,
            date_proto,
            symbol_proto,
            bigint_proto,
            array_buffer_proto,
            typed_array_proto,
            typed_array_protos,
            data_view_proto,
            weakmap_proto,
            weakset_proto,
            text_encoder_proto,
            text_decoder_proto,
            completion: Value::Undefined,
            yielded: None,
            print: None,
            gc_pause: 0,
            native_depth: 0,
            conversion_depth: 0,
            symbols: vec![
                Some(Rc::from("Symbol.iterator")),
                Some(Rc::from("Symbol.toStringTag")),
                Some(Rc::from("Symbol.toPrimitive")),
                Some(Rc::from("Symbol.hasInstance")),
                Some(Rc::from("Symbol.asyncIterator")),
            ],
            microtasks: VecDeque::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            extra_roots: Vec::new(),
            symbol_registry: Vec::new(),
            unhandled_rejections: Vec::new(),
            module_loader: None,
            module_cache: HashMap::new(),
            module_loading: Vec::new(),
        };
        crate::builtins::install(&mut vm);
        vm
    }

    // ---------------------------------------------------------------------
    // Allocation helpers
    // ---------------------------------------------------------------------

    pub(crate) fn new_object(&mut self) -> Value {
        self.new_object_with_proto(self.object_proto)
    }

    pub(crate) fn new_object_with_proto(&mut self, proto: ObjId) -> Value {
        let id = self.heap.alloc(JsObject::ordinary(Some(proto)));
        Value::Object(id)
    }

    pub(crate) fn new_object_with_optional_proto(&mut self, proto: Option<ObjId>) -> Value {
        let id = self.heap.alloc(JsObject::ordinary(proto));
        Value::Object(id)
    }

    pub(crate) fn new_array(&mut self, elements: Vec<Value>) -> Value {
        let id = self
            .heap
            .alloc(JsObject::array(Some(self.array_proto), elements));
        Value::Object(id)
    }

    pub(crate) fn new_array_buffer(&mut self, bytes: Vec<u8>) -> ObjId {
        self.heap.alloc(JsObject {
            proto: Some(self.array_buffer_proto),
            props: Vec::new(),
            data: ObjectData::ArrayBuffer(ArrayBufferData {
                bytes: Rc::new(RefCell::new(bytes)),
                detached: false,
            }),
        })
    }

    pub(crate) fn array_buffer_bytes(
        &mut self,
        buffer: ObjId,
    ) -> Result<Rc<RefCell<Vec<u8>>>, VmError> {
        match self.heap.get(buffer) {
            Some(object) => match &object.data {
                ObjectData::ArrayBuffer(data) if !data.detached => Ok(Rc::clone(&data.bytes)),
                ObjectData::ArrayBuffer(_) => {
                    Err(self.type_error("Cannot perform operation on a detached ArrayBuffer"))
                }
                _ => Err(self.type_error("Value is not an ArrayBuffer")),
            },
            None => Err(self.type_error("Invalid ArrayBuffer reference")),
        }
    }

    pub(crate) fn array_buffer_byte_length(&self, buffer: ObjId) -> Option<usize> {
        match self.heap.get(buffer) {
            Some(object) => match &object.data {
                ObjectData::ArrayBuffer(data) => {
                    if data.detached {
                        Some(0)
                    } else {
                        Some(data.bytes.borrow().len())
                    }
                }
                _ => None,
            },
            None => None,
        }
    }

    pub(crate) fn new_typed_array_view(
        &mut self,
        kind: TypedArrayKind,
        buffer: ObjId,
        byte_offset: usize,
        length: usize,
    ) -> Result<ObjId, VmError> {
        let bytes = self.array_buffer_bytes(buffer)?;
        let size = kind.bytes_per_element();
        let byte_length = length
            .checked_mul(size)
            .ok_or_else(|| self.range_error("Invalid typed array length"))?;
        let total = bytes.borrow().len();
        if byte_offset > total || byte_length > total - byte_offset {
            return Err(self.range_error("Typed array view is out of bounds"));
        }
        let proto = self
            .typed_array_protos
            .get(kind.index())
            .copied()
            .unwrap_or(self.typed_array_proto);
        Ok(self.heap.alloc(JsObject {
            proto: Some(proto),
            props: Vec::new(),
            data: ObjectData::TypedArray(TypedArrayData {
                buffer,
                kind,
                byte_offset,
                length,
            }),
        }))
    }

    pub(crate) fn new_typed_array(
        &mut self,
        kind: TypedArrayKind,
        length: usize,
    ) -> Result<ObjId, VmError> {
        let byte_length = length
            .checked_mul(kind.bytes_per_element())
            .ok_or_else(|| self.range_error("Invalid typed array length"))?;
        if byte_length > 512 * 1024 * 1024 {
            return Err(self.range_error("Typed array allocation is too large"));
        }
        let buffer = self.new_array_buffer(vec![0u8; byte_length]);
        self.new_typed_array_view(kind, buffer, 0, length)
    }

    pub(crate) fn new_typed_array_from_values(
        &mut self,
        kind: TypedArrayKind,
        values: &[Value],
    ) -> Result<ObjId, VmError> {
        let id = self.new_typed_array(kind, values.len())?;
        for (index, value) in values.iter().enumerate() {
            let number = self.coerce_number(value)?;
            self.typed_array_write(id, index, number);
        }
        Ok(id)
    }

    pub(crate) fn typed_array_info(
        &self,
        id: ObjId,
    ) -> Option<(TypedArrayKind, ObjId, usize, usize, bool)> {
        match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::TypedArray(data) => {
                    let detached = matches!(
                        self.heap.get(data.buffer),
                        Some(buffer) if matches!(&buffer.data, ObjectData::ArrayBuffer(buf) if buf.detached)
                    );
                    Some((
                        data.kind,
                        data.buffer,
                        data.byte_offset,
                        data.length,
                        detached,
                    ))
                }
                _ => None,
            },
            None => None,
        }
    }

    pub(crate) fn typed_array_get(&self, id: ObjId, index: usize) -> Option<Value> {
        let (kind, buffer, byte_offset, length, detached) = self.typed_array_info(id)?;
        if detached || index >= length {
            return None;
        }
        let size = kind.bytes_per_element();
        let start = byte_offset + index * size;
        let object = self.heap.get(buffer)?;
        let ObjectData::ArrayBuffer(data) = &object.data else {
            return None;
        };
        let bytes = data.bytes.borrow();
        let slice = bytes.get(start..start + size)?;
        Some(Value::Number(decode_typed(kind, slice)))
    }

    pub(crate) fn typed_array_write(&mut self, id: ObjId, index: usize, value: f64) -> bool {
        let Some((kind, buffer, byte_offset, length, detached)) = self.typed_array_info(id) else {
            return false;
        };
        if detached || index >= length {
            return false;
        }
        let size = kind.bytes_per_element();
        let start = byte_offset + index * size;
        let Some(object) = self.heap.get_mut(buffer) else {
            return false;
        };
        let ObjectData::ArrayBuffer(data) = &mut object.data else {
            return false;
        };
        let mut bytes = data.bytes.borrow_mut();
        let Some(slice) = bytes.get_mut(start..start + size) else {
            return false;
        };
        encode_typed(kind, value, slice);
        true
    }

    pub(crate) fn data_view_info(&self, id: ObjId) -> Option<(ObjId, usize, usize, bool)> {
        match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::DataView(data) => {
                    let detached = matches!(
                        self.heap.get(data.buffer),
                        Some(buffer) if matches!(&buffer.data, ObjectData::ArrayBuffer(buf) if buf.detached)
                    );
                    Some((data.buffer, data.byte_offset, data.byte_length, detached))
                }
                _ => None,
            },
            None => None,
        }
    }

    pub(crate) fn alloc_native(
        &mut self,
        name: &str,
        func: impl Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError> + 'static,
        constructible: bool,
    ) -> ObjId {
        self.heap.alloc(JsObject::native(
            Some(self.function_proto),
            name,
            Rc::new(func),
            constructible,
        ))
    }

    pub(crate) fn define_method(
        &mut self,
        target: ObjId,
        name: &str,
        func: impl Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError> + 'static,
    ) {
        let native = self.alloc_native(name, func, false);
        if let Some(object) = self.heap.get_mut(target) {
            object.define_data(
                PropKey::string(name),
                Value::Object(native),
                true,
                false,
                true,
            );
        }
    }

    pub(crate) fn define_symbol_method(
        &mut self,
        target: ObjId,
        symbol: u32,
        name: &str,
        func: impl Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError> + 'static,
    ) {
        let native = self.alloc_native(name, func, false);
        if let Some(object) = self.heap.get_mut(target) {
            object.define_data(
                PropKey::Sym(symbol),
                Value::Object(native),
                true,
                false,
                true,
            );
        }
    }

    pub(crate) fn define_global(&mut self, name: &str, value: Value, mutable: bool) {
        self.push_binding(self.global_env, Rc::from(name), value, mutable);
    }

    pub(crate) fn define_global_method(
        &mut self,
        name: &str,
        func: impl Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError> + 'static,
    ) {
        let native = self.alloc_native(name, func, false);
        self.define_global(name, Value::Object(native), true);
    }

    pub(crate) fn new_symbol(&mut self, description: Option<&str>) -> u32 {
        let id = self.symbols.len() as u32;
        self.symbols.push(description.map(Rc::from));
        id
    }

    pub(crate) fn symbol_description(&self, id: u32) -> Option<Rc<str>> {
        self.symbols.get(id as usize).and_then(Option::clone)
    }

    pub(crate) fn symbol_to_string(&self, id: u32) -> String {
        match self.symbol_description(id) {
            Some(description) => format!("Symbol({description})"),
            None => "Symbol()".to_string(),
        }
    }

    fn make_closure(&mut self, function: Rc<FunctionProto>, env: ObjId) -> Value {
        let name = Rc::clone(&function.name);
        let is_arrow = function.is_arrow;
        let length = function.expected_arity() as f64;
        let id = self.heap.alloc(JsObject {
            proto: Some(self.function_proto),
            props: Vec::new(),
            data: ObjectData::Function(FunctionData {
                function,
                env,
                name: Rc::clone(&name),
                is_arrow,
                home: None,
            }),
        });
        if let Some(object) = self.heap.get_mut(id) {
            object.define_data_str("name", Value::String(name), false, false, true);
            object.define_data_str("length", Value::Number(length), false, false, true);
        }
        if !is_arrow {
            let prototype = self.heap.alloc(JsObject::ordinary(Some(self.object_proto)));
            if let Some(proto_object) = self.heap.get_mut(prototype) {
                proto_object.define_data_str("constructor", Value::Object(id), true, false, true);
            }
            if let Some(object) = self.heap.get_mut(id) {
                object.define_data(
                    PropKey::string("prototype"),
                    Value::Object(prototype),
                    true,
                    false,
                    false,
                );
            }
        }
        Value::Object(id)
    }

    // ---------------------------------------------------------------------
    // Errors
    // ---------------------------------------------------------------------

    fn js_error_to_value(&mut self, error: &JsError) -> Value {
        match error {
            JsError::Syntax { message, .. } => self.make_error("SyntaxError", message),
            JsError::Runtime { name, message, .. } => {
                let name = if name.is_empty() { "Error" } else { name };
                self.make_error(name, message)
            }
            JsError::Host(message) => self.make_error("Error", message),
        }
    }

    pub(crate) fn make_error(&mut self, name: &str, message: &str) -> Value {
        let stack = self.format_error_stack(name, message);
        let id = self.heap.alloc(JsObject::ordinary(Some(self.error_proto)));
        if let Some(object) = self.heap.get_mut(id) {
            object.define_data_str("name", Value::string(name), true, false, true);
            object.define_data_str("message", Value::string(message), true, false, true);
            object.define_data_str("stack", Value::string(stack), true, false, true);
        }
        Value::Object(id)
    }

    pub(crate) fn format_error_stack(&self, name: &str, message: &str) -> String {
        let mut out = if message.is_empty() {
            name.to_string()
        } else {
            format!("{name}: {message}")
        };
        for frame in self.capture_stack() {
            out.push_str(&format!(
                "\n    at {} ({}:{}:{})",
                frame.function, frame.filename, frame.line, frame.column
            ));
        }
        out
    }

    pub(crate) fn thrown(&self, value: Value) -> VmError {
        VmError::Thrown {
            value,
            stack: Vec::new(),
        }
    }

    pub(crate) fn error(&mut self, name: &str, message: &str) -> VmError {
        let value = self.make_error(name, message);
        self.thrown(value)
    }

    pub(crate) fn type_error(&mut self, message: &str) -> VmError {
        self.error("TypeError", message)
    }

    pub(crate) fn reference_error(&mut self, message: &str) -> VmError {
        self.error("ReferenceError", message)
    }

    pub(crate) fn range_error(&mut self, message: &str) -> VmError {
        self.error("RangeError", message)
    }

    pub(crate) fn syntax_error(&mut self, message: &str) -> VmError {
        self.error("SyntaxError", message)
    }

    fn internal_error(message: &str) -> VmError {
        VmError::Fatal(JsError::runtime("InternalError", message))
    }

    // ---------------------------------------------------------------------
    // Environments
    // ---------------------------------------------------------------------

    fn push_binding(&mut self, env: ObjId, name: Rc<str>, value: Value, mutable: bool) {
        if let Some(object) = self.heap.get_mut(env)
            && let ObjectData::Environment(data) = &mut object.data
        {
            data.bindings.push(Binding::new(name, value, mutable, true));
        }
    }

    fn push_binding_if_absent(&mut self, env: ObjId, name: Rc<str>, value: Value, mutable: bool) {
        if self.env_has_own(env, &name) {
            return;
        }
        self.push_binding(env, name, value, mutable);
    }

    fn env_has_own(&self, env: ObjId, name: &str) -> bool {
        match self.heap.get(env) {
            Some(object) => match &object.data {
                ObjectData::Environment(data) => {
                    data.bindings.iter().any(|binding| &*binding.name == name)
                }
                _ => false,
            },
            None => false,
        }
    }

    fn new_env(&mut self, parent: Option<ObjId>, this_value: Option<Value>) -> ObjId {
        self.heap.alloc(JsObject::env(parent, this_value))
    }

    fn declare_var(&mut self, env: ObjId, name: Rc<str>) {
        if self.env_has_own(env, &name) {
            return;
        }
        if let Some(object) = self.heap.get_mut(env)
            && let ObjectData::Environment(data) = &mut object.data
        {
            data.bindings
                .push(Binding::new(name, Value::Undefined, true, true));
        }
    }

    fn declare_let(&mut self, env: ObjId, name: Rc<str>, mutable: bool) {
        if let Some(object) = self.heap.get_mut(env)
            && let ObjectData::Environment(data) = &mut object.data
        {
            data.bindings
                .push(Binding::new(name, Value::Undefined, mutable, false));
        }
    }

    fn find_binding(&self, mut env: ObjId, name: &str) -> Option<(ObjId, usize)> {
        loop {
            let object = self.heap.get(env)?;
            if let ObjectData::Environment(data) = &object.data {
                if let Some(index) = data
                    .bindings
                    .iter()
                    .rposition(|binding| &*binding.name == name)
                {
                    return Some((env, index));
                }
                env = data.parent?;
            } else {
                return None;
            }
        }
    }

    fn get_name(&mut self, env: ObjId, name: &str) -> Result<Value, VmError> {
        let Some((owner, index)) = self.find_binding(env, name) else {
            return Err(self.reference_error(&format!("{name} is not defined")));
        };
        let binding = self.heap.get(owner).and_then(|object| match &object.data {
            ObjectData::Environment(data) => data.bindings.get(index),
            _ => None,
        });
        match binding {
            Some(binding) if !binding.initialized => {
                Err(self.reference_error(&format!("Cannot access '{name}' before initialization")))
            }
            Some(binding) => Ok(binding.value.clone()),
            None => Err(Self::internal_error("missing binding")),
        }
    }

    fn set_name(
        &mut self,
        env: ObjId,
        name: &str,
        value: Value,
        strict: bool,
    ) -> Result<(), VmError> {
        if let Some((owner, index)) = self.find_binding(env, name) {
            let mut constant = false;
            if let Some(object) = self.heap.get_mut(owner)
                && let ObjectData::Environment(data) = &mut object.data
                && let Some(binding) = data.bindings.get_mut(index)
            {
                if !binding.mutable && binding.initialized {
                    constant = true;
                } else {
                    binding.value = value;
                    binding.initialized = true;
                }
            }
            if constant {
                return Err(self.type_error("Assignment to constant variable"));
            }
            return Ok(());
        }
        if strict {
            return Err(self.reference_error(&format!("{name} is not defined")));
        }
        self.push_binding(self.global_env, Rc::from(name), value, true);
        Ok(())
    }

    fn get_this(&self, mut env: ObjId) -> Value {
        loop {
            let Some(object) = self.heap.get(env) else {
                return Value::Undefined;
            };
            if let ObjectData::Environment(data) = &object.data {
                if let Some(value) = &data.this_value {
                    return value.clone();
                }
                match data.parent {
                    Some(parent) => env = parent,
                    None => return Value::Undefined,
                }
            } else {
                return Value::Undefined;
            }
        }
    }

    fn get_env_binding(&self, mut env: ObjId, name: &str) -> Option<Value> {
        loop {
            let object = self.heap.get(env)?;
            if let ObjectData::Environment(data) = &object.data {
                if let Some(binding) = data
                    .bindings
                    .iter()
                    .rev()
                    .find(|binding| &*binding.name == name)
                {
                    if binding.initialized {
                        return Some(binding.value.clone());
                    }
                    return None;
                }
                env = data.parent?;
            } else {
                return None;
            }
        }
    }

    // ---------------------------------------------------------------------
    // Conversions
    // ---------------------------------------------------------------------

    pub(crate) fn type_of(&self, value: &Value) -> &'static str {
        match value {
            Value::Undefined => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::BigInt(_) => "bigint",
            Value::Object(id) => match self.heap.get(*id) {
                Some(object) => match &object.data {
                    ObjectData::Function(_)
                    | ObjectData::Native(_)
                    | ObjectData::Bound(_)
                    | ObjectData::PromiseResolver(_)
                    | ObjectData::AsyncResume(_) => "function",
                    ObjectData::Proxy(proxy) if !proxy.revoked => self.type_of(&proxy.target),
                    _ => "object",
                },
                None => "object",
            },
        }
    }

    pub(crate) fn is_callable(&self, value: &Value) -> bool {
        match value {
            Value::Object(id) => matches!(
                self.heap.get(*id),
                Some(object)
                    if matches!(
                        object.data,
                        ObjectData::Function(_)
                            | ObjectData::Native(_)
                            | ObjectData::Bound(_)
                            | ObjectData::PromiseResolver(_)
                            | ObjectData::AsyncResume(_)
                    ) || matches!(
                        self.heap.get(*id),
                        Some(object) if matches!(&object.data, ObjectData::Proxy(proxy) if !proxy.revoked && self.is_callable(&proxy.target))
                    )
            ),
            _ => false,
        }
    }

    pub(crate) fn coerce_primitive(
        &mut self,
        value: &Value,
        prefer_string: bool,
    ) -> Result<Value, VmError> {
        let hint = if prefer_string { "string" } else { "number" };
        self.coerce_primitive_hint(value, hint)
    }

    pub(crate) fn coerce_primitive_hint(
        &mut self,
        value: &Value,
        hint: &str,
    ) -> Result<Value, VmError> {
        let Value::Object(id) = value else {
            return Ok(value.clone());
        };
        if self.conversion_depth >= 64 {
            return Err(self.range_error("Maximum call stack size exceeded"));
        }
        self.conversion_depth += 1;
        let result = self.coerce_primitive_inner(*id, value, hint);
        self.conversion_depth -= 1;
        result
    }

    fn coerce_primitive_inner(
        &mut self,
        id: ObjId,
        value: &Value,
        hint: &str,
    ) -> Result<Value, VmError> {
        let exotic = self.get_prop_obj(id, &PropKey::Sym(SYMBOL_TO_PRIMITIVE))?;
        if self.is_callable(&exotic) {
            let outcome = self.call_value(exotic, value.clone(), &[Value::string(hint)])?;
            if outcome.is_object() {
                return Err(self.type_error("Cannot convert object to primitive value"));
            }
            return Ok(outcome);
        }
        let order: [&str; 2] = if hint == "string" {
            ["toString", "valueOf"]
        } else {
            ["valueOf", "toString"]
        };
        for method_name in order {
            let method = self.get_prop_obj(id, &PropKey::string(method_name))?;
            if self.is_callable(&method) {
                let outcome = self.call_value(method, value.clone(), &[])?;
                if !outcome.is_object() {
                    return Ok(outcome);
                }
            }
        }
        Err(self.type_error("Cannot convert object to primitive value"))
    }

    pub(crate) fn coerce_string(&mut self, value: &Value) -> Result<String, VmError> {
        let primitive = self.coerce_primitive(value, true)?;
        match primitive {
            Value::Undefined => Ok("undefined".to_string()),
            Value::Null => Ok("null".to_string()),
            Value::Bool(true) => Ok("true".to_string()),
            Value::Bool(false) => Ok("false".to_string()),
            Value::Number(n) => Ok(number_to_string(n)),
            Value::String(s) => Ok(s.to_string()),
            Value::Symbol(_) => Err(self.type_error("Cannot convert a Symbol value to a string")),
            Value::BigInt(n) => Ok(bigint_to_string(n)),
            Value::Object(_) => Ok("[object Object]".to_string()),
        }
    }

    pub(crate) fn coerce_number(&mut self, value: &Value) -> Result<f64, VmError> {
        match value {
            Value::Undefined => Ok(f64::NAN),
            Value::Null => Ok(0.0),
            Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Value::Number(n) => Ok(*n),
            Value::String(s) => Ok(string_to_number(s)),
            Value::Symbol(_) => Err(self.type_error("Cannot convert a Symbol value to a number")),
            Value::BigInt(_) => Err(self.type_error("Cannot convert a BigInt value to a number")),
            Value::Object(_) => {
                let primitive = self.coerce_primitive(value, false)?;
                self.coerce_number(&primitive)
            }
        }
    }

    pub(crate) fn coerce_property_key(&mut self, value: &Value) -> Result<PropKey, VmError> {
        if let Some(key) = primitive_property_key(value) {
            return Ok(key);
        }
        let text = self.coerce_string(value)?;
        Ok(PropKey::Str(Rc::from(text)))
    }

    pub(crate) fn simple_string(&self, value: &Value) -> String {
        match value {
            Value::Undefined => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Bool(true) => "true".to_string(),
            Value::Bool(false) => "false".to_string(),
            Value::Number(n) => number_to_string(*n),
            Value::String(s) => s.to_string(),
            Value::Symbol(id) => self.symbol_to_string(*id),
            Value::BigInt(n) => bigint_to_string(*n),
            Value::Object(id) => {
                let Some(object) = self.heap.get(*id) else {
                    return "[object Object]".to_string();
                };
                match &object.data {
                    ObjectData::Array(elements) => {
                        let parts: Vec<String> = elements
                            .iter()
                            .map(|element| {
                                if element.is_nullish() {
                                    String::new()
                                } else {
                                    self.simple_string(element)
                                }
                            })
                            .collect();
                        parts.join(",")
                    }
                    ObjectData::Function(function) => {
                        format!("function {}() {{ ... }}", function.name)
                    }
                    ObjectData::Native(native) => {
                        format!("function {}() {{ [native code] }}", native.name)
                    }
                    ObjectData::Bound(bound) => {
                        format!("function {}() {{ [native code] }}", bound.name)
                    }
                    ObjectData::PromiseResolver(_) | ObjectData::AsyncResume(_) => {
                        "function () { [native code] }".to_string()
                    }
                    ObjectData::Generator(_) => "[object Generator]".to_string(),
                    ObjectData::WeakMap(_) => "[object WeakMap]".to_string(),
                    ObjectData::WeakSet(_) => "[object WeakSet]".to_string(),
                    ObjectData::ArrayBuffer(_) => "[object ArrayBuffer]".to_string(),
                    ObjectData::TypedArray(data) => {
                        format!("[object {}]", data.kind.name())
                    }
                    ObjectData::DataView(_) => "[object DataView]".to_string(),
                    ObjectData::Proxy(_) => "[object Object]".to_string(),
                    ObjectData::TextDecoder(_) => "[object TextDecoder]".to_string(),
                    ObjectData::Promise(promise) => match &promise.state {
                        PromiseState::Pending => "[object Promise]".to_string(),
                        PromiseState::Fulfilled(_) => "[object Promise]".to_string(),
                        PromiseState::Rejected(_) => "[object Promise]".to_string(),
                    },
                    ObjectData::RegExp(regexp) => {
                        format!("/{}/{}", regexp.source, regexp.flags)
                    }
                    ObjectData::Date(time) => crate::builtins::date_to_iso_string(*time),
                    ObjectData::Ordinary
                    | ObjectData::Environment(_)
                    | ObjectData::Map(_)
                    | ObjectData::Set(_)
                    | ObjectData::Iterator(_) => {
                        if let (Some(name), Some(message)) =
                            (object.get_own("name"), object.get_own("message"))
                        {
                            let name = name.as_str().unwrap_or("Error");
                            let message = message.as_str().unwrap_or("");
                            if message.is_empty() {
                                name.to_string()
                            } else {
                                format!("{name}: {message}")
                            }
                        } else {
                            "[object Object]".to_string()
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn thrown_to_error(&self, value: Value, stack: Vec<StackFrame>) -> JsError {
        if let Value::Object(id) = &value
            && let Some(object) = self.heap.get(*id)
            && let (Some(name), message) = (object.get_own("name"), object.get_own("message"))
        {
            let name = name.as_str().unwrap_or("Error").to_string();
            let message = message
                .as_ref()
                .map(|m| self.simple_string(m))
                .unwrap_or_default();
            return JsError::runtime_with_stack(name, message, stack);
        }
        JsError::runtime_with_stack("", self.simple_string(&value), stack)
    }

    // ---------------------------------------------------------------------
    // Properties
    // ---------------------------------------------------------------------

    pub(crate) fn proxy_target_handler(
        &mut self,
        id: ObjId,
    ) -> Result<Option<(Value, Value)>, VmError> {
        match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::Proxy(proxy) => {
                    if proxy.revoked {
                        Err(self.type_error("Cannot perform operation on a revoked Proxy"))
                    } else {
                        Ok(Some((proxy.target.clone(), proxy.handler.clone())))
                    }
                }
                _ => Ok(None),
            },
            None => Ok(None),
        }
    }

    pub(crate) fn proxy_get_trap(
        &mut self,
        handler: &Value,
        name: &str,
    ) -> Result<Option<Value>, VmError> {
        let trap = self.get_prop_value(handler, name)?;
        if trap.is_nullish() {
            Ok(None)
        } else if self.is_callable(&trap) {
            Ok(Some(trap))
        } else {
            Err(self.type_error(&format!("Proxy handler '{name}' is not a function")))
        }
    }

    fn proxy_key_enumerable(&self, target: &Value, key: &PropKey) -> bool {
        target
            .as_object()
            .and_then(|id| self.get_own_descriptor(id, key))
            .map(|prop| prop.enumerable)
            .unwrap_or(false)
    }

    pub(crate) fn get_prop_value(&mut self, target: &Value, key: &str) -> Result<Value, VmError> {
        self.get_prop_value_key(target, &PropKey::string(key))
    }

    pub(crate) fn get_prop_value_key(
        &mut self,
        target: &Value,
        key: &PropKey,
    ) -> Result<Value, VmError> {
        match target {
            Value::Object(id) => self.get_prop_with_receiver(*id, key, target),
            Value::String(s) => {
                if let Some(name) = key.as_str() {
                    if name == "length" {
                        return Ok(Value::Number(s.chars().count() as f64));
                    }
                    if let Some(index) = parse_array_index(name)
                        && let Some(ch) = s.chars().nth(index)
                    {
                        return Ok(Value::string(ch.to_string()));
                    }
                }
                self.get_prop_with_receiver(self.string_proto, key, target)
            }
            Value::Number(_) => self.get_prop_with_receiver(self.number_proto, key, target),
            Value::Bool(_) => self.get_prop_with_receiver(self.boolean_proto, key, target),
            Value::Symbol(_) => self.get_prop_with_receiver(self.symbol_proto, key, target),
            Value::BigInt(_) => self.get_prop_with_receiver(self.bigint_proto, key, target),
            Value::Undefined => {
                let name = key.as_str().unwrap_or("symbol");
                Err(self.type_error(&format!(
                    "Cannot read properties of undefined (reading '{name}')"
                )))
            }
            Value::Null => {
                let name = key.as_str().unwrap_or("symbol");
                Err(self.type_error(&format!(
                    "Cannot read properties of null (reading '{name}')"
                )))
            }
        }
    }

    pub(crate) fn get_prop_obj(&mut self, id: ObjId, key: &PropKey) -> Result<Value, VmError> {
        self.get_prop_with_receiver(id, key, &Value::Object(id))
    }

    pub(crate) fn get_prop_with_receiver(
        &mut self,
        id: ObjId,
        key: &PropKey,
        receiver: &Value,
    ) -> Result<Value, VmError> {
        let mut current = Some(id);
        let mut depth = 0usize;
        while let Some(current_id) = current {
            depth += 1;
            if depth > 256 {
                return Err(self.type_error("prototype chain is too long"));
            }
            if let Some((target, handler)) = self.proxy_target_handler(current_id)? {
                if let Some(trap) = self.proxy_get_trap(&handler, "get")? {
                    let key_value = prop_key_to_value(key);
                    return self.call_value(trap, handler, &[target, key_value, receiver.clone()]);
                }
                return match target {
                    Value::Object(target_id) => {
                        self.get_prop_with_receiver(target_id, key, receiver)
                    }
                    _ => Ok(Value::Undefined),
                };
            }
            enum Found {
                Value(Value),
                Getter(Value),
                None,
            }
            let (next, found, uninitialized) = {
                let Some(object) = self.heap.get(current_id) else {
                    return Err(self.type_error("invalid object reference"));
                };
                let next = object.proto;
                let mut uninitialized = None;
                let found = if let Some(prop) = object.get_own_property_key(key) {
                    match &prop.value {
                        PropValue::Data(value) => Found::Value(value.clone()),
                        PropValue::Accessor { get, .. } => match get {
                            Some(getter) => Found::Getter(getter.clone()),
                            None => Found::Value(Value::Undefined),
                        },
                    }
                } else {
                    match &object.data {
                        ObjectData::Array(elements) => {
                            if let Some(name) = key.as_str() {
                                if name == "length" {
                                    Found::Value(Value::Number(elements.len() as f64))
                                } else if let Some(index) = parse_array_index(name) {
                                    match elements.get(index) {
                                        Some(value) => Found::Value(value.clone()),
                                        None => Found::None,
                                    }
                                } else {
                                    Found::None
                                }
                            } else {
                                Found::None
                            }
                        }
                        ObjectData::Environment(data) => {
                            if let Some(name) = key.as_str()
                                && let Some(binding) = data
                                    .bindings
                                    .iter()
                                    .rev()
                                    .find(|binding| &*binding.name == name)
                            {
                                if binding.initialized {
                                    Found::Value(binding.value.clone())
                                } else {
                                    uninitialized = Some(name.to_string());
                                    Found::None
                                }
                            } else {
                                Found::None
                            }
                        }
                        ObjectData::Map(entries) if key.as_str() == Some("size") => {
                            Found::Value(Value::Number(entries.len() as f64))
                        }
                        ObjectData::Set(values) if key.as_str() == Some("size") => {
                            Found::Value(Value::Number(values.len() as f64))
                        }
                        ObjectData::TypedArray(_) => {
                            if let Some(name) = key.as_str()
                                && let Some(index) = parse_array_index(name)
                            {
                                match self.typed_array_get(current_id, index) {
                                    Some(value) => Found::Value(value),
                                    None => Found::None,
                                }
                            } else {
                                Found::None
                            }
                        }
                        _ => Found::None,
                    }
                };
                (next, found, uninitialized)
            };
            if let Some(name) = uninitialized {
                return Err(
                    self.reference_error(&format!("Cannot access '{name}' before initialization"))
                );
            }
            match found {
                Found::Getter(getter) => {
                    return self.call_value(getter, receiver.clone(), &[]);
                }
                Found::Value(value) => return Ok(value),
                Found::None => {}
            }
            current = next;
        }
        if key.as_str().is_some_and(|name| name.starts_with("\0priv")) {
            return Err(self.type_error(
                "Cannot read private member from an object whose class did not declare it",
            ));
        }
        Ok(Value::Undefined)
    }

    pub(crate) fn set_prop_value(
        &mut self,
        target: &Value,
        key: &str,
        value: Value,
        strict: bool,
    ) -> Result<(), VmError> {
        self.set_prop_value_key(target, &PropKey::string(key), value, strict)
    }

    pub(crate) fn set_prop_value_key(
        &mut self,
        target: &Value,
        key: &PropKey,
        value: Value,
        strict: bool,
    ) -> Result<(), VmError> {
        match target {
            Value::Object(id) => self.set_prop_obj(*id, key, value, strict),
            Value::Undefined | Value::Null => {
                let name = key.as_str().unwrap_or("symbol");
                let kind = if target.is_null() {
                    "null"
                } else {
                    "undefined"
                };
                Err(self.type_error(&format!(
                    "Cannot set properties of {kind} (setting '{name}')"
                )))
            }
            _ => {
                if strict {
                    Err(self.type_error("Cannot create property on primitive value"))
                } else {
                    Ok(())
                }
            }
        }
    }

    pub(crate) fn reflect_construct(
        &mut self,
        callee: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        let depth = self.frames.len();
        let stack_base = self.stack.len();
        match self.construct(callee, args)? {
            InvokeResult::Value(value) => Ok(value),
            InvokeResult::Frame => {
                let result = self.run_until(depth);
                if result.is_err() {
                    self.unwind_frames(depth, stack_base);
                }
                result
            }
        }
    }

    pub(crate) fn reflect_set(
        &mut self,
        target: &Value,
        key: &PropKey,
        value: Value,
    ) -> Result<bool, VmError> {
        let Value::Object(id) = target else {
            return Err(self.type_error("Reflect.set called on a non-object"));
        };
        if let Some((proxy_target, handler)) = self.proxy_target_handler(*id)? {
            if let Some(trap) = self.proxy_get_trap(&handler, "set")? {
                let result = self.call_value(
                    trap,
                    handler,
                    &[
                        proxy_target,
                        prop_key_to_value(key),
                        value,
                        Value::Object(*id),
                    ],
                )?;
                return Ok(result.truthy());
            }
            return self.reflect_set(&proxy_target, key, value);
        }
        self.set_prop_obj(*id, key, value, false)?;
        Ok(true)
    }

    pub(crate) fn set_prop_obj(
        &mut self,
        id: ObjId,
        key: &PropKey,
        value: Value,
        strict: bool,
    ) -> Result<(), VmError> {
        let mut value = value;
        if let Some((target, handler)) = self.proxy_target_handler(id)? {
            if let Some(trap) = self.proxy_get_trap(&handler, "set")? {
                let result = self.call_value(
                    trap,
                    handler,
                    &[target, prop_key_to_value(key), value, Value::Object(id)],
                )?;
                if !result.truthy() {
                    return if strict {
                        Err(self.type_error("Proxy set trap returned falsy"))
                    } else {
                        Ok(())
                    };
                }
                return Ok(());
            }
            return match target {
                Value::Object(target_id) => self.set_prop_obj(target_id, key, value, strict),
                _ => Err(self.type_error("Proxy target is not an object")),
            };
        }

        if key.as_str() == Some("lastIndex")
            && matches!(
                self.heap.get(id),
                Some(object) if matches!(object.data, ObjectData::RegExp(_))
            )
        {
            let number = self.coerce_number(&value)?;
            let index = if number.is_nan() || number < 0.0 {
                0
            } else if number > usize::MAX as f64 {
                usize::MAX
            } else {
                number.trunc() as usize
            };
            if let Some(object) = self.heap.get_mut(id)
                && let ObjectData::RegExp(data) = &mut object.data
            {
                data.last_index = index;
            }
            value = Value::Number(index as f64);
        }

        // Typed array indexed writes.
        if let Some((_, _, _, length, detached)) = self.typed_array_info(id)
            && let Some(name) = key.as_str()
            && let Some(index) = parse_array_index(name)
        {
            if !detached && index < length {
                let number = self.coerce_number(&value)?;
                self.typed_array_write(id, index, number);
            }
            return Ok(());
        }

        // Environment objects (globalThis): update or add bindings.
        let is_env = matches!(
            self.heap.get(id),
            Some(object) if matches!(object.data, ObjectData::Environment(_))
        );
        if is_env {
            let mut constant = false;
            if let Some(object) = self.heap.get_mut(id)
                && let ObjectData::Environment(data) = &mut object.data
                && let Some(name) = key.as_str()
            {
                if let Some(binding) = data
                    .bindings
                    .iter_mut()
                    .rev()
                    .find(|binding| &*binding.name == name)
                {
                    if !binding.mutable && binding.initialized {
                        constant = true;
                    } else {
                        binding.value = value;
                        binding.initialized = true;
                    }
                } else {
                    data.bindings
                        .push(Binding::new(Rc::from(name), value, true, true));
                }
            }
            if constant {
                return Err(self.type_error("Assignment to constant variable"));
            }
            return Ok(());
        }

        // Own property?
        let own = self
            .heap
            .get(id)
            .and_then(|object| object.get_own_property_key(key))
            .cloned();
        if let Some(prop) = own {
            match prop.value {
                PropValue::Data(_) => {
                    if !prop.writable {
                        return if strict {
                            Err(self.type_error("Cannot assign to read only property"))
                        } else {
                            Ok(())
                        };
                    }
                    if let Some(object) = self.heap.get_mut(id)
                        && let Some(slot) = object.get_own_property_mut(key)
                    {
                        slot.value = PropValue::Data(value);
                    }
                    return Ok(());
                }
                PropValue::Accessor { set, .. } => {
                    if let Some(setter) = set {
                        self.call_value(setter, Value::Object(id), &[value])?;
                        return Ok(());
                    }
                    return if strict {
                        Err(self.type_error("Cannot set property which has only a getter"))
                    } else {
                        Ok(())
                    };
                }
            }
        }

        // Array length / index handling.
        let is_array = matches!(
            self.heap.get(id),
            Some(object) if matches!(object.data, ObjectData::Array(_))
        );
        if is_array && let Some(name) = key.as_str() {
            if name == "length" {
                let new_len = match &value {
                    Value::Number(n) if *n >= 0.0 && n.fract() == 0.0 && *n <= 4_294_967_295.0 => {
                        Some(*n as usize)
                    }
                    _ => None,
                };
                let Some(new_len) = new_len else {
                    return Err(self.range_error("Invalid array length"));
                };
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                {
                    elements.resize(new_len, Value::Undefined);
                }
                return Ok(());
            }
            if let Some(index) = parse_array_index(name) {
                if index > 10_000_000 {
                    return Err(self.range_error("array index is too large"));
                }
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                {
                    if index < elements.len() {
                        elements[index] = value;
                    } else {
                        elements.resize(index + 1, Value::Undefined);
                        elements[index] = value;
                    }
                }
                return Ok(());
            }
        }

        // Prototype chain: look for a setter or a non-writable data property.
        let mut current = self.heap.get(id).and_then(|object| object.proto);
        while let Some(proto_id) = current {
            let (next, found) = match self.heap.get(proto_id) {
                Some(object) => (object.proto, object.get_own_property_key(key).cloned()),
                None => (None, None),
            };
            if let Some(prop) = found {
                match prop.value {
                    PropValue::Accessor { set, .. } => {
                        if let Some(setter) = set {
                            self.call_value(setter, Value::Object(id), &[value])?;
                            return Ok(());
                        }
                        return if strict {
                            Err(self.type_error("Cannot set property which has only a getter"))
                        } else {
                            Ok(())
                        };
                    }
                    PropValue::Data(_) => {
                        if !prop.writable {
                            return if strict {
                                Err(self.type_error("Cannot assign to read only property"))
                            } else {
                                Ok(())
                            };
                        }
                        break;
                    }
                }
            }
            current = next;
        }

        if let Some(object) = self.heap.get_mut(id) {
            object.define_data(key.clone(), value, true, true, true);
            Ok(())
        } else {
            Err(self.type_error("invalid object reference"))
        }
    }

    pub(crate) fn has_property(&mut self, id: ObjId, key: &PropKey) -> Result<bool, VmError> {
        let mut current = Some(id);
        let mut depth = 0usize;
        while let Some(current_id) = current {
            depth += 1;
            if depth > 256 {
                return Ok(false);
            }
            if let Some((target, handler)) = self.proxy_target_handler(current_id)? {
                if let Some(trap) = self.proxy_get_trap(&handler, "has")? {
                    let result =
                        self.call_value(trap, handler, &[target, prop_key_to_value(key)])?;
                    return Ok(result.truthy());
                }
                current = target.as_object();
                continue;
            }
            let Some(object) = self.heap.get(current_id) else {
                return Ok(false);
            };
            if object.get_own_property_key(key).is_some() {
                return Ok(true);
            }
            match &object.data {
                ObjectData::Array(elements) => {
                    if let Some(name) = key.as_str() {
                        if name == "length" {
                            return Ok(true);
                        }
                        if let Some(index) = parse_array_index(name)
                            && index < elements.len()
                        {
                            return Ok(true);
                        }
                    }
                }
                ObjectData::Environment(data) => {
                    if let Some(name) = key.as_str()
                        && data.bindings.iter().any(|binding| &*binding.name == name)
                    {
                        return Ok(true);
                    }
                }
                ObjectData::Map(_) | ObjectData::Set(_) if key.as_str() == Some("size") => {
                    return Ok(true);
                }
                ObjectData::TypedArray(_) => {
                    if let Some(name) = key.as_str()
                        && let Some(index) = parse_array_index(name)
                        && self
                            .typed_array_info(current_id)
                            .is_some_and(|(_, _, _, length, detached)| !detached && index < length)
                    {
                        return Ok(true);
                    }
                }
                _ => {}
            }
            current = object.proto;
        }
        Ok(false)
    }

    pub(crate) fn delete_prop_obj(
        &mut self,
        id: ObjId,
        key: &PropKey,
        strict: bool,
    ) -> Result<bool, VmError> {
        if let Some((target, handler)) = self.proxy_target_handler(id)? {
            if let Some(trap) = self.proxy_get_trap(&handler, "deleteProperty")? {
                let result = self.call_value(trap, handler, &[target, prop_key_to_value(key)])?;
                if !result.truthy() {
                    return if strict {
                        Err(self.type_error("Proxy deleteProperty trap returned falsy"))
                    } else {
                        Ok(false)
                    };
                }
                return Ok(true);
            }
            return match target {
                Value::Object(target_id) => self.delete_prop_obj(target_id, key, strict),
                _ => Ok(true),
            };
        }
        if let Some((_, _, _, length, detached)) = self.typed_array_info(id)
            && let Some(name) = key.as_str()
            && let Some(index) = parse_array_index(name)
        {
            if !detached && index < length {
                return if strict {
                    Err(self.type_error("Cannot delete typed array element"))
                } else {
                    Ok(false)
                };
            }
            return Ok(true);
        }
        let own = self
            .heap
            .get(id)
            .and_then(|object| object.get_own_property_key(key))
            .map(|prop| prop.configurable);
        if let Some(configurable) = own {
            if !configurable {
                return if strict {
                    Err(self.type_error("Cannot delete non-configurable property"))
                } else {
                    Ok(false)
                };
            }
            if let Some(object) = self.heap.get_mut(id) {
                object.remove_prop(key);
            }
            return Ok(true);
        }
        let is_array = matches!(
            self.heap.get(id),
            Some(object) if matches!(object.data, ObjectData::Array(_))
        );
        if is_array && let Some(name) = key.as_str() {
            if name == "length" {
                return if strict {
                    Err(self.type_error("Cannot delete property 'length' of Array"))
                } else {
                    Ok(false)
                };
            }
            if let Some(index) = parse_array_index(name) {
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                    && index < elements.len()
                {
                    elements[index] = Value::Undefined;
                }
                return Ok(true);
            }
        }
        Ok(true)
    }

    pub(crate) fn define_own_property(
        &mut self,
        id: ObjId,
        key: PropKey,
        desc: PropertyDescriptor,
    ) -> Result<bool, VmError> {
        // Array special cases.
        let is_array = matches!(
            self.heap.get(id),
            Some(object) if matches!(object.data, ObjectData::Array(_))
        );
        if is_array
            && !desc.is_accessor()
            && let Some(name) = key.as_str()
        {
            if name == "length"
                && let Some(Value::Number(n)) = &desc.value
            {
                if *n < 0.0 || n.fract() != 0.0 || *n > 4_294_967_295.0 {
                    return Err(self.range_error("Invalid array length"));
                }
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                {
                    elements.resize(*n as usize, Value::Undefined);
                }
                return Ok(true);
            }
            if let Some(index) = parse_array_index(name) {
                let value = desc.value.unwrap_or(Value::Undefined);
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                {
                    if index >= elements.len() {
                        if index > 10_000_000 {
                            return Err(self.range_error("array index is too large"));
                        }
                        elements.resize(index + 1, Value::Undefined);
                    }
                    elements[index] = value;
                }
                return Ok(true);
            }
        }
        let existing = self
            .heap
            .get(id)
            .and_then(|object| object.get_own_property_key(&key))
            .cloned();
        let Some(existing) = existing else {
            let prop = if desc.is_accessor() {
                Property::accessor(
                    key,
                    desc.get.flatten(),
                    desc.set.flatten(),
                    desc.enumerable.unwrap_or(false),
                    desc.configurable.unwrap_or(false),
                )
            } else {
                Property::data(
                    key,
                    desc.value.unwrap_or(Value::Undefined),
                    desc.writable.unwrap_or(false),
                    desc.enumerable.unwrap_or(false),
                    desc.configurable.unwrap_or(false),
                )
            };
            if let Some(object) = self.heap.get_mut(id) {
                object.props.push(prop);
            }
            return Ok(true);
        };
        if !existing.configurable {
            if desc.configurable == Some(true) {
                return Err(self.type_error("Cannot redefine non-configurable property"));
            }
            if let Some(enumerable) = desc.enumerable
                && enumerable != existing.enumerable
            {
                return Err(self.type_error("Cannot redefine non-configurable property"));
            }
        }
        if desc.is_accessor()
            && !matches!(existing.value, PropValue::Accessor { .. })
            && !existing.configurable
        {
            return Err(self.type_error("Cannot redefine property as an accessor"));
        }
        if !desc.is_accessor()
            && matches!(existing.value, PropValue::Accessor { .. })
            && !existing.configurable
        {
            return Err(self.type_error("Cannot redefine accessor as a data property"));
        }
        if let Some(object) = self.heap.get_mut(id)
            && let Some(prop) = object.get_own_property_mut(&key)
        {
            match &mut prop.value {
                PropValue::Data(current) => {
                    if desc.is_accessor() {
                        prop.value = PropValue::Accessor {
                            get: desc.get.flatten(),
                            set: desc.set.flatten(),
                        };
                        prop.writable = false;
                    } else {
                        if !prop.writable && !prop.configurable {
                            if desc.writable == Some(true) {
                                return Err(
                                    self.type_error("Cannot redefine non-writable property")
                                );
                            }
                            if let Some(new_value) = &desc.value
                                && !strict_eq(current, new_value)
                            {
                                return Err(
                                    self.type_error("Cannot redefine non-writable property")
                                );
                            }
                        }
                        if let Some(new_value) = desc.value {
                            *current = new_value;
                        }
                        if let Some(writable) = desc.writable {
                            prop.writable = writable;
                        }
                    }
                }
                PropValue::Accessor { get, set } => {
                    if !desc.is_accessor() {
                        prop.value = PropValue::Data(desc.value.unwrap_or(Value::Undefined));
                        prop.writable = desc.writable.unwrap_or(false);
                    } else {
                        if let Some(new_get) = desc.get {
                            *get = new_get;
                        }
                        if let Some(new_set) = desc.set {
                            *set = new_set;
                        }
                    }
                }
            }
            if let Some(enumerable) = desc.enumerable {
                prop.enumerable = enumerable;
            }
            if let Some(configurable) = desc.configurable {
                prop.configurable = configurable;
            }
        }
        Ok(true)
    }

    pub(crate) fn get_own_descriptor(&self, id: ObjId, key: &PropKey) -> Option<Property> {
        let object = self.heap.get(id)?;
        if let Some(prop) = object.get_own_property_key(key) {
            return Some(prop.clone());
        }
        match &object.data {
            ObjectData::Array(elements) => {
                if let Some(name) = key.as_str() {
                    if name == "length" {
                        return Some(Property::data(
                            PropKey::string("length"),
                            Value::Number(elements.len() as f64),
                            true,
                            false,
                            false,
                        ));
                    }
                    if let Some(index) = parse_array_index(name)
                        && let Some(value) = elements.get(index)
                    {
                        return Some(Property::data(key.clone(), value.clone(), true, true, true));
                    }
                }
                None
            }
            ObjectData::Environment(data) => {
                let name = key.as_str()?;
                let binding = data
                    .bindings
                    .iter()
                    .rev()
                    .find(|binding| &*binding.name == name)?;
                Some(Property::data(
                    key.clone(),
                    binding.value.clone(),
                    true,
                    true,
                    true,
                ))
            }
            ObjectData::TypedArray(_) => {
                let name = key.as_str()?;
                let index = parse_array_index(name)?;
                let value = self.typed_array_get(id, index)?;
                Some(Property::data(key.clone(), value, true, true, true))
            }
            _ => None,
        }
    }

    pub(crate) fn own_property_keys(
        &mut self,
        id: ObjId,
        enumerable_only: bool,
        include_symbols: bool,
    ) -> Result<Vec<PropKey>, VmError> {
        if let Some((target, handler)) = self.proxy_target_handler(id)? {
            if let Some(trap) = self.proxy_get_trap(&handler, "ownKeys")? {
                let result_value = self.call_value(trap, handler, std::slice::from_ref(&target))?;
                let values = self.array_elements_from_value(&result_value)?;
                let mut keys = Vec::new();
                for value in values {
                    let key = self.coerce_property_key(&value)?;
                    if !include_symbols && matches!(key, PropKey::Sym(_)) {
                        continue;
                    }
                    if enumerable_only && !self.proxy_key_enumerable(&target, &key) {
                        continue;
                    }
                    keys.push(key);
                }
                return Ok(keys);
            }
            return match target {
                Value::Object(target_id) => {
                    self.own_property_keys(target_id, enumerable_only, include_symbols)
                }
                _ => Ok(Vec::new()),
            };
        }
        let Some(object) = self.heap.get(id) else {
            return Ok(Vec::new());
        };
        let mut keys = Vec::new();
        if let ObjectData::Array(elements) = &object.data {
            for index in 0..elements.len() {
                keys.push(PropKey::Str(Rc::from(index.to_string())));
            }
        }
        if let ObjectData::TypedArray(_) = &object.data {
            let length = self
                .typed_array_info(id)
                .filter(|(_, _, _, _, detached)| !*detached)
                .map(|(_, _, _, length, _)| length)
                .unwrap_or(0);
            for index in 0..length {
                keys.push(PropKey::Str(Rc::from(index.to_string())));
            }
        }
        if let ObjectData::Environment(data) = &object.data {
            for binding in &data.bindings {
                keys.push(PropKey::string(binding.name.as_ref()));
            }
            return Ok(keys);
        }
        for prop in &object.props {
            if enumerable_only && !prop.enumerable {
                continue;
            }
            if !include_symbols && matches!(prop.key, PropKey::Sym(_)) {
                continue;
            }
            if !keys.contains(&prop.key) {
                keys.push(prop.key.clone());
            }
        }
        Ok(keys)
    }

    pub(crate) fn arg(args: &[Value], index: usize) -> Value {
        args.get(index).cloned().unwrap_or(Value::Undefined)
    }

    pub(crate) fn get_global_binding(&self, name: &str) -> Option<Value> {
        let (owner, index) = self.find_binding(self.global_env, name)?;
        let object = self.heap.get(owner)?;
        if let ObjectData::Environment(data) = &object.data {
            let binding = data.bindings.get(index)?;
            if binding.initialized {
                return Some(binding.value.clone());
            }
        }
        None
    }

    pub(crate) fn set_global_binding(&mut self, name: &str, value: Value) {
        if let Some((owner, index)) = self.find_binding(self.global_env, name) {
            if let Some(object) = self.heap.get_mut(owner)
                && let ObjectData::Environment(data) = &mut object.data
                && let Some(binding) = data.bindings.get_mut(index)
            {
                binding.value = value;
                binding.initialized = true;
            }
        } else {
            self.push_binding(self.global_env, Rc::from(name), value, true);
        }
    }

    pub(crate) fn print_line(&mut self, line: &str) {
        if let Some(print) = self.print.as_mut() {
            print(line);
        }
    }

    // ---------------------------------------------------------------------
    // Iterators
    // ---------------------------------------------------------------------

    pub(crate) fn get_iterator(&mut self, iterable: &Value) -> Result<Value, VmError> {
        let method = self.get_prop_value_key(iterable, &PropKey::Sym(SYMBOL_ITERATOR))?;
        if !self.is_callable(&method) {
            let message = format!("{} is not iterable", self.simple_string(iterable));
            return Err(self.type_error(&message));
        }
        let iterator = self.call_value(method, iterable.clone(), &[])?;
        if !iterator.is_object() {
            return Err(self.type_error("iterator result is not an object"));
        }
        Ok(iterator)
    }

    pub(crate) fn iterator_next(&mut self, iterator: &Value) -> Result<(Value, bool), VmError> {
        let next = self.get_prop_value_key(iterator, &PropKey::string("next"))?;
        if !self.is_callable(&next) {
            return Err(self.type_error("iterator.next is not a function"));
        }
        let result = self.call_value(next, iterator.clone(), &[])?;
        if !result.is_object() {
            return Err(self.type_error("iterator result is not an object"));
        }
        let done = self
            .get_prop_value_key(&result, &PropKey::string("done"))?
            .truthy();
        let value = self.get_prop_value_key(&result, &PropKey::string("value"))?;
        Ok((value, done))
    }

    pub(crate) fn collect_iterable(&mut self, iterable: &Value) -> Result<Vec<Value>, VmError> {
        let iterator = self.get_iterator(iterable)?;
        let mut values = Vec::new();
        loop {
            let (value, done) = self.iterator_next(&iterator)?;
            if done {
                break;
            }
            values.push(value);
        }
        Ok(values)
    }

    // ---------------------------------------------------------------------
    // Promises and microtasks
    // ---------------------------------------------------------------------

    pub(crate) fn new_promise(&mut self) -> ObjId {
        self.heap.alloc(JsObject {
            proto: Some(self.promise_proto),
            props: Vec::new(),
            data: ObjectData::Promise(PromiseData {
                state: PromiseState::Pending,
                reactions: Vec::new(),
                handled: false,
            }),
        })
    }

    pub(crate) fn is_promise(&self, value: &Value) -> Option<ObjId> {
        let id = value.as_object()?;
        match self.heap.get(id) {
            Some(object) if matches!(object.data, ObjectData::Promise(_)) => Some(id),
            _ => None,
        }
    }

    fn enqueue_reaction(&mut self, reaction: PromiseReaction, fulfilled: bool, argument: Value) {
        if let Some(finally) = reaction.finally {
            self.microtasks.push_back(Microtask::Reaction {
                handler: None,
                finally: Some(finally),
                derived: reaction.derived,
                argument,
                fulfilled,
            });
        } else {
            let handler = if fulfilled {
                reaction.on_fulfilled
            } else {
                reaction.on_rejected
            };
            self.microtasks.push_back(Microtask::Reaction {
                handler,
                finally: None,
                derived: reaction.derived,
                argument,
                fulfilled,
            });
        }
    }

    pub(crate) fn make_promise_resolver(&mut self, promise: ObjId, reject: bool) -> Value {
        let id = self.heap.alloc(JsObject {
            proto: Some(self.function_proto),
            props: Vec::new(),
            data: ObjectData::PromiseResolver(crate::heap::PromiseResolverData { promise, reject }),
        });
        if let Some(object) = self.heap.get_mut(id) {
            let name = if reject { "reject" } else { "resolve" };
            object.define_data_str("name", Value::string(name), false, false, true);
            object.define_data_str("length", Value::Number(1.0), false, false, true);
        }
        Value::Object(id)
    }

    pub(crate) fn promise_resolve_value(&mut self, value: Value) -> Result<ObjId, VmError> {
        if let Some(id) = self.is_promise(&value) {
            return Ok(id);
        }
        let promise = self.new_promise();
        self.resolve_promise(promise, value);
        Ok(promise)
    }

    fn mark_promise_handled(&mut self, promise: ObjId) {
        if let Some(object) = self.heap.get_mut(promise)
            && let ObjectData::Promise(data) = &mut object.data
        {
            data.handled = true;
        }
        self.unhandled_rejections.retain(|(id, _)| *id != promise);
    }

    pub(crate) fn resolve_promise(&mut self, promise: ObjId, value: Value) {
        let pending = matches!(
            self.heap.get(promise),
            Some(object) if matches!(&object.data, ObjectData::Promise(data) if matches!(data.state, PromiseState::Pending))
        );
        if !pending {
            return;
        }
        if let Some(inner) = self.is_promise(&value) {
            if inner == promise {
                let error = self.make_error("TypeError", "Chaining cycle detected for promise");
                self.reject_promise(promise, error);
                return;
            }
            self.mark_promise_handled(inner);
            enum InnerState {
                Pending,
                Fulfilled(Value),
                Rejected(Value),
            }
            let inner_state = match self.heap.get(inner) {
                Some(object) => match &object.data {
                    ObjectData::Promise(data) => match &data.state {
                        PromiseState::Pending => InnerState::Pending,
                        PromiseState::Fulfilled(v) => InnerState::Fulfilled(v.clone()),
                        PromiseState::Rejected(v) => InnerState::Rejected(v.clone()),
                    },
                    _ => InnerState::Pending,
                },
                None => InnerState::Pending,
            };
            match inner_state {
                InnerState::Pending => {
                    if let Some(object) = self.heap.get_mut(inner)
                        && let ObjectData::Promise(data) = &mut object.data
                    {
                        data.reactions.push(PromiseReaction {
                            on_fulfilled: None,
                            on_rejected: None,
                            finally: None,
                            derived: promise,
                        });
                    }
                }
                InnerState::Fulfilled(v) => self.resolve_promise(promise, v),
                InnerState::Rejected(v) => self.reject_promise(promise, v),
            }
            return;
        }
        if let Value::Object(_) = &value {
            let then = match self.get_prop_value(&value, "then") {
                Ok(then) => then,
                Err(VmError::Thrown { value: error, .. }) => {
                    self.reject_promise(promise, error);
                    return;
                }
                Err(VmError::Fatal(error)) => {
                    let error_value = self.make_error("TypeError", &error.to_string());
                    self.reject_promise(promise, error_value);
                    return;
                }
            };
            if self.is_callable(&then) {
                let resolve = self.make_promise_resolver(promise, false);
                let reject = self.make_promise_resolver(promise, true);
                self.microtasks.push_back(Microtask::Thenable {
                    then,
                    thenable: value,
                    resolve,
                    reject,
                });
                return;
            }
        }
        let reactions = match self.heap.get_mut(promise) {
            Some(object) => match &mut object.data {
                ObjectData::Promise(data) => {
                    data.state = PromiseState::Fulfilled(value.clone());
                    std::mem::take(&mut data.reactions)
                }
                _ => Vec::new(),
            },
            None => Vec::new(),
        };
        for reaction in reactions {
            self.enqueue_reaction(reaction, true, value.clone());
        }
    }

    pub(crate) fn reject_promise(&mut self, promise: ObjId, reason: Value) {
        let (reactions, handled) = match self.heap.get_mut(promise) {
            Some(object) => match &mut object.data {
                ObjectData::Promise(data) => {
                    if !matches!(data.state, PromiseState::Pending) {
                        return;
                    }
                    data.state = PromiseState::Rejected(reason.clone());
                    (std::mem::take(&mut data.reactions), data.handled)
                }
                _ => return,
            },
            None => return,
        };
        if !handled {
            self.unhandled_rejections.push((promise, reason.clone()));
        }
        for reaction in reactions {
            self.enqueue_reaction(reaction, false, reason.clone());
        }
    }

    pub(crate) fn promise_then(
        &mut self,
        promise: ObjId,
        on_fulfilled: Option<Value>,
        on_rejected: Option<Value>,
        finally: Option<Value>,
    ) -> Result<ObjId, VmError> {
        self.mark_promise_handled(promise);
        let state = match self.heap.get(promise) {
            Some(object) => match &object.data {
                ObjectData::Promise(data) => match &data.state {
                    PromiseState::Pending => None,
                    PromiseState::Fulfilled(v) => Some((true, v.clone())),
                    PromiseState::Rejected(v) => Some((false, v.clone())),
                },
                _ => return Err(self.type_error("Promise.prototype.then called on a non-promise")),
            },
            None => return Err(self.type_error("invalid promise reference")),
        };
        let derived = self.new_promise();
        let reaction = PromiseReaction {
            on_fulfilled,
            on_rejected,
            finally,
            derived,
        };
        match state {
            None => {
                if let Some(object) = self.heap.get_mut(promise)
                    && let ObjectData::Promise(data) = &mut object.data
                {
                    data.reactions.push(reaction);
                }
            }
            Some((fulfilled, value)) => self.enqueue_reaction(reaction, fulfilled, value),
        }
        Ok(derived)
    }

    pub(crate) fn queue_microtask(
        &mut self,
        callback: Value,
        args: Vec<Value>,
    ) -> Result<(), VmError> {
        if !self.is_callable(&callback) {
            return Err(self.type_error("queueMicrotask callback is not a function"));
        }
        self.microtasks
            .push_back(Microtask::Callback { callback, args });
        Ok(())
    }

    pub(crate) fn run_next_microtask(&mut self) -> Result<bool, VmError> {
        let Some(job) = self.microtasks.pop_front() else {
            return Ok(false);
        };
        match job {
            Microtask::Callback { callback, args } => {
                self.call_value(callback, Value::Undefined, &args)?;
            }
            Microtask::Thenable {
                then,
                thenable,
                resolve,
                reject,
            } => match self.call_value(then, thenable, &[resolve, reject.clone()]) {
                Ok(_) => {}
                Err(VmError::Thrown { value, .. }) => {
                    self.call_value(reject, Value::Undefined, &[value])?;
                }
                Err(error @ VmError::Fatal(_)) => return Err(error),
            },
            Microtask::DynamicImport {
                specifier,
                importer,
                promise,
            } => {
                let result = self
                    .eval_dynamic_import(&specifier, &importer)
                    .map(Value::Object);
                match result {
                    Ok(namespace) => self.resolve_promise(promise, namespace),
                    Err(VmError::Thrown { value, .. }) => self.reject_promise(promise, value),
                    Err(VmError::Fatal(error)) => {
                        let error_value = self.js_error_to_value(&error);
                        self.reject_promise(promise, error_value);
                    }
                }
            }
            Microtask::AsyncGeneratorStep { gen_id } => {
                self.maybe_start_async_generator(gen_id)?;
            }
            Microtask::Reaction {
                handler,
                finally,
                derived,
                argument,
                fulfilled,
            } => {
                if let Some(finally) = finally {
                    match self.call_value(finally, Value::Undefined, &[]) {
                        Ok(_) => {
                            if fulfilled {
                                self.resolve_promise(derived, argument);
                            } else {
                                self.reject_promise(derived, argument);
                            }
                        }
                        Err(VmError::Thrown { value, .. }) => {
                            self.reject_promise(derived, value);
                        }
                        Err(error @ VmError::Fatal(_)) => return Err(error),
                    }
                } else if let Some(handler) = handler
                    && self.is_callable(&handler)
                {
                    match self.call_value(
                        handler,
                        Value::Undefined,
                        std::slice::from_ref(&argument),
                    ) {
                        Ok(value) => self.resolve_promise(derived, value),
                        Err(VmError::Thrown { value, .. }) => {
                            self.reject_promise(derived, value);
                        }
                        Err(error @ VmError::Fatal(_)) => return Err(error),
                    }
                } else if fulfilled {
                    self.resolve_promise(derived, argument);
                } else {
                    self.reject_promise(derived, argument);
                }
            }
        }
        Ok(true)
    }

    // ---------------------------------------------------------------------
    // Timers
    // ---------------------------------------------------------------------

    pub(crate) fn schedule_timer(
        &mut self,
        callback: Value,
        delay_ms: f64,
        args: Vec<Value>,
    ) -> Result<u64, VmError> {
        if !self.is_callable(&callback) {
            return Err(self.type_error("timer callback is not a function"));
        }
        let delay = if delay_ms.is_nan() || delay_ms < 0.0 {
            0
        } else if delay_ms > 2_147_483_647.0 {
            2_147_483_647
        } else {
            delay_ms as u64
        };
        let id = self.next_timer_id;
        self.next_timer_id += 1;
        self.timers.push(TimerEntry {
            id,
            due: Instant::now() + Duration::from_millis(delay),
            callback,
            args,
            repeat_ms: None,
        });
        Ok(id)
    }

    pub(crate) fn schedule_interval(
        &mut self,
        callback: Value,
        delay_ms: f64,
        args: Vec<Value>,
    ) -> Result<u64, VmError> {
        if !self.is_callable(&callback) {
            return Err(self.type_error("interval callback is not a function"));
        }
        let delay = if delay_ms.is_nan() || delay_ms < 0.0 {
            0
        } else if delay_ms > 2_147_483_647.0 {
            2_147_483_647
        } else {
            delay_ms as u64
        };
        let id = self.next_timer_id;
        self.next_timer_id += 1;
        self.timers.push(TimerEntry {
            id,
            due: Instant::now() + Duration::from_millis(delay),
            callback,
            args,
            repeat_ms: Some(delay),
        });
        Ok(id)
    }

    pub(crate) fn cancel_timer(&mut self, id: u64) -> bool {
        let Some(index) = self.timers.iter().position(|timer| timer.id == id) else {
            return false;
        };
        self.timers.remove(index);
        true
    }

    pub(crate) fn next_timer_delay_ms(&self) -> Option<u64> {
        let now = Instant::now();
        self.timers
            .iter()
            .map(|timer| timer.due.saturating_duration_since(now).as_millis() as u64)
            .min()
    }

    pub(crate) fn has_pending_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    pub(crate) fn run_next_due_timer(&mut self) -> Result<Option<u64>, VmError> {
        let now = Instant::now();
        let mut best: Option<(usize, Instant, u64)> = None;
        for (index, timer) in self.timers.iter().enumerate() {
            if timer.due <= now && best.is_none_or(|(_, due, id)| (timer.due, timer.id) < (due, id))
            {
                best = Some((index, timer.due, timer.id));
            }
        }
        let Some((index, _, _)) = best else {
            return Ok(None);
        };
        let timer = self.timers.remove(index);
        if let Some(interval) = timer.repeat_ms {
            self.timers.push(TimerEntry {
                id: timer.id,
                due: Instant::now() + Duration::from_millis(interval.max(1)),
                callback: timer.callback.clone(),
                args: timer.args.clone(),
                repeat_ms: Some(interval),
            });
        }
        self.call_value(timer.callback, Value::Undefined, &timer.args)?;
        Ok(Some(timer.id))
    }

    // ---------------------------------------------------------------------
    // RegExp helpers
    // ---------------------------------------------------------------------

    pub(crate) fn make_regexp(&mut self, source: &str, flags: &str) -> Result<Value, VmError> {
        let compiled = match regex::compile(source, flags) {
            Ok(compiled) => compiled,
            Err(message) => return Err(self.syntax_error(&message)),
        };
        let global = flags.contains('g');
        let ignore_case = flags.contains('i');
        let multiline = flags.contains('m');
        let dot_all = compiled.dot_all;
        let unicode = compiled.unicode;
        let sticky = compiled.sticky;
        let has_indices = compiled.has_indices;
        let id = self.heap.alloc(JsObject {
            proto: Some(self.regexp_proto),
            props: Vec::new(),
            data: ObjectData::RegExp(RegExpData {
                source: Rc::from(source),
                flags: Rc::from(flags),
                global,
                last_index: 0,
                regex: Rc::new(compiled),
            }),
        });
        if let Some(object) = self.heap.get_mut(id) {
            object.define_data_str("source", Value::string(source), false, false, true);
            object.define_data_str("flags", Value::string(flags), false, false, true);
            object.define_data_str("global", Value::Bool(global), false, false, true);
            object.define_data_str("ignoreCase", Value::Bool(ignore_case), false, false, true);
            object.define_data_str("multiline", Value::Bool(multiline), false, false, true);
            object.define_data_str("dotAll", Value::Bool(dot_all), false, false, true);
            object.define_data_str("unicode", Value::Bool(unicode), false, false, true);
            object.define_data_str("sticky", Value::Bool(sticky), false, false, true);
            object.define_data_str("hasIndices", Value::Bool(has_indices), false, false, true);
            object.define_data_str("lastIndex", Value::Number(0.0), true, false, false);
        }
        Ok(Value::Object(id))
    }

    pub(crate) fn regexp_data(&self, id: ObjId) -> Option<(Rc<regex::Regex>, bool, usize)> {
        match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::RegExp(data) => {
                    Some((Rc::clone(&data.regex), data.global, data.last_index))
                }
                _ => None,
            },
            None => None,
        }
    }

    // ---------------------------------------------------------------------
    // Calls and construction
    // ---------------------------------------------------------------------

    fn invoke(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        construct: Option<Value>,
    ) -> Result<InvokeResult, VmError> {
        let Some(id) = callee.as_object() else {
            let message = format!("{} is not a function", self.simple_string(&callee));
            return Err(self.type_error(&message));
        };
        if let Some((target, handler)) = self.proxy_target_handler(id)? {
            if construct.is_some() {
                return self.construct(target, args);
            }
            if let Some(trap) = self.proxy_get_trap(&handler, "apply")? {
                let args_array = self.new_array(args.to_vec());
                let result = self.call_value(trap, handler, &[target, this, args_array])?;
                return Ok(InvokeResult::Value(result));
            }
            return self.invoke(target, this, args, None);
        }
        enum Callable {
            Js {
                function: Rc<FunctionProto>,
                env: ObjId,
                name: Rc<str>,
                is_arrow: bool,
                home: Option<ObjId>,
                strict: bool,
            },
            Native {
                func: NativeFn,
            },
            Bound {
                target: Value,
                this_arg: Value,
                bound_args: Vec<Value>,
            },
            PromiseResolver {
                promise: ObjId,
                reject: bool,
            },
            AsyncResume {
                snapshot: Option<FrameSnapshot>,
                promise: ObjId,
                reject: bool,
            },
        }
        let callable = match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::Function(function) => Callable::Js {
                    function: Rc::clone(&function.function),
                    env: function.env,
                    name: Rc::clone(&function.name),
                    is_arrow: function.is_arrow,
                    home: function.home,
                    strict: function.function.strict,
                },
                ObjectData::Native(native) => Callable::Native {
                    func: Rc::clone(&native.func),
                },
                ObjectData::Bound(bound) => Callable::Bound {
                    target: bound.target.clone(),
                    this_arg: bound.this_arg.clone(),
                    bound_args: bound.bound_args.clone(),
                },
                ObjectData::PromiseResolver(resolver) => Callable::PromiseResolver {
                    promise: resolver.promise,
                    reject: resolver.reject,
                },
                ObjectData::AsyncResume(resume) => Callable::AsyncResume {
                    snapshot: resume.snapshot.clone(),
                    promise: resume.promise,
                    reject: resume.reject,
                },
                _ => {
                    let message = format!("{} is not a function", self.simple_string(&callee));
                    return Err(self.type_error(&message));
                }
            },
            None => return Err(self.type_error("invalid function reference")),
        };
        match callable {
            Callable::Native { func } => {
                if self.native_depth >= MAX_NATIVE_DEPTH {
                    return Err(self.range_error("Maximum call stack size exceeded"));
                }
                self.native_depth += 1;
                self.gc_pause += 1;
                let result = func(self, this, args);
                self.gc_pause -= 1;
                self.native_depth -= 1;
                result.map(InvokeResult::Value)
            }
            Callable::Bound {
                target,
                this_arg,
                bound_args,
            } => {
                let mut combined = bound_args;
                combined.extend_from_slice(args);
                if let Some(new_object) = construct {
                    let construct = Some(new_object.clone());
                    self.invoke(target, new_object, &combined, construct)
                } else {
                    self.invoke(target, this_arg, &combined, None)
                }
            }
            Callable::PromiseResolver { promise, reject } => {
                let argument = args.first().cloned().unwrap_or(Value::Undefined);
                if reject {
                    self.reject_promise(promise, argument);
                } else {
                    self.resolve_promise(promise, argument);
                }
                Ok(InvokeResult::Value(Value::Undefined))
            }
            Callable::AsyncResume {
                snapshot,
                promise,
                reject,
            } => {
                let taken = match self.heap.get_mut(id) {
                    Some(object) => match &mut object.data {
                        ObjectData::AsyncResume(data) => data.snapshot.take(),
                        _ => None,
                    },
                    None => None,
                };
                let snapshot = taken.or(snapshot);
                let pending = matches!(
                    self.heap.get(promise),
                    Some(object)
                        if matches!(&object.data, ObjectData::Promise(data)
                            if matches!(data.state, PromiseState::Pending))
                );
                if !pending {
                    return Ok(InvokeResult::Value(Value::Undefined));
                }
                let Some(snapshot) = snapshot else {
                    return Ok(InvokeResult::Value(Value::Undefined));
                };
                if self.frames.len() >= MAX_CALL_DEPTH {
                    return Err(self.range_error("Maximum call stack size exceeded"));
                }
                let argument = args.first().cloned().unwrap_or(Value::Undefined);
                let base = self.stack.len();
                self.stack.extend(snapshot.stack.iter().cloned());
                let pending_throw = if reject {
                    Some(argument)
                } else {
                    self.stack.push(argument);
                    None
                };
                self.frames.push(Frame {
                    chunk: snapshot.chunk,
                    ip: snapshot.ip,
                    env: snapshot.env,
                    base,
                    handlers: snapshot.handlers,
                    construct: None,
                    strict: snapshot.strict,
                    function_name: snapshot.function_name,
                    is_generator: snapshot.is_generator,
                    is_async: true,
                    async_promise: snapshot.async_promise.or(Some(promise)),
                    generator: snapshot.generator,
                    pending_throw,
                });
                Ok(InvokeResult::Frame)
            }
            Callable::Js {
                function,
                env: captured,
                name,
                is_arrow,
                home,
                strict,
            } => {
                if function.is_class && construct.is_none() {
                    return Err(
                        self.type_error("Class constructor cannot be invoked without 'new'")
                    );
                }
                if self.frames.len() >= MAX_CALL_DEPTH {
                    return Err(self.range_error("Maximum call stack size exceeded"));
                }
                let this_value = if is_arrow {
                    None
                } else if !strict && this.is_nullish() {
                    Some(Value::Object(self.global_env))
                } else {
                    Some(this)
                };
                let env = self.new_env(Some(captured), this_value);
                let args_array = self.new_array(args.to_vec());
                self.push_binding(env, Rc::from(ARGS_BINDING), args_array.clone(), true);
                if !is_arrow {
                    self.push_binding_if_absent(env, Rc::from("arguments"), args_array, true);
                }
                if !name.is_empty() {
                    self.push_binding_if_absent(env, Rc::clone(&name), Value::Object(id), true);
                }
                if let Some(home) = home {
                    self.push_binding(env, Rc::from(HOME_BINDING), Value::Object(home), false);
                }
                let new_target = if construct.is_some() {
                    callee.clone()
                } else {
                    Value::Undefined
                };
                self.push_binding(env, Rc::from("\0newtarget"), new_target, false);
                let base = self.stack.len();
                let function_name: Rc<str> = if name.is_empty() {
                    Rc::from("<anonymous>")
                } else {
                    name
                };
                if function.is_generator {
                    let is_async = function.is_async;
                    let snapshot = FrameSnapshot {
                        chunk: Rc::clone(&function.chunk),
                        ip: 0,
                        env,
                        handlers: Vec::new(),
                        strict,
                        function_name,
                        stack: Vec::new(),
                        async_promise: None,
                        is_generator: true,
                        generator: None,
                    };
                    let proto = if is_async {
                        self.async_generator_proto
                    } else {
                        self.generator_proto
                    };
                    let gen_id = self.heap.alloc(JsObject {
                        proto: Some(proto),
                        props: Vec::new(),
                        data: ObjectData::Generator(GeneratorData {
                            state: GeneratorState::SuspendedStart,
                            snapshot: Some(snapshot),
                            is_async,
                            requests: VecDeque::new(),
                        }),
                    });
                    return Ok(InvokeResult::Value(Value::Object(gen_id)));
                }
                if function.is_async {
                    let promise = self.new_promise();
                    self.frames.push(Frame {
                        chunk: Rc::clone(&function.chunk),
                        ip: 0,
                        env,
                        base,
                        handlers: Vec::new(),
                        construct,
                        strict,
                        function_name,
                        is_generator: false,
                        is_async: true,
                        async_promise: Some(promise),
                        generator: None,
                        pending_throw: None,
                    });
                    return Ok(InvokeResult::Frame);
                }
                self.frames.push(Frame {
                    chunk: Rc::clone(&function.chunk),
                    ip: 0,
                    env,
                    base,
                    handlers: Vec::new(),
                    construct,
                    strict,
                    function_name,
                    is_generator: false,
                    is_async: false,
                    async_promise: None,
                    generator: None,
                    pending_throw: None,
                });
                Ok(InvokeResult::Frame)
            }
        }
    }

    pub(crate) fn call_value(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        let depth = self.frames.len();
        let stack_base = self.stack.len();
        match self.invoke(callee, this, args, None)? {
            InvokeResult::Value(value) => Ok(value),
            InvokeResult::Frame => {
                let result = self.run_until(depth);
                if result.is_err() {
                    self.unwind_frames(depth, stack_base);
                }
                result
            }
        }
    }

    fn unwind_frames(&mut self, depth: usize, stack_base: usize) {
        while self.frames.len() > depth {
            if let Some(frame) = self.frames.pop() {
                self.stack.truncate(frame.base);
            }
        }
        self.stack.truncate(stack_base);
    }

    fn construct(&mut self, callee: Value, args: &[Value]) -> Result<InvokeResult, VmError> {
        let Some(id) = callee.as_object() else {
            let message = format!("{} is not a constructor", self.simple_string(&callee));
            return Err(self.type_error(&message));
        };
        if let Some((target, handler)) = self.proxy_target_handler(id)? {
            if let Some(trap) = self.proxy_get_trap(&handler, "construct")? {
                let args_array = self.new_array(args.to_vec());
                let result =
                    self.call_value(trap, handler, &[target, args_array, Value::Object(id)])?;
                if !result.is_object() {
                    return Err(self.type_error("Proxy construct trap must return an object"));
                }
                return Ok(InvokeResult::Value(result));
            }
            return self.construct(target, args);
        }
        enum Kind {
            Bound {
                target: Value,
                bound_args: Vec<Value>,
            },
            Constructible,
            NotConstructible,
        }
        let kind = match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::Function(function) => {
                    if function.is_arrow
                        || function.function.is_async
                        || function.function.is_generator
                    {
                        Kind::NotConstructible
                    } else {
                        Kind::Constructible
                    }
                }
                ObjectData::Native(native) => {
                    if native.constructible {
                        Kind::Constructible
                    } else {
                        Kind::NotConstructible
                    }
                }
                ObjectData::Bound(bound) => Kind::Bound {
                    target: bound.target.clone(),
                    bound_args: bound.bound_args.clone(),
                },
                _ => Kind::NotConstructible,
            },
            None => Kind::NotConstructible,
        };
        match kind {
            Kind::NotConstructible => {
                let message = format!("{} is not a constructor", self.simple_string(&callee));
                Err(self.type_error(&message))
            }
            Kind::Bound { target, bound_args } => {
                let mut combined = bound_args;
                combined.extend_from_slice(args);
                self.construct(target, &combined)
            }
            Kind::Constructible => {
                let prototype = match self.get_prop_obj(id, &PropKey::string("prototype"))? {
                    Value::Object(proto) => proto,
                    _ => self.object_proto,
                };
                let new_object_id = self.heap.alloc(JsObject::ordinary(Some(prototype)));
                let new_object = Value::Object(new_object_id);
                match self.invoke(callee, new_object.clone(), args, Some(new_object.clone()))? {
                    InvokeResult::Frame => Ok(InvokeResult::Frame),
                    InvokeResult::Value(value) => Ok(InvokeResult::Value(if value.is_object() {
                        value
                    } else {
                        new_object
                    })),
                }
            }
        }
    }

    pub(crate) fn make_iter_result(&mut self, value: Value, done: bool) -> Value {
        let object = self.new_object();
        if let Value::Object(id) = object
            && let Some(entry) = self.heap.get_mut(id)
        {
            entry.define_data_str("value", value, true, true, true);
            entry.define_data_str("done", Value::Bool(done), true, true, true);
        }
        object
    }

    fn make_async_resume(
        &mut self,
        snapshot: FrameSnapshot,
        promise: ObjId,
        reject: bool,
    ) -> Value {
        let id = self.heap.alloc(JsObject {
            proto: Some(self.function_proto),
            props: Vec::new(),
            data: ObjectData::AsyncResume(AsyncResumeData {
                snapshot: Some(snapshot),
                promise,
                reject,
            }),
        });
        Value::Object(id)
    }

    fn set_generator_state(
        &mut self,
        gen_id: ObjId,
        state: GeneratorState,
        snapshot: Option<FrameSnapshot>,
    ) {
        if let Some(object) = self.heap.get_mut(gen_id)
            && let ObjectData::Generator(generator) = &mut object.data
        {
            generator.state = state;
            generator.snapshot = snapshot;
        }
    }

    pub(crate) fn resume_generator(
        &mut self,
        gen_id: ObjId,
        kind: GeneratorResume,
        argument: Value,
    ) -> Result<Value, VmError> {
        let (state, snapshot) = match self.heap.get_mut(gen_id) {
            Some(object) => match &mut object.data {
                ObjectData::Generator(generator) => (generator.state, generator.snapshot.take()),
                _ => return Err(self.type_error("Generator method called on a non-generator")),
            },
            None => return Err(self.type_error("invalid generator reference")),
        };
        let mut throw_on_resume = false;
        match state {
            GeneratorState::Executing => {
                return Err(self.type_error("Generator is already running"));
            }
            GeneratorState::Completed => {
                return match kind {
                    GeneratorResume::Next => Ok(self.make_iter_result(Value::Undefined, true)),
                    GeneratorResume::Return => Ok(self.make_iter_result(argument, true)),
                    GeneratorResume::Throw => Err(self.thrown(argument)),
                };
            }
            GeneratorState::SuspendedStart => match kind {
                GeneratorResume::Return => {
                    self.set_generator_state(gen_id, GeneratorState::Completed, None);
                    return Ok(self.make_iter_result(argument, true));
                }
                GeneratorResume::Throw => {
                    self.set_generator_state(gen_id, GeneratorState::Completed, None);
                    return Err(self.thrown(argument));
                }
                GeneratorResume::Next => {}
            },
            GeneratorState::SuspendedYield => match kind {
                GeneratorResume::Return => {
                    self.set_generator_state(gen_id, GeneratorState::Completed, None);
                    return Ok(self.make_iter_result(argument, true));
                }
                GeneratorResume::Throw => {
                    throw_on_resume = true;
                }
                GeneratorResume::Next => {}
            },
        }
        self.set_generator_state(gen_id, GeneratorState::Executing, None);
        let Some(snapshot) = snapshot else {
            self.set_generator_state(gen_id, GeneratorState::Completed, None);
            return Ok(self.make_iter_result(Value::Undefined, true));
        };
        if self.frames.len() >= MAX_CALL_DEPTH {
            self.set_generator_state(gen_id, GeneratorState::SuspendedYield, Some(snapshot));
            return Err(self.range_error("Maximum call stack size exceeded"));
        }
        let base = self.stack.len();
        self.stack.extend(snapshot.stack.iter().cloned());
        let pending_throw = if throw_on_resume {
            Some(argument)
        } else {
            if state == GeneratorState::SuspendedYield {
                self.stack.push(argument);
            }
            None
        };
        self.frames.push(Frame {
            chunk: snapshot.chunk,
            ip: snapshot.ip,
            env: snapshot.env,
            base,
            handlers: snapshot.handlers,
            construct: None,
            strict: snapshot.strict,
            function_name: snapshot.function_name,
            is_generator: true,
            is_async: false,
            async_promise: None,
            generator: Some(gen_id),
            pending_throw,
        });
        let depth = self.frames.len() - 1;
        self.yielded = None;
        match self.run_until(depth) {
            Ok(value) => {
                if let Some(yielded) = self.yielded.take() {
                    Ok(self.make_iter_result(yielded, false))
                } else {
                    self.set_generator_state(gen_id, GeneratorState::Completed, None);
                    Ok(self.make_iter_result(value, true))
                }
            }
            Err(error) => {
                self.set_generator_state(gen_id, GeneratorState::Completed, None);
                Err(error)
            }
        }
    }

    pub(crate) fn async_generator_resume(
        &mut self,
        gen_id: ObjId,
        kind: GeneratorResume,
        value: Value,
    ) -> Result<Value, VmError> {
        let promise = self.new_promise();
        let valid = match self.heap.get_mut(gen_id) {
            Some(object) => match &mut object.data {
                ObjectData::Generator(data) if data.is_async => {
                    data.requests.push_back(AsyncGenRequest {
                        promise,
                        kind,
                        value,
                    });
                    true
                }
                _ => false,
            },
            None => false,
        };
        if !valid {
            return Err(self.type_error("Method called on a non-async-generator"));
        }
        self.maybe_start_async_generator(gen_id)?;
        Ok(Value::Object(promise))
    }

    fn maybe_start_async_generator(&mut self, gen_id: ObjId) -> Result<(), VmError> {
        enum Action {
            Resolve {
                request: AsyncGenRequest,
                value: Value,
            },
            Reject {
                request: AsyncGenRequest,
                value: Value,
            },
            Run {
                request: AsyncGenRequest,
                state: GeneratorState,
                snapshot: Option<FrameSnapshot>,
            },
        }
        loop {
            let action = {
                let Some(object) = self.heap.get_mut(gen_id) else {
                    return Ok(());
                };
                let ObjectData::Generator(data) = &mut object.data else {
                    return Ok(());
                };
                if !data.is_async || data.state == GeneratorState::Executing {
                    return Ok(());
                }
                let Some(request) = data.requests.pop_front() else {
                    return Ok(());
                };
                if data.state == GeneratorState::Completed {
                    match request.kind {
                        GeneratorResume::Next => Action::Resolve {
                            request,
                            value: Value::Undefined,
                        },
                        GeneratorResume::Return => {
                            let value = request.value.clone();
                            Action::Resolve { request, value }
                        }
                        GeneratorResume::Throw => {
                            let value = request.value.clone();
                            Action::Reject { request, value }
                        }
                    }
                } else if request.kind == GeneratorResume::Return {
                    data.state = GeneratorState::Completed;
                    data.snapshot = None;
                    let value = request.value.clone();
                    Action::Resolve { request, value }
                } else if data.state == GeneratorState::SuspendedStart
                    && request.kind == GeneratorResume::Throw
                {
                    data.state = GeneratorState::Completed;
                    data.snapshot = None;
                    let value = request.value.clone();
                    Action::Reject { request, value }
                } else {
                    let state = data.state;
                    let snapshot = data.snapshot.take();
                    data.state = GeneratorState::Executing;
                    Action::Run {
                        request,
                        state,
                        snapshot,
                    }
                }
            };
            match action {
                Action::Resolve { request, value } => {
                    let result = self.make_iter_result(value, true);
                    self.resolve_promise(request.promise, result);
                }
                Action::Reject { request, value } => {
                    self.reject_promise(request.promise, value);
                }
                Action::Run {
                    request,
                    state,
                    snapshot,
                } => {
                    let Some(snapshot) = snapshot else {
                        self.set_generator_state(gen_id, GeneratorState::Completed, None);
                        let result = self.make_iter_result(Value::Undefined, true);
                        self.resolve_promise(request.promise, result);
                        return Ok(());
                    };
                    let base = self.stack.len();
                    self.stack.extend(snapshot.stack.iter().cloned());
                    let mut pending_throw = None;
                    if state == GeneratorState::SuspendedYield {
                        match request.kind {
                            GeneratorResume::Next => self.stack.push(request.value.clone()),
                            GeneratorResume::Throw => pending_throw = Some(request.value.clone()),
                            GeneratorResume::Return => {}
                        }
                    }
                    self.frames.push(Frame {
                        chunk: snapshot.chunk,
                        ip: snapshot.ip,
                        env: snapshot.env,
                        base,
                        handlers: snapshot.handlers,
                        construct: None,
                        strict: snapshot.strict,
                        function_name: snapshot.function_name,
                        is_generator: true,
                        is_async: true,
                        async_promise: Some(request.promise),
                        generator: Some(gen_id),
                        pending_throw,
                    });
                    let depth = self.frames.len() - 1;
                    if let Err(error) = self.run_until(depth) {
                        let reason = match error {
                            VmError::Thrown { value, .. } => value,
                            VmError::Fatal(error) => self.js_error_to_value(&error),
                        };
                        self.set_generator_state(gen_id, GeneratorState::Completed, None);
                        self.reject_promise(request.promise, reason);
                        self.microtasks
                            .push_back(Microtask::AsyncGeneratorStep { gen_id });
                    }
                    return Ok(());
                }
            }
        }
    }

    fn suspend_await(&mut self, frame_index: usize) -> Result<Value, VmError> {
        let awaited = self.pop()?;
        let Some(frame) = self.frames.get(frame_index) else {
            return Err(Self::internal_error("missing call frame"));
        };
        if !frame.is_async {
            return Err(self.syntax_error("await is only valid in async functions"));
        }
        let Some(promise) = frame.async_promise else {
            return Err(self.syntax_error("await is only valid in async functions"));
        };
        let snapshot = FrameSnapshot {
            chunk: Rc::clone(&frame.chunk),
            ip: frame.ip,
            env: frame.env,
            handlers: frame.handlers.clone(),
            strict: frame.strict,
            function_name: Rc::clone(&frame.function_name),
            stack: self.stack[frame.base..].to_vec(),
            async_promise: Some(promise),
            is_generator: frame.is_generator,
            generator: frame.generator,
        };
        let base = frame.base;
        self.frames.pop();
        self.stack.truncate(base);
        let fulfill = self.make_async_resume(snapshot.clone(), promise, false);
        let reject = self.make_async_resume(snapshot, promise, true);
        let inner = self.promise_resolve_value(awaited)?;
        self.promise_then(inner, Some(fulfill), Some(reject), None)?;
        Ok(Value::Object(promise))
    }

    // ---------------------------------------------------------------------
    // Super helpers
    // ---------------------------------------------------------------------

    fn home_object(&self, env: ObjId) -> Result<ObjId, VmError> {
        let Some(home) = self.get_env_binding(env, HOME_BINDING) else {
            return Err(VmError::Fatal(JsError::runtime(
                "TypeError",
                "super is not available in this context",
            )));
        };
        match home {
            Value::Object(id) => Ok(id),
            _ => Err(VmError::Fatal(JsError::runtime(
                "TypeError",
                "super is not available in this context",
            ))),
        }
    }

    fn super_proto(&self, env: ObjId) -> Result<Option<ObjId>, VmError> {
        let home = self.home_object(env)?;
        Ok(self.heap.get(home).and_then(|object| object.proto))
    }

    fn get_super_prop(
        &mut self,
        env: ObjId,
        key: &PropKey,
        receiver: &Value,
    ) -> Result<Value, VmError> {
        match self.super_proto(env)? {
            Some(proto) => self.get_prop_with_receiver(proto, key, receiver),
            None => Ok(Value::Undefined),
        }
    }

    fn set_super_prop(
        &mut self,
        env: ObjId,
        key: &PropKey,
        value: Value,
        receiver: &Value,
        strict: bool,
    ) -> Result<(), VmError> {
        if let Some(proto) = self.super_proto(env)? {
            let mut current = Some(proto);
            while let Some(current_id) = current {
                let (next, found) = match self.heap.get(current_id) {
                    Some(object) => (object.proto, object.get_own_property_key(key).cloned()),
                    None => (None, None),
                };
                if let Some(prop) = found {
                    match prop.value {
                        PropValue::Accessor { set, .. } => {
                            if let Some(setter) = set {
                                self.call_value(setter, receiver.clone(), &[value])?;
                                return Ok(());
                            }
                            return if strict {
                                Err(self.type_error("Cannot set property which has only a getter"))
                            } else {
                                Ok(())
                            };
                        }
                        PropValue::Data(_) => {
                            if !prop.writable {
                                return if strict {
                                    Err(self.type_error("Cannot assign to read only property"))
                                } else {
                                    Ok(())
                                };
                            }
                            break;
                        }
                    }
                }
                current = next;
            }
        }
        self.set_prop_on_receiver(receiver, key, value, strict)
    }

    fn set_prop_on_receiver(
        &mut self,
        receiver: &Value,
        key: &PropKey,
        value: Value,
        strict: bool,
    ) -> Result<(), VmError> {
        self.set_prop_value_key(receiver, key, value, strict)
    }

    fn super_constructor(&mut self, env: ObjId) -> Result<Value, VmError> {
        let home = self.home_object(env)?;
        let proto = self.heap.get(home).and_then(|object| object.proto);
        let Some(proto) = proto else {
            return Err(self.type_error("Super constructor is not a constructor"));
        };
        let constructor = self.get_prop_obj(proto, &PropKey::string("constructor"))?;
        if !self.is_callable(&constructor) {
            return Err(self.type_error("Super constructor is not a constructor"));
        }
        Ok(constructor)
    }

    // ---------------------------------------------------------------------
    // Garbage collection
    // ---------------------------------------------------------------------

    fn should_collect(&self) -> bool {
        self.gc_pause == 0 && self.heap.live_count() >= self.heap.next_gc
    }

    pub(crate) fn collect_garbage(&mut self) {
        let mut roots = vec![
            self.global_env,
            self.object_proto,
            self.array_proto,
            self.function_proto,
            self.string_proto,
            self.number_proto,
            self.boolean_proto,
            self.error_proto,
            self.iterator_proto,
            self.promise_proto,
            self.generator_proto,
            self.async_generator_proto,
            self.map_proto,
            self.set_proto,
            self.regexp_proto,
            self.date_proto,
            self.symbol_proto,
            self.bigint_proto,
            self.array_buffer_proto,
            self.typed_array_proto,
            self.data_view_proto,
            self.weakmap_proto,
            self.weakset_proto,
            self.text_encoder_proto,
            self.text_decoder_proto,
        ];
        roots.extend_from_slice(&self.typed_array_protos);
        roots.extend_from_slice(&self.extra_roots);
        for (promise, reason) in &self.unhandled_rejections {
            roots.push(*promise);
            if let Value::Object(id) = reason {
                roots.push(*id);
            }
        }
        for (env, namespace) in self.module_cache.values() {
            roots.push(*env);
            roots.push(*namespace);
        }
        for value in &self.stack {
            if let Value::Object(id) = value {
                roots.push(*id);
            }
        }
        for frame in &self.frames {
            roots.push(frame.env);
            for handler in &frame.handlers {
                roots.push(handler.env);
            }
            if let Some(Value::Object(id)) = &frame.construct {
                roots.push(*id);
            }
            if let Some(id) = frame.async_promise {
                roots.push(id);
            }
            if let Some(id) = frame.generator {
                roots.push(id);
            }
        }
        if let Value::Object(id) = &self.completion {
            roots.push(*id);
        }
        if let Some(Value::Object(id)) = &self.yielded {
            roots.push(*id);
        }
        for job in &self.microtasks {
            match job {
                Microtask::Reaction {
                    handler,
                    finally,
                    derived,
                    argument,
                    ..
                } => {
                    roots.push(*derived);
                    if let Some(Value::Object(id)) = handler {
                        roots.push(*id);
                    }
                    if let Some(Value::Object(id)) = finally {
                        roots.push(*id);
                    }
                    if let Value::Object(id) = argument {
                        roots.push(*id);
                    }
                }
                Microtask::Callback { callback, args } => {
                    if let Value::Object(id) = callback {
                        roots.push(*id);
                    }
                    for arg in args {
                        if let Value::Object(id) = arg {
                            roots.push(*id);
                        }
                    }
                }
                Microtask::Thenable {
                    then,
                    thenable,
                    resolve,
                    reject,
                } => {
                    for value in [then, thenable, resolve, reject] {
                        if let Value::Object(id) = value {
                            roots.push(*id);
                        }
                    }
                }
                Microtask::DynamicImport { promise, .. } => {
                    roots.push(*promise);
                }
                Microtask::AsyncGeneratorStep { gen_id } => {
                    roots.push(*gen_id);
                }
            }
        }
        for timer in &self.timers {
            if let Value::Object(id) = &timer.callback {
                roots.push(*id);
            }
            for arg in &timer.args {
                if let Value::Object(id) = arg {
                    roots.push(*id);
                }
            }
        }
        self.heap.collect(roots);
    }

    // ---------------------------------------------------------------------
    // Script execution
    // ---------------------------------------------------------------------

    /// Evaluates source in the global environment from inside the VM
    /// (used by the `Function` constructor).
    pub(crate) fn eval_source_in_global(&mut self, source: &str) -> Result<Value, VmError> {
        let statements = match crate::parser::parse_program(source, "<Function>") {
            Ok(statements) => statements,
            Err(JsError::Syntax { message, .. }) => return Err(self.syntax_error(&message)),
            Err(other) => return Err(VmError::Fatal(other)),
        };
        let chunk = crate::compiler::compile_program(&statements, "<Function>");
        let saved_completion = std::mem::replace(&mut self.completion, Value::Undefined);
        let depth = self.frames.len();
        let stack_base = self.stack.len();
        self.frames.push(Frame {
            chunk,
            ip: 0,
            env: self.global_env,
            base: stack_base,
            handlers: Vec::new(),
            construct: None,
            strict: false,
            function_name: Rc::from("<Function>"),
            is_generator: false,
            is_async: false,
            async_promise: None,
            generator: None,
            pending_throw: None,
        });
        let result = self.run_until(depth);
        if result.is_err() {
            self.unwind_frames(depth, stack_base);
        }
        let value = self.completion.clone();
        self.completion = saved_completion;
        match result {
            Ok(_) => Ok(value),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn eval_module_source(&mut self, source: &str, url: &str) -> Result<ObjId, VmError> {
        self.eval_module_loaded(url, source)
    }

    pub(crate) fn eval_dynamic_import(
        &mut self,
        specifier: &str,
        importer: &str,
    ) -> Result<ObjId, VmError> {
        self.load_and_eval_module(specifier, importer)
    }

    fn load_and_eval_module(&mut self, specifier: &str, importer: &str) -> Result<ObjId, VmError> {
        let loaded = match self.module_loader.as_mut() {
            Some(loader) => loader(specifier, importer),
            None => {
                return Err(VmError::Fatal(JsError::runtime(
                    "Error",
                    "No module loader is installed",
                )));
            }
        };
        let loaded = loaded.map_err(VmError::Fatal)?;
        if let Some((_, namespace)) = self.module_cache.get(&loaded.url) {
            return Ok(*namespace);
        }
        self.eval_module_loaded(&loaded.url, &loaded.source)
    }

    fn eval_module_loaded(&mut self, url: &str, source: &str) -> Result<ObjId, VmError> {
        if let Some((_, namespace)) = self.module_cache.get(url) {
            return Ok(*namespace);
        }
        if self.module_loading.iter().any(|item| item == url) {
            return Err(VmError::Fatal(JsError::runtime(
                "Error",
                "Circular module dependency is not supported",
            )));
        }
        let module = crate::parser::parse_module(source, url).map_err(VmError::Fatal)?;
        self.module_loading.push(url.to_string());
        let result = self.eval_parsed_module(url, &module);
        self.module_loading.pop();
        result
    }

    fn eval_parsed_module(&mut self, url: &str, module: &Module) -> Result<ObjId, VmError> {
        let mut imported_namespaces: Vec<(String, ObjId)> = Vec::new();
        for import in &module.imports {
            if imported_namespaces
                .iter()
                .any(|(source, _)| source == &import.source)
            {
                continue;
            }
            let namespace = self.load_and_eval_module(&import.source, url)?;
            imported_namespaces.push((import.source.clone(), namespace));
        }
        let mut star_namespaces = Vec::new();
        for export_all in &module.export_all {
            let namespace = self.load_and_eval_module(&export_all.source, url)?;
            star_namespaces.push(namespace);
        }

        let env = self.new_env(Some(self.global_env), Some(Value::Undefined));
        let import_meta = self.new_object();
        if let Some(meta_id) = import_meta.as_object() {
            self.set_prop_obj(meta_id, &PropKey::string("url"), Value::string(url), false)?;
        }
        self.push_binding(env, Rc::from("\0import_meta"), import_meta, false);

        for import in &module.imports {
            let Some(namespace) = imported_namespaces
                .iter()
                .find(|(source, _)| source == &import.source)
                .map(|(_, namespace)| *namespace)
            else {
                continue;
            };
            for binding in &import.bindings {
                let value = match &binding.imported {
                    ImportedBinding::Namespace => Value::Object(namespace),
                    ImportedBinding::Default => self.get_prop_value_key(
                        &Value::Object(namespace),
                        &PropKey::string("default"),
                    )?,
                    ImportedBinding::Named(name) => self.get_prop_value_key(
                        &Value::Object(namespace),
                        &PropKey::string(name.as_str()),
                    )?,
                };
                self.push_binding(env, Rc::from(binding.local.as_str()), value, false);
            }
        }

        let chunk = compile_module(&module.body, url);
        self.run_chunk_in_env(chunk, env)?;

        let namespace = self.heap.alloc(JsObject::ordinary(None));
        let mut defined: Vec<String> = Vec::new();
        for export in &module.exports {
            let env_copy = env;
            let local_name: Rc<str> = Rc::from(export.local.as_str());
            let getter = self.alloc_native(
                &format!("get {}", export.exported),
                move |vm, _this, _args| {
                    Ok(vm
                        .env_binding_value(env_copy, &local_name)
                        .unwrap_or(Value::Undefined))
                },
                false,
            );
            self.define_accessor(
                namespace,
                PropKey::string(export.exported.as_str()),
                Some(Value::Object(getter)),
                None,
                true,
            );
            defined.push(export.exported.clone());
        }
        for star in star_namespaces {
            let keys = self.own_property_keys(star, true, false)?;
            for key in keys {
                let PropKey::Str(name) = key else {
                    continue;
                };
                if name.as_ref() == "default" || defined.iter().any(|item| item == name.as_ref()) {
                    continue;
                }
                let star_copy = star;
                let key_copy = Rc::clone(&name);
                let getter = self.alloc_native(
                    &format!("get {}", name),
                    move |vm, _this, _args| {
                        vm.get_prop_value_key(
                            &Value::Object(star_copy),
                            &PropKey::Str(Rc::clone(&key_copy)),
                        )
                    },
                    false,
                );
                self.define_accessor(
                    namespace,
                    PropKey::Str(Rc::clone(&name)),
                    Some(Value::Object(getter)),
                    None,
                    true,
                );
                defined.push(name.to_string());
            }
        }
        self.module_cache.insert(url.to_string(), (env, namespace));
        Ok(namespace)
    }

    fn run_chunk_in_env(&mut self, chunk: Rc<Chunk>, env: ObjId) -> Result<Value, VmError> {
        let saved_completion = std::mem::replace(&mut self.completion, Value::Undefined);
        let depth = self.frames.len();
        let stack_base = self.stack.len();
        let strict = chunk.strict;
        self.frames.push(Frame {
            chunk,
            ip: 0,
            env,
            base: stack_base,
            handlers: Vec::new(),
            construct: None,
            strict,
            function_name: Rc::from("<module>"),
            is_generator: false,
            is_async: false,
            async_promise: None,
            generator: None,
            pending_throw: None,
        });
        let result = self.run_until(depth);
        if result.is_err() {
            self.unwind_frames(depth, stack_base);
        }
        let value = std::mem::replace(&mut self.completion, saved_completion);
        match result {
            Ok(_) => Ok(value),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn run_script(&mut self, chunk: Rc<Chunk>) -> Result<Value, JsError> {
        self.completion = Value::Undefined;
        let depth = self.frames.len();
        let stack_base = self.stack.len();
        let strict = chunk.strict;
        self.frames.push(Frame {
            chunk,
            ip: 0,
            env: self.global_env,
            base: stack_base,
            handlers: Vec::new(),
            construct: None,
            strict,
            function_name: Rc::from("<script>"),
            is_generator: false,
            is_async: false,
            async_promise: None,
            generator: None,
            pending_throw: None,
        });
        let result = self.run_until(depth);
        if result.is_err() {
            self.unwind_frames(depth, stack_base);
        }
        match result {
            Ok(_) => Ok(self.completion.clone()),
            Err(VmError::Fatal(error)) => Err(error),
            Err(VmError::Thrown { value, stack }) => Err(self.thrown_to_error(value, stack)),
        }
    }

    fn capture_stack(&self) -> Vec<StackFrame> {
        let mut frames = Vec::new();
        for frame in self.frames.iter().rev() {
            let index = frame.ip.saturating_sub(1);
            let location = frame
                .chunk
                .locations
                .get(index)
                .copied()
                .unwrap_or_default();
            frames.push(StackFrame {
                function: frame.function_name.to_string(),
                filename: frame.chunk.source_name.to_string(),
                line: location.line,
                column: location.column,
            });
        }
        frames
    }

    fn unwind_to_handler(&mut self, stop_depth: usize, value: &Value) -> Unwind {
        loop {
            if self.frames.len() <= stop_depth {
                return Unwind::Propagate;
            }
            let has_handler = self
                .frames
                .last()
                .is_some_and(|frame| !frame.handlers.is_empty());
            if has_handler {
                let handler = self
                    .frames
                    .last_mut()
                    .and_then(|frame| frame.handlers.pop());
                if let Some(handler) = handler {
                    self.stack.truncate(handler.stack_len);
                    if let Some(frame) = self.frames.last_mut() {
                        frame.env = handler.env;
                        frame.ip = handler.catch_ip;
                    }
                    self.stack.push(value.clone());
                    return Unwind::Handled;
                }
            }
            if let Some(frame) = self.frames.pop() {
                self.stack.truncate(frame.base);
                if let Some(promise) = frame.async_promise {
                    if frame.is_generator
                        && let Some(gen_id) = frame.generator
                    {
                        self.set_generator_state(gen_id, GeneratorState::Completed, None);
                        self.microtasks
                            .push_back(Microtask::AsyncGeneratorStep { gen_id });
                    }
                    self.reject_promise(promise, value.clone());
                    return Unwind::Async(Value::Object(promise));
                }
            }
        }
    }

    fn handle_thrown(
        &mut self,
        stop_depth: usize,
        value: Value,
        stack: Vec<StackFrame>,
    ) -> Result<Option<Value>, VmError> {
        let stack = if stack.is_empty() {
            self.capture_stack()
        } else {
            stack
        };
        match self.unwind_to_handler(stop_depth, &value) {
            Unwind::Handled => Ok(None),
            Unwind::Async(promise_value) => {
                if self.frames.len() <= stop_depth {
                    Ok(Some(promise_value))
                } else {
                    self.stack.push(promise_value);
                    Ok(None)
                }
            }
            Unwind::Propagate => Err(VmError::Thrown { value, stack }),
        }
    }

    fn run_until(&mut self, stop_depth: usize) -> Result<Value, VmError> {
        loop {
            if self.should_collect() {
                self.collect_garbage();
            }
            let frame_index = match self.frames.len().checked_sub(1) {
                Some(index) if self.frames.len() > stop_depth => index,
                _ => return Err(Self::internal_error("no active call frame")),
            };
            let pending_throw = self
                .frames
                .get_mut(frame_index)
                .and_then(|frame| frame.pending_throw.take());
            if let Some(value) = pending_throw {
                if let Some(result) = self.handle_thrown(stop_depth, value, Vec::new())? {
                    return Ok(result);
                }
                continue;
            }
            let op = {
                let frame = match self.frames.get(frame_index) {
                    Some(frame) => frame,
                    None => return Err(Self::internal_error("missing call frame")),
                };
                match frame.chunk.code.get(frame.ip) {
                    Some(op) => op.clone(),
                    None => return Err(Self::internal_error("bytecode ended without return")),
                }
            };
            self.frames[frame_index].ip += 1;
            match self.exec_op(frame_index, op) {
                Ok(Step::Continue) => {}
                Ok(Step::Jump(target)) => {
                    if let Some(frame) = self.frames.get_mut(frame_index) {
                        frame.ip = target;
                    }
                }
                Ok(Step::Return(value)) => {
                    let Some(frame) = self.frames.pop() else {
                        return Err(Self::internal_error("missing call frame"));
                    };
                    self.stack.truncate(frame.base);
                    let final_value = match frame.construct {
                        Some(new_object) if !value.is_object() => new_object,
                        _ => value,
                    };
                    if let Some(promise) = frame.async_promise {
                        if frame.is_generator {
                            let result = self.make_iter_result(final_value, true);
                            self.resolve_promise(promise, result);
                            if let Some(gen_id) = frame.generator {
                                self.set_generator_state(gen_id, GeneratorState::Completed, None);
                                self.microtasks
                                    .push_back(Microtask::AsyncGeneratorStep { gen_id });
                            }
                        } else {
                            self.resolve_promise(promise, final_value);
                        }
                        let promise_value = Value::Object(promise);
                        if self.frames.len() <= stop_depth {
                            return Ok(promise_value);
                        }
                        self.stack.push(promise_value);
                        continue;
                    }
                    if self.frames.len() <= stop_depth {
                        return Ok(final_value);
                    }
                    self.stack.push(final_value);
                }
                Ok(Step::Yield(value)) => {
                    if self.frames.len() <= stop_depth {
                        return Ok(value);
                    }
                    return Err(Self::internal_error(
                        "generator yielded across an active caller frame",
                    ));
                }
                Ok(Step::Await(promise)) => {
                    if self.frames.len() <= stop_depth {
                        return Ok(promise);
                    }
                    self.stack.push(promise);
                }
                Err(VmError::Thrown { value, mut stack }) => {
                    if stack.is_empty() {
                        stack = self.capture_stack();
                    }
                    if let Some(result) = self.handle_thrown(stop_depth, value, stack)? {
                        return Ok(result);
                    }
                }
                Err(error @ VmError::Fatal(_)) => return Err(error),
            }
        }
    }

    fn pop(&mut self) -> Result<Value, VmError> {
        self.stack
            .pop()
            .ok_or_else(|| Self::internal_error("operand stack underflow"))
    }

    fn pop_args(&mut self, count: u32) -> Result<Vec<Value>, VmError> {
        let count = count as usize;
        if self.stack.len() < count {
            return Err(Self::internal_error("operand stack underflow"));
        }
        let start = self.stack.len() - count;
        Ok(self.stack.split_off(start))
    }

    fn exec_op(&mut self, frame_index: usize, op: Op) -> Result<Step, VmError> {
        let current_env = |vm: &Vm| -> Result<ObjId, VmError> {
            vm.frames
                .get(frame_index)
                .map(|frame| frame.env)
                .ok_or_else(|| Self::internal_error("missing call frame"))
        };
        let current_strict = self
            .frames
            .get(frame_index)
            .map(|frame| frame.strict)
            .unwrap_or(false);
        match op {
            Op::Const(index) => {
                let value = {
                    let frame = self
                        .frames
                        .get(frame_index)
                        .ok_or_else(|| Self::internal_error("missing call frame"))?;
                    frame
                        .chunk
                        .constants
                        .get(index as usize)
                        .cloned()
                        .ok_or_else(|| Self::internal_error("constant index out of bounds"))?
                };
                self.stack.push(value);
            }
            Op::Undefined => self.stack.push(Value::Undefined),
            Op::Null => self.stack.push(Value::Null),
            Op::True => self.stack.push(Value::Bool(true)),
            Op::False => self.stack.push(Value::Bool(false)),
            Op::Pop => {
                self.pop()?;
            }
            Op::Dup => {
                let value = self
                    .stack
                    .last()
                    .cloned()
                    .ok_or_else(|| Self::internal_error("operand stack underflow"))?;
                self.stack.push(value);
            }
            Op::Dup2 => {
                let len = self.stack.len();
                if len < 2 {
                    return Err(Self::internal_error("operand stack underflow"));
                }
                let first = self.stack[len - 2].clone();
                let second = self.stack[len - 1].clone();
                self.stack.push(first);
                self.stack.push(second);
            }
            Op::Swap => {
                let len = self.stack.len();
                if len < 2 {
                    return Err(Self::internal_error("operand stack underflow"));
                }
                self.stack.swap(len - 1, len - 2);
            }
            Op::Rotate3 => {
                let len = self.stack.len();
                if len < 3 {
                    return Err(Self::internal_error("operand stack underflow"));
                }
                let a = self.stack[len - 3].clone();
                let b = self.stack[len - 2].clone();
                let c = self.stack[len - 1].clone();
                self.stack[len - 3] = b;
                self.stack[len - 2] = c;
                self.stack[len - 1] = a;
            }
            Op::GetName(name) => {
                let env = current_env(self)?;
                let value = self.get_name(env, &name)?;
                self.stack.push(value);
            }
            Op::SetName(name) => {
                let value = self
                    .stack
                    .last()
                    .cloned()
                    .ok_or_else(|| Self::internal_error("operand stack underflow"))?;
                let env = current_env(self)?;
                self.set_name(env, &name, value, current_strict)?;
            }
            Op::TypeOfName(name) => {
                let env = current_env(self)?;
                let text = match self.find_binding(env, &name) {
                    None => "undefined",
                    Some((owner, index)) => {
                        let binding = self.heap.get(owner).and_then(|object| match &object.data {
                            ObjectData::Environment(data) => data.bindings.get(index),
                            _ => None,
                        });
                        match binding {
                            Some(binding) if !binding.initialized => {
                                return Err(self.reference_error(&format!(
                                    "Cannot access '{name}' before initialization"
                                )));
                            }
                            Some(binding) => self.type_of(&binding.value),
                            None => "undefined",
                        }
                    }
                };
                self.stack.push(Value::string(text));
            }
            Op::DeleteName(name) => {
                if current_strict {
                    return Err(self.type_error(&format!("Cannot delete identifier '{name}'")));
                }
                self.stack.push(Value::Bool(false));
            }
            Op::DeclareVar(name) => {
                let env = current_env(self)?;
                self.declare_var(env, name);
            }
            Op::DeclareLet(name, mutable) => {
                let env = current_env(self)?;
                self.declare_let(env, name, mutable);
            }
            Op::PushEnv => {
                let env = current_env(self)?;
                let child = self.new_env(Some(env), None);
                if let Some(frame) = self.frames.get_mut(frame_index) {
                    frame.env = child;
                }
            }
            Op::PopEnv => {
                let env = current_env(self)?;
                let parent = self.heap.get(env).and_then(|object| match &object.data {
                    ObjectData::Environment(data) => data.parent,
                    _ => None,
                });
                let Some(parent) = parent else {
                    return Err(Self::internal_error("cannot pop root environment"));
                };
                if let Some(frame) = self.frames.get_mut(frame_index) {
                    frame.env = parent;
                }
            }
            Op::CloneEnv => {
                let env = current_env(self)?;
                let (parent, this_value, bindings) = match self.heap.get(env) {
                    Some(object) => match &object.data {
                        ObjectData::Environment(data) => (
                            data.parent,
                            data.this_value.clone(),
                            data.bindings
                                .iter()
                                .map(|binding| {
                                    Binding::new(
                                        Rc::clone(&binding.name),
                                        binding.value.clone(),
                                        binding.mutable,
                                        binding.initialized,
                                    )
                                })
                                .collect::<Vec<_>>(),
                        ),
                        _ => return Err(Self::internal_error("CloneEnv on non-environment")),
                    },
                    None => return Err(Self::internal_error("invalid environment")),
                };
                let new_env = self.new_env(parent, this_value);
                if let Some(object) = self.heap.get_mut(new_env)
                    && let ObjectData::Environment(data) = &mut object.data
                {
                    data.bindings = bindings;
                }
                if let Some(frame) = self.frames.get_mut(frame_index) {
                    frame.env = new_env;
                }
            }
            Op::GetThis => {
                let env = current_env(self)?;
                let value = self.get_this(env);
                self.stack.push(value);
            }
            Op::GetProp(name) => {
                let target = self.pop()?;
                let value = self.get_prop_value(&target, &name)?;
                self.stack.push(value);
            }
            Op::SetProp(name) => {
                let value = self.pop()?;
                let target = self.pop()?;
                self.set_prop_value(&target, &name, value.clone(), current_strict)?;
                self.stack.push(value);
            }
            Op::DefineProp(name) => {
                let value = self.pop()?;
                let target = self.pop()?;
                let Some(id) = target.as_object() else {
                    return Err(self.type_error("cannot define property on non-object"));
                };
                if let Some(object) = self.heap.get_mut(id) {
                    object.define_data(PropKey::string(name), value, true, true, true);
                }
                self.stack.push(target);
            }
            Op::DefinePropKey => {
                let value = self.pop()?;
                let key = self.pop()?;
                let target = self.pop()?;
                let Some(id) = target.as_object() else {
                    return Err(self.type_error("cannot define property on non-object"));
                };
                let key = self.coerce_property_key(&key)?;
                if let Some(object) = self.heap.get_mut(id) {
                    object.define_data(key, value, true, true, true);
                }
                self.stack.push(target);
            }
            Op::DefineMethod(name, enumerable) => {
                let value = self.pop()?;
                let target = self.pop()?;
                let Some(id) = target.as_object() else {
                    return Err(self.type_error("cannot define method on non-object"));
                };
                self.set_closure_home(&value, id);
                if let Some(object) = self.heap.get_mut(id) {
                    object.define_data(PropKey::string(name), value, true, enumerable, true);
                }
                self.stack.push(target);
            }
            Op::DefineMethodKey(enumerable) => {
                let value = self.pop()?;
                let key = self.pop()?;
                let target = self.pop()?;
                let Some(id) = target.as_object() else {
                    return Err(self.type_error("cannot define method on non-object"));
                };
                let key = self.coerce_property_key(&key)?;
                self.set_closure_home(&value, id);
                if let Some(object) = self.heap.get_mut(id) {
                    object.define_data(key, value, true, enumerable, true);
                }
                self.stack.push(target);
            }
            Op::DefineAccessor {
                key,
                get,
                enumerable,
            } => {
                let value = self.pop()?;
                let target = self.pop()?;
                let Some(id) = target.as_object() else {
                    return Err(self.type_error("cannot define accessor on non-object"));
                };
                self.set_closure_home(&value, id);
                if let Some(object) = self.heap.get_mut(id) {
                    define_accessor_on(
                        object,
                        PropKey::string(key),
                        if get { Some(value.clone()) } else { None },
                        if get { None } else { Some(value) },
                        enumerable,
                    );
                }
                self.stack.push(target);
            }
            Op::DefineAccessorKey { get, enumerable } => {
                let value = self.pop()?;
                let key = self.pop()?;
                let target = self.pop()?;
                let Some(id) = target.as_object() else {
                    return Err(self.type_error("cannot define accessor on non-object"));
                };
                let key = self.coerce_property_key(&key)?;
                self.set_closure_home(&value, id);
                if let Some(object) = self.heap.get_mut(id) {
                    define_accessor_on(
                        object,
                        key,
                        if get { Some(value.clone()) } else { None },
                        if get { None } else { Some(value) },
                        enumerable,
                    );
                }
                self.stack.push(target);
            }
            Op::ObjectSpread => {
                let source = self.pop()?;
                let Some(target_id) = self.stack.last().and_then(Value::as_object) else {
                    return Err(Self::internal_error("ObjectSpread target is not an object"));
                };
                if !matches!(source, Value::Undefined | Value::Null)
                    && let Some(source_id) = source.as_object()
                {
                    let keys = self.own_property_keys(source_id, true, false)?;
                    for key in keys {
                        if matches!(key, PropKey::Sym(_)) {
                            continue;
                        }
                        let value = self.get_prop_value_key(&Value::Object(source_id), &key)?;
                        if let Some(target) = self.heap.get_mut(target_id) {
                            target.define_data(key, value, true, true, true);
                        }
                    }
                }
            }
            Op::ObjectRest => {
                let excluded_value = self.pop()?;
                let source = self.pop()?;
                if source.is_nullish() {
                    return Err(self.type_error("Cannot destructure null or undefined"));
                }
                let mut excluded: Vec<Rc<str>> = Vec::new();
                if let Some(excluded_id) = excluded_value.as_object()
                    && let Some(object) = self.heap.get(excluded_id)
                    && let ObjectData::Array(elements) = &object.data
                {
                    for element in elements {
                        if let Value::String(text) = element {
                            excluded.push(Rc::clone(text));
                        }
                    }
                }
                let rest = self.new_object();
                let Some(rest_id) = rest.as_object() else {
                    return Err(Self::internal_error("failed to allocate rest object"));
                };
                if let Some(source_id) = source.as_object() {
                    let keys = self.own_property_keys(source_id, true, false)?;
                    for key in keys {
                        let PropKey::Str(name) = &key else {
                            continue;
                        };
                        if excluded.iter().any(|item| item.as_ref() == name.as_ref()) {
                            continue;
                        }
                        let value = self.get_prop_value_key(&Value::Object(source_id), &key)?;
                        if let Some(target) = self.heap.get_mut(rest_id) {
                            target.define_data(key, value, true, true, true);
                        }
                    }
                }
                self.stack.push(rest);
            }
            Op::GetIndex => {
                let key = self.pop()?;
                let target = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let value = self.get_prop_value_key(&target, &key)?;
                self.stack.push(value);
            }
            Op::SetIndex => {
                let value = self.pop()?;
                let key = self.pop()?;
                let target = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                self.set_prop_value_key(&target, &key, value.clone(), current_strict)?;
                self.stack.push(value);
            }
            Op::DeleteProp(name) => {
                let target = self.pop()?;
                let result = match &target {
                    Value::Object(id) => {
                        self.delete_prop_obj(*id, &PropKey::string(name), current_strict)?
                    }
                    Value::Undefined | Value::Null => {
                        return Err(self.type_error("Cannot convert undefined or null to object"));
                    }
                    _ => true,
                };
                self.stack.push(Value::Bool(result));
            }
            Op::DeleteIndex => {
                let key = self.pop()?;
                let target = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let result = match &target {
                    Value::Object(id) => self.delete_prop_obj(*id, &key, current_strict)?,
                    Value::Undefined | Value::Null => {
                        return Err(self.type_error("Cannot convert undefined or null to object"));
                    }
                    _ => true,
                };
                self.stack.push(Value::Bool(result));
            }
            Op::GetSuperProp(name) => {
                let env = current_env(self)?;
                let receiver = self.get_this(env);
                let value = self.get_super_prop(env, &PropKey::string(name), &receiver)?;
                self.stack.push(value);
            }
            Op::SetSuperProp(name) => {
                let value = self.pop()?;
                let env = current_env(self)?;
                let receiver = self.get_this(env);
                self.set_super_prop(
                    env,
                    &PropKey::string(name),
                    value.clone(),
                    &receiver,
                    current_strict,
                )?;
                self.stack.push(value);
            }
            Op::GetSuperIndex => {
                let key = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let env = current_env(self)?;
                let receiver = self.get_this(env);
                let value = self.get_super_prop(env, &key, &receiver)?;
                self.stack.push(value);
            }
            Op::SetSuperIndex => {
                let value = self.pop()?;
                let key = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let env = current_env(self)?;
                let receiver = self.get_this(env);
                self.set_super_prop(env, &key, value.clone(), &receiver, current_strict)?;
                self.stack.push(value);
            }
            Op::CallSuper(argc) => {
                let args = self.pop_args(argc)?;
                let env = current_env(self)?;
                let this = self.get_this(env);
                let constructor = self.super_constructor(env)?;
                let result = match self.invoke(constructor, this.clone(), &args, Some(this))? {
                    InvokeResult::Value(value) => value,
                    InvokeResult::Frame => {
                        let depth = self.frames.len() - 1;
                        self.run_until(depth)?
                    }
                };
                self.stack.push(result);
            }
            Op::CallSuperArray => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let env = current_env(self)?;
                let this = self.get_this(env);
                let constructor = self.super_constructor(env)?;
                let result = match self.invoke(constructor, this.clone(), &args, Some(this))? {
                    InvokeResult::Value(value) => value,
                    InvokeResult::Frame => {
                        let depth = self.frames.len() - 1;
                        self.run_until(depth)?
                    }
                };
                self.stack.push(result);
            }
            Op::CallSuperMethod(name, argc) => {
                let args = self.pop_args(argc)?;
                self.call_super_method_named(&name, args)?;
            }
            Op::CallSuperMethodArray(name) => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                self.call_super_method_named(&name, args)?;
            }
            Op::CallSuperIndex(argc) => {
                let args = self.pop_args(argc)?;
                let key = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                self.call_super_method_key(&key, args)?;
            }
            Op::CallSuperIndexArray => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let key = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                self.call_super_method_key(&key, args)?;
            }
            Op::NewObject => {
                let value = self.new_object();
                self.stack.push(value);
            }
            Op::NewArray(count) => {
                let elements = self.pop_args(count)?;
                let array = self.new_array(elements);
                self.stack.push(array);
            }
            Op::ArrayAppend => {
                let value = self.pop()?;
                let Some(Value::Object(id)) = self.stack.last().cloned() else {
                    return Err(Self::internal_error("ArrayAppend target is not an array"));
                };
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                {
                    elements.push(value);
                }
            }
            Op::ArraySpread => {
                let iterable = self.pop()?;
                let Some(Value::Object(id)) = self.stack.last().cloned() else {
                    return Err(Self::internal_error("ArraySpread target is not an array"));
                };
                let values = self.collect_iterable(&iterable)?;
                if let Some(object) = self.heap.get_mut(id)
                    && let ObjectData::Array(elements) = &mut object.data
                {
                    elements.extend(values);
                }
            }
            Op::MakeRegExp(pattern, flags) => {
                let value = self.make_regexp(&pattern, &flags)?;
                self.stack.push(value);
            }
            Op::ImportDynamic(importer) => {
                let specifier_value = self.pop()?;
                let specifier = self.coerce_string(&specifier_value)?;
                let promise = self.new_promise();
                self.microtasks.push_back(Microtask::DynamicImport {
                    specifier,
                    importer: importer.to_string(),
                    promise,
                });
                self.stack.push(Value::Object(promise));
            }
            Op::Closure(index) => {
                let proto = {
                    let frame = self
                        .frames
                        .get(frame_index)
                        .ok_or_else(|| Self::internal_error("missing call frame"))?;
                    frame
                        .chunk
                        .functions
                        .get(index as usize)
                        .cloned()
                        .ok_or_else(|| Self::internal_error("function index out of bounds"))?
                };
                let env = current_env(self)?;
                let closure = self.make_closure(proto, env);
                self.stack.push(closure);
            }
            Op::InitClass { has_super } => {
                let super_value = if has_super { Some(self.pop()?) } else { None };
                let constructor = self.pop()?;
                self.init_class(constructor.clone(), super_value, has_super)?;
                self.stack.push(constructor);
            }
            Op::Call(argc) => {
                let args = self.pop_args(argc)?;
                let callee = self.pop()?;
                if let InvokeResult::Value(value) =
                    self.invoke(callee, Value::Undefined, &args, None)?
                {
                    self.stack.push(value);
                }
            }
            Op::CallArray => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let callee = self.pop()?;
                if let InvokeResult::Value(value) =
                    self.invoke(callee, Value::Undefined, &args, None)?
                {
                    self.stack.push(value);
                }
            }
            Op::CallMethod(name, argc) => {
                let args = self.pop_args(argc)?;
                let target = self.pop()?;
                let method = self.get_prop_value(&target, &name)?;
                if !self.is_callable(&method) {
                    return Err(self.type_error(&format!("{name} is not a function")));
                }
                if let InvokeResult::Value(value) = self.invoke(method, target, &args, None)? {
                    self.stack.push(value);
                }
            }
            Op::CallMethodArray(name) => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let target = self.pop()?;
                let method = self.get_prop_value(&target, &name)?;
                if !self.is_callable(&method) {
                    return Err(self.type_error(&format!("{name} is not a function")));
                }
                if let InvokeResult::Value(value) = self.invoke(method, target, &args, None)? {
                    self.stack.push(value);
                }
            }
            Op::CallIndex(argc) => {
                let args = self.pop_args(argc)?;
                let key = self.pop()?;
                let target = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let method = self.get_prop_value_key(&target, &key)?;
                if !self.is_callable(&method) {
                    return Err(self.type_error("property is not a function"));
                }
                if let InvokeResult::Value(value) = self.invoke(method, target, &args, None)? {
                    self.stack.push(value);
                }
            }
            Op::CallIndexArray => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let key = self.pop()?;
                let target = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let method = self.get_prop_value_key(&target, &key)?;
                if !self.is_callable(&method) {
                    return Err(self.type_error("property is not a function"));
                }
                if let InvokeResult::Value(value) = self.invoke(method, target, &args, None)? {
                    self.stack.push(value);
                }
            }
            Op::CallWithThis(argc) => {
                let args = self.pop_args(argc)?;
                let this = self.pop()?;
                let callee = self.pop()?;
                if let InvokeResult::Value(value) = self.invoke(callee, this, &args, None)? {
                    self.stack.push(value);
                }
            }
            Op::CallWithThisArray => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let this = self.pop()?;
                let callee = self.pop()?;
                if let InvokeResult::Value(value) = self.invoke(callee, this, &args, None)? {
                    self.stack.push(value);
                }
            }
            Op::Construct(argc) => {
                let args = self.pop_args(argc)?;
                let callee = self.pop()?;
                if let InvokeResult::Value(value) = self.construct(callee, &args)? {
                    self.stack.push(value);
                }
            }
            Op::ConstructArray => {
                let args_value = self.pop()?;
                let args = self.array_elements_from_value(&args_value)?;
                let callee = self.pop()?;
                if let InvokeResult::Value(value) = self.construct(callee, &args)? {
                    self.stack.push(value);
                }
            }
            Op::Return => {
                let value = self.pop()?;
                return Ok(Step::Return(value));
            }
            Op::Yield => {
                let value = self.pop()?;
                let Some(frame) = self.frames.get(frame_index) else {
                    return Err(Self::internal_error("missing call frame"));
                };
                if !frame.is_generator {
                    return Err(self.syntax_error("yield is only valid in generator functions"));
                }
                let Some(gen_id) = frame.generator else {
                    return Err(self.syntax_error("yield is only valid in generator functions"));
                };
                let is_async = frame.is_async;
                let request_promise = if is_async { frame.async_promise } else { None };
                let snapshot = FrameSnapshot {
                    chunk: Rc::clone(&frame.chunk),
                    ip: frame.ip,
                    env: frame.env,
                    handlers: frame.handlers.clone(),
                    strict: frame.strict,
                    function_name: Rc::clone(&frame.function_name),
                    stack: self.stack[frame.base..].to_vec(),
                    async_promise: request_promise,
                    is_generator: true,
                    generator: Some(gen_id),
                };
                let base = frame.base;
                self.frames.pop();
                self.stack.truncate(base);
                self.set_generator_state(gen_id, GeneratorState::SuspendedYield, Some(snapshot));
                if let Some(promise) = request_promise {
                    let result = self.make_iter_result(value.clone(), false);
                    self.resolve_promise(promise, result);
                    self.microtasks
                        .push_back(Microtask::AsyncGeneratorStep { gen_id });
                }
                self.yielded = Some(value.clone());
                return Ok(Step::Yield(value));
            }
            Op::Await => {
                let promise = self.suspend_await(frame_index)?;
                return Ok(Step::Await(promise));
            }
            Op::Jump(target) => return Ok(Step::Jump(target as usize)),
            Op::JumpIfFalse(target) => {
                let value = self.pop()?;
                if !value.truthy() {
                    return Ok(Step::Jump(target as usize));
                }
            }
            Op::JumpIfTrue(target) => {
                let value = self.pop()?;
                if value.truthy() {
                    return Ok(Step::Jump(target as usize));
                }
            }
            Op::JumpIfNotNullish(target) => {
                let value = self.pop()?;
                if !value.is_nullish() {
                    return Ok(Step::Jump(target as usize));
                }
            }
            Op::JumpIfNullishKeep(target) => {
                let is_nullish = self.stack.last().is_some_and(Value::is_nullish);
                if is_nullish {
                    return Ok(Step::Jump(target as usize));
                }
            }
            Op::Throw => {
                let value = self.pop()?;
                return Err(self.thrown(value));
            }
            Op::PushHandler(catch_ip) => {
                let env = current_env(self)?;
                let stack_len = self.stack.len();
                if let Some(frame) = self.frames.get_mut(frame_index) {
                    frame.handlers.push(Handler {
                        catch_ip: catch_ip as usize,
                        stack_len,
                        env,
                    });
                }
            }
            Op::PopHandler => {
                if let Some(frame) = self.frames.get_mut(frame_index) {
                    frame.handlers.pop();
                }
            }
            Op::SetCompletion => {
                self.completion = self.pop()?;
            }
            Op::ForInKeys => {
                let source = self.pop()?;
                let array = self.new_array(Vec::new());
                if let (Value::Object(source_id), Some(array_id)) = (source, array.as_object()) {
                    let mut seen: Vec<Rc<str>> = Vec::new();
                    let mut current = Some(source_id);
                    while let Some(object_id) = current {
                        for key in self.own_property_keys(object_id, true, false)? {
                            let PropKey::Str(name) = key else {
                                continue;
                            };
                            if seen.iter().any(|item| item.as_ref() == name.as_ref()) {
                                continue;
                            }
                            seen.push(Rc::clone(&name));
                            if let Some(object) = self.heap.get_mut(array_id)
                                && let ObjectData::Array(elements) = &mut object.data
                            {
                                elements.push(Value::string(name.as_ref()));
                            }
                        }
                        current = self.heap.get(object_id).and_then(|object| object.proto);
                    }
                }
                self.stack.push(array);
            }
            Op::GetAsyncIterator => {
                let iterable = self.pop()?;
                let method =
                    self.get_prop_value_key(&iterable, &PropKey::Sym(SYMBOL_ASYNC_ITERATOR))?;
                let iterator = if self.is_callable(&method) {
                    let iterator = self.call_value(method, iterable.clone(), &[])?;
                    if !iterator.is_object() {
                        return Err(self.type_error("async iterator result is not an object"));
                    }
                    iterator
                } else {
                    self.get_iterator(&iterable)?
                };
                self.stack.push(iterator);
            }
            Op::GetIterator => {
                let iterable = self.pop()?;
                let iterator = self.get_iterator(&iterable)?;
                self.stack.push(iterator);
            }
            Op::IteratorNext => {
                let iterator = self
                    .stack
                    .last()
                    .cloned()
                    .ok_or_else(|| Self::internal_error("operand stack underflow"))?;
                let (value, done) = self.iterator_next(&iterator)?;
                self.stack.push(value);
                self.stack.push(Value::Bool(done));
            }
            Op::IteratorRest => {
                let iterator = self.pop()?;
                let mut values = Vec::new();
                loop {
                    let (value, done) = self.iterator_next(&iterator)?;
                    if done {
                        break;
                    }
                    values.push(value);
                }
                let array = self.new_array(values);
                self.stack.push(array);
            }
            Op::Add => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.op_add(&left, &right)?;
                self.stack.push(result);
            }
            Op::Sub => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.binary_numeric(NumericOp::Sub, &left, &right)?;
                self.stack.push(result);
            }
            Op::Mul => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.binary_numeric(NumericOp::Mul, &left, &right)?;
                self.stack.push(result);
            }
            Op::Div => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.binary_numeric(NumericOp::Div, &left, &right)?;
                self.stack.push(result);
            }
            Op::Mod => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.binary_numeric(NumericOp::Mod, &left, &right)?;
                self.stack.push(result);
            }
            Op::Pow => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.binary_numeric(NumericOp::Pow, &left, &right)?;
                self.stack.push(result);
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::Ushr => {
                let right = self.pop()?;
                let left = self.pop()?;
                let numeric_op = match op {
                    Op::BitAnd => NumericOp::BitAnd,
                    Op::BitOr => NumericOp::BitOr,
                    Op::BitXor => NumericOp::BitXor,
                    Op::Shl => NumericOp::Shl,
                    Op::Shr => NumericOp::Shr,
                    _ => NumericOp::Ushr,
                };
                let result = self.binary_numeric(numeric_op, &left, &right)?;
                self.stack.push(result);
            }
            Op::Neg => {
                let value = self.pop()?;
                let primitive = self.coerce_primitive(&value, false)?;
                match primitive {
                    Value::BigInt(value) => {
                        let negated = value.checked_neg().ok_or_else(|| {
                            self.range_error("BigInt result is out of supported range")
                        })?;
                        self.stack.push(Value::BigInt(negated));
                    }
                    other => {
                        let number = self.coerce_number(&other)?;
                        self.stack.push(Value::Number(-number));
                    }
                }
            }
            Op::Pos => {
                let value = self.pop()?;
                let primitive = self.coerce_primitive(&value, false)?;
                if matches!(primitive, Value::BigInt(_)) {
                    return Err(self.type_error("Cannot convert a BigInt value to a number"));
                }
                let number = self.coerce_number(&primitive)?;
                self.stack.push(Value::Number(number));
            }
            Op::Not => {
                let value = self.pop()?;
                self.stack.push(Value::Bool(!value.truthy()));
            }
            Op::BitNot => {
                let value = self.pop()?;
                let primitive = self.coerce_primitive(&value, false)?;
                match primitive {
                    Value::BigInt(value) => self.stack.push(Value::BigInt(!value)),
                    other => {
                        let number = self.coerce_number(&other)?;
                        self.stack.push(Value::Number((!to_int32(number)) as f64));
                    }
                }
            }
            Op::TypeOf => {
                let value = self.pop()?;
                let text = self.type_of(&value);
                self.stack.push(Value::string(text));
            }
            Op::ToString => {
                let value = self.pop()?;
                let text = self.coerce_string(&value)?;
                self.stack.push(Value::string(text));
            }
            Op::Eq => {
                let right = self.pop()?;
                let left = self.pop()?;
                let equal = self.abstract_eq(&left, &right)?;
                self.stack.push(Value::Bool(equal));
            }
            Op::Neq => {
                let right = self.pop()?;
                let left = self.pop()?;
                let equal = self.abstract_eq(&left, &right)?;
                self.stack.push(Value::Bool(!equal));
            }
            Op::StrictEq => {
                let right = self.pop()?;
                let left = self.pop()?;
                self.stack.push(Value::Bool(strict_eq(&left, &right)));
            }
            Op::StrictNeq => {
                let right = self.pop()?;
                let left = self.pop()?;
                self.stack.push(Value::Bool(!strict_eq(&left, &right)));
            }
            Op::Lt => {
                let right = self.pop()?;
                let left = self.pop()?;
                let ordering = self.compare_values(&left, &right)?;
                self.stack
                    .push(Value::Bool(matches!(ordering, Some(Ordering::Less))));
            }
            Op::Le => {
                let right = self.pop()?;
                let left = self.pop()?;
                let ordering = self.compare_values(&left, &right)?;
                self.stack.push(Value::Bool(matches!(
                    ordering,
                    Some(Ordering::Less | Ordering::Equal)
                )));
            }
            Op::Gt => {
                let right = self.pop()?;
                let left = self.pop()?;
                let ordering = self.compare_values(&left, &right)?;
                self.stack
                    .push(Value::Bool(matches!(ordering, Some(Ordering::Greater))));
            }
            Op::Ge => {
                let right = self.pop()?;
                let left = self.pop()?;
                let ordering = self.compare_values(&left, &right)?;
                self.stack.push(Value::Bool(matches!(
                    ordering,
                    Some(Ordering::Greater | Ordering::Equal)
                )));
            }
            Op::In => {
                let right = self.pop()?;
                let left = self.pop()?;
                let key = self.coerce_property_key(&left)?;
                let Some(id) = right.as_object() else {
                    return Err(self.type_error("Cannot use 'in' operator on a non-object"));
                };
                let result = self.has_property(id, &key)?;
                self.stack.push(Value::Bool(result));
            }
            Op::InstanceOf => {
                let right = self.pop()?;
                let left = self.pop()?;
                let result = self.instance_of(&left, &right)?;
                self.stack.push(Value::Bool(result));
            }
            Op::UpdateName {
                name,
                delta,
                prefix,
            } => {
                let env = current_env(self)?;
                let old = self.get_name(env, &name)?;
                let (new_value, result) = self.update_numeric(&old, delta, prefix)?;
                self.set_name(env, &name, new_value, current_strict)?;
                self.stack.push(result);
            }
            Op::UpdateProp {
                name,
                delta,
                prefix,
            } => {
                let target = self.pop()?;
                let old = self.get_prop_value(&target, &name)?;
                let (new_value, result) = self.update_numeric(&old, delta, prefix)?;
                self.set_prop_value(&target, &name, new_value, current_strict)?;
                self.stack.push(result);
            }
            Op::UpdateIndex { delta, prefix } => {
                let key = self.pop()?;
                let target = self.pop()?;
                let key = self.coerce_property_key(&key)?;
                let old = self.get_prop_value_key(&target, &key)?;
                let (new_value, result) = self.update_numeric(&old, delta, prefix)?;
                self.set_prop_value_key(&target, &key, new_value, current_strict)?;
                self.stack.push(result);
            }
        }
        Ok(Step::Continue)
    }

    fn set_closure_home(&mut self, value: &Value, home: ObjId) {
        if let Some(id) = value.as_object()
            && let Some(object) = self.heap.get_mut(id)
            && let ObjectData::Function(function) = &mut object.data
        {
            function.home = Some(home);
        }
    }

    fn array_elements_from_value(&mut self, value: &Value) -> Result<Vec<Value>, VmError> {
        let Some(id) = value.as_object() else {
            return Err(self.type_error("spread argument is not an array"));
        };
        match self.heap.get(id) {
            Some(object) => match &object.data {
                ObjectData::Array(elements) => Ok(elements.clone()),
                _ => Err(self.type_error("spread argument is not an array")),
            },
            None => Err(self.type_error("invalid array reference")),
        }
    }

    fn call_super_method_named(&mut self, name: &str, args: Vec<Value>) -> Result<(), VmError> {
        let env = self
            .frames
            .last()
            .map(|frame| frame.env)
            .ok_or_else(|| Self::internal_error("missing call frame"))?;
        let this = self.get_this(env);
        let key = PropKey::string(name);
        let method = self.get_super_prop(env, &key, &this)?;
        if !self.is_callable(&method) {
            return Err(self.type_error(&format!("{name} is not a function")));
        }
        let result = self.call_value(method, this, &args)?;
        self.stack.push(result);
        Ok(())
    }

    fn call_super_method_key(&mut self, key: &PropKey, args: Vec<Value>) -> Result<(), VmError> {
        let env = self
            .frames
            .last()
            .map(|frame| frame.env)
            .ok_or_else(|| Self::internal_error("missing call frame"))?;
        let this = self.get_this(env);
        let method = self.get_super_prop(env, key, &this)?;
        if !self.is_callable(&method) {
            return Err(self.type_error("property is not a function"));
        }
        let result = self.call_value(method, this, &args)?;
        self.stack.push(result);
        Ok(())
    }

    fn init_class(
        &mut self,
        constructor: Value,
        super_value: Option<Value>,
        has_super: bool,
    ) -> Result<(), VmError> {
        let Some(constructor_id) = constructor.as_object() else {
            return Err(self.type_error("class constructor is not a function"));
        };
        if !self.is_callable(&constructor) {
            return Err(self.type_error("class constructor is not a function"));
        }
        let super_id = match super_value {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::Object(id)) if self.is_callable(&Value::Object(id)) => Some(Some(id)),
            Some(_) => {
                return Err(self.type_error("Class extends value is not a constructor or null"));
            }
        };
        let super_proto = match super_id {
            None => Some(self.object_proto),
            Some(None) => None,
            Some(Some(id)) => match self.get_prop_obj(id, &PropKey::string("prototype"))? {
                Value::Object(proto) => Some(proto),
                Value::Null => None,
                _ => {
                    return Err(
                        self.type_error("Class extends value does not have a valid prototype")
                    );
                }
            },
        };
        let prototype_id = self.heap.alloc(JsObject::ordinary(super_proto));
        if let Some(proto_object) = self.heap.get_mut(prototype_id) {
            proto_object.define_data_str(
                "constructor",
                Value::Object(constructor_id),
                true,
                false,
                true,
            );
        }
        if let Some(object) = self.heap.get_mut(constructor_id) {
            object.define_data(
                PropKey::string("prototype"),
                Value::Object(prototype_id),
                false,
                false,
                false,
            );
            if has_super {
                object.proto = match super_id {
                    Some(None) => None,
                    Some(Some(id)) => Some(id),
                    None => object.proto,
                };
            }
            if let ObjectData::Function(function) = &mut object.data {
                function.home = Some(prototype_id);
            }
        }
        Ok(())
    }

    fn instance_of(&mut self, left: &Value, right: &Value) -> Result<bool, VmError> {
        let Some(right_id) = right.as_object() else {
            return Err(self.type_error("Right-hand side of 'instanceof' is not an object"));
        };
        let has_instance = self.get_prop_obj(right_id, &PropKey::Sym(SYMBOL_HAS_INSTANCE))?;
        if self.is_callable(&has_instance) {
            let result =
                self.call_value(has_instance, right.clone(), std::slice::from_ref(left))?;
            return Ok(result.truthy());
        }
        let mut constructor_id = right_id;
        loop {
            let next = match self.heap.get(constructor_id) {
                Some(object) => match &object.data {
                    ObjectData::Bound(bound) => bound.target.as_object(),
                    ObjectData::Function(_) | ObjectData::Native(_) => None,
                    _ => {
                        return Err(
                            self.type_error("Right-hand side of 'instanceof' is not callable")
                        );
                    }
                },
                None => {
                    return Err(self.type_error("Right-hand side of 'instanceof' is not callable"));
                }
            };
            match next {
                Some(id) => constructor_id = id,
                None => break,
            }
        }
        let prototype = self.get_prop_obj(constructor_id, &PropKey::string("prototype"))?;
        let Value::Object(prototype_id) = prototype else {
            return Err(self.type_error("Function has non-object prototype in instanceof check"));
        };
        let Some(mut left_id) = left.as_object() else {
            return Ok(false);
        };
        let mut depth = 0usize;
        loop {
            depth += 1;
            if depth > 256 {
                return Ok(false);
            }
            let Some(object) = self.heap.get(left_id) else {
                return Ok(false);
            };
            let Some(proto) = object.proto else {
                return Ok(false);
            };
            if proto == prototype_id {
                return Ok(true);
            }
            left_id = proto;
        }
    }

    fn op_add(&mut self, left: &Value, right: &Value) -> Result<Value, VmError> {
        let left_primitive = self.coerce_primitive_hint(left, "default")?;
        let right_primitive = self.coerce_primitive_hint(right, "default")?;
        if left_primitive.is_string() || right_primitive.is_string() {
            let left_text = self.coerce_string(&left_primitive)?;
            let right_text = self.coerce_string(&right_primitive)?;
            let mut combined = left_text;
            combined.push_str(&right_text);
            Ok(Value::string(combined))
        } else if matches!(left_primitive, Value::BigInt(_))
            || matches!(right_primitive, Value::BigInt(_))
        {
            match (&left_primitive, &right_primitive) {
                (Value::BigInt(a), Value::BigInt(b)) => {
                    let value = a.checked_add(*b).ok_or_else(|| {
                        self.range_error("BigInt result is out of supported range")
                    })?;
                    Ok(Value::BigInt(value))
                }
                _ => {
                    Err(self
                        .type_error("Cannot mix BigInt and other types, use explicit conversions"))
                }
            }
        } else {
            let a = self.coerce_number(&left_primitive)?;
            let b = self.coerce_number(&right_primitive)?;
            Ok(Value::Number(a + b))
        }
    }

    fn binary_numeric(
        &mut self,
        op: NumericOp,
        left: &Value,
        right: &Value,
    ) -> Result<Value, VmError> {
        let left_primitive = self.coerce_primitive(left, false)?;
        let right_primitive = self.coerce_primitive(right, false)?;
        if matches!(left_primitive, Value::BigInt(_)) || matches!(right_primitive, Value::BigInt(_))
        {
            let (Value::BigInt(a), Value::BigInt(b)) = (&left_primitive, &right_primitive) else {
                return Err(
                    self.type_error("Cannot mix BigInt and other types, use explicit conversions")
                );
            };
            return self.bigint_binary(op, *a, *b);
        }
        let a = self.coerce_number(&left_primitive)?;
        let b = self.coerce_number(&right_primitive)?;
        let result = match op {
            NumericOp::Sub => a - b,
            NumericOp::Mul => a * b,
            NumericOp::Div => a / b,
            NumericOp::Mod => a % b,
            NumericOp::Pow => a.powf(b),
            NumericOp::BitAnd => (to_int32(a) & to_int32(b)) as f64,
            NumericOp::BitOr => (to_int32(a) | to_int32(b)) as f64,
            NumericOp::BitXor => (to_int32(a) ^ to_int32(b)) as f64,
            NumericOp::Shl => (to_int32(a).wrapping_shl(to_uint32(b) & 31)) as f64,
            NumericOp::Shr => (to_int32(a) >> (to_uint32(b) & 31)) as f64,
            NumericOp::Ushr => (to_uint32(a) >> (to_uint32(b) & 31)) as f64,
        };
        Ok(Value::Number(result))
    }

    fn bigint_binary(&mut self, op: NumericOp, a: i128, b: i128) -> Result<Value, VmError> {
        let mut overflow = || self.range_error("BigInt result is out of supported range");
        let value = match op {
            NumericOp::Sub => a.checked_sub(b).ok_or_else(overflow)?,
            NumericOp::Mul => a.checked_mul(b).ok_or_else(overflow)?,
            NumericOp::Div => {
                if b == 0 {
                    return Err(self.range_error("Division by zero"));
                }
                a.checked_div(b).ok_or_else(overflow)?
            }
            NumericOp::Mod => {
                if b == 0 {
                    return Err(self.range_error("Division by zero"));
                }
                a.checked_rem(b).ok_or_else(overflow)?
            }
            NumericOp::Pow => {
                if b < 0 {
                    return Err(self.range_error("Exponent must be non-negative"));
                }
                if b > u32::MAX as i128 {
                    match a {
                        0 => 0,
                        1 => 1,
                        -1 => {
                            if b % 2 == 0 {
                                1
                            } else {
                                -1
                            }
                        }
                        _ => return Err(overflow()),
                    }
                } else {
                    a.checked_pow(b as u32).ok_or_else(overflow)?
                }
            }
            NumericOp::BitAnd => a & b,
            NumericOp::BitOr => a | b,
            NumericOp::BitXor => a ^ b,
            NumericOp::Shl => self.bigint_shift(a, b, true)?,
            NumericOp::Shr => self.bigint_shift(a, b, false)?,
            NumericOp::Ushr => {
                return Err(self.type_error("BigInts do not support unsigned right shift"));
            }
        };
        Ok(Value::BigInt(value))
    }

    fn bigint_shift(&mut self, value: i128, shift: i128, left: bool) -> Result<i128, VmError> {
        let left = if shift < 0 { !left } else { left };
        let magnitude = shift.unsigned_abs();
        if left {
            if magnitude >= 128 {
                if value == 0 {
                    return Ok(0);
                }
                return Err(self.range_error("BigInt result is out of supported range"));
            }
            value
                .checked_shl(magnitude as u32)
                .ok_or_else(|| self.range_error("BigInt result is out of supported range"))
        } else if magnitude >= 128 {
            Ok(if value < 0 { -1 } else { 0 })
        } else {
            Ok(value >> (magnitude as u32))
        }
    }

    fn update_numeric(
        &mut self,
        old: &Value,
        delta: f64,
        prefix: bool,
    ) -> Result<(Value, Value), VmError> {
        if let Value::BigInt(value) = old {
            let step = if delta > 0.0 { 1 } else { -1 };
            let new_value = value
                .checked_add(step)
                .ok_or_else(|| self.range_error("BigInt result is out of supported range"))?;
            let new_value = Value::BigInt(new_value);
            let result = if prefix {
                new_value.clone()
            } else {
                Value::BigInt(*value)
            };
            Ok((new_value, result))
        } else {
            let number = self.coerce_number(old)?;
            let new_number = number + delta;
            let new_value = Value::Number(new_number);
            let result = Value::Number(if prefix { new_number } else { number });
            Ok((new_value, result))
        }
    }

    fn abstract_eq(&mut self, left: &Value, right: &Value) -> Result<bool, VmError> {
        if strict_eq(left, right) {
            return Ok(true);
        }
        match (left, right) {
            (Value::Null, Value::Undefined) | (Value::Undefined, Value::Null) => Ok(true),
            (Value::Number(a), Value::String(s)) => Ok(*a == string_to_number(s)),
            (Value::String(s), Value::Number(b)) => Ok(string_to_number(s) == *b),
            (Value::BigInt(a), Value::BigInt(b)) => Ok(a == b),
            (Value::BigInt(a), Value::Number(b)) | (Value::Number(b), Value::BigInt(a)) => {
                Ok(bigint_equals_number(*a, *b))
            }
            (Value::BigInt(a), Value::String(s)) | (Value::String(s), Value::BigInt(a)) => {
                Ok(parse_bigint_string(s).is_some_and(|value| value == *a))
            }
            (Value::Bool(_), _) => {
                let number = self.coerce_number(left)?;
                self.abstract_eq(&Value::Number(number), right)
            }
            (_, Value::Bool(_)) => {
                let number = self.coerce_number(right)?;
                self.abstract_eq(left, &Value::Number(number))
            }
            (Value::Object(_), _) => {
                let primitive = self.coerce_primitive_hint(left, "default")?;
                self.abstract_eq(&primitive, right)
            }
            (_, Value::Object(_)) => {
                let primitive = self.coerce_primitive_hint(right, "default")?;
                self.abstract_eq(left, &primitive)
            }
            _ => Ok(false),
        }
    }

    fn compare_values(&mut self, left: &Value, right: &Value) -> Result<Option<Ordering>, VmError> {
        let left_primitive = self.coerce_primitive(left, false)?;
        let right_primitive = self.coerce_primitive(right, false)?;
        if let (Value::String(a), Value::String(b)) = (&left_primitive, &right_primitive) {
            return Ok(Some(a.as_ref().cmp(b.as_ref())));
        }
        match (&left_primitive, &right_primitive) {
            (Value::BigInt(a), Value::BigInt(b)) => return Ok(Some(a.cmp(b))),
            (Value::BigInt(a), Value::Number(b)) => return Ok(compare_bigint_number(*a, *b)),
            (Value::Number(a), Value::BigInt(b)) => {
                return Ok(compare_bigint_number(*b, *a).map(Ordering::reverse));
            }
            (Value::BigInt(a), Value::String(s)) => {
                return Ok(parse_bigint_string(s).map(|b| a.cmp(&b)));
            }
            (Value::String(s), Value::BigInt(b)) => {
                return Ok(parse_bigint_string(s).map(|a| a.cmp(b)));
            }
            _ => {}
        }
        let a = self.coerce_number(&left_primitive)?;
        let b = self.coerce_number(&right_primitive)?;
        if a.is_nan() || b.is_nan() {
            return Ok(None);
        }
        Ok(a.partial_cmp(&b))
    }
}

fn define_accessor_on(
    object: &mut JsObject,
    key: PropKey,
    get: Option<Value>,
    set: Option<Value>,
    enumerable: bool,
) {
    if let Some(prop) = object.props.iter_mut().rev().find(|prop| prop.key == key) {
        match &mut prop.value {
            PropValue::Accessor {
                get: current_get,
                set: current_set,
            } => {
                if let Some(get) = get {
                    *current_get = Some(get);
                }
                if let Some(set) = set {
                    *current_set = Some(set);
                }
            }
            PropValue::Data(_) => {
                prop.value = PropValue::Accessor { get, set };
                prop.writable = false;
            }
        }
        prop.enumerable = enumerable;
        prop.configurable = true;
    } else {
        object
            .props
            .push(Property::accessor(key, get, set, enumerable, true));
    }
}

pub(crate) fn parse_bigint_string(text: &str) -> Option<i128> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(0);
    }
    let (negative, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let (radix, digits) =
        if let Some(rest) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (16, rest)
        } else if let Some(rest) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
            (2, rest)
        } else if let Some(rest) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
            (8, rest)
        } else {
            (10, rest)
        };
    if digits.is_empty() {
        return None;
    }
    let mut value: i128 = 0;
    for ch in digits.chars() {
        let digit = ch.to_digit(radix)?;
        value = value
            .checked_mul(i128::from(radix))?
            .checked_add(i128::from(digit))?;
    }
    if negative {
        value.checked_neg()
    } else {
        Some(value)
    }
}

fn bigint_equals_number(value: i128, number: f64) -> bool {
    if !number.is_finite() || number.fract() != 0.0 {
        return false;
    }
    if number < i128::MIN as f64 || number > i128::MAX as f64 {
        return false;
    }
    (number as i128) == value
}

fn compare_bigint_number(value: i128, number: f64) -> Option<Ordering> {
    if number.is_nan() {
        return None;
    }
    if number.is_infinite() {
        return Some(if number.is_sign_positive() {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    if number < i128::MIN as f64 {
        return Some(Ordering::Greater);
    }
    if number > i128::MAX as f64 {
        return Some(Ordering::Less);
    }
    let truncated = number.trunc() as i128;
    match value.cmp(&truncated) {
        Ordering::Equal => {
            let fraction = number - truncated as f64;
            if fraction > 0.0 {
                Some(Ordering::Less)
            } else if fraction < 0.0 {
                Some(Ordering::Greater)
            } else {
                Some(Ordering::Equal)
            }
        }
        ordering => Some(ordering),
    }
}

pub(crate) fn bigint_as_int_n(bits: usize, value: i128) -> Result<i128, VmError> {
    if bits == 0 {
        return Ok(0);
    }
    if bits >= 128 {
        return Ok(value);
    }
    let mask = (1u128 << bits) - 1;
    let low = (value as u128) & mask;
    let sign_bit = 1u128 << (bits - 1);
    if low & sign_bit != 0 {
        Ok((low as i128) | (!mask as i128))
    } else {
        Ok(low as i128)
    }
}

pub(crate) fn bigint_as_uint_n(bits: usize, value: i128) -> Result<i128, VmError> {
    if bits == 0 {
        return Ok(0);
    }
    if bits >= 128 {
        if value >= 0 {
            return Ok(value);
        }
        return Err(VmError::Fatal(JsError::runtime(
            "RangeError",
            "BigInt result is out of supported range",
        )));
    }
    let mask = (1u128 << bits) - 1;
    Ok(((value as u128) & mask) as i128)
}

fn prop_key_to_value(key: &PropKey) -> Value {
    match key {
        PropKey::Str(text) => Value::String(Rc::clone(text)),
        PropKey::Sym(id) => Value::Symbol(*id),
    }
}

fn decode_typed(kind: TypedArrayKind, bytes: &[u8]) -> f64 {
    match kind {
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => f64::from(bytes[0]),
        TypedArrayKind::Int8 => f64::from(bytes[0] as i8),
        TypedArrayKind::Uint16 => f64::from(u16::from_le_bytes([bytes[0], bytes[1]])),
        TypedArrayKind::Int16 => f64::from(i16::from_le_bytes([bytes[0], bytes[1]])),
        TypedArrayKind::Uint32 => {
            f64::from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        TypedArrayKind::Int32 => {
            f64::from(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        TypedArrayKind::Float32 => {
            f64::from(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        TypedArrayKind::Float64 => f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
    }
}

fn encode_typed(kind: TypedArrayKind, value: f64, bytes: &mut [u8]) {
    match kind {
        TypedArrayKind::Uint8 => bytes[0] = to_uint32(value) as u8,
        TypedArrayKind::Int8 => bytes[0] = to_int32(value) as i8 as u8,
        TypedArrayKind::Uint8Clamped => {
            let clamped = if value.is_nan() || value <= 0.0 {
                0u8
            } else if value >= 255.0 {
                255u8
            } else {
                let floor = value.floor();
                let diff = value - floor;
                let rounded = if diff > 0.5 {
                    floor + 1.0
                } else if diff < 0.5 || (floor as i64) % 2 == 0 {
                    floor
                } else {
                    floor + 1.0
                };
                rounded.clamp(0.0, 255.0) as u8
            };
            bytes[0] = clamped;
        }
        TypedArrayKind::Uint16 => {
            bytes[..2].copy_from_slice(&(to_uint32(value) as u16).to_le_bytes());
        }
        TypedArrayKind::Int16 => {
            bytes[..2].copy_from_slice(&(to_int32(value) as i16).to_le_bytes());
        }
        TypedArrayKind::Uint32 => {
            bytes[..4].copy_from_slice(&to_uint32(value).to_le_bytes());
        }
        TypedArrayKind::Int32 => {
            bytes[..4].copy_from_slice(&to_int32(value).to_le_bytes());
        }
        TypedArrayKind::Float32 => {
            bytes[..4].copy_from_slice(&(value as f32).to_le_bytes());
        }
        TypedArrayKind::Float64 => {
            bytes[..8].copy_from_slice(&value.to_le_bytes());
        }
    }
}

pub(crate) fn to_int32(number: f64) -> i32 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let truncated = number.trunc();
    let modulo = truncated % 4_294_967_296.0;
    let unsigned = if modulo < 0.0 {
        modulo + 4_294_967_296.0
    } else {
        modulo
    };
    (unsigned as u32) as i32
}

pub(crate) fn to_uint32(number: f64) -> u32 {
    to_int32(number) as u32
}

/// Built-in iterator object constructor used by builtins.
impl Vm {
    pub(crate) fn define_accessor(
        &mut self,
        target: ObjId,
        key: PropKey,
        get: Option<Value>,
        set: Option<Value>,
        enumerable: bool,
    ) {
        if let Some(object) = self.heap.get_mut(target) {
            define_accessor_on(object, key, get, set, enumerable);
        }
    }

    pub(crate) fn env_binding_value(&self, env: ObjId, name: &str) -> Option<Value> {
        let (owner, index) = self.find_binding(env, name)?;
        let object = self.heap.get(owner)?;
        if let ObjectData::Environment(data) = &object.data {
            let binding = data.bindings.get(index)?;
            if binding.initialized {
                return Some(binding.value.clone());
            }
        }
        None
    }

    pub(crate) fn new_iterator(&mut self, source: IteratorSource, kind: IteratorKind) -> Value {
        let id = self.heap.alloc(JsObject {
            proto: Some(self.iterator_proto),
            props: Vec::new(),
            data: ObjectData::Iterator(IteratorData {
                source,
                kind,
                index: 0,
            }),
        });
        Value::Object(id)
    }
}
