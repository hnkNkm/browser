# browser-js-scratch

A scratch-built JavaScript engine for the browser project. It is a standalone,
pure-Rust, `#![forbid(unsafe_code)]` crate with no external dependencies. The
browser continues to use QuickJS; this crate is not wired into the workspace or
the `JsEngine` trait yet.

* **Milestone 1:** lexer/parser/compiler/stack VM, closures, prototypes,
  exceptions, mark-sweep GC, core built-ins.
* **Milestone 2:** ES2015+ core (classes, destructuring, spread, templates,
  `for...of`, Map/Set, Symbol, Date, RegExp subset, strict mode, descriptors and
  accessors), Promises + microtasks, timers, host GC root table, runtime stack
  traces, `Function` constructor.
* **Milestone 3:** generators (`function*`/`yield`, `next`/`return`/`throw`),
  `async`/`await` with Promise integration, optional chaining (`?.`), nullish
  coalescing (`??`), `for...in`, object rest/spread, public class fields,
  `new.target`, tagged templates, and async methods/arrows.
* **Milestone 4:** binary/web-platform essentials — `ArrayBuffer`, typed arrays,
  `DataView`, `TextEncoder`/`TextDecoder`, `Promise.all`/`allSettled`/`race`/
  `any`, arbitrary thenable adoption, unhandled-rejection tracking,
  `setInterval`/`clearInterval`, `WeakMap`/`WeakSet`, `Symbol.for`/`keyFor`,
  `Proxy`/`Reflect`, array/string extras, and ES modules (`import`/`export`,
  `import.meta.url`, dynamic `import()`, host module loader).
* **Milestone 5:** modern compatibility — regex backreferences, lookaround,
  named capture groups/`groups`, `d`/`s`/`u`/`y` flags and `$<name>` replace;
  async generators, `for await...of` and `yield*`; BigInt (signed 128-bit
  range); private class fields/methods and static blocks; `Symbol.toPrimitive`/
  `Symbol.hasInstance`/`Symbol.toStringTag`; `Error.stack`; and Date local-time
  getters/setters/timezone offset.

## Quick start

```sh
# Run a file, an expression, or stdin
cargo run --bin rsjs -- script.js
cargo run --bin rsjs -- -e 'console.log(1 + 2 * 3)'
cargo run --bin rsjs -- -

# Format, lint and test (standalone crate, use an isolated target dir)
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The crate declares an empty `[workspace]` table so it does not need to be
added to the repository root `Cargo.toml`.

```rust
use browser_js_scratch::{Runtime, Value};

let mut runtime = Runtime::new();
runtime.set_print(|line| println!("{line}"));
let value = runtime.eval("1 + 2 * 3", "example.js").unwrap();
assert_eq!(value.as_number(), Some(7.0));

// Promise jobs and timers are driven explicitly by the embedder.
runtime.eval("Promise.resolve(1).then(v => console.log(v));", "p.js").unwrap();
runtime.drain_microtasks().unwrap();
```

## Architecture

```
source ──► lexer ──► parser ──► AST ──► compiler ──► Chunk/FunctionProto (+ locations)
                                                        │
                                     Runtime::eval ──► VM (iterative frames, stack)
                                                        │
                    Heap (mark-sweep arena) + builtins + microtasks + timers
```

| Module | Responsibility |
| --- | --- |
| `src/lexer.rs` | Hand-written lexer. Tokens carry byte `Span`s plus one-based line/column. Numbers (decimal, `.5`, exponents, `0x`, `0b`, `0o`), BigInt literals (`123n`, prefixed `0xffn`/`0b101n`/`0o77n`), strings with escapes (`\n`, `\xHH`, `\uHHHH`, surrogate pairs, continuations), template literals (cooked quasis + embedded expression source), regex literals (context-sensitive `/` vs division), private names (`#x`), identifiers, keywords, all operators/punctuators, comments. |
| `src/ast.rs` | Statement/expression/pattern/class AST plus `Module` metadata (imports/exports/export-all); every `Stmt` and `Expr` carries a `Span` with line/column for runtime diagnostics. |
| `src/parser.rs` | Recursive-descent parser: ES2015+ syntax listed below, module declarations (`parse_module`), dynamic `import()` and `import.meta`, `async function*`, `for await...of`, `yield*`, private member names (`#x` mangled per class), static initialization blocks, BigInt literals, operator precedence, arrow lookahead, cover grammar for destructuring assignment, ASI, contextual `get`/`set`/`static`/`of`, label validation. Unsupported constructs produce `JsError::Syntax` with filename/line/column. |
| `src/bytecode.rs` | Stack-machine instruction set (`Op`), per-instruction `Location` table, constant pool, nested `FunctionProto` (params, class/strict/async/generator flags). |
| `src/compiler.rs` | AST to bytecode: `compile_program`/`compile_module`, function/`var` hoisting, parameter prologue (defaults/rest/destructuring), block/for/for-in/for-of/for-await scopes, per-iteration `let` via `CloneEnv`, `try`/`catch`/`finally` (inline finally copies on exit paths), `switch`, labeled loops, classes/`super`/fields/private members/static blocks, descriptors/accessors, templates/tagged templates, spread/rest, optional chains, nullish coalescing, `yield`/`yield*`/`await`, `new.target`, `import.meta`/dynamic import, BigInt constants, strict-mode directives. |
| `src/heap.rs` | Object arena and mark-and-sweep collector. Objects carry ordered property descriptors (data or accessor + writable/enumerable/configurable), prototype links, and kind payloads (array, function, native, bound function, environment, promise, promise resolver, generator/async-generator with request queue, async resume, map, set, weak map/set, iterator, regexp, date, array buffer, typed array, data view, proxy, text decoder). Typed array/DataView payloads reference their shared `ArrayBuffer` object; buffer bytes live in `Rc<RefCell<Vec<u8>>>` and are released when the buffer object is swept. |
| `src/value.rs` | `Value` enum (including symbols and `BigInt(i128)`), `ObjId`, `PropKey` (string/symbol), conversions and equality. |
| `src/vm.rs` | Iterative frame-stack VM, property/prototype/accessor operations (including typed-array indexed access, Proxy traps and private-member missing-read checks), `super`, classes, calls/constructors/bound functions, `Symbol.toPrimitive`/`Symbol.hasInstance` hooks, BigInt arithmetic/comparison/bitwise/shift rules, conversions, exceptions/handler unwinding with stack-trace capture and `Error.stack`, Promise state machine/thenable adoption/microtask queue, sync/async generator frame snapshots, request queues and resumption, ES module linking/evaluation and dynamic import, timers/intervals, GC roots, `Function` constructor evaluation. |
| `src/regex.rs` | Backtracking regex engine: literals, `.`, anchors, classes, escapes (`\n`, `\xHH`, `\uHHHH`, `\u{...}`), capturing/named/non-capturing groups, alternation, greedy/lazy quantifiers, backreferences (`\1`, `\k<name>`), lookahead/lookbehind, flags `g`/`i`/`m`/`s`/`u`/`y`/`d`; Unicode property escapes are rejected cleanly. |
| `src/builtins/` | `mod.rs` (Object/Function/Array/String/Number/Boolean/Symbol/Error/Function constructor/Math/JSON/console/globals), `bigint.rs` (BigInt constructor, `asIntN`/`asUintN`, prototype), `binary.rs` (ArrayBuffer, typed arrays, DataView, TextEncoder/TextDecoder), `collections.rs` (iterators, Map, Set), `date_regexp.rs` (Date with local/UTC getters and setters, RegExp exec/test/escape), `generator.rs` (sync and async generator prototypes), `promise.rs` (Promise combinators, queueMicrotask, timers/intervals), `proxy.rs` (Proxy/Reflect), `weak.rs` (WeakMap/WeakSet). |
| `src/runtime.rs` | Public `Runtime`/`Engine` API: eval, `eval_module`, module loader hook, host functions + `CallContext`, GC root table, microtask/timer draining, unhandled-rejection tracking, property access, stats. |
| `src/bin/rsjs.rs` | CLI driver. |

### Execution model

* **Bytecode VM.** A single dispatch loop (`run_until`) owns an explicit
  `Vec<Frame>` stack; JavaScript-to-JavaScript calls push a frame without
  consuming Rust stack. Native-to-JavaScript re-entry (built-ins, host calls)
  uses a nested loop with its own depth guard.
* **Values.** `undefined`, `null`, booleans, IEEE-754 numbers, immutable
  reference-counted strings, symbols, BigInts (signed 128-bit range), and heap
  object handles. Every object has a prototype link and an ordered property
  list.
* **BigInt.** BigInt literals (`123n`, `0xffn`, `0b101n`, `0o77n`) and
  `BigInt(...)` conversions produce `Value::BigInt(i128)`. Arithmetic, bitwise
  and shift operators require both operands to be BigInt and use checked
  arithmetic (overflow raises `RangeError`; division/modulo by zero raises
  `RangeError`). Mixed BigInt/Number arithmetic throws `TypeError`; relational
  and abstract-equality comparisons follow the mathematical BigInt/Number
  rules while strict equality distinguishes types. `BigInt.asIntN`/`asUintN`,
  `toString(radix)`, property-key conversion, template/string conversion,
  `Number(bigint)`, `typeof === "bigint"` and JSON `TypeError` are implemented.
* **Binary data.** `ArrayBuffer` owns `Rc<RefCell<Vec<u8>>>` bytes plus a
  detach flag. Typed arrays and `DataView` are views storing the buffer object
  id, byte offset and element/byte length; indexed reads/writes are intercepted
  by the VM property operations and convert to the element type (including
  `Uint8ClampedArray` half-to-even rounding). `subarray` shares the buffer;
  `slice` copies. `ArrayBuffer.prototype.transfer` detaches the source (old
  views report length 0 and ignored writes) and returns a new buffer. GC traces
  view → buffer references and releases buffer bytes when the buffer object is
  swept.
* **Proxy and reflection.** Proxy objects store a target and handler; the VM
  dispatches `get`, `set`, `has`, `deleteProperty`, `ownKeys`, `apply` and
  `construct` traps (with `Proxy.revocable`), forwarding to the target when a
  trap is absent. `Reflect` exposes `get`, `set`, `has`, `deleteProperty`,
  `ownKeys`, `apply`, `construct`, `getPrototypeOf` and `setPrototypeOf`.
  `WeakMap`/`WeakSet` accept object keys only and use documented conservative
  GC semantics.
* **Properties and accessors.** Each own property stores a data value or a
  getter/setter pair plus `writable`/`enumerable`/`configurable` flags.
  Lookup invokes getters with the original receiver; assignment walks the
  prototype chain for setters/non-writable data, creates own data properties,
  and raises `TypeError` for strict-mode failures. `Object.defineProperty`
  enforces the standard non-configurable/non-writable constraints.
* **Environments and closures.** Environments are heap objects with parent
  links, name bindings (`mutable`, `initialized`) and an optional `this` value.
  `let`/`const` use block environments and a temporal dead zone; `var` and
  function declarations hoist to the nearest function/script environment.
  `for (let ...)` clones the loop environment before the update expression so
  closures capture per-iteration bindings; `for-of` creates a fresh environment
  per iteration.
* **Classes.** Class declarations/expressions compile to a constructor closure
  plus prototype methods. `extends` links the prototype chain and the
  constructor's own `[[Prototype]]` for static inheritance; `super(...)` and
  `super.prop` use the function's home object. Methods/getters/setters are
  non-enumerable. Class constructors cannot be called without `new`. Public
  instance fields are initialized at the start of a base constructor (or after
  the direct `super(...)` call in a derived constructor); static fields are
  installed after methods. Private fields/methods/getters/setters (`#name`) are
  mangled per class by the parser into hidden property keys: instance private
  fields are installed as own properties, private methods/accessors live on the
  class prototype (or constructor for `static #m`), and missing private reads
  throw `TypeError`. `static { ... }` blocks compile to a function invoked with
  the class constructor as `this`, in source order with static fields; the
  class name binding is initialized before static elements run.
* **Generators and async functions.** Calling a generator function captures
  the function environment and returns a generator object without executing the
  body. Each `next`/`return`/`throw` resumes a saved `FrameSnapshot` (chunk, IP,
  environment, handlers, operand stack) on the shared VM frame stack; `yield`
  suspends and stores the snapshot back into the generator object. Calling an
  async function runs its body synchronously until the first `await` or return
  and returns a native Promise. `await` suspends an async frame and registers
  internal resume callables on the awaited Promise (or schedules a microtask
  for non-Promise values); resumed rejections are thrown into the frame, so
  `try`/`catch` works across `await`. Uncaught async throws reject the returned
  Promise. Suspended snapshots are traced by the GC. Async generators use the
  same snapshot mechanism with an `async_generator_proto`, a FIFO request queue
  for `next`/`return`/`throw`, and Promise-valued results; `yield` resolves the
  active request Promise, `await` suspends the generator frame through the
  async-resume path, and queued requests are drained in microtasks. `for
  await...of` obtains `Symbol.asyncIterator` (falling back to the sync
  iterator), awaits each `next()` result, and supports break/continue/labels.
  `yield*` delegates to sync iterables in sync generators and to async/sync
  iterables in async generators.
* **ES modules.** `Runtime::eval_module` parses an entry module (always strict)
  and recursively loads dependencies through the host callback installed with
  `Runtime::set_module_loader` (`specifier, importer_url → LoadedModule { url,
  source }`). Dependencies evaluate once in depth-first order and are cached by
  resolved URL; circular dependencies are rejected with an error. Each module
  runs in its own environment whose parent is the global environment, with an
  internal binding backing `import.meta.url`. Named/default imports are
  copied after dependency evaluation; the module namespace object exposes
  exports through getter properties that read the module environment live, and
  `export * from` entries forward to the dependency namespace. Dynamic
  `import(specifier)` compiles to an opcode that queues a microtask, loads and
  evaluates the module, and settles a Promise with the namespace object (or
  rejects with an error value).
* **Exceptions.** `throw` and engine errors create JavaScript error objects.
  `try`/`catch` handlers live on frames; `try`/`finally` runs the finally body
  on normal, thrown, `return`, `break` and `continue` exits (with the finally
  body inlined per exit path, so abrupt completions inside `finally` override
  the pending completion). Uncaught values become `JsError::Runtime` with
  `name`, `message`, `filename`, `line`, `column` and a `Vec<StackFrame>` stack
  trace (innermost first). Host errors are fatal and not catchable in JS.
  Error objects have an own writable `stack` string formatted as
  `Name: message` followed by `at function (filename:line:column)` frames;
  `Error.prototype.stack` is an empty string.
* **Symbols and conversion hooks.** `Symbol.toPrimitive` is consulted before
  `valueOf`/`toString` with `"string"`, `"number"` or `"default"` hints (templates
  and `String()` use `"string"`, unary arithmetic `"number"`, binary `+` and
  loose equality `"default"`). `Symbol.hasInstance` is invoked by `instanceof`;
  `Symbol.toStringTag` customizes `Object.prototype.toString`.
* **Regular expressions.** Backtracking engine with capturing/named groups,
  backreferences (`\1`, `\k<name>`), lookahead/lookbehind, greedy/lazy
  quantifiers, character classes and `\x`/`\u`/`\u{...}` escapes. Flags: `g`
  (global), `i` (ignore case), `m` (multiline), `s` (dotAll), `u` (Unicode
  scalar mode/code-point escapes), `y` (sticky + `lastIndex`), `d` (indices).
  Match arrays carry `index`, `input`, `groups` (named captures), and
  `indices`/`indices.groups` when `d` is set. `String.replace` expands
  `$$`, `$&`, `` $` ``, `$'`, `$1`–`$99` and `$<name>`; `matchAll` returns an
  iterator of full match arrays. `RegExp.escape` escapes regex metacharacters.
* **Date.** UTC timestamp storage with UTC getters/setters and local-time
  getters/setters. Local offset is resolved once per process from the host
  `date +%z` command (or `TZ=UTC`/`GMT`), `getTimezoneOffset` returns
  `UTC - local` minutes (NaN for invalid dates), and component setters normalize
  overflow while keeping the timestamp UTC-based. The multi-argument `Date(...)`
  constructor and `Date.UTC` use UTC components.
* **Garbage collection.** Arena with a free list and precise mark-and-sweep.
  Collection runs at bytecode safe points when live allocations reach a
  threshold (starts at 1024, adapts to `2 × live`). Roots: operand stack, frames
  (environments, handler environments, construction receivers), global
  environment, completion value, built-in prototypes, typed-array/DataView
  buffers, proxy targets/handlers, weak collection entries (conservative),
  module cache environments/namespaces, microtask jobs, timers, unhandled
  rejection reasons, and the host root table. Cycles are collected. Collection
  is paused while a native function executes, so values held only in Rust
  locals inside built-ins or host callbacks stay valid.
* **Host root table.** `Runtime::eval` automatically pins any object it returns
  (`Value::Object`) in the root table so host-held handles survive later
  evaluations and GC runs. Use `Runtime::release_value` when finished,
  `Runtime::root_value` to pin an object obtained elsewhere,
  `Runtime::clear_roots` to drop all pins, and `Runtime::rooted_count`/
  `HeapStats::rooted_objects` to observe it. Primitives are not pinned.
* **Promises and microtasks.** Promises have pending/fulfilled/rejected state
  and reaction lists. `then`/`catch`/`finally`, `Promise.all`/`allSettled`/
  `race`/`any`, resolvers, adoption of native Promises and arbitrary thenables
  (duck-typed `then` methods, invoked asynchronously in a microtask),
  async/await continuations, and `queueMicrotask` enqueue jobs on the VM
  microtask queue. Rejections without a rejection handler are recorded in the
  VM's unhandled list; attaching a handler removes the entry. The host API is
  `Runtime::unhandled_rejections`, `take_unhandled_rejections` and
  `clear_unhandled_rejections`. `Runtime::drain_microtasks` runs jobs in FIFO
  order and returns the number executed (or the error thrown by a job;
  remaining jobs stay queued). `Runtime::eval` does not drain automatically.
* **Timers.** `setTimeout`/`clearTimeout` and `setInterval`/`clearInterval`
  schedule callbacks on a VM timer queue using wall-clock due times. Intervals
  reinsert themselves with a minimum 1 ms delay before invoking the callback so
  a single `run_timers` pass cannot spin forever; callbacks can clear their own
  interval. `Runtime::run_timers` runs due timers in `(due, id)` order and
  drains microtasks after each callback; `Runtime::has_pending_work` and
  `Runtime::next_timer_delay_ms` expose the queue for an embedder event loop.
  `Runtime::schedule_timer`/`schedule_interval`/`cancel_timer` provide the same
  hooks from Rust.
* **Strict mode.** `"use strict"` directives at script/function prologues and
  inheritance by nested functions are compiled into the chunk/function metadata.
  Strict frames: assignment to undeclared names throws `ReferenceError`; plain
  calls receive `this = undefined` (nullish receivers are not coerced to the
  global object); writes to non-writable properties, getter-only accessors and
  primitives throw `TypeError`; deleting non-configurable properties or
  identifiers throws `TypeError`.

## Supported language subset

### Syntax

* Declarations: `var`, `let`, `const`, destructuring patterns (object/array,
  defaults, array rest, nested, computed keys) in declarations, parameters and
  assignment; class declarations/expressions.
* Functions: declarations, expressions, arrow functions (expression/block
  bodies), `async` functions/arrows/methods, generator functions (`function*`,
  `yield` with optional operand, `yield*` delegation), async generator
  functions (`async function*`), default/rest/destructuring parameters,
  `arguments`, recursion, closures, `new` with `prototype`/`constructor`,
  `new.target`, `Function.prototype.bind`, `Function` constructor.
* Classes: `constructor`, methods, `static` methods, `async` methods, generator
  and async generator methods, public instance and static fields, private
  fields/methods/getters/setters (`#name`, static private supported), static
  initialization blocks (`static { ... }`), `extends`, `super(...)`,
  `super.prop`, `super[key]`, getters/setters, computed method names.
* Control flow: `if`/`else`, `while`, `do...while`, C-style `for` (including
  `for (;;)` and per-iteration `let`), `for...in`, `for...of` (with declaration
  or assignment target, destructuring), `for await...of` (in async functions
  and async generators), `break`/`continue` (labeled and unlabeled), blocks,
  `switch` (fallthrough/default), `throw`, `try`/`catch` (optional
  binding)/`finally`.
* Modules (via `Runtime::eval_module` and `parse_module`): `import "mod"`,
  default imports, named imports (`import { a, b as c } from "mod"`), namespace
  imports (`import * as ns from "mod"`), mixed default/named/namespace imports,
  `export const/let/var/function/class`, `export default` (expression,
  function or class), `export { a, b as c }`, re-exports
  (`export { a as b } from "mod"`, `export * from "mod"`,
  `export * as ns from "mod"`), `import.meta.url`, and dynamic `import(spec)`
  returning a Promise. Modules are always strict; classic scripts still reject
  static `import`/`export` declarations with a clean syntax error.
* Expressions: assignment (`=`, `+=`, `-=`, `*=`, `/=`, `%=`, `**=`, `&=`,
  `|=`, `^=`, `<<=`, `>>=`, `>>>=`), prefix/postfix `++`/`--`, ternary,
  `||`, `&&`, `??`, equality (`==`, `!=`, `===`, `!==`), relational (`<`,
  `<=`, `>`, `>=`, `in`, `instanceof`), arithmetic (`+`, `-`, `*`, `/`, `%`),
  `**` (right-associative), bitwise (`&`, `|`, `^`, `~`, `<<`, `>>`, `>>>`),
  unary `!`, `-`, `+`, `typeof`, `void`, `delete`, member access (`.name`,
  `#private`, `[expr]`), optional chaining (`?.name`, `?.[expr]`, `?.(args)`),
  calls (plain, method, computed, spread), `new` (with/without args, spread),
  array literals (holes, spread), object literals (identifier/string/number/
  computed keys, shorthand, methods, getters/setters, spread), object
  destructuring with rest, template literals (`${}`), tagged templates, regex
  literals, BigInt literals (`123n`, `0xffn`, `0b101n`, `0o77n`), dynamic
  `import()`, `import.meta`, comma expressions, `this`, `super`.
* Automatic semicolon insertion at line breaks, before `}`, and at EOF.
* Script completion value: `Runtime::eval` returns the value of the last
  evaluated expression statement (or `undefined`).

### Semantics notes

* Sloppy mode by default; `"use strict"` enables the strict behaviors above.
  Assignment to an undeclared name in sloppy mode creates a global binding.
* `+` uses `ToPrimitive`, string concatenation when either operand is a string,
  numeric addition otherwise. Template literals use `ToString` (symbols throw).
* `typeof` of an undeclared identifier is `"undefined"`; reading an undeclared
  identifier throws `ReferenceError`. `typeof` reports `"symbol"` and
  `"function"` for callable objects (including bound functions/resolvers).
* Property access on `null`/`undefined` throws `TypeError`; sloppy writes to
  primitives are ignored, strict writes throw.
* `instanceof` walks the prototype chain of the left operand and supports bound
  functions. `in` checks own properties, array indices/`length`, environment
  bindings and the prototype chain.
* `delete` removes configurable own properties; deleting an array element sets
  it to `undefined` (the array length is unchanged); `delete identifier`
  returns `false` in sloppy mode and throws `TypeError` in strict mode.

### Built-ins

* Globals: `undefined`, `NaN`, `Infinity`, `globalThis`, `print`, `isNaN`,
  `isFinite`, `parseInt`, `parseFloat`, `Object`, `Function`, `Array`, `String`,
  `Number`, `Boolean`, `Symbol`, `Math`, `JSON`, `console`, `Error`,
  `TypeError`, `ReferenceError`, `RangeError`, `SyntaxError`, `Map`, `Set`,
  `WeakMap`, `WeakSet`, `Date`, `RegExp`, `Promise`, `Proxy`, `Reflect`,
  `ArrayBuffer`, all nine typed-array constructors, `DataView`, `TextEncoder`,
  `TextDecoder`, `queueMicrotask`, `setTimeout`, `clearTimeout`, `setInterval`,
  `clearInterval`.
* `Object`: call/construct, `keys`, `values`, `entries`, `assign`, `create`
  (including property descriptors), `fromEntries`, `defineProperty`,
  `defineProperties`, `getOwnPropertyDescriptor`, `getOwnPropertyNames`,
  `getOwnPropertySymbols`, `getPrototypeOf`, `setPrototypeOf`,
  `prototype.toString`/`valueOf`/`hasOwnProperty`/`propertyIsEnumerable`/
  `isPrototypeOf`.
* `Function`: constructor (`new Function(params..., body)` compiled in global
  scope), `prototype.call`/`apply`/`bind`/`toString`.
* `Array`: call/construct, `isArray`, `from`, `of`, `length` (get/set), index
  access, `push`, `pop`, `shift`, `unshift`, `join`, `slice`, `indexOf`,
  `includes`, `concat`, `reverse`, `sort` (default lexicographic and
  comparator), `map`, `filter`, `forEach`, `reduce`, `find`, `findIndex`,
  `some`, `every`, `flat`, `flatMap`, `at`, `keys`, `values`, `entries`,
  `toString`, `[Symbol.iterator]`.
* `String`: `length`, index access, `charAt`, `charCodeAt`, `indexOf`,
  `includes`, `startsWith`, `endsWith`, `slice`, `substring`, `toUpperCase`,
  `toLowerCase`, `trim`, `repeat`, `padStart`, `padEnd`, `concat`,
  `replaceAll`, `split` (string or RegExp, captures included), `match`,
  `matchAll` (global RegExp), `search`, `replace` (string or RegExp, `$$`,
  `$&`, `` $` ``, `$'`, `$1`–`$99`, function replacer), `toString`, `valueOf`,
  `fromCharCode`, `[Symbol.iterator]`.
* `Number`: call/construct, `isNaN`, `isFinite`, `isInteger`,
  `prototype.toString(radix)`, `prototype.toFixed`, `prototype.valueOf`.
* `Boolean`: call/construct, `prototype.toString`, `prototype.valueOf`.
* `Symbol`: callable (not constructible), `Symbol.iterator`,
  `Symbol.toStringTag`, `prototype.toString`/`valueOf`; symbols usable as
  property keys; `String(Symbol(...))`/`symbol.toString()` return
  `Symbol(description)`.
* `Error` family: constructors, `name`/`message`, `Error.prototype.toString`.
* `Math`: `PI`, `E`, `abs`, `floor`, `ceil`, `round`, `trunc`, `sqrt`, `log`,
  `exp`, `sin`, `cos`, `pow`, `min`, `max`, `sign`.
* `JSON`: `stringify` (objects, arrays, primitives, string escaping, cycle
  detection, omission of `undefined`/functions/symbols, non-finite numbers as
  `null`, Date via ISO string, getters invoked) and `parse` (objects, arrays,
  strings with escapes, numbers, literals).
* `console`: `log`, `info`, `warn`, `error` (forward to the print callback,
  space-separated; `print` is an alias; symbols print as `Symbol(...)`).
* `Map` / `Set`: constructors from iterables, `size`, `get`/`set`/`add`,
  `has`, `delete`, `clear`, `forEach`, `keys`, `values`, `entries`,
  `[Symbol.iterator]`. Keys use SameValueZero (NaN equals NaN); objects compare
  by identity.
* Iterator protocol: arrays, strings, Map and Set have `[Symbol.iterator]`
  returning objects with `next()`; custom iterables are supported by `for...of`,
  spread, `Array.from`, `Map`/`Set` constructors and `Object.fromEntries`.
* `Date`: `new Date()`, `new Date(ms)`, `new Date(isoString)`,
  `new Date(y, m, d?, h?, min?, s?, ms?)` (UTC components); `Date.now`,
  `Date.parse`, `Date.UTC`; `getTime`/`valueOf`/`setTime`, `toISOString`/
  `toString`/`toUTCString`/`toJSON`; UTC getters/setters (`getUTC*`/`setUTC*`)
  and local-time getters/setters (`getFullYear`/`getMonth`/`getDate`/`getDay`/
  `getHours`/`getMinutes`/`getSeconds`/`getMilliseconds`/`set*`),
  `getTimezoneOffset` (NaN for invalid dates).
* `RegExp`: literals and constructor, `test`, `exec`, `toString`, `source`,
  `flags`, `global`, `ignoreCase`, `multiline`, `dotAll`, `unicode`, `sticky`,
  `hasIndices`, writable `lastIndex`; flags `g`, `i`, `m`, `s`, `u`, `y`, `d`;
  backreferences, named captures (`groups`), lookahead/lookbehind, `indices`;
  `RegExp.escape`; `String.prototype.match`/`matchAll`/`search`/`replace`/
  `replaceAll`/`split` with named-group replacement (`$<name>`), `$&`, `` $` ``,
  `$'`, `$1`–`$99`.
* `BigInt`: callable constructor (not constructible), `asIntN`, `asUintN`,
  `prototype.toString(radix)`, `prototype.valueOf`, BigInt literals and
  operators, comparisons with Number/String, property-key conversion.
* `Promise`: constructor with executor, `resolve`, `reject`, `all`,
  `allSettled`, `race`, `any`; `prototype.then`/`catch`/`finally`; native
  Promise and arbitrary thenable adoption; microtask scheduling for reactions;
  `queueMicrotask`. `AggregateError` for `Promise.any` is represented as an
  Error object with `name = "AggregateError"` and an `errors` array.
* `ArrayBuffer`/typed arrays/`DataView`: `ArrayBuffer` constructor,
  `byteLength`, `slice`, `transfer`, `ArrayBuffer.isView`; `Uint8Array`,
  `Int8Array`, `Uint8ClampedArray`, `Uint16Array`, `Int16Array`, `Uint32Array`,
  `Int32Array`, `Float32Array`, `Float64Array` with construction from
  length/array/buffer/iterable, indexed get/set, `length`/`byteLength`/
  `byteOffset`/`buffer`, `subarray`, `slice`, `set`, `fill`, `from`, `of`,
  `BYTES_PER_ELEMENT`, `join`, `toString`, `at`, `indexOf`, `includes`,
  `forEach`, `map`, `filter`, `reduce`, `some`, `every`, `reverse`, `keys`,
  `values`, `entries`, `[Symbol.iterator]`; `DataView` with
  `get`/`set` `Int8`/`Uint8`/`Int16`/`Uint16`/`Int32`/`Uint32`/`Float32`/
  `Float64` and explicit endianness.
* `TextEncoder` (`encoding`, `encode`, `encodeInto`) and `TextDecoder`
  (UTF-8 label handling, `encoding`/`fatal`/`ignoreBOM`, `decode` with
  `stream`, BOM stripping, fatal invalid-sequence errors).
* `WeakMap`/`WeakSet` with object-key enforcement and conservative GC
  semantics; `Symbol.for`/`Symbol.keyFor`; `Proxy` (`get`, `set`, `has`,
  `deleteProperty`, `ownKeys`, `apply`, `construct`, `Proxy.revocable`) and
  `Reflect` (`get`, `set`, `has`, `deleteProperty`, `ownKeys`, `apply`,
  `construct`, `getPrototypeOf`, `setPrototypeOf`).
* Generators: sync generator objects have `next(value)`, `return(value)`,
  `throw(value)` and `[Symbol.iterator]` returning themselves. Async generator
  objects have Promise-returning `next`/`return`/`throw` and
  `[Symbol.asyncIterator]`; their results are `{ value, done }` objects wrapped
  in Promises.

## Known limitations

* **Not implemented (clean `SyntaxError`s or missing globals):** `with`,
  `debugger`, `enum`, labeled `continue` targets that are not loops, `do`
  expressions, logical assignment (`&&=`/`||=`/`??=`), `eval`,
  `SharedArrayBuffer`/`Atomics`, BigInt typed arrays, `Intl`,
  `ArrayBuffer.prototype.transferToFixedLength`, WeakRef/FinalizationRegistry,
  and well-known symbols beyond `iterator`, `toStringTag`, `toPrimitive`,
  `hasInstance` and `asyncIterator`.
* **Generators and async iteration:** `generator.return()` and async
  generator `return()` complete immediately without running pending `finally`
  blocks; `generator.throw(value)` resumes at the suspended `yield` (so
  `try`/`catch` inside the generator works) and otherwise throws/rejects to the
  caller. A generator resumed while already executing throws `TypeError`.
  Async generator `yield value` does not await thenable `value` before
  resolving the request Promise; `yield*` forwards values but does not forward
  `next(sentValue)`/`throw`/`return` into the delegated iterator. `for...in`
  snapshots keys before the body runs; property additions/deletions during
  iteration are not reflected.
* **BigInt:** values are stored in a signed 128-bit integer (`i128`); results
  outside that range raise `RangeError` and oversized literals raise
  `SyntaxError`. Bitwise operations on negative values follow two's-complement
  semantics within the 128-bit range. BigInt typed arrays are absent.
* **Regular expressions:** Unicode property escapes (`\p{...}`) and named
  character escapes are rejected with `SyntaxError`; `u` mode treats input as
  Unicode scalar values (already the engine's representation) and enables
  `\u{...}` escapes but does not implement full Unicode case folding. Lookbehind
  matching tries start positions from the current position backwards (supports
  variable-length patterns with potential backtracking cost). Named duplicate
  group names are not rejected. `d` indices cover full match, numbered
  captures and named captures (`indices.groups`).
* **Classes/private members and symbols:** private names are mangled per class
  into hidden property keys; reads on objects that lack the private member
  throw `TypeError`, but brand checks on writes, `#x in obj`, and outer-class
  private access from nested classes are not fully enforced. Static blocks and
  static field initializers run with the class constructor as `this`; the
  class name binding is initialized before them. `Symbol.toPrimitive` supports
  `string`/`number`/`default` hints; `Symbol.hasInstance` and
  `Symbol.toStringTag` are honored.
* **Date local time:** the local timezone offset is queried once per process
  via `date +%z` (or `TZ=UTC`/`GMT`); changing `TZ` after first use is not
  observed. The multi-argument constructor and `Date.UTC` remain UTC-based while
  local getters/setters apply the offset; `Date.prototype.toString` still emits
  the UTC ISO form.
* **Async/await:** `await` adopts native Promises, arbitrary thenables and
  non-Promise values (non-thenables resolve through a microtask). There are no
  async stack traces or automatic microtask draining in `Runtime::eval` (the
  `rsjs` CLI drains microtasks after evaluation; timers still require
  `Runtime::run_timers`).
* **Binary data:** typed arrays and `DataView` use little-endian byte order for
  typed-array elements (host platforms in this project are little-endian);
  `DataView` honors its explicit endianness argument. `Uint8Array`/typed-array
  `set` and constructors accept arrays/typed arrays/iterables/array-like
  objects, but BigInt typed arrays and `SharedArrayBuffer` are absent.
  `TextEncoder.encodeInto` reports `read` as Unicode scalar count rather than
  UTF-16 code units; `TextDecoder` supports UTF-8 only (other labels throw
  `RangeError`) and implements basic BOM/stream/fatal handling.
* **Modules:** circular dependencies are rejected rather than partially
  initialized. Named/default imports are snapshots copied after dependency
  evaluation; module namespace objects and `export *` re-exports use getters
  that read the exporting module environment live. `export default` function/
  class declarations are compiled as const bindings rather than hoisted.
  Module resolution is delegated entirely to the host loader; there is no
  built-in URL resolver or JSON module support. `import.meta` exposes `url`
  only.
* **Proxy/Reflect and weak collections:** Proxy traps implemented: `get`, `set`,
  `has`, `deleteProperty`, `ownKeys`, `apply`, `construct` (plus
  `Proxy.revocable`). `getOwnPropertyDescriptor`, `defineProperty`,
  `getPrototypeOf`/`setPrototypeOf` traps and prototype invariants are not
  enforced; `Reflect` covers `get`, `set`, `has`, `deleteProperty`, `ownKeys`,
  `apply`, `construct`, `getPrototypeOf`, `setPrototypeOf` (the optional
  `receiver` argument to `Reflect.set` is ignored). `WeakMap`/`WeakSet` use
  conservative GC: entries keep keys and values alive while the collection is
  reachable.
* **Optional chaining / nullish / rest-spread:** optional chains cover member,
  computed and call access; optional `new` and `delete` edge cases are not
  special-cased. Object spread/rest copy own enumerable string properties
  (symbols are omitted; primitive sources are not boxed); object rest with
  computed keys is rejected with a syntax error. Class fields do not support
  computed names; derived-constructor field insertion looks for a direct
  top-level `super(...)` statement.
* **Promise:** unhandled rejections are tracked conservatively when a promise
  is rejected without a reaction attached; attaching a handler removes the
  entry. There is no async stack trace on rejections. `Runtime::eval` does not
  drain microtasks automatically.
* **RegExp is a documented subset:** literals, `.`, `^`, `$`, character classes
  (`[...]`, ranges, negation, `\d \D \w \W \s \S`), escapes, capturing and
  non-capturing groups, alternation, greedy/lazy `* + ? {m} {m,} {m,n}`,
  word boundaries `\b`/`\B`, flags `g`/`i`/`m`. Backreferences, lookahead/
  lookbehind, named groups, Unicode property escapes, `s`/`u`/`y`/`d` flags,
  and catastrophic-backtracking protection beyond a 200k-step cutoff are not
  supported. `String.prototype.replace` with a string search replaces only the
  first occurrence (use a global RegExp or `replaceAll`);
  `split` with a RegExp includes captures but has simplified zero-width match
  handling.
* **Date is UTC-only and partial:** getters return UTC components (`getHours`
  equals `getUTCHours`); parsing accepts `YYYY-MM-DD` and
  `YYYY-MM-DDTHH:mm:ss(.sss)?` with optional `Z`/`±HH:MM` offset, not the full
  ECMAScript date-time grammar; calling `Date()` as a function returns a Date
  object rather than a string (use `String(Date())` or `new Date()`).
* **Strict mode covers core runtime semantics**, not every syntax-level strict
  restriction: duplicate parameter names and legacy octal literals are not
  rejected; `delete identifier` is a runtime `TypeError` rather than a parse
  error; `with` is unsupported everywhere.
* **Classes:** no private members/static blocks; `super()` may be called more
  than once without the derived-constructor `ReferenceError`; class
  declarations use mutable lexical bindings; methods are non-enumerable;
  `Function.prototype.toString` returns a generic native form.
* **Errors:** `Error`, `TypeError`, `ReferenceError`, `RangeError` and
  `SyntaxError` share one `Error.prototype`, so cross-constructor `instanceof`
  checks are inaccurate. Error objects have no `.stack` property; stack traces
  are exposed on `JsError::Runtime` (`filename`, `line`, `column`, `stack`).
  Runtime locations are statement/expression-start positions from the bytecode
  location table.
* **`Function` constructor** compiles its body in global scope with source name
  `<Function>`; locations inside generated functions refer to the synthesized
  wrapper source. Direct/indirect `eval` is not implemented.
* **Strings** are indexed by Unicode scalar values rather than UTF-16 code
  units; `arguments` is a plain array; array holes are represented as
  `undefined`; array `sort` treats `undefined` like a normal value; JSON has no
  replacer/reviver/space/`toJSON` hooks and does not combine surrogate pairs in
  `parse`.
* **GC host handles:** `Runtime::eval` pins returned object values
  automatically until `release_value`/`clear_roots`; hosts that evaluate many
  object-producing scripts in a loop must release them. Object handles returned
  by `CallContext` methods are valid for the duration of the host callback
  (the VM is GC-paused during native execution).
* **Limits:** 512 JavaScript call frames; 8 nested native-to-JavaScript
  re-entries (bounds Rust stack usage in debug builds; exceeding it raises
  `RangeError: Maximum call stack size exceeded`); 128 nested
  `JSON.stringify` containers; 64 recursive `ToPrimitive` conversions; 200k
  regex backtracking steps.

## Tests

`cargo test` runs 153 tests (31 + 10 + 24 + 15 + 14 + 7 + 9 + 6 + 8 + 8 + 6 + 6 + 6 + 2 + 1 doc test):

* `tests/interpreter.rs` (31) — Milestone 1 core: arithmetic/precedence,
  coercion/equality, variables, scoping/TDZ/const, hoisting, control flow,
  closures/recursion/arrows, `this`/`call`/`apply`, constructors/prototypes,
  arrays/objects/strings, `Math`, `JSON`, printing, exceptions and `try`/`catch`,
  GC behaviour, host functions and `CallContext`.
* `tests/lexer_parser.rs` (10) — lexer tokens/spans/escapes/errors, parser
  precedence, ASI, syntax diagnostics with positions, unsupported syntax.
* `tests/milestone2_language.rs` (24) — `delete`/`void`/`in`/`instanceof`,
  bitwise/`**`, `do...while`, `switch`, labeled `break`/`continue`,
  `try`/`finally` (including abrupt completions), per-iteration `let`,
  templates, destructuring/defaults/rest/spread, classes/`extends`/`super`/
  static/accessors, descriptors and `Object` helpers, `for...of`, Map/Set,
  Symbol, `bind`, `Array.from`, strict mode.
* `tests/milestone3_features.rs` (14) — generators (`yield`, `next`,
  `return`, `throw`, re-entrancy, construction rejection), `async`/`await`
  ordering, rejection handling and non-Promise awaits, nullish coalescing and
  optional chaining short-circuiting/receivers, object spread/rest, `for...in`
  own+prototype keys, class instance/static fields and async methods, tagged
  templates/defaults, `new.target`, GC survival of suspended generator snapshots.
* `tests/milestone2_runtime.rs` (15) — Promise chains/catch/finally/adoption,
  `queueMicrotask` ordering and errors, timers/`run_timers`/`clearTimeout`/
  pending-work hooks, host timer scheduling and callback re-entrancy, Date,
  RegExp and regex `String` methods, GC host root table and release, runtime
  stack traces and rethrow locations, `Function` constructor.
* `tests/milestone4_binary.rs` (7) — `ArrayBuffer` slice/transfer/detach and
  `isView`, typed-array constructors/conversions/views/methods/iteration and GC
  survival, `DataView` endianness and bounds, `TextEncoder`/`TextDecoder`
  round-trips, `encodeInto`, BOM, fatal errors and streaming.
* `tests/milestone4_promises.rs` (8) — `Promise.all`/`allSettled`/`race`/`any`,
  thenable adoption (resolve, reject, throw and `await`), unhandled-rejection
  tracking API, intervals and `clearInterval`, host interval scheduling.
* `tests/milestone4_collections.rs` (9) — WeakMap/WeakSet, `Symbol.for`/
  `Symbol.keyFor`, Object symbols/prototype helpers, Proxy get/set/has/delete/
  ownKeys/apply/construct traps, `Proxy.revocable`, Reflect helpers, array
  flat/flatMap/at/findIndex/keys/entries and string padStart/padEnd/replaceAll/
  matchAll.
* `tests/milestone4_modules.rs` (6) — static imports/exports, namespaces and
  live namespace getters, `export *`/re-exports/`import.meta.url`, `export * as`,
  dynamic `import()` from scripts and modules, module scope isolation, loader
  and circular-dependency errors.
* `tests/milestone5_regex.rs` (6) — backreferences/named backrefs, named capture
  groups and `groups`, lookahead/lookbehind, dotAll/Unicode escapes/sticky
  `lastIndex`, `d` indices and RegExp flag properties, `matchAll` and
  `$<name>`/`$``/`$'` replacement, `RegExp.escape`, clean errors for unsupported
  regex constructs.
* `tests/milestone5_async_iter.rs` (8) — async generators (`yield`, `await`,
  queued `next` requests, `return`/`throw`), `for await...of` over async
  generators/sync iterables/custom `Symbol.asyncIterator`, sync/async `yield*`
  delegation, rejection propagation, `Symbol.asyncIterator` identity and
  microtask ordering.
* `tests/milestone5_bigint.rs` (6) — BigInt literals (decimal/hex/binary/octal),
  typeof/conversions, arithmetic/bitwise/shift/power, Number/String comparison
  and equality rules, `BigInt.asIntN`/`asUintN`, radix `toString`, mixing and
  JSON errors, overflow limits, property keys/templates.
* `tests/milestone5_classes_symbols.rs` (6) — private fields/methods/getters/
  setters/static private/static blocks and brand errors, inheritance private
  state, `Symbol.toPrimitive` hints, `Symbol.hasInstance`/`toStringTag`,
  `Error.stack` own/prototype/nested frames/runtime errors, Date local getters,
  timezone offset, local/UTC setters and invalid dates.
* `tests/test262.rs` (2) — hermetic harness scaffold. It always runs against
  `tests/test262_fixture/` (2 passing fixtures + 1 skipped module fixture). If
  `TEST262_DIR` points to a test262 checkout, it runs that corpus as well;
  otherwise the env-driven test skips cleanly. `TEST262_FILTER`,
  `TEST262_LIMIT`, `TEST262_VERBOSE` and `TEST262_STRICT=1` are supported.
  Files requiring harness includes, modules, async or raw parsing are skipped.

## Integration plan

The crate remains standalone so the QuickJS backend is unaffected. The
intended integration:

1. **Feature-gated dependency.** Add `crates/browser-js-scratch` to the root
   workspace and `browser-js/Cargo.toml` as an optional path dependency behind
   a new `js-engine-scratch` feature, leaving `js-engine` (QuickJS) as default.
2. **`JsEngine` adapter.** Implement `browser_js::engine::JsEngine` in a new
   module (for example `browser-js/src/scratch_engine.rs`) backed by `Runtime`:
   * `eval_script(source, filename, host)` → `Runtime::eval`, then
     `Runtime::drain_microtasks` to mirror the microtask checkpoint expected by
     the trait. Map `JsError::Syntax`/`JsError::Runtime` (including stack
     frames) onto the crate's error type.
   * Install DOM bridge methods (`document`, `window`, event listeners,
     timers) through `Runtime::register_function`, using `CallContext` to read
     arguments, allocate arrays/objects and call JS callbacks. Host state can
     be shared with `Rc<RefCell<_>>` for the duration of a synchronous call.
   * Wire `console.log`/`print` to existing console plumbing via
     `Runtime::set_print`.
   * Root host-held object values with `Runtime::root_value` or release the
     automatic `eval` pin once copied/marshalled.
   * Implement `has_pending_work`/`next_timer_delay_ms` from the runtime's
     microtask/timer queues, and drive `run_timers`/`drain_microtasks` from the
     browser event loop.
   * `eval_module(source, filename)` → `Runtime::eval_module`, installing a
     host module loader with `Runtime::set_module_loader` that resolves URLs
     and fetches source; dynamic `import()` drains through the microtask queue.
     Lifecycle dispatch and observer hooks remain adapter-level work.
3. **Follow-on compliance work.** Arbitrary-precision BigInt, full Unicode
   regex (`\p{...}`, full case folding), WeakRef/FinalizationRegistry,
   `SharedArrayBuffer`/Atomics, `eval`, `Intl`, Proxy invariants and remaining
   Reflect methods, private brand checks/`#x in obj`, async generator
   finally/`yield*` forwarding, and expanded test262 harness coverage (harness
   includes, negative tests, metadata-aware skip lists).
4. **Hardening.** Line tables already exist per instruction; add source maps
   for `Function`-generated code, consider an explicit handle-table API for
   long-lived host objects if the automatic pinning model becomes inconvenient,
   and keep the pending host `JsEngine` adapter work separate from the
   standalone crate.
