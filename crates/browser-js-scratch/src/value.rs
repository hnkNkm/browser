//! JavaScript value representation and primitive conversions.

use std::rc::Rc;

/// Handle to an object stored in the runtime heap.
///
/// Handles are only meaningful for the [`crate::Runtime`] that produced them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjId(pub u32);

/// Property key: either a string or a symbol id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum PropKey {
    Str(Rc<str>),
    Sym(u32),
}

impl PropKey {
    pub fn string(text: impl Into<Rc<str>>) -> Self {
        Self::Str(text.into())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            Self::Sym(_) => None,
        }
    }
}

/// A JavaScript value.
#[derive(Debug, Clone)]
pub enum Value {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// Boolean primitive.
    Bool(bool),
    /// IEEE-754 double.
    Number(f64),
    /// String primitive (immutable, reference counted; not part of the GC heap).
    String(Rc<str>),
    /// Symbol primitive (index into the runtime's symbol description table).
    Symbol(u32),
    /// BigInt primitive (signed 128-bit supported range).
    BigInt(i128),
    /// Reference to a heap object (plain object, array, function, environment).
    Object(ObjId),
}

impl Value {
    /// Creates a string value.
    pub fn string(s: impl Into<Rc<str>>) -> Self {
        Self::String(s.into())
    }

    /// Whether this is `undefined`.
    pub fn is_undefined(&self) -> bool {
        matches!(self, Self::Undefined)
    }

    /// Whether this is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Whether this is `null` or `undefined`.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Null)
    }

    /// Whether this is a boolean.
    pub fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Whether this is a number.
    pub fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }

    /// Whether this is a string.
    pub fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    /// Whether this is a symbol.
    pub fn is_symbol(&self) -> bool {
        matches!(self, Self::Symbol(_))
    }

    /// Whether this is an object reference (objects, arrays, functions).
    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    /// Returns the boolean payload, if this is a boolean.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns the numeric payload, if this is a number.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// Returns the string payload, if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the symbol id, if this is a symbol.
    pub fn as_symbol(&self) -> Option<u32> {
        match self {
            Self::Symbol(id) => Some(*id),
            _ => None,
        }
    }

    /// Whether this is a BigInt.
    pub fn is_bigint(&self) -> bool {
        matches!(self, Self::BigInt(_))
    }

    /// Returns the BigInt payload, if this is a BigInt.
    pub fn as_bigint(&self) -> Option<i128> {
        match self {
            Self::BigInt(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns the object handle, if this is an object reference.
    pub fn as_object(&self) -> Option<ObjId> {
        match self {
            Self::Object(id) => Some(*id),
            _ => None,
        }
    }

    /// JavaScript `ToBoolean` for values that do not require heap access.
    ///
    /// All objects and symbols are truthy, so this matches ECMAScript semantics.
    pub fn truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::String(s) => !s.is_empty(),
            Self::BigInt(value) => *value != 0,
            Self::Symbol(_) | Self::Object(_) => true,
        }
    }
}

/// Formats a number using JavaScript-like rules for the common cases.
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        // Covers both +0 and -0.
        return "0".to_string();
    }
    if n.is_infinite() {
        return if n.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    // Rust's Display for f64 prints integral values without a trailing ".0"
    // and uses exponent-free notation for normal magnitudes.
    format!("{n}")
}

/// Formats a BigInt in decimal.
pub fn bigint_to_string(value: i128) -> String {
    value.to_string()
}

/// JavaScript `ToNumber` for strings (also used by `Number(...)` / `parseInt`).
pub fn string_to_number(s: &str) -> f64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if trimmed == "Infinity" || trimmed == "+Infinity" {
        return f64::INFINITY;
    }
    if trimmed == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return parse_radix_digits(hex, 16);
    }
    if let Some(bin) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        return parse_radix_digits(bin, 2);
    }
    if let Some(oct) = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
    {
        return parse_radix_digits(oct, 8);
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_radix_digits(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut value = 0.0_f64;
    for ch in digits.chars() {
        match ch.to_digit(radix) {
            Some(d) => value = value * f64::from(radix) + f64::from(d),
            None => return f64::NAN,
        }
    }
    value
}

/// Parses a canonical array index from a property key.
///
/// Returns `None` for keys that are not non-negative integers, for `"01"`-style
/// non-canonical forms, and for indices that do not fit in `usize`.
pub fn parse_array_index(key: &str) -> Option<usize> {
    if key.is_empty() {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<usize>().ok()
}

/// Converts a `Value` to a property key when no user code is needed.
///
/// Returns `None` when converting an object would require calling `toString`.
pub(crate) fn primitive_property_key(value: &Value) -> Option<PropKey> {
    match value {
        Value::String(s) => Some(PropKey::Str(Rc::clone(s))),
        Value::Symbol(id) => Some(PropKey::Sym(*id)),
        Value::Number(n) => Some(PropKey::Str(Rc::from(number_to_string(*n)))),
        Value::BigInt(n) => Some(PropKey::Str(Rc::from(bigint_to_string(*n)))),
        Value::Bool(b) => Some(PropKey::Str(Rc::from(if *b { "true" } else { "false" }))),
        Value::Null => Some(PropKey::Str(Rc::from("null"))),
        Value::Undefined => Some(PropKey::Str(Rc::from("undefined"))),
        Value::Object(_) => None,
    }
}

/// Strict equality (`===`).
pub fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x == y,
        _ => false,
    }
}
