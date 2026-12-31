//! Garbage-collected object heap: an arena with precise mark-and-sweep GC.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::bytecode::FunctionProto;
use crate::error::VmError;
use crate::regex::Regex;
use crate::value::{ObjId, PropKey, Value};
use crate::vm::{FrameSnapshot, GeneratorResume, Vm};

/// Signature of an engine-native function.
pub(crate) type NativeFn = Rc<dyn Fn(&mut Vm, Value, &[Value]) -> Result<Value, VmError>>;

/// Property value: either a data value or a getter/setter pair.
#[derive(Debug, Clone)]
pub(crate) enum PropValue {
    Data(Value),
    Accessor {
        get: Option<Value>,
        set: Option<Value>,
    },
}

/// A single own property with descriptor flags.
#[derive(Debug, Clone)]
pub(crate) struct Property {
    pub key: PropKey,
    pub value: PropValue,
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

impl Property {
    pub fn data(
        key: PropKey,
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> Self {
        Self {
            key,
            value: PropValue::Data(value),
            writable,
            enumerable,
            configurable,
        }
    }

    pub fn accessor(
        key: PropKey,
        get: Option<Value>,
        set: Option<Value>,
        enumerable: bool,
        configurable: bool,
    ) -> Self {
        Self {
            key,
            value: PropValue::Accessor { get, set },
            writable: false,
            enumerable,
            configurable,
        }
    }
}

/// A heap-allocated JavaScript object.
pub(crate) struct JsObject {
    pub proto: Option<ObjId>,
    pub props: Vec<Property>,
    pub data: ObjectData,
}

/// Element interpretation of a typed array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypedArrayKind {
    Uint8,
    Int8,
    Uint8Clamped,
    Uint16,
    Int16,
    Uint32,
    Int32,
    Float32,
    Float64,
}

impl TypedArrayKind {
    pub const ALL: [Self; 9] = [
        Self::Uint8,
        Self::Int8,
        Self::Uint8Clamped,
        Self::Uint16,
        Self::Int16,
        Self::Uint32,
        Self::Int32,
        Self::Float32,
        Self::Float64,
    ];

    pub fn bytes_per_element(self) -> usize {
        match self {
            Self::Uint8 | Self::Int8 | Self::Uint8Clamped => 1,
            Self::Uint16 | Self::Int16 => 2,
            Self::Uint32 | Self::Int32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Uint8 => "Uint8Array",
            Self::Int8 => "Int8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Uint16 => "Uint16Array",
            Self::Int16 => "Int16Array",
            Self::Uint32 => "Uint32Array",
            Self::Int32 => "Int32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Uint8 => 0,
            Self::Int8 => 1,
            Self::Uint8Clamped => 2,
            Self::Uint16 => 3,
            Self::Int16 => 4,
            Self::Uint32 => 5,
            Self::Int32 => 6,
            Self::Float32 => 7,
            Self::Float64 => 8,
        }
    }
}

/// `ArrayBuffer` payload: shared bytes plus a detach flag.
pub(crate) struct ArrayBufferData {
    pub bytes: Rc<RefCell<Vec<u8>>>,
    pub detached: bool,
}

/// Typed array view over an `ArrayBuffer`.
pub(crate) struct TypedArrayData {
    pub buffer: ObjId,
    pub kind: TypedArrayKind,
    pub byte_offset: usize,
    pub length: usize,
}

/// `DataView` payload over an `ArrayBuffer`.
pub(crate) struct DataViewData {
    pub buffer: ObjId,
    pub byte_offset: usize,
    pub byte_length: usize,
}

/// Proxy object payload.
pub(crate) struct ProxyData {
    pub target: Value,
    pub handler: Value,
    pub revoked: bool,
}

/// `TextDecoder` payload.
pub(crate) struct TextDecoderData {
    pub encoding: Rc<str>,
    pub fatal: bool,
    pub ignore_bom: bool,
    pub pending: Vec<u8>,
}

/// Kind-specific payload of an object.
pub(crate) enum ObjectData {
    Ordinary,
    Array(Vec<Value>),
    Function(FunctionData),
    Native(NativeData),
    Bound(BoundData),
    Environment(EnvData),
    Promise(PromiseData),
    PromiseResolver(PromiseResolverData),
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
    WeakMap(Vec<(ObjId, Value)>),
    WeakSet(Vec<ObjId>),
    Iterator(IteratorData),
    RegExp(RegExpData),
    Date(f64),
    Generator(GeneratorData),
    AsyncResume(AsyncResumeData),
    ArrayBuffer(ArrayBufferData),
    TypedArray(TypedArrayData),
    DataView(DataViewData),
    Proxy(ProxyData),
    TextDecoder(TextDecoderData),
}

/// Generator lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GeneratorState {
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

/// Pending async-generator method request.
pub(crate) struct AsyncGenRequest {
    pub promise: ObjId,
    pub kind: GeneratorResume,
    pub value: Value,
}

/// Generator object payload.
pub(crate) struct GeneratorData {
    pub state: GeneratorState,
    pub snapshot: Option<FrameSnapshot>,
    pub is_async: bool,
    pub requests: VecDeque<AsyncGenRequest>,
}

/// Internal callable used to resume an async function after `await`.
pub(crate) struct AsyncResumeData {
    pub snapshot: Option<FrameSnapshot>,
    pub promise: ObjId,
    pub reject: bool,
}

/// Payload for a compiled JavaScript function/closure.
pub(crate) struct FunctionData {
    pub function: Rc<FunctionProto>,
    pub env: ObjId,
    pub name: Rc<str>,
    pub is_arrow: bool,
    /// Home object for `super` property lookup (class prototype or constructor).
    pub home: Option<ObjId>,
}

/// Payload for a native function (builtin or host-registered).
pub(crate) struct NativeData {
    pub name: Rc<str>,
    pub func: NativeFn,
    pub constructible: bool,
}

/// Payload for a bound function created by `Function.prototype.bind`.
pub(crate) struct BoundData {
    pub target: Value,
    pub this_arg: Value,
    pub bound_args: Vec<Value>,
    pub name: Rc<str>,
}

/// Lexical environment object.
pub(crate) struct EnvData {
    pub parent: Option<ObjId>,
    pub bindings: Vec<Binding>,
    pub this_value: Option<Value>,
}

/// A single name binding in an environment.
pub(crate) struct Binding {
    pub name: Rc<str>,
    pub value: Value,
    pub mutable: bool,
    pub initialized: bool,
}

impl Binding {
    pub fn new(name: Rc<str>, value: Value, mutable: bool, initialized: bool) -> Self {
        Self {
            name,
            value,
            mutable,
            initialized,
        }
    }
}

/// Promise settlement state.
pub(crate) enum PromiseState {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

/// Reaction registered with `then`/`catch`/`finally`.
pub(crate) struct PromiseReaction {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub finally: Option<Value>,
    pub derived: ObjId,
}

/// Promise object payload.
pub(crate) struct PromiseData {
    pub state: PromiseState,
    pub reactions: Vec<PromiseReaction>,
    pub handled: bool,
}

/// Resolver/rejecter function payload for `new Promise(executor)`.
pub(crate) struct PromiseResolverData {
    pub promise: ObjId,
    pub reject: bool,
}

/// Source of a built-in iterator.
#[derive(Clone)]
pub(crate) enum IteratorSource {
    Object(ObjId),
    String(Rc<str>),
}

/// Kind of built-in iterator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IteratorKind {
    ArrayValues,
    ArrayEntries,
    MapEntries,
    MapKeys,
    MapValues,
    SetValues,
    SetEntries,
    StringValues,
}

/// Built-in iterator object payload.
pub(crate) struct IteratorData {
    pub source: IteratorSource,
    pub kind: IteratorKind,
    pub index: usize,
}

/// RegExp object payload.
pub(crate) struct RegExpData {
    pub source: Rc<str>,
    pub flags: Rc<str>,
    pub global: bool,
    pub last_index: usize,
    pub regex: Rc<Regex>,
}

impl JsObject {
    pub fn ordinary(proto: Option<ObjId>) -> Self {
        Self {
            proto,
            props: Vec::new(),
            data: ObjectData::Ordinary,
        }
    }

    pub fn array(proto: Option<ObjId>, elements: Vec<Value>) -> Self {
        Self {
            proto,
            props: Vec::new(),
            data: ObjectData::Array(elements),
        }
    }

    pub fn native(
        proto: Option<ObjId>,
        name: impl Into<Rc<str>>,
        func: NativeFn,
        constructible: bool,
    ) -> Self {
        let name = name.into();
        let mut object = Self {
            proto,
            props: Vec::new(),
            data: ObjectData::Native(NativeData {
                name: Rc::clone(&name),
                func,
                constructible,
            }),
        };
        object.define_data_str("name", Value::String(name), false, false, true);
        object.define_data_str("length", Value::Number(0.0), false, false, true);
        object
    }

    pub fn env(parent: Option<ObjId>, this_value: Option<Value>) -> Self {
        Self {
            proto: None,
            props: Vec::new(),
            data: ObjectData::Environment(EnvData {
                parent,
                bindings: Vec::new(),
                this_value,
            }),
        }
    }

    pub fn get_own_property_key(&self, key: &PropKey) -> Option<&Property> {
        self.props.iter().rev().find(|prop| &prop.key == key)
    }

    pub fn get_own_property(&self, key: &str) -> Option<&Property> {
        self.props
            .iter()
            .rev()
            .find(|prop| prop.key.as_str() == Some(key))
    }

    pub fn get_own_property_mut(&mut self, key: &PropKey) -> Option<&mut Property> {
        self.props.iter_mut().rev().find(|prop| &prop.key == key)
    }

    /// Returns an own data property value (accessors are ignored).
    pub fn get_own(&self, key: &str) -> Option<Value> {
        match self.get_own_property(key).map(|prop| &prop.value) {
            Some(PropValue::Data(value)) => Some(value.clone()),
            _ => None,
        }
    }

    /// Defines or updates a data property with explicit attributes.
    pub fn define_data(
        &mut self,
        key: PropKey,
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) {
        if let Some(prop) = self.props.iter_mut().rev().find(|prop| prop.key == key) {
            prop.value = PropValue::Data(value);
            prop.writable = writable;
            prop.enumerable = enumerable;
            prop.configurable = configurable;
        } else {
            self.props.push(Property::data(
                key,
                value,
                writable,
                enumerable,
                configurable,
            ));
        }
    }

    pub fn define_data_str(
        &mut self,
        key: &str,
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) {
        self.define_data(
            PropKey::string(key),
            value,
            writable,
            enumerable,
            configurable,
        );
    }

    pub fn remove_prop(&mut self, key: &PropKey) -> Option<Property> {
        let index = self.props.iter().rposition(|prop| &prop.key == key)?;
        Some(self.props.remove(index))
    }
}

/// Object arena and mark-sweep collector.
pub(crate) struct Heap {
    slots: Vec<Option<JsObject>>,
    marks: Vec<bool>,
    free: Vec<u32>,
    live: usize,
    pub next_gc: usize,
    pub gc_runs: usize,
    pub total_allocations: usize,
}

impl Heap {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            marks: Vec::new(),
            free: Vec::new(),
            live: 0,
            next_gc: 1024,
            gc_runs: 0,
            total_allocations: 0,
        }
    }

    pub fn alloc(&mut self, object: JsObject) -> ObjId {
        self.total_allocations += 1;
        self.live += 1;
        if let Some(index) = self.free.pop() {
            self.slots[index as usize] = Some(object);
            ObjId(index)
        } else {
            let index = self.slots.len() as u32;
            self.slots.push(Some(object));
            self.marks.push(false);
            ObjId(index)
        }
    }

    pub fn get(&self, id: ObjId) -> Option<&JsObject> {
        self.slots.get(id.0 as usize).and_then(Option::as_ref)
    }

    pub fn get_mut(&mut self, id: ObjId) -> Option<&mut JsObject> {
        self.slots.get_mut(id.0 as usize).and_then(Option::as_mut)
    }

    pub fn live_count(&self) -> usize {
        self.live
    }

    /// Runs mark-and-sweep starting from the supplied root object handles.
    pub fn collect(&mut self, roots: Vec<ObjId>) -> usize {
        self.gc_runs += 1;
        let mut work = roots;
        while let Some(id) = work.pop() {
            let index = id.0 as usize;
            if index >= self.slots.len() || self.marks[index] {
                continue;
            }
            let Some(object) = self.slots[index].as_ref() else {
                continue;
            };
            self.marks[index] = true;
            if let Some(proto) = object.proto {
                work.push(proto);
            }
            for prop in &object.props {
                match &prop.value {
                    PropValue::Data(value) => push_value(&mut work, value),
                    PropValue::Accessor { get, set } => {
                        if let Some(get) = get {
                            push_value(&mut work, get);
                        }
                        if let Some(set) = set {
                            push_value(&mut work, set);
                        }
                    }
                }
            }
            match &object.data {
                ObjectData::Ordinary => {}
                ObjectData::Array(elements) => {
                    for value in elements {
                        push_value(&mut work, value);
                    }
                }
                ObjectData::Function(function) => {
                    work.push(function.env);
                    if let Some(home) = function.home {
                        work.push(home);
                    }
                }
                ObjectData::Native(_) => {}
                ObjectData::Bound(bound) => {
                    push_value(&mut work, &bound.target);
                    push_value(&mut work, &bound.this_arg);
                    for value in &bound.bound_args {
                        push_value(&mut work, value);
                    }
                }
                ObjectData::Environment(env) => {
                    if let Some(parent) = env.parent {
                        work.push(parent);
                    }
                    for binding in &env.bindings {
                        push_value(&mut work, &binding.value);
                    }
                    if let Some(value) = &env.this_value {
                        push_value(&mut work, value);
                    }
                }
                ObjectData::Promise(promise) => {
                    match &promise.state {
                        PromiseState::Pending => {}
                        PromiseState::Fulfilled(value) | PromiseState::Rejected(value) => {
                            push_value(&mut work, value);
                        }
                    }
                    for reaction in &promise.reactions {
                        work.push(reaction.derived);
                        if let Some(value) = &reaction.on_fulfilled {
                            push_value(&mut work, value);
                        }
                        if let Some(value) = &reaction.on_rejected {
                            push_value(&mut work, value);
                        }
                        if let Some(value) = &reaction.finally {
                            push_value(&mut work, value);
                        }
                    }
                }
                ObjectData::PromiseResolver(resolver) => {
                    work.push(resolver.promise);
                }
                ObjectData::Generator(generator) => {
                    if let Some(snapshot) = &generator.snapshot {
                        push_snapshot(&mut work, snapshot);
                    }
                    for request in &generator.requests {
                        work.push(request.promise);
                        push_value(&mut work, &request.value);
                    }
                }
                ObjectData::AsyncResume(resume) => {
                    work.push(resume.promise);
                    if let Some(snapshot) = &resume.snapshot {
                        push_snapshot(&mut work, snapshot);
                    }
                }
                ObjectData::Map(entries) => {
                    for (key, value) in entries {
                        push_value(&mut work, key);
                        push_value(&mut work, value);
                    }
                }
                ObjectData::Set(values) => {
                    for value in values {
                        push_value(&mut work, value);
                    }
                }
                ObjectData::Iterator(iterator) => {
                    if let IteratorSource::Object(id) = iterator.source {
                        work.push(id);
                    }
                }
                ObjectData::WeakMap(entries) => {
                    for (key, value) in entries {
                        work.push(*key);
                        push_value(&mut work, value);
                    }
                }
                ObjectData::WeakSet(values) => {
                    work.extend(values.iter().copied());
                }
                ObjectData::ArrayBuffer(_) | ObjectData::TextDecoder(_) => {}
                ObjectData::TypedArray(data) => {
                    work.push(data.buffer);
                }
                ObjectData::DataView(data) => {
                    work.push(data.buffer);
                }
                ObjectData::Proxy(proxy) => {
                    push_value(&mut work, &proxy.target);
                    push_value(&mut work, &proxy.handler);
                }
                ObjectData::RegExp(_) | ObjectData::Date(_) => {}
            }
        }
        let mut freed = 0;
        for index in 0..self.slots.len() {
            if self.slots[index].is_some() {
                if self.marks[index] {
                    self.marks[index] = false;
                } else {
                    self.slots[index] = None;
                    self.free.push(index as u32);
                    self.live -= 1;
                    freed += 1;
                }
            }
        }
        let floor = 1024;
        self.next_gc = self.live.saturating_mul(2).max(floor);
        freed
    }
}

fn push_value(work: &mut Vec<ObjId>, value: &Value) {
    if let Value::Object(id) = value {
        work.push(*id);
    }
}

fn push_snapshot(work: &mut Vec<ObjId>, snapshot: &FrameSnapshot) {
    work.push(snapshot.env);
    if let Some(generator) = snapshot.generator {
        work.push(generator);
    }
    for handler in &snapshot.handlers {
        work.push(handler.env);
    }
    for value in &snapshot.stack {
        push_value(work, value);
    }
    if let Some(id) = snapshot.async_promise {
        work.push(id);
    }
}
