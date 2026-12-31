#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_js_scratch::{JsError, Runtime};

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

fn error_name(source: &str) -> String {
    let mut runtime = Runtime::new();
    match runtime.eval(source, "test.js") {
        Ok(value) => panic!("expected an error, got {value:?}"),
        Err(JsError::Runtime { name, .. }) => name,
        Err(other) => panic!("expected a runtime error, got {other:?}"),
    }
}

#[test]
fn weak_map_and_weak_set_basic_operations() {
    assert_text(
        "let k1 = {}; let k2 = {}; \
         let map = new WeakMap([[k1, 10]]); \
         map.set(k2, 20).set(k1, 11); \
         let before = [map.get(k1), map.get(k2), map.has(k1), map.delete(k2), map.has(k2), map.get(k2)].join(','); \
         let set = new WeakSet([k1]); \
         set.add(k2); \
         let setResult = [set.has(k1), set.has(k2), set.delete(k1), set.has(k1)].join(','); \
         before + '|' + setResult;",
        "11,20,true,true,false,|true,true,true,false",
    );
    assert_eq!(error_name("new WeakMap().set(1, 2)"), "TypeError");
    assert_eq!(error_name("new WeakSet().add('x')"), "TypeError");
    assert_text(
        "let map = new WeakMap(); let obj = {}; \
         map.set(obj, 5); \
         map.get('not-object') === undefined && map.has('not-object') === false && map.delete('not-object') === false;",
        "true",
    );
}

#[test]
fn symbol_registry_for_and_key_for() {
    assert_text(
        "let a = Symbol.for('shared'); \
         let b = Symbol.for('shared'); \
         let c = Symbol('shared'); \
         [a === b, a === c, Symbol.keyFor(a), Symbol.keyFor(c), String(a)].join('|');",
        "true|false|shared||Symbol(shared)",
    );
    assert_eq!(error_name("Symbol.keyFor('not a symbol')"), "TypeError");
}

#[test]
fn object_symbols_and_prototype_helpers() {
    assert_text(
        "let sym = Symbol('s'); \
         let obj = {}; \
         obj[sym] = 7; \
         let symbols = Object.getOwnPropertySymbols(obj); \
         let proto = { inherited: 1 }; \
         let child = Object.setPrototypeOf({}, proto); \
         [symbols.length, symbols[0] === sym, obj[symbols[0]], child.inherited, Object.getPrototypeOf(child) === proto].join(',');",
        "1,true,7,1,true",
    );
}

#[test]
fn proxy_get_set_has_delete_and_own_keys_traps() {
    assert_text(
        "let target = { a: 1, b: 2 }; \
         let log = []; \
         let proxy = new Proxy(target, { \
           get(t, key) { log.push('get:' + String(key)); return key in t ? t[key] : 99; }, \
           set(t, key, value) { t[key] = value * 2; return true; }, \
           has(t, key) { return key === 'magic' || key in t; }, \
           deleteProperty(t, key) { log.push('delete:' + String(key)); delete t[key]; return true; }, \
           ownKeys(t) { return ['a', 'b', 'extra']; }, \
         }); \
         let values = [proxy.a, proxy.missing, 'magic' in proxy, 'b' in proxy]; \
         proxy.x = 5; \
         let deleted = delete proxy.a; \
         let own = Reflect.ownKeys(proxy).join(','); \
         let keys = Object.keys(proxy).join(','); \
         [values.join(','), target.x, deleted, 'a' in target, own, keys, log.join('|')].join(';');",
        "1,99,true,true;10;true;false;a,b,extra;b;get:a|get:missing|delete:a",
    );
    assert_text(
        "let target = { value: 4 }; \
         let proxy = new Proxy(target, { set() { return false; } }); \
         let ok = Reflect.set(proxy, 'value', 9); \
         [ok, target.value].join(',');",
        "false,4",
    );
}

#[test]
fn proxy_apply_and_construct_traps() {
    assert_text(
        "function add(a, b) { return a + b; } \
         let applied = new Proxy(add, { \
           apply(target, thisArg, args) { return target.apply(thisArg, args) * 10; }, \
         }); \
         function Point(x, y) { this.x = x; this.y = y; } \
         let constructed = new Proxy(Point, { \
           construct(target, args) { return Reflect.construct(target, args); }, \
         }); \
         let point = new constructed(3, 4); \
         let custom = new Proxy(Point, { \
           construct(target, args) { return { custom: args[0] + args[1] }; }, \
         }); \
         let customPoint = new custom(2, 5); \
         [applied(2, 3), typeof applied, point.x, point.y, customPoint.custom].join(',');",
        "50,function,3,4,7",
    );
}

#[test]
fn proxy_revocable_and_revoked_errors() {
    assert_text(
        "let target = { a: 1 }; \
         let revocable = Proxy.revocable(target, {}); \
         let before = revocable.proxy.a; \
         revocable.revoke(); \
         [before, typeof revocable.revoke].join(',');",
        "1,function",
    );
    assert_eq!(
        error_name("let r = Proxy.revocable({}, {}); r.revoke(); r.proxy.a;",),
        "TypeError"
    );
}

#[test]
fn reflect_helpers() {
    assert_text(
        "let target = { a: 1 }; \
         let proto = { p: 2 }; \
         let set = Reflect.set(target, 'b', 5); \
         let has = Reflect.has(target, 'b'); \
         let deleted = Reflect.deleteProperty(target, 'a'); \
         let setProto = Reflect.setPrototypeOf(target, proto); \
         let getProto = Reflect.getPrototypeOf(target) === proto; \
         let inherited = Reflect.get(target, 'p'); \
         let keys = Reflect.ownKeys(target).join(','); \
         let applied = Reflect.apply(function (x, y) { return this.base + x + y; }, { base: 10 }, [2, 3]); \
         function Box(value) { this.value = value; } \
         let box = Reflect.construct(Box, [9]); \
         [set, has, deleted, 'a' in target, setProto, getProto, inherited, keys, applied, box.value].join('|');",
        "true|true|true|false|true|true|2|b|15|9",
    );
}

#[test]
fn array_flat_flat_map_at_find_index_and_iterators() {
    assert_text(
        "let nested = [1, [2, [3, [4]]]]; \
         let flat = nested.flat().join(','); \
         let flat2 = nested.flat(2).join(','); \
         let flatAll = nested.flat(Infinity).join(','); \
         let mapped = [1, 2, 3].flatMap(x => [x, x * 10]).join(','); \
         let at = [10, 20, 30].at(-1); \
         let index = [10, 20, 30].findIndex(x => x > 15); \
         let keys = [...['a', 'b'].keys()].join(','); \
         let entries = [...[10, 20].entries()].map(pair => pair.join(':')).join(','); \
         [flat, flat2, flatAll, mapped, at, index, keys, entries].join('|');",
        "1,2,3,4|1,2,3,4|1,2,3,4|1,10,2,20,3,30|30|1|0,1|0:10,1:20",
    );
}

#[test]
fn string_padding_replace_all_and_match_all() {
    assert_text(
        "let pads = ['x'.padStart(5, 'ab'), 'x'.padEnd(5, 'ab'), 'abc'.padStart(2), 'x'.padStart(3)].join('|'); \
         let replaced = 'a-b-a'.replaceAll('a', 'X'); \
         let indexed = 'aaa'.replaceAll('a', (match, index) => index); \
         let empty = 'ab'.replaceAll('', '-'); \
         let regex = 'abc'.replaceAll(/(b)/g, '[$1]'); \
         pads + ';' + replaced + ';' + indexed + ';' + empty + ';' + regex;",
        "ababx|xabab|abc|  x;X-b-X;012;-a-b-;a[b]c",
    );
    assert_text(
        "let matches = [...'a1b22'.matchAll(/([a-z])(\\d+)/g)]; \
         [matches.length, matches[0][0], matches[0][1], matches[0][2], matches[0].index, matches[1][2], matches[1].index].join(',');",
        "2,a1,a,1,0,22,2",
    );
    assert_eq!(error_name("'abc'.matchAll(/b/)"), "TypeError");
    assert_eq!(error_name("'abc'.replaceAll(/b/, 'x')"), "TypeError");
}
