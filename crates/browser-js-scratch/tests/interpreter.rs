#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::rc::Rc;

use browser_js_scratch::{JsError, Runtime, Value};

fn eval(source: &str) -> Result<Value, JsError> {
    let mut runtime = Runtime::new();
    runtime.eval(source, "test.js")
}

fn number(source: &str) -> f64 {
    eval(source)
        .unwrap_or_else(|error| panic!("{source} failed: {error}"))
        .as_number()
        .unwrap_or_else(|| panic!("{source} did not evaluate to a number"))
}

fn text(source: &str) -> String {
    let mut runtime = Runtime::new();
    let value = runtime
        .eval(source, "test.js")
        .unwrap_or_else(|error| panic!("{source} failed: {error}"));
    runtime
        .to_string(&value)
        .unwrap_or_else(|error| panic!("{source} could not be stringified: {error}"))
}

fn runtime_error(source: &str) -> JsError {
    let mut runtime = Runtime::new();
    match runtime.eval(source, "test.js") {
        Ok(value) => panic!("expected an error, got {value:?}"),
        Err(error) => error,
    }
}

fn assert_number(source: &str, expected: f64) {
    let actual = number(source);
    assert!(
        actual == expected
            || (actual.is_nan() && expected.is_nan())
            || (actual - expected).abs() < 1e-9,
        "{source}: expected {expected}, got {actual}"
    );
}

fn assert_text(source: &str, expected: &str) {
    assert_eq!(text(source), expected, "source: {source}");
}

fn assert_runtime_error(error: &JsError, expected_name: &str, expected_message: &str) {
    match error {
        JsError::Runtime { name, message, .. } => {
            assert_eq!(name, expected_name, "error: {error}");
            assert_eq!(message, expected_message, "error: {error}");
        }
        other => panic!("expected runtime error, got {other:?}"),
    }
}

// -------------------------------------------------------------------------
// Arithmetic, precedence and operators
// -------------------------------------------------------------------------

#[test]
fn arithmetic_precedence_and_associativity() {
    assert_number("1 + 2 * 3", 7.0);
    assert_number("(1 + 2) * 3", 9.0);
    assert_number("10 - 2 - 3", 5.0);
    assert_number("2 * 3 % 4", 2.0);
    assert_number("-2 * 3", -6.0);
    assert_number("10 / 4", 2.5);
    assert_number("1e3 + 2.5e-1", 1000.25);
    assert_number("0x1f + 0b10 + 0o10", 41.0);
    assert_number("2 + 3 * 4 - 6 / 2", 11.0);
    assert_number("(2 + 3) * (4 - 1)", 15.0);
}

#[test]
fn numeric_edge_cases() {
    assert!(number("0 / 0").is_nan());
    assert_eq!(number("1 / 0"), f64::INFINITY);
    assert_eq!(number("-1 / 0"), f64::NEG_INFINITY);
    assert_eq!(number("-0"), 0.0);
    assert!(number("-0").is_sign_negative());
    assert_eq!(number("1 / -0"), f64::NEG_INFINITY);
    assert_eq!(number("7 % 3"), 1.0);
    assert_eq!(number("-7 % 3"), -1.0);
}

#[test]
fn unary_operators_and_typeof() {
    assert_number("-5 + +'2'", -3.0);
    assert_number("!0 ? 1 : 0", 1.0);
    assert_number("!!'' ? 1 : 0", 0.0);
    assert_text("typeof 1", "number");
    assert_text("typeof 'x'", "string");
    assert_text("typeof true", "boolean");
    assert_text("typeof undefined", "undefined");
    assert_text("typeof null", "object");
    assert_text("typeof {} ", "object");
    assert_text("typeof []", "object");
    assert_text("typeof function(){}", "function");
    assert_text("typeof missingName", "undefined");
}

#[test]
fn equality_and_comparisons() {
    assert_number("1 == '1' ? 1 : 0", 1.0);
    assert_number("1 === '1' ? 1 : 0", 0.0);
    assert_number("null == undefined ? 1 : 0", 1.0);
    assert_number("null === undefined ? 1 : 0", 0.0);
    assert_number("0 == false ? 1 : 0", 1.0);
    assert_number("0 === false ? 1 : 0", 0.0);
    assert_number("NaN == NaN ? 1 : 0", 0.0);
    assert_number("NaN !== NaN ? 1 : 0", 1.0);
    assert_number("1 != '2' ? 1 : 0", 1.0);
    assert_number("2 < 3 ? 1 : 0", 1.0);
    assert_number("2 <= 2 ? 1 : 0", 1.0);
    assert_number("3 > 2 ? 1 : 0", 1.0);
    assert_number("3 >= 4 ? 1 : 0", 0.0);
    assert_number("NaN < 1 ? 1 : 0", 0.0);
    assert_number("'apple' < 'banana' ? 1 : 0", 1.0);
    assert_number("'10' < '9' ? 1 : 0", 1.0);
    assert_number("'10' < 9 ? 1 : 0", 0.0);
    assert_number("[1] == 1 ? 1 : 0", 1.0);
}

#[test]
fn string_concatenation_and_coercion() {
    assert_text("1 + '2'", "12");
    assert_number("'3' * '4'", 12.0);
    assert_number("'5' - 2", 3.0);
    assert_text("'a' + 'b' + 'c'", "abc");
    assert_text("[1, 2] + ''", "1,2");
    assert_text("'x' + {a: 1}", "x[object Object]");
    assert_number("1 + null", 1.0);
    assert!(number("1 + undefined").is_nan());
    assert_number("true + true", 2.0);
    assert_text("String(123)", "123");
    assert_text("String(null)", "null");
    assert_text("String(undefined)", "undefined");
    assert_text("String([1, [2, 3]])", "1,2,3");
    assert_number("Number('42')", 42.0);
    assert_number("Number('0x10')", 16.0);
    assert_number("Number('')", 0.0);
    assert_number("Number(' 2.5 ')", 2.5);
    assert!(number("Number('abc')").is_nan());
    assert_number("Boolean(0) ? 1 : 0", 0.0);
    assert_number("Boolean('x') ? 1 : 0", 1.0);
    assert_number("isNaN('abc') ? 1 : 0", 1.0);
    assert_number("isFinite(1 / 0) ? 1 : 0", 0.0);
    assert_number("parseInt('42px')", 42.0);
    assert_number("parseInt('ff', 16)", 255.0);
    assert_number("parseFloat('3.5abc')", 3.5);
    assert_number("parseInt('-17')", -17.0);
}

// -------------------------------------------------------------------------
// Variables, scoping and hoisting
// -------------------------------------------------------------------------

#[test]
fn variable_declarations_and_assignment() {
    assert_number("var x = 1; x += 2; x", 3.0);
    assert_number("let x = 10; x -= 4; x *= 3; x /= 2; x %= 7; x", 2.0);
    assert_number("let x = 1, y = 2; x = y = 5; x + y", 10.0);
    assert_number("let x = 5; let y = x++; x * 10 + y", 65.0);
    assert_number("let x = 5; let y = ++x; x * 10 + y", 66.0);
    assert_number("let x = 5; x--; x", 4.0);
    assert_number("let o = { n: 1 }; o.n += 4; o.n++ + o.n", 11.0);
    assert_number("let a = [1, 2]; a[0] += 5; a[0]", 6.0);
}

#[test]
fn block_scoping_and_shadowing() {
    assert_number("let x = 1; { let x = 2; } x", 1.0);
    assert_number("let x = 1; { let x = 2; x = 3; } x", 1.0);
    assert_number("var x = 1; { var x = 2; } x", 2.0);
    assert_number("let x = 1; { x = 2; } x", 2.0);
    assert_number(
        "let out = 0; for (let i = 0; i < 3; i++) { out += i; } out",
        3.0,
    );
    assert_text(
        "let r = ''; for (let i = 0; i < 3; i++) { r += i; } typeof i",
        "undefined",
    );
    assert_number("let x = 1; { let y = x + 1; } x", 1.0);
}

#[test]
fn temporal_dead_zone_and_const() {
    let error = runtime_error("let x = 1; { x; let x = 2; }");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "ReferenceError" && message.contains("before initialization")),
        "unexpected error: {error}"
    );
    let error = runtime_error("const x = 1; x = 2;");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "TypeError" && message.contains("constant")),
        "unexpected error: {error}"
    );
    assert_number("const x = 4; x * 2", 8.0);
    let error = runtime_error("missingName;");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "ReferenceError" && message.contains("missingName")),
        "unexpected error: {error}"
    );
    assert_number("implicitGlobal = 9; implicitGlobal", 9.0);
}

#[test]
fn hoisting_of_functions_and_vars() {
    assert_number("f(); function f() { return 42; }", 42.0);
    assert_text("typeof x; var x = 1;", "undefined");
    assert_number(
        "function outer() { return x; var x = 7; } typeof outer() === 'undefined' ? 1 : 0",
        1.0,
    );
    assert_number(
        "function g() { return 1; } function g() { return 2; } g()",
        2.0,
    );
}

#[test]
fn this_and_global_object() {
    assert_number("var x = 7; this.x", 7.0);
    assert_number("globalThis.y = 3; y", 3.0);
    assert_number("let z = 5; globalThis.z", 5.0);
    assert_number("this === globalThis ? 1 : 0", 1.0);
}

// -------------------------------------------------------------------------
// Control flow
// -------------------------------------------------------------------------

#[test]
fn conditionals_and_ternary() {
    assert_number("let x = 5; if (x > 3) { x = 10; } else { x = 0; } x", 10.0);
    assert_number("let x = 1; if (x > 3) x = 10; else x = 20; x", 20.0);
    assert_number("let x = 1; if (x > 3) x = 10; x", 1.0);
    assert_number("true ? 1 : 2", 1.0);
    assert_number("false ? 1 : 2", 2.0);
    assert_number("let x = 2; x === 1 ? 10 : x === 2 ? 20 : 30", 20.0);
}

#[test]
fn loops_and_jumps() {
    assert_number(
        "let sum = 0; let i = 0; while (i < 5) { sum += i; i++; } sum",
        10.0,
    );
    assert_number(
        "let sum = 0; for (let i = 1; i <= 5; i++) { sum += i; } sum",
        15.0,
    );
    assert_number(
        "let n = 0; for (let i = 0; i < 10; i++) { if (i % 2 === 0) continue; n += i; } n",
        25.0,
    );
    assert_number(
        "let n = 0; for (let i = 0; i < 10; i++) { if (i === 4) break; n += i; } n",
        6.0,
    );
    assert_number("let i = 0; for (;;) { if (i === 3) break; i++; } i", 3.0);
    assert_text(
        "let out = ''; for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j === 1) continue; if (j === 2) break; out += i + '' + j; } } out",
        "001020",
    );
    assert_number(
        "let n = 0; for (let i = 0; i < 3; i++) { let j = 0; while (true) { j++; if (j === 2) break; } n += j; } n",
        6.0,
    );
}

#[test]
fn logical_short_circuit_and_comma() {
    assert_number("1 && 2", 2.0);
    assert_number("0 || 5", 5.0);
    assert_text("'' || 'fallback'", "fallback");
    assert_number("null && 1 ? 1 : 0", 0.0);
    assert_number(
        "let calls = 0; function bump() { calls++; return true; } false && bump(); true || bump(); calls",
        0.0,
    );
    assert_number(
        "let calls = 0; function bump() { calls++; return false; } true && bump(); calls",
        1.0,
    );
    assert_number("(1, 2, 3)", 3.0);
    assert_number("let a = 0; let b = 0; a = (b = 3, b + 1); a * 10 + b", 43.0);
}

// -------------------------------------------------------------------------
// Functions, closures, recursion, prototypes
// -------------------------------------------------------------------------

#[test]
fn functions_closures_and_recursion() {
    assert_number(
        "function fib(n) { if (n < 2) return n; return fib(n - 1) + fib(n - 2); } fib(15)",
        610.0,
    );
    assert_number(
        "function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); } fact(6)",
        720.0,
    );
    // Deep JavaScript recursion runs on the explicit VM frame stack.
    assert_number(
        "function depth(n) { return n === 0 ? 0 : 1 + depth(n - 1); } depth(400)",
        400.0,
    );
    assert_number(
        "function makeCounter() { let count = 0; return function () { count += 1; return count; }; } let c = makeCounter(); c(); c(); c()",
        3.0,
    );
    assert_number(
        "function makeAdder(x) { return function (y) { return x + y; }; } let add5 = makeAdder(5); add5(10)",
        15.0,
    );
    assert_number(
        "let f = function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); }; f(5)",
        120.0,
    );
    assert_number(
        "function applyTwice(f, x) { return f(f(x)); } applyTwice(function (n) { return n * 3; }, 2)",
        18.0,
    );
    assert_number(
        "function sum() { let total = 0; for (let i = 0; i < arguments.length; i++) { total += arguments[i]; } return total; } sum(1, 2, 3, 4)",
        10.0,
    );
    assert_number("function f(a, b) { return a + b; } f(1)", f64::NAN);
    assert_number(
        "function f(a, b) { return b; } f(1) === undefined ? 1 : 0",
        1.0,
    );
}

#[test]
fn arrow_functions() {
    assert_number("let add = (a, b) => a + b; add(2, 3)", 5.0);
    assert_number("let square = x => x * x; square(6)", 36.0);
    assert_number("let f = () => 7; f()", 7.0);
    assert_number(
        "let f = (x) => { let y = x + 1; return y * 2; }; f(4)",
        10.0,
    );
    assert_number(
        "let compose = (f, g) => x => f(g(x)); compose(x => x + 1, x => x * 2)(5)",
        11.0,
    );
    assert_number(
        "let obj = { v: 42, get: function () { return (() => this.v)(); } }; obj.get()",
        42.0,
    );
    assert_number(
        "let arr = [1, 2, 3].map(x => x * 2).filter(x => x > 2); arr.join(',') === '4,6' ? 1 : 0",
        1.0,
    );
    let error = runtime_error("let f = () => 1; new f();");
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "TypeError"),
        "unexpected error: {error}"
    );
}

#[test]
fn method_calls_this_and_call_apply() {
    assert_number(
        "let o = { x: 5, getX: function () { return this.x; } }; o.getX()",
        5.0,
    );
    assert_number(
        "let o = { x: 5, getX: function () { return this.x; } }; let f = o.getX; f() === undefined ? 1 : 0",
        1.0,
    );
    assert_number(
        "let key = 'getX'; let o = { x: 8, getX: function () { return this.x; } }; o[key]()",
        8.0,
    );
    assert_number(
        "function add(a, b) { return this.base + a + b; } add.call({ base: 10 }, 1, 2)",
        13.0,
    );
    assert_number(
        "function add(a, b) { return this.base + a + b; } add.apply({ base: 10 }, [1, 2])",
        13.0,
    );
    assert_number("function f() { return this; } f.call(7) === 7 ? 1 : 0", 1.0);
}

#[test]
fn constructors_and_prototypes() {
    assert_number(
        "function Point(x, y) { this.x = x; this.y = y; } Point.prototype.sum = function () { return this.x + this.y; }; let p = new Point(3, 4); p.sum()",
        7.0,
    );
    assert_number("function F() { return { a: 1 }; } new F().a", 1.0);
    assert_number("function G() { this.a = 2; return 5; } new G().a", 2.0);
    assert_number(
        "function F() {} let p = new F(); p.constructor === F ? 1 : 0",
        1.0,
    );
    assert_number(
        "let o = {}; o.toString() === '[object Object]' ? 1 : 0",
        1.0,
    );
    assert_number("Array.isArray([]) && !Array.isArray({}) ? 1 : 0", 1.0);
}

#[test]
fn recursion_limit_is_reported_cleanly() {
    let error = runtime_error("function f() { return f(); } f();");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "RangeError" && message.contains("Maximum call stack")),
        "unexpected error: {error}"
    );

    // Native-to-JavaScript re-entry (Function.prototype.call) is bounded too.
    let error = runtime_error("function f() { return f.call(null); } f();");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "RangeError" && message.contains("Maximum call stack")),
        "unexpected error: {error}"
    );
}

// -------------------------------------------------------------------------
// Arrays, objects, strings, builtins
// -------------------------------------------------------------------------

#[test]
fn array_basics_and_methods() {
    assert_number("[1, 2, 3].length", 3.0);
    assert_number("[1, 2, 3][1]", 2.0);
    assert_number("[1, , 3].length", 3.0);
    assert_text("typeof [1, , 3][1]", "undefined");
    assert_number("let a = [1]; a[3] = 4; a.length * 10 + a[3]", 44.0);
    assert_number("let a = [1, 2, 3]; a.length = 1; a.length", 1.0);
    assert_number("let a = []; a.push(1, 2); a.push(3); a.length", 3.0);
    assert_number(
        "let a = [1, 2, 3]; a.pop(); a.join('-') === '1-2' ? 1 : 0",
        1.0,
    );
    assert_number(
        "let a = [1, 2, 3]; a.shift(); a.unshift(9, 8); a.join(',') === '9,8,2,3' ? 1 : 0",
        1.0,
    );
    assert_text("[1, null, 3, undefined].join(',')", "1,,3,");
    assert_text("[1, 2, 3, 4].slice(1, 3).join(',')", "2,3");
    assert_text("[1, 2, 3, 4].slice(-2).join(',')", "3,4");
    assert_number("[1, 2, 3].indexOf(2)", 1.0);
    assert_number("[1, 2, 3].indexOf(9)", -1.0);
    assert_text("[1, 2].concat([3, 4], 5).join(',')", "1,2,3,4,5");
    assert_text("[1, 2, 3].reverse().join(',')", "3,2,1");
    assert_text(
        "[1, 2, 3].map(function (x) { return x * x; }).join(',')",
        "1,4,9",
    );
    assert_text(
        "[1, 2, 3, 4].filter(function (x) { return x % 2 === 0; }).join(',')",
        "2,4",
    );
    assert_number(
        "[1, 2, 3].reduce(function (a, b) { return a + b; }, 10)",
        16.0,
    );
    assert_number("[1, 2, 3].reduce(function (a, b) { return a + b; })", 6.0);
    assert_number(
        "let t = 0; [1, 2, 3].forEach(function (x, i) { t += x * i; }); t",
        8.0,
    );
    assert_number("Array(3).length", 3.0);
    assert_number("Array(1, 2, 3).length", 3.0);
    assert_number("new Array(2).length", 2.0);
    assert_number(
        "let a = []; for (let i = 0; i < 100; i++) { a.push(i); } a.length",
        100.0,
    );
}

#[test]
fn object_basics_and_builtins() {
    assert_number("let o = { a: 1, b: 2 }; o.a + o['b']", 3.0);
    assert_number("let o = {}; o.x = 1; o.x += 2; o.x", 3.0);
    assert_number("let o = { a: { b: { c: 5 } } }; o.a.b.c", 5.0);
    assert_number("let x = 3; let o = { x }; o.x", 3.0);
    assert_number(
        "let o = { v: 4, get: function () { return this.v; } }; o.get()",
        4.0,
    );
    assert_number("let o = { v: 4, get() { return this.v; } }; o.get()", 4.0);
    assert_text("Object.keys({ a: 1, b: 2, c: 3 }).join(',')", "a,b,c");
    assert_text("Object.values({ a: 1, b: 2 }).join(',')", "1,2");
    assert_text("Object.keys([10, 20]).join(',')", "0,1");
    assert_number("let o = Object.create(null); o.x = 1; o.x", 1.0);
    assert_number(
        "({ a: 1 }).hasOwnProperty('a') && !({ a: 1 }).hasOwnProperty('b') ? 1 : 0",
        1.0,
    );
    assert_number("'abc'.hasOwnProperty('length') ? 1 : 0", 1.0);
    assert_text("String({})", "[object Object]");
}

#[test]
fn string_methods() {
    assert_number("'hello'.length", 5.0);
    assert_text("'hello'[1]", "e");
    assert_text("'hello'.charAt(0)", "h");
    assert_text("'hello'.charAt(99)", "");
    assert_number("'hello'.charCodeAt(0)", 104.0);
    assert_number("'hello world'.indexOf('world')", 6.0);
    assert_number("'hello'.indexOf('z')", -1.0);
    assert_text("'hello world'.slice(0, 5)", "hello");
    assert_text("'hello world'.slice(-5)", "world");
    assert_text("'hello'.substring(1, 3)", "el");
    assert_text("'hello'.substring(3, 1)", "el");
    assert_text("'Hello'.toUpperCase()", "HELLO");
    assert_text("'Hello'.toLowerCase()", "hello");
    assert_text("'  trim me  '.trim()", "trim me");
    assert_text("'a,b,c'.split(',').join('|')", "a|b|c");
    assert_text("'abc'.split('').join('-')", "a-b-c");
    assert_text("'a,b,c'.split(',', 2).join('|')", "a|b");
    assert_number("'hello'.includes('ell') ? 1 : 0", 1.0);
    assert_number(
        "'hello'.startsWith('he') && 'hello'.endsWith('lo') ? 1 : 0",
        1.0,
    );
    assert_text("'ab'.repeat(3)", "ababab");
    assert_text("'a'.concat('b', 'c')", "abc");
    assert_number("(1.2345).toFixed(2) === '1.23' ? 1 : 0", 1.0);
    assert_text("(255).toString(16)", "ff");
    assert_text("(10).toString(2)", "1010");
    assert_text("'a\\nb'.split('\\n').join('|')", "a|b");
    assert_text("'\\x41\\u0042'", "AB");
    assert_text("'\\uD83D\\uDE00'", "\u{1F600}");
}

#[test]
fn math_builtins() {
    assert_number("Math.abs(-5)", 5.0);
    assert_number("Math.floor(2.9)", 2.0);
    assert_number("Math.ceil(2.1)", 3.0);
    assert_number("Math.round(2.5)", 3.0);
    assert_number("Math.round(-2.5)", -2.0);
    assert_number("Math.trunc(-2.9)", -2.0);
    assert_number("Math.sqrt(81)", 9.0);
    assert_number("Math.pow(2, 10)", 1024.0);
    assert_number("Math.min(4, 2, 9)", 2.0);
    assert_number("Math.max(4, 2, 9)", 9.0);
    assert_number("Math.min()", f64::INFINITY);
    assert_number("Math.max()", f64::NEG_INFINITY);
    assert_number("Math.sign(-7)", -1.0);
    assert!((number("Math.PI") - std::f64::consts::PI).abs() < 1e-12);
}

#[test]
fn json_builtins() {
    assert_text(
        "JSON.stringify({ a: 1, b: [true, null, 'x'] })",
        r#"{"a":1,"b":[true,null,"x"]}"#,
    );
    assert_text("JSON.stringify('a\\nb\"c')", r#""a\nb\"c""#);
    assert_text(
        "JSON.stringify([undefined, function () {}, NaN])",
        "[null,null,null]",
    );
    assert_text("JSON.stringify({ a: undefined, b: 1 })", r#"{"b":1}"#);
    assert_text("JSON.stringify(undefined)", "undefined");
    assert_number(
        "JSON.parse('{\"a\":[1,2,{\"b\":true}]}').a[2].b ? 1 : 0",
        1.0,
    );
    assert_text("JSON.parse('\"a\\\\nb\"')", "a\nb");
    assert_number("JSON.parse('42')", 42.0);
    assert_number("JSON.parse('[1, 2, 3]').length", 3.0);
    let error = runtime_error("JSON.parse('{bad}');");
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "SyntaxError"),
        "unexpected error: {error}"
    );
    let error = runtime_error("let a = {}; a.self = a; JSON.stringify(a);");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "TypeError" && message.contains("circular")),
        "unexpected error: {error}"
    );
    let error = runtime_error(
        "let root = []; let cur = root; for (let i = 0; i < 200; i++) { let next = []; cur.push(next); cur = next; } JSON.stringify(root);",
    );
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "RangeError"),
        "unexpected error: {error}"
    );
}

#[test]
fn print_and_console_capture() {
    let captured = Rc::new(RefCell::new(String::new()));
    let sink = Rc::clone(&captured);
    let mut runtime = Runtime::new();
    runtime.set_print(move |line| {
        sink.borrow_mut().push_str(line);
        sink.borrow_mut().push('\n');
    });
    runtime
        .eval(
            "console.log('a', 1); print('b'); console.warn('c');",
            "print.js",
        )
        .unwrap();
    assert_eq!(&*captured.borrow(), "a 1\nb\nc\n");
}

// -------------------------------------------------------------------------
// Exceptions and try/catch
// -------------------------------------------------------------------------

#[test]
fn throw_and_uncaught_errors() {
    let error = runtime_error("throw 'boom';");
    assert_runtime_error(&error, "", "boom");

    let error = runtime_error("throw new Error('bad');");
    assert_runtime_error(&error, "Error", "bad");

    let error = runtime_error("throw new TypeError('wrong');");
    assert_runtime_error(&error, "TypeError", "wrong");

    let error = runtime_error("undefined.foo;");
    assert!(
        matches!(&error, JsError::Runtime { name, message, .. } if name == "TypeError" && message.contains("undefined")),
        "unexpected error: {error}"
    );

    let error = runtime_error("null.x = 1;");
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "TypeError"),
        "unexpected error: {error}"
    );

    let error = runtime_error("let x = 1; x();");
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "TypeError"),
        "unexpected error: {error}"
    );

    let error = runtime_error("new 1;");
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "TypeError"),
        "unexpected error: {error}"
    );

    let error = runtime_error("throw 42;");
    assert_runtime_error(&error, "", "42");

    assert_text("String(new Error('x'))", "Error: x");
}

#[test]
fn try_catch_handles_thrown_values_and_runtime_errors() {
    assert_number("try { throw 41; } catch (e) { e + 1; }", 42.0);
    assert_text("try { throw 'oops'; } catch (e) { e; }", "oops");
    assert_text("try { undefined.foo; } catch (e) { e.name; }", "TypeError");
    assert_text(
        "try { throw new Error('inner'); } catch (e) { e.message; }",
        "inner",
    );
    assert_text(
        "function f() { throw new Error('deep'); } try { f(); } catch (e) { e.message; }",
        "deep",
    );
    assert_number("try { throw 1; } catch (e) { e * 2; } ", 2.0);
    assert_number(
        "let x = 0; try { x = 1; throw 'e'; x = 2; } catch (e) { x += 10; } x",
        11.0,
    );
    assert_number(
        "let x = 1; try { let x = 2; throw 1; } catch (e) { x += 10; } x",
        11.0,
    );
    assert_number(
        "try { try { throw 1; } catch (e) { throw e + 1; } } catch (e) { e; }",
        2.0,
    );
    assert_number("let r = 0; try { r = 5; } catch (e) { r = 9; } r", 5.0);
}

#[test]
fn break_continue_and_return_through_try_catch() {
    assert_text(
        "let out = ''; for (let i = 0; i < 3; i++) { try { if (i === 1) continue; if (i === 2) break; out += i; } catch (e) {} } out",
        "0",
    );
    assert_number(
        "function f() { try { return 7; } catch (e) { return 9; } } f()",
        7.0,
    );
    assert_number(
        "function f() { try { throw 1; } catch (e) { return e + 1; } } f()",
        2.0,
    );
    assert_text(
        "let out = ''; for (let i = 0; i < 3; i++) { try { if (i === 1) continue; out += i; } catch (e) {} } out",
        "02",
    );
}

// -------------------------------------------------------------------------
// Garbage collection
// -------------------------------------------------------------------------

#[test]
fn gc_collects_garbage_and_keeps_reachable_values() {
    let mut runtime = Runtime::new();
    let value = runtime
        .eval(
            "let last = 0; for (let i = 0; i < 5000; i++) { let o = { a: i, b: [i, i + 1] }; last = o.a; } last;",
            "gc.js",
        )
        .unwrap();
    assert_eq!(value.as_number(), Some(4999.0));
    runtime.collect_garbage();
    let stats = runtime.heap_stats();
    assert!(
        stats.gc_runs >= 1,
        "expected at least one GC run, got {stats:?}"
    );
    assert!(
        stats.live_objects < 600,
        "expected garbage to be collected, live objects: {}",
        stats.live_objects
    );
    assert!(stats.total_allocations > 10_000);
}

#[test]
fn gc_preserves_closures_and_cycles_are_collectable() {
    let mut runtime = Runtime::new();
    let value = runtime
        .eval(
            "function make() { let x = 10; return function () { return x; }; } let f = make(); for (let i = 0; i < 2000; i++) { let a = {}; let b = { a: a }; a.b = b; } f();",
            "gc.js",
        )
        .unwrap();
    assert_eq!(value.as_number(), Some(10.0));
    runtime.collect_garbage();
    let stats = runtime.heap_stats();
    assert!(stats.gc_runs >= 1);
    assert!(stats.live_objects < 600, "live: {}", stats.live_objects);
    runtime.collect_garbage();
    let value = runtime.eval("f() + 1", "gc2.js").unwrap();
    assert_eq!(value.as_number(), Some(11.0));
}

// -------------------------------------------------------------------------
// Host functions and API
// -------------------------------------------------------------------------

#[test]
fn host_functions_and_value_accessors() {
    let mut runtime = Runtime::new();
    runtime.register_function("hostAdd", |ctx, args| {
        let left_value = ctx.arg(args, 0);
        let right_value = ctx.arg(args, 1);
        let left = ctx.to_number(&left_value)?;
        let right = ctx.to_number(&right_value)?;
        Ok(Value::Number(left + right))
    });
    runtime.register_function("makePoint", |ctx, args| {
        let object = ctx.new_object();
        let x = ctx.arg(args, 0);
        ctx.set_property(&object, "x", x)?;
        Ok(object)
    });
    runtime.register_function("twice", |ctx, args| {
        let function = ctx.arg(args, 0);
        let input = ctx.arg(args, 1);
        let once = ctx.call(&function, &Value::Undefined, std::slice::from_ref(&input))?;
        ctx.call(&function, &Value::Undefined, std::slice::from_ref(&once))
    });

    assert_eq!(
        runtime
            .eval("hostAdd(2, 3)", "host.js")
            .unwrap()
            .as_number(),
        Some(5.0)
    );
    assert_eq!(
        runtime
            .eval("makePoint(9).x", "host.js")
            .unwrap()
            .as_number(),
        Some(9.0)
    );
    assert_eq!(
        runtime
            .eval("twice(x => x * 3, 4)", "host.js")
            .unwrap()
            .as_number(),
        Some(36.0)
    );

    let value = runtime.eval("'hello'", "host.js").unwrap();
    assert!(value.is_string());
    assert_eq!(value.as_str(), Some("hello"));
    assert_eq!(runtime.to_string(&value).unwrap(), "hello");
    assert_eq!(
        runtime.get_global("hostAdd").map(|v| v.is_object()),
        Some(true)
    );
    assert!(runtime.get_global("doesNotExist").is_none());

    let number = Value::Number(1.5);
    assert_eq!(number.as_number(), Some(1.5));
    assert!(Value::Bool(true).as_bool().unwrap());
    assert!(Value::Null.is_null());
    assert!(Value::Undefined.is_undefined());
    assert!(!Value::Number(0.0).truthy());
    assert!(!Value::string("").truthy());
    assert!(Value::string("x").truthy());
    assert!(runtime.global_object().is_object());
}

#[test]
fn runtime_state_persists_between_evals() {
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var counter = 0; function next() { counter += 1; return counter; }",
            "a.js",
        )
        .unwrap();
    assert_eq!(
        runtime.eval("next(); next();", "b.js").unwrap().as_number(),
        Some(2.0)
    );
    runtime.set_global("hostValue", Value::Number(40.0));
    assert_eq!(
        runtime
            .eval("hostValue + counter", "c.js")
            .unwrap()
            .as_number(),
        Some(42.0)
    );
}
