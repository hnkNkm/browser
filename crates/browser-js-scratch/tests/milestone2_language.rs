#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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

fn assert_error_name(source: &str, expected: &str) {
    let error = runtime_error(source);
    match &error {
        JsError::Runtime { name, .. } => {
            assert_eq!(name, expected, "source: {source}, error: {error}")
        }
        other => panic!("expected runtime error {expected}, got {other:?}"),
    }
}

// -------------------------------------------------------------------------
// Operators: delete/void/in/instanceof/bitwise/**
// -------------------------------------------------------------------------

#[test]
fn delete_and_void_operators() {
    assert_number(
        "let o = { a: 1, b: 2 }; delete o.a; o.a === undefined ? 1 : 0",
        1.0,
    );
    assert_number("let o = { a: 1 }; delete o.a; 'a' in o ? 1 : 0", 0.0);
    assert_number("let o = { a: 1 }; delete o.missing ? 1 : 0", 1.0);
    assert_number("delete missingGlobal ? 1 : 0", 0.0);
    assert_number(
        "let a = [1, 2]; delete a[0]; a[0] === undefined ? 1 : 0",
        1.0,
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1, configurable: false }); delete o.x ? 1 : 0",
        0.0,
    );
    assert_error_name(
        "'use strict'; let o = {}; Object.defineProperty(o, 'x', { value: 1, configurable: false }); delete o.x;",
        "TypeError",
    );
    assert_error_name("'use strict'; let x = 1; delete x;", "TypeError");
    assert_number("void 42 === undefined ? 1 : 0", 1.0);
    assert_text("typeof void 0", "undefined");
    assert_number("let n = 0; void (n = 5); n", 5.0);
}

#[test]
fn in_and_instanceof_operators() {
    assert_number("'a' in { a: 1 } ? 1 : 0", 1.0);
    assert_number("'b' in { a: 1 } ? 1 : 0", 0.0);
    assert_number("'toString' in {} ? 1 : 0", 1.0);
    assert_number("0 in [10] ? 1 : 0", 1.0);
    assert_number("1 in [10] ? 1 : 0", 0.0);
    assert_number("'length' in [] ? 1 : 0", 1.0);
    assert_error_name("'a' in 1;", "TypeError");
    assert_number("[] instanceof Array ? 1 : 0", 1.0);
    assert_number("[] instanceof Object ? 1 : 0", 1.0);
    assert_number("({}) instanceof Array ? 1 : 0", 0.0);
    assert_number("(function () {}) instanceof Function ? 1 : 0", 1.0);
    assert_number("new Error('x') instanceof Error ? 1 : 0", 1.0);
    assert_number("new Map() instanceof Map ? 1 : 0", 1.0);
    assert_number("let o = {}; o instanceof Error ? 1 : 0", 0.0);
    assert_error_name("({}) instanceof 1;", "TypeError");
    assert_number(
        "function F() {} function G() {} G.prototype = new F(); new G() instanceof F ? 1 : 0",
        1.0,
    );
    assert_number(
        "function F() {} let b = F.bind(null); new b() instanceof F ? 1 : 0",
        1.0,
    );
}

#[test]
fn bitwise_operators() {
    assert_number("5 & 3", 1.0);
    assert_number("5 | 2", 7.0);
    assert_number("5 ^ 3", 6.0);
    assert_number("~5", -6.0);
    assert_number("1 << 4", 16.0);
    assert_number("-16 >> 2", -4.0);
    assert_number("-1 >>> 0", 4_294_967_295.0);
    assert_number("8 >>> 1", 4.0);
    assert_number("1 << 32", 1.0);
    assert_number("2.9 | 0", 2.0);
    assert_number("NaN | 0", 0.0);
    assert_number("let x = 6; x &= 3; x", 2.0);
    assert_number("let x = 4; x |= 1; x", 5.0);
    assert_number("let x = 5; x ^= 1; x", 4.0);
    assert_number("let x = 1; x <<= 3; x", 8.0);
    assert_number("let x = -8; x >>= 1; x", -4.0);
    assert_number("let x = -1; x >>>= 0; x", 4_294_967_295.0);
    assert_number("let o = { v: 5 }; o.v &= 3; o.v", 1.0);
}

#[test]
fn exponentiation_operator() {
    assert_number("2 ** 10", 1024.0);
    assert_number("2 ** 3 ** 2", 512.0);
    assert_number("(-2) ** 2", 4.0);
    assert_number("2 ** -1", 0.5);
    assert_number("let x = 3; x **= 3; x", 27.0);
    assert_number("let o = { v: 2 }; o.v **= 4; o.v", 16.0);
    assert_number("(-3) ** 2", 9.0);
}

// -------------------------------------------------------------------------
// do...while, switch, labels
// -------------------------------------------------------------------------

#[test]
fn do_while_loops() {
    assert_number("let n = 0; do { n++; } while (n < 3); n", 3.0);
    assert_number("let n = 10; do { n++; } while (n < 3); n", 11.0);
    assert_number(
        "let n = 0; let i = 0; do { i++; if (i === 2) continue; n += i; } while (i < 4); n",
        8.0,
    );
    assert_number(
        "let n = 0; do { n++; if (n === 2) break; } while (true); n",
        2.0,
    );
}

#[test]
fn switch_statements() {
    assert_text(
        "function f(x) { switch (x) { case 1: return 'one'; case 2: return 'two'; default: return 'other'; } } f(1) + f(2) + f(3)",
        "onetwoother",
    );
    assert_text(
        "let out = ''; switch (2) { case 1: out += 'a'; case 2: out += 'b'; case 3: out += 'c'; break; case 4: out += 'd'; } out",
        "bc",
    );
    assert_text(
        "let out = ''; switch ('x') { default: out += 'd'; break; case 'x': out += 'x'; } out",
        "x",
    );
    assert_text(
        "let out = ''; switch (9) { default: out += 'd'; case 1: out += '1'; break; case 2: out += '2'; } out",
        "d1",
    );
    assert_number(
        "let calls = 0; function d() { calls++; return 2; } switch (d()) { case 1: break; case 2: break; } calls",
        1.0,
    );
    assert_text(
        "function f(x) { switch (x) { case '1': return 'string'; case 1: return 'number'; } return 'none'; } f(1)",
        "number",
    );
    assert_number(
        "let out = 0; switch (2) { case 1: let a = 10; out = a; break; case 2: out = 20; break; } out",
        20.0,
    );
    assert_number(
        "let out = 0; for (let i = 0; i < 3; i++) { switch (i) { case 1: continue; default: out += i; } } out",
        2.0,
    );
}

#[test]
fn labeled_break_and_continue() {
    assert_text(
        "let out = ''; outer: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (i === 1 && j === 1) continue outer; if (i === 2) break outer; out += '' + i + j; } } out",
        "00010210",
    );
    assert_number(
        "let count = 0; outer: for (let i = 0; i < 3; i++) { inner: for (let j = 0; j < 3; j++) { if (j === 1) break inner; count++; } } count",
        3.0,
    );
    assert_number("let n = 0; block: { n = 1; break block; n = 2; } n", 1.0);
    assert_number(
        "let n = 0; a: b: for (let i = 0; i < 3; i++) { if (i === 1) break a; n++; } n",
        1.0,
    );
    assert_number(
        "let n = 0; outer: while (n < 1) { n++; while (true) { continue outer; } } n",
        1.0,
    );
    // `continue` cannot target a non-loop label; the parser rejects it.
    let error = runtime_error("block: { continue block; }");
    assert!(
        matches!(error, JsError::Syntax { .. }),
        "unexpected: {error}"
    );
}

// -------------------------------------------------------------------------
// try / catch / finally
// -------------------------------------------------------------------------

#[test]
fn try_finally_semantics() {
    assert_text(
        "let out = ''; try { out += 't'; } finally { out += 'f'; } out",
        "tf",
    );
    assert_text(
        "let out = ''; try { out += 't'; throw 'x'; } catch (e) { out += 'c' + e; } finally { out += 'f'; } out",
        "tcxf",
    );
    assert_text(
        "let out = ''; function f() { try { return 'try'; } finally { out += 'f'; } } let r = f(); r + out",
        "tryf",
    );
    assert_text(
        "function f() { try { return 'try'; } finally { return 'finally'; } } f()",
        "finally",
    );
    assert_text(
        "let out = ''; try { try { throw 'inner'; } finally { out += 'f1'; } } catch (e) { out += 'c' + e; } out",
        "f1cinner",
    );
    let error =
        runtime_error("let out = ''; try { throw 'a'; } finally { out += 'f'; throw 'b'; }");
    match error {
        JsError::Runtime { name, message, .. } => {
            assert_eq!(name, "");
            assert_eq!(message, "b");
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_error_name("try { throw new Error('x'); } finally {}", "Error");
    assert_text(
        "let out = ''; for (let i = 0; i < 3; i++) { try { if (i === 1) continue; out += i; } finally { out += 'f'; } } out",
        "0ff2f",
    );
    assert_text(
        "let out = ''; for (let i = 0; i < 3; i++) { try { if (i === 2) break; out += i; } finally { out += 'f'; } } out",
        "0f1ff",
    );
    assert_text(
        "let out = ''; outer: for (let i = 0; i < 2; i++) { try { for (let j = 0; j < 2; j++) { try { if (i === 1) break outer; out += '' + i + j; } finally { out += 'i'; } } } finally { out += 'o'; } } out",
        "00i01ioio",
    );
    assert_text(
        "let out = ''; try { out += 'a'; } finally { out += 'b'; } out",
        "ab",
    );
    assert_error_name(
        "let out = ''; try { try { throw 'x'; } finally { out += 'f'; } } catch (e) { out += e; } out === 'fx' ? null : null; throw new Error(out);",
        "Error",
    );
}

// -------------------------------------------------------------------------
// Per-iteration let bindings
// -------------------------------------------------------------------------

#[test]
fn per_iteration_let_bindings() {
    assert_text(
        "let fns = []; for (let i = 0; i < 3; i++) { fns.push(function () { return i; }); } fns.map(function (f) { return f(); }).join(',')",
        "0,1,2",
    );
    assert_text(
        "let fns = []; for (let i = 0; i < 3; i++) { let x = i * 10; fns.push(function () { return x + i; }); } fns.map(function (f) { return f(); }).join(',')",
        "0,11,22",
    );
    assert_text(
        "let fns = []; for (let x of [10, 20, 30]) { fns.push(function () { return x; }); } fns.map(function (f) { return f(); }).join(',')",
        "10,20,30",
    );
    assert_text(
        "let fns = []; for (const x of [1, 2]) { fns.push(function () { return x; }); } fns.map(function (f) { return f(); }).join(',')",
        "1,2",
    );
    // Closures in a while-loop block also get a fresh environment per block entry.
    assert_text(
        "let fns = []; let i = 0; while (i < 3) { let x = i; fns.push(function () { return x; }); i++; } fns.map(function (f) { return f(); }).join(',')",
        "0,1,2",
    );
}

// -------------------------------------------------------------------------
// Template literals
// -------------------------------------------------------------------------

#[test]
fn template_literals() {
    assert_text("`hello`", "hello");
    assert_text("let x = 2; `value=${x * 3}`", "value=6");
    assert_text("`a${1}b${2}c`", "a1b2c");
    assert_text("`${'nested'}`", "nested");
    assert_text("`line1\nline2`", "line1\nline2");
    assert_text("`tab\\tend`", "tab\tend");
    assert_text("`backtick \\` and dollar \\$`", "backtick ` and dollar $");
    assert_text(
        "let o = { toString: function () { return 'OBJ'; } }; `x${o}`",
        "xOBJ",
    );
    assert_text("let a = [1, 2]; `[${a}]`", "[1,2]");
    assert_text("`outer ${`inner ${1 + 1}`} end`", "outer inner 2 end");
    assert_text(
        "let name = 'world'; `hi ${name.toUpperCase()}!`",
        "hi WORLD!",
    );
    assert_error_name("`${Symbol('x')}`", "TypeError");
}

// -------------------------------------------------------------------------
// Destructuring, defaults, rest, spread
// -------------------------------------------------------------------------

#[test]
fn array_destructuring() {
    assert_number("let [a, b] = [1, 2]; a * 10 + b", 12.0);
    assert_number("let [a, , c] = [1, 2, 3]; a * 10 + c", 13.0);
    assert_number("let [a = 5, b = 6] = [1]; a * 10 + b", 16.0);
    assert_text(
        "let [a, ...rest] = [1, 2, 3, 4]; a + ':' + rest.join(',')",
        "1:2,3,4",
    );
    assert_number("let [[a, b], [c]] = [[1, 2], [3]]; a + b + c", 6.0);
    assert_number("let [a, [b, c = 9]] = [1, [2]]; a + b + c", 12.0);
    assert_text("let [a, b] = 'hi'; a + b", "hi");
    assert_text("let [a] = new Set([7, 8]); '' + a", "7");
    assert_number("let a, b; [a, b] = [3, 4]; a * 10 + b", 34.0);
    assert_number("let a = 1, b = 2; [a, b] = [b, a]; a * 10 + b", 21.0);
    assert_number(
        "let a, b; [a = 5, b = 6] = [undefined, 2]; a * 10 + b",
        52.0,
    );
    assert_number("let o = {}; [o.x, o.y] = [7, 8]; o.x + o.y", 15.0);
    assert_error_name("let [a] = 1;", "TypeError");
}

#[test]
fn object_destructuring() {
    assert_number("let { a, b } = { a: 1, b: 2 }; a * 10 + b", 12.0);
    assert_number("let { a: x, b: y } = { a: 3, b: 4 }; x * 10 + y", 34.0);
    assert_number("let { a = 5, b = 6 } = { a: 1 }; a * 10 + b", 16.0);
    assert_number("let { a: { b } } = { a: { b: 9 } }; b", 9.0);
    assert_number("let key = 'x'; let { [key]: v } = { x: 8 }; v", 8.0);
    assert_number("let a, b; ({ a, b } = { a: 1, b: 2 }); a * 10 + b", 12.0);
    assert_number(
        "let o = {}; ({ a: o.x, b: o['y'] } = { a: 4, b: 5 }); o.x * 10 + o.y",
        45.0,
    );
    assert_number(
        "let a, b; ({ a = 7, b = 8 } = { a: undefined }); a * 10 + b",
        78.0,
    );
    assert_number("let { length } = [1, 2, 3]; length", 3.0);
    assert_number(
        "let { toString } = {}; typeof toString === 'function' ? 1 : 0",
        1.0,
    );
    assert_number("let [a, { b }] = [1, { b: 2 }]; a * 10 + b", 12.0);
}

#[test]
fn destructuring_in_parameters() {
    assert_number(
        "function f({ a, b = 5 }) { return a + b; } f({ a: 1 })",
        6.0,
    );
    assert_number("function f([a, b]) { return a * b; } f([3, 4])", 12.0);
    assert_number(
        "function f({ a: { b } }, [c]) { return b + c; } f({ a: { b: 2 } }, [3])",
        5.0,
    );
    assert_number("function f(x = 10, y = x * 2) { return x + y; } f()", 30.0);
    assert_number(
        "function f(x = 10, y = x * 2) { return x + y; } f(1, 2)",
        3.0,
    );
    assert_text(
        "function f(a, ...rest) { return a + ':' + rest.join(','); } f(1, 2, 3)",
        "1:2,3",
    );
    assert_number("function f(a, b = 2) { return a + b; } f.length", 1.0);
    assert_number("function f(...args) { return args.length; } f.length", 0.0);
    assert_number("let f = ({ x = 4 } = {}) => x; f()", 4.0);
    assert_text("let f = ([a, b = 2]) => a + b; '' + f([1])", "3");
    assert_number("function f(a = 1) { return arguments.length; } f()", 0.0);
    assert_number("function f(a = 1) { return a; } f(undefined)", 1.0);
}

#[test]
fn spread_in_arrays_calls_and_new() {
    assert_text("let a = [2, 3]; [1, ...a, 4].join(',')", "1,2,3,4");
    assert_text("[...'abc'].join('-')", "a-b-c");
    assert_text("[...new Set([1, 2, 2, 3])].join(',')", "1,2,3");
    assert_text("[0, ...[1, 2], ...[3]].join(',')", "0,1,2,3");
    assert_number("Math.max(...[1, 5, 3])", 5.0);
    assert_number("Math.min(0, ...[4, 2, 8])", 0.0);
    assert_number(
        "function f(a, b, c) { return a + b + c; } f(...[1, 2, 3])",
        6.0,
    );
    assert_number(
        "function f(a, b, c) { return a * 100 + b * 10 + c; } f(1, ...[2, 3])",
        123.0,
    );
    assert_number(
        "let o = { base: 10, f: function (a, b) { return this.base + a + b; } }; o.f(...[1, 2])",
        13.0,
    );
    assert_number(
        "function F(a, b) { this.sum = a + b; } let f = new F(...[3, 4]); f.sum",
        7.0,
    );
    assert_number(
        "let d = new Date(...[2020, 0, 15]); d.getUTCFullYear() + d.getUTCMonth() + d.getUTCDate()",
        2035.0,
    );
    assert_text(
        "function f() { return [...arguments].join(','); } f(1, 2, 3)",
        "1,2,3",
    );
    // Custom iterable works with spread and for-of.
    assert_text(
        "let iterable = { [Symbol.iterator]: function () { let i = 0; return { next: function () { return i < 3 ? { value: i++, done: false } : { value: undefined, done: true }; } }; } }; [...iterable].join(',')",
        "0,1,2",
    );
    assert_error_name("[...123];", "TypeError");
    assert_error_name("let a = 1; function f() {} f(...a);", "TypeError");
}

// -------------------------------------------------------------------------
// Classes
// -------------------------------------------------------------------------

#[test]
fn class_basics() {
    assert_number(
        "class Point { constructor(x, y) { this.x = x; this.y = y; } sum() { return this.x + this.y; } } let p = new Point(3, 4); p.sum()",
        7.0,
    );
    assert_number(
        "class Counter { constructor() { this.n = 0; } inc() { this.n++; return this; } } let c = new Counter(); c.inc().inc(); c.n",
        2.0,
    );
    assert_number(
        "class MathUtil { static square(x) { return x * x; } } MathUtil.square(6)",
        36.0,
    );
    assert_number(
        "let C = class { constructor(v) { this.v = v; } get() { return this.v; } }; new C(9).get()",
        9.0,
    );
    assert_number(
        "let C = class Named { static self() { return Named; } }; C.self() === C ? 1 : 0",
        1.0,
    );
    assert_number("class A { m() { return 1; } } let a = new A(); a.m()", 1.0);
    assert_error_name("class A {} A();", "TypeError");
    assert_error_name("class A {} new A().missing();", "TypeError");
    assert_number("class A {}; A = 1; A", 1.0);
}

#[test]
fn class_inheritance_and_super() {
    assert_number(
        "class Animal { constructor(name) { this.name = name; } speak() { return this.name + ' makes a noise'; } } class Dog extends Animal { constructor(name) { super(name); this.kind = 'dog'; } speak() { return super.speak() + ' (woof)'; } } new Dog('Rex').speak() === 'Rex makes a noise (woof)' ? 1 : 0",
        1.0,
    );
    assert_number(
        "class A { constructor() { this.a = 1; } } class B extends A { constructor() { super(); this.b = 2; } } let b = new B(); b.a * 10 + b.b",
        12.0,
    );
    assert_number(
        "class A { constructor(x) { this.x = x; } } class B extends A {} new B(7).x",
        7.0,
    );
    assert_number(
        "class A { m() { return 1; } } class B extends A { m() { return super.m() + 1; } } new B().m()",
        2.0,
    );
    assert_number(
        "class A { static s() { return 'A'; } } class B extends A { static s() { return super.s() + 'B'; } } B.s() === 'AB' ? 1 : 0",
        1.0,
    );
    assert_number(
        "class A { static s() { return 'A'; } } class B extends A {} B.s() === 'A' ? 1 : 0",
        1.0,
    );
    assert_number(
        "class A {} class B extends A {} class C extends B {} new C() instanceof A && new C() instanceof B && new C() instanceof C ? 1 : 0",
        1.0,
    );
    assert_number(
        "class A { constructor() { this.a = 1; } } class B extends A { constructor() { super(); this.b = 2; } } let b = new B(); b.constructor === B ? 1 : 0",
        1.0,
    );
    assert_number(
        "class Base { constructor() { this.v = 1; } get value() { return this.v * 10; } set value(x) { this.v = x; } } class Derived extends Base { get value() { return super.value + 5; } set value(x) { super.value = x; } } let d = new Derived(); d.value = 3; d.value",
        35.0,
    );
    assert_number(
        "class A { m() { return this.x; } } class B extends A { constructor() { super(); this.x = 42; } } new B().m()",
        42.0,
    );
    assert_number(
        "class A { static make() { return new this(); } } class B extends A { constructor() { super(); this.kind = 'b'; } } B.make().kind === 'b' ? 1 : 0",
        1.0,
    );
    assert_number(
        "class A { constructor(x) { this.x = x; } } class B extends A { constructor(x) { super(x + 1); } } new B(4).x",
        5.0,
    );
}

#[test]
fn class_accessors_and_enumerability() {
    assert_number(
        "class C { constructor() { this._v = 0; } get v() { return this._v; } set v(x) { this._v = x * 2; } } let c = new C(); c.v = 5; c.v",
        10.0,
    );
    assert_number(
        "class C { m() { return 1; } } Object.keys(C.prototype).length",
        0.0,
    );
    assert_number(
        "class C { m() { return 1; } } Object.getOwnPropertyNames(C.prototype).indexOf('m') >= 0 ? 1 : 0",
        1.0,
    );
    assert_number(
        "let o = { get x() { return 5; }, set x(v) { this._x = v; } }; o.x + (o.x = 3, o._x)",
        8.0,
    );
}

// -------------------------------------------------------------------------
// Property descriptors and Object APIs
// -------------------------------------------------------------------------

#[test]
fn property_descriptors() {
    assert_text(
        "let o = {}; Object.defineProperty(o, 'x', { value: 42, writable: false, enumerable: false, configurable: false }); let d = Object.getOwnPropertyDescriptor(o, 'x'); d.value + ':' + d.writable + ':' + d.enumerable + ':' + d.configurable",
        "42:false:false:false",
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1 }); Object.keys(o).length",
        0.0,
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1, enumerable: true }); Object.keys(o).join(',') === 'x' ? 1 : 0",
        1.0,
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1 }); o.x = 2; o.x",
        1.0,
    );
    assert_error_name(
        "'use strict'; let o = {}; Object.defineProperty(o, 'x', { value: 1 }); o.x = 2;",
        "TypeError",
    );
    assert_error_name(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1, configurable: false }); Object.defineProperty(o, 'x', { value: 2 });",
        "TypeError",
    );
    assert_error_name(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1, writable: false, configurable: false }); Object.defineProperty(o, 'x', { value: 2 });",
        "TypeError",
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1, configurable: true }); Object.defineProperty(o, 'x', { value: 2, writable: true }); o.x = 3; o.x",
        3.0,
    );
    assert_text(
        "let o = {}; let v = 0; Object.defineProperty(o, 'x', { get: function () { return v; }, set: function (n) { v = n * 2; }, enumerable: true, configurable: true }); o.x = 4; let d = Object.getOwnPropertyDescriptor(o, 'x'); typeof d.get + ':' + o.x",
        "function:8",
    );
    assert_number(
        "let o = {}; let v = 0; Object.defineProperty(o, 'x', { get: function () { return v; }, set: function (n) { v = n; }, enumerable: true }); o.x = 9; o.x",
        9.0,
    );
    assert_error_name(
        "'use strict'; let o = {}; Object.defineProperty(o, 'x', { get: function () { return 1; } }); o.x = 2;",
        "TypeError",
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { get: function () { return 7; } }); o.x = 2; o.x",
        7.0,
    );
    assert_error_name("Object.defineProperty({}, 'x', { get: 1 });", "TypeError");
    assert_error_name(
        "Object.defineProperty({}, 'x', { value: 1, get: function () {} });",
        "TypeError",
    );
    assert_number(
        "let o = Object.create({ inherited: 1 }); Object.getPrototypeOf(o).inherited",
        1.0,
    );
    assert_number(
        "let o = Object.create(null, { x: { value: 5, enumerable: true } }); Object.keys(o).join(',') === 'x' && o.x === 5 ? 1 : 0",
        1.0,
    );
}

#[test]
fn object_static_helpers() {
    assert_text(
        "Object.assign({}, { a: 1 }, { b: 2 }).a + ':' + Object.assign({}, { a: 1 }, { b: 2 }).b",
        "1:2",
    );
    assert_number(
        "let target = { a: 1 }; Object.assign(target, { a: 2, b: 3 }) === target && target.a === 2 && target.b === 3 ? 1 : 0",
        1.0,
    );
    assert_text(
        "Object.entries({ a: 1, b: 2 }).map(function (e) { return e[0] + '=' + e[1]; }).join(',')",
        "a=1,b=2",
    );
    assert_text(
        "let o = Object.fromEntries([['a', 1], ['b', 2]]); o.a + ':' + o.b",
        "1:2",
    );
    assert_text(
        "let o = Object.fromEntries(new Map([['x', 9]])); '' + o.x",
        "9",
    );
    assert_text("Object.getOwnPropertyNames({ a: 1 }).join(',')", "a");
    assert_number(
        "let o = { a: 1 }; Object.defineProperty(o, 'hidden', { value: 2, enumerable: false }); Object.getOwnPropertyNames(o).sort().join(',') === 'a,hidden' ? 1 : 0",
        1.0,
    );
    assert_number(
        "let o = {}; let s = Symbol('k'); o[s] = 1; o.a = 2; Object.keys(o).join(',') === 'a' && Object.getOwnPropertySymbols(o).length === 1 && o[s] === 1 ? 1 : 0",
        1.0,
    );
    assert_number(
        "let o = { a: 1 }; Object.setPrototypeOf(o, { b: 2 }); o.b",
        2.0,
    );
    assert_number(
        "let p = { a: 1 }; let o = Object.assign(Object.create(p), { b: 2 }); o.a + o.b",
        3.0,
    );
    // Getters are invoked by Object.assign.
    assert_number(
        "let src = { get x() { return 11; } }; Object.assign({}, src).x",
        11.0,
    );
    // Prototype setters run on assignment.
    assert_number(
        "let proto = { set x(v) { this.stored = v * 3; } }; let o = Object.create(proto); o.x = 4; o.stored",
        12.0,
    );
    assert_number(
        "let proto = { set x(v) { this.stored = v * 3; } }; let o = Object.create(proto); o.x = 4; Object.keys(o).length",
        1.0,
    );
}

// -------------------------------------------------------------------------
// for...of, Map, Set, Symbol, Array.from, bind
// -------------------------------------------------------------------------

#[test]
fn for_of_iteration() {
    assert_number(
        "let sum = 0; for (let x of [1, 2, 3, 4]) sum += x; sum",
        10.0,
    );
    assert_text(
        "let out = ''; for (let ch of 'abc') out += ch + '-'; out",
        "a-b-c-",
    );
    assert_text(
        "let out = ''; for (const [k, v] of new Map([['a', 1], ['b', 2]])) out += k + v; out",
        "a1b2",
    );
    assert_number(
        "let sum = 0; for (const v of new Set([1, 2, 2, 3])) sum += v; sum",
        6.0,
    );
    assert_text(
        "let out = ''; for (let x of [1, 2, 3]) { if (x === 2) continue; if (x === 3) break; out += x; } out",
        "1",
    );
    assert_number("let a; for (a of [7, 8]) {} a", 8.0);
    assert_text(
        "let out = ''; for (let [a, b] of [[1, 2], [3, 4]]) out += a + b; out",
        "37",
    );
    assert_number(
        "let it = [10, 20][Symbol.iterator](); it.next().value + it.next().value",
        30.0,
    );
    assert_number(
        "let it = [10][Symbol.iterator](); let first = it.next(); let second = it.next(); first.done === false && second.done === true && second.value === undefined ? 1 : 0",
        1.0,
    );
    assert_error_name("for (let x of 5) {}", "TypeError");
}

#[test]
fn map_and_set() {
    assert_number("let m = new Map(); m.set('a', 1).set('b', 2); m.size", 2.0);
    assert_number("let m = new Map([['a', 1]]); m.get('a') + m.size", 2.0);
    assert_number(
        "let m = new Map(); m.set('a', 1); m.has('a') && !m.has('b') ? 1 : 0",
        1.0,
    );
    assert_number(
        "let m = new Map(); m.set('a', 1); m.delete('a') && !m.has('a') && m.size === 0 ? 1 : 0",
        1.0,
    );
    assert_number("let m = new Map(); m.set('a', 1); m.clear(); m.size", 0.0);
    assert_number("let m = new Map(); let k = {}; m.set(k, 5); m.get(k)", 5.0);
    assert_number("let m = new Map(); m.set(NaN, 7); m.get(NaN)", 7.0);
    assert_number(
        "let m = new Map(); m.set('a', 1); m.set('a', 2); m.size * 10 + m.get('a')",
        12.0,
    );
    assert_text(
        "let m = new Map([['a', 1], ['b', 2]]); [...m.keys()].join(',') + '|' + [...m.values()].join(',')",
        "a,b|1,2",
    );
    assert_text(
        "let m = new Map([['a', 1], ['b', 2]]); [...m].map(function (e) { return e[0] + e[1]; }).join('')",
        "a1b2",
    );
    assert_text(
        "let m = new Map([['a', 1], ['b', 2]]); let out = ''; m.forEach(function (v, k, map) { out += k + v + (map === m ? '!' : '?'); }); out",
        "a1!b2!",
    );
    assert_text(
        "let s = new Set([1, 2, 2, 3]); s.add(1).add(4); [...s].join(',')",
        "1,2,3,4",
    );
    assert_number(
        "let s = new Set([1, 2]); s.has(2) && !s.has(3) && s.delete(2) && s.size === 1 ? 1 : 0",
        1.0,
    );
    assert_text(
        "let s = new Set(['a', 'b']); [...s.entries()].map(function (e) { return e[0] + e[1]; }).join(',')",
        "aa,bb",
    );
    assert_text(
        "let s = new Set([1, 2]); let out = ''; s.forEach(function (v, k, set) { out += v + ':' + k + (set === s ? ';' : '?'); }); out",
        "1:1;2:2;",
    );
    assert_number("new Set('aabbcc').size", 3.0);
    assert_number("let s = new Set(); s.add(NaN); s.has(NaN) ? 1 : 0", 1.0);
    assert_number("let s = new Set([1]); s.clear(); s.size", 0.0);
}

#[test]
fn symbols_and_well_known_symbols() {
    assert_text("typeof Symbol('x')", "symbol");
    assert_number("Symbol('a') === Symbol('a') ? 1 : 0", 0.0);
    assert_number("let s = Symbol('a'); s === s ? 1 : 0", 1.0);
    assert_text("String(Symbol('hello'))", "Symbol(hello)");
    assert_text("Symbol('hello').toString()", "Symbol(hello)");
    assert_error_name("let s = Symbol('x'); '' + s;", "TypeError");
    assert_error_name("new Symbol('x');", "TypeError");
    assert_number("let o = {}; let s = Symbol('k'); o[s] = 42; o[s]", 42.0);
    assert_number(
        "let o = { [Symbol.toStringTag]: 'Custom' }; Object.prototype.toString.call(o) === '[object Custom]' ? 1 : 0",
        1.0,
    );
    assert_number("Symbol.iterator === Symbol.iterator ? 1 : 0", 1.0);
    assert_text(
        "let o = { [Symbol.iterator]: function () { let i = 0; return { next: function () { return i < 2 ? { value: i++, done: false } : { value: undefined, done: true }; } }; } }; let out = ''; for (let x of o) out += x; out",
        "01",
    );
}

#[test]
fn bind_and_array_from() {
    assert_number(
        "function add(a, b) { return this.x + a + b; } let bound = add.bind({ x: 10 }, 1); bound(2)",
        13.0,
    );
    assert_number(
        "function add(a, b) { return this.x + a + b; } let bound = add.bind({ x: 10 }, 1); add.bind({ x: 100 }, 1)(2)",
        103.0,
    );
    assert_text("function f(a, b) {} f.bind(null).name", "bound f");
    assert_number("function f(a, b) {} f.bind(null, 1).length", 1.0);
    assert_number(
        "function F(a, b) { this.sum = a + b; } let B = F.bind(null, 3); let x = new B(4); x.sum",
        7.0,
    );
    assert_number(
        "function F() { this.x = 1; } let B = F.bind({ x: 99 }); let x = new B(); x.x",
        1.0,
    );
    assert_number(
        "function F() {} let b = F.bind(null); new b() instanceof F ? 1 : 0",
        1.0,
    );
    assert_number(
        "let obj = { x: 5, get: function () { return this.x; } }; let bound = obj.get.bind(obj); bound()",
        5.0,
    );
    assert_number(
        "let bound = (function (a, b) { return a + b; }).bind(null, 1, 2); bound()",
        3.0,
    );
    assert_text("Array.from([1, 2, 3]).join(',')", "1,2,3");
    assert_text("Array.from('abc').join('-')", "a-b-c");
    assert_text("Array.from(new Set([1, 2])).join(',')", "1,2");
    assert_text(
        "Array.from({ length: 3, 0: 'a', 1: 'b', 2: 'c' }).join(',')",
        "a,b,c",
    );
    assert_text(
        "Array.from([1, 2, 3], function (x, i) { return x * 10 + i; }).join(',')",
        "10,21,32",
    );
    assert_text("Array.of(1, 2, 3).join(',')", "1,2,3");
    assert_number("Array.from(new Map([['a', 1]])).length", 1.0);
}

// -------------------------------------------------------------------------
// Strict mode
// -------------------------------------------------------------------------

#[test]
fn strict_mode_core_semantics() {
    assert_error_name("'use strict'; undeclared = 1;", "ReferenceError");
    assert_number("'use strict'; let x = 1; x = 2; x", 2.0);
    assert_number(
        "'use strict'; function f() { return this === undefined; } f() ? 1 : 0",
        1.0,
    );
    assert_number(
        "function f() { return this === globalThis; } f() ? 1 : 0",
        1.0,
    );
    assert_number(
        "'use strict'; function f() { return this; } f.call(7) === 7 ? 1 : 0",
        1.0,
    );
    assert_number(
        "function f() { return this === globalThis; } f.call(null) ? 1 : 0",
        1.0,
    );
    assert_number(
        "'use strict'; function f() { return this === null; } f.call(null) ? 1 : 0",
        1.0,
    );
    assert_number(
        "'use strict'; function outer() { function inner() { return this === undefined; } return inner(); } outer() ? 1 : 0",
        1.0,
    );
    assert_number(
        "function f() { 'use strict'; return this === undefined; } f() ? 1 : 0",
        1.0,
    );
    assert_error_name(
        "function f() { 'use strict'; x = 1; } f();",
        "ReferenceError",
    );
    assert_error_name(
        "'use strict'; let o = {}; Object.defineProperty(o, 'x', { value: 1, writable: false }); o.x = 2;",
        "TypeError",
    );
    assert_number(
        "let o = {}; Object.defineProperty(o, 'x', { value: 1, writable: false }); o.x = 2; o.x",
        1.0,
    );
    assert_error_name(
        "'use strict'; let o = {}; Object.defineProperty(o, 'x', { get: function () { return 1; } }); o.x = 2;",
        "TypeError",
    );
    assert_error_name("'use strict'; let s = 'abc'; s.x = 1;", "TypeError");
    assert_number("let s = 'abc'; s.x = 1; s.length", 3.0);
    assert_error_name("'use strict'; delete Object.prototype;", "TypeError");
    assert_number("'use strict'; const x = 1; x", 1.0);
    assert_error_name("'use strict'; const x = 1; x = 2;", "TypeError");
    // Strictness is lexical and does not leak out of a strict function.
    assert_number(
        "function strictFn() { 'use strict'; return this === undefined; } function sloppyFn() { return this === globalThis; } (strictFn() && sloppyFn()) ? 1 : 0",
        1.0,
    );
}
