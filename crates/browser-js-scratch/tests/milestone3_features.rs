#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_js_scratch::{JsError, Runtime, Value};

fn eval(source: &str) -> Result<Value, JsError> {
    let mut runtime = Runtime::new();
    runtime.eval(source, "test.js")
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

fn assert_text(source: &str, expected: &str) {
    assert_eq!(text(source), expected, "source: {source}");
}

fn assert_number(source: &str, expected: f64) {
    let value = eval(source).unwrap_or_else(|error| panic!("{source} failed: {error}"));
    let actual = value
        .as_number()
        .unwrap_or_else(|| panic!("{source} did not evaluate to a number: {value:?}"));
    assert!(
        actual == expected || (actual - expected).abs() < 1e-9,
        "{source}: expected {expected}, got {actual}"
    );
}

fn run_microtasks(source: &str) -> String {
    let mut runtime = Runtime::new();
    runtime
        .eval(source, "async.js")
        .unwrap_or_else(|error| panic!("{source} failed: {error}"));
    runtime
        .drain_microtasks()
        .unwrap_or_else(|error| panic!("{source} microtasks failed: {error}"));
    let log = runtime
        .eval("log.join(',')", "async.js")
        .unwrap_or_else(|error| panic!("{source} log failed: {error}"));
    runtime
        .to_string(&log)
        .unwrap_or_else(|error| panic!("{source} log stringify failed: {error}"))
}

fn error_name(source: &str) -> String {
    let mut runtime = Runtime::new();
    match runtime.eval(source, "test.js") {
        Ok(value) => panic!("expected an error, got {value:?}"),
        Err(JsError::Runtime { name, .. }) => name,
        Err(other) => panic!("expected a runtime error, got {other:?}"),
    }
}

#[test]
fn generators_yield_values_and_return_result() {
    assert_text(
        "function* range(n) { for (let i = 0; i < n; i++) yield i; return 'done'; } \
         let it = range(3); \
         let out = []; \
         let step; \
         do { step = it.next(); out.push(step.value + ':' + step.done); } while (!step.done); \
         out.join('|');",
        "0:false|1:false|2:false|done:true",
    );
}

#[test]
fn generator_next_argument_and_throw_are_delivered_at_yield() {
    assert_text(
        "function* echo() { \
           let a = yield 'first'; \
           try { let b = yield a + 1; return b * 2; } \
           catch (e) { return 'caught:' + e; } \
         } \
         let it = echo(); \
         let r1 = it.next(); \
         let r2 = it.next(10); \
         let r3 = it.throw('boom'); \
         [r1.value, r2.value, r3.value, r3.done].join('|');",
        "first|11|caught:boom|true",
    );
}

#[test]
fn generator_throw_can_be_caught_inside_generator() {
    assert_text(
        "function* g() { try { yield 1; } catch (e) { yield 'c:' + e; } yield 3; } \
         let it = g(); \
         let out = []; \
         out.push(it.next().value); \
         out.push(it.throw('x').value); \
         out.push(it.next().value); \
         out.join(',');",
        "1,c:x,3",
    );
}

#[test]
fn generator_return_completes_and_rejects_construction() {
    assert_text(
        "function* g() { yield 1; yield 2; } \
         let it = g(); \
         it.next(); \
         let r = it.return(9); \
         let after = it.next(); \
         [r.value, r.done, after.done, typeof after.value].join(',');",
        "9,true,true,undefined",
    );
    assert_eq!(error_name("function* g() {} new g();"), "TypeError");
}

#[test]
fn async_function_await_orders_microtasks() {
    let result = run_microtasks(
        "let log = []; \
         async function f() { \
           log.push('a'); \
           let value = await Promise.resolve(3); \
           log.push('b' + value); \
           return value * 2; \
         } \
         let promise = f(); \
         log.push('c'); \
         promise.then(value => log.push('d' + value));",
    );
    assert_eq!(result, "a,c,b3,d6");
}

#[test]
fn async_await_rejection_is_catchable_and_async_throw_rejects() {
    let result = run_microtasks(
        "let log = []; \
         async function caught() { \
           try { await Promise.reject('boom'); } \
           catch (e) { return 'caught:' + e; } \
         } \
         async function fails() { throw new Error('bad'); } \
         caught().then(value => log.push(value)); \
         fails().catch(error => log.push('rejected:' + error.message));",
    );
    assert_eq!(result, "rejected:bad,caught:boom");
}

#[test]
fn async_await_non_promise_and_multiple_awaits() {
    let result = run_microtasks(
        "let log = []; \
         async function f() { \
           let a = await 5; \
           let b = await Promise.resolve(a + 1); \
           return b * 2; \
         } \
         f().then(value => log.push(String(value)));",
    );
    assert_eq!(result, "12");
}

#[test]
fn nullish_coalescing_and_optional_chaining_short_circuit() {
    assert_text(
        "let calls = 0; \
         function probe() { calls++; return null; } \
         let obj = { x: 1, f() { return this.x; }, missing: null }; \
         let values = [ \
           null ?? 5, \
           undefined ?? 5, \
           0 ?? 5, \
           false ?? 5, \
           7 ?? 9, \
           obj?.f(), \
           obj.f?.(), \
           obj?.missing?.(), \
           obj?.['x'], \
           null?.a.b.c, \
           obj?.x ?? 42, \
           probe() ?? 3, \
         ]; \
         values.join(',') + '|' + calls;",
        "5,5,0,false,7,1,1,,1,,1,3|1",
    );
}

#[test]
fn object_spread_and_rest_copy_own_enumerable_properties() {
    assert_text(
        "let base = { a: 1, b: 2 }; \
         let derived = { ...base, b: 20, c: 3 }; \
         let { a, ...rest } = derived; \
         let order = Object.keys(rest).join(','); \
         [a, rest.b, rest.c, order, 'a' in rest].join('|');",
        "1|20|3|b,c|false",
    );
    assert_text(
        "let proto = { inherited: 1 }; \
         let source = Object.create(proto); \
         source.own = 2; \
         let copy = { ...source }; \
         [copy.own, 'inherited' in copy].join(',');",
        "2,false",
    );
}

#[test]
fn for_in_walks_own_and_prototype_enumerable_keys() {
    assert_text(
        "let proto = { p: 1 }; \
         let obj = Object.create(proto); \
         obj.a = 2; \
         obj.b = 3; \
         let keys = []; \
         for (let key in obj) keys.push(key); \
         let arrayKeys = []; \
         for (let index in [10, 20]) arrayKeys.push(index); \
         keys.join(',') + '|' + arrayKeys.join(',');",
        "a,b,p|0,1",
    );
}

#[test]
fn class_fields_static_fields_and_async_methods() {
    assert_number(
        "class Base { \
           x = 1; \
           static tag = 'base'; \
           constructor(v) { this.v = v; } \
           total() { return this.x + this.v; } \
         } \
         class Child extends Base { \
           x = 10; \
           static tag = 'child'; \
           async compute() { return await Promise.resolve(this.total()); } \
         } \
         let child = new Child(5); \
         child.total() + (Child.tag === 'child' ? 1 : 0);",
        16.0,
    );
    let result = run_microtasks(
        "let log = []; \
         class Base { x = 2; } \
         class Child extends Base { x = 10; async compute() { return this.x; } } \
         new Child().compute().then(value => log.push(String(value)));",
    );
    assert_eq!(result, "10");
}

#[test]
fn tagged_templates_and_default_parameters() {
    assert_text(
        "function tag(strings, ...values) { \
           return strings.raw.join('|') + '::' + values.join(','); \
         } \
         function greet(name = 'world') { return 'hi ' + name; } \
         let raw = tag`a\\nb${1}c${2}`; \
         raw + '|' + greet() + '|' + greet('js');",
        "a\\nb|c|::1,2|hi world|hi js",
    );
}

#[test]
fn suspended_generator_snapshot_survives_gc() {
    let mut runtime = Runtime::new();
    let first = runtime
        .eval(
            "function* g() { let o = { v: 7 }; yield o.v; return o.v; } \
             var it = g(); \
             it.next().value;",
            "gc.js",
        )
        .unwrap_or_else(|error| panic!("first next failed: {error}"));
    assert_eq!(first.as_number(), Some(7.0));
    runtime.collect_garbage();
    let second = runtime
        .eval("it.next().value", "gc.js")
        .unwrap_or_else(|error| panic!("resumed next failed: {error}"));
    assert_eq!(second.as_number(), Some(7.0));
}

#[test]
fn new_target_reflects_construction_context() {
    assert_text(
        "function F() { return { ok: new.target === F }; } \
         let constructed = new F(); \
         [constructed.ok, F().ok].join(',');",
        "true,false",
    );
}
