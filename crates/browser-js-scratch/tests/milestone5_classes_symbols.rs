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
fn private_fields_methods_and_static_members() {
    assert_text(
        "class Counter { \
           #value = 1; \
           static #instances = 0; \
           static { \
             this.initialized = true; \
             this.instances = Counter.#instances + 10; \
           } \
           constructor(value) { this.#value = value; Counter.#instances++; } \
           get value() { return this.#value; } \
           set value(next) { this.#value = next; } \
           #double() { return this.#value * 2; } \
           doubled() { return this.#double(); } \
           static read(object) { return object.#value; } \
           static get count() { return Counter.#instances; } \
         } \
         let counter = new Counter(5); \
         let values = [counter.value, counter.doubled(), Counter.initialized, Counter.instances, Counter.read(counter)]; \
         counter.value = 7; \
         new Counter(1); \
         values.push(counter.value, Counter.count); \
         values.join(',');",
        "5,10,true,10,5,7,2",
    );
    assert_eq!(
        error_name(
            "class Secret { #x = 1; static read(object) { return object.#x; } } Secret.read({});",
        ),
        "TypeError"
    );
    assert_text(
        "class Base { #x = 1; baseX() { return this.#x; } } \
         class Derived extends Base { #x = 2; derivedX() { return this.#x; } } \
         let instance = new Derived(); \
         [instance.baseX(), instance.derivedX()].join(',');",
        "1,2",
    );
}

#[test]
fn symbol_to_primitive_hints() {
    assert_text(
        "let hints = []; \
         let object = { \
           [Symbol.toPrimitive](hint) { \
             hints.push(hint); \
             if (hint === 'number') return 42; \
             if (hint === 'string') return 'text'; \
             return 'default'; \
           }, \
         }; \
         let values = [String(object), `${object}`, +object, object + 1, object == 'default']; \
         values.join('|') + ';' + hints.join(',');",
        "text|text|42|default1|true;string,string,number,default,default",
    );
    assert_text(
        "let fallback = { valueOf() { return 7; }, toString() { return 'seven'; } }; \
         let stringFirst = { toString() { return 'S'; }, valueOf() { return 9; } }; \
         [fallback + 1, String(fallback), stringFirst + 1, String(stringFirst)].join(',');",
        "8,seven,10,S",
    );
}

#[test]
fn symbol_has_instance_and_to_string_tag() {
    assert_text(
        "class Even { \
           static [Symbol.hasInstance](value) { return typeof value === 'number' && value % 2 === 0; } \
         } \
         [2 instanceof Even, 3 instanceof Even, '2' instanceof Even].join(',');",
        "true,false,false",
    );
    assert_text(
        "let tagged = { [Symbol.toStringTag]: 'Custom' }; \
         let array = [1, 2]; \
         let plain = {}; \
         [Object.prototype.toString.call(tagged), Object.prototype.toString.call(array), Object.prototype.toString.call(plain), Object.prototype.toString.call(new Uint8Array(1)), Object.prototype.toString.call(1n)].join('|');",
        "[object Custom]|[object Array]|[object Object]|[object Uint8Array]|[object BigInt]",
    );
    assert_text(
        "let symbol = Symbol.toStringTag; \
         let object = { [symbol]: 'Named' }; \
         [Symbol.toStringTag === symbol, Object.prototype.toString.call(object)].join(',');",
        "true,[object Named]",
    );
}

#[test]
fn error_stack_own_property_and_prototype() {
    assert_text(
        "let error = new Error('boom'); \
         [typeof Error.prototype.stack, typeof error.stack, error.stack.split('\\n')[0], error.stack.includes('test.js:'), error.stack.includes('at <script>')].join('|');",
        "string|string|Error: boom|true|true",
    );
    assert_text(
        "function inner() { return new TypeError('nested'); } \
         function outer() { return inner(); } \
         let error = outer(); \
         let lines = error.stack.split('\\n'); \
         [error.name, error.message, lines[0], lines.length >= 3, error.stack.includes('inner'), error.stack.includes('outer'), error.stack.includes('test.js:')].join('|');",
        "TypeError|nested|TypeError: nested|true|true|true|true",
    );
    assert_text(
        "let caught; \
         try { null.property; } catch (error) { caught = error; } \
         [caught.name, typeof caught.stack, caught.stack.includes('TypeError'), caught.stack.includes('test.js:')].join('|');",
        "TypeError|string|true|true",
    );
    assert_text(
        "let error = new Error('custom'); \
         error.stack = 'overridden'; \
         [error.stack, Object.prototype.hasOwnProperty.call(error, 'stack')].join('|');",
        "overridden|true",
    );
}

#[test]
fn date_local_getters_and_timezone_offset() {
    assert_text(
        "let date = new Date(Date.UTC(2027, 0, 1, 0, 0, 0)); \
         let offset = date.getTimezoneOffset(); \
         let shifted = new Date(date.getTime() - offset * 60000); \
         [ \
           date.getFullYear() === shifted.getUTCFullYear(), \
           date.getMonth() === shifted.getUTCMonth(), \
           date.getDate() === shifted.getUTCDate(), \
           date.getDay() === shifted.getUTCDay(), \
           date.getHours() === shifted.getUTCHours(), \
           date.getMinutes() === shifted.getUTCMinutes(), \
           date.getSeconds() === shifted.getUTCSeconds(), \
           date.getMilliseconds() === shifted.getUTCMilliseconds(), \
           typeof offset, \
           offset === date.getTimezoneOffset(), \
           date.getUTCFullYear() === 2027, \
           date.getUTCHours() === 0, \
         ].join(',');",
        "true,true,true,true,true,true,true,true,number,true,true,true",
    );
}

#[test]
fn date_local_setters_and_invalid_dates() {
    assert_text(
        "let date = new Date(0); \
         let offset = date.getTimezoneOffset(); \
         date.setHours(5, 6, 7, 8); \
         let local = new Date(date.getTime() - offset * 60000); \
         let first = [date.getHours(), date.getMinutes(), date.getSeconds(), date.getMilliseconds(), local.getUTCHours(), local.getUTCMinutes()]; \
         date.setUTCHours(12, 30, 0, 0); \
         let second = [date.getUTCHours(), date.getUTCMinutes()]; \
         date.setFullYear(2030); \
         date.setMonth(5, 15); \
         date.setDate(20); \
         let third = [date.getFullYear(), date.getMonth(), date.getDate()]; \
         first.join('-') + '|' + second.join('-') + '|' + third.join('-');",
        "5-6-7-8-5-6|12-30|2030-5-20",
    );
    assert_text(
        "let invalid = new Date(NaN); \
         let result = invalid.setHours(1); \
         [Number.isNaN(result), Number.isNaN(invalid.getHours()), Number.isNaN(invalid.getTimezoneOffset()), Number.isNaN(invalid.getTime())].join(',');",
        "true,true,true,true",
    );
    assert_text(
        "let date = new Date(0); \
         date.setUTCMinutes(45, 30, 500); \
         [date.getUTCMinutes(), date.getUTCSeconds(), date.getUTCMilliseconds()].join(',');",
        "45,30,500",
    );
}
