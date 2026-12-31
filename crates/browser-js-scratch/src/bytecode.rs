//! Stack-machine bytecode and compiled function prototypes.

use std::rc::Rc;

use crate::ast::Param;
use crate::value::Value;

/// Source location attached to a bytecode instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Location {
    pub line: usize,
    pub column: usize,
}

/// A single bytecode instruction.
#[derive(Debug, Clone)]
pub(crate) enum Op {
    Const(u32),
    Undefined,
    Null,
    True,
    False,
    Pop,
    Dup,
    Dup2,
    Swap,
    /// Rotates the top three stack values left: `[a, b, c] -> [b, c, a]`.
    Rotate3,
    GetName(Rc<str>),
    SetName(Rc<str>),
    TypeOfName(Rc<str>),
    DeleteName(Rc<str>),
    DeclareVar(Rc<str>),
    DeclareLet(Rc<str>, bool),
    PushEnv,
    PopEnv,
    /// Clones the current environment (used for per-iteration `let` bindings).
    CloneEnv,
    GetThis,
    GetProp(Rc<str>),
    SetProp(Rc<str>),
    DefineProp(Rc<str>),
    DefinePropKey,
    ObjectSpread,
    /// Stack `[source, excluded_keys_array] -> [rest_object]`.
    ObjectRest,
    DefineMethod(Rc<str>, bool),
    DefineMethodKey(bool),
    DefineAccessor {
        key: Rc<str>,
        get: bool,
        enumerable: bool,
    },
    DefineAccessorKey {
        get: bool,
        enumerable: bool,
    },
    GetIndex,
    SetIndex,
    DeleteProp(Rc<str>),
    DeleteIndex,
    GetSuperProp(Rc<str>),
    SetSuperProp(Rc<str>),
    GetSuperIndex,
    SetSuperIndex,
    CallSuper(u32),
    CallSuperArray,
    CallSuperMethod(Rc<str>, u32),
    CallSuperMethodArray(Rc<str>),
    CallSuperIndex(u32),
    CallSuperIndexArray,
    NewObject,
    NewArray(u32),
    ArrayAppend,
    ArraySpread,
    MakeRegExp(Rc<str>, Rc<str>),
    ImportDynamic(Rc<str>),
    Closure(u32),
    InitClass {
        has_super: bool,
    },
    Call(u32),
    CallArray,
    CallWithThis(u32),
    CallWithThisArray,
    CallMethod(Rc<str>, u32),
    CallMethodArray(Rc<str>),
    CallIndex(u32),
    CallIndexArray,
    Construct(u32),
    ConstructArray,
    Return,
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    JumpIfNotNullish(u32),
    JumpIfNullishKeep(u32),
    Yield,
    Await,
    ForInKeys,
    Throw,
    PushHandler(u32),
    PopHandler,
    SetCompletion,
    GetAsyncIterator,
    GetIterator,
    /// Stack `[iter] -> [iter, value, done]`.
    IteratorNext,
    /// Stack `[iter] -> [array]`; drains remaining iterator values into an array.
    IteratorRest,
    Add,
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
    Neg,
    Pos,
    Not,
    BitNot,
    TypeOf,
    ToString,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    InstanceOf,
    UpdateName {
        name: Rc<str>,
        delta: f64,
        prefix: bool,
    },
    UpdateProp {
        name: Rc<str>,
        delta: f64,
        prefix: bool,
    },
    UpdateIndex {
        delta: f64,
        prefix: bool,
    },
}

/// A compiled code unit: instructions, locations, constant pool and nested functions.
#[derive(Debug, Clone)]
pub(crate) struct Chunk {
    pub code: Vec<Op>,
    pub locations: Vec<Location>,
    pub constants: Vec<Value>,
    pub functions: Vec<Rc<FunctionProto>>,
    pub source_name: Rc<str>,
    pub strict: bool,
}

impl Chunk {
    pub fn new(source_name: Rc<str>, strict: bool) -> Self {
        Self {
            code: Vec::new(),
            locations: Vec::new(),
            constants: Vec::new(),
            functions: Vec::new(),
            source_name,
            strict,
        }
    }

    pub fn add_constant(&mut self, value: Value) -> u32 {
        self.constants.push(value);
        (self.constants.len() - 1) as u32
    }
}

/// Compiled form of a function or arrow function.
#[derive(Debug, Clone)]
pub(crate) struct FunctionProto {
    pub name: Rc<str>,
    pub params: Vec<Param>,
    pub is_arrow: bool,
    pub is_class: bool,
    pub is_async: bool,
    pub is_generator: bool,
    pub strict: bool,
    pub chunk: Rc<Chunk>,
}

impl FunctionProto {
    /// Number of parameters before the first default or rest parameter.
    pub fn expected_arity(&self) -> usize {
        self.params
            .iter()
            .take_while(|param| param.default.is_none() && !param.rest)
            .count()
    }
}
