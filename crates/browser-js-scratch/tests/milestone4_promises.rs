#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use browser_js_scratch::{Runtime, Value};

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
        .eval("log.join(',')", "async.js")
        .unwrap_or_else(|error| panic!("{source} log failed: {error}"));
    runtime
        .to_string(&result)
        .unwrap_or_else(|error| panic!("{source} stringify failed: {error}"))
}

#[test]
fn promise_all_and_all_settled() {
    assert_eq!(
        run_with_microtasks(
            "Promise.all([1, Promise.resolve(2), { then(resolve) { resolve(3); } }]) \
               .then(values => log.push(values.join('-')));",
        ),
        "1-2-3"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.all([Promise.resolve(1), Promise.reject('no')]) \
               .then(() => log.push('bad'), reason => log.push('rejected:' + reason)); \
             Promise.all([]).then(values => log.push('empty:' + values.length));",
        ),
        "empty:0,rejected:no"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.allSettled([Promise.resolve(1), Promise.reject('x'), 3]) \
               .then(results => log.push(results.map(r => r.status === 'fulfilled' ? r.value : 'E:' + r.reason).join('|')));",
        ),
        "1|E:x|3"
    );
}

#[test]
fn promise_race_and_any() {
    assert_eq!(
        run_with_microtasks(
            "Promise.race([new Promise(() => {}), Promise.resolve('first'), Promise.reject('late')]) \
               .then(value => log.push('race:' + value));",
        ),
        "race:first"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.race([Promise.reject('err')]).catch(reason => log.push('rejected:' + reason));",
        ),
        "rejected:err"
    );
    assert_eq!(
        run_with_microtasks(
            "Promise.any([Promise.reject('a'), Promise.resolve('ok'), Promise.resolve('later')]) \
               .then(value => log.push('any:' + value)); \
             Promise.any([Promise.reject('a'), Promise.reject('b')]) \
               .catch(error => log.push(error.name + ':' + error.errors.join('|'))); \
             Promise.any([]).catch(error => log.push('empty:' + error.name));",
        ),
        "empty:AggregateError,any:ok,AggregateError:a|b"
    );
}

#[test]
fn thenable_adoption_in_promise_resolve_then_and_await() {
    assert_eq!(
        run_with_microtasks(
            "Promise.resolve({ then(resolve) { log.push('then'); resolve(5); } }) \
               .then(value => log.push('value:' + value)); \
             log.push('sync');",
        ),
        "sync,then,value:5"
    );
    assert_eq!(
        run_with_microtasks(
            "let thenable = { then(resolve, reject) { reject('nope'); } }; \
             Promise.resolve(thenable).catch(reason => log.push('caught:' + reason));",
        ),
        "caught:nope"
    );
    assert_eq!(
        run_with_microtasks(
            "async function f() { \
               let value = await { then(resolve) { resolve(7); } }; \
               return value * 2; \
             } \
             f().then(value => log.push('async:' + value));",
        ),
        "async:14"
    );
    assert_eq!(
        run_with_microtasks(
            "let thenable = { then() { throw 'boom'; } }; \
             Promise.resolve(thenable).catch(reason => log.push('thrown:' + reason));",
        ),
        "thrown:boom"
    );
}

#[test]
fn unhandled_rejection_tracking_api() {
    let mut runtime = Runtime::new();
    runtime.eval("Promise.reject('boom');", "p.js").unwrap();
    let unhandled = runtime.unhandled_rejections();
    assert_eq!(unhandled.len(), 1);
    assert_eq!(unhandled[0].as_str(), Some("boom"));
    let taken = runtime.take_unhandled_rejections();
    assert_eq!(taken.len(), 1);
    assert!(runtime.unhandled_rejections().is_empty());

    runtime
        .eval(
            "let handled = Promise.reject('handled'); handled.catch(() => {}); \
             Promise.reject('late');",
            "p.js",
        )
        .unwrap();
    let unhandled = runtime.unhandled_rejections();
    assert_eq!(unhandled.len(), 1);
    assert_eq!(unhandled[0].as_str(), Some("late"));
    runtime
        .eval("let p = Promise.reject('eventual');", "p.js")
        .unwrap();
    assert_eq!(runtime.unhandled_rejections().len(), 2);
    runtime.eval("p.catch(() => {});", "p.js").unwrap();
    assert_eq!(runtime.unhandled_rejections().len(), 1);
    runtime.clear_unhandled_rejections();
    assert!(runtime.unhandled_rejections().is_empty());
}

#[test]
fn promise_all_rejects_unhandled_only_when_not_handled() {
    let mut runtime = Runtime::new();
    runtime.eval("Promise.reject('ignored');", "p.js").unwrap();
    assert_eq!(runtime.unhandled_rejections().len(), 1);
    runtime
        .eval("Promise.reject('caught').catch(() => {});", "p.js")
        .unwrap();
    let reasons = runtime.take_unhandled_rejections();
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons[0].as_str(), Some("ignored"));
}

#[test]
fn intervals_fire_repeatedly_and_clear_interval_stops_them() {
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var ticks = 0; \
             var id = setInterval(() => { ticks++; if (ticks >= 2) clearInterval(id); }, 0);",
            "timers.js",
        )
        .unwrap();
    assert_eq!(runtime.heap_stats().pending_timers, 1);
    assert_eq!(runtime.run_timers().unwrap(), 1);
    assert_eq!(
        runtime.eval("ticks", "timers.js").unwrap().as_number(),
        Some(1.0)
    );
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(runtime.run_timers().unwrap(), 1);
    assert_eq!(
        runtime.eval("ticks", "timers.js").unwrap().as_number(),
        Some(2.0)
    );
    assert_eq!(runtime.heap_stats().pending_timers, 0);
    assert!(!runtime.has_pending_work());

    runtime
        .eval(
            "var cancelled = 0; \
             var cancelId = setInterval(() => cancelled++, 0); \
             clearInterval(cancelId);",
            "timers.js",
        )
        .unwrap();
    assert_eq!(runtime.run_timers().unwrap(), 0);
    assert_eq!(
        runtime.eval("cancelled", "timers.js").unwrap().as_number(),
        Some(0.0)
    );
}

#[test]
fn runtime_schedule_interval_host_api() {
    let mut runtime = Runtime::new();
    runtime.eval("var hostTicks = 0;", "timers.js").unwrap();
    let callback = runtime
        .eval("(function () { hostTicks++; })", "timers.js")
        .unwrap();
    let id = runtime
        .schedule_interval(callback, 0.0, Vec::new())
        .unwrap();
    assert_eq!(runtime.run_timers().unwrap(), 1);
    assert!(runtime.cancel_timer(id));
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(runtime.run_timers().unwrap(), 0);
    assert_eq!(
        runtime.eval("hostTicks", "timers.js").unwrap().as_number(),
        Some(1.0)
    );
}

#[test]
fn unhandled_rejection_callback_error_shape() {
    let mut runtime = Runtime::new();
    runtime
        .eval("Promise.reject(new TypeError('bad value'));", "p.js")
        .unwrap();
    let reasons = runtime.take_unhandled_rejections();
    assert_eq!(reasons.len(), 1);
    let name = runtime
        .get_property(&reasons[0], "name")
        .unwrap()
        .as_str()
        .map(str::to_string);
    let message = runtime
        .get_property(&reasons[0], "message")
        .unwrap()
        .as_str()
        .map(str::to_string);
    assert_eq!(name.as_deref(), Some("TypeError"));
    assert_eq!(message.as_deref(), Some("bad value"));
    assert!(matches!(
        runtime.eval("1", "p.js").unwrap(),
        Value::Number(_)
    ));
    assert!(matches!(
        runtime.eval("Promise.resolve(1)", "p.js").unwrap(),
        Value::Object(_)
    ));
}
