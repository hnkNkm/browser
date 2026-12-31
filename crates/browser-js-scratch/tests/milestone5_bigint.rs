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
        Err(JsError::Syntax { message, .. }) => format!("SyntaxError: {message}"),
        Err(other) => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn bigint_literals_and_typeof() {
    assert_text(
        "[123n, 0xffn, 0X10n, 0b1010n, 0o77n, -5n].join(',');",
        "123,255,16,10,63,-5",
    );
    assert_text(
        "[typeof 1n, typeof 1, typeof BigInt(1), 0n ? 'truthy' : 'falsy', 1n ? 'truthy' : 'falsy'].join('|');",
        "bigint|number|bigint|falsy|truthy",
    );
    assert_text(
        "[String(123n), `${456n}`, Number(10n), Boolean(0n), Boolean(1n), Object.prototype.toString.call(1n)].join('|');",
        "123|456|10|false|true|[object BigInt]",
    );
}

#[test]
fn bigint_arithmetic_bitwise_and_shifts() {
    assert_text(
        "[1n + 2n, 5n - 9n, 6n * 7n, 7n / 2n, -10n / 3n, 7n % 2n, -10n % 3n, 2n ** 10n].join(',');",
        "3,-4,42,3,-3,1,-1,1024",
    );
    assert_text(
        "[0b1100n & 0b1010n, 0b1100n | 0b1010n, 0b1100n ^ 0b1010n, ~0n, ~5n].join(',');",
        "8,14,6,-1,-6",
    );
    assert_text(
        "[1n << 5n, 64n >> 2n, -8n >> 2n, -1n >> 5n, 1n << -1n, 8n >> -2n].join(',');",
        "32,16,-2,-1,0,32",
    );
    assert_text(
        "[2n ** 100n > 1000000000000000000000n, (-2n) ** 3n, (-2n) ** 4n, 0n ** 0n].join(',');",
        "true,-8,16,1",
    );
}

#[test]
fn bigint_comparisons_and_equality_with_numbers() {
    assert_text(
        "[1n == 1, 1n === 1, 1n != 1, 1n !== 1, 1n == '1', 1n == '1.0', 1n == true, 0n == false, 0n == ''].join(',');",
        "true,false,false,true,true,false,true,true,true",
    );
    assert_text(
        "[1n < 2, 2n > 1.5, 2n < 2.5, 3n > 2.5, 1n <= 1, 1n >= 1.5, 1n < NaN, 1n > Infinity, 1n < -Infinity].join(',');",
        "true,true,true,true,true,false,false,false,false",
    );
    assert_text(
        "[1n < 2n, 2n >= 2n, 3n == 3n, 3n === 3n].join(',');",
        "true,true,true,true",
    );
}

#[test]
fn bigint_constructor_and_conversions() {
    assert_text(
        "[BigInt(42), BigInt('42'), BigInt('  -17  '), BigInt('0x10'), BigInt('0b101'), BigInt('0o77'), BigInt(''), BigInt(true), BigInt(false)].join(',');",
        "42,42,-17,16,5,63,0,1,0",
    );
    assert_text(
        "[BigInt.asIntN(8, 255n), BigInt.asIntN(8, 128n), BigInt.asIntN(8, 127n), BigInt.asUintN(8, -1n), BigInt.asIntN(4, 7n), BigInt.asIntN(4, 8n), BigInt.asIntN(0, 5n), BigInt.asUintN(0, 5n)].join(',');",
        "-1,-128,127,255,7,-8,0,0",
    );
    assert_text(
        "[(255n).toString(16), (10n).toString(2), (123n).toString(), BigInt.prototype.toString.call(7n), BigInt.prototype.valueOf.call(9n)].join(',');",
        "ff,1010,123,7,9",
    );
    assert_text(
        "let object = { valueOf() { return 5n; } }; [BigInt(object), Number(object)].join(',');",
        "5,5",
    );
}

#[test]
fn bigint_errors_and_mixing_rules() {
    assert_eq!(error_name("1n + 1"), "TypeError");
    assert_eq!(error_name("1n * 2"), "TypeError");
    assert_eq!(error_name("1n + true"), "TypeError");
    assert_eq!(error_name("1n / 0n"), "RangeError");
    assert_eq!(error_name("1n % 0n"), "RangeError");
    assert_eq!(error_name("1n >>> 1n"), "TypeError");
    assert_eq!(error_name("+1n"), "TypeError");
    assert_eq!(error_name("JSON.stringify(1n)"), "TypeError");
    assert_eq!(error_name("BigInt(1.5)"), "RangeError");
    assert_eq!(error_name("BigInt(NaN)"), "RangeError");
    assert_eq!(error_name("BigInt('not-a-bigint')"), "SyntaxError");
    assert_eq!(error_name("BigInt(null)"), "TypeError");
    assert_eq!(error_name("BigInt(undefined)"), "TypeError");
    assert_eq!(error_name("BigInt(Symbol())"), "TypeError");
    assert_eq!(error_name("BigInt.asIntN(8, 1)"), "TypeError");
    assert_eq!(error_name("new BigInt(1)"), "TypeError");
    assert!(
        error_name("2n ** 200n").starts_with("RangeError"),
        "overflow should be a RangeError"
    );
    assert!(
        error_name("12345678901234567890123456789012345678901234567890n")
            .starts_with("SyntaxError"),
        "oversized literal should be a syntax error"
    );
}

#[test]
fn bigint_as_property_key_and_in_templates() {
    assert_text(
        "let object = {}; \
         object[1n] = 'one'; \
         object[-2n] = 'minus'; \
         [object['1'], object['-2'], Object.keys(object).join('|')].join(',');",
        "one,minus,1|-2",
    );
    assert_text(
        "let template = `${10n + 5n}`; \
         let serialized = 'value=' + 7n; \
         template + '|' + serialized;",
        "15|value=7",
    );
}
