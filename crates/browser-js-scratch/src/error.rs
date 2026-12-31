//! Error types for the scratch JavaScript engine.

use std::fmt;

use crate::value::Value;

/// One frame in a runtime stack trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    /// Function name, or `<script>` for top-level script code.
    pub function: String,
    /// Source name supplied to [`crate::Runtime::eval`].
    pub filename: String,
    /// One-based line number.
    pub line: usize,
    /// One-based column number.
    pub column: usize,
}

impl fmt::Display for StackFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "at {} ({}:{}:{})",
            self.function, self.filename, self.line, self.column
        )
    }
}

/// Public error returned by parsing, compilation and evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsError {
    /// Lexical or grammatical error (including unsupported syntax).
    Syntax {
        /// Human readable diagnostic.
        message: String,
        /// Source name supplied to [`crate::Runtime::eval`].
        filename: String,
        /// One-based line number.
        line: usize,
        /// One-based column number (in Unicode scalar values).
        column: usize,
    },
    /// Uncaught JavaScript exception or runtime failure.
    Runtime {
        /// Error name (`Error`, `TypeError`, `ReferenceError`, ...).
        /// Empty for thrown primitives.
        name: String,
        /// Error message.
        message: String,
        /// Source name of the innermost frame, if known.
        filename: String,
        /// One-based line number of the innermost frame (0 when unknown).
        line: usize,
        /// One-based column number of the innermost frame (0 when unknown).
        column: usize,
        /// Stack trace from innermost to outermost frame.
        stack: Vec<StackFrame>,
    },
    /// Error reported by the embedding host.
    Host(String),
}

impl JsError {
    /// Convenience constructor for a syntax error.
    pub fn syntax(message: impl Into<String>, filename: &str, line: usize, column: usize) -> Self {
        Self::Syntax {
            message: message.into(),
            filename: filename.to_string(),
            line,
            column,
        }
    }

    /// Convenience constructor for a runtime error without location information.
    pub fn runtime(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Runtime {
            name: name.into(),
            message: message.into(),
            filename: String::new(),
            line: 0,
            column: 0,
            stack: Vec::new(),
        }
    }

    /// Convenience constructor for a runtime error with a stack trace.
    pub fn runtime_with_stack(
        name: impl Into<String>,
        message: impl Into<String>,
        stack: Vec<StackFrame>,
    ) -> Self {
        let (filename, line, column) = match stack.first() {
            Some(frame) => (frame.filename.clone(), frame.line, frame.column),
            None => (String::new(), 0, 0),
        };
        Self::Runtime {
            name: name.into(),
            message: message.into(),
            filename,
            line,
            column,
            stack,
        }
    }
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax {
                message,
                filename,
                line,
                column,
            } => write!(f, "SyntaxError: {message} ({filename}:{line}:{column})"),
            Self::Runtime {
                name,
                message,
                filename,
                line,
                column,
                stack,
            } => {
                if name.is_empty() {
                    write!(f, "{message}")?;
                } else {
                    write!(f, "{name}: {message}")?;
                }
                if !filename.is_empty() && *line > 0 {
                    write!(f, " ({filename}:{line}:{column})")?;
                }
                for frame in stack {
                    write!(f, "\n    {frame}")?;
                }
                Ok(())
            }
            Self::Host(message) => write!(f, "HostError: {message}"),
        }
    }
}

impl std::error::Error for JsError {}

/// Internal VM error: a thrown JavaScript value or an uncatchable host error.
#[derive(Debug)]
pub(crate) enum VmError {
    /// A JavaScript value was thrown (`throw expr` or an engine-raised error).
    Thrown {
        value: Value,
        stack: Vec<StackFrame>,
    },
    /// An error that cannot be caught by JavaScript code.
    Fatal(JsError),
}
