#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;

use browser_js_scratch::{JsError, LoadedModule, Runtime, Value};

fn resolve_specifier(specifier: &str, importer: &str) -> String {
    if !specifier.starts_with('.') {
        return specifier.to_string();
    }
    let base = importer.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for segment in specifier.split('/') {
        match segment {
            "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn loader(
    files: &[(&str, &str)],
) -> impl FnMut(&str, &str) -> Result<LoadedModule, JsError> + 'static {
    let map: HashMap<String, String> = files
        .iter()
        .map(|(url, source)| ((*url).to_string(), (*source).to_string()))
        .collect();
    move |specifier, importer| {
        let url = resolve_specifier(specifier, importer);
        match map.get(&url) {
            Some(source) => Ok(LoadedModule {
                url,
                source: source.clone(),
            }),
            None => Err(JsError::runtime(
                "Error",
                format!("Cannot resolve module '{specifier}' from '{importer}'"),
            )),
        }
    }
}

fn module_text(runtime: &mut Runtime, value: &Value, key: &str) -> String {
    let property = runtime
        .get_property(value, key)
        .unwrap_or_else(|error| panic!("get_property({key}) failed: {error}"));
    runtime
        .to_string(&property)
        .unwrap_or_else(|error| panic!("to_string({key}) failed: {error}"))
}

fn module_number(runtime: &mut Runtime, value: &Value, key: &str) -> f64 {
    runtime
        .get_property(value, key)
        .unwrap_or_else(|error| panic!("get_property({key}) failed: {error}"))
        .as_number()
        .unwrap_or_else(|| panic!("{key} is not a number"))
}

#[test]
fn static_imports_exports_namespace_and_live_binding() {
    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[(
        "math.js",
        "export const pi = 3; \
         export function add(a, b) { return a + b; } \
         export default function (x) { return x * 2; } \
         export { pi as PI };",
    )]));
    let entry = "import double, { pi, add, PI } from './math.js'; \
                 import * as math from './math.js'; \
                 export const result = double(pi) + add(2, 3) + math.PI; \
                 export let counter = 0; \
                 export function bump() { counter++; return counter; }";
    let namespace = runtime.eval_module(entry, "entry.js").unwrap();
    assert_eq!(module_number(&mut runtime, &namespace, "result"), 14.0);
    assert_eq!(module_number(&mut runtime, &namespace, "counter"), 0.0);
    let bump = runtime.get_property(&namespace, "bump").unwrap();
    runtime.call(&bump, &Value::Undefined, &[]).unwrap();
    runtime.call(&bump, &Value::Undefined, &[]).unwrap();
    assert_eq!(module_number(&mut runtime, &namespace, "counter"), 2.0);
}

#[test]
fn export_star_reexports_and_import_meta_url() {
    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[
        (
            "a.js",
            "export const x = 1; export const y = 2; export default 'A';",
        ),
        (
            "b.js",
            "export * from './a.js'; \
             export { x as renamed } from './a.js'; \
             export const url = import.meta.url;",
        ),
        (
            "entry.js",
            "import { x, y, renamed, url } from './b.js'; \
             import def from './a.js'; \
             export const summary = [x, y, renamed, def, url].join('|');",
        ),
    ]));
    let namespace = runtime
        .eval_module(
            "import { summary } from './entry.js'; export { summary };",
            "host-entry.js",
        )
        .unwrap();
    assert_eq!(
        module_text(&mut runtime, &namespace, "summary"),
        "1|2|1|A|b.js"
    );
    let star = runtime
        .eval_module("export * from './b.js';", "star2.js")
        .unwrap();
    assert_eq!(module_number(&mut runtime, &star, "x"), 1.0);
    assert_eq!(module_number(&mut runtime, &star, "y"), 2.0);
    assert_eq!(module_number(&mut runtime, &star, "renamed"), 1.0);
    assert!(
        runtime
            .get_property(&star, "default")
            .unwrap()
            .is_undefined()
    );
}

#[test]
fn export_star_as_namespace() {
    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[
        ("c.js", "export const hidden = 1; export const shown = 2;"),
        (
            "d.js",
            "export * as ns from './c.js'; export const answer = 42;",
        ),
    ]));
    let namespace = runtime
        .eval_module(
            "import { ns, answer } from './d.js'; export { ns, answer };",
            "entry.js",
        )
        .unwrap();
    assert_eq!(module_number(&mut runtime, &namespace, "answer"), 42.0);
    let ns = runtime.get_property(&namespace, "ns").unwrap();
    assert_eq!(module_number(&mut runtime, &ns, "shown"), 2.0);
    assert_eq!(module_number(&mut runtime, &ns, "hidden"), 1.0);
}

#[test]
fn dynamic_import_from_script_and_module() {
    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[("value.js", "export const value = 10;")]));
    runtime
        .eval(
            "import('./value.js').then(ns => { globalThis.__dyn = ns.value; }, error => { globalThis.__err = String(error); });",
            "host.js",
        )
        .unwrap();
    runtime.drain_microtasks().unwrap();
    assert_eq!(
        runtime.eval("__dyn", "host.js").unwrap().as_number(),
        Some(10.0)
    );
    assert!(runtime.eval("typeof __err", "host.js").unwrap().as_str() == Some("undefined"));

    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[("value.js", "export const value = 10;")]));
    let namespace = runtime
        .eval_module(
            "export let loaded = 0; \
             import('./value.js').then(ns => { loaded = ns.value; });",
            "main.js",
        )
        .unwrap();
    runtime.drain_microtasks().unwrap();
    assert_eq!(module_number(&mut runtime, &namespace, "loaded"), 10.0);
}

#[test]
fn module_scope_is_isolated_from_global_scope() {
    let mut runtime = Runtime::new();
    let namespace = runtime
        .eval_module(
            "var secret = 5; export const read = () => secret;",
            "isolated.js",
        )
        .unwrap();
    assert_eq!(
        runtime.eval("typeof secret", "host.js").unwrap().as_str(),
        Some("undefined")
    );
    let read = runtime.get_property(&namespace, "read").unwrap();
    let value = runtime.call(&read, &Value::Undefined, &[]).unwrap();
    assert_eq!(value.as_number(), Some(5.0));
}

#[test]
fn module_loader_and_circular_dependency_errors() {
    let mut runtime = Runtime::new();
    let error = runtime
        .eval_module("import './missing.js';", "entry.js")
        .unwrap_err();
    assert!(error.to_string().contains("No module loader"), "{error}");

    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[
        ("a.js", "import './b.js'; export const a = 1;"),
        ("b.js", "import './a.js'; export const b = 2;"),
    ]));
    let error = runtime
        .eval_module("import './a.js'; export const x = 1;", "a.js")
        .unwrap_err();
    assert!(
        error.to_string().contains("Circular module dependency"),
        "{error}"
    );

    let mut runtime = Runtime::new();
    runtime.set_module_loader(loader(&[("known.js", "export const ok = 1;")]));
    let error = runtime
        .eval_module("import './unknown.js';", "entry.js")
        .unwrap_err();
    assert!(
        error.to_string().contains("Cannot resolve module"),
        "{error}"
    );
}
