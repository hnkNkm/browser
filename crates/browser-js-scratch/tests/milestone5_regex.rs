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

fn assert_error_name(source: &str, expected: &str) {
    let mut runtime = Runtime::new();
    match runtime.eval(source, "test.js") {
        Ok(value) => panic!("expected an error, got {value:?}"),
        Err(JsError::Runtime { name, .. }) => assert_eq!(name, expected, "source: {source}"),
        Err(other) => panic!("expected a runtime error, got {other:?}"),
    }
}

#[test]
fn backreferences_and_named_groups() {
    assert_text(
        "let results = [ \
           /(a)(b)\\2\\1/.test('abba'), \
           /(a)\\1/.test('aa'), \
           /(a)\\1/.test('ab'), \
           /(?<word>foo)-\\k<word>/.test('foo-foo'), \
           /(?<word>foo)-\\k<word>/.test('foo-bar'), \
         ]; \
         results.join(',');",
        "true,true,false,true,false",
    );
    assert_text(
        "let m = /(?<year>\\d{4})-(?<month>\\d{2})-(?<day>\\d{2})/.exec('2027-01-02'); \
         [m[0], m[1], m[2], m[3], m.groups.year, m.groups.month, m.groups.day, m.index, m.input].join('|');",
        "2027-01-02|2027|01|02|2027|01|02|0|2027-01-02",
    );
    assert_text(
        "let plain = /(a)(b)/.exec('ab'); \
         let optional = /(?<a>a)(?<b>b)?/.exec('a'); \
         [String(plain.groups), optional.groups.a, String(optional.groups.b), String(optional[2])].join(',');",
        "undefined,a,undefined,undefined",
    );
}

#[test]
fn lookahead_and_lookbehind() {
    assert_text(
        "let checks = [ \
           /foo(?=bar)/.test('foobar'), \
           /foo(?=bar)/.test('foobaz'), \
           /foo(?!bar)/.test('foobaz'), \
           /foo(?!bar)/.test('foobar'), \
           /(?<=foo)bar/.test('foobar'), \
           /(?<=foo)bar/.test('bazbar'), \
           /(?<!foo)bar/.test('bazbar'), \
           /(?<!foo)bar/.test('foobar'), \
         ]; \
         checks.join(',');",
        "true,false,true,false,true,false,true,false",
    );
    assert_text(
        "let m = /(?<=(?<prefix>foo))bar/.exec('foobar'); \
         [m[0], m.groups.prefix, m.index].join(',');",
        "bar,foo,3",
    );
    assert_text(
        "let m = /foo(?=(bar))/.exec('foobar'); \
         [m[0], m[1]].join(',');",
        "foo,bar",
    );
}

#[test]
fn dot_all_unicode_escapes_and_sticky_flags() {
    assert_text(
        "let checks = [ \
           /a.b/.test('a\\nb'), \
           /a.b/s.test('a\\nb'), \
           /a.b/s.test('a\\rb'), \
           /^b/m.test('a\\nb'), \
         ]; \
         checks.join(',');",
        "false,true,true,true",
    );
    assert_text(
        "let emoji = /\\u{1F600}/u; \
         let classic = /\\u0041/; \
         [emoji.test('😀'), classic.test('A'), /^.$/u.test('😀')].join(',');",
        "true,true,true",
    );
    assert_text(
        "let sticky = /x/y; \
         let first = sticky.test('ax'); \
         let indexAfterFirst = sticky.lastIndex; \
         let second = sticky.test('x'); \
         let indexAfterSecond = sticky.lastIndex; \
         let third = sticky.test('x'); \
         [first, indexAfterFirst, second, indexAfterSecond, third, sticky.lastIndex].join(',');",
        "false,0,true,1,false,0",
    );
    assert_text(
        "let global = /x/g; global.lastIndex = 2; \
         let a = global.test('aax'); let after = global.lastIndex; \
         let b = global.test('aax'); \
         [a, after, b, global.lastIndex].join(',');",
        "true,3,false,0",
    );
}

#[test]
fn indices_flag_and_regexp_properties() {
    assert_text(
        "let r = /(?<word>\\w+)-(\\d+)/d; \
         let m = r.exec('abc-42'); \
         [r.source, r.flags, r.hasIndices, r.global, r.ignoreCase, r.multiline, r.dotAll, r.sticky, r.unicode, m.indices[0].join('-'), m.indices[1].join('-'), m.indices[2].join('-'), m.indices.groups.word.join('-')].join('|');",
        "(?<word>\\w+)-(\\d+)|d|true|false|false|false|false|false|false|0-6|0-3|4-6|0-3",
    );
    assert_text(
        "let r = new RegExp('a', 'gimsy'); \
         [r.source, r.flags, r.global, r.ignoreCase, r.multiline, r.dotAll, r.sticky].join(',');",
        "a,gimsy,true,true,true,true,true",
    );
    assert_text(
        "let r = /a/g; \
         r.lastIndex = 5; \
         let before = r.lastIndex; \
         r.lastIndex = '2'; \
         [before, r.lastIndex].join(',');",
        "5,2",
    );
}

#[test]
fn match_all_and_replace_with_named_groups_and_anchors() {
    assert_text(
        "let matches = [...'a1b22'.matchAll(/(?<letter>[a-z])(?<digits>\\d+)/g)]; \
         matches.map(m => m.groups.letter + ':' + m.groups.digits + '@' + m.index).join('|');",
        "a:1@0|b:22@2",
    );
    assert_text(
        "'foo-bar'.replace(/(?<left>foo)-(?<right>bar)/, '$<right>-$<left>|$`|$&|$\\'');",
        "bar-foo||foo-bar|",
    );
    assert_text(
        "['x42y'.replace(/(?<num>\\d+)/, '[$<num>]'), 'a-b-a'.replaceAll('a', 'X'), 'abc'.replace(/(b)/g, '[$1]')].join(',');",
        "x[42]y,X-b-X,a[b]c",
    );
    assert_text(
        "let escaped = RegExp.escape('a.b*c?'); \
         [escaped, new RegExp(escaped).test('a.b*c?'), new RegExp(escaped).test('axb')].join('|');",
        "a\\.b\\*c\\?|true|false",
    );
}

#[test]
fn unsupported_regex_constructs_are_reported_cleanly() {
    assert_error_name("new RegExp('\\\\p{L}', 'u')", "SyntaxError");
    assert_error_name("new RegExp('a', 'z')", "SyntaxError");
    assert_error_name("'abc'.matchAll(/b/)", "TypeError");
    assert_error_name("'abc'.replaceAll(/b/, 'x')", "TypeError");
}
