#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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

fn assert_text(source: &str, expected: &str) {
    assert_eq!(text(source), expected, "source: {source}");
}

fn assert_number(source: &str, expected: f64) {
    let actual = number(source);
    assert!(
        actual == expected || (actual - expected).abs() < 1e-9,
        "{source}: expected {expected}, got {actual}"
    );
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
fn array_buffer_length_slice_is_view_and_transfer() {
    assert_number("new ArrayBuffer(8).byteLength", 8.0);
    assert_text(
        "let b = new ArrayBuffer(8); \
         let u = new Uint8Array(b); \
         for (let i = 0; i < 8; i++) u[i] = i + 1; \
         let s = b.slice(2, 5); \
         let su = new Uint8Array(s); \
         [b.byteLength, s.byteLength, su[0], su[1], su[2], ArrayBuffer.isView(u), ArrayBuffer.isView(b)].join(',');",
        "8,3,3,4,5,true,false",
    );
    assert_text(
        "let b = new ArrayBuffer(4); \
         let u = new Uint8Array(b); \
         u[0] = 9; \
         let moved = b.transfer(6); \
         let mu = new Uint8Array(moved); \
         [b.byteLength, moved.byteLength, mu[0], u.length, u[0], u.byteLength].join(',');",
        "0,6,9,0,,0",
    );
}

#[test]
fn typed_array_constructors_and_conversions() {
    assert_text(
        "let a = new Uint8Array([1, 2, 300]); \
         let b = new Int8Array(2); b[0] = 200; b[1] = -1; \
         let c = new Uint16Array(new Uint8Array([1, 2, 3, 4]).buffer); \
         let d = new Int32Array([-1, 7]); \
         let e = new Float32Array([1.5, -2.25]); \
         let f = new Float64Array([Math.PI]); \
         let g = new Uint8ClampedArray([-5, 2.5, 3.5, 300]); \
         [a.length, a[2], b[0], b[1], c.length, c[0], d[0], d[1], e[0], e[1], f[0].toFixed(4), g[0], g[1], g[2], g[3]].join(',');",
        "3,44,-56,-1,2,513,-1,7,1.5,-2.25,3.1416,0,2,4,255",
    );
    assert_text(
        "let source = { *[Symbol.iterator]() { yield 4; yield 5; } }; \
         let a = new Uint8Array(source); \
         let b = Uint8Array.from([1, 2], x => x * 3); \
         let c = Uint8Array.of(7, 8); \
         [a.join('-'), b.join('-'), c.join('-'), Uint8Array.BYTES_PER_ELEMENT, Uint16Array.BYTES_PER_ELEMENT, Float64Array.BYTES_PER_ELEMENT].join('|');",
        "4-5|3-6|7-8|1|2|8",
    );
}

#[test]
fn typed_array_views_share_buffers_and_support_methods() {
    assert_text(
        "let buffer = new ArrayBuffer(8); \
         let full = new Uint8Array(buffer); \
         let sub = new Uint8Array(buffer, 2, 3); \
         full.set([1, 2, 3, 4, 5, 6, 7, 8]); \
         sub[1] = 40; \
         let copy = sub.slice(1); \
         copy[0] = 99; \
         let filled = new Uint8Array(4); filled.fill(7, 1, 3); \
         [sub.length, sub.byteLength, sub.byteOffset, full[3], sub[1], copy[0], filled.join('')].join(',');",
        "3,3,2,40,40,99,0770",
    );
    assert_text(
        "let a = new Uint8Array([10, 20, 30, 40]); \
         let b = a.subarray(1, 3); \
         let out = [a.at(0), a.at(-1), a.indexOf(30), a.includes(20), [...a.keys()].join('-'), [...b.values()].join('-'), a.map(x => x / 10).join('-'), a.filter(x => x > 15).join('-')]; \
         out.join('|');",
        "10|40|2|true|0-1-2-3|20-30|1-2-3-4|20-30-40",
    );
    assert_text(
        "let a = new Uint8Array([1, 2]); \
         let out = []; \
         for (let value of a) out.push(value); \
         a.forEach((value, index) => out.push(value + index)); \
         out.join(',');",
        "1,2,1,3",
    );
    assert_eq!(
        error_name("let a = new Uint8Array(2); a.set([1, 2, 3]);"),
        "RangeError"
    );
}

#[test]
fn typed_array_buffer_survives_gc_and_views_track_shared_bytes() {
    let mut runtime = Runtime::new();
    runtime
        .eval(
            "var view = new Uint16Array([100, 200, 300]); \
             var sub = view.subarray(1);",
            "gc.js",
        )
        .unwrap();
    runtime.collect_garbage();
    let value = runtime
        .eval("sub[0] + view.byteLength + sub.byteOffset", "gc.js")
        .unwrap();
    assert_eq!(value.as_number(), Some(208.0));
}

#[test]
fn data_view_reads_and_writes_with_endianness() {
    assert_text(
        "let buffer = new ArrayBuffer(24); \
         let view = new DataView(buffer, 2, 20); \
         view.setInt8(0, -2); \
         view.setUint8(1, 255); \
         view.setInt16(2, 0x1234, false); \
         view.setUint16(4, 0x1234, true); \
         view.setInt32(6, -100000, true); \
         view.setUint32(10, 0xDEADBEEF, false); \
         view.setFloat32(14, 1.5, true); \
         view.setFloat64(2, 3.25, true); \
         let bytes = new Uint8Array(buffer); \
         [view.byteOffset, view.byteLength, view.buffer === buffer, view.getInt8(0), view.getUint8(1), view.getFloat64(2, true), view.getUint32(10, false).toString(16), bytes[0], bytes[1]].join(',');",
        "2,20,true,-2,255,3.25,deadbeef,0,0",
    );
    assert_text(
        "let view = new DataView(new ArrayBuffer(16)); \
         view.setInt16(0, 0x1234, false); \
         view.setUint16(2, 0x1234, true); \
         view.setInt32(4, -123456, false); \
         view.setFloat32(8, -0.5, false); \
         [view.getInt16(0, false), view.getInt16(0, true), view.getUint16(2, true), view.getUint16(2, false), view.getInt32(4, false), view.getFloat32(8, false)].join(',');",
        "4660,13330,4660,13330,-123456,-0.5",
    );
    assert_eq!(
        error_name("new DataView(new ArrayBuffer(2)).getInt32(0)"),
        "RangeError"
    );
}

#[test]
fn text_encoder_and_decoder_utf8_round_trip() {
    assert_text(
        "let encoder = new TextEncoder(); \
         let decoder = new TextDecoder(); \
         let bytes = encoder.encode('héllo 🌍'); \
         [encoder.encoding, bytes.length, bytes[1], bytes[2], decoder.encoding, decoder.decode(bytes)].join('|');",
        "utf-8|11|195|169|utf-8|héllo 🌍",
    );
    assert_text(
        "let encoder = new TextEncoder(); \
         let dest = new Uint8Array(4); \
         let first = encoder.encodeInto('aé', dest); \
         let second = encoder.encodeInto('é', dest.subarray(1)); \
         [first.read, first.written, dest[0], dest[1], dest[2], second.read, second.written].join(',');",
        "2,3,97,195,169,1,2",
    );
}

#[test]
fn text_decoder_options_bom_fatal_and_streaming() {
    assert_text(
        "let withBom = new Uint8Array([0xEF, 0xBB, 0xBF, 0x61]); \
         let normal = new TextDecoder().decode(withBom); \
         let ignoring = new TextDecoder('utf-8', { ignoreBOM: true }).decode(withBom); \
         [normal, ignoring, normal.length, ignoring.length].join('|');",
        "a|\u{feff}a|1|2",
    );
    assert_eq!(
        error_name(
            "new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xC3, 0x28]))"
        ),
        "TypeError"
    );
    assert_text(
        "let decoder = new TextDecoder(); \
         let full = new TextEncoder().encode('€'); \
         let first = decoder.decode(full.subarray(0, 2), { stream: true }); \
         let second = decoder.decode(full.subarray(2), { stream: false }); \
         [first.length, second].join('|');",
        "0|€",
    );
    assert_eq!(error_name("new TextDecoder('latin-1')"), "RangeError");
}
