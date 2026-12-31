#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use browser_js_scratch::lexer::{Keyword, Punct, TokenKind, tokenize};
use browser_js_scratch::parser::parse_program;
use browser_js_scratch::{JsError, Runtime};

fn syntax_error(source: &str) -> JsError {
    let mut runtime = Runtime::new();
    match runtime.eval(source, "test.js") {
        Ok(value) => panic!("expected a syntax error, got {value:?}"),
        Err(error @ JsError::Syntax { .. }) => error,
        Err(other) => panic!("expected a syntax error, got {other}"),
    }
}

fn assert_syntax_contains(source: &str, needle: &str) {
    let error = syntax_error(source);
    let message = error.to_string();
    assert!(
        message.contains(needle),
        "source {source:?}: expected error containing {needle:?}, got {message:?}"
    );
}

#[test]
fn lexer_tokenizes_with_spans() {
    let tokens = tokenize("var x = 1;", "test.js").unwrap();
    let kinds: Vec<TokenKind> = tokens.iter().map(|token| token.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            TokenKind::Keyword(Keyword::Var),
            TokenKind::Ident("x".to_string()),
            TokenKind::Punct(Punct::Assign),
            TokenKind::Number(1.0),
            TokenKind::Punct(Punct::Semicolon),
            TokenKind::Eof,
        ]
    );
    assert_eq!(
        &"var x = 1;"[tokens[0].span.start..tokens[0].span.end],
        "var"
    );
    assert_eq!(&"var x = 1;"[tokens[1].span.start..tokens[1].span.end], "x");
    assert_eq!(&"var x = 1;"[tokens[3].span.start..tokens[3].span.end], "1");
    assert_eq!(tokens[0].line, 1);
    assert_eq!(tokens[0].column, 1);
    assert_eq!(tokens[1].column, 5);
}

#[test]
fn lexer_numbers() {
    let tokens = tokenize("0 1.5 .5 1e3 1.5e-2 0xFF 0b101 0o17", "test.js").unwrap();
    let numbers: Vec<f64> = tokens
        .iter()
        .filter_map(|token| match token.kind {
            TokenKind::Number(value) => Some(value),
            _ => None,
        })
        .collect();
    assert_eq!(
        numbers,
        vec![0.0, 1.5, 0.5, 1000.0, 0.015, 255.0, 5.0, 15.0]
    );
}

#[test]
fn lexer_strings_and_escapes() {
    let tokens = tokenize(r#""a\n\x41\u0042" 'it\'s' "\\" "\0""#, "test.js").unwrap();
    let strings: Vec<String> = tokens
        .iter()
        .filter_map(|token| match &token.kind {
            TokenKind::String(value) => Some(value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        strings,
        vec![
            "a\nAB".to_string(),
            "it's".to_string(),
            "\\".to_string(),
            "\0".to_string()
        ]
    );
}

#[test]
fn lexer_comments_and_line_tracking() {
    let tokens = tokenize("// line\n1 /* block\ncomment */ + 2", "test.js").unwrap();
    let kinds: Vec<&TokenKind> = tokens.iter().map(|token| &token.kind).collect();
    assert_eq!(
        kinds,
        vec![
            &TokenKind::Number(1.0),
            &TokenKind::Punct(Punct::Plus),
            &TokenKind::Number(2.0),
            &TokenKind::Eof,
        ]
    );
    assert_eq!(tokens[0].line, 2);
    assert_eq!(tokens[1].line, 3);
    assert_eq!(tokens[1].column, 12);
}

#[test]
fn lexer_errors_have_positions() {
    let error = tokenize("let s = 'unterminated", "lex.js").unwrap_err();
    assert!(
        matches!(&error, JsError::Syntax { message, filename, line, column }
            if message.contains("unterminated string") && filename == "lex.js" && *line == 1 && *column == 9),
        "unexpected error: {error}"
    );

    let error = tokenize("/* open", "lex.js").unwrap_err();
    assert!(
        matches!(&error, JsError::Syntax { message, line, column, .. }
            if message.contains("unterminated block comment") && *line == 1 && *column == 1),
        "unexpected error: {error}"
    );

    let error = tokenize("0x", "lex.js").unwrap_err();
    assert!(
        matches!(&error, JsError::Syntax { message, .. } if message.contains("expected digits")),
        "unexpected error: {error}"
    );

    let error = tokenize("1e", "lex.js").unwrap_err();
    assert!(
        matches!(&error, JsError::Syntax { message, .. } if message.contains("exponent")),
        "unexpected error: {error}"
    );

    let error = tokenize("123abc", "lex.js").unwrap_err();
    assert!(
        matches!(&error, JsError::Syntax { message, .. } if message.contains("invalid numeric")),
        "unexpected error: {error}"
    );

    let error = tokenize("a @ b", "lex.js").unwrap_err();
    assert!(
        matches!(&error, JsError::Syntax { message, line, column, .. }
            if message.contains("unexpected character `@`") && *line == 1 && *column == 3),
        "unexpected error: {error}"
    );
}

#[test]
fn parser_accepts_supported_syntax() {
    let program = parse_program(
        "var a = 1, b = 2; let c = a + b * 3; const d = [1, , 3];\n\
         function f(x, y) { if (x) { return y; } else { return 0; } }\n\
         let g = (x) => x * 2; let h = x => { return x + 1; };\n\
         for (let i = 0; i < 3; i++) { while (false) { break; } }\n\
         try { throw new Error('x'); } catch (e) { console.log(e); }\n\
         let o = { a: 1, 'b': 2, 3: 4, c };",
        "ok.js",
    )
    .unwrap();
    assert!(!program.is_empty());
}

#[test]
fn parser_syntax_errors_report_line_and_column() {
    let error = syntax_error("let x = ;");
    assert!(
        matches!(&error, JsError::Syntax { message, line, column, .. }
            if message.contains("unexpected token") && *line == 1 && *column == 9),
        "unexpected error: {error}"
    );

    let error = syntax_error("let a = 1;\nlet b = ;");
    assert!(
        matches!(&error, JsError::Syntax { line, column, .. } if *line == 2 && *column == 9),
        "unexpected error: {error}"
    );

    assert_syntax_contains("if (true { }", "expected `)`");
    assert_syntax_contains("function f(1) {}", "expected binding pattern");
    assert_syntax_contains("let x = 1 let y = 2;", "expected `;`");
    assert_syntax_contains("let f = (a, b => a;", "expected `)`");
    assert_syntax_contains("x = = 2;", "unexpected token");
}

#[test]
fn automatic_semicolon_insertion() {
    let mut runtime = Runtime::new();
    let value = runtime
        .eval("let x = 1\nlet y = 2\nx + y", "asi.js")
        .unwrap();
    assert_eq!(value.as_number(), Some(3.0));

    let mut runtime = Runtime::new();
    let value = runtime
        .eval("function f() { return\n42; } typeof f()", "asi.js")
        .unwrap();
    assert_eq!(runtime.to_string(&value).unwrap(), "undefined");
}

#[test]
fn parser_context_errors() {
    assert_syntax_contains("return 1;", "`return` outside of a function");
    assert_syntax_contains("break;", "`break` outside of a loop");
    assert_syntax_contains("continue;", "`continue` outside of a loop");
    assert_syntax_contains("const x;", "missing initializer");
    assert_syntax_contains("1 = 2;", "invalid left-hand side");
    assert_syntax_contains("f() = 1;", "invalid left-hand side");
    assert_syntax_contains("++1;", "invalid left-hand side");
}

#[test]
fn unsupported_syntax_is_reported_cleanly() {
    assert_syntax_contains("import x from 'y';", "unsupported syntax: modules");
    assert_syntax_contains("export let x = 1;", "unsupported syntax: modules");
    assert_syntax_contains("with (x) {}", "unsupported syntax: with statements");
    assert_syntax_contains("debugger;", "unsupported syntax: debugger statements");
    assert_syntax_contains("enum E {}", "unsupported syntax: enum declarations");
    assert_syntax_contains(
        "let { [key]: value, ...rest } = obj;",
        "unsupported syntax: object rest with computed keys",
    );
    assert_syntax_contains("for await (let x of y) {}", "for await");
}
