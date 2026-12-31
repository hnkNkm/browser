//! `browser-js-scratch` — a scratch-built JavaScript engine (Milestone 1).
//!
//! The crate implements a small, pure-Rust, safe interpreter subset: a lexer
//! with spans, a recursive-descent parser, a bytecode compiler, a stack-based
//! VM with an arena mark-and-sweep collector, and a compact set of built-ins.
//!
//! See `README.md` for the supported language subset and known limitations.
//!
//! # Example
//!
//! ```
//! use browser_js_scratch::{Runtime, Value};
//!
//! let mut runtime = Runtime::new();
//! let value = runtime.eval("1 + 2 * 3", "example.js").expect("script should run");
//! assert_eq!(value.as_number(), Some(7.0));
//! assert!(matches!(value, Value::Number(_)));
//! ```

#![forbid(unsafe_code)]

pub mod ast;
mod builtins;
mod bytecode;
mod compiler;
mod error;
mod heap;
pub mod lexer;
pub mod parser;
mod regex;
mod runtime;
mod value;
mod vm;

pub use error::{JsError, StackFrame};
pub use runtime::{CallContext, Engine, HeapStats, LoadedModule, Runtime};
pub use value::{ObjId, Value};
