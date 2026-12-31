#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{SystemTime, UNIX_EPOCH};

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
            assert_eq!(name, expected, "source: {source}, error: {error}");
        }
        other => panic!("expected runtime error {expected}, got {other:?}"),
    }
}

fn run_with_microtasks(source: &str) -> String {
    let mut runtime = Runtime::new();
    let script = format!("let log = [];\n{source}");
    runtime
        .eval(&script, "async.js")
        .unwrap_or_else(|error| panic!("{source} failed: {error}"));
    runtime
        .drain_microtasks()
        .unwrap_or_else(|error| panic!("{source} microtask failed: {error}"));
    let result = runtime
        .eval("log.join(',')", "check.js")
        .unwrap_or_else(|error| panic!("{source} check failed: {error}"));
    runtime.to_string(&result).unwrap()
}

// -------------------------------------------------------------------------
// Promise and microtasks
// -------------------------------------------------------------------------

#[test]
fn promise_then_and_chaining() {
    assert_eq!(
        run_with_microtasks("Promise.resolve(1).then(v => log.push('a' + v)); log.push('sync');"),
        "sync,a1"
    );
    assert_eq!(
        run_with_microtasks("new Promise((resolve) => resolve(42)).then(v => log.push(v));"),
        "42"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve(1).then(v => v + 1).then(v => v * 10).then(v => log.push(v));"
        ),
        "20"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve(1).then(v => { throw new Error('bad'); }).catch(e => log.push(e.message));"
        ),
        "bad"
    );
    assert_eq!(
        run_with_microtasks("Promise.reject('x').catch(e => e + '!').then(v => log.push(v));"),
        "x!"
    );
    assert_eq!(
        run_with_microtasks(
            "new Promise((resolve, reject) => { resolve(1); reject(2); resolve(3); }).then(v => log.push(v));"
        ),
        "1"
    );
    assert_eq!(
        run_with_microtasks("new Promise(() => { throw 'boom'; }).catch(e => log.push(e));"),
        "boom"
    );
    assert_eq!(
        run_with_microtasks(
            "let p = Promise.resolve(1); p.then(v => log.push('a' + v)); p.then(v => log.push('b' + v));"
        ),
        "a1,b1"
    );
    assert_eq!(
        run_with_microtasks(
            "let p = Promise.resolve(1); Promise.resolve(p) === p ? log.push('same') : log.push('diff');"
        ),
        "same"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve(1).then(() => Promise.resolve(2)).then(v => log.push(v));"
        ),
        "2"
    );
    assert_eq!(
        run_with_microtasks(
            "new Promise(resolve => resolve(Promise.resolve(3))).then(v => log.push(v));"
        ),
        "3"
    );
    assert_eq!(
        run_with_microtasks(
            "new Promise(resolve => resolve(Promise.reject('inner'))).catch(e => log.push(e));"
        ),
        "inner"
    );
    assert_eq!(
        run_with_microtasks(
            "let p = Promise.resolve(1); p.then(null, null).then(v => log.push(v));"
        ),
        "1"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve('v').finally(() => log.push('f')).then(v => log.push('v' + v));"
        ),
        "f,vv"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.reject('e').finally(() => log.push('f')).catch(e => log.push('c' + e));"
        ),
        "f,ce"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve(1).finally(() => { throw 'fe'; }).catch(e => log.push(e));"
        ),
        "fe"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve(1).then(v => { log.push('t' + v); return v + 1; }).finally(() => log.push('f')).then(v => log.push('u' + v));"
        ),
        "t1,f,u2"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve(1).then(() => { throw 'x'; }).catch(e => { log.push('c' + e); return 9; }).then(v => log.push('n' + v));"
        ),
        "cx,n9"
    );
}

#[test]
fn queue_microtask_ordering_and_errors() {
    assert_eq!(
        run_with_microtasks(
            "queueMicrotask(() => log.push('m1')); Promise.resolve().then(() => log.push('p1')); queueMicrotask(() => log.push('m2')); log.push('sync');"
        ),
        "sync,m1,p1,m2"
    );
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "queueMicrotask(() => { throw new Error('micro'); });",
            "m.js",
        )
        .unwrap();
    let error = runtime.drain_microtasks().unwrap_err();
    match error {
        JsError::Runtime { name, message, .. } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "micro");
        }
        other => panic!("unexpected: {other:?}"),
    }
    // A second drain is a no-op once the failing job was removed.
    assert_eq!(runtime.drain_microtasks().unwrap(), 0);
    assert!(!runtime.has_pending_work());
}

#[test]
fn promise_microtasks_run_only_when_drained() {
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "let log = []; Promise.resolve(5).then(v => log.push(v));",
            "p.js",
        )
        .unwrap();
    assert_eq!(runtime.heap_stats().pending_microtasks, 1);
    assert!(runtime.has_pending_work());
    assert_eq!(
        runtime.eval("log.length", "check.js").unwrap().as_number(),
        Some(0.0)
    );
    assert_eq!(runtime.drain_microtasks().unwrap(), 1);
    assert_eq!(
        runtime
            .eval("log.join(',')", "check.js")
            .and_then(|v| runtime.to_string(&v))
            .unwrap(),
        "5"
    );
}

// -------------------------------------------------------------------------
// Timers / event loop hooks
// -------------------------------------------------------------------------

#[test]
fn timers_and_event_loop_hooks() {
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var log = []; setTimeout(() => log.push('t1'), 0); log.push('sync');",
            "timers.js",
        )
        .unwrap();
    assert!(runtime.has_pending_work());
    assert_eq!(runtime.heap_stats().pending_timers, 1);
    assert!(runtime.next_timer_delay_ms().is_some());
    assert_eq!(runtime.run_timers().unwrap(), 1);
    assert!(!runtime.has_pending_work());
    assert_eq!(
        runtime
            .eval("log.join(',')", "check.js")
            .and_then(|v| runtime.to_string(&v))
            .unwrap(),
        "sync,t1"
    );

    // clearTimeout prevents execution.
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var log = []; var id = setTimeout(() => log.push('bad'), 0); clearTimeout(id);",
            "timers.js",
        )
        .unwrap();
    assert!(!runtime.has_pending_work());
    assert_eq!(runtime.run_timers().unwrap(), 0);
    assert_eq!(
        runtime.eval("log.length", "check.js").unwrap().as_number(),
        Some(0.0)
    );

    // Future timers are not due yet and report a delay.
    let mut runtime = Runtime::new();
    runtime
        .eval("var id = setTimeout(() => {}, 60000);", "timers.js")
        .unwrap();
    assert_eq!(runtime.run_timers().unwrap(), 0);
    let delay = runtime.next_timer_delay_ms().unwrap();
    assert!(delay > 0 && delay <= 60_000, "delay: {delay}");
    runtime.eval("clearTimeout(id);", "timers.js").unwrap();
    assert!(!runtime.has_pending_work());

    // Microtasks are drained after each timer callback.
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var log = []; setTimeout(() => { log.push('t'); Promise.resolve().then(() => log.push('p')); }, 0);",
            "timers.js",
        )
        .unwrap();
    assert_eq!(runtime.run_timers().unwrap(), 1);
    assert_eq!(
        runtime
            .eval("log.join(',')", "check.js")
            .and_then(|v| runtime.to_string(&v))
            .unwrap(),
        "t,p"
    );

    // Timers scheduled from a timer callback run in the same drain loop.
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var log = []; setTimeout(() => { log.push('a'); setTimeout(() => log.push('b'), 0); }, 0);",
            "timers.js",
        )
        .unwrap();
    assert_eq!(runtime.run_timers().unwrap(), 2);
    assert_eq!(
        runtime
            .eval("log.join(',')", "check.js")
            .and_then(|v| runtime.to_string(&v))
            .unwrap(),
        "a,b"
    );

    // A throwing timer surfaces as an error and is removed.
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "setTimeout(() => { throw new Error('tboom'); }, 0);",
            "timers.js",
        )
        .unwrap();
    let error = runtime.run_timers().unwrap_err();
    match error {
        JsError::Runtime { name, message, .. } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "tboom");
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(!runtime.has_pending_work());
}

#[test]
fn host_timer_scheduling() {
    let mut runtime = Runtime::new();
    let callback = runtime
        .eval("var log = []; (() => log.push('host'))", "host.js")
        .unwrap();
    let id = runtime.schedule_timer(callback, 0.0, Vec::new()).unwrap();
    assert!(runtime.cancel_timer(id));
    assert_eq!(runtime.run_timers().unwrap(), 0);

    let callback = runtime
        .eval("(() => log.push('host2'))", "host.js")
        .unwrap();
    runtime.schedule_timer(callback, 0.0, Vec::new()).unwrap();
    assert_eq!(runtime.run_timers().unwrap(), 1);
    assert_eq!(
        runtime
            .eval("log.join(',')", "check.js")
            .and_then(|v| runtime.to_string(&v))
            .unwrap(),
        "host2"
    );
}

// -------------------------------------------------------------------------
// Host re-entrancy
// -------------------------------------------------------------------------

#[test]
fn host_function_reentrancy() {
    let mut runtime = Runtime::new();
    runtime.register_function("hostAdd", |ctx, args| {
        let a = ctx.arg(args, 0);
        let b = ctx.arg(args, 1);
        let a = ctx.to_number(&a)?;
        let b = ctx.to_number(&b)?;
        Ok(Value::Number(a + b))
    });
    runtime.register_function("hostApplyTwice", |ctx, args| {
        let function = ctx.arg(args, 0);
        let input = ctx.arg(args, 1);
        let once = ctx.call(&function, &Value::Undefined, std::slice::from_ref(&input))?;
        ctx.call(&function, &Value::Undefined, std::slice::from_ref(&once))
    });
    let result = runtime
        .eval("hostApplyTwice(x => hostAdd(x, 1), 5)", "host.js")
        .unwrap();
    assert_eq!(result.as_number(), Some(7.0));

    // Host callbacks can allocate objects and return them to JS safely.
    runtime.register_function("makeBox", |ctx, args| {
        let boxed = ctx.new_object();
        let value = ctx.arg(args, 0);
        ctx.set_property(&boxed, "value", value)?;
        Ok(boxed)
    });
    let result = runtime
        .eval("makeBox(hostAdd(1, 2)).value", "host.js")
        .unwrap();
    assert_eq!(result.as_number(), Some(3.0));

    // Host callback calling JS that throws converts to a JsError and can be
    // caught by JS via the host function's fatal error path.
    runtime.register_function("hostCall", |ctx, args| {
        let function = ctx.arg(args, 0);
        ctx.call(&function, &Value::Undefined, &[])
    });
    let error = runtime
        .eval(
            "try { hostCall(() => { throw new Error('inner'); }); } catch (e) { 'caught'; }",
            "host.js",
        )
        .unwrap_err();
    match error {
        JsError::Runtime { name, message, .. } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "inner");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

// -------------------------------------------------------------------------
// Date
// -------------------------------------------------------------------------

#[test]
fn date_basics() {
    assert_text("new Date(0).toISOString()", "1970-01-01T00:00:00.000Z");
    assert_number("new Date(0).getTime()", 0.0);
    assert_number("new Date(123456789).valueOf()", 123_456_789.0);
    assert_text(
        "new Date(2020, 1, 29, 12, 34, 56, 789).toISOString()",
        "2020-02-29T12:34:56.789Z",
    );
    assert_number(
        "let d = new Date(2020, 1, 29, 12, 34, 56, 789); d.getUTCFullYear()",
        2020.0,
    );
    assert_number("new Date(2020, 1, 29, 12, 34, 56, 789).getUTCMonth()", 1.0);
    assert_number("new Date(2020, 1, 29, 12, 34, 56, 789).getUTCDate()", 29.0);
    assert_number("new Date(2020, 1, 29, 12, 34, 56, 789).getUTCHours()", 12.0);
    assert_number(
        "new Date(2020, 1, 29, 12, 34, 56, 789).getUTCMinutes()",
        34.0,
    );
    assert_number(
        "new Date(2020, 1, 29, 12, 34, 56, 789).getUTCSeconds()",
        56.0,
    );
    assert_number(
        "new Date(2020, 1, 29, 12, 34, 56, 789).getUTCMilliseconds()",
        789.0,
    );
    assert_number("new Date(2020, 1, 29).getUTCDay()", 6.0);
    assert_number("new Date(2020, 0, 1).getUTCDay()", 3.0);
    assert_text(
        "new Date('2020-02-29T12:34:56.789Z').toISOString()",
        "2020-02-29T12:34:56.789Z",
    );
    assert_number(
        "Date.parse('2020-01-01') === Date.UTC(2020, 0, 1) ? 1 : 0",
        1.0,
    );
    assert_number(
        "Date.parse('2020-01-01T01:00:00+01:00') === Date.UTC(2020, 0, 1) ? 1 : 0",
        1.0,
    );
    assert_number(
        "Date.UTC(2020, 12, 1) === Date.UTC(2021, 0, 1) ? 1 : 0",
        1.0,
    );
    assert_number("new Date('not a date').getTime()", f64::NAN);
    assert_error_name("new Date('nope').toISOString();", "RangeError");
    assert_number("let d = new Date(0); d.setTime(1000); d.getTime()", 1000.0);
    assert_number("new Date(0).getUTCFullYear()", 1970.0);
    assert_number("new Date(-1).getTime()", -1.0);
    assert_text("new Date(0).toJSON()", "1970-01-01T00:00:00.000Z");
    assert_number("new Date(NaN).toJSON() === null ? 1 : 0", 1.0);

    let now = number("Date.now()");
    let host_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    assert!(
        (now - host_now).abs() < 5_000.0,
        "Date.now()={now} host={host_now}"
    );
}

// -------------------------------------------------------------------------
// RegExp
// -------------------------------------------------------------------------

#[test]
fn regexp_literals_and_methods() {
    assert_number("/ab+c/i.test('xABBC') ? 1 : 0", 1.0);
    assert_number("/ab+c/.test('ac') ? 1 : 0", 0.0);
    assert_number("/^\\d+-\\d+$/.test('12-34') ? 1 : 0", 1.0);
    assert_number("/cat|dog/.test('hotdog') ? 1 : 0", 1.0);
    assert_text("/a{2,3}/.exec('aaaa')[0]", "aaa");
    assert_text("/a+?/.exec('aaa')[0]", "a");
    assert_text("/[a-c]+/.exec('xxabcxx')[0]", "abc");
    assert_text("/[^0-9]+/.exec('123abc456')[0]", "abc");
    assert_text("/\\w+\\s+\\w+/.exec('  hello world  ')[0]", "hello world");
    assert_number("/^b/m.test('a\\nb') ? 1 : 0", 1.0);
    assert_number("/^b/.test('a\\nb') ? 1 : 0", 0.0);
    assert_number("/./.test('\\n') ? 1 : 0", 0.0);
    assert_number("/\\bcat\\b/.test('a cat!') ? 1 : 0", 1.0);
    assert_number("/\\bcat\\b/.test('concatenate') ? 1 : 0", 0.0);
    assert_number("/a/.test('b') ? 1 : 0", 0.0);

    assert_text(
        "let m = /^(\\d+)-(\\d+)$/.exec('12-34'); m[0] + '|' + m[1] + '|' + m[2] + '|' + m.index + '|' + m.input",
        "12-34|12|34|0|12-34",
    );
    assert_number("/x/.exec('abc') === null ? 1 : 0", 1.0);
    assert_number(
        "let m = /a(b)?c/.exec('ac'); m[1] === undefined ? 1 : 0",
        1.0,
    );
    assert_text(
        "let r = /a/g; let out = ''; let m; while ((m = r.exec('aba')) !== null) { out += m.index + ':' + r.lastIndex + ';'; } out + '|' + r.lastIndex",
        "0:1;2:3;|0",
    );
    assert_number("new RegExp('a+', 'i').test('AAA') ? 1 : 0", 1.0);
    assert_text("/x/.toString()", "/x/");
    assert_text("new RegExp('a', 'gi').toString()", "/a/gi");
    assert_number(
        "let r = /ab/g; r.lastIndex = 1; r.test('xxab') && r.lastIndex === 4 ? 1 : 0",
        1.0,
    );
    assert_error_name("new RegExp('(');", "SyntaxError");
    assert_error_name("new RegExp('a{2,1}');", "SyntaxError");
    // Division is still lexed as division next to regex literals.
    assert_number("let a = 10, b = 2; a / b / 5", 1.0);
    assert_number("let s = 'a/b'; /a\\/b/.test(s) ? 1 : 0", 1.0);
}

#[test]
fn string_methods_with_regexp() {
    assert_text("'a1b2'.match(/\\d/g).join(',')", "1,2");
    assert_text("'abc'.match(/b/)[0]", "b");
    assert_number("'abc'.match(/b/).index", 1.0);
    assert_number("'abc'.match(/z/) === null ? 1 : 0", 1.0);
    assert_text("'hello world'.replace('world', 'there')", "hello there");
    assert_text("'a1b2'.replace(/\\d/, '#')", "a#b2");
    assert_text("'a1b2'.replace(/\\d/g, '#')", "a#b#");
    assert_text(
        "'John Smith'.replace(/(\\w+) (\\w+)/, '$2, $1')",
        "Smith, John",
    );
    assert_text("'abc'.replace(/b/, '[$&]')", "a[b]c");
    assert_text("'abc'.replace(/b/, '$$')", "a$c");
    assert_text(
        "'a1b2'.replace(/\\d/g, function (m) { return '[' + m + ']'; })",
        "a[1]b[2]",
    );
    assert_text(
        "'a1b2'.replace(/(\\d)/g, function (m, d, offset) { return d + offset; })",
        "a11b23",
    );
    assert_text("'a1b22c'.split(/\\d+/).join('|')", "a|b|c");
    assert_text("'a1b22c'.split(/\\d+/, 2).join('|')", "a|b");
    assert_number("'abc'.search(/b/)", 1.0);
    assert_number("'abc'.search(/z/)", -1.0);
    assert_text("'a1b2c'.split(/(\\d)/).join('|')", "a|1|b|2|c");
}

// -------------------------------------------------------------------------
// GC handle table / rooting
// -------------------------------------------------------------------------

#[test]
fn host_handles_survive_gc_until_released() {
    let mut runtime = Runtime::new();
    let object = runtime.eval("({ x: 41 })", "gc.js").unwrap();
    assert!(object.is_object());
    assert_eq!(runtime.rooted_count(), 1);
    runtime.collect_garbage();
    let value = runtime.get_property(&object, "x").unwrap();
    assert_eq!(value.as_number(), Some(41.0));

    // Automatic GC triggered by later evaluations keeps the pinned object.
    runtime
        .eval(
            "let junk = []; for (let i = 0; i < 3000; i++) { junk.push({ i: i }); if (junk.length > 50) junk.shift(); } 0;",
            "gc.js",
        )
        .unwrap();
    runtime.collect_garbage();
    let value = runtime.get_property(&object, "x").unwrap();
    assert_eq!(value.as_number(), Some(41.0));

    assert!(runtime.release_value(&object));
    assert_eq!(runtime.rooted_count(), 0);
    runtime.collect_garbage();
    let error = runtime.get_property(&object, "x").unwrap_err();
    assert!(
        matches!(&error, JsError::Runtime { name, .. } if name == "TypeError"),
        "unexpected: {error}"
    );
}

#[test]
fn explicit_rooting_api() {
    let mut runtime = Runtime::new();
    runtime.eval("var keep = { value: 7 };", "root.js").unwrap();
    let keep = runtime.get_global("keep").unwrap();
    runtime.eval("keep = null;", "root.js").unwrap();
    assert!(runtime.root_value(&keep));
    assert!(!runtime.root_value(&keep));
    assert_eq!(runtime.rooted_count(), 1);
    runtime.collect_garbage();
    let value = runtime.get_property(&keep, "value").unwrap();
    assert_eq!(value.as_number(), Some(7.0));
    runtime.clear_roots();
    runtime.collect_garbage();
    assert!(runtime.get_property(&keep, "value").is_err());
    // Primitives are not rooted.
    assert!(!runtime.root_value(&Value::Number(1.0)));
}

// -------------------------------------------------------------------------
// Stack traces and runtime error locations
// -------------------------------------------------------------------------

#[test]
fn runtime_stack_traces_have_locations() {
    let mut runtime = Runtime::new();
    let source = "function inner() {\n  return missing;\n}\nfunction outer() {\n  return inner();\n}\nouter();\n";
    let error = runtime.eval(source, "trace.js").unwrap_err();
    match &error {
        JsError::Runtime {
            name,
            message,
            filename,
            line,
            column,
            stack,
        } => {
            assert_eq!(name, "ReferenceError");
            assert!(message.contains("missing"), "message: {message}");
            assert_eq!(filename, "trace.js");
            assert_eq!(*line, 2);
            assert_eq!(*column, 10);
            assert_eq!(stack.len(), 3, "stack: {stack:?}");
            assert_eq!(stack[0].function, "inner");
            assert_eq!(stack[0].line, 2);
            assert_eq!(stack[0].filename, "trace.js");
            assert_eq!(stack[1].function, "outer");
            assert_eq!(stack[1].line, 5);
            assert_eq!(stack[2].function, "<script>");
            assert_eq!(stack[2].line, 7);
        }
        other => panic!("unexpected: {other:?}"),
    }
    let rendered = error.to_string();
    assert!(rendered.contains("trace.js:2:10"), "rendered: {rendered}");
    assert!(rendered.contains("at inner"), "rendered: {rendered}");
    assert!(rendered.contains("at outer"), "rendered: {rendered}");
}

#[test]
fn thrown_error_locations_and_rethrow() {
    let mut runtime = Runtime::new();
    let source = "\nthrow new Error('boom');\n";
    let error = runtime.eval(source, "throw.js").unwrap_err();
    match &error {
        JsError::Runtime {
            name,
            message,
            filename,
            line,
            stack,
            ..
        } => {
            assert_eq!(name, "Error");
            assert_eq!(message, "boom");
            assert_eq!(filename, "throw.js");
            assert_eq!(*line, 2);
            assert_eq!(stack.len(), 1);
            assert_eq!(stack[0].function, "<script>");
            assert_eq!(stack[0].line, 2);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // Rethrowing from a catch block updates the top frame to the rethrow site.
    let source = "function f() {\n  try {\n    throw 'first';\n  } catch (e) {\n    throw e + '!';\n  }\n}\nf();\n";
    let error = runtime.eval(source, "rethrow.js").unwrap_err();
    match &error {
        JsError::Runtime {
            message,
            filename,
            line,
            stack,
            ..
        } => {
            assert_eq!(message, "first!");
            assert_eq!(filename, "rethrow.js");
            assert_eq!(*line, 5);
            assert_eq!(stack[0].function, "f");
            assert_eq!(stack[0].line, 5);
            assert_eq!(stack[1].function, "<script>");
            assert_eq!(stack[1].line, 8);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn syntax_errors_keep_positions() {
    let mut runtime = Runtime::new();
    let error = runtime
        .eval("let a = 1;\nlet b = ;", "syntax.js")
        .unwrap_err();
    match error {
        JsError::Syntax {
            filename,
            line,
            column,
            ..
        } => {
            assert_eq!(filename, "syntax.js");
            assert_eq!(line, 2);
            assert_eq!(column, 9);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

// -------------------------------------------------------------------------
// Function constructor
// -------------------------------------------------------------------------

#[test]
fn function_constructor() {
    assert_number("new Function('a', 'b', 'return a + b')(2, 3)", 5.0);
    assert_number("Function('return 6 * 7')()", 42.0);
    assert_number("Function('a', 'return a * 2')(4)", 8.0);
    assert_number("(function () {}) instanceof Function ? 1 : 0", 1.0);
    assert_number(
        "Function.prototype === Object.getPrototypeOf(function () {}) ? 1 : 0",
        1.0,
    );
    assert_number("new Function('return this')() === globalThis ? 1 : 0", 1.0);
    assert_number("let f = new Function('x', 'return x + 1'); f(9)", 10.0);
    let error = runtime_error("new Function('return (');");
    match error {
        JsError::Runtime { name, .. } => assert_eq!(name, "SyntaxError"),
        other => panic!("unexpected: {other:?}"),
    }
    // Function-created functions do not capture local scope.
    let error = runtime_error(
        "function outer() { let secret = 1; return new Function('return secret'); } outer()();",
    );
    match error {
        JsError::Runtime { name, .. } => assert_eq!(name, "ReferenceError"),
        other => panic!("unexpected: {other:?}"),
    }
}
