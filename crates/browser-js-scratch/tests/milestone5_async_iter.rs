#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_js_scratch::Runtime;

fn run_microtasks(source: &str) -> String {
    let mut runtime = Runtime::new();
    let script = format!("let log = [];\n{source}");
    runtime
        .eval(&script, "async.js")
        .unwrap_or_else(|error| panic!("{source} failed: {error}"));
    runtime
        .drain_microtasks()
        .unwrap_or_else(|error| panic!("{source} microtasks failed: {error}"));
    let result = runtime
        .eval("log.join(',')", "async.js")
        .unwrap_or_else(|error| panic!("{source} log failed: {error}"));
    runtime
        .to_string(&result)
        .unwrap_or_else(|error| panic!("{source} stringify failed: {error}"))
}

fn number(source: &str) -> f64 {
    let mut runtime = Runtime::new();
    runtime
        .eval(source, "async.js")
        .unwrap_or_else(|error| panic!("{source} failed: {error}"))
        .as_number()
        .unwrap_or_else(|| panic!("{source} did not evaluate to a number"))
}

#[test]
fn async_generator_basic_yield_and_return() {
    assert_eq!(
        run_microtasks(
            "async function* gen() { \
               yield 1; \
               yield 2; \
               return 3; \
             } \
             let it = gen(); \
             log.push(typeof it.next, typeof it[Symbol.asyncIterator]); \
             it.next().then(r => log.push(r.value + ':' + r.done)); \
             it.next().then(r => log.push(r.value + ':' + r.done)); \
             it.next().then(r => log.push(r.value + ':' + r.done)); \
             it.next().then(r => log.push(String(r.value) + ':' + r.done));",
        ),
        "function,function,1:false,2:false,3:true,undefined:true"
    );
}

#[test]
fn async_generator_awaits_and_queues_requests() {
    assert_eq!(
        run_microtasks(
            "async function* gen() { \
               log.push('start'); \
               let x = await Promise.resolve(5); \
               log.push('awaited'); \
               yield x; \
               yield x + 1; \
             } \
             let it = gen(); \
             let p1 = it.next(); \
             let p2 = it.next(); \
             let p3 = it.next(); \
             p1.then(r => log.push('p1:' + r.value)); \
             p2.then(r => log.push('p2:' + r.value)); \
             p3.then(r => log.push('p3:' + r.done));",
        ),
        "start,awaited,p1:5,p2:6,p3:true"
    );
}

#[test]
fn async_generator_throw_and_return_requests() {
    assert_eq!(
        run_microtasks(
            "async function* gen() { \
               try { \
                 yield 1; \
                 yield 2; \
               } catch (e) { \
                 yield 'caught:' + e; \
               } \
             } \
             async function run() { \
               let it = gen(); \
               let a = await it.next(); \
               let b = await it.throw('boom'); \
               let c = await it.return('stop'); \
               log.push([a.value, b.value, c.value, c.done].join('|')); \
             } \
             run();",
        ),
        "1|caught:boom|stop|true"
    );
}

#[test]
fn for_await_over_async_generator_and_sync_iterable() {
    assert_eq!(
        run_microtasks(
            "async function* gen() { \
               yield 'a'; \
               await Promise.resolve(); \
               yield 'b'; \
             } \
             async function run() { \
               let out = []; \
               for await (let value of gen()) out.push(value); \
               for await (let value of [1, 2]) out.push(value); \
               log.push(out.join('')); \
             } \
             run();",
        ),
        "ab12"
    );
}

#[test]
fn for_await_custom_async_iterator() {
    assert_eq!(
        run_microtasks(
            "let iterable = { \
               [Symbol.asyncIterator]() { \
                 let index = 0; \
                 return { \
                   next() { \
                     index++; \
                     if (index <= 3) return Promise.resolve({ value: index * 10, done: false }); \
                     return Promise.resolve({ value: undefined, done: true }); \
                   }, \
                 }; \
               }, \
             }; \
             async function run() { \
               let out = []; \
               for await (let value of iterable) out.push(value); \
               log.push(out.join(',')); \
             } \
             run();",
        ),
        "10,20,30"
    );
}

#[test]
fn yield_star_sync_and_async_delegation() {
    assert_eq!(
        run_microtasks(
            "function* inner() { yield 1; yield 2; return 'inner-done'; } \
             function* outer() { let result = yield* inner(); yield result; } \
             let syncValues = [...outer()]; \
             log.push('sync:' + syncValues.join(',')); \
             async function* asyncInner() { yield 'x'; yield 'y'; return 'async-done'; } \
             async function* asyncOuter() { let result = yield* asyncInner(); yield result; } \
             async function run() { \
               let out = []; \
               for await (let value of asyncOuter()) out.push(value); \
               log.push('async:' + out.join(',')); \
             } \
             run();",
        ),
        "sync:1,2,inner-done,async:x,y,async-done"
    );
}

#[test]
fn async_iteration_rejection_propagation() {
    assert_eq!(
        run_microtasks(
            "async function* failing() { \
               yield 1; \
               await Promise.reject('boom'); \
               yield 2; \
             } \
             async function run() { \
               let it = failing(); \
               let first = await it.next(); \
               log.push('first:' + first.value); \
               try { \
                 await it.next(); \
               } catch (error) { \
                 log.push('rejected:' + error); \
               } \
               try { \
                 for await (let value of failing()) { \
                   log.push('loop:' + value); \
                   if (value === 2) log.push('unreachable'); \
                 } \
               } catch (error) { \
                 log.push('loop-rejected:' + error); \
               } \
             } \
             run();",
        ),
        "first:1,rejected:boom,loop:1,loop-rejected:boom"
    );
}

#[test]
fn async_iterator_symbol_and_microtask_order() {
    assert_eq!(
        run_microtasks(
            "async function* gen() { yield 1; } \
             let it = gen(); \
             log.push(it[Symbol.asyncIterator]() === it); \
             log.push(typeof Symbol.asyncIterator); \
             let promise = it.next(); \
             log.push('sync'); \
             promise.then(result => log.push('value:' + result.value)); \
             Promise.resolve().then(() => log.push('micro'));",
        ),
        "true,symbol,sync,value:1,micro"
    );
    assert_eq!(
        number("typeof (async function*(){}) === 'function' ? 1 : 0"),
        1.0
    );
}
